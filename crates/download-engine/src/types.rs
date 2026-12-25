use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    Queued,
    Connecting,
    Downloading,
    #[default]
    Paused,
    Completed,
    Failed,
}

impl TaskStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Connecting | Self::Downloading)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum TaskKind {
    #[default]
    Http,
    Media,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SegmentView {
    pub index: usize,
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    pub done: bool,
}

impl SegmentView {
    pub fn length(&self) -> u64 {
        self.end.saturating_sub(self.start).saturating_add(1)
    }
}

/// 旧版 `tasks.json` 可能缺少后加的字段（domain / referer / format …）。
/// 结构级 `default` 让缺字段回落到零值，配合 `store::load` 的逐条解析，
/// 一条坏数据不再把整份任务列表带成空表。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskView {
    pub id: String,
    pub kind: TaskKind,
    pub url: String,
    pub filename: String,
    pub save_path: String,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub status: TaskStatus,
    pub error: Option<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub connections: u8,
    pub resumable: bool,
    pub segments: Vec<SegmentView>,
    pub speed_limit: Option<u64>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub proxy: Option<String>,
    pub format: Option<String>,
    pub mime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_etag: Option<String>,
    pub domain: String,
    /// B2 定时下载：计划开始的 UTC 毫秒时间戳。有值且任务处于 Paused 时表示
    /// 等待定时触发；触发完成或用户手动 pause/resume 后清空。
    pub scheduled_at: Option<i64>,
    /// 下载审核闸门：true 表示这条任务在等用户点「允许」，引擎不会启动它。
    /// 所有新任务一律从 true 开始（含手动添加与网页捕获）；批准后才置 false 并下载。
    /// serde default 让旧 tasks.json（无此字段）按 false 读取，历史任务不会被误锁。
    pub pending_approval: bool,
    /// 传输完毕正在做落盘完整性校验（大文件耗时数秒至数十秒），用于区分「下载中」与「校验中」。
    #[serde(default)]
    pub verifying: bool,
    /// 用户可选指定的预期 SHA-256（64 位小写 hex）；有值时落盘前自动校验。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_checksum: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct NewTaskOptions {
    pub save_dir: Option<String>,
    pub filename: Option<String>,
    /// 服务器 `Content-Disposition` 里的文件名优先于调用方给的建议名（浏览器捕获用）。
    pub prefer_header_filename: bool,
    pub connections: Option<u8>,
    pub speed_limit: Option<u64>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub proxy: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub format: Option<String>,
    /// B2 定时下载：期望的开始时间（UTC 毫秒时间戳）。仅当时间在未来时生效；
    /// 到点前任务保持暂停，到点由引擎 tick 自动启动。
    pub scheduled_at: Option<i64>,
    /// 下载审核闸门：为 true 时任务建好后停在待审核、不自动启动，必须经 approve 放行。
    /// 由上层入口强制置 true 实现「所有下载需用户允许」；默认 false 让引擎内部与
    /// 单测保持原有「添加即下载」语义。serde default 兼容旧调用方。
    pub require_approval: bool,
    /// 本次任务是否允许用 aria2c 作为 yt-dlp 的外部下载器（多连接）。
    ///
    /// 单独放在任务级而不是只放全局，是因为限速是**按任务**设置的：任务一旦
    /// 限速，就必须关掉 aria2c，否则 aria2c 会绕开 `RateLimiter` 把限速架空。
    /// 默认 true；限速任务在创建时由引擎置为 false。
    pub aria2: bool,
    /// 用户可选指定的预期 SHA-256（64 位 hex）。
    pub expected_checksum: Option<String>,
}

/// serde 默认值 helper：struct 级 `#[serde(default)]` 会用字段类型的 Default
/// （bool 即 false），因此「默认开启」的开关必须显式指定，旧配置缺字段时才为 true。
fn default_true() -> bool {
    true
}

/// 按站点传输规则：为特定域名预设连接数、限速、Referer 与 User-Agent。
/// 仅保存公开传输参数，不存 Cookie 或鉴权令牌；桌面新建、剪贴板、悬浮球与浏览器扩展捕获共用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteRule {
    pub id: String,
    /// 域名或通配模式，如 `example.com` 或 `*.example.com`
    pub pattern: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 连接数（1-32）；None 表示沿用全局或任务手动设置
    pub connections: Option<u8>,
    /// 限速（字节/秒）；None 表示沿用全局或任务手动设置
    pub speed_limit: Option<u64>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
}

impl Default for SiteRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            pattern: String::new(),
            enabled: true,
            connections: None,
            speed_limit: None,
            referer: None,
            user_agent: None,
        }
    }
}

/// 规整用户输入的站点模式（允许粘贴完整 URL，自动剥离协议、路径和端口）。
pub fn normalize_site_pattern(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if s.starts_with("http://") || s.starts_with("https://") {
        if let Ok(parsed) = url::Url::parse(&s) {
            if let Some(host) = parsed.host_str() {
                s = host.to_ascii_lowercase();
            }
        }
    }
    if let Some((before_slash, _)) = s.split_once('/') {
        s = before_slash.to_string();
    }
    if let Some((host, port)) = s.rsplit_once(':') {
        if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            s = host.to_string();
        }
    }
    s
}

fn host_matches_site_pattern(host: &str, pattern: &str) -> usize {
    let h = host.to_ascii_lowercase();
    let p = normalize_site_pattern(pattern);
    if p.is_empty() {
        return 0;
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        if suffix.is_empty() {
            return 0;
        }
        if h == suffix || h.ends_with(&format!(".{suffix}")) {
            return suffix.len() + 1;
        }
        return 0;
    }
    if h == p {
        return p.len() + 1000; // 精确域名优先于通配
    }
    if h.ends_with(&format!(".{p}")) {
        return p.len();
    }
    0
}

