use crate::limit::RateLimiter;
use crate::manager::{Engine, EngineError, TaskEntry};
use crate::planner::{self, SegmentSnapshot};
use crate::types::*;
use crate::util;
use futures_util::StreamExt;
use reqwest::header::{
    HeaderName, HeaderValue, ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_TYPE, ETAG, IF_RANGE, RANGE,
    REFERER,
};
use reqwest::{Client, StatusCode};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const RETRIES: usize = 3;

struct Probe {
    total: u64,
    ranges: bool,
    filename: Option<String>,
    mime: Option<String>,
    etag: Option<String>,
    final_url: String,
    has_attachment: bool,
    /// 服务器忽略 Range 直接返回 200 OK 时复用该响应流，避免对一次性下载链接发出第二次请求。
    initial_resp: Option<reqwest::Response>,
    /// 阶段一 #4：服务器声明的 sha-256 摘要（Digest/Content-Digest/Repr-Digest）。
    /// 仅当服务器明确给出且可解析时有值；HTTP 普遍没有，故多数情况为 None。
    integrity: Option<crate::verify::IntegrityExpectation>,
}

fn strong_etag(headers: &reqwest::header::HeaderMap) -> Option<&str> {
    let tag = headers.get(ETAG)?.to_str().ok()?;
    let opaque = tag.strip_prefix('"')?.strip_suffix('"')?;
    opaque
        .bytes()
        .all(|b| b == b'!' || (b'#'..=b'~').contains(&b))
        .then_some(tag)
}

pub(crate) fn build_client(
    entry: &TaskEntry,
    options: &EngineOptions,
) -> Result<Client, EngineError> {
    let proxy = entry.proxy.clone().or_else(|| options.proxy.clone());
    let mut builder = Client::builder()
        .user_agent(entry.user_agent.clone())
        .connect_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(24)
        // 下载器必须保存服务器原始字节流，绝不静默解压 Content-Encoding: gzip/br/deflate
        // （否则 .gz/.tar.gz/.mbox 等文件会被透明改写，导致内容与原文件不一致或长度错位）。
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .dns_resolver(crate::dns::shared_resolver());
    if let Some(proxy) = proxy.filter(|p| !p.trim().is_empty()) {
        // 显式代理优先级最高；reqwest 在显式 .proxy() 后不再用系统代理。
        builder = builder.proxy(reqwest::Proxy::all(proxy.trim())?);
    } else if !options.use_system_proxy {
        // 未填显式代理且用户关闭了「跟随系统代理」→ 强制直连。
        // 否则什么都不设：reqwest 的 system-proxy feature 会自动读注册表/环境变量
        // （Clash、V2Ray 开启系统代理后写的位置），这正是开代理却下不动的根因修复。
        builder = builder.no_proxy();
    }
    Ok(builder.build()?)
}

fn apply_headers(mut req: reqwest::RequestBuilder, entry: &TaskEntry) -> reqwest::RequestBuilder {
    if let Some(referer) = entry.options.referer.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(value) = HeaderValue::from_str(referer) {
            req = req.header(REFERER, value);
        }
    }
    for (name, value) in &entry.options.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            req = req.header(name, value);
        }
    }
    req
}

async fn probe(
    client: &Client,
    entry: &TaskEntry,
    token: &CancellationToken,
) -> Result<Probe, EngineError> {
    // 原来 probe 只发一次，网络抖动或临时 5xx 就把整个任务判失败，
    // 而分段下载本身有重试。这里补齐探测阶段的临时错误重试，规则与
    // segment_loop 一致：网络错误/超时/5xx 重试，4xx 等确定性错误直接返回。
    let original_url = entry.current_url();
    let mut last_error: Option<EngineError> = None;
    for attempt in 0..=RETRIES {
        if token.is_cancelled() {
            return Err(EngineError::Paused);
        }
        if attempt > 0 {
            tokio::select! {
                _ = token.cancelled() => return Err(EngineError::Paused),
                _ = tokio::time::sleep(Duration::from_millis(500 * (1u64 << attempt))) => {}
            }
        }
        let req = apply_headers(client.get(&original_url), entry).header(RANGE, "bytes=0-0");
        let mut resp = tokio::select! {
            _ = token.cancelled() => return Err(EngineError::Paused),
            r = tokio::time::timeout(Duration::from_secs(25), req.send()) => match r {
                Err(_) => {
                    last_error = Some(EngineError::message("连接超时，请检查网络或代理"));
                    continue;
                }
                Ok(Err(e)) => {
                    last_error = Some(EngineError::Http(e));
                    continue;
                }
                Ok(Ok(resp)) => resp,
            }
        };

        // 部分导出接口或 0 字节文件会拒绝 Range: bytes=0-0（返回 416/400/405/501），
        // 降级为不带 Range 的普通 GET 再试一次；若成功直接复用该响应流，不再发第二次请求。
        if matches!(
            resp.status(),
            StatusCode::RANGE_NOT_SATISFIABLE
                | StatusCode::BAD_REQUEST
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED
        ) {
            drop(resp);
            let plain_req = apply_headers(client.get(&original_url), entry);
            resp = tokio::select! {
                _ = token.cancelled() => return Err(EngineError::Paused),
                r = tokio::time::timeout(Duration::from_secs(25), plain_req.send()) => match r {
                    Err(_) => {
                        last_error = Some(EngineError::message("连接超时，请检查网络或代理"));
                        continue;
                    }
                    Ok(Err(e)) => {
                        last_error = Some(EngineError::Http(e));
                        continue;
                    }
                    Ok(Ok(r)) => r,
                }
            };
        }

        let status = resp.status();
        if status.is_server_error() {
            last_error = Some(EngineError::message(format!(
                "服务器返回 HTTP {}，无法下载",
                status.as_u16()
            )));
            continue;
        }
        if !status.is_success() {
            return Err(EngineError::message(format!(
                "服务器返回 HTTP {}，无法下载",
                status.as_u16()
            )));
        }

        let headers = resp.headers().clone();
        let final_url_parsed = resp.url().clone();
        let final_url = final_url_parsed.to_string();
        let has_attachment = util::has_attachment_disposition(&headers);

        let total = util::total_from_content_range(&headers)
            .or_else(|| {
                headers
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
            })
            .unwrap_or(0);

        let ranges = status == StatusCode::PARTIAL_CONTENT
            && headers
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_ascii_lowercase().contains("bytes"))
                .unwrap_or(true);

        // A3 启动优化：Range 探测（bytes=0-0）的响应体只有 1 字节，消费掉它，
        // 让这条刚建好的连接回到 keep-alive 池，首个分段可直接复用，
        // 省掉一次 TCP/TLS 握手（弱网/HTTPS 下可感知）。
        // 若服务器忽略 Range 直接返回整文件（status=200 且不可分段），直接保留 resp
        // 交给单流下载复用，避免丢弃后再发第二次 GET 把一次性下载链接消耗掉。
        let initial_resp = if status == StatusCode::PARTIAL_CONTENT {
            let _ = tokio::time::timeout(Duration::from_secs(5), resp.bytes()).await;
            None
        } else if !ranges {
            Some(resp)
        } else {
            drop(resp);
            None
        };

        let filename = util::filename_from_headers(&headers).or_else(|| {
            if final_url != original_url {
                util::filename_from_url(&final_url_parsed)
            } else {
                None
            }
        });

        return Ok(Probe {
            total,
            ranges,
            filename,
            final_url,
            has_attachment,
            initial_resp,
            etag: strong_etag(&headers).map(str::to_owned),
            // 阶段一 #4：仅在服务器明确给出可解析的 sha-256 时期望校验；
            // 解析失败一律当 None，绝不臆造校验导致误判。
            integrity: crate::verify::expectation_from_headers(&headers),
            mime: headers
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string()),
        });
    }
    Err(last_error.unwrap_or_else(|| EngineError::message("探测失败")))
}

