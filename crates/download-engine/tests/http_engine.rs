use fluxdl_engine::*;
use rand::RngCore;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

struct TestServer {
    pub url: String,
    payload: Arc<Mutex<Arc<Vec<u8>>>>,
    requested_bytes: Arc<AtomicU64>,
    _handle: tokio::task::JoinHandle<()>,
}

async fn start_server(payload: Arc<Vec<u8>>, support_ranges: bool) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/payload.bin");
    let payload = Arc::new(Mutex::new(payload));
    let requested_bytes = Arc::new(AtomicU64::new(0));
    let shared_payload = payload.clone();
    let shared_requested_bytes = requested_bytes.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let payload = shared_payload.clone();
            let requested_bytes = shared_requested_bytes.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                {
                    let mut reader = BufReader::new(&mut socket);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        head.push(line);
                    }
                }
                let payload = payload.lock().unwrap().clone();
                // The replacement fixture flips the first byte as well as changing the body.
                let etag = format!("\"fixture-{}\"", payload.first().copied().unwrap_or(0));
                let if_range_matches = head.iter().all(|line| {
                    let (name, value) = line.split_once(':').unwrap_or(("", ""));
                    !name.eq_ignore_ascii_case("if-range") || value.trim() == etag
                });
                let mut range: Option<(u64, u64)> = None;
                for line in &head {
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("range:") {
                        let value = value.trim().trim_start_matches("bytes=");
                        if support_ranges && if_range_matches {
                            if let Some((a, b)) = value.split_once('-') {
                                let start = a.parse::<u64>().unwrap_or(0);
                                let end = if b.is_empty() {
                                    payload.len() as u64 - 1
                                } else {
                                    b.parse::<u64>().unwrap_or(payload.len() as u64 - 1)
                                };
                                range = Some((start, end.min(payload.len() as u64 - 1)));
                            }
                        }
                    }
                }

                let total = payload.len() as u64;
                let (start, end, status) = match range {
                    Some((s, e)) if s < total => (s, e, "206 Partial Content"),
                    _ => (0, total.saturating_sub(1), "200 OK"),
                };
                if total == 0 {
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    return;
                }

                let mut header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"payload.bin\"\r\n",
                    end - start + 1
                );
                header.push_str(&format!("ETag: {etag}\r\n"));
                if support_ranges {
                    header.push_str("Accept-Ranges: bytes\r\n");
                    header.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
                }
                header.push_str("Connection: close\r\n\r\n");
                if socket.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                requested_bytes.fetch_add(end - start + 1, Ordering::Relaxed);
                let mut pos = start as usize;
                while pos <= end as usize {
                    let stop = (pos + 32 * 1024).min(end as usize + 1);
                    if socket.write_all(&payload[pos..stop]).await.is_err() {
                        return;
                    }
                    pos = stop;
                }
                let _ = socket.flush().await;
            });
        }
    });
    TestServer {
        url,
        payload,
        requested_bytes,
        _handle: handle,
    }
}

fn test_options(dir: &std::path::Path) -> EngineOptions {
    EngineOptions {
        save_dir: dir.to_string_lossy().to_string(),
        max_active: 4,
        connections: 6,
        ..Default::default()
    }
}

