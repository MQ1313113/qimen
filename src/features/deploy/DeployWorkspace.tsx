// 部署工作区：左边是部署列表，右边是选中的部署（命令按钮、密码、执行进度和日志）。
import * as ContextMenu from "@radix-ui/react-context-menu";
import { AlertTriangle, ArrowLeftRight, Cable, Check, ChevronDown, ChevronRight, ChevronUp, CircleSlash, Copy, FolderOpen, FolderPlus, History, KeyRound, ListChecks, Loader2, Minus, Network, Pencil, Plus, RefreshCw, Rocket, Server, Trash2, X } from "lucide-react";
import { Fragment, useEffect, useMemo, useRef, useState } from "react";

import { Button, Checkbox, ConfirmDialog, Empty, Field, FormError, Hint, Modal, PromptDialog, Select, TextInput } from "../../components/ui";
import { deployApi, deployParamValue, errorMessage, type DeployCommand, type DeployPack, type DeployPackEntry, type DeployParam, type DeployParamOption, type DeployPlan, type DeployProject, type DeployRunStatus, type DeployRunSummary, type Deployment } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy, type DeployRun, type FollowUpReminder, type PlanItem, type PlanRun, type RunNode, type RunStep } from "../../stores/deploy";
import { ConnectionDialog } from "../connections/ConnectionDialog";
import { PromptHost } from "../ssh/PromptDialogs";
import { ConnInfoPanel, connRowsOf, copyText } from "./ConnInfo";
import { ExportDialog } from "../settings/BackupSection";
import { DeployEditor, ParamInput, SERVER_FILE } from "./DeployEditor";
import { deployServersOf, DeployServersDialog } from "./DeployServers";
import { ProjectTopology } from "./ProjectTopology";

/** 拖到列表的上 / 下边这么多像素以内，列表自己滚 */
const DRAG_EDGE = 28;
/** 拖着的时候指针的落点：`key` 是要画指示线的那一行（`project:<id>` / `deploy:<id>`；"" = 列表空白处） */
type DropSpot = { kind: "project" | "deploy"; key: string; edge: "top" | "bottom"; project: string; before: string | null };

/** 项目标题的右键菜单项（和连接树里的一样） */
/** reason：灰掉的原因，照常的颜色写在这一项后面（灰掉的菜单项收不到鼠标，悬停说明出不来；跟着一起变淡又看不清） */
function ProjItem({ children, onSelect, danger, disabled, reason }: { children: React.ReactNode; onSelect: () => void; danger?: boolean; disabled?: boolean; reason?: string }) {
  return (
    <ContextMenu.Item
      className={`flex cursor-default items-center rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white ${danger ? "text-danger" : ""} ${disabled ? "data-[disabled]:pointer-events-none" : ""}`}
      disabled={disabled}
      onSelect={onSelect}
    >
      <span className={`flex items-center ${disabled ? "opacity-40" : ""}`}>{children}</span>
      {disabled && reason && <span className="ml-2 text-[11px] text-muted">{reason}</span>}
    </ContextMenu.Item>
  );
}

