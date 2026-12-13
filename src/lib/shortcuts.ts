import { useEffect, useRef } from "react";

export const isMac = navigator.userAgent.includes("Mac");

/** 焦点是否在终端里（xterm 的隐藏输入框） */
export function inTerminal(target: EventTarget | null = document.activeElement): boolean {
  return target instanceof Element && !!target.closest(".xterm");
}

/** 焦点是否在 SQL 编辑器里（含它自带的查找面板） */
export function inEditor(target: EventTarget | null = document.activeElement): boolean {
  return target instanceof Element && !!target.closest(".cm-editor");
}

/** 编辑器自己要用的组合键：查找、选中下一个相同的词、增减缩进。焦点在编辑器里时不抢 */
const EDITOR_KEYS = new Set(["mod+f", "mod+d", "mod+[", "mod+]"]);

/**
 * Windows 上 Ctrl+W/K/N/F 等在 shell 里都有用途（删词、删行、历史、前进）。
 * 焦点在终端时，应用快捷键改为 Ctrl+Shift+字母，把 Ctrl+字母留给 shell。
 * macOS 用 ⌘，与终端的 Ctrl 不冲突，不需要改。
 */
function terminalShifted(): boolean {
  return !isMac && inTerminal();
}

/** 显示用：mod+k → ⌘K / Ctrl+K；terminal=true 时显示终端内的组合 */
export function formatShortcut(combo: string, terminal = false): string {
  const parts = combo.split("+");
  if (terminal && !isMac && parts.includes("mod") && !parts.includes("shift")) parts.splice(1, 0, "shift");
  return parts
    .map((k) => {
      if (k === "mod") return isMac ? "⌘" : "Ctrl+";
      if (k === "ctrl") return isMac ? "⌃" : "Ctrl+";
      if (k === "shift") return isMac ? "⇧" : "Shift+";
      if (k === "alt") return isMac ? "⌥" : "Alt+";
      return k.length === 1 ? k.toUpperCase() : k[0].toUpperCase() + k.slice(1);
    })
    .join("");
}

/** 字母键用 code 判断（不受 Shift、输入法、键盘布局影响），其他键用 key */
function keyOf(e: KeyboardEvent): string {
  if (/^Key[A-Z]$/.test(e.code)) return e.code.slice(3).toLowerCase();
  if (/^Digit[0-9]$/.test(e.code)) return e.code.slice(5);
  // 放大 / 缩小字号用的两个键：按住 Shift 时 key 是「+」「_」，按键位认才对得上
  if (e.code === "Equal") return "=";
  if (e.code === "Minus") return "-";
  return e.key.toLowerCase();
}

export function matches(e: KeyboardEvent, combo: string): boolean {
  const parts = combo.toLowerCase().split("+");
  const key = parts[parts.length - 1];
  const mod = parts.includes("mod");
  let wantShift = parts.includes("shift");
  // 终端内（Windows）：mod 组合额外要求 Shift
  if (mod && !wantShift && terminalShifted()) wantShift = true;
  const wantMeta = mod && isMac;
  const wantCtrl = (mod && !isMac) || parts.includes("ctrl");
  return (
    keyOf(e) === key &&
    e.metaKey === wantMeta &&
    e.ctrlKey === wantCtrl &&
    e.shiftKey === wantShift &&
    e.altKey === parts.includes("alt")
  );
}

/** 注册一组全局快捷键（组合键 → 处理函数），mod 在 macOS 是 ⌘，Windows 是 Ctrl */
export function useShortcuts(bindings: Record<string, () => void>) {
  const ref = useRef(bindings);
  useEffect(() => {
    ref.current = bindings;
  });
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // 有对话框开着：应用级的快捷键都不响应（不然 ⌘W 关掉的是对话框后面看不见的标签）
      if (document.querySelector('[role="dialog"][data-state="open"]')) return;
      const editor = inEditor(e.target);
      for (const [combo, handler] of Object.entries(ref.current)) {
        if (editor && EDITOR_KEYS.has(combo)) continue;
        if (matches(e, combo)) {
          e.preventDefault();
          e.stopPropagation();
          handler();
          return;
        }
      }
    };
    // 捕获阶段：在 xterm 处理按键之前拦截应用快捷键
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
}

/**
 * 生产包里屏蔽浏览器自带行为：刷新（会丢失所有会话）、右键"检查元素"菜单等。
 * 开发模式保留，方便调试。
 */
export function installAppGuards() {
  if (import.meta.env.DEV) return;
  window.addEventListener("keydown", (e) => {
    // 终端里的按键全部交给 shell（如 Ctrl+R 反向搜索历史）
    if (inTerminal(e.target)) return;
    const k = e.key.toLowerCase();
    const mod = isMac ? e.metaKey : e.ctrlKey;
    if (k === "f5" || (mod && k === "r") || (mod && k === "p")) e.preventDefault();
  });
  window.addEventListener("contextmenu", (e) => {
    const t = e.target as HTMLElement;
    if (!t.closest("input, textarea, .selectable, .xterm")) e.preventDefault();
  });
}
