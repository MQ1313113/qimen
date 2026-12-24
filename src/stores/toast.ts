// 全局提示（右下角的轻提示）：成功 / 失败 / 普通信息。
// 原来操作失败只在底栏留一行红色的小字（6 秒就没了），成功基本无声——用户不知道「成没成」。
import { create } from "zustand";

export type ToastKind = "success" | "error" | "info";

export interface ToastAction {
  label: string;
  run: () => void;
}

export interface ToastItem {
  id: number;
  kind: ToastKind;
  text: string;
  action?: ToastAction;
  /** 自动消失的毫秒数；0 = 不自动消失（要用户自己点掉） */
  ttl: number;
}

interface ToastState {
  items: ToastItem[];
  push: (kind: ToastKind, text: string, opts?: { action?: ToastAction; ttl?: number }) => number;
  dismiss: (id: number) => void;
  clear: () => void;
}

let seq = 0;
/** 同时最多留几条：再多就把最旧的挤掉 */
const MAX = 4;
const TTL: Record<ToastKind, number> = { success: 3200, info: 4000, error: 8000 };
/** 带「撤销」的提示留得久一点，来得及点 */
export const UNDO_TTL = 10_000;

export const useToast = create<ToastState>((set) => ({
  items: [],
  push: (kind, text, opts) => {
    const id = ++seq;
    set((s) => {
      const next = [...s.items.filter((t) => t.text !== text || t.kind !== kind), { id, kind, text, action: opts?.action, ttl: opts?.ttl ?? TTL[kind] }];
      return { items: next.slice(-MAX) };
    });
    return id;
  },
  dismiss: (id) => set((s) => ({ items: s.items.filter((t) => t.id !== id) })),
  clear: () => set({ items: [] }),
}));

const push = (kind: ToastKind) => (text: string, opts?: { action?: ToastAction; ttl?: number }) => useToast.getState().push(kind, text, opts);

export const toastSuccess = push("success");
export const toastError = push("error");
export const toastInfo = push("info");
