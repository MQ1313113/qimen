// 部署工作区：左边是部署列表，右边是选中的部署（命令按钮、密码、执行进度和日志）。
import * as ContextMenu from "@radix-ui/react-context-menu";
import { AlertTriangle, Check, ChevronRight, CircleSlash, Copy, FolderOpen, FolderPlus, History, KeyRound, ListChecks, Loader2, Minus, Network, Pencil, Plus, RefreshCw, Rocket, Trash2, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { Button, Checkbox, ConfirmDialog, Field, FormError, Modal, PromptDialog, Select, TextInput } from "../../components/ui";
import { deployApi, deployParamValue, errorMessage, type DeployCommand, type DeployPack, type DeployPackEntry, type DeployParam, type DeployParamOption, type DeployPlan, type DeployProject, type DeployRunStatus, type DeployRunSummary, type Deployment } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy, type DeployRun, type FollowUpReminder, type PlanItem, type PlanRun, type RunNode, type RunStep } from "../../stores/deploy";
import { PromptHost } from "../ssh/PromptDialogs";
import { DeployEditor, ParamInput } from "./DeployEditor";
import { ProjectTopology } from "./ProjectTopology";

/** 项目标题的右键菜单项（和连接树里的一样） */
function ProjItem({ children, onSelect, danger, disabled, title }: { children: React.ReactNode; onSelect: () => void; danger?: boolean; disabled?: boolean; title?: string }) {
  return (
    <ContextMenu.Item
      className={`flex cursor-default items-center rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white ${danger ? "text-danger" : ""} ${disabled ? "opacity-40 data-[disabled]:pointer-events-none" : ""}`}
      disabled={disabled}
      title={title}
      onSelect={onSelect}
    >
      {children}
    </ContextMenu.Item>
  );
}

