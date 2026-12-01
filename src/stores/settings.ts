// 应用设置：保存在 localStorage，修改后立即分发给所有打开的终端。
import { create } from "zustand";

import { DEFAULT_SETTINGS, type TerminalSettings } from "../features/ssh/terminalSettings";

const KEY = "qimen.terminal";
const LEGACY_KEYS = ["qimen.sftp.onExists", "qimen.sftp.follow", "qimen.sftp.hidden"];

function load(): TerminalSettings {
  try {
    const saved = JSON.parse(localStorage.getItem(KEY) ?? "{}") as Partial<TerminalSettings>;
    // 只接受已知字段，忽略旧版本遗留的无效值
    const out = { ...DEFAULT_SETTINGS };
    for (const k of Object.keys(DEFAULT_SETTINGS) as (keyof TerminalSettings)[]) {
      const v = saved[k];
      if (v !== undefined && typeof v === typeof DEFAULT_SETTINGS[k]) (out as Record<string, unknown>)[k] = v;
    }
    return out;
  } catch {
    return DEFAULT_SETTINGS;
  }
}

interface SettingsState {
  terminal: TerminalSettings;
  update: (patch: Partial<TerminalSettings>) => void;
  reset: () => void;
}

export const useSettings = create<SettingsState>((set) => ({
  terminal: load(),
  update: (patch) =>
    set((s) => {
      const terminal = { ...s.terminal, ...patch };
      localStorage.setItem(KEY, JSON.stringify(terminal));
      return { terminal };
    }),
  reset: () => {
    localStorage.setItem(KEY, "{}");
    for (const k of LEGACY_KEYS) localStorage.removeItem(k);
    set({ terminal: { ...DEFAULT_SETTINGS } });
  },
}));

/** 非 React 代码读取当前设置 */
export const getSettings = () => useSettings.getState().terminal;
