import { useCallback, useEffect, useRef, useState } from "react";
import { Clipboard, Download, Loader2, X, Settings2 } from "lucide-react";
import { useStore } from "../store";
import { backend } from "../lib/backend";
import { cx, isMediaUrl } from "../lib/format";
import { matchSiteRule, readSiteRules } from "../lib/siteRules";

const AUTO_DISMISS_MS = 12_000;
const EXIT_MS = 180;

export function ClipboardOffer() {
  const url = useStore((s) => s.clipboardOffer);
  const setOffer = useStore((s) => s.setClipboardOffer);
  const settings = useStore((s) => s.settings);
  const setNewTaskOpen = useStore((s) => s.setNewTaskOpen);
  const pushToast = useStore((s) => s.pushToast);
  const [busy, setBusy] = useState(false);
  const [exiting, setExiting] = useState(false);

  const remainingRef = useRef<number>(AUTO_DISMISS_MS);
  const startedAtRef = useRef<number>(0);
  const timerRef = useRef<number | null>(null);
  const exitTimerRef = useRef<number | null>(null);

  const clearTimers = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    if (exitTimerRef.current !== null) {
      window.clearTimeout(exitTimerRef.current);
      exitTimerRef.current = null;
    }
  }, []);

  const dismissSmooth = useCallback(() => {
    clearTimers();
    setExiting(true);
    exitTimerRef.current = window.setTimeout(() => {
      setExiting(false);
      setOffer(null);
    }, EXIT_MS);
  }, [clearTimers, setOffer]);

  const startTimer = useCallback(() => {
    if (busy) return;
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    startedAtRef.current = Date.now();
    timerRef.current = window.setTimeout(dismissSmooth, remainingRef.current);
  }, [busy, dismissSmooth]);

  const pauseTimer = useCallback(() => {
    if (timerRef.current === null) return;
    window.clearTimeout(timerRef.current);
    timerRef.current = null;
    const elapsed = Date.now() - startedAtRef.current;
    remainingRef.current = Math.max(1500, remainingRef.current - elapsed);
  }, []);

  useEffect(() => {
    if (!url) {
      clearTimers();
      setExiting(false);
      return;
    }
    setExiting(false);
    remainingRef.current = AUTO_DISMISS_MS;
    startTimer();
    return clearTimers;
  }, [url, startTimer, clearTimers]);

  if (!url) return null;

  const kind = isMediaUrl(url) ? "media" : "http";

  const quickAdd = async () => {
    clearTimers();
    setBusy(true);
    try {
      const rule = matchSiteRule(url, readSiteRules());
      const result = await backend.addTasks([url], kind, {
        saveDir: settings.saveDir,
        connections: kind === "media" ? 1 : (rule?.connections ?? settings.connections),
        speedLimit: rule?.speedLimit ?? null,
        referer: rule?.referer || null,
        userAgent: rule?.userAgent || null,
      });
      if (result.tasks.length) {
        pushToast("已加入下载队列", "success");
        setOffer(null);
      } else {
        const message = result.errors[0] ?? "添加失败";
        // 0.3.6：页面链接被提前拦截时返回的是可操作指引，不是下载失败。
        // 用 info 呈现，避免用户以为又出现了一个报错任务。
        const isGuidance =
          message.includes("请在浏览器扩展") ||
          message.includes("无法整页解析") ||
          message.includes("不解析这类页面");
        pushToast(message, isGuidance ? "info" : "error");
      }
    } catch (error) {
      pushToast(String(error), "error");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className={cx("clipboard-offer", exiting && "is-exiting")}
      onMouseEnter={pauseTimer}
      onMouseLeave={startTimer}
    >
      <span className="clipboard-offer-icon">
        <Clipboard size={15} />
      </span>
      <div className="clipboard-offer-body">
        <span className="clipboard-offer-title">检测到剪贴板链接</span>
        <span className="clipboard-offer-url" title={url}>
          {url}
        </span>
      </div>
      <div className="clipboard-offer-actions">
        <button className="primary-button small" onClick={quickAdd} disabled={busy}>
          {busy ? <Loader2 size={13} className="spin" /> : <Download size={13} />}
          下载
        </button>
        <button
          className="ghost-button small"
          onClick={() => {
            clearTimers();
            setNewTaskOpen(true, url);
            setOffer(null);
          }}
          title="打开新建下载并预填链接"
        >
          <Settings2 size={13} />
          选项
        </button>
        <button
          className="icon-button"
          onClick={dismissSmooth}
          aria-label="忽略"
          title="忽略"
        >
          <X size={14} />
        </button>
      </div>
    </div>
  );
}