/// 把单个分段交给一条新连接。原段与 A2 分流出的新段共用此入口。
#[allow(clippy::too_many_arguments)]
fn spawn_segment(
    set: &mut JoinSet<Result<Option<util::SegmentDigest>, EngineError>>,
    seg: &SegmentView,
    engine: &Arc<Engine>,
    entry: &Arc<TaskEntry>,
    client: &Client,
    file: &Arc<std::fs::File>,
    token: &CancellationToken,
    etag: Option<&str>,
    download_url: &str,
    target_filename: &str,
) {
    let seg = seg.clone();
    let client = client.clone();
    let entry = entry.clone();
    let file = file.clone();
    let token = token.clone();
    let global = engine.global_limit();
    let engine = engine.clone();
    let etag = etag.map(str::to_owned);
    let download_url = download_url.to_owned();
    let target_filename = target_filename.to_owned();
    set.spawn(async move {
        segment_loop(
            engine,
            entry,
            seg,
            client,
            file,
            token,
            global,
            etag,
            download_url,
            target_filename,
        )
        .await
    });
}

/// 无强 ETag 时的重叠字节校验：确认本地 part 的已下载尾部与服务器当前内容一致。
///
/// 只读取「某个分段已真实下载过的连续尾部区间」，避开稀疏文件里尚未下载的空洞。
/// 返回 Ok(true)=一致可续传 / Ok(false)=内容不符须全量重下 / Err=探测本身失败。
const OVERLAP_BYTES: u64 = 64 * 1024;

async fn overlap_confirms_resume(
    client: &Client,
    entry: &TaskEntry,
    download_url: &str,
    part: &Path,
    token: &CancellationToken,
    total: u64,
    _prev_bytes: u64,
) -> Result<bool, EngineError> {
    // 找下载水位最高且已下载字节最多的分段，用它的连续尾部做样本。
    let segs = entry.segments.lock().clone();
    let sample_seg = segs
        .iter()
        .filter(|s| s.downloaded > 0)
        .max_by_key(|s| s.start + s.downloaded);
    let Some(seg) = sample_seg else {
        return Ok(false);
    };
    let high = seg.start.saturating_add(seg.downloaded).min(total);
    let len = OVERLAP_BYTES.min(seg.downloaded).min(high);
    if len == 0 {
        return Ok(false);
    }
    let start = high - len;
    let end = high - 1; // Range 是闭区间

    // 读本地 part 的同一区间。
    let mut local = vec![0u8; len as usize];
    {
        let file = std::fs::File::open(part).map_err(|e| EngineError::message(e.to_string()))?;
        let n = util::read_at(&file, &mut local, start)
            .map_err(|e| EngineError::message(e.to_string()))?;
        if n as u64 != len {
            return Ok(false);
        }
    }

    // 向服务器请求同一区间的字节。
    let req = apply_headers(client.get(download_url), entry).header(RANGE, format!("bytes={start}-{end}"));
    let resp = tokio::select! {
        _ = token.cancelled() => return Err(EngineError::Paused),
        r = tokio::time::timeout(Duration::from_secs(20), req.send()) => match r {
            Err(_) => return Err(EngineError::message("重叠校验请求超时")),
            Ok(Err(e)) => return Err(EngineError::Http(e)),
            Ok(Ok(resp)) => resp,
        },
    };
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        return Ok(false);
    }
    let remote = tokio::select! {
        _ = token.cancelled() => return Err(EngineError::Paused),
        r = tokio::time::timeout(Duration::from_secs(20), resp.bytes()) => match r {
            Err(_) => return Err(EngineError::message("重叠校验读取超时")),
            Ok(Err(e)) => return Err(EngineError::Http(e)),
            Ok(Ok(b)) => b,
        },
    };
    if remote.len() as u64 != len {
        return Ok(false);
    }
    Ok(remote.as_ref() == local.as_slice())
}

