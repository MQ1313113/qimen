// 差异视图：按行号 + 着色显示一段 diff；每一段（hunk）上能「暂存 / 取消暂存 / 丢弃」这一段。
import { AlertCircle, Minus, Plus, Undo2 } from "lucide-react";
import { useState } from "react";

import { ErrorState, Loading } from "../../components/ui";
import type { GitDiff } from "../../lib/ipc";

export type HunkAction = "stage" | "unstage" | "discard";

const LINE_CLS: Record<string, string> = {
  "+": "bg-emerald-500/12 text-emerald-800 dark:text-emerald-300",
  "-": "bg-red-500/12 text-red-800 dark:text-red-300",
  " ": "text-fg",
};
const SIGN_CLS: Record<string, string> = {
  "+": "text-emerald-600 dark:text-emerald-400",
  "-": "text-red-600 dark:text-red-400",
  " ": "text-muted/60",
};

/** 每一段能做的操作（不给 = 只读，比如看提交里的差异） */
export interface HunkActions {
  /** 当前显示的这一侧能不能暂存 / 丢弃 */
  canStage: boolean;
  canUnstage: boolean;
  canDiscard: boolean;
  busy: boolean;
  onAction: (hunks: number[], action: HunkAction) => void;
  /** 丢弃要确认：由外面弹确认框 */
  confirmDiscard: (hunks: number[]) => void;
}