export function DeployWorkspace({ sidebarWidth, switcher }: { sidebarWidth: number; switcher: React.ReactNode }) {
  const { packs, deployments, projects, loaded, error, load } = useDeploy();
  const createProject = useDeploy((s) => s.createProject);
  const renameProject = useDeploy((s) => s.renameProject);
  const deleteProject = useDeploy((s) => s.deleteProject);
  const moveProject = useDeploy((s) => s.moveProject);
  const [projDialog, setProjDialog] = useState<{ type: "new"; parentId?: string } | { type: "rename"; id: string; name: string } | { type: "delete"; id: string; name: string } | null>(null);
  const runs = useDeploy((s) => s.runs);
  const [selected, setSelected] = useState<string | null>(null);
  // 收起哪些项目（部署多了以后，按项目分开看）
  const [folded, setFolded] = useState<Set<string>>(() => new Set());
  const [editor, setEditor] = useState<{ editing: Deployment | null; project?: string } | null>(null);
  // 正在看哪个项目的架构拓扑图（项目 ID）
  const [topo, setTopoId] = useState<string | null>(null);
  // 打开时先看哪一页：拓扑图，还是所有服务的连接信息
  const [topoTab, setTopoTab] = useState<"topology" | "connections">("topology");
  const setTopo = (id: string | null, tab: "topology" | "connections" = "topology") => {
    setTopoTab(tab);
    setTopoId(id);
  };
  const connections = useConnections((s) => s.connections);

  useEffect(() => {
    void load();
  }, [load]);

  const current = deployments.find((d) => d.id === selected) ?? deployments[0] ?? null;
  // 项目树：顺序就是项目表里的顺序（sort）；子项目挂在上级下面；表里还没有的项目（老数据 / 备份带进来的）排在最后
  const tree = useMemo(() => {
    const byParent = new Map<string | null, DeployProject[]>();
    const known = new Set(projects.map((p) => p.name));
    for (const p of projects) {
      const k = p.parentId ?? null;
      byParent.set(k, [...(byParent.get(k) ?? []), p]);
    }
    const orphans = [...new Set(deployments.map((d) => d.project || "默认"))].filter((n) => !known.has(n));
    return { byParent, orphans, count: projects.length };
  }, [projects, deployments]);
  const deploymentsOf = (name: string) => deployments.filter((d) => (d.project || "默认") === name);
  // 一个项目连同它的子项目的名字（拓扑图画的是整棵子树）
  const subtreeNames = (p: DeployProject): string[] => [p.name, ...(tree.byParent.get(p.id) ?? []).flatMap(subtreeNames)];
  const topoProject = topo ? (projects.find((p) => p.id === topo) ?? null) : null;
  // 一个项目（连同子项目）里一共有几个部署：有部署就不让删
  const subtreeDeployments = (p: DeployProject): number =>
    deploymentsOf(p.name).length + (tree.byParent.get(p.id) ?? []).reduce((n, c) => n + subtreeDeployments(c), 0);
  const broken = packs.filter((e) => e.error);
  const canCreate = packs.some((e) => e.pack);

  const renderDeployment = (d: Deployment, depth: number) => {
    const pack = packs.find((e) => e.id === d.packId)?.pack;
    const run = runs[d.id];
    return (
      <button
        key={d.id}
        role="option"
        aria-selected={d.id === current?.id}
        className={`flex w-full items-center gap-2 rounded px-2 py-1.5 text-left ${d.id === current?.id ? "bg-selected" : "hover:bg-hover"}`}
        style={{ paddingLeft: 16 + depth * 12 }}
        onClick={() => setSelected(d.id)}
      >
        <span className="min-w-0 flex-1">
          <span className="block truncate font-medium">{d.name}</span>
          <span className="block truncate text-[11px] text-muted">
            {pack?.meta.name ?? `包「${d.packId}」不可用`} · {d.nodes.length} 台
          </span>
        </span>
        {run?.status === "running" && <Loader2 size={13} className="shrink-0 animate-spin text-accent" aria-label="正在执行" />}
        {d.prod && <span className="shrink-0 rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
      </button>
    );
  };

  // 递归渲染一个项目和它的子项目、部署。depth 只用来缩进
  const renderProject = (parent: string | null, depth: number): React.ReactNode =>
    (tree.byParent.get(parent) ?? []).map((p) => {
      const children = tree.byParent.get(p.id) ?? [];
      const items = deploymentsOf(p.name);
      const open = !folded.has(p.name);
      return (
        <div key={p.id} className="mb-1" data-project-group={p.name} data-project-depth={depth}>
          <ContextMenu.Root>
            <ContextMenu.Trigger asChild>
              <div className="flex items-center">
              <button
                className="flex min-w-0 flex-1 items-center gap-1 rounded px-2 py-1 text-left text-[11px] font-medium text-muted hover:bg-hover"
                style={{ paddingLeft: 8 + depth * 12 }}
                aria-expanded={open}
                title="点一下展开 / 收起；右键可以新建部署、新建子项目、改名、上移下移、删除"
                onClick={() =>
                  setFolded((s) => {
                    const next = new Set(s);
                    if (next.has(p.name)) next.delete(p.name);
                    else next.add(p.name);
                    return next;
                  })
                }
              >
                <ChevronRight size={12} className={`shrink-0 transition-transform ${open ? "rotate-90" : ""}`} aria-hidden />
                <span className="truncate">{p.name}</span>
                <span className="shrink-0">（{items.length + children.length}）</span>
              </button>
              <button className="shrink-0 rounded p-1 text-muted hover:bg-hover" title="架构拓扑图：这个项目用了哪些服务器、每台上装了什么" aria-label="架构拓扑图" onClick={() => setTopo(p.id)}>
                <Network size={13} />
              </button>
              </div>
            </ContextMenu.Trigger>
            <ContextMenu.Portal>
              <ContextMenu.Content className="min-w-[170px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg">
                <ProjItem disabled={!canCreate} onSelect={() => setEditor({ editing: null, project: p.name })}>
                  新建部署…
                </ProjItem>
                <ProjItem onSelect={() => setProjDialog({ type: "new", parentId: p.id })}>新建子项目…</ProjItem>
                <ProjItem onSelect={() => setTopo(p.id)}>架构拓扑图…</ProjItem>
                <ProjItem onSelect={() => setTopo(p.id, "connections")}>连接信息…</ProjItem>
                <ContextMenu.Separator className="my-1 h-px bg-line" />
                <ProjItem onSelect={() => setProjDialog({ type: "rename", id: p.id, name: p.name })}>重命名…</ProjItem>
                <ProjItem onSelect={() => void moveProject(p.id, true)}>上移</ProjItem>
                <ProjItem onSelect={() => void moveProject(p.id, false)}>下移</ProjItem>
                <ContextMenu.Separator className="my-1 h-px bg-line" />
                <ProjItem
                  danger
                  disabled={p.name === "默认" || subtreeDeployments(p) > 0}
                  title={
                    p.name === "默认"
                      ? "「默认」不能删除"
                      : subtreeDeployments(p) > 0
                        ? `里面还有 ${subtreeDeployments(p)} 个部署（包括子项目里的），先把它们移走或删掉`
                        : undefined
                  }
                  onSelect={() => setProjDialog({ type: "delete", id: p.id, name: p.name })}
                >
                  删除项目
                </ProjItem>
              </ContextMenu.Content>
            </ContextMenu.Portal>
          </ContextMenu.Root>
          {open && (
            <>
              {renderProject(p.id, depth + 1)}
              {items.map((d) => renderDeployment(d, depth))}
            </>
          )}
        </div>
      );
    });

  return (
    <div className="flex h-full bg-bg text-[12px]" data-deploy-workspace>
      {/* 和连接那一侧的侧栏一样宽，切换时最上面的开关不会跳 */}
      <aside className="flex shrink-0 flex-col border-r border-line bg-panel" style={{ width: sidebarWidth }}>
        {switcher}
        <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-2">
          <span className="text-muted">
            {deployments.length} 个部署{tree.count > 1 ? ` · ${tree.count} 个项目` : ""}
          </span>
          <span className="ml-auto flex items-center gap-1">
            <button className="rounded p-1 text-muted hover:bg-hover" title="新建项目" aria-label="新建项目" onClick={() => setProjDialog({ type: "new" })}>
              <FolderPlus size={15} />
            </button>
            <Button variant="primary" disabled={!canCreate} onClick={() => setEditor({ editing: null })}>
              <Plus size={13} /> 新建部署
            </Button>
          </span>
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-1" role="listbox" aria-label="部署列表">
          {loaded && deployments.length === 0 && <div className="px-2 py-6 text-center text-muted">还没有部署。点上面的「新建部署」开始</div>}
          {renderProject(null, 0)}
          {tree.orphans.map((name) => (
            <div key={name} className="mb-1" data-project-group={name}>
              <button
                className="flex w-full items-center gap-1 rounded px-2 py-1 text-left text-[11px] font-medium text-muted hover:bg-hover"
                aria-expanded={!folded.has(name)}
                onClick={() =>
                  setFolded((s) => {
                    const next = new Set(s);
                    if (next.has(name)) next.delete(name);
                    else next.add(name);
                    return next;
                  })
                }
              >
                <ChevronRight size={12} className={`shrink-0 transition-transform ${folded.has(name) ? "" : "rotate-90"}`} aria-hidden />
                <span className="truncate">{name}</span>
                <span className="shrink-0">（{deploymentsOf(name).length}）</span>
              </button>
              {!folded.has(name) && deploymentsOf(name).map((d) => renderDeployment(d, 0))}
            </div>
          ))}
          {/* 空白处右键：新建项目 / 新建部署（不然弹的是浏览器的「Reload / Inspect Element」） */}
          <ContextMenu.Root>
            <ContextMenu.Trigger asChild>
              <div className="min-h-[120px] flex-1" data-deploy-blank aria-label="部署列表空白处（右键新建）" />
            </ContextMenu.Trigger>
            <ContextMenu.Portal>
              <ContextMenu.Content className="min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg">
                <ProjItem onSelect={() => setProjDialog({ type: "new" })}>新建项目…</ProjItem>
                <ProjItem disabled={!canCreate} onSelect={() => setEditor({ editing: null })}>
                  新建部署…
                </ProjItem>
              </ContextMenu.Content>
            </ContextMenu.Portal>
          </ContextMenu.Root>
        </div>
        {broken.length > 0 && (
          <div className="shrink-0 border-t border-line p-2 text-[11px] text-muted" data-broken-packs>
            <div className="mb-1 flex items-center gap-1 text-danger">
              <AlertTriangle size={12} /> {broken.length} 个部署包没有加载
            </div>
            {broken.map((e) => (
              <div key={e.id} className="truncate" title={e.error ?? ""}>
                {e.id}：{e.error}
              </div>
            ))}
          </div>
        )}
      </aside>

      {/* 补上侧栏拖动条的那 4 像素，右边的内容和连接那一侧对齐 */}
      <main className="ml-1 min-w-0 flex-1">
        {error && <div className="m-3 rounded bg-red-500/10 px-2 py-1.5 text-danger">{error}</div>}
        {current ? (
          <DeploymentDetail key={current.id} deployment={current} entry={packs.find((e) => e.id === current.packId)} onEdit={() => setEditor({ editing: current })} />
        ) : (
          loaded && (
            <div className="flex h-full flex-col items-center justify-center gap-3 text-muted">
              <Rocket size={28} />
              <div>把集群部署到连接树里的服务器上：选一个部署包、填参数、挑服务器、点「安装」</div>
              {!canCreate && <div className="text-danger">没有可用的部署包，暂时不能新建</div>}
            </div>
          )
        )}
      </main>

      {projDialog?.type === "new" && (
        <PromptDialog
          open
          title={projDialog.parentId ? "新建子项目" : "新建项目"}
          label="项目名称"
          onClose={() => setProjDialog(null)}
          onSubmit={async (n) => {
            await createProject(n, projDialog.parentId ?? null);
            setProjDialog(null);
          }}
        />
      )}
      {projDialog?.type === "rename" && (
        <PromptDialog open title="重命名项目" label="项目名称" initial={projDialog.name} onClose={() => setProjDialog(null)} onSubmit={async (n) => { await renameProject(projDialog.id, n); setProjDialog(null); }} />
      )}
      {projDialog?.type === "delete" && (
        <ConfirmDialog
          open
          title="删除项目"
          message={
            <>
              确定删除项目「{projDialog.name}」吗？
              <br />
              它的子项目会挪到上一级（没有上一级就挪到顶层）。项目里还有部署时不能删。
            </>
          }
          onClose={() => setProjDialog(null)}
          onConfirm={async () => { await deleteProject(projDialog.id); setProjDialog(null); }}
        />
      )}
      {topoProject && (
        <ProjectTopology
          key={`${topoProject.id}-${topoTab}`}
          tab={topoTab}
          project={topoProject.name}
          deployments={deployments.filter((d) => subtreeNames(topoProject).includes(d.project || "默认"))}
          packs={packs}
          connections={connections}
          onClose={() => setTopo(null)}
          onPick={(id) => {
            setTopo(null);
            setSelected(id);
          }}
        />
      )}
      {editor && (
        <DeployEditor
          editing={editor.editing}
          packs={packs}
          defaultProject={editor.editing?.project ?? editor.project ?? current?.project ?? "默认"}
          onClose={() => setEditor(null)}
          onSaved={(d) => {
            setEditor(null);
            setSelected(d.id);
          }}
        />
      )}
    </div>
  );
}

function DeploymentDetail({ deployment: d, entry, onEdit }: { deployment: Deployment; entry: DeployPackEntry | undefined; onEdit: () => void }) {
  const pack = entry?.pack ?? null;
  const run = useDeploy((s) => s.runs[d.id]);
  const start = useDeploy((s) => s.start);
  const remove = useDeploy((s) => s.remove);
  const save = useDeploy((s) => s.save);
  const showHistory = useDeploy((s) => s.showHistory);
  const plan = useDeploy((s) => s.plans[d.id]);
  const runPlan = useDeploy((s) => s.runPlan);
  const reminder = useDeploy((s) => s.reminders[d.id]);
  const dismissReminder = useDeploy((s) => s.dismissReminder);
  // 正在执行一条命令，或者「按顺序做」正做到两条之间：都不能再点别的
  const running = run?.status === "running" || !!plan?.running;
  const [history, setHistory] = useState(false);
  const [accounts, setAccounts] = useState(false);
  const [planning, setPlanning] = useState<DeployPlan | null>(null);

  // 刚打开 Qimen 时这里是空的：把最近一次执行的记录找出来放上（没有记录、读不了都不算事）
  const hasRun = !!run;
  useEffect(() => {
    if (!hasRun) void showHistory(d.id).catch(() => {});
  }, [d.id, hasRun, showHistory]);

  // 能不能执行：保存后（updatedAt 变了）重新查一次
  const stamp = `${d.id}:${d.updatedAt}`;
  const [checked, setChecked] = useState<{ stamp: string; problems: string[] } | null>(null);
  useEffect(() => {
    let gone = false;
    deployApi
      .check(d.id)
      .then((problems) => !gone && setChecked({ stamp, problems }))
      .catch((e) => !gone && setChecked({ stamp, problems: [errorMessage(e)] }));
    return () => {
      gone = true;
    };
  }, [d.id, stamp]);
  const problems = checked?.stamp === stamp ? checked.problems : null;

  // 和同一台服务器上别的部署撞不撞：别的部署改了也会变，所以按「全部部署的最后修改时间」重新查
  const others = useDeploy((s) => s.deployments);
  const clashStamp = `${d.id}:${others.map((x) => `${x.id}@${x.updatedAt}`).join(",")}`;
  const [clash, setClash] = useState<{ stamp: string; list: string[] } | null>(null);
  useEffect(() => {
    let gone = false;
    deployApi
      .conflicts(d.id)
      .then((list) => !gone && setClash({ stamp: clashStamp, list }))
      .catch(() => !gone && setClash({ stamp: clashStamp, list: [] }));
    return () => {
      gone = true;
    };
  }, [d.id, clashStamp]);
  const conflicts = clash?.stamp === clashStamp ? clash.list : [];

  const [asking, setAsking] = useState<DeployCommand | null>(null);
  const [confirm, setConfirm] = useState<{ cmd: DeployCommand; params: Record<string, string>; message: string } | null>(null);
  const [force, setForce] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [copied, setCopied] = useState<{ key: string; error?: string } | null>(null);

  const launch = async (cmd: DeployCommand, params: Record<string, string>, opts: { force: boolean; confirmed: boolean }) => {
    const message = await start(d.id, cmd.id, cmd.label, params, opts);
    if (message) {
      setForce(false);
      setConfirm({ cmd, params, message });
    }
  };
  const click = (cmd: DeployCommand) => (cmd.params.length > 0 || (pack && settingsOf(pack, d, cmd).length > 0) ? setAsking(cmd) : void launch(cmd, {}, { force: false, confirmed: false }));
  // 点命令时改过的设置存回部署（没改就不存）。存不成（值不合规）把原因交回对话框
  const saveSettings = async (changed: Record<string, string>): Promise<string | null> => {
    const dirty = Object.entries(changed).filter(([k, v]) => pack && shownValue(pack, d, k) !== v);
    if (dirty.length === 0) return null;
    try {
      await save(d.id, { name: d.name, project: d.project, packId: d.packId, params: { ...d.params, ...Object.fromEntries(dirty) }, nodes: d.nodes, prod: d.prod, layout: d.layout }, {});
      return null;
    } catch (e) {
      return errorMessage(e);
    }
  };
  // 这条命令里有没有「开始前先整体检查」的滚动步骤（有才给「跳过检查」的选项）
  const canForce = (cmd: DeployCommand) => cmd.steps.some((id) => pack?.steps.some((s) => s.id === id && s.mode === "rolling" && s.precheck));

  const copy = async (key: string) => {
    try {
      await deployApi.copySecret(d.id, key);
      setCopied({ key });
    } catch (e) {
      setCopied({ key, error: errorMessage(e) });
    }
  };
  const secretParams = pack?.params.filter((p) => p.type === "password" && (!d || p.layouts.length === 0 || p.layouts.includes(d.layout))) ?? [];

  return (
    <div className="flex h-full flex-col" data-deployment={d.name}>
      <header className="flex shrink-0 items-center gap-2 border-b border-line px-3 py-2">
        <span className="text-[14px] font-semibold">{d.name}</span>
        {d.prod && <span className="rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
        <span className="text-muted">
          {pack ? `${pack.meta.name} ${pack.meta.version}` : `部署包「${d.packId}」不可用`}
          {pack?.layouts.find((l) => l.id === d.layout) && ` · ${pack.layouts.find((l) => l.id === d.layout)!.label}`} · {d.nodes.length} 台服务器
        </span>
        <span className="ml-auto flex gap-1">
          {secretParams.length > 0 && (
            <button className="rounded p-1 text-muted hover:bg-hover" title="账号和密码：这套部署的地址、账号、密码（给别的服务连接时用）" aria-label="账号和密码" onClick={() => setAccounts(true)}>
              <KeyRound size={14} />
            </button>
          )}
          <button className="rounded p-1 text-muted hover:bg-hover" title="执行记录" aria-label="执行记录" onClick={() => setHistory(true)}>
            <History size={14} />
          </button>
          <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-40" title="编辑部署" aria-label="编辑部署" disabled={running} onClick={onEdit}>
            <Pencil size={14} />
          </button>
          <button className="rounded p-1 text-muted hover:bg-hover hover:text-danger disabled:opacity-40" title="删除部署" aria-label="删除部署" disabled={running} onClick={() => setDeleting(true)}>
            <Trash2 size={14} />
          </button>
        </span>
      </header>

      <div className="shrink-0 border-b border-line px-3 py-2">
        {!pack && <div className="text-danger">{entry?.error ?? "这个部署用的包没有安装，命令无法执行"}</div>}
        {problems && problems.length > 0 && (
          <div className="mb-2 rounded bg-amber-500/10 px-2 py-1.5" role="alert" data-deploy-problems>
            <div className="mb-0.5 flex items-center gap-1 font-medium text-amber-700">
              <AlertTriangle size={13} /> 还不能执行命令，先编辑部署把这些补齐：
            </div>
            {problems.map((p) => (
              <div key={p}>· {p}</div>
            ))}
          </div>
        )}
        {conflicts.length > 0 && (
          <div className="mb-2 rounded bg-amber-500/10 px-2 py-1.5" role="alert" data-deploy-conflicts>
            <div className="mb-0.5 flex items-center gap-1 font-medium text-amber-700">
              <AlertTriangle size={13} /> 和别的部署撞了（装上去多半会互相打架，建议编辑部署把端口 / 目录错开）：
            </div>
            {conflicts.map((c) => (
              <div key={c}>· {c}</div>
            ))}
          </div>
        )}
        {pack && reminder && (
          <FollowUpBanner
            key={`${reminder.from}@${reminder.at}`}
            reminder={reminder}
            commands={commandsOf(pack, d.layout)}
            disabled={running || !problems || problems.length > 0}
            onRun={click}
            onDismiss={() => dismissReminder(d.id)}
          />
        )}
        {pack && (
          <div className="flex flex-col gap-1.5" data-deploy-commands>
            {(pack.plans ?? []).length > 0 && (
              <div className="flex flex-wrap items-center gap-2">
                {(pack.plans ?? []).map((p) => (
                  <span key={p.id} title={p.hint ?? undefined}>
                    <Button variant="primary" disabled={running || !problems || problems.length > 0} onClick={() => setPlanning(p)}>
                      <ListChecks size={13} /> {p.label}…
                    </Button>
                  </span>
                ))}
                <span className="text-[11px] text-muted">排好了先后，勾上要做的一口气做完；下面的按钮是单独做某一件</span>
              </div>
            )}
            {commandGroups(commandsOf(pack, d.layout)).map((g) => (
              <div key={g.group ?? ""} className="flex flex-wrap items-center gap-2" data-command-group={g.group ?? undefined}>
                {g.group && <span className="w-[76px] shrink-0 text-[11px] text-muted">{g.group}</span>}
                {g.items.map((family) => {
                  const buttons = family.map((c, i) => (
                    <span key={c.id} className="inline-flex items-center gap-1" title={c.hint ?? c.confirm ?? undefined}>
                      {i > 0 && <ChevronRight size={12} className="text-muted" aria-hidden />}
                      <Button
                        variant={c.danger ? "danger" : c.id === commandsOf(pack, d.layout)[0]?.id && (pack.plans ?? []).length === 0 ? "primary" : "default"}
                        disabled={running || !problems || problems.length > 0}
                        onClick={() => click(c)}
                      >
                        {c.label}
                      </Button>
                    </span>
                  ));
                  // 一件事的几个按钮（做 → 下一步 / 反过来做）框在一起，不和别的事混着摆
                  return family.length > 1 ? (
                    <span key={family[0].id} className="inline-flex items-center gap-1 rounded-md border border-line/70 bg-hover/40 p-0.5" role="group" aria-label={family[0].label} data-command-family={family[0].id}>
                      {buttons}
                    </span>
                  ) : (
                    buttons[0]
                  );
                })}
              </div>
            ))}
          </div>
        )}
        {secretParams.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px]" data-deploy-secrets>
            <span className="text-muted">密码（点一下复制；留空自动生成的也在这里）：</span>
            {secretParams.map((p) =>
              d.secretKeys.includes(p.key) ? (
                <button key={p.key} className="flex items-center gap-1 rounded border border-line px-1.5 py-0.5 hover:bg-hover" title={`复制「${p.label}」到剪贴板`} onClick={() => void copy(p.key)}>
                  <Copy size={11} /> {p.label}
                </button>
              ) : (
                <span key={p.key} className="text-muted" title="还没有保存这个密码">
                  {p.label}（未设置）
                </span>
              ),
            )}
            <button className="text-accent hover:underline" onClick={() => setAccounts(true)}>
              全部账号和密码…
            </button>
            {copied && (
              <span className={copied.error ? "text-danger" : "text-green-600"} role="status">
                {copied.error ?? `已复制「${secretParams.find((p) => p.key === copied.key)?.label}」，30 秒后自动清空剪贴板`}
              </span>
            )}
          </div>
        )}
      </div>

      {plan && <PlanStrip plan={plan} deployId={d.id} />}
      <div className="min-h-0 flex-1">{run ? <RunPanel run={run} deployment={d} /> : <div className="flex h-full items-center justify-center text-muted">点上面的命令开始。执行过程和每台服务器的输出会显示在这里</div>}</div>

      {accounts && pack && <AccountsDialog deployment={d} pack={pack} onClose={() => setAccounts(false)} />}
      {planning && pack && (
        <PlanDialog
          plan={planning}
          pack={pack}
          deployment={d}
          onClose={() => setPlanning(null)}
          onRun={async (ids, settings) => {
            const failed = await saveSettings(settings);
            if (failed) return failed;
            const p = planning;
            setPlanning(null);
            void runPlan(
              d.id,
              p.label,
              ids.map((id) => ({ id, label: pack.commands.find((c) => c.id === id)?.label ?? id })),
            );
            return null;
          }}
        />
      )}
      {asking && pack && (
        <CommandDialog
          deployment={d}
          pack={pack}
          command={asking}
          onClose={() => setAsking(null)}
          onRun={async (params, settings) => {
            const failed = await saveSettings(settings);
            if (failed) return failed;
            const cmd = asking;
            setAsking(null);
            void launch(cmd, params, { force: false, confirmed: false });
            return null;
          }}
        />
      )}
      {confirm && (
        <ConfirmDialog
          open
          title={`${confirm.cmd.label}`}
          confirmText="继续"
          message={
            <span className="block">
              <span className="block whitespace-pre-wrap">{confirm.message}</span>
              {canForce(confirm.cmd) && (
                <span className="mt-2 block border-t border-line pt-1">
                  <Checkbox label="跳过开始前的检查（有节点不健康也继续，风险自负）" checked={force} onChange={setForce} />
                </span>
              )}
            </span>
          }
          onClose={() => setConfirm(null)}
          onConfirm={async () => {
            // 不等它跑完：确认框关掉，进度在下面看
            void launch(confirm.cmd, confirm.params, { force, confirmed: true });
          }}
        />
      )}
      {deleting && (
        <ConfirmDialog
          open
          title="删除部署"
          confirmText="删除"
          message={
            <span>
              删除「{d.name}」？<span className="mt-1 block text-muted">只会删掉 Qimen 里的这条记录和保存的密码；服务器上已经部署的东西不会动（要停掉集群请先执行「停止」）。密码删了就找不回来，需要的话先复制出来。</span>
            </span>
          }
          onClose={() => setDeleting(false)}
          onConfirm={() => remove(d.id)}
        />
      )}
      {history && <HistoryDialog deployment={d} running={running} onClose={() => setHistory(false)} />}
      {/* 执行过程中的提问（sudo 密码、主机指纹…）不在这里挂：见 App 里的 DeployPrompts——切到别处时也要弹得出来 */}
    </div>
  );
}

