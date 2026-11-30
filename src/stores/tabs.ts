import { create } from "zustand";

export interface Tab {
  id: string;
  connId: string;
}

interface TabsState {
  tabs: Tab[];
  activeId: string | null;
  /** 打开新标签（同一连接可开多个会话，与 Xshell 一致） */
  open: (connId: string) => void;
  close: (id: string) => void;
  /** 连接被删除时关闭它的所有标签 */
  closeByConn: (connId: string) => void;
  activate: (id: string) => void;
  activateIndex: (index: number) => void;
  cycle: (delta: 1 | -1) => void;
}

let seq = 0;

export const useTabs = create<TabsState>((set, get) => ({
  tabs: [],
  activeId: null,

  open: (connId) => {
    const tab = { id: `tab-${++seq}`, connId };
    set((s) => ({ tabs: [...s.tabs, tab], activeId: tab.id }));
  },

  close: (id) =>
    set((s) => {
      const idx = s.tabs.findIndex((t) => t.id === id);
      if (idx < 0) return s;
      const tabs = s.tabs.filter((t) => t.id !== id);
      // 关闭当前标签时激活右侧（没有则左侧）的标签
      const activeId = s.activeId === id ? (tabs[idx] ?? tabs[idx - 1])?.id ?? null : s.activeId;
      return { tabs, activeId };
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
}));
