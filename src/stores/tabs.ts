import { create } from "zustand";

import type { OpenTarget } from "../lib/ipc";
import { noteOpened } from "../lib/recent";
import { useConnections } from "./connections";
import { useSettings } from "./settings";

/** 标签 / 窗格上显示的会话状态 */
export type TabStatus = "idle" | "connecting" | "connected" | "closed";

export type Adhoc = Extract<OpenTarget, { type: "adhoc" }>;

/** 一个窗格 = 一个终端会话 */
export interface Pane {
  id: string;
  /** 已保存连接的 ID；快速连接为 null */
  connId: string | null;
  adhoc?: Adhoc;
  status: TabStatus;
}

/** 分屏布局：二叉树，叶子是窗格 */
export type Layout =
  | { type: "leaf"; paneId: string }
  | { type: "split"; dir: "row" | "col"; ratio: number; a: Layout; b: Layout };

export interface Tab {
  id: string;
  /** 标签代表的连接（第一个窗格的连接）；快速连接为 null */
  connId: string | null;
  adhoc?: Adhoc;
  panes: Record<string, Pane>;
  layout: Layout;
  focusedPane: string;
}

/** 会话恢复用的快照（存 localStorage）：只存标签的结构和连接，不存任何输出 */
export type LayoutTemplate = { type: "leaf"; i: number } | { type: "split"; dir: "row" | "col"; ratio: number; a: LayoutTemplate; b: LayoutTemplate };
export interface TabsSnapshot {
  v: 1;
  activeIndex: number;
  tabs: { connIds: string[]; layout: LayoutTemplate }[];
}

const SNAP_KEY = "qimen.tabs.snapshot";

function templateOf(layout: Layout, order: string[]): LayoutTemplate {
  if (layout.type === "leaf") return { type: "leaf", i: order.indexOf(layout.paneId) };
  return { type: "split", dir: layout.dir, ratio: layout.ratio, a: templateOf(layout.a, order), b: templateOf(layout.b, order) };
}

function layoutOf(t: LayoutTemplate, ids: string[]): Layout {
  if (t.type === "leaf") return { type: "leaf", paneId: ids[t.i] };
  return { type: "split", dir: t.dir, ratio: t.ratio, a: layoutOf(t.a, ids), b: layoutOf(t.b, ids) };
}

interface TabsState {
  tabs: Tab[];
  activeId: string | null;
  /**
   * 打开连接。SSH：每次开一个新标签（同一连接可开多个会话，与 Xshell 一致）。
   * 数据库 / Redis：已经开着就切过去——后端一个连接只有一个会话，开两个标签的话它们共用这一个，
   * 关掉其中一个，另一个就断了
   */
  open: (connId: string) => void;
  openAdhoc: (target: Adhoc) => void;
  close: (id: string) => void;
  /** 连接被删除时关闭它的所有标签 / 窗格 */
  closeByConn: (connId: string) => void;
  activate: (id: string) => void;
  activateIndex: (index: number) => void;
  cycle: (delta: 1 | -1) => void;
  /** 更新窗格状态（paneId）；标签状态由窗格汇总 */
  setStatus: (paneId: string, status: TabStatus) => void;
  /** 快速连接保存为正式连接后，窗格（及标签）关联到新连接 */
  bindConnection: (paneId: string, connId: string) => void;
  /** 等待用户确认关闭的标签（已连接的会话关闭前需确认） */
  confirmCloseId: string | null;
  /** 请求关闭标签：有已连接窗格时先弹确认，否则直接关闭 */
  requestClose: (id: string) => void;
  cancelClose: () => void;
  /** 等待用户确认的「一次关多个」（关闭其他 / 左侧 / 右侧 / 全部）：要关的标签 */
  confirmCloseMany: string[] | null;
  /** 一次关多个标签：其中有还连着的 SSH 会话时只问一次，否则直接关 */
  requestCloseMany: (ids: string[]) => void;
  /** 一次关多个（不再问）；当前标签也在其中时，切到原位置右边最近的、没有就左边最近的 */
  closeMany: (ids: string[]) => void;
  /** 再开一个同样的标签（同一连接的新会话），放在它右边 */
  duplicateTab: (id: string) => void;
  /** 标签左移 / 右移一格（⌘1–9 按的是这个顺序） */
  moveTab: (id: string, delta: 1 | -1) => void;
  /** 把标签拖到第 index 个位置（0 起，拖完之后的最终位置） */
  moveTabTo: (id: string, index: number) => void;

