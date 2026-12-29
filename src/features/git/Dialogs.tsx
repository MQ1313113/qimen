// Git 工作区里的几个对话框：仓库设置（身份 / .gitignore）、远程仓库、克隆、扫描出来的仓库清单。
import { Check, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";

import { Button, ConfirmDialog, Modal } from "../../components/ui";
import { errorMessage, gitApi, type GitRemote } from "../../lib/ipc";
import { toastSuccess } from "../../stores/toast";
import { GitInput } from "./util";

const areaCls = "w-full rounded border border-line bg-bg px-2 py-1.5 text-[12px] leading-relaxed outline-none focus:border-accent";

/** 仓库设置：提交者身份（这个仓库 / 全局）+ 往 .gitignore 里加一条 */
export function RepoSettingsDialog({ repoId, repoName, onClose, onSaved }: { repoId: string; repoName: string; onClose: () => void; onSaved: () => void }) {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [global, setGlobal] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pattern, setPattern] = useState("");
  const [adding, setAdding] = useState(false);

  useEffect(() => {
    let live = true;
    gitApi
      .identity(repoId)
      .then((i) => {
        if (!live) return;
        setName(i.name ?? "");
        setEmail(i.email ?? "");
        setLoaded(true);
      })
      .catch(() => live && setLoaded(true));
    return () => {
      live = false;
    };
  }, [repoId]);

  const saveIdentity = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim() || !email.trim()) {
      setError("名字和邮箱都要填");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await gitApi.identitySet(repoId, name.trim(), email.trim(), global);
      toastSuccess(global ? "已保存（对所有仓库生效）" : "已保存到这个仓库");
      onSaved();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setSaving(false);
    }
  };

  const addIgnore = async (e: React.FormEvent) => {
    e.preventDefault();
    const p = pattern.trim();
    if (!p) return;
    setAdding(true);
    setError(null);
    try {
      await gitApi.ignoreAdd(repoId, p);
      toastSuccess(`已把「${p}」加到 .gitignore`);
      setPattern("");
      onSaved();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setAdding(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={`仓库设置 · ${repoName}`}
      width={440}
      footer={<Button onClick={onClose}>关闭</Button>}
    >
      <div className="flex flex-col gap-5">
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        <form onSubmit={saveIdentity} className="flex flex-col gap-2" data-git-identity-form>
          <div className="text-[12px] font-medium">提交者身份</div>
          <div className="text-[11px] text-muted">提交记录里显示的名字和邮箱。只对这个仓库生效（不勾「全局」时）。</div>
          <label className="flex items-center gap-2 text-[12px]">
            <span className="w-12 shrink-0 text-muted">名字</span>
            <GitInput value={name} onChange={(e) => setName(e.target.value)} placeholder="例如：Zhang San" aria-label="提交者名字" disabled={!loaded} />
          </label>
          <label className="flex items-center gap-2 text-[12px]">
            <span className="w-12 shrink-0 text-muted">邮箱</span>
            <GitInput value={email} onChange={(e) => setEmail(e.target.value)} placeholder="例如：zhangsan@example.com" aria-label="提交者邮箱" disabled={!loaded} />
          </label>
          <label className="flex items-center gap-1.5 text-[12px]">
            <input type="checkbox" checked={global} onChange={(e) => setGlobal(e.target.checked)} />
            全局设置（写进 ~/.gitconfig，这台电脑上所有仓库都用它）
          </label>
          <div className="flex justify-end">
            <Button variant="primary" type="submit" loading={saving} disabled={!loaded}>
              保存身份
            </Button>
          </div>
        </form>
        <form onSubmit={addIgnore} className="flex flex-col gap-2 border-t border-line pt-4" data-git-ignore-form>
          <div className="text-[12px] font-medium">忽略文件（.gitignore）</div>
          <div className="text-[11px] text-muted">加一条到仓库根目录的 .gitignore：比如 <span className="font-mono">node_modules/</span>、<span className="font-mono">*.log</span>、<span className="font-mono">.env</span>。</div>
          <div className="flex items-center gap-2">
            <GitInput value={pattern} onChange={(e) => setPattern(e.target.value)} placeholder="要忽略的写法" aria-label="要忽略的写法" />
            <Button type="submit" loading={adding} disabled={!pattern.trim()}>
              添加
            </Button>
          </div>
        </form>
      </div>
    </Modal>
  );
}

/** 远程仓库：改名 / 改地址 / 删除 / 新增 */
export function RemotesDialog({ repoId, onClose, onChanged }: { repoId: string; onClose: () => void; onChanged: () => void }) {
  const [list, setList] = useState<GitRemote[] | null>(null);
  const [edits, setEdits] = useState<Record<string, string>>({});
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [removing, setRemoving] = useState<GitRemote | null>(null);

  const load = () => {
    gitApi
      .remotes(repoId)
      .then((r) => {
        setList(r);
        setEdits({});
      })
      .catch((e) => setError(errorMessage(e)));
  };
  useEffect(() => {
    load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [repoId]);

  const saveRow = async (r: GitRemote) => {
    const next = (edits[r.name] ?? r.url).trim();
    if (!next) return;
    setBusy(true);
    setError(null);
    try {
      await gitApi.remoteSet(repoId, r.name, next, false);
      toastSuccess(`已更新 ${r.name} 的地址`);
      load();
      onChanged();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const add = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim() || !url.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await gitApi.remoteSet(repoId, name.trim(), url.trim(), true);
      toastSuccess(`已添加远程仓库 ${name.trim()}`);
      setName("");
      setUrl("");
      load();
      onChanged();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title="远程仓库" width={520} footer={<Button onClick={onClose}>关闭</Button>}>
      <div className="flex flex-col gap-3" data-git-remotes-dialog>
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        {list === null ? (
          <div className="text-[12px] text-muted">读取中…</div>
        ) : list.length === 0 ? (
          <div className="text-[12px] text-muted">还没有远程仓库。在下面加一个（比如 GitHub / GitLab / 公司里的 Git 服务），之后才能拉取和推送。</div>
        ) : (
          <div className="flex flex-col gap-2">
            {list.map((r) => {
              const val = edits[r.name] ?? r.url;
              const dirty = val.trim() !== r.url;
              return (
                <div key={r.name} className="flex items-center gap-2" data-git-remote={r.name}>
                  <span className="w-20 shrink-0 truncate font-mono text-[12px]" title={r.name}>
                    {r.name}
                  </span>
                  <GitInput value={val} onChange={(e) => setEdits((x) => ({ ...x, [r.name]: e.target.value }))} aria-label={`${r.name} 的地址`} className="min-w-0 flex-1" />
                  <Button onClick={() => void saveRow(r)} disabled={!dirty || busy || !val.trim()}>
                    <Check size={12} /> 保存
                  </Button>
                  <Button variant="danger-outline" onClick={() => setRemoving(r)} disabled={busy} title="删除这个远程仓库">
                    <Trash2 size={12} />
                  </Button>
                </div>
              );
            })}
          </div>
        )}
        <form onSubmit={add} className="flex flex-col gap-2 border-t border-line pt-3" data-git-remote-add>
          <div className="text-[12px] font-medium">添加远程仓库</div>
          <div className="flex items-center gap-2">
            <GitInput value={name} onChange={(e) => setName(e.target.value)} placeholder="名称（例如 origin）" aria-label="远程仓库名称" className="w-32! shrink-0" />
            <GitInput value={url} onChange={(e) => setUrl(e.target.value)} placeholder="地址（例如 git@github.com:user/repo.git）" aria-label="远程仓库地址" className="min-w-0 flex-1" />
            <Button variant="primary" type="submit" loading={busy} disabled={!name.trim() || !url.trim()}>
              添加
            </Button>
          </div>
          <div className="text-[11px] text-muted">Qimen 里不输密码：HTTPS 地址请先在终端里用 git 拉取一次（或配好凭据管理器 / token），SSH 地址请确认密钥能直接登录。</div>
        </form>
      </div>
      <ConfirmDialog
        open={!!removing}
        title={`删除远程仓库 ${removing?.name ?? ""}`}
        confirmText="删除"
        message={
          removing && (
            <>
              只是去掉 <span className="font-mono">{removing.name}</span> 这个远程的名字和地址（{removing.url}），本地分支和提交不受影响。
            </>
          )
        }
        onClose={() => setRemoving(null)}
        onConfirm={async () => {
          if (!removing) return;
          try {
            await gitApi.remoteRemove(repoId, removing.name);
            toastSuccess(`已删除远程仓库 ${removing.name}`);
            load();
            onChanged();
          } finally {
            // 不管成没成，列表都重读一遍
            setTimeout(load, 0);
          }
        }}
      />
    </Modal>
  );
}

/** 克隆远程仓库：填地址、选一个空文件夹（或还不存在的文件夹） */
export function CloneDialog({ onClose, onDone }: { onClose: () => void; onDone: (repo: { id: string; name: string; path: string }) => void }) {
  const [url, setUrl] = useState("");
  const [dir, setDir] = useState("");
  const [busy, setBusy] = useState(false);
  const [job, setJob] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const pick = async () => {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const picked = await open({ title: "克隆到哪个文件夹（选一个空的文件夹）", multiple: false, directory: true }).catch(() => null);
    if (typeof picked === "string") setDir(picked);
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!url.trim() || !dir.trim() || busy) return;
    const j = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
    setJob(j);
    setBusy(true);
    setError(null);
    try {
      const repo = await gitApi.clone(j, url.trim(), dir.trim());
      toastSuccess(`已克隆到 ${repo.path}`);
      onDone(repo);
      onClose();
    } catch (err) {
      const m = errorMessage(err);
      if (m.includes("git 被中断")) toastSuccess("已取消克隆");
      else setError(m);
    } finally {
      setBusy(false);
      setJob(null);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && !busy && onClose()}
      title="克隆远程仓库"
      width={480}
      footer={
        <>
          {busy && job && (
            <Button
              onClick={() => {
                void gitApi.cancel(job);
              }}
            >
              取消克隆
            </Button>
          )}
          <Button onClick={onClose} disabled={busy}>
            关闭
          </Button>
          <Button variant="primary" type="submit" form="git-clone-form" loading={busy} disabled={!url.trim() || !dir.trim()}>
            克隆
          </Button>
        </>
      }
    >
      <form id="git-clone-form" onSubmit={submit} className="flex flex-col gap-2.5">
        {error && <div className="text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        <label className="flex flex-col gap-1 text-[12px]">
          <span className="text-muted">仓库地址</span>
          <GitInput autoFocus value={url} onChange={(e) => setUrl(e.target.value)} placeholder="例如 git@github.com:user/repo.git 或 https://github.com/user/repo.git" aria-label="仓库地址" disabled={busy} />
        </label>
        <label className="flex flex-col gap-1 text-[12px]">
          <span className="text-muted">克隆到</span>
          <span className="flex items-center gap-2">
            <GitInput value={dir} onChange={(e) => setDir(e.target.value)} placeholder="选一个空的文件夹（或不存在的文件夹）" aria-label="克隆到哪个文件夹" disabled={busy} className="min-w-0 flex-1" />
            <Button onClick={() => void pick()} disabled={busy}>
              选择…
            </Button>
          </span>
        </label>
        <div className="text-[11px] leading-relaxed text-muted">克隆的时候走系统里的 git：SSH 密钥、凭据管理器照常生效；要输密码 / 确认指纹时请先在终端里用 git 拉一次。</div>
      </form>
    </Modal>
  );
}

/** 扫描文件夹找到的仓库：勾选要加的 */
export function ScanDialog({ root, paths, onClose, onDone }: { root: string; paths: string[]; onClose: () => void; onDone: (added: number) => void }) {
  const [picked, setPicked] = useState<Record<string, boolean>>(() => Object.fromEntries(paths.map((p) => [p, true])));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const count = paths.filter((p) => picked[p]).length;

  const add = async () => {
    setBusy(true);
    setError(null);
    let ok = 0;
    const failed: string[] = [];
    for (const p of paths.filter((x) => picked[x])) {
      try {
        await gitApi.add(p);
        ok++;
      } catch (e) {
        failed.push(`${p}：${errorMessage(e)}`);
      }
    }
    setBusy(false);
    if (ok > 0) toastSuccess(`已添加 ${ok} 个仓库`);
    if (failed.length > 0) setError(failed.join("\n"));
    onDone(ok);
    if (failed.length === 0) onClose();
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && !busy && onClose()}
      title={`在 ${root} 下面找到的仓库`}
      width={520}
      footer={
        <>
          <Button onClick={onClose} disabled={busy}>
            取消
          </Button>
          <Button variant="primary" onClick={() => void add()} loading={busy} disabled={count === 0}>
            添加所选（{count}）
          </Button>
        </>
      }
    >
      <div className="flex max-h-[320px] flex-col gap-1 overflow-auto" data-git-scan-list>
        {error && <div className="mb-1 text-[12px] break-words whitespace-pre-wrap text-danger select-text">{error}</div>}
        {paths.map((p) => (
          <label key={p} className="flex items-center gap-2 rounded px-1.5 py-1 text-[12px] hover:bg-hover">
            <input type="checkbox" checked={!!picked[p]} onChange={(e) => setPicked((x) => ({ ...x, [p]: e.target.checked }))} />
            <span className="min-w-0 truncate font-mono">{p}</span>
          </label>
        ))}
      </div>
    </Modal>
  );
}

/** 添加的文件夹不是仓库：问要不要在这里初始化 */
export function NotRepoDialog({ path, onClose, onInit }: { path: string; onClose: () => void; onInit: () => Promise<void> }) {
  return (
    <ConfirmDialog
      open
      tone="normal"
      title="这个文件夹还不是 Git 仓库"
      confirmText="在这里初始化仓库"
      width={420}
      message={
        <>
          <span className="font-mono break-all">{path}</span> 里还没有 Git 仓库。要在这里新建一个（git init）吗？只会在里面建一个 <span className="font-mono">.git</span> 文件夹，原来的文件不动。
        </>
      }
      onClose={onClose}
      onConfirm={onInit}
    />
  );
}

export { areaCls };
