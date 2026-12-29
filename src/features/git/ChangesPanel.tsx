// 「更改」页：左边是改动的文件（冲突 / 已暂存 / 未暂存），下面是提交框；右边是选中文件的差异。
import { AlertTriangle, ChevronDown, ChevronRight, FileWarning, GitCommitHorizontal, Minus, Plus, Undo2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { Button, ConfirmDialog, Empty, ErrorState, Loading } from "../../components/ui";
import { errorMessage, gitApi, type GitDiff, type GitFileChange, type GitIdentity, type GitStatus } from "../../lib/ipc";
import { toastError, toastSuccess } from "../../stores/toast";
import { DiffView, IconBtn, type HunkAction } from "./DiffView";
import { PathText, StatusBadge } from "./util";

/** 选中的是哪一侧：staged = 暂存区里的、work = 工作区里的（含没跟踪的） */
type Side = "staged" | "work" | "conflict";
interface Pick {
  path: string;
  side: Side;
}

const sideOf = (f: GitFileChange): Side[] => {
  if (f.conflict) return ["conflict"];
  const out: Side[] = [];
  if (f.staged) out.push("staged");
  if (f.worktree) out.push("work");
  return out;
};

export function ChangesPanel({
  repoId,
  status,
  statusError,
  onRefresh,
  identity,
  onEditIdentity,
}: {
  repoId: string;
  status: GitStatus | null;
  statusError: string | null;
  onRefresh: () => Promise<void>;
  identity: GitIdentity | null;
  onEditIdentity: () => void;
}) {
  const [pick, setPick] = useState<Pick | null>(null);
  const [diff, setDiff] = useState<{ key: string; diff: GitDiff } | null>(null);
  const [diffError, setDiffError] = useState<{ key: string; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState(() => localStorage.getItem(`qimen.git.msg.${repoId}`) ?? "");
  const [amend, setAmend] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [discard, setDiscard] = useState<{ paths: string[]; hunks?: number[]; untracked: number } | null>(null);
  const [folded, setFolded] = useState<Record<string, boolean>>({});
  const diffSeq = useRef(0);
  const msgRef = useRef<HTMLTextAreaElement>(null);

  // 提交说明写了一半先存着（切仓库、关页面都在）
  useEffect(() => {
    try {
      if (message) localStorage.setItem(`qimen.git.msg.${repoId}`, message);
      else localStorage.removeItem(`qimen.git.msg.${repoId}`);
    } catch {
      // 存不下就算了
    }
  }, [message, repoId]);

  const files = useMemo(() => status?.files ?? [], [status]);
  const conflicts = useMemo(() => files.filter((f) => f.conflict), [files]);
  const staged = useMemo(() => files.filter((f) => !f.conflict && f.staged), [files]);
  const work = useMemo(() => files.filter((f) => !f.conflict && f.worktree), [files]);

  // 选中的文件不在了（提交了、丢弃了）：换一个
  const current: Pick | null = useMemo(() => {
    if (pick && files.some((f) => f.path === pick.path && sideOf(f).includes(pick.side))) return pick;
    const f = conflicts[0] ?? work[0] ?? staged[0];
    if (!f) return null;
    return { path: f.path, side: f.conflict ? "conflict" : work.includes(f) ? "work" : "staged" };
  }, [pick, files, conflicts, work, staged]);

  const curFile = current ? files.find((f) => f.path === current.path) : undefined;
  const diffKey = current && status ? `${current.side}|${current.path}|${status.head ?? ""}|${JSON.stringify(curFile)}` : "";

  const loadDiff = useCallback(() => {
    if (!current || !curFile) return;
    const seq = ++diffSeq.current;
    const key = diffKey;
    const stagedSide = current.side === "staged";
    gitApi
      .diff(repoId, current.path, stagedSide, current.side === "work" && curFile.untracked)
      .then((d) => {
        if (seq !== diffSeq.current) return;
        setDiff({ key, diff: d });
        setDiffError(null);
      })
      .catch((e) => {
        if (seq !== diffSeq.current) return;
        setDiffError({ key, text: errorMessage(e) });
      });
  }, [current, curFile, diffKey, repoId]);

  useEffect(() => {
    loadDiff();
  }, [loadDiff]);

  const run = async (what: () => Promise<unknown>, ok?: string) => {
    setBusy(true);
    try {
      await what();
      if (ok) toastSuccess(ok);
    } catch (e) {
      toastError(errorMessage(e));
    } finally {
      setBusy(false);
      await onRefresh();
    }
  };

  const stage = (paths: string[]) => run(() => gitApi.stage(repoId, paths));
  const unstage = (paths: string[]) => run(() => gitApi.unstage(repoId, paths));

  const hunkAction = (hunks: number[], action: HunkAction) => {
    if (!current || !curFile) return;
    void run(async () => {
      // 没跟踪的文件：暂存这一段 = 暂存整个文件
      if (curFile.untracked && action === "stage") {
        await gitApi.stage(repoId, [current.path]);
        return;
      }
      const patch = await gitApi.makePatch(repoId, current.path, current.side === "staged", false, hunks);
      await gitApi.applyPatch(repoId, patch, action);
    });
  };

  const doCommit = async () => {
    if (committing) return;
    const msg = message.trim();
    if (!msg && !amend) {
      msgRef.current?.focus();
      toastError("先写一句提交说明");
      return;
    }
    if (staged.length === 0 && !amend) {
      toastError(work.length > 0 ? "还没有暂存的改动：先把要提交的文件暂存（点文件右边的 +，或「全部暂存」）" : "没有要提交的改动");
      return;
    }
    if (conflicts.length > 0) {
      toastError("还有冲突没解决：改好冲突文件后点「标记为已解决」");
      return;
    }
    setCommitting(true);
    try {
      const hash = await gitApi.commit(repoId, message, amend, false);
      toastSuccess(`${amend ? "已修改上一次提交" : "已提交"}：${hash.slice(0, 7)}`);
      setMessage("");
      setAmend(false);
    } catch (e) {
      toastError(errorMessage(e));
    } finally {
      setCommitting(false);
      await onRefresh();
    }
  };

  const toggleAmend = async (on: boolean) => {
    setAmend(on);
    // 勾上「修改上一次提交」：说明框是空的就把上一次的说明拿进来
    if (on && !message.trim()) {
      try {
        setMessage(await gitApi.lastMessage(repoId));
      } catch {
        // 拿不到就空着
      }
    }
  };

  if (statusError) return <ErrorState className="m-3" message={statusError} onRetry={() => void onRefresh()} />;
  if (!status) return <Loading className="p-3" />;

  const section = (key: string, title: string, list: GitFileChange[], side: Side, bulk: React.ReactNode) => {
    if (list.length === 0) return null;
    const isFolded = folded[key];
    return (
      <div data-git-section={key}>
        <div className="group/sec sticky top-0 z-[1] flex h-7 items-center gap-1 border-b border-line/60 bg-panel px-1.5 text-[11px] font-medium text-muted">
          <button className="flex min-w-0 flex-1 items-center gap-1 text-left hover:text-fg" onClick={() => setFolded((f) => ({ ...f, [key]: !f[key] }))}>
            {isFolded ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
            <span className="truncate">{title}</span>
            <span className="rounded-full bg-hover px-1.5 text-[10px] leading-4">{list.length}</span>
          </button>
          <span className="flex items-center opacity-0 transition-opacity group-hover/sec:opacity-100 focus-within:opacity-100">{bulk}</span>
        </div>
        {!isFolded &&
          list.map((f) => {
            const on = current?.path === f.path && current.side === side;
            const code = side === "staged" ? (f.staged ?? "M") : side === "conflict" ? "U" : (f.worktree ?? "M");
            return (
              <div
                key={`${side}:${f.path}`}
                role="option"
                aria-selected={on}
                tabIndex={0}
                data-git-file={f.path}
                data-git-side={side}
                className={`group/row flex h-7 cursor-default items-center gap-1.5 pr-1 pl-5 text-[12px] outline-none ${on ? "bg-selected" : "hover:bg-hover focus-visible:bg-hover"}`}
                onClick={() => setPick({ path: f.path, side })}
                onKeyDown={(e) => {
                  if (e.key === " " || e.key === "Enter") {
                    e.preventDefault();
                    if (side === "work") void stage([f.path]);
                    else if (side === "staged") void unstage([f.path]);
                  }
                }}
                title={f.orig ? `${f.orig} → ${f.path}` : f.path}
              >
                <StatusBadge code={code} />
                <PathText path={f.path} orig={side === "staged" ? f.orig : null} />
                <span className={`ml-auto flex shrink-0 items-center ${on ? "" : "opacity-0 group-hover/row:opacity-100"}`}>
                  {side === "work" && (
                    <>
                      <IconBtn title="丢弃改动" danger disabled={busy} onClick={() => setDiscard({ paths: [f.path], untracked: f.untracked ? 1 : 0 })} data-git-act="discard">
                        <Undo2 size={13} />
                      </IconBtn>
                      <IconBtn title="暂存" disabled={busy} onClick={() => void stage([f.path])} data-git-act="stage">
                        <Plus size={13} />
                      </IconBtn>
                    </>
                  )}
                  {side === "staged" && (
                    <IconBtn title="取消暂存" disabled={busy} onClick={() => void unstage([f.path])} data-git-act="unstage">
                      <Minus size={13} />
                    </IconBtn>
                  )}
                  {side === "conflict" && (
                    <IconBtn title="标记为已解决（把改好的文件暂存）" disabled={busy} onClick={() => void stage([f.path])} data-git-act="resolve">
                      <Plus size={13} />
                    </IconBtn>
                  )}
                </span>
              </div>
            );
          })}
      </div>
    );
  };

  const nothing = files.length === 0;
  const canCommit = (staged.length > 0 || amend) && conflicts.length === 0;
  const shownDiff = diff && diff.key === diffKey ? diff.diff : null;
  const shownError = diffError && diffError.key === diffKey ? diffError.text : null;

  return (
    <div className="flex min-h-0 flex-1" data-git-changes>
      {/* 左：文件 + 提交框 */}
      <div className="flex w-[340px] min-w-[260px] shrink-0 flex-col border-r border-line">
        <div className="min-h-0 flex-1 overflow-auto" role="listbox" aria-label="改动的文件">
          {nothing ? (
            <Empty icon={<GitCommitHorizontal size={22} />} title="工作区是干净的" hint="没有要提交的改动。改了文件之后这里会自动刷新（也可以点上面的刷新）。" data-git-clean />
          ) : (
            <>
              {section("conflict", "有冲突", conflicts, "conflict", null)}
              {section(
                "staged",
                "已暂存",
                staged,
                "staged",
                <IconBtn title="全部取消暂存" disabled={busy} onClick={() => void unstage(staged.map((f) => f.path))} data-git-act="unstage-all">
                  <Minus size={13} />
                </IconBtn>,
              )}
              {section(
                "work",
                "未暂存的改动",
                work,
                "work",
                <>
                  <IconBtn title="全部丢弃" danger disabled={busy} onClick={() => setDiscard({ paths: work.map((f) => f.path), untracked: work.filter((f) => f.untracked).length })} data-git-act="discard-all">
                    <Undo2 size={13} />
                  </IconBtn>
                  <IconBtn title="全部暂存" disabled={busy} onClick={() => void stage(work.map((f) => f.path))} data-git-act="stage-all">
                    <Plus size={13} />
                  </IconBtn>
                </>,
              )}
            </>
          )}
        </div>
        {/* 提交框 */}
        <div className="shrink-0 border-t border-line bg-panel p-2" data-git-commit-box>
          {conflicts.length > 0 && (
            <div className="mb-2 flex items-start gap-1.5 rounded bg-danger/10 px-2 py-1.5 text-[11px] text-danger">
              <AlertTriangle size={13} className="mt-px shrink-0" />
              还有 {conflicts.length} 个冲突文件：改好之后点它右边的 + 标记为已解决，再提交
            </div>
          )}
          <textarea
            ref={msgRef}
            value={message}
            onChange={(e) => setMessage(e.target.value)}
            onKeyDown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                void doCommit();
              }
            }}
            rows={3}
            spellCheck={false}
            placeholder={amend ? "修改上一次提交的说明" : "提交说明（第一行是标题，空一行后写详细说明）"}
            aria-label="提交说明"
            className="block max-h-48 min-h-[64px] w-full resize-y rounded border border-line bg-bg px-2 py-1.5 text-[12px] leading-relaxed outline-none focus:border-accent"
          />
          <div className="mt-1.5 flex items-center gap-2">
            <label className="flex items-center gap-1 text-[11px] text-muted" title="把这次的改动并进上一次提交（会改写上一次提交：已经推送过的不要这么做）">
              <input type="checkbox" checked={amend} onChange={(e) => void toggleAmend(e.target.checked)} />
              修改上一次提交
            </label>
            <span className="ml-auto" />
            <Button variant="primary" onClick={() => void doCommit()} disabled={!canCommit || (!message.trim() && !amend)} loading={committing} title="⌘/Ctrl + Enter">
              {amend ? "修改提交" : staged.length > 0 ? `提交 ${staged.length} 个文件` : "提交"}
            </Button>
          </div>
          <button className="mt-1.5 block max-w-full truncate text-left text-[11px] text-muted hover:text-fg" onClick={onEditIdentity} data-git-identity title="提交者：点这里修改">
            {identity?.name || identity?.email ? (
              <>
                提交者：{identity.name ?? "（没设名字）"} &lt;{identity.email ?? "没设邮箱"}&gt;
              </>
            ) : (
              <span className="text-danger">还没设置提交用的名字和邮箱——点这里设置</span>
            )}
          </button>
        </div>
      </div>

      {/* 右：差异 */}
      <div className="flex min-w-0 flex-1 flex-col">
        {current && curFile ? (
          <>
            <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3">
              <StatusBadge code={current.side === "staged" ? (curFile.staged ?? "M") : current.side === "conflict" ? "U" : (curFile.worktree ?? "M")} />
              <span className="min-w-0 truncate font-mono text-[12px] select-text" data-git-diff-path>
                {current.path}
              </span>
              <span className="shrink-0 rounded bg-hover px-1.5 text-[10.5px] text-muted">{current.side === "staged" ? "已暂存" : current.side === "conflict" ? "冲突" : curFile.untracked ? "未跟踪" : "工作区"}</span>
              <span className="ml-auto flex shrink-0 items-center gap-1">
                {current.side === "work" && (
                  <>
                    <Button onClick={() => setDiscard({ paths: [current.path], untracked: curFile.untracked ? 1 : 0 })} disabled={busy}>
                      <Undo2 size={12} /> 丢弃
                    </Button>
                    <Button onClick={() => void stage([current.path])} disabled={busy}>
                      <Plus size={12} /> 暂存文件
                    </Button>
                  </>
                )}
                {current.side === "staged" && (
                  <Button onClick={() => void unstage([current.path])} disabled={busy}>
                    <Minus size={12} /> 取消暂存
                  </Button>
                )}
                {current.side === "conflict" && (
                  <Button variant="primary" onClick={() => void stage([current.path])} disabled={busy}>
                    标记为已解决
                  </Button>
                )}
              </span>
            </div>
            {current.side === "conflict" && (
              <div className="flex items-start gap-1.5 border-b border-line bg-amber-500/10 px-3 py-1.5 text-[11px] text-amber-800 dark:text-amber-300">
                <FileWarning size={13} className="mt-px shrink-0" />
                在编辑器里打开这个文件，处理 &lt;&lt;&lt;&lt;&lt;&lt;&lt; ======= &gt;&gt;&gt;&gt;&gt;&gt;&gt; 之间的冲突，保存后点「标记为已解决」
              </div>
            )}
            <DiffView
              diff={shownDiff}
              loading={!shownDiff && !shownError}
              error={shownError}
              onRetry={loadDiff}
              emptyText={curFile.untracked ? "空文件" : "没有内容差异（可能只改了权限）"}
              actions={
                current.side === "conflict"
                  ? null
                  : {
                      canStage: current.side === "work",
                      canUnstage: current.side === "staged",
                      canDiscard: current.side === "work" && !curFile.untracked,
                      busy,
                      onAction: hunkAction,
                      confirmDiscard: (hunks) => setDiscard({ paths: [current.path], hunks, untracked: 0 }),
                    }
              }
            />
          </>
        ) : (
          <Empty className="h-full" title={nothing ? "没有改动" : "选一个文件看差异"} />
        )}
      </div>

      <ConfirmDialog
        open={!!discard}
        title={discard?.hunks ? "丢弃这一段改动" : "丢弃改动"}
        confirmText="丢弃"
        message={
          discard && (
            <>
              {discard.hunks ? (
                <>这一段改动会恢复成原来的样子，</>
              ) : discard.paths.length === 1 ? (
                <>
                  <span className="font-mono">{discard.paths[0]}</span> 的改动会全部恢复成原来的样子，
                </>
              ) : (
                <>{discard.paths.length} 个文件的改动会全部恢复成原来的样子，</>
              )}
              <b>找不回来</b>。
              {discard.untracked > 0 && <> 其中 {discard.untracked} 个还没跟踪的文件会被直接删掉。</>}
            </>
          )
        }
        onClose={() => setDiscard(null)}
        onConfirm={async () => {
          if (!discard) return;
          try {
            if (discard.hunks && current) {
              const patch = await gitApi.makePatch(repoId, current.path, false, false, discard.hunks);
              await gitApi.applyPatch(repoId, patch, "discard");
            } else {
              await gitApi.discard(repoId, discard.paths);
            }
            toastSuccess("已丢弃");
          } finally {
            await onRefresh();
          }
        }}
      />
    </div>
  );
}