export function DiffView({
  diff,
  loading,
  error,
  emptyText = "没有差异",
  actions,
  onRetry,
}: {
  diff: GitDiff | null | undefined;
  loading?: boolean;
  error?: string | null;
  emptyText?: string;
  actions?: HunkActions | null;
  onRetry?: () => void;
}) {
  // 鼠标停在 / 焦点在哪一段上：那一行右边才出操作按钮（不占地方、不干扰读代码）
  const [hover, setHover] = useState<number | null>(null);

  if (error) return <ErrorState message={error} onRetry={onRetry} className="m-2" />;
  if (loading && !diff) return <Loading className="p-3" />;
  if (!diff) return null;
  if (diff.empty) {
    return (
      <div className="flex h-full items-center justify-center p-6 text-[12px] text-muted" data-git-diff-empty>
        {emptyText}
      </div>
    );
  }

  return (
    <div className="min-h-0 flex-1 overflow-auto font-mono text-[11.5px] leading-[18px]" data-git-diff>
      {/* 文件头：新增 / 删除行数 */}
      <div className="sticky top-0 z-10 flex items-center gap-2 border-b border-line bg-panel px-3 py-1.5 font-sans text-[11px]">
        <span className="text-muted">差异</span>
        <span className="font-mono font-medium text-emerald-600 dark:text-emerald-400" data-git-diff-added>
          +{diff.added}
        </span>
        <span className="font-mono font-medium text-red-600 dark:text-red-400" data-git-diff-deleted>
          −{diff.deleted}
        </span>
        {diff.binary && <span className="text-muted">二进制文件，不显示内容</span>}
      </div>
      {diff.binary ? (
        <div className="px-3 py-4 text-[12px] text-muted">二进制文件，不能按文本比较</div>
      ) : (
        <div className="select-text">
          {diff.hunks.map((h, hi) => {
            return (
              <div key={hi} data-git-hunk={hi} onMouseEnter={() => setHover(hi)} onMouseLeave={() => setHover((v) => (v === hi ? null : v))}>
                <div className="relative flex items-center gap-2 bg-accent/8 px-3 py-0.5 text-[11px] text-accent">
                  <span className="min-w-0 flex-1 truncate">{h.header}</span>
                  {actions && (actions.canStage || actions.canUnstage || actions.canDiscard) && (
                    <span className={`flex shrink-0 items-center gap-1 font-sans transition-opacity ${hover === hi ? "opacity-100" : "opacity-0"}`}>
                      {actions.canStage && (
                        <HunkBtn title="暂存这一段" disabled={actions.busy} onClick={() => actions.onAction([hi], "stage")} data-git-hunk-act="stage">
                          <Plus size={11} /> 暂存这一段
                        </HunkBtn>
                      )}
                      {actions.canUnstage && (
                        <HunkBtn title="取消暂存这一段" disabled={actions.busy} onClick={() => actions.onAction([hi], "unstage")} data-git-hunk-act="unstage">
                          <Minus size={11} /> 取消暂存这一段
                        </HunkBtn>
                      )}
                      {actions.canDiscard && (
                        <HunkBtn title="丢弃这一段（恢复成原来的样子）" danger disabled={actions.busy} onClick={() => actions.confirmDiscard([hi])} data-git-hunk-act="discard">
                          <Undo2 size={11} /> 丢弃这一段
                        </HunkBtn>
                      )}
                    </span>
                  )}
                </div>
                {h.lines.map((l, li) => (
                  <div key={li} className={`flex ${LINE_CLS[l.kind] ?? ""}`} data-git-line={l.kind}>
                    <span className="w-10 shrink-0 border-r border-line/60 pr-1.5 text-right text-[10.5px] text-muted/80 select-none">{l.oldNo ?? ""}</span>
                    <span className="w-10 shrink-0 border-r border-line/60 pr-1.5 text-right text-[10.5px] text-muted/80 select-none">{l.newNo ?? ""}</span>
                    <span className={`w-4 shrink-0 text-center select-none ${SIGN_CLS[l.kind] ?? ""}`}>{l.kind === " " ? "" : l.kind}</span>
                    <span className="min-w-0 flex-1 pr-3 whitespace-pre-wrap break-all">{l.text || " "}</span>
                  </div>
                ))}
              </div>
            );
          })}
          {diff.header.includes("# Qimen：") && (
            <div className="flex items-center gap-1.5 border-t border-line px-3 py-2 font-sans text-[11px] text-muted">
              <AlertCircle size={12} /> 文件太大，只显示了前面一部分
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function HunkBtn({ children, title, onClick, danger, disabled, ...rest }: { children: React.ReactNode; title: string; onClick: () => void; danger?: boolean; disabled?: boolean; "data-git-hunk-act"?: string }) {
  return (
    <button
      type="button"
      title={title}
      disabled={disabled}
      onClick={onClick}
      className={`inline-flex h-5 items-center gap-0.5 rounded border bg-bg px-1.5 text-[10.5px] disabled:opacity-50 ${danger ? "border-danger/40 text-danger hover:bg-danger/10" : "border-line text-fg hover:bg-hover"}`}
      {...rest}
    >
      {children}
    </button>
  );
}

/** 文件级的操作按钮（列表里悬停时出） */
export function IconBtn({
  title,
  onClick,
  children,
  danger,
  disabled,
  ...rest
}: {
  title: string;
  onClick: (e: React.MouseEvent) => void;
  children: React.ReactNode;
  danger?: boolean;
  disabled?: boolean;
  "data-git-act"?: string;
}) {
  return (
    <button
      type="button"
      title={title}
      aria-label={title}
      disabled={disabled}
      onClick={(e) => {
        e.stopPropagation();
        onClick(e);
      }}
      className={`inline-flex h-6 w-6 shrink-0 items-center justify-center rounded p-1 disabled:opacity-40 ${danger ? "text-danger hover:bg-danger/10" : "text-muted hover:bg-hover hover:text-fg"}`}
      {...rest}
    >
      {children}
    </button>
  );
}

/** 文件列表行上的小徽章（+N −N） */
export function NumStat({ added, deleted }: { added: number | null; deleted: number | null }) {
  if (added == null && deleted == null) return null;
  return (
    <span className="shrink-0 font-mono text-[10.5px]">
      {added != null && added > 0 && <span className="text-emerald-600 dark:text-emerald-400">+{added}</span>}
      {added != null && added > 0 && deleted != null && deleted > 0 && <span className="text-muted"> </span>}
      {deleted != null && deleted > 0 && <span className="text-red-600 dark:text-red-400">−{deleted}</span>}
    </span>
  );
}