const STATUS_TEXT: Record<DeployRunStatus, string> = { ok: "完成", failed: "失败", cancelled: "已取消", interrupted: "中断（结果未知）" };
const when = (ms: number) => new Date(ms).toLocaleString();
function took(from: number, to: number | null): string {
  if (to === null) return "";
  const s = Math.max(0, Math.round((to - from) / 1000));
  return s < 60 ? `${s} 秒` : `${Math.floor(s / 60)} 分 ${s % 60} 秒`;
}

/** 这个部署以前执行过什么：点一条，把当时的步骤和输出放回右边 */
function HistoryDialog({ deployment: d, running, onClose }: { deployment: Deployment; running: boolean; onClose: () => void }) {
  const showHistory = useDeploy((s) => s.showHistory);
  const [list, setList] = useState<DeployRunSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let gone = false;
    deployApi
      .runs(d.id)
      .then((l) => !gone && setList(l))
      .catch((e) => !gone && setError(errorMessage(e)));
    return () => {
      gone = true;
    };
  }, [d.id]);
  const open = async (runId: string) => {
    try {
      await showHistory(d.id, runId);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title={`执行记录「${d.name}」`} width={560} footer={<Button onClick={onClose}>关闭</Button>}>
      <div className="text-[12px]" data-run-history>
        <p className="mb-2 text-[11px] text-muted">每次执行的步骤和输出都记在这台电脑上（已去掉密码），每个部署保留最近 50 次。记录不进备份文件；删除部署时一起删。</p>
        {error && (
          <div className="mb-2 rounded bg-red-500/10 px-2 py-1.5 text-danger" role="alert">
            {error}
          </div>
        )}
        {running && <div className="mb-2 text-muted">正在执行命令，等它结束才能切换到以前的记录。</div>}
        {list && list.length === 0 && <div className="py-6 text-center text-muted">还没有执行记录</div>}
        <div className="max-h-[50vh] overflow-auto">
          {list?.map((r) => (
            <button key={r.runId} className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-hover disabled:opacity-50" disabled={running} data-run-record={r.status} onClick={() => void open(r.runId)}>
              <span className="w-[150px] shrink-0 text-muted">{when(r.startedAt)}</span>
              <span className="w-[110px] shrink-0 truncate font-medium">{r.label}</span>
              <span className={`shrink-0 ${r.status === "failed" ? "text-danger" : r.status === "ok" ? "text-green-600" : "text-muted"}`}>{STATUS_TEXT[r.status]}</span>
              <span className="shrink-0 text-muted">{took(r.startedAt, r.endedAt)}</span>
              <span className="min-w-0 flex-1 truncate text-[11px] text-muted" title={r.error ?? undefined}>
                {r.error ?? `${r.nodes.length} 台`}
              </span>
            </button>
          ))}
        </div>
      </div>
    </Modal>
  );
}

