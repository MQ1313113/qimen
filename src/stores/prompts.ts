// 连接过程中后端发来的提问（主机指纹、密码、口令、OTP），按会话排队，由对应标签显示。
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";

import { sshApi, type Answer, type PromptEvent } from "../lib/ipc";

interface PromptsState {
  queue: PromptEvent[];
  answer: (id: string, answer: Answer) => Promise<void>;
  /** 会话结束时丢弃它尚未回答的提问 */
  dropSession: (sessionId: string) => void;
}

export const usePrompts = create<PromptsState>((set) => ({
  queue: [],
  answer: async (id, answer) => {
    set((s) => ({ queue: s.queue.filter((p) => p.id !== id) }));
    await sshApi.answer(id, answer).catch(() => false);
  },
  dropSession: (sessionId) => {
    finished.add(sessionId);
    set((s) => ({ queue: s.queue.filter((p) => p.sessionId !== sessionId) }));
  },
}));

/** 已结束（关闭 / 重连替换）的会话：之后才到达的提问直接取消，不再显示 */
const finished = new Set<string>();

/** 问过用户的会话（指纹、密码、口令…） */
const asked = new Set<string>();

/** 这个会话有没有问过用户。自动重连用：问过了还没连上的，是要人来处理的事，不该自己一遍遍再试 */
export const wasAsked = (sessionId: string) => asked.has(sessionId);

let installed = false;

/** 应用启动时调用一次 */
export function installPromptListener() {
  if (installed) return;
  installed = true;
  listen<PromptEvent>("ssh://prompt", (e) => {
    asked.add(e.payload.sessionId);
    if (finished.has(e.payload.sessionId)) {
      // 让后端尽快结束等待，而不是等 3 分钟超时
      sshApi.answer(e.payload.id, { type: "cancel" }).catch(() => false);
      return;
    }
    usePrompts.setState((s) => ({ queue: [...s.queue, e.payload] }));
  }).catch(() => {
    installed = false;
  });
}
