import { useEffect, useRef, useState, type CSSProperties } from "react";
import {
  FolderOpen,
  RefreshCw,
  Check,
  Loader2,
  Sun,
  Moon,
  Monitor,
  Download,
  Film,
  Sparkles,
  Gauge,
  Globe,
  Clipboard,
  Power,
  Info,
  HardDrive,
  Settings2,
} from "lucide-react";
import { useStore, type SettingsTab } from "../store";
import { backend, isTauri } from "../lib/backend";
import type { EngineInfo, EngineOptions, ToolProgress } from "../lib/types";
import { cx, formatBytes, formatSpeed } from "../lib/format";
import { UpdateSection, ToolVersionPicker, AppVersionPicker } from "./UpdateSection";
import { QueueManager } from "./QueueManager";
import { SiteRulesSection } from "./SiteRulesSection";
import { getNotificationSnoozeLabel, setNotificationSnooze, type NotificationSnoozeMode } from "../lib/notify";
import { ACCENT_PRESETS, parseAccentJSON } from "../lib/theme";

const LIMITS = [
  { value: null, label: "不限速" },
  { value: 512 * 1024, label: "512 KB/s" },
  { value: 1024 * 1024, label: "1 MB/s" },
  { value: 2 * 1024 * 1024, label: "2 MB/s" },
  { value: 5 * 1024 * 1024, label: "5 MB/s" },
  { value: 10 * 1024 * 1024, label: "10 MB/s" },
];

function Toggle({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
}) {
  return (
    <button
      className={cx("switch", checked && "on")}
      role="switch"
      aria-checked={checked}
      onClick={() => onChange(!checked)}
    >
      <span className="switch-thumb" />
    </button>
  );
}

const SETTINGS_TABS: Array<{ id: SettingsTab; label: string }> = [
  { id: "download", label: "下载与体验" },
  { id: "rules", label: "队列与站点规则" },
  { id: "appearance", label: "外观与无障碍" },
  { id: "tools", label: "视频工具与更新" },
  { id: "all", label: "全部" },
];

