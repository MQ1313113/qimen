// 「分支」页：本地分支 / 远程分支 / 标签。切换、合并、新建、重命名、删除。
import * as ContextMenu from "@radix-ui/react-context-menu";
import { Check, Copy, GitBranch, GitMerge, Tag, Pencil, Plus, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, ConfirmDialog, Empty, ErrorState, Loading, Modal, PromptDialog } from "../../components/ui";
import { copyText } from "../../lib/clipboard";
import { errorMessage, gitApi, type GitBranches, type GitRef, type GitTag as TagRow } from "../../lib/ipc";
import { toastError, toastSuccess } from "../../stores/toast";
import { IconBtn } from "./DiffView";
import { fullTime, itemCls, menuCls, relTime, GitInput } from "./util";

type Dialog =
  | { kind: "new" }
  | { kind: "rename"; from: string }
  | { kind: "delete"; name: string }
  | { kind: "tagNew" }
  | { kind: "tagDelete"; name: string };

export function BranchesPanel({
  repoId,
  rev,
  current,
  onChanged,
}: {
  repoId: string;
  rev: number;
  current: string | null;
  onChanged: () => Promise<void>;
}) {
  const [info, setInfo] = useState<GitBranches | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  // 普通删除被「还没合并」挡下之后，改成强制删除的确认框（单独一个 state：前一个框的 onClose 不会把它关掉）
  const [forceName, setForceName] = useState<string | null>(null);
  const seq = useRef(0);

  const load = () => {
    const s = ++seq.current;
    gitApi
      .branches(repoId)
      .then((b) => {
        if (s === seq.current) {
          setInfo(b);
          setError(null);
        }
      })
      .catch((e) => s === seq.current && setError(errorMessage(e)));
  };

  useEffect(() => {
    load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [repoId, rev]);

  const run = async (what: () => Promise<unknown>, ok: string) => {
    setBusy(true);
    try {
      await what();
      toastSuccess(ok);
    } catch (e) {
      toastError(errorMessage(e));
    } finally {
      setBusy(false);
      await onChanged();
    }
  };

  const checkout = (target: string) => run(() => gitApi.checkout(repoId, target), `已切换到 ${target}`);
  const merge = (name: string) => run(() => gitApi.merge(repoId, name), `已把 ${name} 合并进来`);

  if (error) return <ErrorState className="m-3" message={error} onRetry={load} />;
  if (!info) return <Loading className="p-3" />;

  const refRow = (b: GitRef, kind: "local" | "remote") => {
    const name = b.short;
    return (
      <ContextMenu.Root key={b.full}>
        <ContextMenu.Trigger asChild>
          <div
            data-git-branch={name}
            data-git-branch-kind={kind}
            className="group flex items-center gap-2 border-b border-line/50 px-3 py-2 hover:bg-hover"
          >
            <GitBranch size={13} className={b.current ? "shrink-0 text-accent" : "shrink-0 text-muted"} />
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-1.5">
                <span className={`truncate text-[12px] ${b.current ? "font-medium text-fg" : ""}`}>{name}</span>
                {b.current && (
                  <span className="shrink-0 rounded bg-accent/15 px-1.5 text-[10px] leading-4 text-accent" data-git-current>
                    当前
                  </span>
                )}
                {b.gone && <span className="shrink-0 rounded bg-hover px-1.5 text-[10px] leading-4 text-muted">远程分支已删</span>}
                {b.ahead > 0 && <span className="shrink-0 font-mono text-[10.5px] text-accent" title={`比上游多 ${b.ahead} 个提交`}>↑{b.ahead}</span>}
                {b.behind > 0 && <span className="shrink-0 font-mono text-[10.5px] text-amber-600 dark:text-amber-400" title={`比上游少 ${b.behind} 个提交`}>↓{b.behind}</span>}
                {kind === "local" && b.upstream && <span className="min-w-0 truncate font-mono text-[10.5px] text-muted">{b.upstream}</span>}
              </div>
              <div className="mt-0.5 flex items-center gap-1.5 text-[11px] text-muted">
                <span className="shrink-0 font-mono">{b.shortHash}</span>
                <span className="min-w-0 truncate">{b.subject}</span>
                <span className="ml-auto shrink-0" title={fullTime(b.time)}>
                  {relTime(b.time)}
                </span>
              </div>
            </div>
            <span className={`flex shrink-0 items-center gap-0.5 ${b.current ? "" : "opacity-0 group-hover:opacity-100 focus-within:opacity-100"}`}>
              {kind === "local" ? (
                <>
                  {!b.current && (
                    <IconBtn title="切换到这个分支" disabled={busy} onClick={() => void checkout(name)} data-git-act="checkout">
                      <Check size={13} />
                    </IconBtn>
                  )}
                  {!b.current && (
                    <IconBtn title={`把 ${name} 合并到当前分支`} disabled={busy} onClick={() => void merge(name)} data-git-act="merge">
                      <GitMerge size={13} />
                    </IconBtn>
                  )}
                  <IconBtn title="重命名" disabled={busy} onClick={() => setDialog({ kind: "rename", from: name })} data-git-act="rename">
                    <Pencil size={12} />
                  </IconBtn>
                  {!b.current && (
                    <IconBtn title="删除分支" danger disabled={busy} onClick={() => setDialog({ kind: "delete", name })} data-git-act="delete">
                      <Trash2 size={13} />
                    </IconBtn>
                  )}
                </>
              ) : (
                <IconBtn title="建一个同名的本地分支并切过去" disabled={busy} onClick={() => void checkout(name)} data-git-act="checkout">
                  <Check size={13} />
                </IconBtn>
              )}
            </span>
          </div>
        </ContextMenu.Trigger>
        <ContextMenu.Portal>
          <ContextMenu.Content className={menuCls}>
            {!b.current && (
              <ContextMenu.Item className={itemCls} onSelect={() => void checkout(name)}>
                {kind === "local" ? "切换到这个分支" : "建一个同名的本地分支并切过去"}
              </ContextMenu.Item>
            )}
            {kind === "local" && !b.current && (
              <ContextMenu.Item className={itemCls} onSelect={() => void merge(name)}>
                合并到当前分支
              </ContextMenu.Item>
            )}
            {kind === "local" && (
              <ContextMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "rename", from: name })}>
                重命名…
              </ContextMenu.Item>
            )}
            <ContextMenu.Item className={itemCls} onSelect={() => void copyText(name, "已复制分支名")}>
              <Copy size={12} /> 复制分支名
            </ContextMenu.Item>
            {kind === "local" && !b.current && (
              <>
                <ContextMenu.Separator className="my-1 h-px bg-line" />
                <ContextMenu.Item className={`${itemCls} text-danger`} onSelect={() => setDialog({ kind: "delete", name })}>
                  删除分支…
                </ContextMenu.Item>
              </>
            )}
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>
    );
  };

  const tagRow = (t: TagRow) => (
    <div key={t.name} data-git-tag={t.name} className="group flex items-center gap-2 border-b border-line/50 px-3 py-2 hover:bg-hover">
      <Tag size={13} className="shrink-0 text-emerald-600 dark:text-emerald-400" />
      <div className="min-w-0 flex-1">
        <div className="truncate font-mono text-[12px]">{t.name}</div>
        <div className="mt-0.5 flex items-center gap-1.5 text-[11px] text-muted">
          <span className="shrink-0 font-mono">{t.hash.slice(0, 7)}</span>
          <span className="min-w-0 truncate">{t.subject}</span>
          <span className="ml-auto shrink-0" title={fullTime(t.time)}>
            {relTime(t.time)}
          </span>
        </div>
      </div>
      <span className="flex shrink-0 items-center gap-0.5 opacity-0 group-hover:opacity-100 focus-within:opacity-100">
        <IconBtn title="删除标签" danger disabled={busy} onClick={() => setDialog({ kind: "tagDelete", name: t.name })} data-git-act="delete-tag">
          <Trash2 size={13} />
        </IconBtn>
      </span>
    </div>
  );

  return (
    <div className="min-h-0 flex-1 overflow-auto" data-git-branches>
      <div className="sticky top-0 z-[1] flex h-9 items-center gap-2 border-b border-line bg-panel px-3">
        <span className="text-[12px] font-medium">分支与标签</span>
        <span className="text-[11px] text-muted">
          本地 {info.local.length} · 远程 {info.remote.length} · 标签 {info.tags.length}
        </span>
        <span className="ml-auto flex items-center gap-1.5">
          <Button onClick={() => setDialog({ kind: "new" })}>
            <Plus size={12} /> 新建分支
          </Button>
          <Button onClick={() => setDialog({ kind: "tagNew" })}>
            <Tag size={12} /> 新建标签
          </Button>
        </span>
      </div>
      <div className="mx-auto max-w-[880px] px-4 py-3">
        <Group title="本地分支" count={info.local.length}>
          {info.local.length === 0 ? <div className="px-3 py-2 text-[11px] text-muted">还没有分支（还没有提交）</div> : info.local.map((b) => refRow(b, "local"))}
        </Group>
        {info.remote.length > 0 && (
          <Group title="远程分支" count={info.remote.length}>
            {info.remote.map((b) => refRow(b, "remote"))}
          </Group>
        )}
        <Group title="标签" count={info.tags.length}>
          {info.tags.length === 0 ? <div className="px-3 py-2 text-[11px] text-muted">还没有标签</div> : info.tags.map(tagRow)}
        </Group>
        {info.local.length === 0 && info.remote.length === 0 && info.tags.length === 0 && (
          <Empty icon={<GitBranch size={22} />} title="还没有分支" hint="提交一次之后，就会有一条默认分支" />
        )}
      </div>

      {dialog?.kind === "new" && (
        <NewBranchDialog
          current={current}
          onClose={() => setDialog(null)}
          onSubmit={async (name, checkoutAfter) => {
            await gitApi.branchCreate(repoId, name, null, checkoutAfter);
            toastSuccess(checkoutAfter ? `已新建并切换到 ${name}` : `已新建分支 ${name}`);
            await onChanged();
          }}
        />
      )}
      {dialog?.kind === "rename" && (
        <PromptDialog
          open
          title={`重命名分支 ${dialog.from}`}
          label="新的分支名"
          initial={dialog.from}
          onClose={() => setDialog(null)}
          onSubmit={async (to) => {
            await gitApi.branchRename(repoId, dialog.from, to);
            toastSuccess(`已改名为 ${to}`);
            await onChanged();
          }}
        />
      )}
      {dialog?.kind === "delete" && (
        <ConfirmDialog
          open
          title={`删除分支 ${dialog.name}`}
          confirmText="删除"
          message={
            <>
              会删掉本地的 <span className="font-mono">{dialog.name}</span> 分支。还没合并进别的分支的提交会一起丢掉。
            </>
          }
          onClose={() => setDialog(null)}
          onConfirm={async () => {
            try {
              await gitApi.branchDelete(repoId, dialog.name, false);
              toastSuccess(`已删除分支 ${dialog.name}`);
              await onChanged();
            } catch (e) {
              const m = errorMessage(e);
              if (m.includes("还没有合并") || m.includes("not fully merged")) {
                // 没合并：换成「强制删除」的确认框（这个框马上会被 onClose 关掉）
                setForceName(dialog.name);
                return;
              }
              throw e;
            }
          }}
        />
      )}
      {forceName && (
        <ConfirmDialog
          open
          title={`强制删除分支 ${forceName}`}
          confirmText="强制删除"
          message={
            <>
              分支 <span className="font-mono">{forceName}</span> 里还有没合并的提交，删掉之后那些提交就找不到了（除非记得提交号）。
            </>
          }
          onClose={() => setForceName(null)}
          onConfirm={async () => {
            try {
              await gitApi.branchDelete(repoId, forceName, true);
              toastSuccess(`已强制删除分支 ${forceName}`);
            } finally {
              await onChanged();
            }
          }}
        />
      )}
      {dialog?.kind === "tagNew" && (
        <NewTagDialog
          onClose={() => setDialog(null)}
          onSubmit={async (name, message) => {
            await gitApi.tagCreate(repoId, name, null, message);
            toastSuccess(`已打标签 ${name}`);
            await onChanged();
          }}
        />
      )}
      {dialog?.kind === "tagDelete" && (
        <ConfirmDialog
          open
          tone="normal"
          title={`删除标签 ${dialog.name}`}
          confirmText="删除"
          message={
            <>
              删掉标签 <span className="font-mono">{dialog.name}</span>？只是去掉这个标签，提交还在。
            </>
          }
          onClose={() => setDialog(null)}
          onConfirm={async () => {
            try {
              await gitApi.tagDelete(repoId, dialog.name);
              toastSuccess(`已删除标签 ${dialog.name}`);
            } finally {
              await onChanged();
            }
          }}
        />
      )}
    </div>
  );
}

