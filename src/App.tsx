import { useEffect, useRef, useState } from "react";
import { Download } from "lucide-react";
import { useStore } from "./store";
import { backend } from "./lib/backend";
import { extractUrls, cx } from "./lib/format";
import { readSiteRules, saveSiteRules } from "./lib/siteRules";
import { applyAccent } from "./lib/theme";
import { enqueueFinishNotification } from "./lib/notify";
import { useQueueScheduler } from "./hooks/useQueueScheduler";
import { Titlebar } from "./components/Titlebar";
import { Sidebar } from "./components/Sidebar";
import { Toolbar } from "./components/Toolbar";
import { GlobalSpeedChart } from "./components/GlobalSpeedChart";
import { TaskList } from "./components/TaskList";
import { StatusBar } from "./components/StatusBar";
import { DetailDrawer } from "./components/DetailDrawer";
import { NewTaskModal } from "./components/NewTaskModal";
import { CommandPalette } from "./components/CommandPalette";
import { SettingsPage } from "./components/SettingsPage";
import { Toasts } from "./components/Toasts";
import { ClipboardOffer } from "./components/ClipboardOffer";
import { PowerActionBanner } from "./components/PowerActionBanner";
import { ConfirmDialog } from "./components/ConfirmDialog";
import { UpdateBanner } from "./components/UpdateBanner";
import { ApprovalBanner } from "./components/ApprovalBanner";
import { ProgressWindow } from "./components/ProgressWindow";

/** 独立订阅 tasks 同步 Windows 任务栏进度，避免每 500ms 触发整个 App 组件树重渲染。 */
function TaskbarProgressSync() {
  const tasks = useStore((s) => s.tasks);
  const lastTaskbarPctRef = useRef<number | null>(null);

  useEffect(() => {
    const active = tasks.filter(
      (t) => t.status === "downloading" || t.status === "connecting" || t.status === "queued",
    );
    let pct: number | null = null;
    if (active.length > 0) {
      let total = 0;
      let done = 0;
      for (const t of active) {
        if (t.totalBytes > 0) {
          total += t.totalBytes;
          done += Math.min(t.downloadedBytes, t.totalBytes);
        }
      }
      pct = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0;
    }
    if (pct !== lastTaskbarPctRef.current) {
      lastTaskbarPctRef.current = pct;
      void backend.setTaskbarProgress(pct, false);
    }
  }, [tasks]);

  return null;
}

