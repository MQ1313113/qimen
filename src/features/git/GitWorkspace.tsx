// 工具 › Git：管理本机的 Git 仓库。
// 左边是仓库列表（加进来存在数据目录的 git-repos.json 里，只存路径和显示名）；右边是选中的仓库：
// 顶部是分支、领先 / 落后、抓取 / 拉取 / 推送；下面按页签分：更改（暂存 / 提交 / 差异）、历史、分支、贮藏。
import * as ContextMenu from "@radix-ui/react-context-menu";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import {
  AlertTriangle,
  ChevronDown,
  CloudDownload,
  Copy,
  FolderGit2,
  FolderOpen,
  FolderPlus,
  GitBranch,
  MoreHorizontal,
  Pencil,
  Pin,
  PinOff,
  RefreshCw,
  ScanSearch,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";

import { Button, ConfirmDialog, Empty, ErrorState, Loading, PromptDialog } from "../../components/ui";
import { copyText } from "../../lib/clipboard";
import { errorMessage, gitApi, type GitIdentity, type GitRef, type GitRepo, type GitStatus, type GitSummary, type GitSyncOpts } from "../../lib/ipc";
import { toastError, toastInfo, toastSuccess } from "../../stores/toast";
import { BranchesPanel } from "./BranchesPanel";
import { ChangesPanel } from "./ChangesPanel";
import { CloneDialog, NotRepoDialog, RemotesDialog, RepoSettingsDialog, ScanDialog } from "./Dialogs";
import { IconBtn } from "./DiffView";
import { HistoryPanel } from "./HistoryPanel";
import { StashPanel } from "./StashPanel";
import { itemCls, menuCls, newJob } from "./util";

const SELECTED_KEY = "qimen.git.selected";
const TAB_KEY = "qimen.git.tab";

type Tab = "changes" | "history" | "branches" | "stash";
const TABS: { id: Tab; label: string }[] = [
  { id: "changes", label: "更改" },
  { id: "history", label: "历史" },
  { id: "branches", label: "分支" },
  { id: "stash", label: "贮藏" },
];

type Dialog =
  | { kind: "settings" }
  | { kind: "remotes" }
  | { kind: "clone" }
  | { kind: "scan"; root: string; paths: string[] }
  | { kind: "notRepo"; path: string }
  | { kind: "rename"; repo: GitRepo }
  | { kind: "remove"; repo: GitRepo }
  | null;

const OP_LABEL: Record<string, string> = { merge: "合并", rebase: "变基（rebase）", "cherry-pick": "拣选（cherry-pick）", revert: "还原（revert）", bisect: "二分查找（bisect）" };
const OP_SHORT: Record<string, string> = { merge: "合并中", rebase: "变基中", "cherry-pick": "拣选中", revert: "还原中", bisect: "二分查找中" };
const SYNC_LABEL: Record<string, string> = { fetch: "抓取", pull: "拉取", push: "推送" };

const pickFolder = async (title: string): Promise<string | null> => {
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({ title, multiple: false, directory: true }).catch(() => null);
  return typeof picked === "string" ? picked : null;
};

export function GitWorkspace({ sidebarWidth, switcher }: { sidebarWidth: number; switcher: React.ReactNode }) {
  const [boot, setBoot] = useState<"loading" | "ok" | "nogit">("loading");
  const [bootErr, setBootErr] = useState<string | null>(null);
  const [bootRev, setBootRev] = useState(0);
  const [repos, setRepos] = useState<GitRepo[]>([]);
  const [reposLoaded, setReposLoaded] = useState(false);
  const [reposRev, setReposRev] = useState(0);
  const [summaries, setSummaries] = useState<Record<string, GitSummary>>({});
  const [selectedId, setSelectedId] = useState<string | null>(() => {
    try {
      return localStorage.getItem(SELECTED_KEY);
    } catch {
      return null;
    }
  });
  const [tab, setTabState] = useState<Tab>(() => {
    try {
      const v = localStorage.getItem(TAB_KEY);
      return v === "history" || v === "branches" || v === "stash" ? v : "changes";
    } catch {
      return "changes";
    }
  });
  const [statusRes, setStatusRes] = useState<{ id: string; data?: GitStatus; error?: string } | null>(null);
  const [identityRes, setIdentityRes] = useState<{ id: string; data: GitIdentity } | null>(null);
  const [rev, setRev] = useState(0);
  const [syncing, setSyncing] = useState<{ action: "fetch" | "pull" | "push"; job: string } | null>(null);
  const [dialog, setDialog] = useState<Dialog>(null);
  const [forcePush, setForcePush] = useState(false);

  // 先看有没有 git 命令
  useEffect(() => {
    let live = true;
    gitApi
      .version()
      .then(() => live && setBoot("ok"))
      .catch((e) => {
        if (!live) return;
        setBootErr(errorMessage(e));
        setBoot("nogit");
      });
    return () => {
      live = false;
    };
  }, [bootRev]);

  // 仓库列表 + 每个仓库的概况（左边的分支 / 改动数小徽章）
  useEffect(() => {
    if (boot !== "ok") return;
    let live = true;
    gitApi
      .repos()
      .then((list) => {
        if (!live) return;
        setRepos(list);
        setReposLoaded(true);
        setSelectedId((cur) => {
          const next = cur && list.some((r) => r.id === cur) ? cur : (list[0]?.id ?? null);
          if (next) {
            try {
              localStorage.setItem(SELECTED_KEY, next);
            } catch {
              // 存不下不要紧
            }
          }
          return next;
        });
        gitApi.summaries().then(
          (sums) => live && setSummaries(Object.fromEntries(sums.map((x) => [x.id, x]))),
          () => {},
        );
      })
      .catch((e) => {
        if (!live) return;
        setReposLoaded(true);
        toastError(errorMessage(e));
      });
    return () => {
      live = false;
    };
  }, [boot, reposRev]);

  // 选中的仓库：状态 + 提交者身份
  useEffect(() => {
    if (boot !== "ok" || !selectedId) return;
    let live = true;
    gitApi.status(selectedId).then(
      (s) => live && setStatusRes({ id: selectedId, data: s }),
      (e) => live && setStatusRes({ id: selectedId, error: errorMessage(e) }),
    );
    gitApi.identity(selectedId).then(
      (i) => live && setIdentityRes({ id: selectedId, data: i }),
      () => live && setIdentityRes({ id: selectedId, data: { name: null, email: null } }),
    );
    return () => {
      live = false;
    };
  }, [boot, selectedId]);

  const repo = repos.find((r) => r.id === selectedId) ?? null;
  const status = selectedId && statusRes?.id === selectedId ? (statusRes.data ?? null) : null;
  const statusError = selectedId && statusRes?.id === selectedId ? (statusRes.error ?? null) : null;
  const statusLoading = !!selectedId && !status && !statusError;
  const identity = selectedId && identityRes?.id === selectedId ? identityRes.data : null;

  const refresh = useCallback(async () => {
    if (!selectedId) return;
    setRev((v) => v + 1);
    try {
      const [s, sums] = await Promise.all([gitApi.status(selectedId), gitApi.summaries()]);
      setStatusRes({ id: selectedId, data: s });
      setSummaries(Object.fromEntries(sums.map((x) => [x.id, x])));
    } catch (e) {
      setStatusRes({ id: selectedId, error: errorMessage(e) });
    }
  }, [selectedId]);

  const reloadIdentity = useCallback(() => {
    if (!selectedId) return;
    gitApi.identity(selectedId).then(
      (i) => setIdentityRes({ id: selectedId, data: i }),
      () => setIdentityRes({ id: selectedId, data: { name: null, email: null } }),
    );
  }, [selectedId]);

  const setTab = (t: Tab) => {
    setTabState(t);
    try {
      localStorage.setItem(TAB_KEY, t);
    } catch {
      // 存不下不要紧
    }
  };

  const select = (id: string) => {
    if (id === selectedId) return;
    setSelectedId(id);
    try {
      localStorage.setItem(SELECTED_KEY, id);
    } catch {
      // 同上
    }
    gitApi.update(id, { touch: true }).then(
      () => setReposRev((v) => v + 1),
      () => {},
    );
  };

  const afterAdd = (id: string) => {
    try {
      localStorage.setItem(SELECTED_KEY, id);
    } catch {
      // 同上
    }
    setSelectedId(id);
    setReposRev((v) => v + 1);
  };

  const addRepo = async () => {
    const dir = await pickFolder("选择 Git 仓库所在的文件夹");
    if (!dir) return;
    try {
      const r = await gitApi.add(dir);
      toastSuccess(`已添加仓库 ${r.name}`);
      afterAdd(r.id);
    } catch (e) {
      const m = errorMessage(e);
      if (m.includes("不是 Git 仓库")) setDialog({ kind: "notRepo", path: dir });
      else toastError(m);
    }
  };

  const initRepo = async () => {
    const dir = await pickFolder("选择要初始化成 Git 仓库的文件夹");
    if (!dir) return;
    try {
      const r = await gitApi.init(dir);
      toastSuccess(`已在 ${r.name} 初始化仓库`);
      afterAdd(r.id);
    } catch (e) {
      toastError(errorMessage(e));
    }
  };

  const scanRepos = async () => {
    const dir = await pickFolder("选择要扫描的文件夹（往下找 4 层）");
    if (!dir) return;
    try {
      const paths = await gitApi.scan(dir);
      if (paths.length === 0) {
        toastInfo("这个文件夹下面没有找到 Git 仓库");
        return;
      }
      setDialog({ kind: "scan", root: dir, paths });
    } catch (e) {
      toastError(errorMessage(e));
    }
  };

  const reveal = async (path: string) => {
    try {
      const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
      await revealItemInDir(path);
    } catch (e) {
      toastError(errorMessage(e));
    }
  };

  const doSync = async (action: "fetch" | "pull" | "push", opts: GitSyncOpts) => {
    if (!selectedId || syncing) return;
    const job = newJob();
    setSyncing({ action, job });
    try {
      const text = await gitApi.sync(selectedId, job, action, opts);
      const label = `${SYNC_LABEL[action]}完成`;
      const first = text
        .split("\n")
        .map((l) => l.trim())
        .filter(Boolean)[0];
      toastSuccess(first ? `${label}：${first}` : label);
    } catch (e) {
      const m = errorMessage(e);
      if (m.includes("git 被中断")) toastInfo(`已取消${SYNC_LABEL[action]}`);
      else toastError(m);
    } finally {
      setSyncing(null);
      await refresh();
    }
  };

  const push = async (force = false) => {
    if (!selectedId || !status || syncing) return;
    if (!status.branch) {
      toastError("现在不在任何分支上（分离 HEAD），先切到一个分支再推送");
      return;
    }
    if (status.upstream) {
      await doSync("push", { force });
      return;
    }
    // 还没有上游：推到 origin（没有就第一个远程），并设成上游
    try {
      const remotes = await gitApi.remotes(selectedId);
      if (remotes.length === 0) {
        toastError("还没有配置远程仓库：先在右上角「⋯ → 远程仓库…」里加一个");
        return;
      }
      const r = remotes.find((x) => x.name === "origin") ?? remotes[0];
      await doSync("push", { remote: r.name, branch: status.branch, setUpstream: true, force });
    } catch (e) {
      toastError(errorMessage(e));
    }
  };

  const doOp = async (action: "continue" | "abort" | "skip") => {
    if (!selectedId) return;
    try {
      await gitApi.operation(selectedId, action);
      toastSuccess(action === "abort" ? "已中止" : action === "skip" ? "已跳过" : "已完成");
    } catch (e) {
      toastError(errorMessage(e));
    }
    await refresh();
  };

  const switchBranch = async (name: string) => {
    if (!selectedId) return;
    try {
      await gitApi.checkout(selectedId, name);
      toastSuccess(`已切换到 ${name}`);
    } catch (e) {
      toastError(errorMessage(e));
    }
    await refresh();
  };

  const canSync = !!status && !syncing && !status.operation;

  return (
    <div className="flex h-full bg-bg text-[12px]" data-git-workspace>
      <aside className="flex shrink-0 flex-col border-r border-line bg-panel" style={{ width: sidebarWidth }}>
        {switcher}
        <div className="flex items-center gap-0.5 px-2 py-1.5">
          <span className="min-w-0 flex-1 truncate text-[12px] font-medium">仓库</span>
          <IconBtn title="添加本地仓库…" onClick={() => void addRepo()} data-git-add>
            <FolderPlus size={14} />
          </IconBtn>
          <DropdownMenu.Root>
            <DropdownMenu.Trigger asChild>
              <button className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded p-1 text-muted hover:bg-hover hover:text-fg" title="更多添加方式" aria-label="更多添加方式" data-git-add-more>
                <MoreHorizontal size={14} />
              </button>
            </DropdownMenu.Trigger>
            <DropdownMenu.Portal>
              <DropdownMenu.Content className={menuCls} align="end">
                <DropdownMenu.Item className={itemCls} onSelect={() => void addRepo()}>
                  <FolderPlus size={12} /> 添加本地仓库…
                </DropdownMenu.Item>
                <DropdownMenu.Item className={itemCls} onSelect={() => void scanRepos()}>
                  <ScanSearch size={12} /> 扫描文件夹里的仓库…
                </DropdownMenu.Item>
                <DropdownMenu.Item className={itemCls} onSelect={() => void initRepo()}>
                  <FolderGit2 size={12} /> 初始化新仓库…
                </DropdownMenu.Item>
                <DropdownMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "clone" })}>
                  <CloudDownload size={12} /> 克隆远程仓库…
                </DropdownMenu.Item>
              </DropdownMenu.Content>
            </DropdownMenu.Portal>
          </DropdownMenu.Root>
        </div>
        <div className="min-h-0 flex-1 overflow-auto" role="listbox" aria-label="仓库列表">
          {repos.map((r) => (
            <RepoItem
              key={r.id}
              repo={r}
              summary={summaries[r.id]}
              active={r.id === selectedId}
              onSelect={() => select(r.id)}
              onPin={() => {
                void gitApi.update(r.id, { pinned: !r.pinned }).then(
                  () => setReposRev((v) => v + 1),
                  (e) => toastError(errorMessage(e)),
                );
              }}
              onRename={() => setDialog({ kind: "rename", repo: r })}
              onReveal={() => void reveal(r.path)}
              onRemove={() => setDialog({ kind: "remove", repo: r })}
            />
          ))}
          {reposLoaded && repos.length === 0 && (
            <div className="px-3 py-4 text-center text-[11px] leading-relaxed text-muted" data-git-no-repos>
              还没有仓库。
              <br />
              点上面的文件夹图标加一个本地仓库。
            </div>
          )}
        </div>
      </aside>

      <div className="flex min-w-0 flex-1 flex-col">
        {boot === "loading" ? (
          <Loading className="m-4" />
        ) : boot === "nogit" ? (
          <ErrorState
            className="m-4"
            message={bootErr ?? "没有找到 git 命令"}
            onRetry={() => {
              setBoot("loading");
              setBootRev((v) => v + 1);
            }}
          />
        ) : !repo ? (
          <Empty
            className="h-full"
            icon={<FolderGit2 size={28} />}
            title="还没有 Git 仓库"
            hint="把本机的 Git 仓库加进来：选一个仓库的文件夹，或者扫描一个目录自动找。Qimen 只记路径，不会动你的文件。"
            action={
              <span className="flex flex-wrap items-center justify-center gap-1.5">
                <Button variant="primary" onClick={() => void addRepo()}>
                  <FolderPlus size={12} /> 添加本地仓库…
                </Button>
                <Button onClick={() => void scanRepos()}>
                  <ScanSearch size={12} /> 扫描文件夹…
                </Button>
                <Button onClick={() => void initRepo()}>初始化新仓库…</Button>
                <Button onClick={() => setDialog({ kind: "clone" })}>
                  <CloudDownload size={12} /> 克隆远程仓库…
                </Button>
              </span>
            }
          />
        ) : (
          <>
            {/* 顶部：仓库名、分支、领先 / 落后、同步按钮 */}
            <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3" data-git-header>
              <FolderGit2 size={15} className="shrink-0 text-muted" />
              <span className="max-w-[200px] shrink-0 truncate text-[13px] font-medium" title={repo.name}>
                {repo.name}
              </span>
              <span className="min-w-0 max-w-[300px] truncate font-mono text-[11px] text-muted" title={repo.path} data-git-path>
                {repo.path}
              </span>
              {status && (
                <>
                  <BranchMenu repoId={repo.id} status={status} onSwitch={(name) => void switchBranch(name)} />
                  {(status.ahead > 0 || status.behind > 0) && (
                    <span className="flex shrink-0 items-center gap-1 font-mono text-[11px]" data-git-ab>
                      {status.ahead > 0 && (
                        <span className="text-accent" title={`比远程多 ${status.ahead} 个提交（可以推送）`}>
                          ↑{status.ahead}
                        </span>
                      )}
                      {status.behind > 0 && (
                        <span className="text-amber-600 dark:text-amber-400" title={`比远程少 ${status.behind} 个提交（可以拉取）`}>
                          ↓{status.behind}
                        </span>
                      )}
                    </span>
                  )}
                </>
              )}
              <span className="ml-auto flex shrink-0 items-center gap-1">
                {syncing && (
                  <Button onClick={() => void gitApi.cancel(syncing.job)} data-git-cancel title="停掉正在进行的远程操作">
                    <X size={12} /> 取消{SYNC_LABEL[syncing.action]}
                  </Button>
                )}
                <IconBtn title="刷新（重新读仓库状态）" onClick={() => void refresh()} data-git-refresh>
                  <RefreshCw size={13} />
                </IconBtn>
                <Button onClick={() => void doSync("fetch", { all: true, prune: true })} disabled={!canSync} loading={syncing?.action === "fetch"} data-git-sync="fetch" title="抓取远程的最新提交和分支（不改工作区）">
                  <CloudDownload size={12} /> 抓取
                </Button>
                <span className="flex items-center gap-0.5">
                  <Button onClick={() => void doSync("pull", {})} disabled={!canSync || !status?.branch} loading={syncing?.action === "pull"} data-git-sync="pull" title="拉取：把远程的提交拿下来（默认只允许快进合并）">
                    <CloudDownload size={12} /> 拉取
                  </Button>
                  <DropdownMenu.Root>
                    <DropdownMenu.Trigger asChild>
                      <button
                        className="inline-flex h-7 w-5 shrink-0 items-center justify-center rounded border border-line bg-panel text-muted hover:bg-hover hover:text-fg disabled:opacity-50"
                        title="更多拉取方式"
                        aria-label="更多拉取方式"
                        disabled={!canSync || !status?.branch}
                        data-git-pull-more
                      >
                        <ChevronDown size={12} />
                      </button>
                    </DropdownMenu.Trigger>
                    <DropdownMenu.Portal>
                      <DropdownMenu.Content className={menuCls} align="end">
                        <DropdownMenu.Item className={itemCls} onSelect={() => void doSync("pull", {})}>
                          拉取（只允许快进）
                        </DropdownMenu.Item>
                        <DropdownMenu.Item className={itemCls} onSelect={() => void doSync("pull", { merge: true })}>
                          拉取并合并（本地和远程分叉时生成合并提交）
                        </DropdownMenu.Item>
                        <DropdownMenu.Item className={itemCls} onSelect={() => void doSync("pull", { rebase: true })}>
                          拉取并变基（把本地提交挪到远程后面）
                        </DropdownMenu.Item>
                      </DropdownMenu.Content>
                    </DropdownMenu.Portal>
                  </DropdownMenu.Root>
                </span>
                <Button
                  variant={status && (status.ahead > 0 || !status.upstream) ? "primary" : "default"}
                  onClick={() => void push()}
                  disabled={!canSync || !status?.branch}
                  loading={syncing?.action === "push"}
                  data-git-sync="push"
                  title="推送：把本地的提交推到远程"
                >
                  <Upload size={12} /> 推送
                </Button>
                <DropdownMenu.Root>
                  <DropdownMenu.Trigger asChild>
                    <button className="inline-flex h-7 w-6 shrink-0 items-center justify-center rounded p-1 text-muted hover:bg-hover hover:text-fg" title="更多" aria-label="更多仓库操作" data-git-more>
                      <MoreHorizontal size={15} />
                    </button>
                  </DropdownMenu.Trigger>
                  <DropdownMenu.Portal>
                    <DropdownMenu.Content className={menuCls} align="end">
                      <DropdownMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "remotes" })}>
                        远程仓库…
                      </DropdownMenu.Item>
                      <DropdownMenu.Item className={itemCls} onSelect={() => setDialog({ kind: "settings" })}>
                        仓库设置（身份、.gitignore）…
                      </DropdownMenu.Item>
                      <DropdownMenu.Separator className="my-1 h-px bg-line" />
                      <DropdownMenu.Item className={itemCls} onSelect={() => void reveal(repo.path)}>
                        <FolderOpen size={12} /> 打开所在文件夹
                      </DropdownMenu.Item>
                      <DropdownMenu.Item className={itemCls} onSelect={() => void copyText(repo.path, "已复制仓库路径")}>
                        <Copy size={12} /> 复制仓库路径
                      </DropdownMenu.Item>
                      <DropdownMenu.Separator className="my-1 h-px bg-line" />
                      <DropdownMenu.Item className={`${itemCls} text-danger`} disabled={!status?.branch} onSelect={() => setForcePush(true)}>
                        强制推送（--force-with-lease）…
                      </DropdownMenu.Item>
                    </DropdownMenu.Content>
                  </DropdownMenu.Portal>
                </DropdownMenu.Root>
              </span>
            </div>

            {/* 进行中的操作（合并 / 变基 / 拣选 / 还原 / 二分） */}
            {status?.operation && (
              <div className="flex shrink-0 items-center gap-2 border-b border-line bg-amber-500/10 px-3 py-1.5 text-[12px] text-amber-800 dark:text-amber-300" data-git-op-banner={status.operation}>
                <AlertTriangle size={13} className="shrink-0" />
                <span className="min-w-0 flex-1 truncate">
                  {OP_LABEL[status.operation] ?? status.operation}还没做完
                  {status.operation === "merge" ? "：有冲突的话先在「更改」里改好、点 + 标记为已解决" : "：有冲突的话先在「更改」里改好、标记为已解决"}
                </span>
                <Button variant="primary" onClick={() => void doOp("continue")} data-git-op="continue">
                  {status.operation === "merge" ? "完成合并" : "继续"}
                </Button>
                {["rebase", "cherry-pick", "revert"].includes(status.operation) && (
                  <Button onClick={() => void doOp("skip")} data-git-op="skip">
                    跳过这一步
                  </Button>
                )}
                <Button variant="danger-outline" onClick={() => void doOp("abort")} data-git-op="abort">
                  中止
                </Button>
              </div>
            )}

            {/* 页签 */}
            <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line bg-panel px-2" role="tablist" aria-label="Git 页面">
              {TABS.map((t) => {
                const on = tab === t.id;
                return (
                  <button
                    key={t.id}
                    role="tab"
                    aria-selected={on}
                    data-git-tab={t.id}
                    className={`relative flex h-9 items-center gap-1 px-2.5 text-[12px] transition-colors ${on ? "font-medium text-fg" : "text-muted hover:text-fg"}`}
                    onClick={() => setTab(t.id)}
                  >
                    {t.label}
                    {t.id === "changes" && status && status.files.length > 0 && (
                      <span className={`rounded-full px-1.5 text-[10px] leading-4 ${status.files.some((f) => f.conflict) ? "bg-danger/15 text-danger" : "bg-accent/15 text-accent"}`} data-git-changes-count>
                        {status.files.length}
                      </span>
                    )}
                    <span className={`absolute inset-x-2 -bottom-px h-0.5 rounded-full ${on ? "bg-accent" : "bg-transparent"}`} />
                  </button>
                );
              })}
            </div>

            {statusError ? (
              <ErrorState
                className="m-3"
                message={statusError}
                onRetry={() => void refresh()}
                retryText="重试"
              />
            ) : statusLoading && tab === "changes" ? (
              <Loading className="p-3" />
            ) : tab === "changes" ? (
              <ChangesPanel key={repo.id} repoId={repo.id} status={status} statusError={statusError} onRefresh={refresh} identity={identity} onEditIdentity={() => setDialog({ kind: "settings" })} />
            ) : tab === "history" ? (
              <HistoryPanel key={repo.id} repoId={repo.id} rev={rev} onChanged={refresh} />
            ) : tab === "branches" ? (
              <BranchesPanel key={repo.id} repoId={repo.id} rev={rev} current={status?.branch ?? null} onChanged={refresh} />
            ) : (
              <StashPanel key={repo.id} repoId={repo.id} rev={rev} onChanged={refresh} />
            )}
          </>
        )}
      </div>

      {/* 对话框 */}
      {dialog?.kind === "settings" && selectedId && repo && (
        <RepoSettingsDialog
          repoId={selectedId}
          repoName={repo.name}
          onClose={() => setDialog(null)}
          onSaved={() => {
            reloadIdentity();
            void refresh();
          }}
        />
      )}
      {dialog?.kind === "remotes" && selectedId && <RemotesDialog repoId={selectedId} onClose={() => setDialog(null)} onChanged={() => void refresh()} />}
      {dialog?.kind === "clone" && <CloneDialog onClose={() => setDialog(null)} onDone={(r) => afterAdd(r.id)} />}
      {dialog?.kind === "scan" && (
        <ScanDialog
          root={dialog.root}
          paths={dialog.paths}
          onClose={() => setDialog(null)}
          onDone={(added) => {
            if (added > 0) setReposRev((v) => v + 1);
          }}
        />
      )}
      {dialog?.kind === "notRepo" && (
        <NotRepoDialog
          path={dialog.path}
          onClose={() => setDialog(null)}
          onInit={async () => {
            const r = await gitApi.init(dialog.path);
            toastSuccess(`已在 ${r.name} 初始化仓库`);
            afterAdd(r.id);
          }}
        />
      )}
      {dialog?.kind === "rename" && (
        <PromptDialog
          open
          title="重命名仓库"
          label="显示名（只改 Qimen 里显示的名字，不改文件夹）"
          initial={dialog.repo.name}
          onClose={() => setDialog(null)}
          onSubmit={async (name) => {
            await gitApi.update(dialog.repo.id, { name });
            toastSuccess("已改名");
            setReposRev((v) => v + 1);
          }}
        />
      )}
      {dialog?.kind === "remove" && (
        <ConfirmDialog
          open
          tone="normal"
          title={`从列表移除 ${dialog.repo.name}`}
          confirmText="移除"
          message={
            <>
              只是从 Qimen 的仓库列表里去掉，<b>不会删掉</b>磁盘上的文件：<span className="font-mono break-all">{dialog.repo.path}</span>
            </>
          }
          onClose={() => setDialog(null)}
          onConfirm={async () => {
            const id = dialog.repo.id;
            await gitApi.remove(id);
            toastSuccess("已从列表移除");
            if (selectedId === id) {
              setSelectedId(null);
              try {
                localStorage.removeItem(SELECTED_KEY);
              } catch {
                // 同上
              }
            }
            setReposRev((v) => v + 1);
          }}
        />
      )}
      <ConfirmDialog
        open={forcePush}
        title="强制推送"
        confirmText="强制推送"
        message={
          <>
            用本地的分支覆盖远程分支（<span className="font-mono">--force-with-lease</span>）。远程上别人新推的提交可能会被覆盖掉；如果别人先推了，git 会拒绝。
          </>
        }
        onClose={() => setForcePush(false)}
        onConfirm={async () => {
          await push(true);
        }}
      />
    </div>
  );
}