/** 命令按「组」排好：组按第一次出现的先后；一条都没写组的包就是一整排 */
/**
 * 这套部署的账号和密码，给别的服务连它的时候查：服务器地址、账号一类的设置原样列出来，
 * 密码（自己填的、留空自动生成的都算）点「复制」——由后端直接放进剪贴板，30 秒后自动清空，界面上不显示明文
 */
function AccountsDialog({ deployment: d, pack, onClose }: { deployment: Deployment; pack: DeployPack; onClose: () => void }) {
  const connections = useConnections((s) => s.connections);
  const [copied, setCopied] = useState<{ key: string; error?: string } | null>(null);
  const layout = pack.layouts.find((l) => l.id === d.layout) ?? null;
  const valueOf = (p: DeployParam) => layout?.params[p.key] ?? d.params[p.key] ?? p.default ?? "";
  // 有密码的那几组参数整组列出来（账号名、端口通常和密码在同一组），顺序照清单
  const groups: { group: string; items: DeployParam[] }[] = [];
  for (const p of pack.params) {
    const g = p.group ?? "其他";
    if (!pack.params.some((x) => (x.group ?? "其他") === g && x.type === "password")) continue;
    if (p.type === "file" || (p.layouts.length > 0 && !p.layouts.includes(d.layout))) continue;
    const slot = groups.find((x) => x.group === g);
    if (slot) slot.items.push(p);
    else groups.push({ group: g, items: [p] });
  }
  const copy = async (key: string) => {
    try {
      await deployApi.copySecret(d.id, key);
      setCopied({ key });
    } catch (e) {
      setCopied({ key, error: errorMessage(e) });
    }
  };
  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title={`「${d.name}」的账号和密码`} width={600}>
      <div className="text-[12px]" data-deploy-accounts>
        <div className="mb-2 text-muted">给别的服务连这套部署时用。密码不在界面上显示：点「复制」直接放进剪贴板，30 秒后自动清空；留空自动生成的密码也在这里。</div>
        <h3 className="mb-1 font-semibold">服务器</h3>
        <div className="mb-3 rounded border border-line">
          {d.nodes.length === 0 && <div className="px-2 py-1.5 text-muted">还没有选服务器</div>}
          {d.nodes.map((n) => {
            const conn = connections.find((c) => c.id === n.connId);
            return (
              <div key={n.connId} className="flex items-center gap-2 border-b border-line/60 px-2 py-1 last:border-b-0" data-account-server={conn?.name ?? ""}>
                <span className="w-32 shrink-0 truncate">{conn?.name ?? "（连接已删除）"}</span>
                <span className="font-mono select-text">{n.address?.trim() || conn?.host || "—"}</span>
                <span className="ml-auto truncate text-muted">{n.roles.map((r) => pack.roles.find((x) => x.id === r)?.label ?? r).join("、")}</span>
              </div>
            );
          })}
        </div>
        {groups.map(({ group, items }) => (
          <section key={group} className="mb-3" data-account-group={group}>
            <h3 className="mb-1 font-semibold">{group}</h3>
            <div className="rounded border border-line">
              {items.map((p) => (
                <div key={p.key} className="flex items-center gap-2 border-b border-line/60 px-2 py-1 last:border-b-0" data-account-item={p.label}>
                  <span className="w-40 shrink-0 truncate text-muted" title={p.hint ?? undefined}>
                    {p.label}
                  </span>
                  {p.type !== "password" ? (
                    <span className="min-w-0 truncate font-mono select-text">{p.type === "bool" ? (valueOf(p) === "true" ? "是" : "否") : valueOf(p) || "（没有填）"}</span>
                  ) : d.secretKeys.includes(p.key) ? (
                    <>
                      <span className="font-mono text-muted">••••••••</span>
                      <span className="ml-auto">
                        <Button onClick={() => void copy(p.key)}>
                          <Copy size={12} /> 复制
                        </Button>
                      </span>
                    </>
                  ) : (
                    <span className="text-muted">还没有设置（保存部署时留空会自动生成）</span>
                  )}
                </div>
              ))}
            </div>
          </section>
        ))}
        {copied && (
          <div className={copied.error ? "text-danger" : "text-green-600"} role="status">
            {copied.error ?? `已复制「${pack.params.find((p) => p.key === copied.key)?.label}」，30 秒后自动清空剪贴板`}
          </div>
        )}
        <div className="mt-2 text-[11px] text-muted">这里是 Qimen 里保存的值。集群装好之后在服务器上另外改过密码的，以服务器上的为准。</div>
      </div>
    </Modal>
  );
}