export function App() {
  const view = useStore((s) => s.view);
  const theme = useStore((s) => s.theme);
  const accent = useStore((s) => s.accent);
  const uiScale = useStore((s) => s.uiScale);
  const direction = useStore((s) => s.direction);
  const setCommandOpen = useStore((s) => s.setCommandOpen);
  const setNewTaskOpen = useStore((s) => s.setNewTaskOpen);
  const [dragging, setDragging] = useState(false);

  // 队列调度器：按时启停 / 并发上限 / 失败重试（默认队列无约束时不干预）。
  useQueueScheduler();

  // Initial load + engine event stream.
  useEffect(() => {
    let alive = true;
    let unsubscribe: (() => void) | undefined;

    backend
      .getEngineOptions()
      .then((options) => {
        if (!alive) return;
        const backendRules = Array.isArray(options.siteRules) ? options.siteRules : [];
        const localRules = readSiteRules();
        let merged = options;
        if (backendRules.length > 0) {
          saveSiteRules(backendRules);
        } else if (localRules.length > 0) {
          merged = { ...options, siteRules: localRules };
          void backend.setEngineOptions(merged).catch(() => {});
        }
        useStore.getState().setSettings(merged);
        useStore.getState().setSettingsLoaded(true);
      })
      .catch((error) => {
        // 失败时保持 settingsLoaded=false，设置页会拒绝写回硬编码默认值
        if (alive) useStore.getState().pushToast(`读取设置失败：${error}`, "error");
      });

    backend
      .getTasks()
      .then(({ tasks, recoveredFromBackup }) => {
        if (!alive) return;
        const state = useStore.getState();
        state.setTasks(tasks);
        if (recoveredFromBackup) state.pushToast("已从备份恢复下载任务", "info");
      })
      .catch((error) => {
        if (alive) useStore.getState().pushToast(`读取任务列表失败：${error}`, "error");
      });

    backend
      .onEvent((event) => {
        const state = useStore.getState();
        if (event.type === "task") {
          const task = event.payload;
          const previous = state.tasks.find((t) => t.id === task.id);
          state.upsertTask(task);
          if (task.status === "completed" && previous && previous.status !== "completed") {
            state.pushToast(`下载完成：${task.filename}`, "success");
            if (state.autoExtractZip && /\.zip$/i.test(task.filename)) {
              void backend
                .extractZip(task.savePath)
                .then((dir) => state.pushToast(`已自动解压至：${dir}`, "success"))
                .catch((err) => state.pushToast(`自动解压失败：${String(err)}`, "error"));
            }
            if (state.settings.openFolderAfter) void backend.openPath(task.savePath);
            enqueueFinishNotification(task.filename, false, {
              notify: state.notifyOnFinish,
              sound: state.soundOnFinish,
            });
          }
          if (task.status === "failed" && previous && previous.status !== "failed") {
            const reason = task.error?.trim();
            const shortReason = reason
              ? reason.length > 72
                ? `${reason.slice(0, 72)}…`
                : reason
              : "";
            state.pushToast(
              shortReason ? `${task.filename} 下载失败：${shortReason}` : `${task.filename} 下载失败`,
              "error",
            );
            enqueueFinishNotification(task.filename, true, {
              notify: state.notifyOnFinish,
              sound: state.soundOnFinish,
            });
          }
        } else if (event.type === "removed") {
          state.removeTask(event.payload);
        } else if (event.type === "log") {
          state.appendLog(event.payload);
        } else if (event.type === "clipboardUrl") {
          state.setClipboardOffer(event.payload);
        }
      })
      .then((fn) => {
        if (alive) unsubscribe = fn;
        else fn();
      })
      .catch((error) => {
        if (alive) {
          useStore.getState().pushToast(`事件订阅失败，界面可能不会实时刷新：${error}`, "error");
        }
      });

    return () => {
      alive = false;
      unsubscribe?.();
    };
  }, []);

  // 启动检查更新：先取上次替换的结果（成功 / 已回滚），再延迟 4 秒静默查新版本。
  // 延迟是为了不和首屏任务加载抢带宽，失败也不打扰用户。
  useEffect(() => {
    void backend
      .takeStartupNotice()
      .then((notice) => {
        if (notice) useStore.getState().pushToast(notice, "info");
      })
      .catch(() => {});

    const timer = window.setTimeout(() => {
      void backend
        .checkAppUpdate(false)
        .then((result) => useStore.getState().setUpdateCheck(result))
        .catch(() => {});
    }, 4000);
    return () => window.clearTimeout(timer);
  }, []);

  // Apply theme (including the follow-system option).
  useEffect(() => {
    const media = window.matchMedia("(prefers-color-scheme: light)");
    const apply = () => {
      const actual = theme === "system" ? (media.matches ? "light" : "dark") : theme;
      document.documentElement.dataset.theme = actual;
      document.documentElement.style.colorScheme = actual;
    };
    apply();
    if (theme === "system") {
      media.addEventListener("change", apply);
      return () => media.removeEventListener("change", apply);
    }
  }, [theme]);

  // Apply custom accent preset / imported theme (OKLab derived, WCAG-safe for both themes).
  useEffect(() => {
    applyAccent(accent);
  }, [accent]);

  // 无障碍：界面缩放作用于整个外壳（Chromium/WebView2 支持 zoom，200% 不裁切）。
  useEffect(() => {
    document.documentElement.style.zoom = String(uiScale);
  }, [uiScale]);

  // RTL：dir 作用于根元素，所有逻辑属性（inset-inline / margin-inline / text-align:start）自动镜像。
  useEffect(() => {
    document.documentElement.dir = direction;
  }, [direction]);

  // Global shortcuts + 屏蔽 WebView2 浏览器原生快捷键穿帮。
  useEffect(() => {
    const focusSearch = () => {
      const search = document.querySelector<HTMLInputElement>(
        'input[aria-label="查找任务"], input[aria-label="搜索任务"]',
      );
      if (search) {
        search.focus();
        search.select();
        return true;
      }
      return false;
    };

    const onKey = (event: KeyboardEvent) => {
      const mod = event.ctrlKey || event.metaKey;
      const key = event.key.toLowerCase();
      const target = event.target as HTMLElement | null;
      const typing =
        target?.tagName === "INPUT" ||
        target?.tagName === "TEXTAREA" ||
        target?.isContentEditable;
      const state = useStore.getState();

      // 屏蔽浏览器刷新/打印/保存网页/网页查找/历史前进后退等 WebView2 原生快捷键
      if (
        event.key === "F5" ||
        event.key === "F3" ||
        (mod && (key === "r" || key === "p" || key === "s" || key === "g")) ||
        (event.altKey && (event.key === "ArrowLeft" || event.key === "ArrowRight"))
      ) {
        event.preventDefault();
        return;
      }

      if (mod && key === "f") {
        event.preventDefault();
        if (!state.commandOpen && !state.confirmDialog) {
          focusSearch();
        }
        return;
      }

      if (mod && key === "k") {
        event.preventDefault();
        setCommandOpen(!state.commandOpen);
      } else if (mod && key === "n" && !typing) {
        event.preventDefault();
        setNewTaskOpen(true);
      } else if (mod && (event.key === "=" || event.key === "+")) {
        // Ctrl+= / Ctrl++：放大（无障碍缩放）
        event.preventDefault();
        state.setUiScale(Math.min(2, state.uiScale + 0.25));
      } else if (mod && event.key === "-") {
        event.preventDefault();
        state.setUiScale(Math.max(1, state.uiScale - 0.25));
      } else if (mod && event.key === "0") {
        event.preventDefault();
        state.setUiScale(1);
      } else if (event.key === "/" && !typing && !state.commandOpen && !state.confirmDialog) {
        // /：聚焦搜索框（与工具栏 aria-label 一致）
        if (focusSearch()) event.preventDefault();
      } else if (
        event.code === "Space" &&
        state.view === "tasks" &&
        !typing &&
        target?.tagName !== "BUTTON" &&
        target?.tagName !== "A" &&
        target?.tagName !== "SELECT" &&
        !state.commandOpen &&
        !state.newTaskOpen &&
        !state.progressId &&
        !state.confirmDialog
      ) {
        // 空格：切换当前选中或列表焦点任务的 暂停/继续/重试（仅任务页生效，不抢按钮与设置页滚动）
        const id = state.selectedId ?? state.focusedId;
        if (!id) return;
        const task = state.tasks.find((t) => t.id === id);
        if (!task || task.status === "completed") return;
        event.preventDefault();
        const active =
          task.status === "downloading" ||
          task.status === "connecting" ||
          task.status === "queued";
        const action = active
          ? backend.pause(id)
          : task.pendingApproval
            ? backend.approve(id)
            : task.status === "failed"
              ? backend.retry(id)
              : backend.resume(id);
        void action.catch((e) => state.pushToast(String(e), "error"));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [setCommandOpen, setNewTaskOpen]);

  // 屏蔽 WebView2 浏览器原生右键菜单（后退/刷新/打印/检查），仅在输入框或划选文本时放行复制粘贴。
  useEffect(() => {
    const onContextMenu = (event: MouseEvent) => {
      const target = event.target as HTMLElement | null;
      const editable =
        target?.tagName === "INPUT" ||
        target?.tagName === "TEXTAREA" ||
        Boolean(target?.isContentEditable);
      if (editable) return;
      const selectedText = window.getSelection()?.toString().trim() ?? "";
      if (selectedText.length > 0) return;
      event.preventDefault();
    };
    window.addEventListener("contextmenu", onContextMenu);
    return () => window.removeEventListener("contextmenu", onContextMenu);
  }, []);

  // 全局粘贴链接（Ctrl+V）：在非输入态且无模态窗打开时，直接识别剪贴板中的 http(s) 链接并预填到新建弹窗。
  useEffect(() => {
    const onPaste = (event: ClipboardEvent) => {
      const target = event.target as HTMLElement | null;
      const typing =
        target?.tagName === "INPUT" ||
        target?.tagName === "TEXTAREA" ||
        target?.isContentEditable;
      if (typing) return;
      const state = useStore.getState();
      if (
        state.newTaskOpen ||
        state.commandOpen ||
        state.confirmDialog ||
        state.progressId
      ) {
        return;
      }
      const text =
        event.clipboardData?.getData("text/plain") ||
        event.clipboardData?.getData("text") ||
        "";
      if (!text.trim()) return;
      const urls = extractUrls(text);
      if (urls.length > 0) {
        event.preventDefault();
        const unique = Array.from(new Set(urls));
        setNewTaskOpen(true, unique.join("\n"));
      } else if (state.view === "tasks") {
        state.pushToast("剪贴板中没有识别到可下载的 http(s) 链接", "info");
      }
    };
    window.addEventListener("paste", onPaste);
    return () => window.removeEventListener("paste", onPaste);
  }, [setNewTaskOpen]);

  // Drag & drop links (or text files containing links).
  useEffect(() => {
    let depth = 0;
    const hasDragData = (event: DragEvent) =>
      Boolean(event.dataTransfer?.types?.includes("Files")) ||
      Boolean(event.dataTransfer?.types?.includes("text/plain")) ||
      Boolean(event.dataTransfer?.types?.includes("text/uri-list"));

    const onEnter = (event: DragEvent) => {
      if (!hasDragData(event)) return;
      event.preventDefault();
      depth += 1;
      setDragging(true);
    };
    const onOver = (event: DragEvent) => {
      if (!hasDragData(event)) return;
      event.preventDefault();
    };
    const onLeave = (event: DragEvent) => {
      if (!hasDragData(event)) return;
      depth = Math.max(0, depth - 1);
      if (depth === 0) setDragging(false);
    };
    const onDrop = async (event: DragEvent) => {
      event.preventDefault();
      depth = 0;
      setDragging(false);
      const dt = event.dataTransfer;
      if (!dt) return;
      const text = dt.getData("text/uri-list") || dt.getData("text/plain");
      let urls = extractUrls(text);
      if (!urls.length && dt.files.length) {
        for (const file of Array.from(dt.files)) {
          const textLike =
            file.type.startsWith("text/") ||
            /\.(txt|csv|json|md|url)$/i.test(file.name);
          if (textLike) {
            try {
              urls = urls.concat(extractUrls(await file.text()));
            } catch {
              // ignore unreadable file
            }
          }
        }
      }
      if (urls.length) {
        const unique = Array.from(new Set(urls));
        setNewTaskOpen(true, unique.join("\n"));
      } else {
        useStore.getState().pushToast("没有从拖入内容中找到 http(s) 链接", "error");
      }
    };

    window.addEventListener("dragenter", onEnter);
    window.addEventListener("dragover", onOver);
    window.addEventListener("dragleave", onLeave);
    window.addEventListener("drop", onDrop);
    return () => {
      window.removeEventListener("dragenter", onEnter);
      window.removeEventListener("dragover", onOver);
      window.removeEventListener("dragleave", onLeave);
      window.removeEventListener("drop", onDrop);
    };
  }, [setNewTaskOpen]);

  return (
    <div className={cx("app", dragging && "is-dragging")}>
      {/* 屏幕阅读器：跳过重复的标题栏/侧栏，直达主内容 */}
      <a className="skip-link" href="#main-content">跳到主内容</a>
      <Titlebar />
      <Toolbar />
      <div className="shell shell-idm">
        <Sidebar />
        <main className="main main-idm" id="main-content" tabIndex={-1}>
          {view === "settings" ? (
            <SettingsPage />
          ) : (
            <>
              <ApprovalBanner />
              <UpdateBanner />
              <GlobalSpeedChart />
              <div className="list-scroll list-scroll-idm">
                <TaskList />
              </div>
            </>
          )}
        </main>
      </div>
      <StatusBar />
      <DetailDrawer />
      <ProgressWindow />
      <NewTaskModal />
      <CommandPalette />
      <Toasts />
      <ClipboardOffer />
      <PowerActionBanner />
      <ConfirmDialog />
      <TaskbarProgressSync />
      {dragging && (
        <div className="drop-overlay">
          <div className="drop-card">
            <div className="drop-icon">
              <Download size={30} />
            </div>
            <h2>松开即可添加下载</h2>
            <p>支持链接文本、.txt / .csv 列表文件</p>
          </div>
        </div>
      )}
    </div>
  );
}
