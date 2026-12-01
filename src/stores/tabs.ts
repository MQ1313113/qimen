import { create } from "zustand";

import type { OpenTarget } from "../lib/ipc";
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

interface TabsState {
  tabs: Tab[];
  activeId: string | null;
  /** 打开新标签（同一连接可开多个会话，与 Xshell 一致） */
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

  /** 把窗格一分为二：row = 左右并排（新窗格在右），col = 上下（新窗格在下）；新窗格复用同一连接 */
  splitPane: (paneId: string, dir: "row" | "col") => void;
  /** 把另一个标签整个并进来，放在 paneId 的右边 / 下边；会话原样搬过来，不重连 */
  mergeTab: (paneId: string, sourceTabId: string, dir: "row" | "col") => void;
  /** 把窗格拆出去，成为独立标签（会话原样搬过去） */
  detachPane: (paneId: string) => void;
  /** 关闭窗格；最后一个窗格关闭时关闭整个标签 */
  closePane: (paneId: string) => void;
  focusPane: (paneId: string) => void;
  /** 当前标签里按顺序切到下一个 / 上一个窗格 */
  cycleFocus: (delta: 1 | -1) => void;
  setRatio: (tabId: string, path: number[], ratio: number) => void;
}

let seq = 0;
const newId = (prefix: string) => `${prefix}-${Date.now().toString(36)}-${++seq}`;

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
      if (t && tabStatus(t) === "connected" && useSettings.getState().terminal.confirmClose) set({ confirmCloseId: id });
      else get().close(id);
    },
    cancelClose: () => set({ confirmCloseId: null }),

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
  };
});
