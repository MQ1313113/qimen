// 终端外观与行为设置：默认值、配色方案。设置本身由 stores/settings.ts 保存并分发。
import type { ITheme } from "@xterm/xterm";

import { isMac } from "../../lib/shortcuts";

export type ThemeMode = "system" | "light" | "dark";
export type PaletteId = "default" | "solarized" | "dracula" | "oneDark";

export interface TerminalSettings {
  fontFamily: string;
  fontSize: number;
  lineHeight: number;
  scrollback: number;
  cursorStyle: "block" | "underline" | "bar";
  cursorBlink: boolean;
  /** 选中即复制（Xshell / MobaXterm 用户习惯） */
  copyOnSelect: boolean;
  /** 右键粘贴；关闭时右键选词 */
  rightClickPaste: boolean;
  /** 粘贴的内容带换行、终端里的程序又会把每个换行当回车（没开整段粘贴）时，先给用户看一眼再贴 */
  confirmMultilinePaste: boolean;
  /** 关闭已连接的标签前确认 */
  confirmClose: boolean;
  /** 重启后恢复上次打开的标签（只恢复标签和连接，不恢复终端里的历史输出） */
  restoreSessions: boolean;
  /** 终端底部显示服务器的运行状态（CPU、内存、硬盘……） */
  monitorBar: boolean;
  /** 窗口不在前台时：有会话在等你输入、后台的部署 / 压测做完了，发系统通知并响一声 */
  notify: boolean;
  themeMode: ThemeMode;
  palette: PaletteId;
}

export const FONT_PRESETS = isMac
  ? ['"SF Mono", Menlo, Monaco, "PingFang SC", monospace', 'Menlo, "PingFang SC", monospace', '"JetBrains Mono", Menlo, "PingFang SC", monospace', '"Fira Code", Menlo, "PingFang SC", monospace']
  : ['"Cascadia Mono", Consolas, "Microsoft YaHei UI", monospace', 'Consolas, "Microsoft YaHei UI", monospace', '"JetBrains Mono", Consolas, "Microsoft YaHei UI", monospace', '"Fira Code", Consolas, "Microsoft YaHei UI", monospace'];

/** 字号能调的范围（设置里的滑块、⌘+ / ⌘− 都按这个来） */
export const FONT_SIZE_MIN = 9;
export const FONT_SIZE_MAX = 24;

export const DEFAULT_SETTINGS: TerminalSettings = {
  fontFamily: FONT_PRESETS[0],
  fontSize: isMac ? 13 : 14,
  lineHeight: 1.0,
  scrollback: 10000,
  cursorStyle: "block",
  cursorBlink: true,
  copyOnSelect: false,
  rightClickPaste: false,
  confirmMultilinePaste: true,
  confirmClose: true,
  restoreSessions: true,
  monitorBar: true,
  notify: true,
  themeMode: "system",
  palette: "default",
};

interface Palette {
  label: string;
  light: ITheme;
  dark: ITheme;
}

const defaultDark: ITheme = {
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

const defaultLight: ITheme = {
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

const solarizedBase = {
  black: "#073642",
  red: "#dc322f",
  green: "#859900",
  yellow: "#b58900",
  blue: "#268bd2",
  magenta: "#d33682",
  cyan: "#2aa198",
  white: "#eee8d5",
  brightBlack: "#586e75",
  brightRed: "#cb4b16",
  brightGreen: "#586e75",
  brightYellow: "#657b83",
  brightBlue: "#839496",
  brightMagenta: "#6c71c4",
  brightCyan: "#93a1a1",
  brightWhite: "#fdf6e3",
};

const dracula: ITheme = {
  background: "#282a36",
  foreground: "#f8f8f2",
  cursor: "#f8f8f2",
  cursorAccent: "#282a36",
  selectionBackground: "#44475a",
  black: "#21222c",
  red: "#ff5555",
  green: "#50fa7b",
  yellow: "#f1fa8c",
  blue: "#bd93f9",
  magenta: "#ff79c6",
  cyan: "#8be9fd",
  white: "#f8f8f2",
  brightBlack: "#6272a4",
  brightRed: "#ff6e6e",
  brightGreen: "#69ff94",
  brightYellow: "#ffffa5",
  brightBlue: "#d6acff",
  brightMagenta: "#ff92df",
  brightCyan: "#a4ffff",
  brightWhite: "#ffffff",
};

const oneDark: ITheme = {
  background: "#282c34",
  foreground: "#abb2bf",
  cursor: "#528bff",
  cursorAccent: "#282c34",
  selectionBackground: "#3e4451",
  black: "#282c34",
  red: "#e06c75",
  green: "#98c379",
  yellow: "#e5c07b",
  blue: "#61afef",
  magenta: "#c678dd",
  cyan: "#56b6c2",
  white: "#abb2bf",
  brightBlack: "#5c6370",
  brightRed: "#e06c75",
  brightGreen: "#98c379",
  brightYellow: "#d19a66",
  brightBlue: "#61afef",
  brightMagenta: "#c678dd",
  brightCyan: "#56b6c2",
  brightWhite: "#ffffff",
};

export const PALETTES: Record<PaletteId, Palette> = {
  default: { label: "默认", light: defaultLight, dark: defaultDark },
  solarized: {
    label: "Solarized",
    light: { ...solarizedBase, background: "#fdf6e3", foreground: "#657b83", cursor: "#657b83", cursorAccent: "#fdf6e3", selectionBackground: "#eee8d5" },
    dark: { ...solarizedBase, background: "#002b36", foreground: "#839496", cursor: "#839496", cursorAccent: "#002b36", selectionBackground: "#073642" },
  },
  // 单一深色方案：浅色模式下也用它
  dracula: { label: "Dracula", light: dracula, dark: dracula },
  oneDark: { label: "One Dark", light: oneDark, dark: oneDark },
};

export function systemPrefersDark(): boolean {
  return window.matchMedia("(prefers-color-scheme: dark)").matches;
}

export function resolveTheme(s: Pick<TerminalSettings, "themeMode" | "palette">): ITheme {
  const dark = s.themeMode === "dark" || (s.themeMode === "system" && systemPrefersDark());
  const p = PALETTES[s.palette] ?? PALETTES.default;
  return dark ? p.dark : p.light;
}
