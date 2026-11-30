import { useEffect, useRef } from "react";

export const isMac = navigator.userAgent.includes("Mac");

/** 显示用：mod+k → ⌘K / Ctrl+K */
export function formatShortcut(combo: string): string {
  return combo
    .split("+")
    .map((k) => {
      if (k === "mod") return isMac ? "⌘" : "Ctrl+";
      if (k === "shift") return isMac ? "⇧" : "Shift+";
      if (k === "alt") return isMac ? "⌥" : "Alt+";
      return k.toUpperCase();
    })
    .join("");
}

function matches(e: KeyboardEvent, combo: string): boolean {
  const parts = combo.toLowerCase().split("+");
  const key = parts[parts.length - 1];
  const mod = parts.includes("mod");
  const wantMeta = mod && isMac;
  const wantCtrl = (mod && !isMac) || parts.includes("ctrl");
  return (
    e.key.toLowerCase() === key &&
    e.metaKey === wantMeta &&
    e.ctrlKey === wantCtrl &&
    e.shiftKey === parts.includes("shift") &&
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
      for (const [combo, handler] of Object.entries(ref.current)) {
        if (matches(e, combo)) {
          e.preventDefault();
          handler();
          return;
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
}

/**
 * 生产包里屏蔽浏览器自带行为：刷新（会丢失所有会话）、右键"检查元素"菜单等。
 * 开发模式保留，方便调试。
 */
export function installAppGuards() {
  if (import.meta.env.DEV) return;
  window.addEventListener("keydown", (e) => {
    const k = e.key.toLowerCase();
    const mod = isMac ? e.metaKey : e.ctrlKey;
    if (k === "f5" || (mod && k === "r") || (mod && k === "p")) e.preventDefault();
  });
  window.addEventListener("contextmenu", (e) => {
    const t = e.target as HTMLElement;
    if (!t.closest("input, textarea, .selectable")) e.preventDefault();
  });
}