  /** 把窗格一分为二：row = 左右并排（新窗格在右），col = 上下（新窗格在下）；新窗格复用同一连接 */
  splitPane: (paneId: string, dir: "row" | "col") => void;
  /** 把另一个标签整个并进来，放在 paneId 的右边 / 下边；会话原样搬过来，不重连 */
  mergeTab: (paneId: string, sourceTabId: string, dir: "row" | "col") => void;
  /** 把窗格拆出去，成为独立标签（会话原样搬过去） */
  detachPane: (paneId: string) => void;
  /** 关闭窗格；最后一个窗格关闭时关闭整个标签 */
  closePane: (paneId: string) => void;
  /** 等待用户确认关闭的窗格（会话还连着） */
  confirmClosePaneId: string | null;
  /**
   * 请求关闭窗格（点窗格上的叉、⌘W）：会话还连着时先问一句——和关标签是同一回事，都会把会话断掉。
   * 标签里只剩这一个窗格时就是关标签（走标签的那套确认）
   */
  requestClosePane: (paneId: string) => void;
  focusPane: (paneId: string) => void;
  /** 当前标签里按顺序切到下一个 / 上一个窗格 */
  cycleFocus: (delta: 1 | -1) => void;
  setRatio: (tabId: string, path: number[], ratio: number) => void;

  /** 当前打开的标签 → 快照（只含已保存的连接；快速连接的密码可能没存，不恢复） */
  snapshot: () => TabsSnapshot | null;
  /** 按快照重建标签（新的窗格 / 标签 ID，连接保持不变，挂载后自动重连） */
  restore: (snap: TabsSnapshot) => void;
}

/** 读取上次的快照；没有或格式不对时返回 null */
export function loadSnapshot(): TabsSnapshot | null {
  try {
    const v = JSON.parse(localStorage.getItem(SNAP_KEY) ?? "null") as TabsSnapshot | null;
    if (!v || v.v !== 1 || !Array.isArray(v.tabs)) return null;
    return v;
  } catch {
    return null;
  }
}

export function clearSnapshot() {
  localStorage.removeItem(SNAP_KEY);
}

let seq = 0;
const newId = (prefix: string) => `${prefix}-${Date.now().toString(36)}-${++seq}`;

/**
 * 关标签之前要不要多问一句。标签里的视图（数据库）在这里登记：返回要提醒的话，没有要提醒的返回 null。
 * 和「SSH 会话还连着」是两回事：那条跟着设置里的「关闭前确认」走，这条不管设置都要问（丢的是用户没提交的修改）
 */
const closeGuards = new Map<string, () => string | null>();
export function setCloseGuard(tabId: string, guard: (() => string | null) | null) {
  if (guard) closeGuards.set(tabId, guard);
  else closeGuards.delete(tabId);
}
export function closeWarning(tabId: string): string | null {
  return closeGuards.get(tabId)?.() ?? null;
}

/** 标签状态：任一窗格已连接即已连接；否则任一连接中；否则关闭 / 空闲 */
export function tabStatus(t: Tab): TabStatus {
  const list = Object.values(t.panes);
  if (list.some((p) => p.status === "connected")) return "connected";
  if (list.some((p) => p.status === "connecting")) return "connecting";
  if (list.some((p) => p.status === "closed")) return "closed";
  return "idle";
}

export function paneOrder(layout: Layout): string[] {
  return layout.type === "leaf" ? [layout.paneId] : [...paneOrder(layout.a), ...paneOrder(layout.b)];
}

function replaceLeaf(layout: Layout, paneId: string, next: Layout): Layout {
  if (layout.type === "leaf") return layout.paneId === paneId ? next : layout;
  return { ...layout, a: replaceLeaf(layout.a, paneId, next), b: replaceLeaf(layout.b, paneId, next) };
}

/** 删除叶子；其兄弟节点上提一层 */
function removeLeaf(layout: Layout, paneId: string): Layout | null {
  if (layout.type === "leaf") return layout.paneId === paneId ? null : layout;
  const a = removeLeaf(layout.a, paneId);
  const b = removeLeaf(layout.b, paneId);
  if (!a) return b;
  if (!b) return a;
  return { ...layout, a, b };
}