/** 「还有一步没做」：常驻在命令按钮上方，带着去做那一步的按钮；限时的显示还剩多久，过了时限换一句话 */
function FollowUpBanner(props: { reminder: FollowUpReminder; commands: DeployCommand[]; disabled: boolean; onRun: (c: DeployCommand) => void; onDismiss: () => void }) {
  const { reminder, commands } = props;
  const from = commands.find((c) => c.id === reminder.from);
  const next = reminder.command ? commands.find((c) => c.id === reminder.command) : undefined;
  const follow = from?.followUp;
  const deadline = follow?.within ? reminder.at + follow.within * 1000 : null;
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (deadline == null) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [deadline]);
  // 包换了版本、这条命令不带提醒了：不显示
  if (!follow || (reminder.command && !next)) return null;
  const left = deadline == null ? null : Math.max(0, Math.ceil((deadline - now) / 1000));
  const late = left === 0;
  return (
    <div className={`mb-2 rounded border px-2 py-1.5 ${late ? "border-red-500/40 bg-red-500/10" : "border-amber-500/50 bg-amber-500/15"}`} role="alert" data-deploy-followup={late ? "expired" : "waiting"}>
      <div className={`mb-0.5 flex items-center gap-1 font-medium ${late ? "text-danger" : "text-amber-700"}`}>
        <AlertTriangle size={13} /> 「{from.label}」还有一步没做
        {left != null && !late && (
          <span className="ml-1 font-mono" data-followup-left>
            还剩 {Math.floor(left / 60)}:{String(left % 60).padStart(2, "0")}
          </span>
        )}
      </div>
      <div className="whitespace-pre-wrap">{late ? (follow.expired ?? follow.text) : follow.text}</div>
      <div className="mt-1.5 flex gap-2">
        {next && (
          <Button variant="primary" disabled={props.disabled} onClick={() => props.onRun(next)}>
            {next.label}
          </Button>
        )}
        <Button onClick={props.onDismiss}>{late ? "知道了" : "不用提醒了"}</Button>
      </div>
    </div>
  );
}

/** 这种部署方式下有的命令（命令写了 layouts 的只在那几种方式下出现） */
function commandsOf(pack: DeployPack, layout: string): DeployCommand[] {
  return pack.commands.filter((c) => !c.layouts || c.layouts.length === 0 || c.layouts.includes(layout));
}

function commandGroups(commands: DeployCommand[]): { group: string | null; items: DeployCommand[][] }[] {
  // 写了 after 的命令不单独占位置：跟在它指的那条后面，成一家
  const family = (c: DeployCommand) => [c, ...commands.filter((x) => x.after === c.id)];
  return plainGroups(commands.filter((c) => !c.after || !commands.some((x) => x.id === c.after))).map((g) => ({ group: g.group, items: g.items.map(family) }));
}

function plainGroups(commands: DeployCommand[]): { group: string | null; items: DeployCommand[] }[] {
  const out: { group: string | null; items: DeployCommand[] }[] = [];
  for (const c of commands) {
    const g = c.group ?? null;
    const slot = out.find((x) => x.group === g);
    if (slot) slot.items.push(c);
    else out.push({ group: g, items: [c] });
  }
  return out;
}

const PLAN_STATE: Record<PlanItem["state"], string> = { waiting: "还没轮到", running: "正在做", ok: "完成", failed: "失败", cancelled: "已取消", skipped: "没有做" };

