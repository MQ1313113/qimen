// 「贮藏」页：git stash 的列表；保存（可选包含没跟踪的文件）、应用、弹出、丢弃。
import { Archive, ArchiveRestore, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, ConfirmDialog, Empty, ErrorState, Loading, Modal } from "../../components/ui";
import { errorMessage, gitApi, type GitStash } from "../../lib/ipc";
import { toastError, toastSuccess } from "../../stores/toast";
import { IconBtn } from "./DiffView";
import { fullTime, relTime, GitInput } from "./util";

export function StashPanel({ repoId, rev, onChanged }: { repoId: string; rev: number; onChanged: () => Promise<void> }) {
  const [list, setList] = useState<GitStash[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [saveOpen, setSaveOpen] = useState(false);
  const [drop, setDrop] = useState<GitStash | null>(null);
  const seq = useRef(0);

  const load = () => {
    const s = ++seq.current;
    gitApi
      .stashes(repoId)
      .then((v) => {
        if (s === seq.current) {
          setList(v);
          setError(null);
        }
      })
      .catch((e) => s === seq.current && setError(errorMessage(e)));
  };

  useEffect(() => {
    load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [repoId, rev]);

  const act = async (what: () => Promise<unknown>, ok: string) => {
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

  if (error) return <ErrorState className="m-3" message={error} onRetry={load} />;
  if (!list) return <Loading className="p-3" />;

  return (
    <div className="min-h-0 flex-1 overflow-auto" data-git-stashes>
      <div className="sticky top-0 z-[1] flex h-9 items-center gap-2 border-b border-line bg-panel px-3">
        <span className="text-[12px] font-medium">贮藏</span>
        <span className="text-[11px] text-muted">{list.length} 条</span>
        <span className="ml-auto">
          <Button onClick={() => setSaveOpen(true)}>
            <Archive size={12} /> 把当前改动藏起来
          </Button>
        </span>
      </div>
      <div className="mx-auto max-w-[880px] px-4 py-3">
        {list.length === 0 ? (
          <Empty
            icon={<Archive size={22} />}
            title="没有贮藏"
            hint="手上的改动还没做完、又要切去别的分支时，可以先把它藏起来（stash），回来再拿出来。"
          />
        ) : (
          <div className="overflow-hidden rounded-md border border-line">
            {list.map((s) => (
              <div key={s.index} data-git-stash={s.index} className="group flex items-center gap-2 border-b border-line/50 px-3 py-2 last:border-b-0 hover:bg-hover">
                <Archive size={13} className="shrink-0 text-muted" />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <span className="min-w-0 truncate text-[12px]">{s.message}</span>
                    <span className="shrink-0 rounded bg-hover px-1.5 font-mono text-[10px] leading-4 text-muted">stash@{"{"}
                      {s.index}
                      {"}"}
                    </span>
                  </div>
                  <div className="mt-0.5 flex items-center gap-1.5 text-[11px] text-muted">
                    <span className="shrink-0 font-mono">{s.hash.slice(0, 7)}</span>
                    {s.branch && <span className="truncate">在 {s.branch} 上</span>}
                    <span className="ml-auto shrink-0" title={fullTime(s.time)}>
                      {relTime(s.time)}
                    </span>
                  </div>
                </div>
                <span className="flex shrink-0 items-center gap-1">
                  <Button onClick={() => void act(() => gitApi.stashAction(repoId, s.index, "apply"), "已应用（贮藏还在）")} disabled={busy} title="把改动拿出来，贮藏保留">
                    应用
                  </Button>
                  <Button onClick={() => void act(() => gitApi.stashAction(repoId, s.index, "pop"), "已弹出（贮藏已删除）")} disabled={busy} title="把改动拿出来，同时删掉这条贮藏">
                    <ArchiveRestore size={12} /> 弹出
                  </Button>
                  <IconBtn title="丢弃这条贮藏" danger disabled={busy} onClick={() => setDrop(s)} data-git-act="drop-stash">
                    <Trash2 size={13} />
                  </IconBtn>
                </span>
              </div>
            ))}
          </div>
        )}
      </div>

      {saveOpen && (
        <StashSaveDialog
          onClose={() => setSaveOpen(false)}
          onSubmit={async (message, untracked) => {
            await gitApi.stashSave(repoId, message || null, untracked);
            toastSuccess("已把改动藏起来");
            await onChanged();
          }}
        />
      )}
      <ConfirmDialog
        open={!!drop}
        title="丢弃这条贮藏"
        confirmText="丢弃"
        message={
          drop && (
            <>
              这条贮藏里的改动会被删掉，<b>找不回来</b>。
            </>
          )
        }
        onClose={() => setDrop(null)}
        onConfirm={async () => {
          if (!drop) return;
          try {
            await gitApi.stashAction(repoId, drop.index, "drop");
            toastSuccess("已丢弃");
          } finally {
            await onChanged();
          }
        }}
      />
    </div>
  );
}

function StashSaveDialog({ onClose, onSubmit }: { onClose: () => void; onSubmit: (message: string, untracked: boolean) => Promise<void> }) {
  const [message, setMessage] = useState("");
  const [untracked, setUntracked] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await onSubmit(message.trim(), untracked);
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
      title="把当前改动藏起来"
      width={400}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" type="submit" form="git-stash-form" loading={busy}>
            藏起来
          </Button>
        </>
      }
    >
      <form id="git-stash-form" onSubmit={submit} className="flex flex-col gap-2">
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        <GitInput autoFocus value={message} onChange={(e) => setMessage(e.target.value)} placeholder="说明（可选），例如：登录页改到一半" aria-label="贮藏说明" />
        <label className="flex items-start gap-1.5 text-[12px]">
          <input type="checkbox" className="mt-0.5" checked={untracked} onChange={(e) => setUntracked(e.target.checked)} />
          <span>
            连没跟踪的文件一起藏起来
            <span className="block text-[11px] text-muted">不勾的话，新建还没 add 的文件会留在原地</span>
          </span>
        </label>
        <div className="text-[11px] text-muted">藏起来之后工作区会回到上次提交的样子，切分支、拉取都方便；回来后在「贮藏」里点「弹出」拿回来。</div>
      </form>
    </Modal>
  );
}
