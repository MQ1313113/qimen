import { create } from "zustand";

import type { OpenTarget } from "../lib/ipc";
import { useSettings } from "./settings";

/** 标签上显示的会话状态 */
export type TabStatus = "idle" | "connecting" | "connected" | "closed";

export interface Tab {
  id: string;
  /** 已保存连接的 ID；快速连接为 null */
  connId: string | null;
  /** 快速连接的目标（connId 为 null 时有效） */
  adhoc?: Extract<OpenTarget, { type: "adhoc" }>;
  status: TabStatus;
}

interface TabsState {
  tabs: Tab[];
  activeId: string | null;
  /** 打开新标签（同一连接可开多个会话，与 Xshell 一致） */
  open: (connId: string) => void;
  openAdhoc: (target: Extract<OpenTarget, { type: "adhoc" }>) => void;
  close: (id: string) => void;
  /** 连接被删除时关闭它的所有标签 */
  closeByConn: (connId: string) => void;
  activate: (id: string) => void;
  activateIndex: (index: number) => void;
  cycle: (delta: 1 | -1) => void;
  setStatus: (id: string, status: TabStatus) => void;
  /** 快速连接保存为正式连接后，标签关联到新连接 */
  bindConnection: (id: string, connId: string) => void;
  /** 等待用户确认关闭的标签（已连接的会话关闭前需确认） */
  confirmCloseId: string | null;
  /** 请求关闭：已连接的先弹确认，否则直接关闭 */
  requestClose: (id: string) => void;
  cancelClose: () => void;
}

let seq = 0;
const newId = () => `tab-${Date.now().toString(36)}-${++seq}`;

export const useTabs = create<TabsState>((set, get) => ({
  tabs: [],
  activeId: null,

  open: (connId) => {
    const tab: Tab = { id: newId(), connId, status: "idle" };
    set((s) => ({ tabs: [...s.tabs, tab], activeId: tab.id }));
  },

  openAdhoc: (adhoc) => {
    const tab: Tab = { id: newId(), connId: null, adhoc, status: "idle" };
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
    for (const t of get().tabs.filter((t) => t.connId === connId)) get().close(t.id);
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

  setStatus: (id, status) =>
    set((s) => ({ tabs: s.tabs.map((t) => (t.id === id && t.status !== status ? { ...t, status } : t)) })),

  confirmCloseId: null,
  requestClose: (id) => {
    const t = get().tabs.find((x) => x.id === id);
    if (t?.status === "connected" && useSettings.getState().terminal.confirmClose) set({ confirmCloseId: id });
    else get().close(id);
  },
  cancelClose: () => set({ confirmCloseId: null }),

  bindConnection: (id, connId) =>
    set((s) => ({ tabs: s.tabs.map((t) => (t.id === id ? { ...t, connId, adhoc: undefined } : t)) })),
}));