export function SettingsPage() {
  const settings = useStore((s) => s.settings);
  const theme = useStore((s) => s.theme);
  const setTheme = useStore((s) => s.setTheme);
  const accent = useStore((s) => s.accent);
  const setAccent = useStore((s) => s.setAccent);
  const uiScale = useStore((s) => s.uiScale);
  const setUiScale = useStore((s) => s.setUiScale);
  const notifyOnFinish = useStore((s) => s.notifyOnFinish);
  const setNotifyOnFinish = useStore((s) => s.setNotifyOnFinish);
  const soundOnFinish = useStore((s) => s.soundOnFinish);
  const setSoundOnFinish = useStore((s) => s.setSoundOnFinish);
  const autoExtractZip = useStore((s) => s.autoExtractZip);
  const setAutoExtractZip = useStore((s) => s.setAutoExtractZip);
  const direction = useStore((s) => s.direction);
  const setDirection = useStore((s) => s.setDirection);
  const setSettings = useStore((s) => s.setSettings);
  const pushToast = useStore((s) => s.pushToast);
  const activeTab = useStore((s) => s.settingsTab);
  const setActiveTab = useStore((s) => s.setSettingsTab);
  const settingsAnchor = useStore((s) => s.settingsAnchor);
  const clearSettingsAnchor = useStore((s) => s.clearSettingsAnchor);

  const [info, setInfo] = useState<EngineInfo | null>(null);
  const [appVersion, setAppVersion] = useState<string>("");
  // 自启可用性由后端按「是否安装版」判定；null 表示还没探测完，先不渲染这一行。
  const [autostart, setAutostart] = useState<{
    available: boolean;
    enabled: boolean;
  } | null>(null);
  const [checking, setChecking] = useState(false);
  const [saved, setSaved] = useState(true);
  const show = (tab: Exclude<SettingsTab, "all">) => activeTab === "all" || activeTab === tab;
  const [snoozeLabel, setSnoozeLabel] = useState(() => getNotificationSnoozeLabel());
  const [installing, setInstalling] = useState(false);
  const [progress, setProgress] = useState<ToolProgress | null>(null);
  const saveTimer = useRef<number | null>(null);
  const themeFileRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!settingsAnchor) return;
    const timer = window.setTimeout(() => {
      document.getElementById(settingsAnchor)?.scrollIntoView({ behavior: "smooth", block: "start" });
      clearSettingsAnchor();
    }, 60);
    return () => window.clearTimeout(timer);
  }, [settingsAnchor, activeTab, clearSettingsAnchor]);

  const importTheme = async (file: File | undefined) => {
    if (!file) return;
    const text = await file.text();
    const result = parseAccentJSON(text);
    if (!result.ok) {
      pushToast(`主题导入失败：${result.error}`, "error");
    } else {
      setAccent(result.colors);
      pushToast("主题已应用", "success");
    }
    if (themeFileRef.current) themeFileRef.current.value = "";
  };

  useEffect(() => {
    void refreshInfo();
    // 版本号以后端 package_info 为准，避免前端写死一份、发版时漏改。
    void backend
      .appVersionInfo()
      .then((v) => setAppVersion(v.appVersion))
      .catch(() => setAppVersion(""));
    // 开机自启：只有 NSIS 安装版才显示可用开关；默认关闭由后端保证。
    void backend
      .autostartAvailable()
      .then(async (available) => {
        const enabled = available ? await backend.autostartEnabled() : false;
        setAutostart({ available, enabled });
      })
      .catch(() => setAutostart({ available: false, enabled: false }));
    return () => {
      if (saveTimer.current) window.clearTimeout(saveTimer.current);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    let dispose: (() => void) | null = null;
    let cancelled = false;
    void backend.onToolProgress((next) => setProgress(next)).then((fn) => {
      if (cancelled) fn();
      else dispose = fn;
    });
    return () => {
      cancelled = true;
      dispose?.();
    };
  }, []);

  const install = async () => {
    if (installing) return;
    setInstalling(true);
    setProgress(null);
    try {
      const result = await backend.installTools();
      update({
        ytDlpPath: result.ytDlpPath,
        ffmpegPath: result.ffmpegPath,
      });
      await refreshInfo();
      pushToast("yt-dlp 与 ffmpeg 已安装完成", "info");
    } catch (error) {
      pushToast(`安装失败：${error}`, "error");
    } finally {
      setInstalling(false);
      setProgress(null);
    }
  };

  async function refreshInfo() {
    setChecking(true);
    try {
      setInfo(await backend.engineInfo());
    } catch {
      setInfo(null);
    } finally {
      setChecking(false);
    }
  }

  /** 开机自启开关：写系统自启项，不经过普通设置的延迟保存通道。 */
  const toggleAutostart = async (next: boolean) => {
    try {
      const actual = await backend.setAutostart(next);
      setAutostart({ available: true, enabled: actual });
      pushToast(actual ? "已开启开机自启" : "已关闭开机自启", "success");
    } catch (error) {
      pushToast(`设置开机自启失败：${error}`, "error");
      // 失败时以系统真实状态回滚开关，避免界面与实际不一致
      try {
        setAutostart({ available: true, enabled: await backend.autostartEnabled() });
      } catch {
        /* 读状态也失败时保留原界面，错误提示已经给出 */
      }
    }
  };

  const update = (patch: Partial<EngineOptions>) => {
    setSettings(patch);
    setSaved(false);
    if (patch.clipboardWatch !== undefined) {
      void backend.setClipboardWatch(patch.clipboardWatch);
    }
    if (saveTimer.current) window.clearTimeout(saveTimer.current);
    saveTimer.current = window.setTimeout(async () => {
      const state = useStore.getState();
      // 首屏 getEngineOptions 还没回来时，settings 仍是硬编码默认值；
      // 此时写回会把用户的真实配置（尤其 aria2Path）覆盖掉。
      if (!state.settingsLoaded) {
        pushToast("设置尚未加载完成，请稍后重试", "error");
        return;
      }
      const next = state.settings;
      try {
        const confirmed = await backend.setEngineOptions(next);
        if (confirmed) useStore.getState().setSettings(confirmed);
        setSaved(true);
      } catch (error) {
        pushToast(`设置保存失败：${error}`, "error");
        // 回滚到后端实际值，避免界面保留一个没落盘的设置
        try {
          const actual = await backend.getEngineOptions();
          useStore.getState().setSettings(actual);
        } catch {
          // 读取也失败时保持现状，错误提示已经给出
        }
        setSaved(false);
      }
    }, 450);
  };

  const pickDir = async () => {
    const picked = await backend.pickFolder(settings.saveDir);
    if (picked) update({ saveDir: picked });
  };

  const pickYtDlp = async () => {
    const picked = await backend.pickFile(settings.ytDlpPath);
    if (picked) {
      update({ ytDlpPath: picked });
      window.setTimeout(() => void refreshInfo(), 700);
    }
  };

  const pickFfmpeg = async () => {
    const picked = await backend.pickFile(settings.ffmpegPath ?? "");
    if (picked) {
      update({ ffmpegPath: picked });
      window.setTimeout(() => void refreshInfo(), 700);
    }
  };

  return (
    <div className="settings-page">
      <header className="settings-head">
        <div>
          <h1>设置</h1>
          <p>所有修改都会自动保存在本机，无需重启应用。</p>
        </div>
        <div className={cx("save-state", saved ? "saved" : "saving")}>
          {saved ? <Check size={13} /> : <Loader2 size={13} className="spin" />}
          {saved ? "已保存" : "保存中…"}
        </div>
      </header>

      <nav className="settings-tabs" role="tablist" aria-label="设置分组">
        {SETTINGS_TABS.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            aria-selected={activeTab === t.id}
            className={cx("settings-tab", activeTab === t.id && "active")}
            onClick={() => setActiveTab(t.id)}
          >
            {t.label}
          </button>
        ))}
      </nav>

      {show("appearance") && (
      <section className="settings-section">
        <div className="section-head">
          <span className="section-icon">
            <Settings2 size={16} />
          </span>
          <div>
            <h2>外观</h2>
            <p>深色界面在夜里更安静，浅色界面更适合白天。</p>
          </div>
        </div>
        <div className="theme-picker">
          {(
            [
              { id: "dark", label: "深色", icon: Moon },
              { id: "light", label: "浅色", icon: Sun },
              { id: "system", label: "跟随系统", icon: Monitor },
            ] as const
          ).map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              className={cx("theme-option", theme === id && "active")}
              onClick={() => setTheme(id)}
            >
              <Icon size={16} />
              {label}
            </button>
          ))}
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>强调色</label>
            <p>选预设，或导入主题 JSON（支持 OKLab 种子色 / pywal / Base16，自动派生色阶并保证文字对比度）</p>
          </div>
          <div className="setting-control wide">
            <div className="accent-presets">
              {ACCENT_PRESETS.map((preset) => {
                const active =
                  accent?.primary?.toLowerCase() === preset.primary.toLowerCase();
                return (
                  <button
                    key={preset.id}
                    className={cx("accent-swatch", active && "active")}
                    style={{ "--swatch": preset.swatch } as CSSProperties}
                    onClick={() => setAccent({
                      primary: preset.primary,
                      hover: preset.hover,
                      active: preset.active,
                    })}
                    title={preset.label}
                    aria-label={`强调色：${preset.label}`}
                  >
                    {active && <Check size={13} />}
                  </button>
                );
              })}
              <button
                className="accent-import"
                onClick={() => themeFileRef.current?.click()}
                title="导入主题 JSON（pywal / Base16 / { primary }）"
              >
                导入
              </button>
              {accent && (
                <button
                  className="accent-import"
                  onClick={() => { setAccent(null); pushToast("已恢复默认主题", "info"); }}
                  title="恢复默认主题"
                >
                  重置
                </button>
              )}
              <input
                ref={themeFileRef}
                type="file"
                accept="application/json,.json"
                hidden
                onChange={(e) => void importTheme(e.target.files?.[0])}
              />
            </div>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>界面缩放</label>
            <p>放大整个界面以便阅读，最高 200%（快捷键 Ctrl + / Ctrl - / Ctrl 0）</p>
          </div>
          <div className="setting-control wide">
            <div className="scale-picker" role="group" aria-label="界面缩放">
              {[1, 1.25, 1.5, 1.75, 2].map((s) => (
                <button
                  key={s}
                  className={cx("scale-option", uiScale === s && "active")}
                  onClick={() => setUiScale(s)}
                  aria-pressed={uiScale === s}
                >
                  {Math.round(s * 100)}%
                </button>
              ))}
            </div>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>界面方向</label>
            <p>从右到左布局（RTL），适配阿拉伯语/希伯来语等阅读习惯；默认从左到右</p>
          </div>
          <div className="setting-control wide">
            <div className="scale-picker" role="group" aria-label="界面方向">
              {([
                ["ltr", "从左到右"],
                ["rtl", "从右到左"],
              ] as const).map(([dir, label]) => (
                <button
                  key={dir}
                  className={cx("scale-option", direction === dir && "active")}
                  onClick={() => setDirection(dir)}
                  aria-pressed={direction === dir}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>
        </div>
      </section>
      )}

      {show("download") && (
      <section className="settings-section">
        <div className="section-head">
          <span className="section-icon">
            <Download size={16} />
          </span>
          <div>
            <h2>下载</h2>
            <p>连接数越多不一定越快，8 线程通常是最佳平衡点。</p>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>默认保存位置</label>
            <p>新任务默认保存到这个文件夹</p>
          </div>
          <div className="setting-control wide">
            <div className="input-with-button">
              <input
                value={settings.saveDir}
                onChange={(event) => update({ saveDir: event.target.value })}
                spellCheck={false}
              />
              <button className="input-button" onClick={pickDir} title="选择文件夹">
                <FolderOpen size={14} />
              </button>
            </div>
          </div>
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>按类型归档下载</label>
            <p>在保存位置下自动放入视频、文档、压缩包或其他子文件夹</p>
          </div>
          <Toggle
            checked={settings.organizeByCategory ?? false}
            onChange={(next) => update({ organizeByCategory: next })}
          />
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>最大同时下载</label>
            <p>超出数量的任务会自动排队，不会偷偷抢带宽</p>
          </div>
          <div className="setting-control">
            <div className="stepper">
              <button
                onClick={() => update({ maxActive: Math.max(1, settings.maxActive - 1) })}
                aria-label="减少"
              >
                −
              </button>
              <span>{settings.maxActive}</span>
              <button
                onClick={() => update({ maxActive: Math.min(8, settings.maxActive + 1) })}
                aria-label="增加"
              >
                +
              </button>
            </div>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>
              <Gauge size={13} /> 每任务连接数
            </label>
            <p>自动会按文件大小选连接数；也可手动固定（服务器支持 Range 才生效）</p>
          </div>
          <div className="setting-control wide">
            <div className="range-row">
              <input
                type="range"
                min={0}
                max={16}
                value={settings.connections}
                onChange={(event) => update({ connections: Number(event.target.value) })}
                className="slider"
                style={{ "--fill": `${(settings.connections / 16) * 100}%` } as CSSProperties}
              />
              <span className="range-value">{settings.connections === 0 ? "自动" : settings.connections}</span>
            </div>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>全局限速</label>
            <p>跨所有任务共享的带宽上限，随时可改</p>
          </div>
          <div className="setting-control">
            <div className="select-shell">
              <select
                value={settings.globalSpeedLimit ?? "0"}
                onChange={(event) =>
                  update({
                    globalSpeedLimit:
                      event.target.value === "0" ? null : Number(event.target.value),
                  })
                }
              >
                {LIMITS.map((option) => (
                  <option key={String(option.value)} value={option.value ?? "0"}>
                    {option.label}
                  </option>
                ))}
              </select>
            </div>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>
              <Globe size={13} /> 代理
            </label>
            <p>支持 http / https / socks，例如 http://127.0.0.1:7890</p>
          </div>
          <div className="setting-control wide">
            <input
              value={settings.proxy ?? ""}
              onChange={(event) => update({ proxy: event.target.value.trim() || null })}
              placeholder="留空则跟随系统代理"
              spellCheck={false}
            />
          </div>
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>跟随系统代理</label>
            <p>上面留空时自动使用 Windows 系统代理（Clash / V2Ray 开启的系统代理），关闭则强制直连</p>
          </div>
          <Toggle
            checked={settings.useSystemProxy ?? true}
            onChange={(next) => update({ useSystemProxy: next })}
          />
        </div>
      </section>
      )}

      {show("tools") && (
      <section className="settings-section">
        <div className="section-head">
          <span className="section-icon">
            <Film size={16} />
          </span>
          <div>
            <h2>视频下载</h2>
            <p>使用 yt-dlp 解析站点视频，ffmpeg 用于合并音视频。</p>
          </div>
          <button
            className="mini-refresh install"
            onClick={() => void install()}
            disabled={installing || !isTauri}
            title="自动下载 yt-dlp 与 ffmpeg 到本地工具目录"
          >
            {installing ? (
              <Loader2 size={13} className="spin" />
            ) : (
              <Download size={13} />
            )}
            {installing ? "安装中" : "一键安装"}
          </button>
          <button className="mini-refresh" onClick={() => void refreshInfo()} title="重新检测">
            <RefreshCw size={13} className={checking ? "spin" : ""} />
            检测
          </button>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>yt-dlp 路径</label>
            <p>
              {info ? (
                info.ytDlpAvailable ? (
                  <span className="check-ok">已检测到可执行文件</span>
                ) : (
                  <span className="check-bad">未找到，请安装或填写完整路径</span>
                )
              ) : (
                "留空或填写 yt-dlp / yt-dlp.exe"
              )}
            </p>
          </div>
          <div className="setting-control wide">
            <div className="input-with-button">
              <input
                value={settings.ytDlpPath}
                onChange={(event) => update({ ytDlpPath: event.target.value })}
                spellCheck={false}
                placeholder="yt-dlp.exe"
              />
              <button className="input-button" onClick={pickYtDlp} title="选择可执行文件">
                <FolderOpen size={14} />
              </button>
            </div>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>ffmpeg 路径</label>
            <p>
              {info ? (
                info.ffmpegAvailable ? (
                  <span className="check-ok">已检测到 ffmpeg</span>
                ) : (
                  <span className="check-bad">未找到，合并高清视频时需要</span>
                )
              ) : (
                "可选，用于合并音视频"
              )}
            </p>
          </div>
          <div className="setting-control wide">
            <div className="input-with-button">
              <input
                value={settings.ffmpegPath ?? ""}
                onChange={(event) =>
                  update({ ffmpegPath: event.target.value.trim() || null })
                }
                placeholder="留空则在 PATH 中查找"
                spellCheck={false}
              />
              <button className="input-button" onClick={pickFfmpeg} title="选择可执行文件">
                <FolderOpen size={14} />
              </button>
            </div>
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>aria2c 路径（视频加速）</label>
            <p>
              {settings.aria2Path ? (
                <span className="check-ok">已启用多连接下载（16 路）</span>
              ) : (
                "留空自动探测；未找到时退回 yt-dlp 单连接下载，速度会慢数倍"
              )}
            </p>
          </div>
          <div className="setting-control wide">
            <div className="input-with-button">
              <input
                value={settings.aria2Path ?? ""}
                onChange={(event) =>
                  update({ aria2Path: event.target.value.trim() || null })
                }
                placeholder="留空则自动探测 tools/aria2c.exe"
                spellCheck={false}
              />
              <button
                className="input-button"
                onClick={async () => {
                  const picked = await backend.pickFile(settings.aria2Path ?? "");
                  if (picked) update({ aria2Path: picked });
                }}
                title="选择 aria2c 可执行文件"
              >
                <FolderOpen size={14} />
              </button>
            </div>
          </div>
        </div>

        <div className="tip-card">
          <Sparkles size={15} />
          <div className="tip-body">
            <p>
              粘贴抖音视频详情页链接（或 v.douyin.com 短链）到「新建任务」即可解析下载：
              引擎会用免 Cookie 的移动端详情接口取出无水印直链，不读取任何登录态、不需要配置 Cookie。
              图集、实况及被风控的作品可能无法解析，此时请用扩展「本页资源」里嗅探到的视频直链；
              快手网页链接因内置解析器无该站点提取器，同样请用「本页资源」直链。
            </p>
          </div>
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>自动更新 yt-dlp</label>
            <p>YouTube 频繁改版，旧版 yt-dlp 必崩；开启后会后台静默更新随包内置的 yt-dlp</p>
          </div>
          <Toggle
            checked={settings.autoUpdateYtDlp ?? true}
            onChange={(next) => update({ autoUpdateYtDlp: next })}
          />
        </div>

        <AppVersionPicker />

        <ToolVersionPicker
          tool="yt-dlp"
          title="yt-dlp"
          hint="可随时切回旧版本：YouTube 改版后新版解析失败时，回滚往往能立刻恢复下载。"
        />
        <ToolVersionPicker
          tool="ffmpeg"
          title="ffmpeg"
          hint="只在合并高清音视频时用到；换版本不影响普通 HTTP 下载。"
        />

        <div className="tip-card">
          <Sparkles size={15} />
          <div className="tip-body">
            <p>
              {installing
                ? progress
                  ? progress.phase === "extract"
                    ? "正在解压 ffmpeg…"
                    : `正在下载 ${progress.tool}：${formatBytes(
                        progress.downloaded,
                      )}${progress.total ? ` / ${formatBytes(progress.total)}` : ""}`
                  : "正在准备下载…"
                : "点“一键安装”会从官方源下载 yt-dlp 与 ffmpeg 到 FluxDL 的本地工具目录，不需要 winget；也可以手动填写路径后点“检测”。"}
            </p>
            {installing && (
              <div className="tool-progress">
                <div
                  className="tool-progress-bar"
                  style={{
                    width: progress?.total
                      ? `${Math.min(
                          100,
                          (progress.downloaded / progress.total) * 100,
                        )}%`
                      : "35%",
                  }}
                />
              </div>
            )}
          </div>
        </div>
      </section>
      )}

      {show("download") && (
      <section className="settings-section">
        <div className="section-head">
          <span className="section-icon">
            <Power size={16} />
          </span>
          <div>
            <h2>使用体验</h2>
            <p>这些开关只影响本机行为，不会上传任何数据。</p>
          </div>
        </div>

        {autostart && (
          <div className="setting-row inline">
            <div className="setting-copy">
              <label>
                <Power size={13} /> 开机自启
              </label>
              <p>
                {autostart.available
                  ? "登录 Windows 后自动在后台启动 FluxDL，默认关闭"
                  : "仅安装版支持；便携版解压即用，不会往系统里写启动项"}
              </p>
            </div>
            {autostart.available ? (
              <Toggle
                checked={autostart.enabled}
                onChange={(next) => void toggleAutostart(next)}
              />
            ) : (
              <span className="muted">仅安装版</span>
            )}
          </div>
        )}

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>
              <Clipboard size={13} /> 监听剪贴板链接
            </label>
            <p>复制下载链接时在右下角提示，不自动下载</p>
          </div>
          <Toggle
            checked={settings.clipboardWatch}
            onChange={(next) => update({ clipboardWatch: next })}
          />
        </div>

        <div className="setting-row">
          <div className="setting-copy">
            <label>
              <Globe size={13} /> 浏览器链接捕获
            </label>
            <p>
              安装 Chrome / Edge 扩展后，右键“用 FluxDL 下载”或自动接管浏览器下载；接管范围可在扩展弹窗里按类型和体积过滤（本地端口
              35917）
            </p>
          </div>
          <div className="setting-control">
            <button
              className="ghost-button"
              disabled={!isTauri}
              onClick={async () => {
                try {
                  await backend.openExtensionFolder();
                  pushToast("已打开扩展目录，按下方提示加载到浏览器", "info");
                } catch (error) {
                  pushToast(`打开扩展目录失败：${error}`, "error");
                }
              }}
            >
              <FolderOpen size={14} />
              打开扩展目录
            </button>
          </div>
        </div>

        <div className="tip-card">
          <Globe size={15} />
          <p>
            安装方式：打开 <code>chrome://extensions</code>（Edge 为{" "}
            <code>edge://extensions</code>）→ 开启“开发者模式” → “加载已解压的扩展程序” →
            选择上面打开的文件夹。
          </p>
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>关闭窗口时留在托盘</label>
            <p>下载继续在后台进行，从托盘可恢复窗口</p>
          </div>
          <Toggle
            checked={settings.closeToTray}
            onChange={(next) => update({ closeToTray: next })}
          />
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>完成后打开文件夹</label>
            <p>只对之后完成的任务生效</p>
          </div>
          <Toggle
            checked={settings.openFolderAfter}
            onChange={(next) => update({ openFolderAfter: next })}
          />
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>.zip 下载完成后自动解压</label>
            <p>自动安全解压到同级同名文件夹（自动拦截路径穿越）</p>
          </div>
          <Toggle checked={autoExtractZip} onChange={setAutoExtractZip} />
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>浏览器接管前先手动审核</label>
            <p>开启后，扩展自动捕获的网页下载会先暂停等待点「允许」；手动新建任务始终直接下载</p>
          </div>
          <Toggle
            checked={Boolean(settings.approveCapturedDownloads)}
            onChange={(next) => update({ approveCapturedDownloads: next })}
          />
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>完成时弹系统通知</label>
            <p>应用在后台或最小化到托盘时提醒；前台可见时不打扰</p>
          </div>
          <Toggle checked={notifyOnFinish} onChange={setNotifyOnFinish} />
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>完成时播放提示音</label>
            <p>下载完成一声轻提示，失败为低沉提示音；批量任务 2 秒内自动合并提醒</p>
          </div>
          <Toggle checked={soundOnFinish} onChange={setSoundOnFinish} />
        </div>

        <div className="setting-row inline">
          <div className="setting-copy">
            <label>临时免打扰（当前：{snoozeLabel}）</label>
            <p>暂停完成通知与提示音一段时间，不改动上方长期开关</p>
          </div>
          <div className="snooze-chips">
            {(
              [
                ["off", "关闭"],
                ["30m", "30 分钟"],
                ["1h", "1 小时"],
                ["8h", "8 小时"],
                ["restart", "本次运行"],
              ] as Array<[NotificationSnoozeMode, string]>
            ).map(([mode, label]) => (
              <button
                key={mode}
                type="button"
                className="drawer-tool-btn"
                onClick={() => {
                  setNotificationSnooze(mode);
                  setSnoozeLabel(getNotificationSnoozeLabel());
                  pushToast(
                    mode === "off" ? "已关闭免打扰" : `通知已临时免打扰（${label}）`,
                    "success",
                  );
                }}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
      </section>
      )}

      {show("rules") && (
        <>
          <QueueManager />
          <SiteRulesSection />
        </>
      )}

      {show("tools") && <UpdateSection />}

      {show("tools") && (
      <section className="settings-section" id="about-fluxdl">
        <div className="section-head">
          <span className="section-icon">
            <Info size={16} />
          </span>
          <div>
            <h2>关于 FluxDL</h2>
            <p>一个自己写的、没有广告的下载器。</p>
          </div>
        </div>
        <div className="about-grid">
          <div className="about-item">
            <span>应用版本</span>
            <strong>{appVersion ? `v${appVersion}` : "—"}</strong>
          </div>
          <div className="about-item">
            <span>引擎版本</span>
            <strong>{info?.version ?? "—"}</strong>
          </div>
          <div className="about-item">
            <span>运行平台</span>
            <strong>{info?.os ?? (isTauri ? "—" : "browser preview")}</strong>
          </div>
          <div className="about-item">
            <span>下载目录</span>
            <strong title={settings.saveDir}>{settings.saveDir}</strong>
          </div>
        </div>
        <div className="about-actions">
          <button className="ghost-button" onClick={() => backend.openPath(settings.saveDir)}>
            <FolderOpen size={14} />
            打开下载目录
          </button>
          <button
            className="ghost-button"
            onClick={() => {
              pushToast(
                `当前引擎 ${info?.version ?? "0.1.0"} · 全局限速 ${settings.globalSpeedLimit ? formatSpeed(settings.globalSpeedLimit) : "关闭"}`,
                "info",
              );
            }}
          >
            <HardDrive size={14} />
            引擎状态
          </button>
        </div>
      </section>
      )}

      <footer className="settings-footer">
        <span>FluxDL · 私人使用版本</span>
        <span>不做会员，不做限速套路。</span>
      </footer>
    </div>
  );
}
