// 多终端广播：把一条命令（撰写栏）或正在敲的键（同步键盘输入）发给多个终端。
//
// 每个终端窗格挂载时登记一个「发送口」；广播就是对范围内每个已连接的窗格各调一次它的发送口，
// 直接写进各自的 SSH 会话，不经过别的终端的输入处理，所以不会来回转发。
import { create } from "zustand";

import { useTabs, type Tab } from "../../stores/tabs";

/** 发给谁：当前窗格 / 当前标签的所有窗格 / 所有终端 */
export type Scope = "pane" | "tab" | "all";

interface Sender {
  send: (data: string) => void;
  connected: () => boolean;
}

const senders = new Map<string, Sender>();

/** 终端窗格挂载时登记；返回注销函数 */
export function registerSender(paneId: string, s: Sender): () => void {
  senders.set(paneId, s);
  return () => {
    if (senders.get(paneId) === s) senders.delete(paneId);
  };
}

interface BroadcastState {
  /** 撰写栏是否打开 */
  open: boolean;
  scope: Scope;
  /** 同步键盘输入：在一个终端里敲的键同时发给范围内的其他终端 */
  live: boolean;
  /** 撰写栏里写了一半没发的命令：撰写栏关掉（Esc、切到数据库标签）再打开还在；发出去之后清空 */
  draft: string;
  /** 撰写栏发过的命令（新的在后，最多 50 条）：↑ ↓ 翻。只在内存里——命令里可能带着密码，不落盘 */
  sent: string[];
  noteSent: (command: string) => void;
  setOpen: (open: boolean) => void;
  setScope: (scope: Scope) => void;
  setLive: (live: boolean) => void;
  setDraft: (draft: string) => void;
}

export const useBroadcast = create<BroadcastState>((set) => ({
  open: false,
  scope: "tab",
  live: false,
  draft: "",
  setDraft: (draft) => set({ draft }),
  sent: [],
  noteSent: (command) => set((s) => ({ sent: [...s.sent.filter((x) => x !== command), command].slice(-50) })),
  // 撰写栏关掉时一定停止同步：不能让用户在看不到开关的情况下还在往别的终端发东西
  setOpen: (open) => set(open ? { open } : { open, live: false }),
  setScope: (scope) => set((s) => ({ scope, live: scope === "pane" ? false : s.live })),
  setLive: (live) => set((s) => ({ live: live && s.scope !== "pane" })),
}));

const terminalPanes = (t: Tab) => Object.keys(t.panes).filter((id) => senders.has(id));

/** 范围内的终端窗格（包含 `paneId` 自己） */
export function panesInScope(scope: Scope, paneId: string): string[] {
  const tabs = useTabs.getState().tabs;
  if (scope === "pane") return senders.has(paneId) ? [paneId] : [];
  if (scope === "tab") {
    const t = tabs.find((x) => paneId in x.panes);
    return t ? terminalPanes(t) : [];
  }
  return tabs.flatMap(terminalPanes);
}

/** 当前标签里获得焦点的窗格 */
export function focusedPaneId(): string | null {
  const { tabs, activeId } = useTabs.getState();
  return tabs.find((t) => t.id === activeId)?.focusedPane ?? null;
}

export const isConnected = (paneId: string) => senders.get(paneId)?.connected() ?? false;

/** 发给这些窗格里已连接的那些；返回实际发到了几个 */
export function sendToPanes(paneIds: string[], data: string): number {
  let n = 0;
  for (const id of paneIds) {
    const s = senders.get(id);
    if (s?.connected()) {
      s.send(data);
      n++;
    }
  }
  return n;
}

/**
 * 是不是终端自己回给程序的应答（不是用户敲的）。
 *
 * 远端程序会向终端提问（设备属性、光标位置…），xterm 的回答和键盘输入走同一个出口。
 * 这些回答只对提问的那个会话有意义，广播出去会在别的终端里变成一串乱码，所以要挑出来不转发：
 * 设备属性 / 状态 / 光标位置报告、焦点进出、OSC 和 DCS 应答、鼠标上报。
 */
export function isTerminalReport(data: string): boolean {
  // eslint-disable-next-line no-control-regex
  return /^\x1b\[[?>=]?[\d;]*[cRn]$|^\x1b\[[IO]$|^\x1b\][^\x07\x1b]*(\x07|\x1b\\)$|^\x1bP|^\x1b\[<[\d;]+[Mm]$|^\x1b\[M/.test(data);
}

/** 用户在 `paneId` 里敲了键：开着同步时转发给范围内的其他终端 */
export function broadcastFrom(paneId: string, data: string): void {
  const { live, scope } = useBroadcast.getState();
  if (!live || scope === "pane" || isTerminalReport(data)) return;
  sendToPanes(
    panesInScope(scope, paneId).filter((id) => id !== paneId),
    data,
  );
}

/** 多行文本 → 发给终端的字节：每行后面跟一个回车（不管原文是 \n 还是 \r\n，末尾多余的空行去掉） */
export function toWire(text: string): string {
  return text.replace(/\r\n?/g, "\n").replace(/\n+$/, "").split("\n").join("\r") + "\r";
}

// 供界面测试直接验证判断规则（没有前端单元测试框架）
if (import.meta.env.DEV) (window as unknown as Record<string, unknown>).__QIMEN_BROADCAST__ = { isTerminalReport, toWire };