/** 「按顺序做一遍」的进度：每一条做得怎么样；做完的可以点开看它的输出 */
function PlanStrip({ plan, deployId }: { plan: PlanRun; deployId: string }) {
  const showHistory = useDeploy((s) => s.showHistory);
  const dismiss = useDeploy((s) => s.dismissPlan);
  const count = (st: PlanItem["state"]) => plan.items.filter((i) => i.state === st).length;
  const done = plan.items.filter((i) => i.state !== "waiting" && i.state !== "running").length;
  const failed = plan.items.filter((i) => i.state === "failed");
  const summary = plan.running
    ? `第 ${Math.min(done + 1, plan.items.length)} / ${plan.items.length} 条`
    : `做完了：${count("ok")} 条成功${count("failed") ? `，${count("failed")} 条失败` : ""}${count("cancelled") ? `，${count("cancelled")} 条取消` : ""}${count("skipped") ? `，${count("skipped")} 条没有做` : ""}`;
  return (
    <div className="shrink-0 border-b border-line px-3 py-1.5" data-deploy-plan={plan.running ? "running" : "done"}>
      <div className="flex items-center gap-2">
        <ListChecks size={13} className="shrink-0 text-muted" />
        <span className="font-medium">{plan.label}</span>
        <span className="text-muted" role="status">
          {summary}
        </span>
        {!plan.running && (
          <button className="ml-auto rounded p-0.5 text-muted hover:bg-hover" title="收起这次的结果" aria-label="收起这次的结果" onClick={() => dismiss(deployId)}>
            <X size={12} />
          </button>
        )}
      </div>
      <ol className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5">
        {plan.items.map((it, i) => (
          <li key={it.id} data-plan-item={it.id} data-plan-state={it.state}>
            <button
              className={`flex items-center gap-1 rounded px-0.5 ${it.runId && !plan.running ? "hover:bg-hover" : "cursor-default"} ${it.state === "failed" ? "text-danger" : it.state === "waiting" || it.state === "skipped" ? "text-muted" : ""}`}
              title={it.runId && !plan.running ? `${PLAN_STATE[it.state]}。点一下看这一条的输出` : PLAN_STATE[it.state]}
              disabled={!it.runId || plan.running}
              onClick={() => it.runId && void showHistory(deployId, it.runId).catch(() => {})}
            >
              {it.state === "running" ? (
                <Loader2 size={12} className="shrink-0 animate-spin text-accent" />
              ) : it.state === "ok" ? (
                <Check size={12} className="shrink-0 text-green-600" />
              ) : it.state === "failed" ? (
                <X size={12} className="shrink-0" />
              ) : it.state === "cancelled" ? (
                <CircleSlash size={12} className="shrink-0 text-muted" />
              ) : (
                <Minus size={12} className="shrink-0" />
              )}
              {i + 1}. {it.label}
            </button>
          </li>
        ))}
      </ol>
      {failed.map((it) => (
        <div key={it.id} className="mt-0.5 text-danger" data-plan-error={it.id}>
          · {it.label}：{it.error ?? "失败"}
        </div>
      ))}
    </div>
  );
}

