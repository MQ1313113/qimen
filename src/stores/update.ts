// 自动更新的状态：设置页的「版本与更新」和底栏的「有新版本」提示共用一份
import { Channel } from "@tauri-apps/api/core";
import { create } from "zustand";

import { errorMessage, updateApi, type UpdateEvent, type UpdateInfo } from "../lib/ipc";

/** 启动后自动检查（默认开） */
export const AUTO_KEY = "qimen.update.auto";
/** 上次自动检查的时间（毫秒）：一天最多自动查一次 */
export const LAST_KEY = "qimen.update.lastCheck";

export type UpdatePhase =
  | { kind: "idle" }
  | { kind: "checking" }
  | { kind: "latest"; at: number }
  | { kind: "found"; info: UpdateInfo }
  | { kind: "downloading"; info: UpdateInfo; downloaded: number; total: number | null }
  | { kind: "installing"; info: UpdateInfo }
  | { kind: "installed"; info: UpdateInfo }
  | { kind: "error"; message: string; info: UpdateInfo | null };

interface UpdateState {
  version: string | null;
  phase: UpdatePhase;
  autoCheck: boolean;
  loadVersion: () => void;
  setAutoCheck: (v: boolean) => void;
  /** quiet = 后台自动查：查不到 / 出错都不打扰人（错误只留在设置页里） */
  check: (quiet?: boolean) => Promise<void>;
  install: () => Promise<void>;
}

const readAuto = () => {
  try {
    return localStorage.getItem(AUTO_KEY) !== "off";
  } catch {
    return true;
  }
};

export const useUpdate = create<UpdateState>((set, get) => ({
  version: null,
  phase: { kind: "idle" },
  autoCheck: readAuto(),
  loadVersion: () => {
    if (get().version) return;
    updateApi
      .version()
      .then((v) => set({ version: v }))
      .catch(() => {});
  },
  setAutoCheck: (v) => {
    localStorage.setItem(AUTO_KEY, v ? "on" : "off");
    set({ autoCheck: v });
  },
  check: async (quiet = false) => {
    const p = get().phase.kind;
    // 正在下载 / 安装 / 已经装好等重启时，不去冲掉它
    if (p === "checking" || p === "downloading" || p === "installing" || p === "installed") return;
    const before = get().phase;
    set({ phase: { kind: "checking" } });
    try {
      const info = await updateApi.check();
      localStorage.setItem(LAST_KEY, String(Date.now()));
      set({ phase: info ? { kind: "found", info } : { kind: "latest", at: Date.now() } });
    } catch (e) {
      // 后台查的时候出错：之前查到过新版本就留着它，不然回到「没查过」，原因留着给设置页看
      if (quiet) set({ phase: before.kind === "found" ? before : { kind: "error", message: errorMessage(e), info: null } });
      else set({ phase: { kind: "error", message: errorMessage(e), info: null } });
    }
  },
  install: async () => {
    const ph = get().phase;
    const info = ph.kind === "found" ? ph.info : ph.kind === "error" ? ph.info : null;
    if (!info) return;
    set({ phase: { kind: "downloading", info, downloaded: 0, total: null } });
    const events = new Channel<UpdateEvent>();
    events.onmessage = (ev) => {
      if (ev.kind === "progress") set({ phase: { kind: "downloading", info, downloaded: ev.downloaded, total: ev.total } });
      else set({ phase: { kind: "installing", info } });
    };
    try {
      await updateApi.install(events);
      set({ phase: { kind: "installed", info } });
    } catch (e) {
      set({ phase: { kind: "error", message: errorMessage(e), info } });
    }
  },
}));

/** 新版本（有、而且还没装上）：底栏的提示用 */
export function pendingVersion(phase: UpdatePhase): string | null {
  if (phase.kind === "found" || phase.kind === "downloading" || phase.kind === "installing" || phase.kind === "installed") return phase.info.version;
  if (phase.kind === "error" && phase.info) return phase.info.version;
  return null;
}
