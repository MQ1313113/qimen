// 连接过程中后端发来的提问（主机指纹、密码、口令、OTP），按会话排队，由对应标签显示。
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";

import { notify } from "../lib/notify";
import { sshApi, type Answer, type Prompt, type PromptEvent } from "../lib/ipc";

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

/** 这个提问是在等什么（系统通知里说一句人话） */
function describePrompt(p: Prompt): { title: string; body: string } {
  switch (p.type) {
    case "hostKey":
      return {
        title: "有会话在等你确认服务器指纹",
        body: p.status === "changed" ? `${p.host} 的指纹和上次不一样，要不要继续连等你决定` : `${p.host} 首次连接，等你确认指纹`,
      };
    case "password":
      return { title: "有会话在等你输入密码", body: `${p.username}@${p.host}` };
    case "passphrase":
      return { title: "有会话在等你输入私钥口令", body: p.keyPath };
    case "sudo":
      return { title: "有操作在等你输入 sudo 密码", body: `${p.username}@${p.host}` };
    case "keyboardInteractive":
      return { title: "有会话在等你回答验证", body: `${p.username}@${p.host}` };
    case "zmodemReceive":
      return { title: "服务器要发文件给你", body: `${p.fileName}，等你选存到哪儿` };
    case "zmodemSend":
      return { title: "服务器在等你选要发的文件", body: "" };
  }
}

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
    // 窗口不在前台才提醒（在后台的标签等输入也能被看到 / 听到）
    const d = describePrompt(e.payload.prompt);
    void notify(d.title, d.body);
  }).catch(() => {
    installed = false;
  });
}
