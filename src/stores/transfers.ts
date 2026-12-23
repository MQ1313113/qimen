// SFTP 传输队列：所有会话共用一个列表，按会话过滤显示。
import { Channel } from "@tauri-apps/api/core";
import { create } from "zustand";

import { errorMessage, sftpApi, type OnExists, type TransferDirection, type TransferEvent, type TransferFailure } from "../lib/ipc";

export type TransferStatus = "queued" | "running" | "done" | "error" | "cancelled";

export interface Transfer {
  id: string;
  sessionId: string;
  direction: TransferDirection;
  local: string;
  remote: string;
  onExists: OnExists;
  status: TransferStatus;
  transferred: number;
  total: number;
  filesDone: number;
  filesSkipped: number;
  /** 传文件夹时没传成的有几个（别的照传了）。failed 是其中前若干个和各自的原因 */
  filesFailed: number;
  failed: TransferFailure[];
  /** 没有照原样传的地方（没跟进去的链接、跳过的特殊文件） */
  notes: string[];
  totalFiles: number;
  current: string;
  /** 字节/秒（近 1 秒窗口） */
  speed: number;
  error: string | null;
  startedAt: number;
  finishedAt: number | null;
}

/** 会话 ID 是「窗格 ID:这次连接的随机串」：断线重连后会话 ID 换了，窗格 ID 不变 */
export const paneOf = (sessionId: string) => sessionId.split(":")[0];

/** 同时进行的传输数；SFTP 本身已并发多块，再多只会互相抢带宽 */
const MAX_RUNNING = 2;

interface TransfersState {
  items: Transfer[];
  enqueue: (t: Pick<Transfer, "sessionId" | "direction" | "local" | "remote" | "onExists">) => void;
  cancel: (id: string) => void;
  remove: (id: string) => void;
  /** 清掉这个窗格名下已经结束的（包括断线之前那几次连接留下的） */
  clearFinished: (pane: string) => void;
  /** 会话结束：取消它的传输 */
  cancelSession: (sessionId: string) => void;
  /** 某个会话的传输完成后触发（刷新目录用） */
  onFinished: (fn: (t: Transfer) => void) => () => void;
}

let seq = 0;
const listeners = new Set<(t: Transfer) => void>();

export const useTransfers = create<TransfersState>((set, get) => {
  const patch = (id: string, p: Partial<Transfer>) =>
    set((s) => ({ items: s.items.map((t) => (t.id === id ? { ...t, ...p } : t)) }));

  async function run(t: Transfer) {
    patch(t.id, { status: "running", startedAt: Date.now() });
    let lastBytes = 0;
    let lastAt = Date.now();
    const progress = new Channel<TransferEvent>();
    progress.onmessage = (e) => {
      switch (e.type) {
        case "start":
          patch(t.id, { total: e.totalBytes, totalFiles: e.totalFiles });
          break;
        case "progress": {
          const now = Date.now();
          const dt = now - lastAt;
          const prev = get().items.find((x) => x.id === t.id);
          let speed = prev?.speed ?? 0;
          if (dt >= 500) {
            speed = ((e.transferred - lastBytes) * 1000) / dt;
            lastBytes = e.transferred;
            lastAt = now;
          }
          patch(t.id, { transferred: e.transferred, total: e.totalBytes, current: e.current, filesDone: e.filesDone, speed });
          break;
        }
        case "done":
          patch(t.id, {
            status: "done",
            transferred: e.transferred,
            filesDone: e.filesDone,
            filesSkipped: e.filesSkipped,
            filesFailed: e.filesFailed ?? 0,
            failed: e.failed ?? [],
            notes: e.notes ?? [],
            finishedAt: Date.now(),
            speed: 0,
          });
          finish(t.id);
          break;
        case "error":
          patch(t.id, { status: "error", error: e.message, transferred: e.transferred, finishedAt: Date.now(), speed: 0 });
          finish(t.id);
          break;
        case "cancelled":
          patch(t.id, { status: "cancelled", finishedAt: Date.now(), speed: 0 });
          finish(t.id);
          break;
      }
    };
    try {
      await sftpApi.transfer(t.sessionId, t.id, t.direction, t.local, t.remote, t.onExists, progress);
    } catch (e) {
      patch(t.id, { status: "error", error: errorMessage(e), finishedAt: Date.now() });
      finish(t.id);
    }
  }

  function finish(id: string) {
    const t = get().items.find((x) => x.id === id);
    if (t) for (const fn of listeners) fn(t);
    pump();
  }

  /** 启动排队中的任务，直到达到并发上限 */
  function pump() {
    const { items } = get();
    const running = items.filter((t) => t.status === "running").length;
    for (const t of items.filter((t) => t.status === "queued").slice(0, Math.max(0, MAX_RUNNING - running))) run(t);
  }

  return {
    items: [],

    enqueue: (t) => {
      const item: Transfer = {
        ...t,
        id: `tr-${Date.now().toString(36)}-${++seq}`,
        status: "queued",
        transferred: 0,
        total: 0,
        filesDone: 0,
        filesSkipped: 0,
        filesFailed: 0,
        failed: [],
        notes: [],
        totalFiles: 0,
        current: "",
        speed: 0,
        error: null,
        startedAt: 0,
        finishedAt: null,
      };
      set((s) => ({ items: [...s.items, item] }));
      pump();
    },

    cancel: (id) => {
      const t = get().items.find((x) => x.id === id);
      if (!t) return;
      if (t.status === "queued") {
        patch(id, { status: "cancelled", finishedAt: Date.now() });
      } else if (t.status === "running") {
        sftpApi.cancel(id).catch(() => {});
        // 后端会推 cancelled 事件；这里先标记避免重复点击
        patch(id, { status: "cancelled", finishedAt: Date.now() });
        pump();
      }
    },

    remove: (id) => set((s) => ({ items: s.items.filter((t) => t.id !== id) })),

    clearFinished: (pane) =>
      set((s) => ({
        items: s.items.filter((t) => paneOf(t.sessionId) !== pane || t.status === "queued" || t.status === "running"),
      })),

    cancelSession: (sessionId) => {
      for (const t of get().items.filter((t) => t.sessionId === sessionId && (t.status === "queued" || t.status === "running")))
        get().cancel(t.id);
    },

    onFinished: (fn) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
  };
});