/** 「按顺序做一遍」：从上到下列出来，勾上要做的。危险的那几条把后果写在下面，点「开始」就算确认过了 */
function PlanDialog(props: { plan: DeployPlan; pack: DeployPack; deployment: Deployment; onClose: () => void; onRun: (ids: string[], settings: Record<string, string>) => Promise<string | null> }) {
  const { plan, pack, deployment: d } = props;
  const commands = pack.commands;
  const items = plan.commands.map((id) => commands.find((c) => c.id === id)).filter((c): c is DeployCommand => !!c);
  // 各条命令的设置：几条命令可能共用同一项（防火墙的端口），所以放在一起
  const [values, setValues] = useState<Record<string, string>>(() => Object.fromEntries(items.flatMap((c) => settingsOf(pack, d, c)).map((p) => [p.key, shownValue(pack, d, p.key)])));
  // 默认勾上的里面，设置还空着、做不了的先不勾
  const [picked, setPicked] = useState<Set<string>>(() => new Set(plan.default.filter((id) => needsMet(commands.find((c) => c.id === id), values))));
  const [open, setOpen] = useState<Set<string>>(new Set());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const toggle = (id: string, on: boolean) =>
    setPicked((s) => {
      const next = new Set(s);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
  const chosen = items.filter((c) => picked.has(c.id));
  const unmet = chosen.filter((c) => !needsMet(c, values));
  const begin = async () => {
    setBusy(true);
    setError(null);
    // 只存勾上的那几条的设置：没勾的就算改了也不算数
    const mine = Object.fromEntries(chosen.flatMap((c) => settingsOf(pack, d, c)).map((p) => [p.key, values[p.key] ?? ""]));
    const failed = await props.onRun(
      chosen.map((c) => c.id),
      mine,
    );
    setBusy(false);
    if (failed) setError(failed);
  };
  return (
    <Modal
      open
      onOpenChange={(o) => !o && props.onClose()}
      title={plan.label}
      width={640}
      footer={
        <>
          <Button onClick={() => setPicked(new Set(items.map((c) => c.id)))}>全选</Button>
          <Button onClick={() => setPicked(new Set())}>全不选</Button>
          <span className="flex-1" />
          <Button onClick={props.onClose}>取消</Button>
          <Button variant="primary" disabled={chosen.length === 0 || unmet.length > 0 || busy} onClick={() => void begin()}>
            开始（{chosen.length} 条）
          </Button>
        </>
      }
    >
      <div className="text-[12px]">
        {plan.hint && <div className="mb-2 text-muted">{plan.hint}</div>}
        {d.prod && <div className="mb-2 rounded bg-env-prod/10 px-2 py-1 text-danger">【生产环境】会在 {d.nodes.length} 台服务器上执行，请确认勾选的每一条都是你要做的。</div>}
        {error && <FormError className="mb-2">{error}</FormError>}
        <ol className="max-h-[52vh] overflow-auto" data-plan-list>
          {items.map((c, i) => (
            <li key={c.id} className="border-b border-line/60 py-0.5 last:border-b-0" data-plan-option={c.id}>
              <div className="flex items-center gap-1.5">
                <span className="w-5 shrink-0 text-right text-muted">{i + 1}.</span>
                <Checkbox label={c.label} checked={picked.has(c.id)} onChange={(v) => toggle(c.id, v)} />
                {c.danger && <span className="rounded border border-danger/50 px-1 text-[10px] text-danger">会改系统设置</span>}
              </div>
              {(picked.has(c.id) && c.danger && c.confirm ? c.confirm : c.hint) && (
                <div className={`mb-1 ml-[26px] text-[11px] ${picked.has(c.id) && c.danger ? "text-amber-700" : "text-muted"}`}>{picked.has(c.id) && c.danger && c.confirm ? c.confirm.replace(/确认继续？$/, "").trim() : c.hint}</div>
              )}
              {picked.has(c.id) && settingsOf(pack, d, c).length > 0 && (
                <div className="mb-1 ml-[26px]" data-plan-settings={c.id}>
                  {!needsMet(c, values) && <div className="text-[11px] text-danger">{needsText(pack, c)}，填了才能做（不想做就去掉勾）</div>}
                  {open.has(c.id) || !needsMet(c, values) ? (
                    <div className="mt-1 rounded border border-line/60 px-2 pt-2">
                      {settingsOf(pack, d, c).map((p) => (
                        <Field key={p.key} label={p.label} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
                          <ParamInput param={p} value={values[p.key] ?? ""} onChange={(v) => setValues((s) => ({ ...s, [p.key]: v }))} />
                        </Field>
                      ))}
                    </div>
                  ) : (
                    <button type="button" className="text-[11px] text-accent hover:underline" onClick={() => setOpen((s) => new Set(s).add(c.id))}>
                      看 / 改它的设置（{settingsOf(pack, d, c).length} 项）
                    </button>
                  )}
                </div>
              )}
            </li>
          ))}
        </ol>
        <div className="mt-2 text-muted">一条做完再做下一条。某一条失败了会记下来，接着做后面的；中途点「取消」就停在那里，后面的不做。</div>
      </div>
    </Modal>
  );
}

/** 一个参数的输入框：可选的值要到服务器上去问的，先去问、给一个下拉框；问不出来就让用户自己填 */
function RemoteParamInput({ deployId, command, param, value, onChange }: { deployId: string; command: string; param: DeployParam; value: string; onChange: (v: string) => void }) {
  const [attempt, setAttempt] = useState(0);
  const [session] = useState(() => `deploy-opts-${crypto.randomUUID()}`);
  // 结果带着「是第几次问的」：重新读取时旧结果自然作废，显示成「正在读取」
  const [result, setResult] = useState<{ attempt: number; options?: DeployParamOption[]; error?: string } | null>(null);
  const [manual, setManual] = useState(false);
  useEffect(() => {
    let gone = false;
    deployApi
      .paramOptions(deployId, command, param.key, session)
      .then((options) => !gone && setResult({ attempt, options }))
      .catch((e) => !gone && setResult({ attempt, error: errorMessage(e) }));
    return () => {
      gone = true;
    };
  }, [deployId, command, param.key, session, attempt]);
  const current = result?.attempt === attempt ? result : null;
  const options = current?.options ?? [];
  const reload = (
    <button type="button" className="shrink-0 rounded p-1 text-muted hover:bg-hover disabled:opacity-40" title="重新读取" aria-label={`重新读取${param.label}`} disabled={!current} onClick={() => setAttempt((n) => n + 1)}>
      <RefreshCw size={13} />
    </button>
  );
  return (
    <span className="flex flex-col gap-1" data-remote-param={param.key}>
      <span className="flex items-center gap-1">
        {!current ? (
          <span className="flex h-7 flex-1 items-center gap-1.5 text-muted" role="status">
            <Loader2 size={13} className="animate-spin" /> 正在从服务器上读取…
          </span>
        ) : manual || options.length === 0 ? (
          <TextInput aria-label={param.label} value={value} onChange={(e) => onChange(e.target.value)} />
        ) : (
          <span className="flex-1" aria-label={param.label}>
            <Select
              value={value}
              onChange={onChange}
              options={[{ value: "", label: "请选择…" }, ...options.map((o) => ({ value: o.value, label: o.missing?.length ? `${o.label}（${o.missing.join("、")} 上没有）` : o.label, disabled: !!o.missing?.length }))]}
            />
          </span>
        )}
        {reload}
      </span>
      {current?.error && <span className="text-[11px] text-danger">没能从服务器上读出来：{current.error}。可以点右边重新读取，或者直接手填</span>}
      {current && options.some((o) => o.missing?.length) && (
        <span className="text-[11px] text-amber-700" data-options-partial>
          这条命令会在每台服务器上各做一遍，所以只能选每台都有的；灰掉的是有的服务器上没有的。各台不一样的话，请按服务器分开建部署
        </span>
      )}
      {current && !current.error && options.length === 0 && <span className="text-[11px] text-amber-700">服务器上没有找到可以选的。确认之后可以手填</span>}
      {current && options.length > 0 && (
        <button type="button" className="self-start text-[11px] text-accent hover:underline" onClick={() => setManual((m) => !m)}>
          {manual ? "从列表里选" : "列表里没有？手动填写"}
        </button>
      )}
      <PromptHost sessionPrefix={session} visible />
    </span>
  );
}

/** 这条命令用到的全局参数（清单里的 uses）：这种部署方式下用得着、又没被固定的那些，按清单里写的先后 */
function settingsOf(pack: DeployPack, d: Deployment, cmd: DeployCommand): DeployParam[] {
  const fixed = pack.layouts.find((l) => l.id === d.layout)?.params ?? {};
  return (cmd.uses ?? [])
    .map((k) => pack.params.find((p) => p.key === k))
    .filter((p): p is DeployParam => !!p && !(p.key in fixed) && (p.layouts.length === 0 || p.layouts.includes(d.layout)));
}

/** 一项设置现在显示成什么：部署里保存的 > 清单里的默认值 > 空 */
function shownValue(pack: DeployPack, d: Deployment, key: string): string {
  return deployParamValue(pack.params.find((x) => x.key === key), d.params, key);
}

/** 「至少要填一项」的设置填了没有（没有这种要求的命令算填了） */
function needsMet(cmd: DeployCommand | undefined, values: Record<string, string>): boolean {
  return !cmd?.needs?.length || cmd.needs.some((k) => values[k]?.trim());
}

function needsText(pack: DeployPack, cmd: DeployCommand): string {
  const names = (cmd.needs ?? []).map((k) => `「${pack.params.find((p) => p.key === k)?.label ?? k}」`);
  return names.length > 1 ? `${names.join("、")}至少要填一项` : `${names.join("")}还没有填`;
}

/** 点一条命令时弹出来的框：命令自己的参数（如升级的镜像）+ 它用到的设置（带着上次保存的值，执行时存回部署） */
function CommandDialog({ deployment: d, pack, command, onClose, onRun }: { deployment: Deployment; pack: DeployPack; command: DeployCommand; onClose: () => void; onRun: (params: Record<string, string>, settings: Record<string, string>) => Promise<string | null> }) {
  const deployId = d.id;
  const settings = settingsOf(pack, d, command);
  const [values, setValues] = useState<Record<string, string>>(() => Object.fromEntries(command.params.map((p) => [p.key, p.default ?? (p.type === "bool" ? "false" : "")])));
  const [shared, setShared] = useState<Record<string, string>>(() => Object.fromEntries(settings.map((p) => [p.key, shownValue(pack, d, p.key)])));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // 选项的名字里可以写 ${参数}（如「连接账号 ${APP_USER}」）：换成这个部署里的值，用户才知道改的是哪个账号
  const labelled = (p: DeployParam): DeployParam =>
    p.optionLabels?.some((l) => l.includes("${")) ? { ...p, optionLabels: p.optionLabels.map((l) => l.replace(/\$\{([A-Za-z0-9_]+)\}/g, (_, k: string) => shownValue(pack, d, k) || "（没填）")) } : p;
  const unmet = !needsMet(command, shared);
  const missing = command.params.some((p) => p.required && !values[p.key]?.trim()) || unmet;
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={command.label}
      width={settings.length > 4 ? 560 : 460}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <span title={unmet ? `${needsText(pack, command)}，填了才能执行` : undefined}>
            <Button variant="primary" type="submit" form="deploy-command-form" disabled={missing || busy}>
              执行
            </Button>
          </span>
        </>
      }
    >
      <form
        id="deploy-command-form"
        className="text-[12px]"
        onSubmit={(e) => {
          e.preventDefault();
          setBusy(true);
          setError(null);
          void onRun(values, shared).then((failed) => {
            setBusy(false);
            if (failed) setError(failed);
          });
        }}
      >
        {command.hint && <div className="mb-3 text-muted">{command.hint}</div>}
        {error && <FormError>{error}</FormError>}
        {command.params.map((p) => (
          <Field key={p.key} label={p.label} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
            {p.optionsFrom ? (
              <RemoteParamInput deployId={deployId} command={command.id} param={p} value={values[p.key] ?? ""} onChange={(v) => setValues((s) => ({ ...s, [p.key]: v }))} />
            ) : (
              // 做成之后要存下来的新密码：留空由后端现生成一个
              <ParamInput param={command.saves?.param === p.key ? { ...p, generate: p.generate ?? "auto" } : labelled(p)} value={values[p.key] ?? ""} onChange={(v) => setValues((s) => ({ ...s, [p.key]: v }))} />
            )}
          </Field>
        ))}
        {command.saves && (
          <div className="mt-1 text-[11px] text-muted" data-saves-note>
            服务里改成了，新密码才会保存到这个部署（没改成，保存的还是原来的）。之后在「账号和密码」里复制它；正在用旧密码的业务系统要跟着改。
          </div>
        )}
        {settings.map((p) => (
          <Field key={p.key} label={command.needs?.includes(p.key) ? `${p.label} *` : p.label} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
            <ParamInput param={p} value={shared[p.key] ?? ""} onChange={(v) => setShared((s) => ({ ...s, [p.key]: v }))} />
          </Field>
        ))}
        {settings.length > 0 && (
          <div className="mt-1 text-[11px] text-muted" data-settings-note>
            {command.needs?.length ? (command.needs.length > 1 ? "带 * 的至少填一项。" : "带 * 的必须填。") : "都可以不填。"}这里填的会记住，下次点开还在。
          </div>
        )}
      </form>
    </Modal>
  );
}