function Group({ title, count, children }: { title: string; count: number; children: React.ReactNode }) {
  return (
    <div className="mb-4">
      <div className="mb-1 flex items-center gap-1.5 px-1 text-[11px] font-medium text-muted">
        {title}
        <span className="rounded-full bg-hover px-1.5 text-[10px] leading-4">{count}</span>
      </div>
      <div className="overflow-hidden rounded-md border border-line">{children}</div>
    </div>
  );
}

function NewBranchDialog({ current, onClose, onSubmit }: { current: string | null; onClose: () => void; onSubmit: (name: string, checkout: boolean) => Promise<void> }) {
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
      title="新建分支"
      width={380}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" type="submit" form="git-new-branch" disabled={!name.trim()} loading={busy}>
            新建分支
          </Button>
        </>
      }
    >
      <form id="git-new-branch" onSubmit={submit} className="flex flex-col gap-2">
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        <GitInput autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="分支名，例如 feature/login" aria-label="分支名" />
        <label className="flex items-center gap-1.5 text-[12px]">
          <input type="checkbox" checked={checkout} onChange={(e) => setCheckout(e.target.checked)} />
          建好后切换到这个分支
        </label>
        <div className="text-[11px] text-muted">从当前分支{current ? `（${current}）` : ""}的当前位置建</div>
      </form>
    </Modal>
  );
}

function NewTagDialog({ onClose, onSubmit }: { onClose: () => void; onSubmit: (name: string, message: string | null) => Promise<void> }) {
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
          <Button variant="primary" type="submit" form="git-new-tag" disabled={!name.trim()} loading={busy}>
            新建标签
          </Button>
        </>
      }
    >
      <form id="git-new-tag" onSubmit={submit} className="flex flex-col gap-2">
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        <GitInput autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="标签名，例如 v1.0.0" aria-label="标签名" />
        <textarea value={message} onChange={(e) => setMessage(e.target.value)} rows={3} placeholder="说明（可选；填了就是附注标签）" aria-label="标签说明" className="w-full rounded border border-line bg-bg px-2 py-1.5 text-[12px] outline-none focus:border-accent" />
      </form>
    </Modal>
  );
}
