import { memo, useCallback, useEffect, useRef, useState } from "react";
import { CheckCircle2, AlertTriangle, Info, X } from "lucide-react";
import { useStore } from "../store";
import type { Toast } from "../store";
import { cx } from "../lib/format";

/** 按提示类型和字数自适应停留时长：短提示干净利落，错误/长文案多留阅读时间。 */
function adaptiveDurationMs(toast: Toast): number {
  const len = toast.message.length;
  if (toast.tone === "error") {
    return Math.min(7000, Math.max(4500, 3200 + len * 60));
  }
  return Math.min(4500, Math.max(2500, 1800 + len * 65));
}

const EXIT_MS = 180;

const ToastItem = memo(function ToastItem({
  toast,
  dismiss,
}: {
  toast: Toast;
  dismiss: (id: string) => void;
}) {
  const [exiting, setExiting] = useState(false);
  const remainingRef = useRef<number>(adaptiveDurationMs(toast));
  const startedAtRef = useRef<number>(0);
  const closeTimerRef = useRef<number | null>(null);
  const exitTimerRef = useRef<number | null>(null);
  const closingRef = useRef(false);

  const clearTimers = useCallback(() => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
    if (exitTimerRef.current !== null) {
      window.clearTimeout(exitTimerRef.current);
      exitTimerRef.current = null;
    }
  }, []);

  const triggerClose = useCallback(() => {
    if (closingRef.current) return;
    closingRef.current = true;
    clearTimers();
    setExiting(true);
    exitTimerRef.current = window.setTimeout(() => {
      dismiss(toast.id);
    }, EXIT_MS);
  }, [clearTimers, dismiss, toast.id]);

  const startTimer = useCallback(() => {
    if (closingRef.current) return;
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
    }
    startedAtRef.current = Date.now();
    closeTimerRef.current = window.setTimeout(triggerClose, remainingRef.current);
  }, [triggerClose]);

  const pauseTimer = useCallback(() => {
    if (closingRef.current || closeTimerRef.current === null) return;
    window.clearTimeout(closeTimerRef.current);
    closeTimerRef.current = null;
    const elapsed = Date.now() - startedAtRef.current;
    remainingRef.current = Math.max(700, remainingRef.current - elapsed);
  }, []);

  useEffect(() => {
    startTimer();
    return clearTimers;
  }, [startTimer, clearTimers]);

  const Icon =
    toast.tone === "success"
      ? CheckCircle2
      : toast.tone === "error"
        ? AlertTriangle
        : Info;

  return (
    <div
      className={cx("toast", `toast-${toast.tone}`, exiting && "is-exiting")}
      onMouseEnter={pauseTimer}
      onMouseLeave={startTimer}
    >
      <Icon size={15} className="toast-icon" />
      <span>{toast.message}</span>
      <button className="toast-close" onClick={triggerClose} aria-label="关闭提示">
        <X size={12} />
      </button>
    </div>
  );
});

export const Toasts = memo(function Toasts() {
  const toasts = useStore((s) => s.toasts);
  const dismiss = useStore((s) => s.dismissToast);

  return (
    <div className="toast-stack" role="status" aria-live="polite" aria-atomic="false">
      {toasts.map((toast) => (
        <ToastItem key={toast.id} toast={toast} dismiss={dismiss} />
      ))}
    </div>
  );
});