/** 顶部的分支按钮：点开列出本地分支，点一个就切过去 */
function BranchMenu({ repoId, status, onSwitch }: { repoId: string; status: GitStatus; onSwitch: (name: string) => void }) {
  const [open, setOpen] = useState(false);
  const [branches, setBranches] = useState<{ key: string; list: GitRef[] | null } | null>(null);
  const key = `${repoId}|${status.head ?? ""}`;

  useEffect(() => {
    if (!open) return;
    let live = true;
    gitApi.branches(repoId).then(
      (b) => live && setBranches({ key, list: b.local }),
      () => live && setBranches({ key, list: [] }),
    );
    return () => {
      live = false;
    };
  }, [open, repoId, key]);

  const list = branches && branches.key === key ? branches.list : null;
  const label = status.detached ? `分离 HEAD（${status.head?.slice(0, 7) ?? "?"}）` : (status.branch ?? "（没有分支）");

  return (
    <DropdownMenu.Root open={open} onOpenChange={setOpen}>
      <DropdownMenu.Trigger asChild>
        <button
          className="flex h-7 max-w-[240px] shrink-0 items-center gap-1 rounded border border-line bg-panel px-2 text-[12px] hover:bg-hover"
          title="切换分支"
          aria-label="切换分支"
          data-git-branch-btn
        >
          <GitBranch size={12} className="shrink-0 text-accent" />
          <span className="min-w-0 truncate font-medium">{label}</span>
          <ChevronDown size={12} className="shrink-0 text-muted" />
        </button>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content className={menuCls} align="start">
          {list === null ? (
            <div className="px-2 py-1 text-[11px] text-muted">读取中…</div>
          ) : list.length === 0 ? (
            <div className="px-2 py-1 text-[11px] text-muted">还没有本地分支</div>
          ) : (
            list.map((b) => (
              <DropdownMenu.Item
                key={b.full}
                className={itemCls}
                data-git-branch-item={b.short}
                onSelect={() => {
                  if (!b.current) onSwitch(b.short);
                }}
              >
                <span className="flex w-3 shrink-0 items-center">{b.current && <span className="h-1.5 w-1.5 rounded-full bg-accent" />}</span>
                <span className="min-w-0 flex-1 truncate">{b.short}</span>
                {b.ahead > 0 && <span className="shrink-0 font-mono text-[10px] opacity-80">↑{b.ahead}</span>}
                {b.behind > 0 && <span className="shrink-0 font-mono text-[10px] opacity-80">↓{b.behind}</span>}
              </DropdownMenu.Item>
            ))
          )}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}

/** 左边列表里的一行仓库：右键菜单（置顶 / 重命名 / 打开所在文件夹 / 从列表移除） */
function RepoItem({
  repo,
  summary,
  active,
  onSelect,
  onPin,
  onRename,
  onReveal,
  onRemove,
}: {
  repo: GitRepo;
  summary: GitSummary | undefined;
  active: boolean;
  onSelect: () => void;
  onPin: () => void;
  onRename: () => void;
  onReveal: () => void;
  onRemove: () => void;
}) {
  const branchText = summary ? (summary.error ? null : summary.detached ? "分离 HEAD" : (summary.branch ?? "…")) : "…";
  return (
    <ContextMenu.Root>
      <ContextMenu.Trigger asChild>
        <div
          role="option"
          aria-selected={active}
          tabIndex={0}
          data-git-repo={repo.id}
          data-git-repo-name={repo.name}
          className={`flex cursor-default items-start gap-1.5 px-2 py-1.5 outline-none ${active ? "bg-selected" : "hover:bg-hover focus-visible:bg-hover"}`}
          onClick={onSelect}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onSelect();
            }
          }}
          title={repo.path}
        >
          <FolderGit2 size={14} className={`mt-0.5 shrink-0 ${summary?.error ? "text-danger" : active ? "text-accent" : "text-muted"}`} />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1">
              <span className="min-w-0 flex-1 truncate text-[12px] font-medium">{repo.name}</span>
              {repo.pinned && <Pin size={10} className="shrink-0 text-muted" />}
              {summary && summary.conflicts > 0 && <span className="shrink-0 rounded-full bg-danger/15 px-1.5 text-[10px] leading-4 text-danger" title={`${summary.conflicts} 个冲突`}>{summary.conflicts}</span>}
              {summary && summary.changes > 0 && summary.conflicts === 0 && (
                <span className="shrink-0 rounded-full bg-accent/15 px-1.5 text-[10px] leading-4 text-accent" title={`${summary.changes} 个改动`} data-git-repo-changes>
                  {summary.changes}
                </span>
              )}
            </div>
            <div className="mt-0.5 flex items-center gap-1 text-[11px] text-muted">
              {summary?.error ? (
                <span className="min-w-0 truncate text-danger">{summary.error}</span>
              ) : (
                <>
                  <span className="shrink-0 truncate">{branchText}</span>
                  {summary?.operation && <span className="shrink-0 text-amber-600 dark:text-amber-400">{OP_SHORT[summary.operation] ?? summary.operation}</span>}
                  {summary && (summary.ahead > 0 || summary.behind > 0) && (
                    <span className="shrink-0 font-mono text-[10px]">
                      {summary.ahead > 0 && `↑${summary.ahead}`}
                      {summary.behind > 0 && `↓${summary.behind}`}
                    </span>
                  )}
                </>
              )}
            </div>
          </div>
        </div>
      </ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content className={menuCls}>
          <ContextMenu.Item className={itemCls} onSelect={onPin}>
            {repo.pinned ? (
              <>
                <PinOff size={12} /> 取消置顶
              </>
            ) : (
              <>
                <Pin size={12} /> 置顶
              </>
            )}
          </ContextMenu.Item>
          <ContextMenu.Item className={itemCls} onSelect={onRename}>
            <Pencil size={12} /> 重命名…
          </ContextMenu.Item>
          <ContextMenu.Item className={itemCls} onSelect={onReveal}>
            <FolderOpen size={12} /> 打开所在文件夹
          </ContextMenu.Item>
          <ContextMenu.Separator className="my-1 h-px bg-line" />
          <ContextMenu.Item className={`${itemCls} text-danger`} onSelect={onRemove}>
            <Trash2 size={12} /> 从列表移除
          </ContextMenu.Item>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );
}
