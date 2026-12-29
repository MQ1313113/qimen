// 「历史」页：左边是提交列表（能搜索、分页），右边是选中提交的详情（说明、作者、文件列表、单个文件的差异）。
import * as ContextMenu from "@radix-ui/react-context-menu";
import { Copy, GitCommitHorizontal, RotateCcw, Search, Tag, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, ConfirmDialog, Empty, ErrorState, Loading, Modal } from "../../components/ui";
import { copyText } from "../../lib/clipboard";
import { errorMessage, gitApi, type GitCommit, type GitCommitDetail, type GitDiff } from "../../lib/ipc";
import { toastError, toastSuccess } from "../../stores/toast";
import { DiffView, NumStat } from "./DiffView";
import { fullTime, itemCls, menuCls, PathText, RefChip, refChips, relTime, StatusBadge, GitInput } from "./util";

const PAGE = 50;

export function HistoryPanel({
  repoId,
  rev,
  onChanged,
}: {
  repoId: string;
  /** 外面做了会改历史的事（提交、切换分支、合并…）就变一下，这里跟着重新读 */
  rev: number;
  onChanged: () => Promise<void>;
}) {
  const [base, setBase] = useState<{ key: string; list?: GitCommit[]; error?: string } | null>(null);
  const [extra, setExtra] = useState<{ key: string; list: GitCommit[] } | null>(null);
  const [more, setMore] = useState(false);
  const [search, setSearch] = useState("");
  const [query, setQuery] = useState("");
  const [retry, setRetry] = useState(0);
  const [selected, setSelected] = useState<string | null>(null);
  const [detail, setDetail] = useState<{ hash: string; data?: GitCommitDetail; error?: string } | null>(null);
  const [file, setFile] = useState<{ hash: string; path: string } | null>(null);
  const [fileDiff, setFileDiff] = useState<{ key: string; data?: GitDiff; error?: string } | null>(null);
  const [dialog, setDialog] = useState<null | { kind: "branch" | "tag" | "reset" | "revert" | "pick"; hash: string }>(null);
  const seq = useRef(0);

  // 搜索框停 250ms 再去查
  useEffect(() => {
    const t = setTimeout(() => setQuery(search.trim()), 250);
    return () => clearTimeout(t);
  }, [search]);

  const key = `${repoId}|${rev}|${query}|${retry}`;

  // 重新读第一页（结果带着 key，对不上就是还在读——不在 effect 里同步 setState）
  useEffect(() => {
    const s = ++seq.current;
    let live = true;
    gitApi.log(repoId, { skip: 0, limit: PAGE, search: query || null }).then(
      (list) => {
        if (!live || s !== seq.current) return;
        setBase({ key, list });
      },
      (e) => {
        if (!live || s !== seq.current) return;
        setBase({ key, error: errorMessage(e) });
      },
    );
    return () => {
      live = false;
    };
  }, [repoId, query, key]);

  const fresh = base && base.key === key ? base : null;
  const loading = !fresh;
  const error = fresh?.error ?? null;
  const commits = fresh?.list ? [...fresh.list, ...(extra && extra.key === key ? extra.list : [])] : [];
  // 没有选中的（或者选中的不在这次结果里）：默认看最新的一条
  const active = selected && commits.some((c) => c.hash === selected) ? selected : (commits[0]?.hash ?? null);
  const activeFile = file && file.hash === active ? file.path : null;

  const loadMore = async () => {
    if (more) return;
    setMore(true);
    try {
      const list = await gitApi.log(repoId, { skip: commits.length, limit: PAGE, search: query || null });
      setExtra((x) => ({ key, list: [...(x && x.key === key ? x.list : []), ...list] }));
    } catch (e) {
      toastError(errorMessage(e));
    } finally {
      setMore(false);
    }
  };

  // 选中提交的详情
  useEffect(() => {
    if (!active) return;
    let live = true;
    gitApi.show(repoId, active).then(
      (d) => live && setDetail({ hash: active, data: d }),
      (e) => live && setDetail({ hash: active, error: errorMessage(e) }),
    );
    return () => {
      live = false;
    };
  }, [repoId, active, rev]);

  // 选中文件的差异
  useEffect(() => {
    if (!active || !activeFile) return;
    let live = true;
    const k = `${active}|${activeFile}`;
    gitApi.commitDiff(repoId, active, activeFile).then(
      (d) => live && setFileDiff({ key: k, data: d }),
      (e) => live && setFileDiff({ key: k, error: errorMessage(e) }),
    );
    return () => {
      live = false;
    };
  }, [repoId, active, activeFile]);

  const shown = detail && detail.hash === active ? detail : null;
  const shownDiff = fileDiff && fileDiff.key === `${active}|${activeFile}` ? fileDiff : null;

  const hasMore = commits.length > 0 && commits.length % PAGE === 0;

  return (
    <div className="flex min-h-0 flex-1" data-git-history>
      {/* 左：提交列表 */}
      <div className="flex w-[360px] min-w-[280px] shrink-0 flex-col border-r border-line">
        <div className="flex h-9 shrink-0 items-center gap-1.5 border-b border-line px-2">
          <span className="relative flex min-w-0 flex-1 items-center">
            <Search size={12} className="pointer-events-none absolute left-2 text-muted" />
            <GitInput value={search} onChange={(e) => setSearch(e.target.value)} placeholder="搜索提交说明" aria-label="搜索提交说明" className="h-7 w-full pl-7!" />
            {search && (
              <button className="absolute right-1.5 rounded p-0.5 text-muted hover:text-fg" aria-label="清空搜索" onClick={() => setSearch("")}>
                <X size={12} />
              </button>
            )}
          </span>
        </div>
        <div className="min-h-0 flex-1 overflow-auto" role="listbox" aria-label="提交列表">
          {loading && commits.length === 0 ? (
            <Loading className="p-3" />
          ) : error ? (
            <ErrorState message={error} onRetry={() => setRetry((v) => v + 1)} />
          ) : commits.length === 0 ? (
            <Empty
              icon={<GitCommitHorizontal size={22} />}
              title={query ? "没有找到匹配的提交" : "还没有提交"}
              hint={query ? "换一个词试试" : "提交之后，历史会出现在这里"}
            />
          ) : (
            <>
              {commits.map((c) => {
                const on = c.hash === selected;
                return (
                  <ContextMenu.Root key={c.hash}>
                    <ContextMenu.Trigger asChild>
                      <div
                        role="option"
                        aria-selected={on}
                        data-git-commit={c.hash}
                        className={`cursor-default border-b border-line/50 px-2.5 py-2 outline-none ${on ? "bg-selected" : "hover:bg-hover"}`}
                        onClick={() => setSelected(c.hash)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            setSelected(c.hash);
                          }
                        }}
                        tabIndex={0}
                      >
                        <div className="flex items-center gap-1.5">
                          <span className="min-w-0 flex-1 truncate text-[12px] font-medium">{c.subject}</span>
                        </div>
                        <div className="mt-1 flex items-center gap-1.5 text-[11px] text-muted">
                          <span className="shrink-0 font-mono">{c.short}</span>
                          <span className="min-w-0 truncate">{c.author}</span>
                          <span className="ml-auto shrink-0">{relTime(c.committerTime)}</span>
                        </div>
                        {c.refs.length > 0 && (
                          <div className="mt-1 flex flex-wrap gap-1">
                            {refChips(c.refs).map((chip, i) => (
                              <RefChip key={i} chip={chip} />
                            ))}
                          </div>
                        )}
                      </div>
                    </ContextMenu.Trigger>
                    <ContextMenu.Portal>
                      <ContextMenu.Content className={menuCls}>
                        <ContextMenu.Item className={itemCls} onSelect={() => void copyText(c.hash, "已复制提交号")}>
                          <Copy size={12} /> 复制提交号
                        </ContextMenu.Item>
                        <ContextMenu.Item className={itemCls} onSelect={() => void copyText(c.subject, "已复制提交说明")}>
                          <Copy size={12} /> 复制提交说明
                        </ContextMenu.Item>
                        <ContextMenu.Separator className="my-1 h-px bg-line" />
                        <ContextMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "branch", hash: c.hash })}>
                          在此提交新建分支…
                        </ContextMenu.Item>
                        <ContextMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "tag", hash: c.hash })}>
                          <Tag size={12} /> 在此提交新建标签…
                        </ContextMenu.Item>
                        <ContextMenu.Separator className="my-1 h-px bg-line" />
                        <ContextMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "revert", hash: c.hash })}>
                          <RotateCcw size={12} /> 撤销此提交（Revert）
                        </ContextMenu.Item>
                        <ContextMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "pick", hash: c.hash })}>
                          拣选此提交（Cherry-pick）
                        </ContextMenu.Item>
                        <ContextMenu.Separator className="my-1 h-px bg-line" />
                        <ContextMenu.Item className={`${itemCls} text-danger`} onSelect={() => setDialog({ kind: "reset", hash: c.hash })}>
                          重置当前分支到此提交…
                        </ContextMenu.Item>
                      </ContextMenu.Content>
                    </ContextMenu.Portal>
                  </ContextMenu.Root>
                );
              })}
              {hasMore && (
                <div className="p-2 text-center">
                  <Button onClick={() => void loadMore()} loading={more}>
                    加载更多
                  </Button>
                </div>
              )}
            </>
          )}
        </div>
      </div>

      {/* 右：提交详情 */}
      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        {!active ? (
          <Empty className="h-full" icon={<GitCommitHorizontal size={22} />} title="选一次提交看看改了什么" />
        ) : shown?.error ? (
          <ErrorState message={shown.error} />
        ) : !shown?.data ? (
          <Loading className="p-3" />
        ) : (
          <>
            <div className="shrink-0 border-b border-line px-4 py-3" data-git-commit-detail>
              <div className="text-[14px] leading-snug font-medium break-words">{shown.data.subject}</div>
              {shown.data.body.trim() && <div className="mt-1.5 text-[12px] leading-relaxed whitespace-pre-wrap text-muted select-text">{shown.data.body.trim()}</div>}
              <div className="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 text-[11px] text-muted">
                <span className="flex items-center gap-1">
                  <span className="font-mono text-fg select-text">{shown.data.short}</span>
                  <button className="rounded p-0.5 hover:bg-hover hover:text-fg" title="复制完整提交号" aria-label="复制完整提交号" onClick={() => void copyText(shown.data!.hash, "已复制提交号")}>
                    <Copy size={11} />
                  </button>
                </span>
                <span>
                  {shown.data.author} &lt;{shown.data.authorEmail}&gt;
                </span>
                <span title={new Date(shown.data.committerTime * 1000).toLocaleString()}>{fullTime(shown.data.committerTime)}</span>
                {shown.data.parents.length > 0 && (
                  <span className="flex items-center gap-1">
                    父提交：
                    {shown.data.parents.map((p) => (
                      <button key={p} className="rounded bg-hover px-1 font-mono hover:text-fg" title="查看这个父提交" onClick={() => setSelected(p)}>
                        {p.slice(0, 7)}
                      </button>
                    ))}
                  </span>
                )}
                {shown.data.refs.length > 0 && (
                  <span className="flex flex-wrap gap-1">
                    {refChips(shown.data.refs).map((chip, i) => (
                      <RefChip key={i} chip={chip} />
                    ))}
                  </span>
                )}
              </div>
              <div className="mt-2 flex flex-wrap items-center gap-1.5">
                <Button onClick={() => setDialog({ kind: "branch", hash: shown.data!.hash })}>在此提交新建分支…</Button>
                <Button onClick={() => setDialog({ kind: "tag", hash: shown.data!.hash })}>打标签…</Button>
                <Button onClick={() => setDialog({ kind: "revert", hash: shown.data!.hash })}>撤销此提交</Button>
                <Button onClick={() => setDialog({ kind: "pick", hash: shown.data!.hash })}>拣选到当前分支</Button>
                <Button variant="danger-outline" onClick={() => setDialog({ kind: "reset", hash: shown.data!.hash })}>
                  重置到此提交…
                </Button>
              </div>
            </div>
            <div className="flex min-h-0 flex-1">
              <div className="w-[280px] shrink-0 overflow-auto border-r border-line py-1" role="listbox" aria-label="这次提交改动的文件">
                <div className="px-3 py-1 text-[11px] font-medium text-muted">改动的文件（{shown.data.files.length}）</div>
                {shown.data.files.length === 0 && <div className="px-3 py-2 text-[11px] text-muted">这次提交没有改动文件（空提交或合并提交）</div>}
                {shown.data.files.map((f) => {
                  const on = activeFile === f.path;
                  return (
                    <div
                      key={f.path}
                      role="option"
                      aria-selected={on}
                      data-git-commit-file={f.path}
                      tabIndex={0}
                      className={`flex h-7 cursor-default items-center gap-1.5 px-3 text-[12px] outline-none ${on ? "bg-selected" : "hover:bg-hover"}`}
                      onClick={() => active && setFile({ hash: active, path: f.path })}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          if (active) setFile({ hash: active, path: f.path });
                        }
                      }}
                      title={f.orig ? `${f.orig} → ${f.path}` : f.path}
                    >
                      <StatusBadge code={f.status} />
                      <PathText path={f.path} orig={f.orig} />
                      <span className="ml-auto">
                        <NumStat added={f.added} deleted={f.deleted} />
                      </span>
                    </div>
                  );
                })}
              </div>
              <div className="flex min-w-0 flex-1 flex-col">
                {!activeFile ? (
                  <Empty className="h-full" title="选一个文件看它这次改了什么" />
                ) : (
                  <>
                    <div className="flex h-8 shrink-0 items-center border-b border-line px-3 font-mono text-[11.5px] text-muted">
                      <span className="truncate">{activeFile}</span>
                    </div>
                    <DiffView diff={shownDiff?.data} loading={!shownDiff} error={shownDiff?.error} />
                  </>
                )}
              </div>
            </div>
          </>
        )}
      </div>

      {dialog?.kind === "branch" && (
        <BranchFromDialog
          hash={dialog.hash}
          onClose={() => setDialog(null)}
          onSubmit={async (name, checkout) => {
            await gitApi.branchCreate(repoId, name, dialog.hash, checkout);
            toastSuccess(checkout ? `已新建并切换到分支 ${name}` : `已新建分支 ${name}`);
            await onChanged();
          }}
        />
      )}
      {dialog?.kind === "tag" && (
        <TagDialog
          onClose={() => setDialog(null)}
          onSubmit={async (name, message) => {
            await gitApi.tagCreate(repoId, name, dialog.hash, message);
            toastSuccess(`已打标签 ${name}`);
            await onChanged();
          }}
        />
      )}
      {dialog?.kind === "revert" && (
        <ConfirmDialog
          open
          title="撤销这次提交"
          confirmText="撤销"
          message={
            <>
              会新建一次提交，把 <span className="font-mono">{dialog.hash.slice(0, 7)}</span> 的改动反过来做一遍（原来的提交还在历史里）。
            </>
          }
          onClose={() => setDialog(null)}
          onConfirm={async () => {
            try {
              await gitApi.revert(repoId, dialog.hash);
              toastSuccess("已撤销这次提交");
            } catch (e) {
              toastError(errorMessage(e));
            }
            await onChanged();
          }}
        />
      )}
      {dialog?.kind === "pick" && (
        <ConfirmDialog
          open
          tone="normal"
          title="拣选这次提交"
          confirmText="拣选"
          message={
            <>
              把 <span className="font-mono">{dialog.hash.slice(0, 7)}</span> 的改动应用到当前分支上（产生一次新提交）。
            </>
          }
          onClose={() => setDialog(null)}
          onConfirm={async () => {
            try {
              await gitApi.cherryPick(repoId, dialog.hash);
              toastSuccess("已拣选到当前分支");
            } catch (e) {
              toastError(errorMessage(e));
            }
            await onChanged();
          }}
        />
      )}
      {dialog?.kind === "reset" && (
        <ResetDialog
          hash={dialog.hash}
          onClose={() => setDialog(null)}
          onSubmit={async (mode) => {
            await gitApi.reset(repoId, dialog.hash, mode);
            toastSuccess("已重置");
            await onChanged();
          }}
        />
      )}
    </div>
  );
}