function setRatioAt(layout: Layout, path: number[], ratio: number): Layout {
  if (layout.type !== "split") return layout;
  if (path.length === 0) return { ...layout, ratio };
  const [head, ...rest] = path;
  return head === 0 ? { ...layout, a: setRatioAt(layout.a, rest, ratio) } : { ...layout, b: setRatioAt(layout.b, rest, ratio) };
}

function makeTab(connId: string | null, adhoc?: Adhoc): Tab {
  const pane: Pane = { id: newId("pane"), connId, adhoc, status: "idle" };
  return { id: newId("tab"), connId, adhoc, panes: { [pane.id]: pane }, layout: { type: "leaf", paneId: pane.id }, focusedPane: pane.id };
}

export const useTabs = create<TabsState>((set, get) => {
  const findTab = (paneId: string) => get().tabs.find((t) => paneId in t.panes);
  const patchTab = (id: string, f: (t: Tab) => Tab) => set((s) => ({ tabs: s.tabs.map((t) => (t.id === id ? f(t) : t)) }));

  return {
    tabs: [],
    activeId: null,

    open: (connId) => {
      noteOpened(connId);
      const kind = useConnections.getState().connections.find((c) => c.id === connId)?.kind;
      if (kind && kind !== "ssh") {
        const existing = get().tabs.find((t) => t.connId === connId);
        if (existing) return set({ activeId: existing.id });
      }
      const tab = makeTab(connId);
      set((s) => ({ tabs: [...s.tabs, tab], activeId: tab.id }));
    },

    openAdhoc: (adhoc) => {
      const tab = makeTab(null, adhoc);
      set((s) => ({ tabs: [...s.tabs, tab], activeId: tab.id }));
    },

    close: (id) =>
      set((s) => {
        const idx = s.tabs.findIndex((t) => t.id === id);
        if (idx < 0) return s;
        const tabs = s.tabs.filter((t) => t.id !== id);
        // 关闭当前标签时激活右侧（没有则左侧）的标签
        const activeId = s.activeId === id ? ((tabs[idx] ?? tabs[idx - 1])?.id ?? null) : s.activeId;
        return { tabs, activeId, confirmCloseId: s.confirmCloseId === id ? null : s.confirmCloseId };
      }),

    closeByConn: (connId) => {
      for (const t of get().tabs) {
        for (const p of Object.values(t.panes)) if (p.connId === connId) get().closePane(p.id);
      }
    },

    activate: (id) => set({ activeId: id }),

    activateIndex: (index) => {
      const { tabs } = get();
      // 与浏览器一致：⌘9 总是最后一个标签
      const t = index === 8 ? tabs[tabs.length - 1] : tabs[index];
      if (t) set({ activeId: t.id });
    },

    cycle: (delta) => {
      const { tabs, activeId } = get();
      if (tabs.length === 0) return;
      const idx = tabs.findIndex((t) => t.id === activeId);
      set({ activeId: tabs[(idx + delta + tabs.length) % tabs.length].id });
    },

    setStatus: (paneId, status) => {
      const t = findTab(paneId);
      if (!t || t.panes[paneId].status === status) return;
      patchTab(t.id, (tab) => ({ ...tab, panes: { ...tab.panes, [paneId]: { ...tab.panes[paneId], status } } }));
    },

    confirmCloseId: null,
    requestClose: (id) => {
      const t = get().tabs.find((x) => x.id === id);
      const live = !!t && tabStatus(t) === "connected" && useSettings.getState().terminal.confirmClose;
      if (t && (live || closeWarning(id))) set({ confirmCloseId: id });
      else get().close(id);
    },
    cancelClose: () => set({ confirmCloseId: null, confirmCloseMany: null, confirmClosePaneId: null }),

    duplicateTab: (id) =>
      set((s) => {
        const idx = s.tabs.findIndex((t) => t.id === id);
        if (idx < 0) return s;
        const src = s.tabs[idx];
        const tab = makeTab(src.connId, src.adhoc);
        const tabs = [...s.tabs];
        tabs.splice(idx + 1, 0, tab);
        return { tabs, activeId: tab.id };
      }),

    moveTab: (id, delta) =>
      set((s) => {
        const idx = s.tabs.findIndex((t) => t.id === id);
        const to = idx + delta;
        if (idx < 0 || to < 0 || to >= s.tabs.length) return s;
        const tabs = [...s.tabs];
        [tabs[idx], tabs[to]] = [tabs[to], tabs[idx]];
        return { tabs };
      }),

    moveTabTo: (id, index) =>
      set((s) => {
        const idx = s.tabs.findIndex((t) => t.id === id);
        if (idx < 0) return s;
        const to = Math.max(0, Math.min(s.tabs.length - 1, index));
        if (to === idx) return s;
        const tabs = [...s.tabs];
        const [tab] = tabs.splice(idx, 1);
        tabs.splice(to, 0, tab);
        return { tabs };
      }),

    confirmCloseMany: null,
    requestCloseMany: (ids) => {
      const want = new Set(ids);
      const targets = get().tabs.filter((t) => want.has(t.id));
      if (targets.length === 0) return;
      // 只有一个时和点叉号完全一样
      if (targets.length === 1) return get().requestClose(targets[0].id);
      const live = targets.some((t) => tabStatus(t) === "connected") && useSettings.getState().terminal.confirmClose;
      const unsaved = targets.some((t) => closeWarning(t.id));
      if (live || unsaved) set({ confirmCloseMany: targets.map((t) => t.id), confirmCloseId: null });
      else get().closeMany(ids);
    },
    closeMany: (ids) =>
      set((s) => {
        const gone = new Set(ids);
        const tabs = s.tabs.filter((t) => !gone.has(t.id));
        if (tabs.length === s.tabs.length) return { confirmCloseMany: null };
        let activeId = s.activeId;
        if (activeId === null || gone.has(activeId)) {
          const idx = s.tabs.findIndex((t) => t.id === s.activeId);
          const right = s.tabs.slice(idx + 1).find((t) => !gone.has(t.id));
          const left = [...s.tabs.slice(0, Math.max(idx, 0))].reverse().find((t) => !gone.has(t.id));
          activeId = (right ?? left)?.id ?? null;
        }
        return { tabs, activeId, confirmCloseMany: null, confirmCloseId: s.confirmCloseId && gone.has(s.confirmCloseId) ? null : s.confirmCloseId };
      }),

    bindConnection: (paneId, connId) => {
      const t = findTab(paneId);
      if (!t) return;
      patchTab(t.id, (tab) => ({
        ...tab,
        connId: tab.connId ?? connId,
        adhoc: tab.connId ? tab.adhoc : undefined,
        panes: { ...tab.panes, [paneId]: { ...tab.panes[paneId], connId, adhoc: undefined } },
      }));
    },

    splitPane: (paneId, dir) => {
      const t = findTab(paneId);
      if (!t) return;
      const src = t.panes[paneId];
      const pane: Pane = { id: newId("pane"), connId: src.connId, adhoc: src.adhoc, status: "idle" };
      patchTab(t.id, (tab) => ({
        ...tab,
        panes: { ...tab.panes, [pane.id]: pane },
        layout: replaceLeaf(tab.layout, paneId, {
          type: "split",
          dir,
          ratio: 0.5,
          a: { type: "leaf", paneId },
          b: { type: "leaf", paneId: pane.id },
        }),
        focusedPane: pane.id,
      }));
    },

    confirmClosePaneId: null,
    requestClosePane: (paneId) => {
      const t = findTab(paneId);
      if (!t) return;
      if (Object.keys(t.panes).length < 2) return get().requestClose(t.id);
      const live = t.panes[paneId].status === "connected" && useSettings.getState().terminal.confirmClose;
      if (live) set({ confirmClosePaneId: paneId });
      else get().closePane(paneId);
    },

    closePane: (paneId) => {
      const t = findTab(paneId);
      if (!t) return;
      const layout = removeLeaf(t.layout, paneId);
      if (!layout) {
        get().close(t.id);
        return;
      }
      const order = paneOrder(layout);
      patchTab(t.id, (tab) => {
        const panes = { ...tab.panes };
        delete panes[paneId];
        const first = tab.panes[order[0]];
        return {
          ...tab,
          panes,
          layout,
          focusedPane: tab.focusedPane === paneId ? order[0] : tab.focusedPane,
          // 标签代表的连接跟随剩下的第一个窗格
          connId: first?.connId ?? tab.connId,
          adhoc: first?.adhoc,
        };
      });
    },

    mergeTab: (paneId, sourceTabId, dir) => {
      const target = findTab(paneId);
      const source = get().tabs.find((t) => t.id === sourceTabId);
      if (!target || !source || target.id === source.id) return;
      set((s) => ({
        tabs: s.tabs
          .filter((t) => t.id !== source.id)
          .map((t) =>
            t.id !== target.id
              ? t
              : {
                  ...t,
                  panes: { ...t.panes, ...source.panes },
                  layout: replaceLeaf(t.layout, paneId, {
                    type: "split",
                    dir,
                    ratio: 0.5,
                    a: { type: "leaf", paneId },
                    b: source.layout,
                  }),
                  focusedPane: source.focusedPane,
                },
          ),
        activeId: target.id,
        confirmCloseId: s.confirmCloseId === source.id ? null : s.confirmCloseId,
      }));
    },

    detachPane: (paneId) => {
      const t = findTab(paneId);
      if (!t || Object.keys(t.panes).length < 2) return;
      const layout = removeLeaf(t.layout, paneId);
      if (!layout) return;
      const pane = t.panes[paneId];
      const order = paneOrder(layout);
      const fresh: Tab = {
        id: newId("tab"),
        connId: pane.connId,
        adhoc: pane.adhoc,
        panes: { [paneId]: pane },
        layout: { type: "leaf", paneId },
        focusedPane: paneId,
      };
      set((s) => {
        const idx = s.tabs.findIndex((x) => x.id === t.id);
        const tabs = s.tabs.map((x) => {
          if (x.id !== t.id) return x;
          const panes = { ...x.panes };
          delete panes[paneId];
          const first = x.panes[order[0]];
          return { ...x, panes, layout, focusedPane: x.focusedPane === paneId ? order[0] : x.focusedPane, connId: first?.connId ?? x.connId, adhoc: first?.adhoc };
        });
        tabs.splice(idx + 1, 0, fresh);
        return { tabs, activeId: fresh.id };
      });
    },

    focusPane: (paneId) => {
      const t = findTab(paneId);
      if (t && t.focusedPane !== paneId) patchTab(t.id, (tab) => ({ ...tab, focusedPane: paneId }));
    },

    cycleFocus: (delta) => {
      const t = get().tabs.find((x) => x.id === get().activeId);
      if (!t) return;
      const order = paneOrder(t.layout);
      if (order.length < 2) return;
      const idx = order.indexOf(t.focusedPane);
      patchTab(t.id, (tab) => ({ ...tab, focusedPane: order[(idx + delta + order.length) % order.length] }));
    },

    setRatio: (tabId, path, ratio) => patchTab(tabId, (tab) => ({ ...tab, layout: setRatioAt(tab.layout, path, ratio) })),

    snapshot: () => {
      const { tabs, activeId } = get();
      const out: TabsSnapshot["tabs"] = [];
      for (const t of tabs) {
        const order = paneOrder(t.layout);
        const connIds = order.map((id) => t.panes[id]?.connId ?? null);
        // 有快速连接（或连接已删除）的标签不存：恢复时连不上，还会丢标签
        if (connIds.some((c) => !c)) continue;
        out.push({ connIds: connIds as string[], layout: templateOf(t.layout, order) });
      }
      if (out.length === 0) return null;
      const activeIndex = tabs.findIndex((t) => t.id === activeId);
      return { v: 1, activeIndex: Math.max(0, activeIndex), tabs: out };
    },

    restore: (snap) => {
      const tabs: Tab[] = snap.tabs.map((t) => {
        const panes: Record<string, Pane> = {};
        const ids = t.connIds.map((connId) => {
          const p: Pane = { id: newId("pane"), connId, status: "idle" };
          panes[p.id] = p;
          return p.id;
        });
        return { id: newId("tab"), connId: t.connIds[0] ?? null, panes, layout: layoutOf(t.layout, ids), focusedPane: ids[0] };
      });
      if (tabs.length === 0) return;
      set({ tabs, activeId: tabs[Math.min(snap.activeIndex, tabs.length - 1)]?.id ?? null });
    },
  };
});

// ---------------- 会话恢复：把打开的标签记下来 ----------------

let saveTimer: ReturnType<typeof setTimeout> | undefined;
useTabs.subscribe(() => {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    if (!useSettings.getState().terminal.restoreSessions) {
      clearSnapshot();
      return;
    }
    const snap = useTabs.getState().snapshot();
    if (snap) localStorage.setItem(SNAP_KEY, JSON.stringify(snap));
    else localStorage.removeItem(SNAP_KEY);
  }, 300);
});
