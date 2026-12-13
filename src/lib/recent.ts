// 最近打开过的连接（只记 ID，存在本机）：⌘K 没输入东西的时候先列它们。
const KEY = "qimen.conn.recent";
const MAX = 30;

/** 最近打开过的连接 ID，新的在前 */
export function recentConnections(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

/** 打开了一个连接：把它记到最前面 */
export function noteOpened(connId: string) {
  const next = [connId, ...recentConnections().filter((x) => x !== connId)].slice(0, MAX);
  try {
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    // 存不下就算了：只影响 ⌘K 里的先后
  }
}
