// Git 工作区用的小工具：时间、状态字母的配色、下拉菜单样式。
import type * as React from "react";

export const gitInputCls =
  "h-7 w-full rounded border border-line bg-bg px-2 text-[12px] outline-none focus:border-accent disabled:opacity-60";

/** 和 ui.tsx 的 TextInput 一样，但 className 会接在后面（TextInput 会忽略传进去的 className） */
export function GitInput({ className, ...rest }: React.ComponentProps<"input">) {
  return <input spellCheck={false} autoCorrect="off" autoCapitalize="off" {...rest} className={`${gitInputCls} ${className ?? ""}`} />;
}
export const menuCls = "min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
export const itemCls = "flex cursor-default items-center gap-1.5 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

export function relTime(unixSec: number): string {
  const now = Date.now() / 1000;
  const d = Math.max(0, now - unixSec);
  if (d < 60) return "刚刚";
  if (d < 3600) return `${Math.floor(d / 60)} 分钟前`;
  if (d < 86400) return `${Math.floor(d / 3600)} 小时前`;
  if (d < 86400 * 30) return `${Math.floor(d / 86400)} 天前`;
  if (d < 86400 * 365) return `${Math.floor(d / (86400 * 30))} 个月前`;
  return `${Math.floor(d / (86400 * 365))} 年前`;
}

export function fullTime(unixSec: number): string {
  const d = new Date(unixSec * 1000);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** 状态字母（git 的那几个）的说明 */
export const STATUS_LABEL: Record<string, string> = {
  M: "修改",
  A: "新增",
  D: "删除",
  R: "重命名",
  C: "复制",
  T: "类型变更",
  U: "冲突",
  "?": "未跟踪",
};

/** 状态字母徽章的颜色 */
export const STATUS_BADGE: Record<string, string> = {
  M: "bg-amber-500/15 text-amber-700 dark:text-amber-400",
  A: "bg-emerald-500/15 text-emerald-700 dark:text-emerald-400",
  D: "bg-red-500/15 text-red-700 dark:text-red-400",
  R: "bg-sky-500/15 text-sky-700 dark:text-sky-400",
  C: "bg-sky-500/15 text-sky-700 dark:text-sky-400",
  T: "bg-violet-500/15 text-violet-700 dark:text-violet-400",
  U: "bg-red-500/20 text-red-700 dark:text-red-400",
  "?": "bg-emerald-500/15 text-emerald-700 dark:text-emerald-400",
};

export function StatusBadge({ code }: { code: string }) {
  return (
    <span
      className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-[4px] font-mono text-[10px] leading-none font-semibold ${STATUS_BADGE[code] ?? "bg-hover text-muted"}`}
      title={STATUS_LABEL[code] ?? code}
      data-git-status={code}
    >
      {code === "?" ? "?" : code}
    </span>
  );
}

/** 把路径拆成（目录，文件名） */
export function splitPath(p: string): { dir: string; base: string } {
  const i = p.lastIndexOf("/");
  if (i < 0) return { dir: "", base: p };
  return { dir: p.slice(0, i + 1), base: p.slice(i + 1) };
}

/** 文件行的显示：重命名的把原路径也带上 */
export function PathText({ path, orig }: { path: string; orig?: string | null }) {
  if (orig) {
    return (
      <span className="min-w-0 truncate">
        <span className="text-muted">{orig}</span>
        <span className="mx-1 text-muted">→</span>
        <span>{path}</span>
      </span>
    );
  }
  const { dir, base } = splitPath(path);
  return (
    <span className="min-w-0 truncate">
      <span className="text-muted">{dir}</span>
      <span>{base}</span>
    </span>
  );
}

/** 一个任务的编号（远程操作用它来取消） */
export function newJob(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `${Date.now()}-${Math.random().toString(36).slice(2)}`;
  }
}

/** 提交上的 refs（`HEAD -> main`、`tag: v1.0`、`origin/main`）拆成能显示的小标签 */
export function refChips(refs: string[]): { text: string; kind: "head" | "tag" | "branch" | "remote" }[] {
  return refs
    .map((r) => r.trim())
    .filter(Boolean)
    .map((r) => {
      if (r.startsWith("tag: ")) return { text: r.slice(5), kind: "tag" as const };
      if (r.startsWith("HEAD -> ")) return { text: r.slice(8), kind: "head" as const };
      if (r === "HEAD") return { text: "HEAD", kind: "head" as const };
      if (r.includes("/")) return { text: r, kind: "remote" as const };
      return { text: r, kind: "branch" as const };
    });
}

export function RefChip({ chip }: { chip: { text: string; kind: "head" | "tag" | "branch" | "remote" } }) {
  const cls =
    chip.kind === "head"
      ? "bg-accent/15 text-accent"
      : chip.kind === "tag"
        ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-400"
        : chip.kind === "remote"
          ? "bg-hover text-muted"
          : "bg-accent/10 text-accent";
  return <span className={`max-w-[140px] shrink-0 truncate rounded px-1.5 py-px font-mono text-[10px] leading-4 ${cls}`}>{chip.text}</span>;
}