/// 根据链接匹配优先级最高的已启用站点规则（精确域名 > 更长后缀通配）。
pub fn match_site_rule<'a>(raw_url: &str, rules: &'a [SiteRule]) -> Option<&'a SiteRule> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let mut best: Option<&'a SiteRule> = None;
    let mut best_score = 0usize;
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        let score = host_matches_site_pattern(&host, &rule.pattern);
        if score > best_score {
            best_score = score;
            best = Some(rule);
        }
    }
    best
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EngineOptions {
    pub save_dir: String,
    /// Organize new downloads into folders by file type under the selected save directory.
    pub organize_by_category: bool,
    pub max_active: usize,
    pub connections: u8,
    pub global_speed_limit: Option<u64>,
    pub proxy: Option<String>,
    /// 自动读取系统代理（Windows 注册表 / 环境变量 + Clash、V2Ray 等）。
    /// 仅当 `proxy` 为空时生效；显式 proxy 优先级最高。默认开启，关掉即强制直连。
    #[serde(default = "default_true")]
    pub use_system_proxy: bool,
    pub user_agent: String,
    pub yt_dlp_path: String,
    pub ffmpeg_path: Option<String>,
    /// aria2c 可执行文件的完整路径。留空时按「yt-dlp / ffmpeg 所在目录、随包
    /// tools/ 目录、exe 同级目录」的顺序自动探测；探测不到就退回 yt-dlp 原生
    /// 下载器（功能不中断，只是失去多连接提速）。
    #[serde(default)]
    pub aria2_path: Option<String>,
    /// 是否在后台自动更新随包内置的 yt-dlp（视频站点提取器频繁改版，旧版会解析失败）。
    /// 默认开启；仅对随包内置的 yt-dlp 生效，PATH 里的系统 yt-dlp 不接管。
    pub auto_update_yt_dlp: bool,
    pub clipboard_watch: bool,
    pub close_to_tray: bool,
    pub open_folder_after: bool,
    /// 浏览器扩展自动接管的下载是否需先手动点「允许」才开始（默认关闭）。
    #[serde(default)]
    pub approve_captured_downloads: bool,
    /// 按站点传输规则：跨桌面与浏览器扩展生效，随 EngineOptions 持久化。
    #[serde(default)]
    pub site_rules: Vec<SiteRule>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            save_dir: dirs::download_dir()
                .or_else(dirs::home_dir)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| ".".into()),
            organize_by_category: false,
            max_active: 3,
            connections: 0, // 自动档：由 http.rs 按文件体积收敛；1-32 为用户显式值
            global_speed_limit: None,
            proxy: None,
            use_system_proxy: true,
            user_agent: "FluxDL/0.1 (Windows)".into(),
            yt_dlp_path: "yt-dlp".into(),
            ffmpeg_path: None,
            aria2_path: None,
            auto_update_yt_dlp: true,
            clipboard_watch: true,
            close_to_tray: true,
            open_folder_after: false,
            approve_captured_downloads: false,
            site_rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "type", content = "payload")]
pub enum EngineEvent {
    Task(TaskView),
    Removed(String),
    Log(LogLine),
    ClipboardUrl(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLine {
    pub task_id: String,
    pub message: String,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineInfo {
    pub version: String,
    pub os: String,
    pub yt_dlp_path: String,
    pub yt_dlp_available: bool,
    pub ffmpeg_available: bool,
}

#[cfg(test)]
mod site_rule_tests {
    use super::*;

    fn rule(id: &str, pattern: &str, enabled: bool) -> SiteRule {
        SiteRule {
            id: id.into(),
            pattern: pattern.into(),
            enabled,
            connections: Some(4),
            speed_limit: Some(512 * 1024),
            referer: Some("https://ref.example.com/".into()),
            user_agent: Some("CustomUA/1.0".into()),
        }
    }

    #[test]
    fn exact_match_beats_wildcard_and_disabled_is_skipped() {
        let rules = vec![
            rule("wild", "*.example.com", true),
            rule("exact", "dl.example.com", true),
            rule("disabled", "dl.example.com", false),
        ];
        let matched = match_site_rule("https://dl.example.com/file.zip", &rules).unwrap();
        assert_eq!(matched.id, "exact");

        let sub = match_site_rule("https://cdn.example.com/file.zip", &rules).unwrap();
        assert_eq!(sub.id, "wild");

        let only_disabled = vec![rule("disabled", "dl.example.com", false)];
        assert!(match_site_rule("https://dl.example.com/file.zip", &only_disabled).is_none());
    }

    #[test]
    fn normalizes_full_url_and_port_patterns() {
        assert_eq!(
            normalize_site_pattern("HTTPS://CDN.Example.com:8443/path/to/file"),
            "cdn.example.com"
        );
        let rules = vec![rule("u", "https://files.example.org/releases", true)];
        let matched = match_site_rule("https://files.example.org/v1.bin", &rules).unwrap();
        assert_eq!(matched.id, "u");
    }

    #[test]
    fn engine_options_defaults_site_rules_for_legacy_json() {
        let opts: EngineOptions = serde_json::from_str(r#"{"saveDir":"/tmp"}"#).unwrap();
        assert!(opts.site_rules.is_empty());
        assert!(opts.use_system_proxy);
    }
}

