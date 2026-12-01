// 终端外观与行为设置（M1 存在 localStorage，M5 移到设置页）。
import type { ITheme } from "@xterm/xterm";

import { isMac } from "../../lib/shortcuts";

export interface TerminalSettings {
  fontFamily: string;
  fontSize: number;
  scrollback: number;
  /** 选中即复制（Xshell / MobaXterm 用户习惯） */
  copyOnSelect: boolean;
  /** 右键粘贴；关闭时右键显示菜单 */
  rightClickPaste: boolean;
  cursorBlink: boolean;
}

const KEY = "qimen.terminal";

export const DEFAULT_SETTINGS: TerminalSettings = {
  fontFamily: isMac
    ? '"SF Mono", Menlo, Monaco, "PingFang SC", monospace'
    : '"Cascadia Mono", Consolas, "Microsoft YaHei UI", monospace',
  fontSize: isMac ? 13 : 14,
  scrollback: 10000,
  copyOnSelect: false,
  rightClickPaste: false,
  cursorBlink: true,
};

export function loadSettings(): TerminalSettings {
  try {
    return { ...DEFAULT_SETTINGS, ...JSON.parse(localStorage.getItem(KEY) ?? "{}") };
  } catch {
    return DEFAULT_SETTINGS;
  }
}

export function saveSettings(s: TerminalSettings) {
  localStorage.setItem(KEY, JSON.stringify(s));
}

const dark: ITheme = {
  background: "#1e1e21",
  foreground: "#d8d8dc",
  cursor: "#d8d8dc",
  cursorAccent: "#1e1e21",
  selectionBackground: "#3a5a9a88",
  black: "#1e1e21",
  red: "#f0525a",
  green: "#5fc77a",
  yellow: "#e5c07b",
  blue: "#5aa0f2",
  magenta: "#c678dd",
  cyan: "#56b6c2",
  white: "#d8d8dc",
  brightBlack: "#6b6b74",
  brightRed: "#ff6b72",
  brightGreen: "#7ee08f",
  brightYellow: "#f2d38a",
  brightBlue: "#7bb6ff",
  brightMagenta: "#d89bea",
  brightCyan: "#73d0dc",
  brightWhite: "#ffffff",
};

const light: ITheme = {
  background: "#ffffff",
  foreground: "#1c1c1f",
  cursor: "#1c1c1f",
  cursorAccent: "#ffffff",
  selectionBackground: "#b3cdfa99",
  black: "#1c1c1f",
  red: "#c4262e",
  green: "#2a8a3e",
  yellow: "#9a6b00",
  blue: "#1f5fcf",
  magenta: "#9b3cb5",
  cyan: "#137c88",
  white: "#d0d0d4",
  brightBlack: "#6b6b74",
  brightRed: "#e0353e",
  brightGreen: "#38a34e",
  brightYellow: "#b88200",
  brightBlue: "#2f74ea",
  brightMagenta: "#b44fd0",
  brightCyan: "#1a95a3",
  brightWhite: "#ffffff",
};

export function currentTheme(): ITheme {
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? dark : light;
}
