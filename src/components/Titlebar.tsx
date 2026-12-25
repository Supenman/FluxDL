import { useEffect, useState } from "react";
import { useStore } from "../store";
import { Logo } from "./Logo";
import { MenuBar } from "./MenuBar";
import {
  Minus,
  Square,
  Copy,
  X,
  Sun,
  Moon,
  Monitor,
} from "lucide-react";
import { backend, isTauri, windowControls } from "../lib/backend";
import pkg from "../../package.json";

export function Titlebar() {
  const theme = useStore((s) => s.theme);
  const setTheme = useStore((s) => s.setTheme);
  const pushToast = useStore((s) => s.pushToast);
  const [appVersion, setAppVersion] = useState<string>(pkg.version);
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    let alive = true;
    backend
      .appVersionInfo()
      .then((info) => {
        if (alive && info?.appVersion) {
          setAppVersion(info.appVersion.replace(/^v/i, ""));
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    const syncMax = () => {
      void windowControls
        .isMaximized()
        .then((val) => {
          if (alive) setMaximized(val);
        })
        .catch(() => {});
    };
    syncMax();
    window.addEventListener("resize", syncMax);
    return () => {
      alive = false;
      window.removeEventListener("resize", syncMax);
    };
  }, []);

  const cycleTheme = () => {
    setTheme(theme === "dark" ? "light" : theme === "light" ? "system" : "dark");
  };

  const themeIcon =
    theme === "dark" ? <Moon size={14} /> : theme === "light" ? <Sun size={14} /> : <Monitor size={14} />;
  const themeLabel =
    theme === "dark" ? "深色模式" : theme === "light" ? "浅色模式" : "跟随系统";

  const guard = (fn: () => Promise<void>) => async () => {
    if (!isTauri) {
      pushToast("预览模式下窗口控制不可用，请运行 Tauri 桌面端", "info");
      return;
    }
    await fn();
  };

  return (
    <header className="titlebar" data-tauri-drag-region>
      <div className="titlebar-brand" data-tauri-drag-region>
        <Logo size={18} />
        <span className="brand-name">FluxDL</span>
        <span className="brand-version">{appVersion}</span>
      </div>
      <span className="titlebar-sep" aria-hidden="true" />
      <MenuBar inline />
      <div className="titlebar-drag" data-tauri-drag-region />
      <div className="titlebar-actions">
        {isTauri ? (
          <span className="engine-chip" title="内置 Rust 多连接下载引擎已就绪">
            <span className="live-dot" />
            本地引擎
          </span>
        ) : (
          <span className="preview-chip">预览模式</span>
        )}
        <button
          className="icon-button theme-button"
          onClick={cycleTheme}
          title={`${themeLabel}，点击切换`}
          aria-label="切换主题"
        >
          {themeIcon}
          <span className="theme-label">{themeLabel}</span>
        </button>
        <div className="window-controls">
          <button
            className="window-button"
            onClick={guard(() => windowControls.minimize())}
            aria-label="最小化"
            title="最小化"
          >
            <Minus size={14} />
          </button>
          <button
            className="window-button"
            onClick={guard(async () => {
              await windowControls.toggleMaximize();
              setMaximized(await windowControls.isMaximized());
            })}
            aria-label={maximized ? "还原窗口" : "最大化"}
            title={maximized ? "还原" : "最大化"}
          >
            {maximized ? <Copy size={12} /> : <Square size={12} />}
          </button>
          <button
            className="window-button close"
            onClick={guard(() => windowControls.close())}
            aria-label="关闭"
            title="关闭"
          >
            <X size={15} />
          </button>
        </div>
      </div>
    </header>
  );
}