export function DeployWorkspace({ sidebarWidth, switcher }: { sidebarWidth: number; switcher: React.ReactNode }) {
  const { packs, deployments, projects, loaded, error, load } = useDeploy();
  const createProject = useDeploy((s) => s.createProject);
  const renameProject = useDeploy((s) => s.renameProject);
  const deleteProject = useDeploy((s) => s.deleteProject);
  const moveProject = useDeploy((s) => s.moveProject);
  const moveProjectTo = useDeploy((s) => s.moveProjectTo);
  const moveDeployment = useDeploy((s) => s.moveDeployment);
  const [projDialog, setProjDialog] = useState<{ type: "new"; parentId?: string } | { type: "rename"; id: string; name: string } | { type: "delete"; id: string; name: string } | null>(null);
  const runs = useDeploy((s) => s.runs);
  const reminders = useDeploy((s) => s.reminders);
  const save = useDeploy((s) => s.save);
  // 选中的是哪套部署、收起了哪些项目：记在本机。去「连接」那边改完设置再回来（这个页面是重新画的）、
  // 重开 Qimen，都还停在原来那一套上——原来一回来就跳到排第一的那套，带着倒计时提醒的那套得重新找
  const [selected, setSelectedId] = useState<string | null>(() => localStorage.getItem(SELECTED_KEY));
  const setSelected = (id: string) => {
    setSelectedId(id);
    try {
      localStorage.setItem(SELECTED_KEY, id);
    } catch {
      // 存不了只是下次不记得
    }
  };
  // 收起哪些项目（部署多了以后，按项目分开看）
  const [folded, setFolded] = useState<Set<string>>(loadFolded);
  const toggleFold = (name: string) =>
    setFolded((s) => {
      const next = new Set(s);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      try {
        if (next.size === 0) localStorage.removeItem(FOLDED_KEY);
        else localStorage.setItem(FOLDED_KEY, JSON.stringify([...next]));
      } catch {
        // 同上
      }
      return next;
    });
  const [removing, setRemoving] = useState<Deployment | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  // 左侧列表的拖拽：项目（同一级里换位置）、部署（同项目里换位置、拖到别的项目）
  const [drag, setDrag] = useState<{ kind: "project" | "deploy"; id: string; label: string; x: number; y: number } | null>(null);
  const [drop, setDrop] = useState<DropSpot | null>(null);
  const dropRef = useRef<DropSpot | null>(null);
  const suppressClick = useRef(false);
  const listRef = useRef<HTMLDivElement>(null);
  const [editor, setEditor] = useState<{ editing: Deployment | null; project?: string } | null>(null);
  // 正在看哪个项目的架构拓扑图（项目 ID）
  const [topo, setTopoId] = useState<string | null>(null);
  // 打开时先看哪一页：拓扑图，还是所有服务的连接信息
  const [topoTab, setTopoTab] = useState<"topology" | "connections">("topology");
  // 正在配置哪个项目的部署服务器（项目名）
  const [serversOf, setServersOf] = useState<string | null>(null);
  // 正在导出哪个项目（连同子项目）
  const [exporting, setExporting] = useState<{ id: string; name: string } | null>(null);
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
  // 一个项目（连同子项目）里配了几台部署服务器：有服务器也不让删
  const subtreeServers = (p: DeployProject): number =>
    deployServersOf(connections, p.name).length + (tree.byParent.get(p.id) ?? []).reduce((n, c) => n + subtreeServers(c), 0);
  const broken = packs.filter((e) => e.error);
  const canCreate = packs.some((e) => e.pack);

  // 把一套部署挪到别的项目（右键菜单）。别的都不动；那边有同名的，后端会自动加编号
  const moveTo = async (d: Deployment, project: string) => {
    setListError(null);
    try {
      await save(d.id, { name: d.name, project, packId: d.packId, params: d.params, nodes: d.nodes, prod: d.prod, layout: d.layout }, {});
    } catch (e) {
      setListError(`「${d.name}」没有挪成：${errorMessage(e)}`);
    }
  };
  /** 拖着的时候：指针落在这两行里哪个位置（画一条指示线） */
  const dropStyle = (key: string): React.CSSProperties | undefined =>
    drop && drop.key === key ? { boxShadow: drop.edge === "top" ? "inset 0 2px 0 0 var(--q-accent)" : "inset 0 -2px 0 0 var(--q-accent)" } : undefined;
  /**
   * 拖拽用指针事件（和连接树一样：Tauri 的 WKWebView 里 HTML5 拖放不可靠）。
   * 项目：只在同一级里换位置（放到某个同级项目的前面 / 后面，空白处 = 这一级的最后）。
   * 部署：放到某套部署的前面 / 后面（在它所在的项目里），放到项目标题上 = 移到那个项目的最后。
   */
  const beginDrag = (e: React.PointerEvent, kind: "project" | "deploy", id: string, label: string) => {
    if (e.button !== 0) return;
    const sx = e.clientX;
    const sy = e.clientY;
    let active = false;
    dropRef.current = null;
    const hover = (x: number, y: number) => {
      const el = (document.elementFromPoint(x, y) as HTMLElement | null)?.closest<HTMLElement>("[data-deploy-node]");
      let next: DropSpot | null = null;
      if (el) {
        const key = el.dataset.deployNode!;
        const rect = el.getBoundingClientRect();
        const edge: "top" | "bottom" = y < rect.top + rect.height / 2 ? "top" : "bottom";
        if (key.startsWith("project:")) {
          const pid = key.slice(8);
          const p = projects.find((x) => x.id === pid);
          if (p && kind === "deploy") next = { kind, key, edge: "bottom", project: p.name, before: null };
          else if (p && p.id !== id && (p.parentId ?? null) === (projects.find((x) => x.id === id)?.parentId ?? null)) {
            const sibs = tree.byParent.get(p.parentId ?? null) ?? [];
            const after = sibs[sibs.findIndex((x) => x.id === p.id) + 1];
            next = { kind, key, edge, project: p.name, before: edge === "top" ? p.id : after && after.id !== id ? after.id : null };
          }
        } else if (key.startsWith("deploy:") && kind === "deploy") {
          const did = key.slice(7);
          if (did !== id) {
            const target = deployments.find((d) => d.id === did);
            if (target) {
              const proj = target.project || "默认";
              // 目标项目里现在的顺序（去掉自己——后端也是先把自己拿出来再插）
              const ids = deploymentsOf(proj).filter((d) => d.id !== id).map((d) => d.id);
              const i = ids.indexOf(did);
              const before = edge === "top" ? did : i >= 0 && i + 1 < ids.length ? ids[i + 1] : null;
              next = { kind, key, edge, project: proj, before };
            }
          }
        }
      } else if (kind === "project" && (document.elementFromPoint(x, y) as HTMLElement | null)?.closest("[data-deploy-blank]")) {
        // 列表下面的空白处：放到这一级的最后
        next = { kind, key: "", edge: "bottom", project: "", before: null };
      }
      if (next === dropRef.current || (next && dropRef.current && next.key === dropRef.current.key && next.edge === dropRef.current.edge && next.before === dropRef.current.before && next.project === dropRef.current.project)) return;
      dropRef.current = next;
      setDrop(next);
    };
    // 指针到了列表的上 / 下边（或更外面）：列表自己慢慢滚，滚动时落点重新算
    const scroll = { dir: 0, raf: 0, x: 0, y: 0 };
    const tick = () => {
      const box = listRef.current;
      if (!scroll.dir || !box) {
        scroll.raf = 0;
        return;
      }
      const before = box.scrollTop;
      box.scrollTop += scroll.dir * 8;
      if (box.scrollTop !== before) hover(scroll.x, scroll.y);
      scroll.raf = requestAnimationFrame(tick);
    };
    const move = (ev: PointerEvent) => {
      if (!active) {
        if (Math.hypot(ev.clientX - sx, ev.clientY - sy) < 4) return;
        active = true;
        document.body.style.cursor = "grabbing";
      }
      setDrag({ kind, id, label, x: ev.clientX, y: ev.clientY });
      hover(ev.clientX, ev.clientY);
      const box = listRef.current?.getBoundingClientRect();
      scroll.x = ev.clientX;
      scroll.y = ev.clientY;
      scroll.dir = !box || ev.clientX < box.left || ev.clientX > box.right ? 0 : ev.clientY < box.top + DRAG_EDGE ? -1 : ev.clientY > box.bottom - DRAG_EDGE ? 1 : 0;
      if (scroll.dir && !scroll.raf) scroll.raf = requestAnimationFrame(tick);
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      scroll.dir = 0;
      if (scroll.raf) cancelAnimationFrame(scroll.raf);
      document.body.style.cursor = "";
      setDrag(null);
      setDrop(null);
      if (!active) return;
      // pointerup 之后紧跟着的 click 要忽略（不然拖完还会选中 / 展开收起）
      suppressClick.current = true;
      window.setTimeout(() => (suppressClick.current = false), 0);
      const spot = dropRef.current;
      dropRef.current = null;
      if (!spot) return;
      const fail = (err: unknown) => setListError(`「${label}」没有挪成：${errorMessage(err)}`);
      // before 是 null 的意思是「放到最后」——不能拿它当「位置没变」，照常交给后端（位置本来就在最后时后端重编号也无妨）
      if (kind === "project") moveProjectTo(id, spot.before).catch(fail);
      else moveDeployment(id, spot.project, spot.before).catch(fail);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };

  const renderDeployment = (d: Deployment, depth: number) => {
    const pack = packs.find((e) => e.id === d.packId)?.pack;
    const run = runs[d.id];
    const busy = run?.status === "running";
    // 写明是哪几台服务器（原来只有「1 台」：两套「服务器准备」的两行一模一样，分不出各是哪台）
    const names = d.nodes.map((n) => connections.find((c) => c.id === n.connId)?.name ?? "（连接已删除）");
    const servers = names.length === 0 ? "还没选服务器" : names.length <= 2 ? names.join("、") : `${names.slice(0, 2).join("、")} 等 ${names.length} 台`;
    const packName = pack?.meta.name ?? `包「${d.packId}」不可用`;
    return (
      <ContextMenu.Root key={d.id}>
        <ContextMenu.Trigger asChild>
          <button
            role="option"
            aria-selected={d.id === current?.id}
            className={`flex w-full items-center gap-2 rounded px-2 py-1.5 text-left ${d.id === current?.id ? "bg-selected" : "hover:bg-hover"}`}
            style={{ paddingLeft: 16 + depth * 12, ...dropStyle(`deploy:${d.id}`) }}
            // 名字、服务器长了会被截断：悬停看全的
            title={`${d.name}\n${packName} · ${names.length > 0 ? names.join("、") : "还没选服务器"}`}
            data-deploy-row={d.name}
            data-deploy-node={`deploy:${d.id}`}
            data-drop-edge={drop?.key === `deploy:${d.id}` ? drop.edge : undefined}
            onPointerDown={(e) => beginDrag(e, "deploy", d.id, d.name)}
            onClick={() => !suppressClick.current && setSelected(d.id)}
          >
            <span className="min-w-0 flex-1">
              <span className="block truncate font-medium">{d.name}</span>
              <span className="block truncate text-[11px] text-muted" data-row-servers>
                {d.name === packName ? servers : `${packName} · ${servers}`}
              </span>
            </span>
            {busy && <Loader2 size={13} className="shrink-0 animate-spin text-accent" aria-label="正在执行" />}
            {/* 不点进去也看得出哪套还挂着「有一步没做」的提醒、哪套上一次执行失败了 */}
            {!busy && reminders[d.id] && <span className="h-2 w-2 shrink-0 rounded-full bg-amber-500" role="img" aria-label="有一步还没做" data-row-reminder />}
            {!busy && !reminders[d.id] && run?.status === "failed" && <span className="h-2 w-2 shrink-0 rounded-full bg-danger" role="img" aria-label="上一次执行失败" data-row-failed />}
            {d.prod && <span className="shrink-0 rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
          </button>
        </ContextMenu.Trigger>
        <ContextMenu.Portal>
          <ContextMenu.Content className="min-w-[170px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg">
            <ProjItem
              disabled={busy}
              onSelect={() => {
                setSelected(d.id);
                setEditor({ editing: d });
              }}
            >
              编辑部署…
            </ProjItem>
            <ContextMenu.Sub>
              <ContextMenu.SubTrigger
                disabled={busy}
                className={`flex cursor-default items-center rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white data-[state=open]:bg-hover ${busy ? "opacity-40" : ""}`}
              >
                移到项目
                <ChevronRight size={12} className="ml-auto" aria-hidden />
              </ContextMenu.SubTrigger>
              <ContextMenu.Portal>
                <ContextMenu.SubContent className="max-h-[60vh] min-w-[150px] overflow-auto rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg">
                  {projects.map((p) => (
                    <ProjItem key={p.id} disabled={p.name === (d.project || "默认")} onSelect={() => void moveTo(d, p.name)}>
                      {p.name}
                      {p.name === (d.project || "默认") && <span className="ml-2 text-[11px]">（现在在这）</span>}
                    </ProjItem>
                  ))}
                </ContextMenu.SubContent>
              </ContextMenu.Portal>
            </ContextMenu.Sub>
            <ContextMenu.Separator className="my-1 h-px bg-line" />
            <ProjItem danger disabled={busy} onSelect={() => setRemoving(d)}>
              删除部署…
            </ProjItem>
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>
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
              <div className="flex items-center" data-deploy-node={`project:${p.id}`} data-drop-edge={drop?.key === `project:${p.id}` ? drop.edge : undefined} style={dropStyle(`project:${p.id}`)}>
              <button
                className="flex min-w-0 flex-1 items-center gap-1 rounded px-2 py-1 text-left text-[11px] font-medium text-muted hover:bg-hover"
                style={{ paddingLeft: 8 + depth * 12 }}
                aria-expanded={open}
                title="点一下展开 / 收起；右键可以新建部署、新建子项目、改名、上移下移、删除；按住拖动可以换位置"
                onPointerDown={(e) => beginDrag(e, "project", p.id, p.name)}
                onClick={() => !suppressClick.current && toggleFold(p.name)}
              >
                <ChevronRight size={12} className={`shrink-0 transition-transform ${open ? "rotate-90" : ""}`} aria-hidden />
                <span className="truncate">{p.name}</span>
                <span className="shrink-0">（{items.length + children.length}）</span>
              </button>
              <button
                className="flex shrink-0 items-center gap-0.5 rounded p-1 text-[11px] text-muted hover:bg-hover"
                title={`部署服务器：这个项目能用的服务器（${deployServersOf(connections, p.name).length} 台），新建部署前要先配好`}
                aria-label="部署服务器"
                data-project-servers={deployServersOf(connections, p.name).length}
                onClick={() => setServersOf(p.name)}
              >
                <Server size={13} />
                {deployServersOf(connections, p.name).length}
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
                <ProjItem onSelect={() => setServersOf(p.name)}>配置服务器…</ProjItem>
                <ProjItem onSelect={() => setProjDialog({ type: "new", parentId: p.id })}>新建子项目…</ProjItem>
                <ProjItem onSelect={() => setTopo(p.id)}>架构拓扑图…</ProjItem>
                <ProjItem onSelect={() => setTopo(p.id, "connections")}>连接信息…</ProjItem>
                <ProjItem onSelect={() => setExporting({ id: p.id, name: p.name })}>导出…</ProjItem>
                <ContextMenu.Separator className="my-1 h-px bg-line" />
                <ProjItem onSelect={() => setProjDialog({ type: "rename", id: p.id, name: p.name })}>重命名…</ProjItem>
                <ProjItem onSelect={() => void moveProject(p.id, true)}>上移</ProjItem>
                <ProjItem onSelect={() => void moveProject(p.id, false)}>下移</ProjItem>
                <ContextMenu.Separator className="my-1 h-px bg-line" />
                <ProjItem
                  danger
                  disabled={p.name === "默认" || subtreeDeployments(p) > 0 || subtreeServers(p) > 0}
                  reason={p.name === "默认" ? "「默认」不能删" : subtreeDeployments(p) > 0 ? `里面还有 ${subtreeDeployments(p)} 个部署，先移走或删掉` : `里面还有 ${subtreeServers(p)} 台服务器，先删掉`}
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
        {listError && (
          <div className="flex shrink-0 items-start gap-1 border-b border-line bg-red-500/10 px-2 py-1 text-[11px] text-danger" role="alert" data-deploy-list-error>
            <span className="selectable min-w-0 flex-1">{listError}</span>
            <button className="shrink-0 rounded p-1 hover:bg-danger/10" title="知道了" aria-label="知道了" onClick={() => setListError(null)}>
              <X size={11} />
            </button>
          </div>
        )}
        <div ref={listRef} className="min-h-0 flex-1 overflow-auto p-1" role="listbox" aria-label="部署列表">
          {loaded && deployments.length === 0 && <Empty className="py-6" title="还没有部署。点上面的「新建部署」开始" />}
          {renderProject(null, 0)}
          {tree.orphans.map((name) => (
            <div key={name} className="mb-1" data-project-group={name}>
              <button
                className="flex w-full items-center gap-1 rounded px-2 py-1 text-left text-[11px] font-medium text-muted hover:bg-hover"
                aria-expanded={!folded.has(name)}
                onClick={() => toggleFold(name)}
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
              <div
                className="min-h-[120px] flex-1"
                data-deploy-blank
                aria-label="部署列表空白处（右键新建）"
                data-drop-edge={drop && drop.key === "" ? drop.edge : undefined}
                style={drop && drop.key === "" ? { boxShadow: "inset 0 2px 0 0 var(--q-accent)" } : undefined}
              />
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
              <div key={e.id} className="selectable line-clamp-3 break-all" title={e.error ?? ""}>
                {e.id}：{e.error}
              </div>
            ))}
          </div>
        )}
      </aside>
      {drag && (
        <div className="pointer-events-none fixed z-50 max-w-56 truncate rounded border border-accent bg-bg px-2 py-1 text-[12px] shadow-lg" style={{ left: drag.x + 12, top: drag.y + 8 }} data-deploy-drag>
          {drag.kind === "project" ? "📁 " : ""}
          {drag.label}
        </div>
      )}

      {/* 补上侧栏拖动条的那 4 像素，右边的内容和连接那一侧对齐 */}
      <main className="ml-1 min-w-0 flex-1">
        {error && <div className="m-3 rounded bg-red-500/10 px-2 py-1.5 text-danger">{error}</div>}
        {current ? (
          <DeploymentDetail key={current.id} deployment={current} entry={packs.find((e) => e.id === current.packId)} onEdit={() => setEditor({ editing: current })} />
        ) : (
          loaded && (
            <div className="flex h-full flex-col items-center justify-center gap-3 text-muted">
              <Rocket size={28} />
              <div>先给项目配置服务器（项目标题上的服务器图标），再新建部署：选一个部署包、填参数、挑服务器、点「安装」</div>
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
            // 项目名在整棵树里不能重复。后端遇到同名是直接把已有的那个交回来——原来框照常关掉，却什么也没多出来
            if (projects.some((p) => p.name === n)) throw new Error(`已经有一个叫「${n}」的项目了（项目名不能重复，别的项目下面的子项目也算），换个名字`);
            await createProject(n, projDialog.parentId ?? null);
            setProjDialog(null);
          }}
        />
      )}
      {projDialog?.type === "rename" && (
        <PromptDialog open title="重命名项目" label="项目名称" initial={projDialog.name} onClose={() => setProjDialog(null)} onSubmit={async (n) => { if (n !== projDialog.name) await renameProject(projDialog.id, n); setProjDialog(null); }} />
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
      {serversOf && <DeployServersDialog project={serversOf} onClose={() => setServersOf(null)} />}
      {exporting && (
        <ExportDialog
          onClose={() => setExporting(null)}
          target={{ scope: { kind: "project", id: exporting.id }, label: `项目「${exporting.name}」`, name: exporting.name }}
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
      {removing && <DeleteDeploymentDialog deployment={removing} onClose={() => setRemoving(null)} />}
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
  const [confirm, setConfirm] = useState<{ cmd: DeployCommand; params: Record<string, string>; message: string; values: { label: string; value: string }[] } | null>(null);
  const [force, setForce] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [copied, setCopied] = useState<{ key: string; error?: string } | null>(null);
  // 一点就做的命令还没开始就被拒绝了：原因显示在命令按钮上方（有对话框的命令显示在对话框里）
  const [refusal, setRefusal] = useState<{ label: string; message: string } | null>(null);
  const [connInfo, setConnInfo] = useState(false);
  // 从「还有一步没做」的提醒里直接打开某台服务器的连接设置
  const [editingConn, setEditingConn] = useState<string | null>(null);
  // 命令多的包（服务器准备有四十多条）可以把命令区收起来，把地方让给下面的进度和输出
  const [cmdFolded, setCmdFolded] = useState(() => localStorage.getItem(COMMANDS_FOLDED_KEY) === "1");
  const foldCommands = (on: boolean) => {
    setCmdFolded(on);
    try {
      if (on) localStorage.setItem(COMMANDS_FOLDED_KEY, "1");
      else localStorage.removeItem(COMMANDS_FOLDED_KEY);
    } catch {
      // 存不了只是下次不记得
    }
  };
  const connections = useConnections((s) => s.connections);
  const serverNames = d.nodes.map((n) => connections.find((c) => c.id === n.connId)?.name ?? "（连接已删除）");

  /** 发起一条命令：真的开始了 / 转去让用户确认了 / 没有执行（带原因） */
  const launch = async (cmd: DeployCommand, params: Record<string, string>, opts: { force: boolean; confirmed: boolean }, settings: Record<string, string> = {}): Promise<"started" | "confirm" | { refused: string }> => {
    setRefusal(null);
    const r = await start(d.id, cmd.id, cmd.label, params, opts);
    if (r.kind === "started") return "started";
    if (r.kind === "refused") return { refused: r.message };
    setForce(false);
    setConfirm({ cmd, params, message: r.message, values: pack ? chosenValues(pack, d, cmd, params, settings) : [] });
    return "confirm";
  };
  const click = (cmd: DeployCommand) => {
    const blocked = pack ? blockedReason(pack, d, cmd) : null;
    if (blocked) return setRefusal({ label: cmd.label, message: blocked });
    if (cmd.params.length > 0 || (pack && settingsOf(pack, d, cmd).length > 0)) return setAsking(cmd);
    void launch(cmd, {}, { force: false, confirmed: false }).then((r) => {
      if (typeof r === "object") setRefusal({ label: cmd.label, message: r.refused });
    });
  };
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
  // 密码那一行放什么：别的服务连它用得上的那几个（按「连接信息」的顺序，写明是哪个入口、哪个账号）排在这里，
  // 其余的（节点间的口令、状态页密码…）在「全部账号和密码」里。包没有声明连接点时照旧全列
  const quickSecrets: { key: string; text: string }[] = [];
  for (const r of pack ? connRowsOf(d, pack, connections) : []) {
    if (r.passwordKey && !quickSecrets.some((q) => q.key === r.passwordKey)) quickSecrets.push({ key: r.passwordKey, text: r.user ? `${r.label}（账号 ${r.user}）` : r.label });
  }
  const shownSecrets = quickSecrets.length > 0 ? quickSecrets : secretParams.map((p) => ({ key: p.key, text: p.label }));
  const labelOfSecret = (key: string) => secretParams.find((p) => p.key === key)?.label ?? key;
  const hasEndpoints = (pack?.endpoints ?? []).length > 0;
  const commands = pack ? commandsOf(pack, d.layout) : [];

  return (
    <div className="flex h-full flex-col" data-deployment={d.name}>
      <header className="flex shrink-0 items-center gap-2 border-b border-line px-3 py-2">
        <span className="text-[14px] font-semibold">{d.name}</span>
        {d.prod && <span className="rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
        <span className="text-muted">
          {pack ? `${pack.meta.name} ${pack.meta.version}` : `部署包「${d.packId}」不可用`}
          {pack?.layouts.find((l) => l.id === d.layout) && ` · ${pack.layouts.find((l) => l.id === d.layout)!.label}`} ·{" "}
          {/* 写明是哪几台（原来只有「1 台服务器」，两套「服务器准备」看不出各是哪台） */}
          <span title={serverNames.length > 3 ? serverNames.join("、") : undefined} data-detail-servers>
            {serverNames.length === 0 ? "还没有选服务器" : serverNames.length <= 3 ? serverNames.join("、") : `${serverNames.slice(0, 3).join("、")} 等 ${serverNames.length} 台`}
          </span>
        </span>
        <span className="ml-auto flex gap-1">
          {hasEndpoints && (
            <button className="rounded p-1 text-muted hover:bg-hover" title="连接信息：别的服务连它用哪个地址、端口、账号" aria-label="连接信息" onClick={() => setConnInfo(true)}>
              <Cable size={14} />
            </button>
          )}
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
              <div key={p} className="selectable">
                · {p}
              </div>
            ))}
          </div>
        )}
        {conflicts.length > 0 && (
          <div className="mb-2 rounded bg-amber-500/10 px-2 py-1.5" role="alert" data-deploy-conflicts>
            <div className="mb-0.5 flex items-center gap-1 font-medium text-amber-700">
              <AlertTriangle size={13} /> 和别的部署撞了（装上去多半会互相打架，建议编辑部署把端口 / 目录错开）：
            </div>
            {conflicts.map((c) => (
              <div key={c} className="selectable">
                · {c}
              </div>
            ))}
          </div>
        )}
        {refusal && (
          <div className="mb-2 flex items-start gap-2 rounded bg-red-500/10 px-2 py-1.5 text-danger" role="alert" data-deploy-refused>
            <span className="selectable min-w-0 flex-1 whitespace-pre-wrap">
              「{refusal.label}」没有执行：{refusal.message}
            </span>
            <button className="shrink-0 rounded p-1 hover:bg-danger/10" title="知道了" aria-label="知道了" onClick={() => setRefusal(null)}>
              <X size={12} />
            </button>
          </div>
        )}
        {pack && reminder && (
          <FollowUpBanner
            key={`${reminder.from}@${reminder.at}`}
            reminder={reminder}
            commands={commands}
            servers={d.nodes.map((n) => connections.find((c) => c.id === n.connId)).filter((c) => !!c).map((c) => ({ id: c.id, name: c.name }))}
            onEditConn={setEditingConn}
            disabled={running || !problems || problems.length > 0}
            onRun={click}
            onDismiss={() => dismissReminder(d.id)}
          />
        )}
        {pack && commands.length > FOLDABLE_COMMANDS && (
          <div className="mb-1 flex items-center gap-2 text-[11px] text-muted">
            <button className="flex items-center gap-0.5 rounded px-1 hover:bg-hover" aria-expanded={!cmdFolded} data-commands-toggle onClick={() => foldCommands(!cmdFolded)}>
              {cmdFolded ? <ChevronDown size={12} /> : <ChevronUp size={12} />}
              {cmdFolded ? `展开命令（${commands.length} 条）` : "收起命令"}
            </button>
            {cmdFolded && <span>命令收起来了，下面的进度和输出能多看几行</span>}
          </div>
        )}
        {pack && !(cmdFolded && commands.length > FOLDABLE_COMMANDS) && (
          <div className="flex flex-col gap-1.5" data-deploy-commands>
            {(pack.plans ?? []).length > 0 && (
              <div className="flex flex-wrap items-center gap-2">
                {(pack.plans ?? []).map((p) => (
                  <span key={p.id} data-tip title={p.hint ?? undefined}>
                    <Button variant="primary" disabled={running || !problems || problems.length > 0} onClick={() => setPlanning(p)}>
                      <ListChecks size={13} /> {p.label}…
                    </Button>
                  </span>
                ))}
                <span className="text-[11px] text-muted">排好了先后，勾上要做的一口气做完；下面的按钮是单独做某一件</span>
              </div>
            )}
            {commandGroups(commands).map((g) => (
              <div key={g.group ?? ""} className="flex flex-wrap items-center gap-2" data-command-group={g.group ?? undefined}>
                {g.group && <span className="w-[76px] shrink-0 text-[11px] text-muted">{g.group}</span>}
                {g.items.map((family) => {
                  const buttons = family.map((c, i) => {
                    // 这条命令现在做不了（清单里写了 onlyWhen，比如「发布网站文件」只给静态网站）：按钮灰掉、说明为什么
                    const blocked = blockedReason(pack, d, c);
                    return (
                    <span key={c.id} data-tip className="inline-flex items-center gap-1" title={blocked ?? c.hint ?? c.confirm ?? undefined}>
                      {/* 两个按钮是什么关系：先后两步画「›」，反过来做的画「⇄」（原来一律是「›」，「挂载 › 卸载」读起来像先后两步） */}
                      {i > 0 &&
                        (c.pair === "reverse" ? (
                          <ArrowLeftRight size={12} className="text-muted" aria-hidden data-pair="reverse" />
                        ) : c.pair === "also" ? (
                          <span className="px-0.5 text-[11px] text-muted" aria-hidden data-pair="also">
                            或
                          </span>
                        ) : (
                          <ChevronRight size={12} className="text-muted" aria-hidden data-pair="next" />
                        ))}
                      <Button
                        // 危险的命令是红字红边框：一排里常有好几条，都涂成实心红反而看不出轻重；实心红留给确认框里的「继续」
                        variant={c.danger ? "danger-outline" : c.id === commands[0]?.id && (pack.plans ?? []).length === 0 ? "primary" : "default"}
                        disabled={running || !problems || problems.length > 0 || !!blocked}
                        data-command-blocked={blocked ? "true" : undefined}
                        onClick={() => click(c)}
                      >
                        {c.label}
                      </Button>
                    </span>
                    );
                  });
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
            {/* 现在用不了的命令（onlyWhen 不满足）：按钮是灰的，这里写明为什么、该怎么办 */}
            {commands.map((c) => {
              const why = blockedReason(pack, d, c);
              return why ? (
                <div key={c.id} className="flex items-start gap-1 text-[11px] text-muted" data-command-blocked-note={c.id}>
                  <span className="selectable">「{c.label}」现在用不了：{why}</span>
                </div>
              ) : null;
            })}
          </div>
        )}
        {secretParams.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px]" data-deploy-secrets>
            <span className="text-muted">{quickSecrets.length > 0 ? "连接用的密码（点一下复制）：" : "密码（点一下复制；留空自动生成的也在这里）："}</span>
            {shownSecrets.map((q) =>
              d.secretKeys.includes(q.key) ? (
                <button key={q.key} className="flex items-center gap-1 rounded border border-line px-1.5 py-0.5 hover:bg-hover" title={`复制「${labelOfSecret(q.key)}」到剪贴板`} data-secret={q.key} onClick={() => void copy(q.key)}>
                  <Copy size={11} /> {q.text}
                </button>
              ) : (
                <span key={q.key} className="text-muted" title="还没有保存这个密码">
                  {q.text}（未设置）
                </span>
              ),
            )}
            <button className="text-accent hover:underline" onClick={() => setAccounts(true)}>
              全部账号和密码{quickSecrets.length > 0 && secretParams.length > quickSecrets.length ? `（${secretParams.length} 个）` : ""}…
            </button>
            {hasEndpoints && (
              <button className="text-accent hover:underline" onClick={() => setConnInfo(true)}>
                连接信息…
              </button>
            )}
            {copied && (
              <span className={copied.error ? "text-danger" : "text-green-600"} role="status">
                {copied.error ?? `已复制「${labelOfSecret(copied.key)}」，30 秒后自动清空剪贴板`}
              </span>
            )}
          </div>
        )}
      </div>

      {plan && <PlanStrip plan={plan} deployId={d.id} />}
      <div className="min-h-0 flex-1">{run ? <RunPanel key={run.runId} run={run} deployment={d} /> : <div className="flex h-full items-center justify-center text-muted">点上面的命令开始。执行过程和每台服务器的输出会显示在这里</div>}</div>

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
            // 框先留着，真的开始执行了才关：
            // · 还没开始就被拒绝的（格式不对、文件找不到…）：原因显示在框里，填的东西都还在
            // · 要先确认的：确认框叠在上面，在那边点「取消」就回到这个填好的框
            // （原来是先关框再校验、再确认：一个字填错，整框重填，上一次执行的输出也被一条「失败」顶掉）
            const r = await launch(asking, params, { force: false, confirmed: false }, settings);
            if (typeof r === "object") return r.refused;
            if (r === "started") setAsking(null);
            return null;
          }}
        />
      )}
      {confirm && (
        <ConfirmDialog
          open
          title={`${confirm.cmd.label}`}
          confirmText="继续"
          width={confirm.message.length > 160 || confirm.values.length > 0 ? 480 : undefined}
          message={
            <span className="block">
              <span className="selectable block whitespace-pre-wrap">{confirm.message}</span>
              {confirm.values.length > 0 && (
                // 这次填了什么（密码不列）：点「继续」之前能核对一眼——确认的话里写着「请确认填的是你要的那块盘」，框里总得看得到是哪块
                <span className="mt-2 block rounded bg-panel px-2 py-1.5" data-confirm-values>
                  <span className="mb-0.5 block text-[11px] text-muted">这次填的：</span>
                  {confirm.values.map((v) => (
                    <span key={v.label} className="block">
                      <span className="text-muted">{v.label}：</span>
                      <span className="selectable font-mono break-all">{v.value}</span>
                    </span>
                  ))}
                </span>
              )}
              {canForce(confirm.cmd) && (
                <span className="mt-2 block border-t border-line pt-1">
                  <Checkbox label="跳过开始前的检查（有节点不健康也继续，风险自负）" checked={force} onChange={setForce} />
                </span>
              )}
            </span>
          }
          onClose={() => setConfirm(null)}
          onConfirm={async () => {
            // 等到知道「开始了没有」就行（不等它跑完）：开始了，确认框和下面的命令框一起关，进度在下面看
            const r = await launch(confirm.cmd, confirm.params, { force, confirmed: true });
            // 到这一步才被拒绝（比如别的命令抢先开始了）：原因显示在确认框里
            if (typeof r === "object") throw new Error(r.refused);
            setAsking(null);
          }}
        />
      )}
      {deleting && <DeleteDeploymentDialog deployment={d} onClose={() => setDeleting(false)} />}
      {editingConn &&
        (() => {
          const conn = connections.find((c) => c.id === editingConn);
          return conn ? <ConnectionDialog target={{ editing: conn, kind: conn.kind, groupId: conn.groupId ?? null }} onClose={() => setEditingConn(null)} /> : null;
        })()}
      {connInfo && entry && (
        <Modal open onOpenChange={(o) => !o && setConnInfo(false)} title={`「${d.name}」的连接信息`} width={760} footer={<Button onClick={() => setConnInfo(false)}>关闭</Button>}>
          <ConnInfoPanel project={d.name} deployments={[d]} packs={[entry]} connections={connections} onPick={() => setConnInfo(false)} />
        </Modal>
      )}
      {history && <HistoryDialog deployment={d} running={running} onClose={() => setHistory(false)} />}
      {/* 执行过程中的提问（sudo 密码、主机指纹…）不在这里挂：见 App 里的 DeployPrompts——切到别处时也要弹得出来 */}
    </div>
  );
}

const SELECTED_KEY = "qimen.deploy.selected";
const FOLDED_KEY = "qimen.deploy.folded";
function loadFolded(): Set<string> {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(FOLDED_KEY) ?? "[]");
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
  } catch {
    return new Set();
  }
}
const COMMANDS_FOLDED_KEY = "qimen.deploy.commandsFolded";
/** 命令比这个数多的包，命令区才给「收起」的开关 */
const FOLDABLE_COMMANDS = 12;

