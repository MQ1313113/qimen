// 烧录工作区的设置和记录进备份文件（.qimen-backup，格式 v3 起）。
// 它们在 localStorage 里，后端碰不到：导出时前端把这几项原样交给后端放进密文，恢复时后端原样交回来，前端自己放回去。

const SETTINGS_KEYS = ["qimen.flash.mcu", "qimen.flash.esp", "qimen.uartlog"] as const;
const RECORDS_KEY = "qimen.flash.records";
const RECORDS_MAX = 5000;
/** 恢复之后通知烧录工作区重新读设置 */
export const FLASH_RESTORED = "qimen:flash-restored";

function get(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

/** 要放进备份的：MCU / WIFI 模组 / 串口日志的设置（含选过的文件路径、地址、串口）和烧录记录。一样都没有时返回 null */
export function flashSnapshot(): Record<string, string> | null {
  const out: Record<string, string> = {};
  for (const k of [...SETTINGS_KEYS, RECORDS_KEY]) {
    const v = get(k);
    if (v != null) out[k] = v;
  }
  return Object.keys(out).length ? out : null;
}

/** 本机的设置还是「什么都没选过」的样子（打开过烧录页面就会存一份默认的）：恢复时当作没有 */
function blank(key: string, text: string | null): boolean {
  if (text == null) return true;
  try {
    const v = JSON.parse(text) as { firmware?: string; flm?: Record<string, string>; slots?: { path?: string }[]; port?: string; logDir?: string; keywords?: string };
    if (key === "qimen.flash.mcu") return !v.firmware && !Object.values(v.flm ?? {}).some(Boolean);
    if (key === "qimen.uartlog") return !v.port && !v.logDir;
    return !(v.slots ?? []).some((x) => x?.path);
  } catch {
    return true;
  }
}

function records(text: string | null | undefined): unknown[] {
  try {
    const v = JSON.parse(text ?? "[]");
    return Array.isArray(v) ? v : [];
  } catch {
    return [];
  }
}

/**
 * 把备份里的放回去。设置：本机没有（或者一个文件都还没选过）就用备份的；本机有的，「覆盖」换成备份的、「跳过」留着本机的。
 * 记录：两边合在一起（一模一样的只留一条），本机的在前，最多 5000 条——记录只会多不会少。
 * 返回动了几样（设置算一样一项，记录算新加了几条）
 */
export function applyFlashSnapshot(snap: unknown, conflict: "skip" | "overwrite"): { settings: number; records: number } {
  const done = { settings: 0, records: 0 };
  if (!snap || typeof snap !== "object") return done;
  const s = snap as Record<string, unknown>;
  try {
    for (const k of SETTINGS_KEYS) {
      const v = s[k];
      if (typeof v !== "string") continue;
      const mine = get(k);
      if (mine === v || (!blank(k, mine) && conflict === "skip")) continue;
      localStorage.setItem(k, v);
      done.settings++;
    }
    if (typeof s[RECORDS_KEY] === "string") {
      const mine = records(get(RECORDS_KEY));
      const seen = new Set(mine.map((r) => JSON.stringify(r)));
      const extra = records(s[RECORDS_KEY] as string).filter((r) => !seen.has(JSON.stringify(r)));
      if (extra.length) {
        localStorage.setItem(RECORDS_KEY, JSON.stringify([...mine, ...extra].slice(0, RECORDS_MAX)));
        done.records = Math.min(extra.length, Math.max(0, RECORDS_MAX - mine.length));
      }
    }
  } catch {
    // localStorage 存不下：能放的已经放了
  }
  if (done.settings || done.records) window.dispatchEvent(new Event(FLASH_RESTORED));
  return done;
}