const STATE_TEXT: Record<RunNode["state"], string> = { running: "进行中", ok: "完成", failed: "失败", skipped: "没有动" };

function StepIcon({ step }: { step: RunStep }) {
  if (step.ok === null) return <Loader2 size={13} className="shrink-0 animate-spin text-accent" aria-label="进行中" />;
  if (step.ok) return <Check size={13} className="shrink-0 text-green-600" aria-label="完成" />;
  return <X size={13} className="shrink-0 text-danger" aria-label="失败" />;
}

function RunPanel({ run, deployment }: { run: DeployRun; deployment: Deployment }) {
  const connections = useConnections((s) => s.connections);
  const cancel = useDeploy((s) => s.cancel);
  const past = run.history;
  const nameOf = useMemo(() => {
    const m = new Map(connections.map((c) => [c.id, c.name]));
    // 以前的记录：连接可能已经改名或删掉了，退回到当时记下的名字。
    // 一台服务器上起了多个节点时，节点 ID 是「连接 ID#序号」：显示成「连接名 #序号」
    return (id: string) => {
      const [conn, k] = id.split("#");
      const name = m.get(conn);
      return name ? (k ? `${name} #${k}` : name) : (past?.nodeNames[id] ?? id);
    };
  }, [connections, past]);
  const reveal = async () => {
    if (!past) return;
    const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
    await revealItemInDir(past.path).catch(() => {});
  };
  // 可以按哪些节点筛输出：以这次执行里实际出现的节点为准（单机集群时一台服务器上有好几个节点）
  const seen = [...new Set(run.steps.flatMap((st) => st.nodes))];
  const nodeIds = past ? Object.keys(past.nodeNames) : seen.length > 0 ? seen : deployment.nodes.map((n) => n.connId);
  const [only, setOnly] = useState("");
  const lines = only ? run.lines.filter((l) => l.node === only) : run.lines;

  // 停在底部时跟着新输出往下滚；用户往上翻了就不打扰
  const box = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  useEffect(() => {
    const el = box.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  }, [lines.length, only]);

  const elapsed = Math.max(0, Math.round(((run.endedAt ?? run.startedAt) - run.startedAt) / 1000));
  const summary =
    run.status === "running"
      ? run.cancelling
        ? "正在取消…"
        : "执行中…"
      : run.status === "ok"
        ? `已完成（${elapsed} 秒）`
        : run.status === "cancelled"
          ? "已取消（已经做完的步骤不会撤销）"
          : run.status === "interrupted"
            ? "中断：执行到一半 Qimen 退出了，结果未知"
            : "失败";

  return (
    <div className="flex h-full" data-deploy-run={run.status}>
      <div className="flex w-[340px] shrink-0 flex-col border-r border-line">
        <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-3">
          <span className="font-medium">{run.label}</span>
          <span className={run.status === "failed" ? "text-danger" : run.status === "ok" ? "text-green-600" : "text-muted"} role="status">
            {summary}
          </span>
          {run.status === "running" && (
            <span className="ml-auto">
              <Button disabled={run.cancelling} onClick={() => void cancel(deployment.id)}>
                <CircleSlash size={12} /> 取消
              </Button>
            </span>
          )}
        </div>
        {past && (
          <div className="flex shrink-0 items-center gap-2 border-b border-line bg-panel px-3 py-1 text-[11px] text-muted" data-run-past>
            <History size={12} className="shrink-0" />
            <span className="min-w-0 flex-1 truncate">以前的记录 · {when(run.startedAt)}</span>
            <button className="flex shrink-0 items-center gap-1 rounded px-1 hover:bg-hover" title="在文件夹中显示完整的记录文件" onClick={() => void reveal()}>
              <FolderOpen size={12} /> 记录文件
            </button>
          </div>
        )}
        {run.error && (
          <div className="shrink-0 border-b border-line bg-red-500/10 px-3 py-1.5 whitespace-pre-wrap text-danger" role="alert" data-run-error>
            {run.error}
          </div>
        )}
        <div className="min-h-0 flex-1 overflow-auto p-2" data-run-steps>
          {run.steps.map((s) => (
            <div key={s.id} className="mb-2" data-step={s.id} data-step-ok={s.ok === null ? "running" : String(s.ok)}>
              <div className="flex items-center gap-1.5">
                <StepIcon step={s} />
                <span className={s.ok === false ? "text-danger" : ""}>{s.label}</span>
                {s.nodes.length === 0 && s.ok !== null && <span className="text-[11px] text-muted">{s.message ?? "没有需要做的节点"}</span>}
              </div>
              <div className="mt-1 ml-5 flex flex-wrap gap-1">
                {s.nodes.map((id) => {
                  const st = s.states[id];
                  const why = st?.message ?? (st?.health && st.health.state !== "healthy" ? `${st.health.state === "unhealthy" ? "不健康" : "查不出来"}：${st.health.reason}` : null);
                  const tone = !st ? "border-line text-muted" : st.state === "failed" ? "border-danger text-danger" : st.state === "ok" ? "border-green-600/50 text-green-700" : st.state === "skipped" ? "border-line text-muted line-through" : "border-accent text-accent";
                  return (
                    <button
                      key={id}
                      className={`rounded border px-1.5 text-[11px] ${tone} ${only === id ? "bg-selected" : ""}`}
                      title={`${nameOf(id)}：${st ? STATE_TEXT[st.state] : "等待"}${why ? `——${why}` : ""}（点一下只看它的输出）`}
                      data-node-state={st?.state ?? "waiting"}
                      onClick={() => setOnly(only === id ? "" : id)}
                    >
                      {nameOf(id)}
                    </button>
                  );
                })}
              </div>
              {s.nodes.map((id) => {
                const st = s.states[id];
                const why = st?.state === "failed" ? st.message : st?.state === "running" && st.health && st.health.state !== "healthy" ? `${st.health.state === "unhealthy" ? "还不健康" : "查不出来"}：${st.health.reason}` : null;
                return why ? (
                  <div key={id} className={`mt-0.5 ml-5 text-[11px] ${st?.state === "failed" ? "text-danger" : "text-muted"}`}>
                    {nameOf(id)}：{why}
                  </div>
                ) : null;
              })}
            </div>
          ))}
        </div>
      </div>

      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-3 text-muted">
          <span>输出</span>
          <span className="w-44">
            <Select value={only} onChange={setOnly} options={[{ value: "", label: "全部服务器" }, ...nodeIds.map((id) => ({ value: id, label: nameOf(id) }))]} />
          </span>
          <span className="ml-auto text-[11px]">
            {lines.length} 行{run.dropped > 0 && `（更早的 ${run.dropped} 行已省略）`}
            {past?.capped && "（输出太多，后面的当时没有记）"}
          </span>
        </div>
        <div
          ref={box}
          role="log"
          aria-label="命令输出"
          className="min-h-0 flex-1 overflow-auto bg-panel px-3 py-2 font-mono text-[11px] leading-[17px] select-text"
          onScroll={(e) => {
            const el = e.currentTarget;
            pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
          }}
        >
          {lines.length === 0 && <div className="text-muted">{run.status === "running" ? "还没有输出" : "没有输出"}</div>}
          {lines.map((l) => (
            <div key={l.seq} className={`break-all whitespace-pre-wrap ${l.stream === "err" ? "text-danger" : ""}`}>
              <span className="text-muted">[{nameOf(l.node)}] </span>
              {l.text}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