/** 在某个提交上新建分支 */
function BranchFromDialog({ hash, onClose, onSubmit }: { hash: string; onClose: () => void; onSubmit: (name: string, checkout: boolean) => Promise<void> }) {
  const [name, setName] = useState("");
  const [checkout, setCheckout] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await onSubmit(name.trim(), checkout);
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={`在 ${hash.slice(0, 7)} 上新建分支`}
      width={380}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" type="submit" form="git-branch-from" disabled={!name.trim()} loading={busy}>
            新建分支
          </Button>
        </>
      }
    >
      <form id="git-branch-from" onSubmit={submit} className="flex flex-col gap-2">
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        <GitInput autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="分支名，例如 feature/login" aria-label="分支名" />
        <label className="flex items-center gap-1.5 text-[12px]">
          <input type="checkbox" checked={checkout} onChange={(e) => setCheckout(e.target.checked)} />
          建好后切换到这个分支
        </label>
      </form>
    </Modal>
  );
}

/** 新建标签 */
export function TagDialog({ onClose, onSubmit }: { onClose: () => void; onSubmit: (name: string, message: string | null) => Promise<void> }) {
  const [name, setName] = useState("");
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await onSubmit(name.trim(), message.trim() || null);
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="新建标签"
      width={380}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" type="submit" form="git-tag-form" disabled={!name.trim()} loading={busy}>
            新建标签
          </Button>
        </>
      }
    >
      <form id="git-tag-form" onSubmit={submit} className="flex flex-col gap-2">
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        <GitInput autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="标签名，例如 v1.0.0" aria-label="标签名" />
        <textarea value={message} onChange={(e) => setMessage(e.target.value)} rows={3} placeholder="说明（可选；填了就是附注标签）" aria-label="标签说明" className="w-full rounded border border-line bg-bg px-2 py-1.5 text-[12px] outline-none focus:border-accent" />
      </form>
    </Modal>
  );
}