async fn wait_until(
    engine: &Arc<Engine>,
    id: &str,
    timeout: Duration,
    mut done: impl FnMut(&TaskView) -> bool,
) -> TaskView {
    let start = Instant::now();
    loop {
        let view = engine.get_task(id).await.expect("task missing");
        if done(&view) {
            return view;
        }
        if start.elapsed() > timeout {
            panic!("timeout, last state: {view:?}");
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

async fn run_download_case(support_ranges: bool, size: usize) {
    let dir = tempfile::tempdir().unwrap();
    let mut payload = vec![0u8; size];
    rand::thread_rng().fill_bytes(&mut payload);
    let expected = payload.clone();
    let server = start_server(Arc::new(payload), support_ranges).await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let task = engine
        .add(TaskKind::Http, &server.url, NewTaskOptions::default())
        .await
        .unwrap();
    let view = wait_until(&engine, &task.id, Duration::from_secs(30), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;
    assert_eq!(view.status, TaskStatus::Completed, "{view:?}");
    let bytes = std::fs::read(dir.path().join("payload.bin")).unwrap();
    assert_eq!(bytes.len(), size);
    assert_eq!(bytes, expected);
    assert!(!dir.path().join("payload.bin.fluxdl-part").exists());
    if support_ranges {
        assert_eq!(view.connections, 6);
        assert_eq!(view.segments.len(), 6);
        assert!(view.segments.iter().all(|s| s.done));
    } else {
        assert!(!view.resumable);
        assert_eq!(view.connections, 1);
    }
}

#[tokio::test]
async fn downloads_with_range_connections() {
    run_download_case(true, 6 * 1024 * 1024).await;
}

#[tokio::test]
async fn downloads_without_range_support() {
    run_download_case(false, 1024 * 1024).await;
}

#[tokio::test]
async fn server_filename_wins_over_browser_suggestion() {
    let dir = tempfile::tempdir().unwrap();
    let mut payload = vec![0u8; 256 * 1024];
    rand::thread_rng().fill_bytes(&mut payload);
    let server = start_server(Arc::new(payload), true).await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let mut options = NewTaskOptions::default();
    options.filename = Some("Setup (1).bin".into());
    options.prefer_header_filename = true;
    let task = engine
        .add(TaskKind::Http, &server.url, options)
        .await
        .unwrap();
    let view = wait_until(&engine, &task.id, Duration::from_secs(20), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;

    assert_eq!(view.status, TaskStatus::Completed, "{view:?}");
    assert_eq!(view.filename, "payload.bin");
    assert!(dir.path().join("payload.bin").exists());
    assert!(!dir.path().join("Setup (1).bin").exists());
}

#[tokio::test]
async fn pause_then_resume_keeps_bytes() {
    run_resume_case(false).await;
}

#[tokio::test]
async fn pause_then_resume_restarts_if_same_size_resource_changed() {
    run_resume_case(true).await;
}

async fn run_resume_case(replace_remote: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut payload = vec![0u8; 2 * 1024 * 1024];
    rand::thread_rng().fill_bytes(&mut payload);
    let mut expected = payload.clone();
    let server = start_server(Arc::new(payload), true).await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    let mut options = test_options(dir.path());
    options.connections = 4;
    engine.set_options(options).await;

    let mut task_options = NewTaskOptions::default();
    task_options.speed_limit = Some(500 * 1024);
    let task = engine
        .add(TaskKind::Http, &server.url, task_options)
        .await
        .unwrap();

    let partial = wait_until(&engine, &task.id, Duration::from_secs(20), |v| {
        v.downloaded_bytes > 350 * 1024 || v.status == TaskStatus::Completed
    })
    .await;
    assert_eq!(partial.status, TaskStatus::Downloading, "{partial:?}");

    engine.pause(&task.id).await;
    let paused = wait_until(&engine, &task.id, Duration::from_secs(5), |v| {
        v.status == TaskStatus::Paused
    })
    .await;
    assert!(paused.downloaded_bytes > 100 * 1024, "{paused:?}");
    assert!(dir.path().join("payload.bin.fluxdl-part").exists());

    if replace_remote {
        for byte in &mut expected {
            *byte ^= 0xff;
        }
        *server.payload.lock().unwrap() = Arc::new(expected.clone());
    }
    server.requested_bytes.store(0, Ordering::Relaxed);
    engine.set_speed_limit(&task.id, None).await;
    engine.resume(&task.id).await;
    let finished = wait_until(&engine, &task.id, Duration::from_secs(30), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;
    assert_eq!(finished.status, TaskStatus::Completed, "{finished:?}");
    let bytes = std::fs::read(dir.path().join("payload.bin")).unwrap();
    assert_eq!(bytes, expected);
    let requested = server.requested_bytes.load(Ordering::Relaxed);
    if replace_remote {
        assert_eq!(requested, expected.len() as u64 + 1);
    } else {
        assert!(requested < expected.len() as u64 + 1);
    }
}

#[tokio::test]
async fn persists_and_restores_paused_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let mut payload = vec![0u8; 4 * 1024 * 1024];
    rand::thread_rng().fill_bytes(&mut payload);
    let server = start_server(Arc::new(payload), true).await;
    let store_path = dir.path().join("tasks.json");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(store_path.clone(), tx);
    engine.set_options(test_options(dir.path())).await;
    let mut task_options = NewTaskOptions::default();
    task_options.speed_limit = Some(400 * 1024);
    let task = engine
        .add(TaskKind::Http, &server.url, task_options)
        .await
        .unwrap();
    let before_pause = wait_until(&engine, &task.id, Duration::from_secs(20), |v| {
        v.downloaded_bytes > 250 * 1024 || v.status == TaskStatus::Failed
    })
    .await;
    assert_eq!(before_pause.status, TaskStatus::Downloading);
    engine.pause(&task.id).await;
    engine.save().await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let (tx2, _rx2) = tokio::sync::mpsc::unbounded_channel();
    let restored = Engine::new(store_path, tx2);
    let views = restored.tasks().await;
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].status, TaskStatus::Paused);
    assert!(views[0].segments.len() > 1);
    assert!(views[0].downloaded_bytes > 0);
}

#[tokio::test]
async fn rejects_html_login_page_disguised_as_mbox() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    line.clear();
                }
                let html = b"<!DOCTYPE html><html><head><title>Sign in</title></head><body>Please login</body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    html.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(html).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let task = engine
        .add(
            TaskKind::Http,
            &format!("http://{addr}/export/all-mail.mbox"),
            NewTaskOptions::default(),
        )
        .await
        .unwrap();
    let view = wait_until(&engine, &task.id, Duration::from_secs(15), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;

    assert_eq!(view.status, TaskStatus::Failed, "HTML 登录页绝不能当作 mbox 完成");
    assert!(
        view.error.as_deref().unwrap_or("").contains("HTML"),
        "错误信息应明确告知返回了网页：{:?}",
        view.error
    );
    assert!(!dir.path().join("all-mail.mbox").exists());
    assert!(!dir.path().join("all-mail.mbox.fluxdl-part").exists());
}

#[tokio::test]
async fn rejects_html_body_without_html_mime_for_mbox() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    line.clear();
                }
                let html = b"\xEF\xBB\xBF  <!doctype html><html><body>Access denied</body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    html.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(html).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let task = engine
        .add(
            TaskKind::Http,
            &format!("http://{addr}/export/archive.mbox"),
            NewTaskOptions::default(),
        )
        .await
        .unwrap();
    let view = wait_until(&engine, &task.id, Duration::from_secs(15), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;

    assert_eq!(view.status, TaskStatus::Failed, "伪装成 octet-stream 的 HTML 也必须拦截");
    assert!(
        view.error.as_deref().unwrap_or("").contains("HTML"),
        "错误提示应明确指出 HTML：{:?}",
        view.error
    );
    assert!(!dir.path().join("archive.mbox").exists());
    assert!(!dir.path().join("archive.mbox.fluxdl-part").exists());
}

#[tokio::test]
async fn preserves_raw_gzip_bytes_without_auto_decompression() {
    // 合法的最小 gzip 流（原始 "hello mbox\n" 的 gzip 字节）；若 reqwest 静默解压，
    // 落盘字节会变成明文 11 字节而不是这 31 字节原始压缩包。
    let raw_gzip: Vec<u8> = vec![
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0x48, 0xcd, 0xc9, 0xc9,
        0x57, 0xc8, 0x4d, 0xca, 0xaf, 0xe0, 0x02, 0x00, 0x99, 0x1e, 0x82, 0x62, 0x0b, 0x00, 0x00,
        0x00,
    ];
    let expected = raw_gzip.clone();
    let saw_accept_encoding = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_flag = saw_accept_encoding.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body = raw_gzip.clone();
            let saw_flag = saw_flag.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("accept-encoding:")
                        && (lower.contains("gzip") || lower.contains("br") || lower.contains("deflate"))
                    {
                        saw_flag.store(true, Ordering::SeqCst);
                    }
                    line.clear();
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let task = engine
        .add(
            TaskKind::Http,
            &format!("http://{addr}/backup.mbox.gz"),
            NewTaskOptions::default(),
        )
        .await
        .unwrap();
    let view = wait_until(&engine, &task.id, Duration::from_secs(15), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;

    assert_eq!(view.status, TaskStatus::Completed, "{view:?}");
    assert!(
        !saw_accept_encoding.load(Ordering::SeqCst),
        "下载引擎不应主动声明 Accept-Encoding: gzip/br/deflate"
    );
    let saved = std::fs::read(dir.path().join("backup.mbox.gz")).unwrap();
    assert_eq!(saved, expected, "落盘字节必须与服务器原始 gzip 字节逐字节一致");
}

#[tokio::test]
async fn one_time_link_reuses_probe_stream_and_keeps_redirect_mbox_name() {
    let mbox_body = b"From sender@example.com Fri Dec 25 12:00:00 2026\r\nSubject: Hello\r\n\r\nBody line.\r\n".to_vec();
    let expected = mbox_body.clone();
    let target_hits = Arc::new(AtomicU64::new(0));
    let hits_clone = target_hits.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body = mbox_body.clone();
            let hits = hits_clone.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut first = String::new();
                if reader.read_line(&mut first).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    line.clear();
                }
                if first.starts_with("GET /download") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/files/takeout-2026.mbox\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    return;
                }
                let n = hits.fetch_add(1, Ordering::SeqCst);
                if n > 0 {
                    // 模拟一次性直链：第二次请求返回失效提示页
                    let expired = b"<!DOCTYPE html><html><body>Link expired</body></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        expired.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.write_all(expired).await;
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/mbox\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let task = engine
        .add(
            TaskKind::Http,
            &format!("http://{addr}/download?id=99"),
            NewTaskOptions::default(),
        )
        .await
        .unwrap();
    let view = wait_until(&engine, &task.id, Duration::from_secs(15), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;

    assert_eq!(view.status, TaskStatus::Completed, "{view:?}");
    assert_eq!(target_hits.load(Ordering::SeqCst), 1, "一次性 200 OK 链接只允许请求一次");
    assert_eq!(view.filename, "takeout-2026.mbox", "应从重定向后的最终 URL 提取真实 .mbox 文件名");
    let saved = std::fs::read(dir.path().join("takeout-2026.mbox")).unwrap();
    assert_eq!(saved, expected);
}

#[tokio::test]
async fn infers_mbox_extension_for_script_endpoint_and_case_insensitive_disposition() {
    let mbox_body = b"From a@b.com Fri Dec 25 12:00:00 2026\r\nSubject: Test\r\n\r\nOk\r\n".to_vec();
    let expected = mbox_body.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body = mbox_body.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut first = String::new();
                if reader.read_line(&mut first).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    line.clear();
                }
                let extra = if first.starts_with("GET /case") {
                    "Content-Disposition: ATTACHMENT; FILENAME = \"Inbox.mbox\"\r\n"
                } else {
                    ""
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/mbox\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    // 1) 无 Content-Disposition 且 URL 为 .php 接口 → 按 application/mbox 修正为 .mbox
    let t1 = engine
        .add(
            TaskKind::Http,
            &format!("http://{addr}/export.php"),
            NewTaskOptions::default(),
        )
        .await
        .unwrap();
    let v1 = wait_until(&engine, &t1.id, Duration::from_secs(15), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;
    assert_eq!(v1.status, TaskStatus::Completed, "{v1:?}");
    assert_eq!(v1.filename, "export.mbox");
    assert_eq!(std::fs::read(dir.path().join("export.mbox")).unwrap(), expected);

    // 2) 大写 + 带空格的 Content-Disposition: FILENAME = "Inbox.mbox"
    let t2 = engine
        .add(
            TaskKind::Http,
            &format!("http://{addr}/case"),
            NewTaskOptions::default(),
        )
        .await
        .unwrap();
    let v2 = wait_until(&engine, &t2.id, Duration::from_secs(15), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;
    assert_eq!(v2.status, TaskStatus::Completed, "{v2:?}");
    assert_eq!(v2.filename, "Inbox.mbox");
    assert_eq!(std::fs::read(dir.path().join("Inbox.mbox")).unwrap(), expected);
}

#[tokio::test]
async fn falls_back_to_plain_get_when_range_probe_rejected() {
    let body_bytes = b"From user@example.com Sat Dec 26 00:00:00 2026\r\nSubject: NoRange\r\n\r\nPayload\r\n".to_vec();
    let expected = body_bytes.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body = body_bytes.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut has_range = false;
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    if line.to_ascii_lowercase().starts_with("range:") {
                        has_range = true;
                    }
                    line.clear();
                }
                if has_range {
                    let _ = socket
                        .write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/mbox\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let task = engine
        .add(
            TaskKind::Http,
            &format!("http://{addr}/strict.mbox"),
            NewTaskOptions::default(),
        )
        .await
        .unwrap();
    let view = wait_until(&engine, &task.id, Duration::from_secs(15), |v| {
        v.status == TaskStatus::Completed || v.status == TaskStatus::Failed
    })
    .await;

    assert_eq!(view.status, TaskStatus::Completed, "{view:?}");
    assert_eq!(std::fs::read(dir.path().join("strict.mbox")).unwrap(), expected);
}

#[tokio::test]
async fn concurrent_same_disposition_filename_does_not_corrupt() {
    let mut payload_a = vec![b'A'; 128 * 1024];
    payload_a[..5].copy_from_slice(b"From ");
    let mut payload_b = vec![b'B'; 128 * 1024];
    payload_b[..5].copy_from_slice(b"From ");
    let exp_a = payload_a.clone();
    let exp_b = payload_b.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let a = payload_a.clone();
            let b = payload_b.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut first = String::new();
                if reader.read_line(&mut first).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    line.clear();
                }
                let body = if first.starts_with("GET /a") { a } else { b };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/mbox\r\nContent-Disposition: attachment; filename=\"same.mbox\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(dir.path().join("tasks.json"), tx);
    engine.set_options(test_options(dir.path())).await;

    let url_a = format!("http://{addr}/a");
    let url_b = format!("http://{addr}/b");
    let (t1, t2) = tokio::join!(
        engine.add(TaskKind::Http, &url_a, NewTaskOptions::default()),
        engine.add(TaskKind::Http, &url_b, NewTaskOptions::default()),
    );
    let t1 = t1.unwrap();
    let t2 = t2.unwrap();
    let (v1, v2) = tokio::join!(
        wait_until(&engine, &t1.id, Duration::from_secs(15), |v| v.status == TaskStatus::Completed || v.status == TaskStatus::Failed),
        wait_until(&engine, &t2.id, Duration::from_secs(15), |v| v.status == TaskStatus::Completed || v.status == TaskStatus::Failed),
    );

    assert_eq!(v1.status, TaskStatus::Completed, "{v1:?}");
    assert_eq!(v2.status, TaskStatus::Completed, "{v2:?}");
    assert_ne!(v1.save_path, v2.save_path, "两个并发同名任务必须分到不同文件");
    assert_eq!(std::fs::read(&v1.save_path).unwrap(), exp_a);
    assert_eq!(std::fs::read(&v2.save_path).unwrap(), exp_b);
}


