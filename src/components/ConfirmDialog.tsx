import { useEffect, useRef } from "react";
import { AlertTriangle, HelpCircle } from "lucide-react";
import { useStore } from "../store";
import { useFocusTrap } from "../hooks/useFocusTrap";

/**
 * 统一应用内确认弹窗：
 * - 替代原生 window.confirm，严格跟随应用深浅色主题与字体体系
 * - 支持 Esc / 点击遮罩取消、焦点陷阱（useFocusTrap）
 */
export function ConfirmDialog() {
  const dialog = useStore((s) => s.confirmDialog);
  const resolveConfirm = useStore((s) => s.resolveConfirm);
  const cardRef = useRef<HTMLDivElement>(null);

  useFocusTrap(Boolean(dialog), cardRef);

  useEffect(() => {
    if (!dialog) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        resolveConfirm(false);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [dialog, resolveConfirm]);

  if (!dialog) return null;

  return (
    <div
      className="confirm-dialog-backdrop"
      role="alertdialog"
      aria-modal="true"
      aria-label={dialog.title}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) resolveConfirm(false);
      }}
    >
      <div ref={cardRef} className="confirm-dialog-card">
        <div className={`confirm-dialog-head${dialog.danger ? " is-danger" : ""}`}>
          {dialog.danger ? <AlertTriangle size={18} /> : <HelpCircle size={18} />}
          <h3>{dialog.title}</h3>
        </div>
        <p className="confirm-dialog-body">{dialog.message}</p>
        <div className="confirm-dialog-actions">
          <button
            type="button"
            className="ghost-button"
            onClick={() => resolveConfirm(false)}
          >
            {dialog.cancelText ?? "取消"}
          </button>
          <button
            type="button"
            className={dialog.danger ? "confirm-danger-btn" : "primary-button"}
            onClick={() => resolveConfirm(true)}
          >
            {dialog.confirmText ?? "确定"}
          </button>
        </div>
      </div>
    </div>
  );
}