pub async fn run(
    engine: &Arc<Engine>,
    entry: &Arc<TaskEntry>,
    token: CancellationToken,
) -> Result<(), EngineError> {
    let options = engine.options();
    let client = build_client(entry, &options)?;
    let mut probe = probe(&client, entry, &token).await?;
    let download_url = probe.final_url.clone();

    let (stored_total, conns, stored_path, stored_etag) = {
        let view = entry.view.lock().await;
        (
            view.total_bytes,
            view.connections,
            PathBuf::from(&view.save_path),
            view.resume_etag.clone(),
        )
    };

    let prev_bytes = entry.downloaded.load(Ordering::Relaxed);
    let prev_segments = entry.segments.lock().clone();

    let mut total = probe.total;
    if total == 0 {
        total = stored_total;
    }
    let resumable = probe.ranges && total > 0;

    // 续传资格：强 ETag 一致直接续；无 ETag 但 part 完好的，走重叠字节校验后裁决。
    // 先确认 part 是否真实完整（P0-2：必须以磁盘长度为准，不能用 set_len 后的假长度）。
    let probe_part = PathBuf::from(format!("{}.fluxdl-part", stored_path.to_string_lossy()));
    let part_complete = std::fs::metadata(&probe_part)
        .map(|m| m.len() == total && total > 0)
        .unwrap_or(false);
    let decision = crate::verify::resume_decision(
        resumable,
        total,
        stored_total,
        probe.etag.as_deref(),
        stored_etag.as_deref(),
        prev_bytes,
        !prev_segments.is_empty(),
        part_complete,
    );
    // Probe 分支：无强 ETag 时，取 part 尾部已下载区间向服务器请求同一区间比对，
    // 一致才续传（抓「同长度内容已变」），不一致或请求失败则全量重下。
    let mut effective_resume = match decision {
        crate::verify::ResumeDecision::Strict => true,
        crate::verify::ResumeDecision::Restart => false,
        crate::verify::ResumeDecision::Probe => {
            match overlap_confirms_resume(
                &client,
                entry,
                &download_url,
                &probe_part,
                &token,
                total,
                prev_bytes,
            )
            .await
            {
                Ok(true) => true,
                Ok(false) => {
                    engine.emit_log(
                        &entry.id,
                        "本地进度与服务器内容不一致（文件可能已更新），将从头下载".to_string(),
                    );
                    false
                }
                Err(err) => {
                    // 探测失败按不可续传处理，但不当作任务失败——继续全量下载。
                    engine.emit_log(
                        &entry.id,
                        format!("续传校验未完成，改为从头下载：{err}"),
                    );
                    false
                }
            }
        }
    };

    let mut save_path = stored_path.clone();
    let mut renamed = false;
    if !effective_resume {
        if let Some(name) = &probe.filename {
            let current = save_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            // 服务器给的名字优先，但不要用一个泛化名替换掉有意义的名字。
            let trusted = (entry.options.filename.is_none() || entry.options.prefer_header_filename)
                && (!util::looks_generic(name) || util::looks_generic(&current));
            if trusted && name != &current {
                let dir = save_path.parent().unwrap_or(Path::new("."));
                let candidate = engine.claim_unique_path(dir, name, Some(&save_path));
                if candidate != save_path {
                    save_path = candidate;
                    renamed = true;
                }
            }
        }
        // 若文件名仍缺扩展名或仅带接口脚本后缀（如 .php/.do/.aspx），而响应头明确给出了
        // 可靠的文件 MIME（如 application/mbox / application/zip），补全真实后缀避免识别失败。
        if entry.options.filename.is_none() || entry.options.prefer_header_filename {
            let current = save_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let missing_ext = Path::new(&current).extension().is_none();
            let script_ext = util::is_script_endpoint_ext(&current);
            if missing_ext || script_ext {
                if let Some(ext) = probe.mime.as_deref().and_then(util::extension_from_mime) {
                    let next_name = if script_ext {
                        let stem = Path::new(&current)
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "download".to_string());
                        format!("{stem}.{ext}")
                    } else {
                        format!("{current}.{ext}")
                    };
                    let dir = save_path.parent().unwrap_or(Path::new("."));
                    let candidate = engine.claim_unique_path(dir, &next_name, Some(&save_path));
                    if candidate != save_path {
                        save_path = candidate;
                        renamed = true;
                    }
                }
            }
        }
    }

    let target_filename = save_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    // 护栏 A：响应头明确返回网页（text/html / xhtml）且非 attachment 附件，而目标是非网页文件
    // （如 .mbox / .zip / .exe / .pdf 等）→ 常见于需登录、防盗链或人机验证，立即拦截不落盘假文件。
    if !util::filename_is_web_page(&target_filename)
        && util::is_html_mime(probe.mime.as_deref())
        && !probe.has_attachment
    {
        drop(probe.initial_resp.take());
        return Err(EngineError::message(format!(
            "服务器返回的是网页（HTML）而非目标源文件（{target_filename}），可能是链接需要浏览器登录态、防盗链或已失效，请直接在浏览器中下载"
        )));
    }

    // P0-2 修复：续传必须以磁盘上的 part 为准，且必须在「规划分段」之前判定。
    // 若 part 不存在、长度与远端总长不符，或目标已被改名，则不能跳过任何分段，
    // 否则 set_len 会把空文件补成完整长度，产生「长度正确但内容是 0」的损坏文件。
    let part_path = PathBuf::from(format!("{}.fluxdl-part", save_path.to_string_lossy()));
    if effective_resume {
        let part_len = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        if renamed || total == 0 || part_len != total {
            effective_resume = false;
            entry.downloaded.store(0, Ordering::Relaxed);
            entry.segments.lock().clear();
        }
    }

    let mut segments: Vec<SegmentView> = if effective_resume {
        prev_segments
    } else {
        Vec::new()
    };
    if resumable && (segments.is_empty() || !effective_resume) {
        // A1 自适应：conns 是用户上限，按体积收敛后规划分段；续传沿用历史分段数不改。
        let effective = util::effective_connections(conns, total, probe.ranges);
        // 阶段一 #5：再受"该主机历史承压能力"约束。无失败记录时原样返回，行为不变；
        // 只有该主机出现过 429/5xx 才会收敛，避免高并发被服务器封禁。
        let effective = engine
            .suggest_connections(&download_url, effective as usize)
            .clamp(1, u8::MAX as usize) as u8;
        segments = util::plan_segments(total, effective)
            .into_iter()
            .enumerate()
            .map(|(i, (start, end))| SegmentView {
                index: i,
                start,
                end,
                downloaded: 0,
                done: false,
            })
            .collect();
    }
    if !resumable {
        segments.clear();
    }

    if !effective_resume {
        entry.downloaded.store(0, Ordering::Relaxed);
    }
    let resumed_bytes: u64 = segments.iter().map(|s| s.downloaded).sum();
    if effective_resume {
        entry.downloaded.store(resumed_bytes, Ordering::Relaxed);
    }

    let save_dir = save_path.parent().unwrap_or(Path::new("."));
    util::ensure_dir(save_dir)?;

    // 下载前核对目标分区剩余空间（续传时扣除已写入字节），避免下到末尾才因磁盘满失败。
    if total > 0 {
        let already_written = if effective_resume && !renamed {
            segments.iter().map(|s| s.downloaded).sum()
        } else {
            0
        };
        crate::disk::check_free_space(save_dir, total, already_written)
            .map_err(|e| EngineError::message(e.to_string()))?;
    }

    // A fresh attempt (or a changed remote file) must not inherit stale bytes.
    if renamed || !effective_resume {
        let old_part = PathBuf::from(format!("{}.fluxdl-part", stored_path.to_string_lossy()));
        if old_part.exists() {
            tokio::fs::remove_file(&old_part).await.ok();
        }
        if part_path.exists() {
            tokio::fs::remove_file(&part_path).await.ok();
        }
    }

    let file = {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(!effective_resume)
            .read(true)
            .write(true)
            .open(&part_path)?;
        if total > 0 {
            let len = f.metadata()?.len();
            if len != total {
                // 大文件在 Windows NTFS 上 set_len 前先设稀疏标记，避免多段并发写入触发同步填零卡顿。
                if total >= crate::disk::SPARSE_MIN_BYTES {
                    crate::disk::set_sparse(&f, true);
                }
                f.set_len(total)?;
            }
        }
        Arc::new(f)
    };

    {
        let mut view = entry.view.lock().await;
        view.save_path = save_path.to_string_lossy().to_string();
        view.filename = save_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| view.filename.clone());
        view.total_bytes = total;
        view.mime = probe.mime;
        view.resume_etag = probe.etag.clone();
        view.resumable = resumable && probe.etag.is_some();
        view.connections = segments.len().max(1) as u8;
        view.status = TaskStatus::Downloading;
        view.segments = segments.clone();
        *entry.segments.lock() = segments.clone();
    }
    engine.emit_task(entry).await;

    if !resumable {
        let stream_res = sequential_stream(
            engine,
            entry,
            &client,
            &file,
            token.clone(),
            total,
            probe.initial_resp.take(),
            &target_filename,
        )
        .await;
        let (position, digest) = match stream_res {
            Ok(ok) => ok,
            Err(err) => {
                if entry.downloaded.load(Ordering::Relaxed) == 0 {
                    drop(file);
                    tokio::fs::remove_file(&part_path).await.ok();
                }
                return Err(err);
            }
        };
        {
            let mut view = entry.view.lock().await;
            view.verifying = true;
            view.speed_bps = 0;
            view.eta_seconds = None;
        }
        engine.emit_task(entry).await;
        engine.emit_log(&entry.id, "传输完成，正在校验磁盘文件完整性…".to_string());
        // 阶段一 #4：先做服务器真实性校验（若有 Repr-Digest），再做写盘回读校验。
        ensure_server_integrity(entry, &file, &part_path, probe.integrity.as_ref(), total).await?;
        // 不可续传的单流同样做写后回读校验，校验通过才落成最终文件。
        finalize_verified(&entry, &file, &part_path, &save_path, &[digest]).await?;
        let mut view = entry.view.lock().await;
        view.total_bytes = if total > 0 { total } else { position };
        view.downloaded_bytes = position;
        drop(view);
        return Ok(());
    }

    if segments
        .iter()
        .all(|s| s.done || s.downloaded >= s.length())
    {
        // 全部为历史续传分段，本次运行没有写盘字节，无需回读校验（旧字节已在各自
        // 写入那一次校验过）；part 长度在上方 P0-2 处已核对过等于 total。
        if total >= crate::disk::SPARSE_MIN_BYTES {
            crate::disk::set_sparse(&file, false);
        }
        finish_file(&part_path, &save_path).await?;
        return Ok(());
    }

    let mut set: JoinSet<Result<Option<util::SegmentDigest>, EngineError>> = JoinSet::new();
    for seg in segments.iter() {
        if seg.done || seg.downloaded >= seg.length() {
            continue;
        }
        spawn_segment(
            &mut set,
            seg,
            engine,
            entry,
            &client,
            &file,
            &token,
            probe.etag.as_deref(),
            &download_url,
            &target_filename,
        );
    }

    let mut first_error: Option<EngineError> = None;
    let mut digests: Vec<util::SegmentDigest> = Vec::new();
    let mut splits_used = 0usize;
    // A2：慢连接判定与分流只在「无主动限速」时启用——限速下低吞吐是人为的。
    let rebalance_enabled = entry.limiter.limit().is_none() && engine.global_limit().limit().is_none();
    let mut tick = tokio::time::interval(Duration::from_secs(util::REBALANCE_TICK_SECS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await; // 消费首拍，从现在开始计时

    // 动态分段触发来源：
    // - 周期 tick：主动发现拖尾巴的大段并切分（对标 MDM 的持续再平衡）；
    // - 连接完成：立即补一条连接去啃剩余最大的段（空闲连接接管），不必等下一个 tick。
    // 两者都只在「无主动限速」时启用——限速下低吞吐是人为的。
    while !set.is_empty() {
        tokio::select! {
            joined = set.join_next() => {
                let mut completed = false;
                match joined {
                    Some(Ok(Ok(Some(d)))) => { digests.push(d); completed = true; }
                    Some(Ok(Ok(None))) => { completed = true; }
                    Some(Ok(Err(err))) => {
                        first_error = Some(err);
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        break;
                    }
                    Some(Err(join_err)) => {
                        first_error = Some(EngineError::message(format!("下载线程异常：{join_err}")));
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        break;
                    }
                    None => {}
                }
                // 空闲接管：一条连接刚完成，立刻看是否还有值得分流的大段。
                if completed && rebalance_enabled {
                    if let Some((new_seg, target)) =
                        apply_dynamic_split(engine, entry, splits_used)
                    {
                        splits_used += 1;
                        engine.emit_log(&entry.id, format!(
                            "空闲连接接管：从分段 #{target} 分流一条连接协助下载（第 {splits_used} 次）"
                        ));
                        spawn_segment(
                            &mut set, &new_seg, engine, entry, &client, &file, &token,
                            probe.etag.as_deref(), &download_url, &target_filename,
                        );
                    }
                }
            }
            _ = tick.tick(), if rebalance_enabled => {
                // 周期再平衡：挑剩余最大的段对半拆，切点 4096 对齐。
                if let Some((new_seg, target)) =
                    apply_dynamic_split(engine, entry, splits_used)
                {
                    splits_used += 1;
                    engine.emit_log(&entry.id, format!(
                        "检测到分段 #{target} 拖尾，已分流一条连接协助下载（第 {splits_used} 次）"
                    ));
                    spawn_segment(
                        &mut set, &new_seg, engine, entry, &client, &file, &token,
                        probe.etag.as_deref(), &download_url, &target_filename,
                    );
                }
            }
        }
    }

    if token.is_cancelled() {
        return Err(EngineError::Paused);
    }
    if let Some(err) = first_error {
        if entry.downloaded.load(Ordering::Relaxed) == 0 {
            drop(file);
            tokio::fs::remove_file(&part_path).await.ok();
        }
        return Err(err);
    }

    let done = entry.downloaded.load(Ordering::Relaxed);
    if done < total {
        return Err(EngineError::message(format!(
            "连接提前结束，仅下载 {done} / {total} 字节"
        )));
    }

    // 所有分段写盘完毕后、落成最终文件之前：
    // 1) 阶段一 #4 服务器真实性校验（若有 Repr-Digest）；
    // 2) 逐段回读重算 SHA-256 比对（任何不一致都拒绝产出最终文件）。
    {
        let mut view = entry.view.lock().await;
        view.verifying = true;
        view.speed_bps = 0;
        view.eta_seconds = None;
    }
    engine.emit_task(entry).await;
    engine.emit_log(&entry.id, "传输完成，正在校验磁盘文件完整性…".to_string());
    ensure_server_integrity(entry, &file, &part_path, probe.integrity.as_ref(), total).await?;
    finalize_verified(&entry, &file, &part_path, &save_path, &digests).await?;
    let mut view = entry.view.lock().await;
    view.downloaded_bytes = total;
    drop(view);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn segment_loop(
    engine: Arc<Engine>,
    entry: Arc<TaskEntry>,
    seg: SegmentView,
    client: Client,
    file: Arc<std::fs::File>,
    token: CancellationToken,
    global: Arc<RateLimiter>,
    etag: Option<String>,
    entry_url: String,
    target_filename: String,
) -> Result<Option<util::SegmentDigest>, EngineError> {
    let index = seg.index;
    let start = seg.start;
    // A2：end 为可变共享边界。主循环分流时会收缩慢段的 end 并另起连接，
    // 本连接每轮从 entry.segments 读回最新 end，写到新边界即收尾，避免重叠写。
    let mut end = seg.end;
    let mut pos = start.saturating_add(seg.downloaded);
    // 本次运行真正写下的字节区间：从续传起点开始（历史字节不纳入本次校验，
    // 它们在此前的运行里已校验过，或至少从未被本次响应体重新提供）。
    let digest_start = pos;
    let mut sink = util::DigestSink::new();
    let mut last_error: Option<EngineError>;
    // 慢连接判定：任务级或全局限速开启时吞吐低是人为的，绝不当成慢线路。
    let stall_enabled = entry.limiter.limit().is_none() && global.limit().is_none();
    let mut watch = util::StallWatch::new(0.0);
    let clock = std::time::Instant::now();
    // 换线不消耗 RETRIES（错误重试预算）：换线是主动优化，不是失败。
    let mut attempts_left = RETRIES;
    let check_html_body = util::expects_non_html_source(&target_filename);

    loop {
        last_error = None;
        // A2：每轮读回共享边界。若本段已被分流，end 会被收缩到切点，
        // 写到切点即自然收尾（pos > end），后半段由新连接负责。
        {
            let segs = entry.segments.lock();
            if let Some(shared) = segs.get(index) {
                end = shared.end;
            }
        }
        if pos > end {
            mark_segment(&entry, index, end.saturating_sub(start).saturating_add(1));
            return Ok(Some(sink.finish(digest_start, pos)));
        }
        if token.is_cancelled() {
            return Err(EngineError::Paused);
        }

        let mut req = apply_headers(client.get(&entry_url), &entry)
            .header(RANGE, format!("bytes={pos}-{end}"));
        if let Some(etag) = &etag {
            req = req.header(IF_RANGE, etag.as_str());
        }
        let resp_opt = tokio::select! {
            _ = token.cancelled() => return Err(EngineError::Paused),
            r = tokio::time::timeout(Duration::from_secs(30), req.send()) => match r {
                Err(_) => {
                    crate::dns::invalidate_url(&entry_url);
                    last_error = Some(EngineError::message("分段连接超时"));
                    None
                }
                Ok(Err(e)) => {
                    last_error = Some(EngineError::Http(e));
                    None
                }
                Ok(Ok(resp)) => Some(resp),
            }
        };

        let mut swapped = false;
        let mut clean_end = false;

        if let Some(resp) = resp_opt {
            let status = resp.status();
            if status != StatusCode::PARTIAL_CONTENT {
                if status == StatusCode::OK {
                    if etag.is_some() {
                        return Err(EngineError::message("远端文件已变化或服务器不支持条件续传，请重试"));
                    }
                    return Err(EngineError::message("服务器忽略 Range 请求，无法多线程下载"));
                }
                // 阶段一 #5：服务器明确的限流/过载信号 → 收敛该主机连接数。
                if status == StatusCode::TOO_MANY_REQUESTS {
                    engine.note_host_failure(&entry_url, crate::host_limit::FailureKind::TooManyRequests);
                } else if status.is_server_error() {
                    crate::dns::invalidate_url(&entry_url);
                    engine.note_host_failure(&entry_url, crate::host_limit::FailureKind::ServerError);
                }
                let err = EngineError::message(format!("分段请求失败：HTTP {}", status.as_u16()));
                if status.is_client_error() {
                    return Err(err);
                }
                last_error = Some(err);
            } else if let Some(expected) = etag.as_deref() {
                if resp.headers().contains_key(ETAG) && strong_etag(resp.headers()) != Some(expected) {
                    return Err(EngineError::message("远端文件已变化，请重试"));
                }
            }

            if last_error.is_none() {
                // 一条连接的 chunk 循环。心跳分支与数据分支在 select 内各自内联处理，
                // 让「零字节死连接」也能被观测到；分支都只借用自己那一份状态，互不干扰。
                let mut stream = resp.bytes_stream();
                let mut tick = tokio::time::interval(Duration::from_secs(util::STALL_TICK_SECS));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await; // 消费立即触发的第一拍，让计时从现在开始
                loop {
                    tokio::select! {
                        _ = token.cancelled() => return Err(EngineError::Paused),
                        _ = tick.tick() => {
                            if stall_enabled {
                                let now = clock.elapsed().as_secs_f64();
                                let remaining = end.saturating_sub(pos).saturating_add(1);
                                if watch.observe(now, 0, remaining, true) {
                                    swapped = true;
                                }
                            }
                        }
                        item = stream.next() => {
                            match item {
                                None => clean_end = true,
                                Some(Err(e)) => last_error = Some(EngineError::Http(e)),
                                Some(Ok(chunk)) => {
                                    if !chunk.is_empty() {
                                        // 护栏 B：偏移 0 首块若明显是 HTML 网页而非目标源文件，直接中止不落盘。
                                        if pos == 0
                                            && check_html_body
                                            && util::looks_like_html_document(&chunk)
                                        {
                                            return Err(EngineError::message(format!(
                                                "下载内容实际为 HTML 网页而非源文件（{target_filename}），常见于需要浏览器登录态、人机验证或链接已过期，请改用浏览器直接下载"
                                            )));
                                        }
                                        // 实时同步被动态再平衡收缩后的共享边界 end，杜绝与新分流连接重叠下载
                                        // 导致的流量翻倍与 downloaded 计数膨胀（如 730 MB / 290 MB）。
                                        {
                                            let segs = entry.segments.lock();
                                            if let Some(shared) = segs.get(index) {
                                                end = shared.end;
                                            }
                                        }
                                        if pos > end {
                                            break;
                                        }
                                        let max_allowed = end.saturating_sub(pos).saturating_add(1);
                                        let take = (chunk.len() as u64).min(max_allowed) as usize;
                                        let chunk = chunk.slice(..take);
                                        let len = chunk.len() as u64;
                                        entry.limiter.acquire(len).await;
                                        global.acquire(len).await;
                                        if token.is_cancelled() {
                                            return Err(EngineError::Paused);
                                        }
                                        util::write_at(&file, &chunk, pos)?;
                                        // 增量摘要与写盘用同一批字节，保证「网络字节 == 落盘字节」可比。
                                        sink.update(&chunk);
                                        pos += len;
                                        entry.downloaded.fetch_add(len, Ordering::Relaxed);
                                        mark_segment(&entry, index, pos - start);
                                        if stall_enabled {
                                            let now = clock.elapsed().as_secs_f64();
                                            let remaining = end.saturating_sub(pos).saturating_add(1);
                                            if watch.observe(now, len, remaining, true) {
                                                swapped = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if swapped || clean_end || last_error.is_some() || pos > end {
                        break;
                    }
                }
            }
        }

        if pos > end {
            mark_segment(&entry, index, pos - start);
            // 阶段一 #5：段成功完成 → 主机上限缓慢回升（加性增，封顶硬上限）。
            engine.note_host_success(&entry_url);
            return Ok(Some(sink.finish(digest_start, pos)));
        }
        if swapped {
            // 换线：从已写到的 pos 重新发 Range（换一条连接），重置热身/窗口，
            // 但不消耗错误重试预算、也不丢弃已写字节。
            crate::dns::invalidate_url(&entry_url);
            watch.on_reconnect(clock.elapsed().as_secs_f64());
            engine.emit_log(
                &entry.id,
                format!("连接速率过低，正在换线重连（第 {} 次）", watch.swaps()),
            );
            continue;
        }
        if clean_end {
            last_error = Some(EngineError::message("分段连接提前结束，正在重试"));
        }
        if attempts_left == 0 {
            break;
        }
        attempts_left -= 1;
        tokio::select! {
            _ = token.cancelled() => return Err(EngineError::Paused),
            _ = tokio::time::sleep(Duration::from_millis(500 * (1u64 << (RETRIES - attempts_left)))) => {}
        }
    }

    Err(last_error.unwrap_or_else(|| EngineError::message("下载失败")))
}

fn mark_segment(entry: &TaskEntry, index: usize, downloaded: u64) {
    let mut segs = entry.segments.lock();
    if let Some(seg) = segs.get_mut(index) {
        let len = seg.length();
        seg.downloaded = downloaded.min(len);
        seg.done = downloaded >= len;
    }
}

/// 动态分段：读分段快照 → 交规划器决策 → 原子提交切分。
///
/// 返回切出的新段（调用方负责为它 spawn 一条连接），或 None（无需切分）。
/// 收缩原段 end 与追加新段在同一把锁内完成（claim/commit），两条连接写绝对偏移的
/// 不同区间：原段 [start, cut]、新段 [cut+1, old_end]，摘要各自计算，回读按位置对齐。
fn apply_dynamic_split(
    engine: &Engine,
    entry: &TaskEntry,
    splits_used: usize,
) -> Option<(SegmentView, usize)> {
    let plan = {
        let segs = entry.segments.lock();
        let snapshots: Vec<SegmentSnapshot> = segs
            .iter()
            .map(|s| SegmentSnapshot {
                index: s.index,
                start: s.start,
                end: s.end,
                downloaded: s.downloaded,
                done: s.done,
            })
            .collect();
        planner::pick_split(&snapshots, splits_used)
    }?;

    let new_seg = {
        let mut segs = entry.segments.lock();
        let target = plan.target;
        let seg = segs.get_mut(target)?;
        // 双重校验：规划后到提交前，段可能已被另一条切分路径改动。
        let pos = seg.start.saturating_add(seg.downloaded);
        if seg.done || plan.cut < pos || plan.cut >= seg.end {
            return None;
        }
        seg.end = plan.cut;
        let new_seg = SegmentView {
            index: plan.new_index,
            start: plan.new_start,
            end: plan.new_end,
            downloaded: 0,
            done: false,
        };
        segs.push(new_seg.clone());
        new_seg
    };
    let _ = engine; // 保留参数位，便于将来在规划里引入连接数等运行时信息。
    Some((new_seg, plan.target))
}

#[allow(clippy::too_many_arguments)]
async fn sequential_stream(
    engine: &Arc<Engine>,
    entry: &Arc<TaskEntry>,
    client: &Client,
    file: &Arc<std::fs::File>,
    token: CancellationToken,
    known_total: u64,
    mut initial_resp: Option<reqwest::Response>,
    target_filename: &str,
) -> Result<(u64, util::SegmentDigest), EngineError> {
    let mut position = 0u64;
    let mut attempt = 0usize;
    let global = engine.global_limit();
    // 不可续传的单流同样增量算摘要：写盘字节与网络字节用同一批数据。
    // 每次 restart 会把文件截断、position 归零，摘要也要一起重来。
    let mut sink = util::DigestSink::new();
    let check_html_body = util::expects_non_html_source(target_filename);

    loop {
        if token.is_cancelled() {
            return Err(EngineError::Paused);
        }
        let resp = if let Some(resp) = initial_resp.take() {
            resp
        } else {
            let req = apply_headers(client.get(entry.current_url()), entry);
            tokio::select! {
                _ = token.cancelled() => return Err(EngineError::Paused),
                r = tokio::time::timeout(Duration::from_secs(30), req.send()) => match r {
                    Err(_) => {
                        if attempt >= RETRIES { return Err(EngineError::message("连接超时")); }
                        attempt += 1;
                        restart_stream(entry, file, &mut position, &mut sink)?;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    Ok(Err(e)) => {
                        if attempt >= RETRIES { return Err(EngineError::Http(e)); }
                        attempt += 1;
                        restart_stream(entry, file, &mut position, &mut sink)?;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    Ok(Ok(r)) => r,
                }
            }
        };
        if !resp.status().is_success() {
            return Err(EngineError::message(format!(
                "服务器返回 HTTP {}",
                resp.status().as_u16()
            )));
        }
        let mut stream = resp.bytes_stream();
        loop {
            let next = tokio::select! {
                _ = token.cancelled() => return Err(EngineError::Paused),
                item = stream.next() => item,
            };
            match next {
                None => {
                    if known_total > 0 && position < known_total {
                        if attempt >= RETRIES {
                            return Err(EngineError::message("连接提前结束，文件可能不完整"));
                        }
                        attempt += 1;
                        restart_stream(entry, file, &mut position, &mut sink)?;
                        break;
                    }
                    return Ok((position, sink.finish(0, position)));
                }
                Some(Err(e)) => {
                    if attempt >= RETRIES {
                        return Err(EngineError::Http(e));
                    }
                    attempt += 1;
                    restart_stream(entry, file, &mut position, &mut sink)?;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    break;
                }
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    // 护栏 B：偏移 0 首块若明显是 HTML 网页而非目标源文件，立即中止不落盘。
                    if position == 0
                        && check_html_body
                        && util::looks_like_html_document(&chunk)
                    {
                        return Err(EngineError::message(format!(
                            "下载内容实际为 HTML 网页而非源文件（{target_filename}），常见于需要浏览器登录态、人机验证或链接已过期，请改用浏览器直接下载"
                        )));
                    }
                    let len = chunk.len() as u64;
                    entry.limiter.acquire(len).await;
                    global.acquire(len).await;
                    if token.is_cancelled() {
                        return Err(EngineError::Paused);
                    }
                    util::write_at(file, &chunk, position)?;
                    sink.update(&chunk);
                    position += len;
                    entry.downloaded.store(position, Ordering::Relaxed);
                }
            }
        }
    }
}

fn restart_stream(
    entry: &TaskEntry,
    file: &std::fs::File,
    position: &mut u64,
    sink: &mut util::DigestSink,
) -> Result<(), EngineError> {
    *position = 0;
    entry.downloaded.store(0, Ordering::Relaxed);
    file.set_len(0)?;
    *sink = util::DigestSink::new();
    Ok(())
}

/// 阶段一 #4：服务器真实性校验。
///
/// 若服务器在响应里声明了 `Repr-Digest`（sha-256，与 Range 无关的整资源摘要），
/// 下载完成后对整文件算 sha-256 比对。用 `verify::classify` 做判定：
/// - 无摘要 / 摘要算法不符 → 直接放行（HTTP 普遍没有，不改变现状）；
/// - 摘要相符 → 放行，交给后续写盘回读校验；
/// - 摘要不符 → 远端内容真实性失败，阻止成品、清零续传状态、要求重下。
async fn ensure_server_integrity(
    entry: &TaskEntry,
    file: &std::fs::File,
    part: &Path,
    expected: Option<&crate::verify::IntegrityExpectation>,
    total: u64,
) -> Result<(), EngineError> {
    let Some(exp) = expected else { return Ok(()) };
    if exp.algorithm != "sha-256" || exp.digest.len() != 32 || total == 0 {
        return Ok(());
    }
    let actual = util::hash_region(file, 0, total)?;
    let verdict = crate::verify::classify(
        Some(exp),
        &actual,
        false, // ETag 变化在 run() 早段已通过 effective_resume=false 处理为整份重下
        false, // 长度不符同上
        std::collections::BTreeSet::new(),
    );
    if verdict == crate::verify::IntegrityVerdict::RemoteChanged {
        tokio::fs::remove_file(part).await.ok();
        entry.downloaded.store(0, Ordering::Relaxed);
        entry.segments.lock().clear();
        return Err(EngineError::message(
            "文件内容与服务器声明的校验值不符（远端可能已变化），已阻止保存，请重试该任务"
        ));
    }
    Ok(())
}

/// 写后回读校验：逐段重算 SHA-256 与写盘时的摘要比对。
///
/// 校验不通过 = 磁盘上的字节与我们收到的字节不一致（稀疏空洞、越界覆盖、
/// 写未落盘 …）。此时**绝不**把 .part rename 成最终文件：删掉 part、把进度
/// 与分段清零，让用户重试时全量重下，杜绝「大小正确却打不开」的损坏成品。
async fn finalize_verified(
    entry: &TaskEntry,
    file: &std::fs::File,
    part: &Path,
    final_path: &Path,
    digests: &[util::SegmentDigest],
) -> Result<(), EngineError> {
    let verdict = util::verify_regions(file, digests);
    let problem = match verdict {
        Ok(None) => None,
        Ok(Some(idx)) => Some(format!(
            "分片 {idx} 写盘校验失败：下载内容与落盘内容不一致"
        )),
        Err(e) => Some(format!("写盘回读校验失败：{e}")),
    };
    let Some(problem) = problem else {
        // 若用户指定了预期 SHA-256，在落盘前核对整文件；不匹配时保留 .part 以便核对或更换校验和。
        let expected_sha = entry.view.lock().await.expected_checksum.clone();
        if let Some(expected) = expected_sha {
            let part_clone = part.to_path_buf();
            let actual = tokio::task::spawn_blocking(move || crate::verify::hash_file_sha256(&part_clone))
                .await
                .map_err(|e| EngineError::message(format!("校验任务执行失败：{e}")))?
                .map_err(|e| EngineError::message(format!("计算文件 SHA-256 失败：{e}")))?;
            if !actual.eq_ignore_ascii_case(&expected) {
                return Err(EngineError::message(format!(
                    "SHA-256 校验未通过（预期 {expected}，实际 {actual}），已暂存临时文件，请核对校验和或重试"
                )));
            }
        }
        // 校验通过落盘前清除稀疏属性，让成品保持常规文件属性。
        crate::disk::set_sparse(file, false);
        return finish_file(part, final_path).await;
    };
    // 丢弃损坏的 part，并清空续传状态，强制下次从 0 开始。
    tokio::fs::remove_file(part).await.ok();
    entry.downloaded.store(0, Ordering::Relaxed);
    entry.segments.lock().clear();
    Err(EngineError::message(format!(
        "{problem}，已阻止保存损坏文件，请重试该任务重新下载"
    )))
}

async fn finish_file(part: &Path, final_path: &Path) -> Result<(), EngineError> {
    if final_path.exists() {
        tokio::fs::remove_file(final_path).await.ok();
    }
    tokio::fs::rename(part, final_path).await?;
    Ok(())
}


/// IDM 风格「下载文件信息」极速探测结果。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrlProbeInfo {
    pub url: String,
    pub filename: String,
    pub total_bytes: u64,
    pub resumable: bool,
    pub mime: Option<String>,
}

/// 独立极速探测单条 http(s) 链接的文件名、体积与断点续传能力（Range: bytes=0-0，超时 10s）。
pub async fn probe_url(
    raw_url: &str,
    options: &crate::types::EngineOptions,
) -> Result<UrlProbeInfo, EngineError> {
    let parsed = url::Url::parse(raw_url.trim())
        .map_err(|_| EngineError::message("链接格式无效，请输入完整的 http/https 链接"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(EngineError::message("仅支持探测 http:// 或 https:// 链接"));
    }

    let mut builder = Client::builder()
        .user_agent(options.user_agent.clone())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(12))
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .dns_resolver(crate::dns::shared_resolver());
    if let Some(p) = options.proxy.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.proxy(reqwest::Proxy::all(p.trim())?);
    } else if !options.use_system_proxy {
        builder = builder.no_proxy();
    }
    let client = builder.build()?;

    let resp = client
        .get(parsed.as_str())
        .header(RANGE, "bytes=0-0")
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(EngineError::message(format!(
            "探测失败：HTTP {}",
            status.as_u16()
        )));
    }

    let headers = resp.headers();
    let final_url = resp.url().clone();
    let resumable = status == StatusCode::PARTIAL_CONTENT
        || headers
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_ascii_lowercase().contains("bytes"))
            .unwrap_or(false);

    let total_bytes = util::total_from_content_range(headers)
        .or_else(|| {
            if status == StatusCode::OK {
                headers
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
            } else {
                None
            }
        })
        .unwrap_or(0);

    let filename = util::filename_from_headers(headers)
        .or_else(|| util::filename_from_url(&final_url))
        .or_else(|| util::filename_from_url(&parsed))
        .unwrap_or_else(|| "download.bin".to_string());

    let mime = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(UrlProbeInfo {
        url: final_url.to_string(),
        filename,
        total_bytes,
        resumable,
        mime,
    })
}