/** 重置到某个提交：三种方式说明清楚 */
export function ResetDialog({ hash, onClose, onSubmit }: { hash: string; onClose: () => void; onSubmit: (mode: "soft" | "mixed" | "hard") => Promise<void> }) {
  const [mode, setMode] = useState<"soft" | "mixed" | "hard">("mixed");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const opts: { value: "soft" | "mixed" | "hard"; title: string; hint: string }[] = [
    { value: "soft", title: "Soft：只挪分支", hint: "之后的改动都留在「已暂存」里，可以接着提交" },
    { value: "mixed", title: "Mixed：挪分支 + 取消暂存", hint: "改动留在工作区，不暂存（默认）" },
    { value: "hard", title: "Hard：全部丢掉", hint: "之后的提交和所有没提交的改动都没了，找不回来" },
  ];
  const run = async () => {
    setBusy(true);
    setError(null);
    try {
      await onSubmit(mode);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={`重置当前分支到 ${hash.slice(0, 7)}`}
      width={420}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="danger" onClick={() => void run()} loading={busy}>
            重置
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-1.5">
        <div className="mb-1 text-[12px] text-muted">之后提交的东西会从这个分支上拿掉（别的分支不受影响）。</div>
        {opts.map((o) => (
          <label key={o.value} className={`flex cursor-default items-start gap-2 rounded border px-2.5 py-2 text-[12px] ${mode === o.value ? "border-accent bg-accent/5" : "border-line hover:bg-hover"}`} data-git-reset-mode={o.value}>
            <input type="radio" name="git-reset-mode" className="mt-0.5" checked={mode === o.value} onChange={() => setMode(o.value)} />
            <span className="min-w-0">
              <span className="block font-medium">{o.title}</span>
              <span className="block text-[11px] text-muted">{o.hint}</span>
            </span>
          </label>
        ))}
        {mode === "hard" && (
          <div className="mt-1 rounded bg-danger/10 px-2.5 py-1.5 text-[11px] text-danger" data-git-reset-warn>
            选 Hard 会丢掉所有没提交的改动，而且找不回来。
          </div>
        )}
        {error && <div className="mt-1 text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
      </div>
    </Modal>
  );
}