/** 删除一套部署前的确认（详情标题栏的删除按钮、左侧列表的右键菜单都用它） */
function DeleteDeploymentDialog({ deployment: d, onClose }: { deployment: Deployment; onClose: () => void }) {
  const remove = useDeploy((s) => s.remove);
  return (
    <ConfirmDialog
      open
      title="删除部署"
      confirmText="删除"
      message={
        <span>
          删除「{d.name}」？<span className="mt-1 block text-muted">只会删掉 Qimen 里的这条记录和保存的密码；服务器上已经部署的东西不会动（要停掉集群请先执行「停止」）。密码删了就找不回来，需要的话先复制出来。</span>
        </span>
      }
      onClose={onClose}
      onConfirm={() => remove(d.id)}
    />
  );
}

/** 确认框里列出这次填的东西（密码不列）。命令自己的参数用这次填的；命令用到的设置用对话框里的（刚存回部署，手上的 d 可能还是旧的） */
function chosenValues(pack: DeployPack, d: Deployment, cmd: DeployCommand, params: Record<string, string>, settings: Record<string, string>): { label: string; value: string }[] {
  const show = (p: DeployParam, raw: string): string | null => {
    if (p.type === "password") return null;
    if (p.type === "bool") return raw === "true" ? "是" : "否";
    const v = raw.trim();
    if (!v) return null;
    if (p.type === "enum") {
      const label = p.optionLabels?.[p.options.indexOf(v)];
      return label ? label.replace(/\$\{([A-Za-z0-9_]+)\}/g, (_, k: string) => shownValue(pack, d, k) || "（没填）") : v;
    }
    // 多选：勾中的几项的名字（括号里的说明不用再念一遍）
    if (p.type === "multi")
      return v
        .split(/\s+/)
        .map((o) => (p.optionLabels?.[p.options.indexOf(o)] || o).replace(/（.*）$/, ""))
        .join("、");
    // 文件只说文件名（本机的目录不用给人看）
    if (p.type === "file") return v.startsWith(SERVER_FILE) ? `服务器上的 ${v.slice(SERVER_FILE.length)}` : v.split(/[\\/]/).pop() || v;
    const lines = v.split("\n");
    return lines.length > 1 ? `${lines[0]} …（共 ${lines.length} 行）` : v;
  };
  const out: { label: string; value: string }[] = [];
  for (const p of cmd.params) {
    const v = show(p, params[p.key] ?? "");
    if (v !== null) out.push({ label: p.label, value: v });
  }
  for (const p of settingsOf(pack, d, cmd)) {
    const v = show(p, settings[p.key] ?? shownValue(pack, d, p.key));
    if (v !== null) out.push({ label: p.label, value: v });
  }
  return out;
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
        {list && list.length === 0 && <Empty className="py-6" title="还没有执行记录" />}
        <div className="max-h-[50vh] overflow-auto">
          {list?.map((r) => (
            <button key={r.runId} className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-hover disabled:opacity-50" disabled={running} data-run-record={r.status} onClick={() => void open(r.runId)}>
              <span className="w-[150px] shrink-0 text-muted">{when(r.startedAt)}</span>
              <span className="w-[110px] shrink-0 truncate font-medium" title={r.label}>
                {r.label}
              </span>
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
function FollowUpBanner(props: {
  reminder: FollowUpReminder;
  commands: DeployCommand[];
  /** 这套部署的服务器（连接）：提醒要用户去改连接设置时，给直接打开的按钮 */
  servers: { id: string; name: string }[];
  onEditConn: (connId: string) => void;
  disabled: boolean;
  onRun: (c: DeployCommand) => void;
  onDismiss: () => void;
}) {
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
      <div className="mt-1.5 flex flex-wrap gap-2">
        {/* 要去改连接设置的：直接在这里打开（原来得切到「连接」那边找到这台、改完再切回来找这套部署） */}
        {follow.connection &&
          !late &&
          props.servers.slice(0, 3).map((sv) => (
            <Button key={sv.id} onClick={() => props.onEditConn(sv.id)}>
              <Pencil size={12} /> 改「{sv.name}」的连接设置…
            </Button>
          ))}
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
          <button className="ml-auto rounded p-1 text-muted hover:bg-hover" title="收起这次的结果" aria-label="收起这次的结果" onClick={() => dismiss(deployId)}>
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
                        <Field key={p.key} label={p.label} group={p.type === "multi"} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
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
        ) : param.type === "multi" && options.length > 0 && !manual ? (
          // 多选：每个选项一个勾选框（「按网卡勾地址」这种）
          <span className={`grid flex-1 gap-x-4 ${options.length > 6 ? "grid-cols-2" : ""}`} data-multi={param.key}>
            {options.map((o) => {
              const picked = value.split(/\s+/).filter(Boolean);
              return (
                <Checkbox
                  key={o.value}
                  label={o.missing?.length ? `${o.label}（${o.missing.join("、")} 上没有）` : o.label}
                  disabled={!!o.missing?.length}
                  checked={picked.includes(o.value)}
                  onChange={(on) => onChange(options.map((x) => x.value).filter((x) => (x === o.value ? on : picked.includes(x))).join(" "))}
                />
              );
            })}
          </span>
        ) : manual || options.length === 0 ? (
          <TextInput aria-label={param.label} value={value} placeholder={param.type === "multi" ? "几个值用空格隔开" : undefined} onChange={(e) => onChange(e.target.value)} />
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

/** 这条命令现在能不能做：清单里写了 onlyWhen（如「发布网站文件」只给静态网站），不是那几个值时返回原因（空 = 能做） */
function blockedReason(pack: DeployPack, d: Deployment, cmd: DeployCommand): string | null {
  for (const [key, allowed] of Object.entries(cmd.onlyWhen ?? {})) {
    const cur = shownValue(pack, d, key);
    if (allowed.includes(cur)) continue;
    if (cmd.onlyWhenHint) return cmd.onlyWhenHint;
    const p = pack.params.find((x) => x.key === key);
    const name = (v: string) => {
      const i = p?.type === "enum" ? p.options.indexOf(v) : -1;
      return (i >= 0 && p?.optionLabels?.[i]) || v;
    };
    const want = allowed.map((v) => `「${name(v)}」`).join("或");
    return `「${p?.label ?? key}」${cur ? `现在是「${name(cur)}」` : "还没有填"}，这条命令只在${want}时能用`;
  }
  return null;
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
      confirmDiscard
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <span data-tip title={unmet ? `${needsText(pack, command)}，填了才能执行` : undefined}>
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
        {command.hint && <Hint text={command.hint} className="mb-3 [&_span]:text-[12px]" />}
        {error && <FormError>{error}</FormError>}
        {command.params.filter((p) => Object.entries(p.showWhen ?? {}).every(([k, allowed]) => allowed.includes(k in values ? values[k] : (shared[k] ?? shownValue(pack, d, k))))).map((p) => (
          <Field key={p.key} label={p.label} group={p.type === "multi"} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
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
          <Field key={p.key} label={command.needs?.includes(p.key) ? `${p.label} *` : p.label} group={p.type === "multi"} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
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

/** 这一步其实没做事（这次的参数用不到、没有这种角色的节点、可选的文件没选）：引擎报的是「成了、没有节点」 */
const stepSkipped = (s: RunStep) => s.ok === true && s.nodes.length === 0;

function StepIcon({ step }: { step: RunStep }) {
  if (step.ok === null) return <Loader2 size={13} className="shrink-0 animate-spin text-accent" aria-label="进行中" />;
  // 没做事的步骤不打绿勾：十几步里夹着一半「用不到」的，都是绿勾的话看着像证书真传了、VIP 真配了
  if (stepSkipped(step)) return <Minus size={13} className="shrink-0 text-muted" aria-label="没有做（这次用不到）" />;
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
  // 输出的三种筛法：只看某台、只看报错（标准错误）、包含某些字。换一次执行就都清掉（这个组件按执行 ID 重新挂载）
  const [only, setOnly] = useState("");
  const [errOnly, setErrOnly] = useState(false);
  const [find, setFind] = useState("");
  const needle = find.trim().toLowerCase();
  const lines = useMemo(
    () => (only || errOnly || needle ? run.lines.filter((l) => (!only || l.node === only) && (!errOnly || l.stream === "err") && (!needle || l.text.toLowerCase().includes(needle))) : run.lines),
    [run.lines, only, errOnly, needle],
  );
  const stepLabels = useMemo(() => new Map(run.steps.map((st) => [st.id, st.label])), [run.steps]);
  const [copied, setCopied] = useState(false);
  const copyShown = () => {
    void copyText(lines.map((l) => `[${nameOf(l.node)}] ${l.text}`).join("\n") + "\n");
    setCopied(true);
    window.setTimeout(() => setCopied(false), 2000);
  };

  // 停在底部时跟着新输出往下滚；用户往上翻了就不打扰
  const box = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  useEffect(() => {
    const el = box.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  }, [lines.length, only, errOnly, needle]);
  // 点左边某一步的名字：输出跳到这一步开始的地方
  const jump = (stepId: string) => {
    const el = box.current?.querySelector(`[data-log-step="${CSS.escape(stepId)}"]`);
    if (!el) return;
    pinned.current = false;
    el.scrollIntoView({ block: "start" });
  };

  // 已用时间：执行中每秒走一下（传几个 GB 的文件、滚动重启要好几分钟，原来只有一句不动的「执行中…」）
  const live = run.status === "running";
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!live) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [live]);
  const spent = took(run.startedAt, run.endedAt ?? (live ? Math.max(now, run.startedAt) : null));
  const summary = live
    ? run.cancelling
      ? "正在取消…"
      : "执行中…"
    : run.status === "ok"
      ? `已完成（${spent}）`
      : run.status === "cancelled"
        ? "已取消（已经做完的步骤不会撤销）"
        : run.status === "interrupted"
          ? "中断：执行到一半 Qimen 退出了，结果未知"
          : "失败";

  // 左边的步骤列表跟着走：正在做的（或者失败的）那一步滚进视野。用户自己翻过就不再替他滚
  const stepsBox = useRef<HTMLDivElement>(null);
  const stepsTouched = useRef(false);
  const focusStep = run.steps.find((st) => st.ok === false)?.id ?? [...run.steps].reverse().find((st) => st.ok === null)?.id ?? null;
  useEffect(() => {
    if (!focusStep || stepsTouched.current) return;
    stepsBox.current?.querySelector(`[data-step="${CSS.escape(focusStep)}"]`)?.scrollIntoView({ block: "nearest" });
  }, [focusStep]);

  // 失败的节点：把它在这一步最后几行报错直接摆在下面。
  // 「脚本 remote/agent.sh 失败（退出码 1）」只说了没成，为什么没成是脚本自己打出来的那一行，原来得去右边的流水里翻
  const tails = useMemo(() => {
    const out = new Map<string, string[]>();
    for (const st of run.steps) {
      for (const id of st.nodes) {
        if (st.states[id]?.state !== "failed") continue;
        const mine = run.lines.filter((l) => l.step === st.id && l.node === id);
        const err = mine.filter((l) => l.stream === "err");
        // 报错一般打在标准错误里；一行都没有的话给最后两行输出，总比什么都没有强
        const last = (err.length > 0 ? err.slice(-3) : mine.slice(-2)).map((l) => l.text);
        if (last.length > 0) out.set(`${st.id}\n${id}`, last);
      }
    }
    return out;
  }, [run.steps, run.lines]);

  return (
    <div className="flex h-full" data-deploy-run={run.status}>
      <div className="flex w-[340px] shrink-0 flex-col border-r border-line">
        <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-3">
          <span className="truncate font-medium" title={run.label}>
            {run.label}
          </span>
          <span className={`shrink-0 ${run.status === "failed" ? "text-danger" : run.status === "ok" ? "text-green-600" : "text-muted"}`} role="status">
            {summary}
          </span>
          {/* 做成了的，用时已经写在「已完成（…）」里 */}
          {spent && run.status !== "ok" && (
            <span className="shrink-0 text-[11px] text-muted" data-run-elapsed>
              {live ? `已用 ${spent}` : `用了 ${spent}`}
            </span>
          )}
          {live && (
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
          <div className="selectable shrink-0 border-b border-line bg-red-500/10 px-3 py-1.5 whitespace-pre-wrap text-danger" role="alert" data-run-error>
            {run.error}
          </div>
        )}
        <div
          ref={stepsBox}
          className="min-h-0 flex-1 overflow-auto p-2"
          data-run-steps
          onWheel={() => {
            stepsTouched.current = true;
          }}
          onTouchMove={() => {
            stepsTouched.current = true;
          }}
        >
          {run.steps.map((s) => {
            const skipped = stepSkipped(s);
            const hasOutput = run.lines.some((l) => l.step === s.id);
            return (
              <div key={s.id} className={skipped ? "mb-1" : "mb-2"} data-step={s.id} data-step-ok={s.ok === null ? "running" : String(s.ok)} data-step-skipped={skipped ? "" : undefined}>
                <div className="flex items-center gap-1.5">
                  <StepIcon step={s} />
                  {hasOutput ? (
                    // 不做成 button：命令按钮和步骤常常同名（「状态」），按名字找按钮时会分不清
                    <span
                      role="link"
                      tabIndex={0}
                      className={`cursor-pointer hover:underline ${s.ok === false ? "text-danger" : ""}`}
                      title="跳到这一步的输出"
                      onClick={() => jump(s.id)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") jump(s.id);
                      }}
                    >
                      {s.label}
                    </span>
                  ) : (
                    <span className={s.ok === false ? "text-danger" : skipped ? "text-muted" : ""}>{s.label}</span>
                  )}
                  {s.nodes.length === 0 && s.ok !== null && <span className="min-w-0 truncate text-[11px] text-muted" title={s.message ?? undefined}>{s.message ?? "没有需要做的节点"}</span>}
                </div>
                {s.nodes.length > 0 && (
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
                )}
                {s.nodes.map((id) => {
                  const st = s.states[id];
                  const why = st?.state === "failed" ? st.message : st?.state === "running" && st.health && st.health.state !== "healthy" ? `${st.health.state === "unhealthy" ? "还不健康" : "查不出来"}：${st.health.reason}` : null;
                  const last = st?.state === "failed" ? tails.get(`${s.id}\n${id}`) : undefined;
                  return why || last ? (
                    <Fragment key={id}>
                      {why && (
                        <div className={`selectable mt-0.5 ml-5 text-[11px] ${st?.state === "failed" ? "text-danger" : "text-muted"}`}>
                          {nameOf(id)}：{why}
                        </div>
                      )}
                      {last && (
                        <div className="selectable mt-0.5 ml-5 rounded bg-red-500/5 px-1.5 py-1 font-mono text-[11px] leading-[16px] break-all whitespace-pre-wrap text-danger" data-node-stderr={nameOf(id)}>
                          {last.join("\n")}
                        </div>
                      )}
                    </Fragment>
                  ) : null;
                })}
              </div>
            );
          })}
        </div>
      </div>

      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-3 text-muted">
          <span className="shrink-0">输出</span>
          <span className="w-36 shrink">
            <Select value={only} onChange={setOnly} options={[{ value: "", label: "全部服务器" }, ...nodeIds.map((id) => ({ value: id, label: nameOf(id) }))]} />
          </span>
          <input
            aria-label="筛选输出"
            placeholder="筛选：包含这些字"
            spellCheck={false}
            className="h-6 w-32 min-w-0 shrink rounded border border-line bg-bg px-1.5 text-[11px] text-fg outline-none focus:border-accent"
            value={find}
            onChange={(e) => setFind(e.target.value)}
          />
          <label className="flex shrink-0 items-center gap-1 text-[11px]">
            <input type="checkbox" checked={errOnly} onChange={(e) => setErrOnly(e.target.checked)} />
            只看报错
          </label>
          <span className="ml-auto flex shrink-0 items-center gap-1.5 text-[11px]">
            <span data-log-count>
              {lines.length} 行{lines.length !== run.lines.length && `（共 ${run.lines.length} 行）`}
              {run.dropped > 0 && `（更早的 ${run.dropped} 行已省略）`}
              {past?.capped && "（输出太多，后面的当时没有记）"}
            </span>
            <button className="rounded p-1 hover:bg-hover disabled:opacity-40" title={copied ? "已复制" : "复制现在显示的这些输出"} aria-label="复制输出" disabled={lines.length === 0} onClick={copyShown}>
              {copied ? <Check size={12} className="text-green-600" /> : <Copy size={12} />}
            </button>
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
          {lines.length === 0 && <div className="text-muted">{run.lines.length > 0 ? "没有符合筛选条件的输出" : live ? "还没有输出" : "没有输出"}</div>}
          {lines.map((l, i) => (
            <Fragment key={l.seq}>
              {/* 换了一步就插一行步骤名：十几步的输出连在一起时，看得出哪一段是哪一步的 */}
              {(i === 0 || lines[i - 1].step !== l.step) && (
                <div className={`${i === 0 ? "" : "mt-2"} text-muted select-none`} data-log-step={l.step}>
                  ── {stepLabels.get(l.step) ?? l.step} ──
                </div>
              )}
              <div className={`break-all whitespace-pre-wrap ${l.stream === "err" ? "text-danger" : ""}`}>
                <span className="text-muted">[{nameOf(l.node)}] </span>
                {l.text}
              </div>
            </Fragment>
          ))}
        </div>
      </div>
    </div>
  );
}
