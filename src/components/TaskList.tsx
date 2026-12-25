import { useMemo, useEffect, useState, useRef, useCallback } from "react";
import { useStore, sortTasks, taskMatchesFilter } from "../store";
import { backend } from "../lib/backend";
import { queueOfTask } from "../lib/queues";
import type { Task, TaskStatus } from "../lib/types";
import { TaskRow } from "./TaskRow";
import { TaskTable } from "./TaskTable";
import { EmptyState } from "./EmptyState";
import { ContextMenu } from "./ContextMenu";
import { BatchActionBar } from "./BatchActionBar";
import { useTaskContextMenu } from "../hooks/useTaskContextMenu";
import { useDragReorder } from "../hooks/useDragReorder";

const GROUPS: Array<{ label: string; statuses: TaskStatus[] }> = [
  { label: "进行中", statuses: ["downloading", "connecting", "queued"] },
  { label: "已暂停", statuses: ["paused"] },
  { label: "失败了", statuses: ["failed"] },
  { label: "已完成", statuses: ["completed"] },
];

export function TaskList() {
  const tasks = useStore((s) => s.tasks);
  const filter = useStore((s) => s.filter);
  const query = useStore((s) => s.query);
  const sort = useStore((s) => s.sort);
  const selectedId = useStore((s) => s.selectedId);
  const focusedId = useStore((s) => s.focusedId);
  const select = useStore((s) => s.select);
  const setFocus = useStore((s) => s.setFocus);
  const pushToast = useStore((s) => s.pushToast);
  const compact = useStore((s) => s.compact);
  const viewMode = useStore((s) => s.viewMode);
  const queues = useStore((s) => s.queues);
  const queueFilter = useStore((s) => s.queueFilter);
  const manualOrder = useStore((s) => s.manualOrder);
  const { menu, openMenu, close, items } = useTaskContextMenu();

  const menuNode = menu ? (
    <ContextMenu x={menu.x} y={menu.y} items={items} onClose={close} label={`${menu.task.filename} 操作`} />
  ) : null;

  const [multiSelected, setMultiSelected] = useState<Set<string>>(() => new Set());
  const anchorRef = useRef<string | null>(null);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    const matched = tasks.filter((task) => {
      if (queueFilter && queueOfTask(queues, task.id) !== queueFilter) return false;
      if (!taskMatchesFilter(task, filter)) return false;
      if (!q) return true;
      return (
        task.filename.toLowerCase().includes(q) ||
        task.url.toLowerCase().includes(q) ||
        task.domain.toLowerCase().includes(q)
      );
    });
    return sortTasks(matched, sort, manualOrder);
  }, [tasks, filter, query, sort, manualOrder, queues, queueFilter]);

  // 剔除已不存在或被筛选隐藏的多选 ID
  const visibleMultiIds = useMemo(() => {
    if (multiSelected.size === 0) return [] as string[];
    const visible = new Set(filtered.map((t) => t.id));
    return [...multiSelected].filter((id) => visible.has(id));
  }, [multiSelected, filtered]);

  const clearMulti = useCallback(() => {
    setMultiSelected(new Set());
  }, []);

  const selectAllVisible = useCallback(() => {
    setMultiSelected(new Set(filtered.map((t) => t.id)));
  }, [filtered]);

  /** IDM 直觉：单击仅高亮选中行，不弹遮罩抽屉，方便紧接着操作顶部工具栏或快捷键。 */
  const handleRowSelect = useCallback(
    (id: string, event?: React.MouseEvent) => {
      const isCtrl = Boolean(event && (event.ctrlKey || event.metaKey));
      const isShift = Boolean(event && event.shiftKey);

      if (isShift) {
        const ids = filtered.map((t) => t.id);
        const anchor = anchorRef.current ?? focusedId ?? selectedId ?? id;
        const from = ids.indexOf(anchor);
        const to = ids.indexOf(id);
        if (from >= 0 && to >= 0) {
          const [lo, hi] = from <= to ? [from, to] : [to, from];
          setMultiSelected(new Set(ids.slice(lo, hi + 1)));
          setFocus(id);
          return;
        }
      }

      if (isCtrl) {
        setMultiSelected((prev) => {
          const next = new Set(prev);
          const base = focusedId ?? selectedId;
          if (next.size === 0 && base && base !== id) {
            next.add(base);
          }
          if (next.has(id)) next.delete(id);
          else next.add(id);
          return next;
        });
        anchorRef.current = id;
        setFocus(id);
        return;
      }

      if (multiSelected.size > 0) {
        setMultiSelected(new Set());
      }
      anchorRef.current = id;
      setFocus(id);
    },
    [filtered, focusedId, selectedId, multiSelected.size, setFocus],
  );

  /** IDM 直觉：双击已完成任务直接打开文件，未完成任务打开详情与进度面板。 */
  const handleRowOpen = useCallback(
    (task: Task) => {
      setFocus(task.id);
      if (task.status === "completed") {
        void backend.openFile(task.savePath).catch((err) => pushToast(String(err), "error"));
      } else {
        select(task.id);
      }
    },
    [pushToast, select, setFocus],
  );

  // 拖拽重排：把当前可见顺序里的两个 id 换位，写入持久化顺序并切到手动排序。
  // 只有「按状态分组」的视图（recent 且无搜索）不接受拖拽——分组由状态决定，手动排序无意义。
  const grouped = sort === "recent" && !query.trim();
  const canDrag = !grouped;
  const onReorder = (dragId: string, overId: string) => {
    if (dragId === overId) return;
    const ids = filtered.map((t) => t.id);
    const from = ids.indexOf(dragId);
    const to = ids.indexOf(overId);
    if (from < 0 || to < 0) return;
    ids.splice(from, 1);
    ids.splice(to, 0, dragId);
    useStore.getState().reorderTasks(ids);
  };
  const { rowProps, dragOverId, draggingId } = useDragReorder({ enabled: canDrag, onReorder });

  // 键盘导航：↑/↓ 移动选中行，Enter 按 IDM 直觉打开文件/详情，Delete 移出选中任务（保留磁盘文件）。
  // 输入框、命令面板、新建弹窗、确认弹窗、详情抽屉、独立进度窗或右键菜单打开时不接管。
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.isContentEditable)) return;
      const state = useStore.getState();
      if (
        state.commandOpen ||
        state.newTaskOpen ||
        state.confirmDialog ||
        state.progressId ||
        state.selectedId
      ) {
        return;
      }
      if (document.querySelector(".context-menu")) return;
      const nav = ["ArrowDown", "ArrowUp", "Home", "End"];
      if (nav.includes(e.key)) {
        const ids = filtered.map((t) => t.id);
        if (ids.length === 0) return;
        e.preventDefault();
        const cur = state.focusedId ?? state.selectedId;
        const at = cur ? ids.indexOf(cur) : -1;
        let next = at;
        if (e.key === "Home") next = 0;
        else if (e.key === "End") next = ids.length - 1;
        else if (e.key === "ArrowDown") next = at < 0 ? 0 : Math.min(ids.length - 1, at + 1);
        else next = at < 0 ? ids.length - 1 : Math.max(0, at - 1);
        state.setFocus(ids[next]);
        window.requestAnimationFrame(() => {
          document
            .querySelector(".is-focused")
            ?.scrollIntoView({ block: "nearest" });
        });
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a") {
        if (filtered.length > 0) {
          e.preventDefault();
          setMultiSelected(new Set(filtered.map((t) => t.id)));
        }
        return;
      }
      if (e.key === "Escape") {
        setMultiSelected((prev) => (prev.size > 0 ? new Set() : prev));
        return;
      }
      if (e.key === "Delete") {
        const targets = visibleMultiIds.length > 0 ? visibleMultiIds : state.focusedId ? [state.focusedId] : [];
        if (targets.length === 0) return;
        e.preventDefault();
        void (async () => {
          if (targets.length > 1) {
            const ok = await state.askConfirm({
              title: `移出 ${targets.length} 个选中任务？`,
              message: "仅从下载列表移出，已下载到本地的文件不会被删除。",
              confirmText: "移出任务",
              danger: true,
            });
            if (!ok) return;
          }
          try {
            for (const id of targets) {
              await backend.remove(id, false);
            }
            setMultiSelected(new Set());
            state.pushToast(
              targets.length > 1
                ? `已移出 ${targets.length} 个任务（文件保留）`
                : "已移出选中任务（文件保留）",
              "info",
            );
          } catch (err) {
            state.pushToast(String(err), "error");
          }
        })();
        return;
      }
      if (e.key === "Enter") {
        const id = state.focusedId;
        if (!id) return;
        const task = filtered.find((t) => t.id === id);
        if (!task) return;
        e.preventDefault();
        handleRowOpen(task);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [filtered, visibleMultiIds, handleRowOpen]);

  if (tasks.length === 0) {
    return <EmptyState mode="empty" />;
  }

  if (filtered.length === 0) {
    return query.trim() ? (
      <EmptyState mode="search" query={query.trim()} />
    ) : (
      <EmptyState mode="filter" />
    );
  }

  const batchBar = (
    <BatchActionBar
      selectedIds={visibleMultiIds}
      totalCount={filtered.length}
      onSelectAll={selectAllVisible}
      onClear={clearMulti}
    />
  );

  if (viewMode === "table") {
    return (
      <>
        <TaskTable
          tasks={filtered}
          selectedId={selectedId}
          multiSelected={multiSelected}
          focusedId={focusedId}
          onSelect={handleRowSelect}
          onOpen={handleRowOpen}
          onContextMenu={openMenu}
          rowProps={rowProps}
          dragOverId={dragOverId}
          draggingId={draggingId}
        />
        {batchBar}
        {menuNode}
      </>
    );
  }

  if (!grouped) {
    return (
      <div className="task-list">
        {filtered.map((task) => (
          <TaskRow
            key={task.id}
            task={task}
            compact={compact}
            selected={selectedId === task.id}
            multiSelected={multiSelected.has(task.id)}
            focused={focusedId === task.id}
            onSelect={(event) => handleRowSelect(task.id, event)}
            onOpen={() => handleRowOpen(task)}
            onContextMenu={openMenu}
            {...rowProps(task.id)}
            isDragOver={dragOverId === task.id}
            isDragging={draggingId === task.id}
          />
        ))}
        {batchBar}
        {menuNode}
      </div>
    );
  }

  return (
    <div className="task-list grouped">
      {GROUPS.map((group) => {
        const items = filtered.filter((task) => group.statuses.includes(task.status));
        if (items.length === 0) return null;
        return (
          <section className="task-group" key={group.label}>
            <div className="group-head">
              <span className="group-label">{group.label}</span>
              <span className="group-count">{items.length}</span>
              <span className="group-rule" />
            </div>
            {items.map((task) => (
              <TaskRow
                key={task.id}
                task={task}
                compact={compact}
                selected={selectedId === task.id}
                multiSelected={multiSelected.has(task.id)}
                focused={focusedId === task.id}
                onSelect={(event) => handleRowSelect(task.id, event)}
                onOpen={() => handleRowOpen(task)}
                onContextMenu={openMenu}
              />
            ))}
          </section>
        );
      })}
      {batchBar}
      {menuNode}
    </div>
  );
}
