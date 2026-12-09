import * as ContextMenu from "@radix-ui/react-context-menu";
import { ChevronDown, ChevronRight, ChevronsDownUp, ChevronsUpDown, Folder, FolderOpen, FolderPlus, Import, Plus, Search } from "lucide-react";
import { forwardRef, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { ConfirmDialog, KindIcon, PromptDialog } from "../../components/ui";
import type { Connection, ConnectionKind, Group } from "../../lib/ipc";
import { ENV_CLASS, ENV_LABEL, KINDS } from "../../lib/kinds";
import { useConnections } from "../../stores/connections";
import { useTabs } from "../../stores/tabs";
import { QuickConnectBar } from "../ssh/QuickConnectBar";
import { ConnectionDialog, type ConnectionDialogTarget } from "./ConnectionDialog";
import { ImportDialog } from "./ImportDialog";

type Dialog =
  | { type: "conn"; target: ConnectionDialogTarget }
  | { type: "newGroup"; parentId: string | null }
  | { type: "renameGroup"; group: Group }
  | { type: "deleteGroup"; group: Group }
  | { type: "deleteConn"; conn: Connection }
  | { type: "import" };

const menuCls = "min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

function MenuItem({ children, onSelect, danger, disabled, title }: { children: ReactNode; onSelect: () => void; danger?: boolean; disabled?: boolean; title?: string }) {
  return (
    <ContextMenu.Item className={`${itemCls} ${danger ? "text-danger" : ""} ${disabled ? "opacity-40 data-[disabled]:pointer-events-none" : ""}`} disabled={disabled} title={title} onSelect={onSelect}>
      {children}
    </ContextMenu.Item>
  );
}

const QUICK_KINDS: ConnectionKind[] = ["ssh", "redis", "mysql", "postgres", "sql_server", "oracle", "dameng", "kingbase"];

export function ConnectionTree({ searchRef }: { searchRef: React.RefObject<HTMLInputElement | null> }) {
  const { groups, connections, loaded, error, moveConnection, moveGroup } = useConnections();
  const openTab = useTabs((s) => s.open);
  const [query, setQuery] = useState("");
  /** 展开的分组 ID；默认全部收起 */
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const [drag, setDrag] = useState<{ kind: "conn" | "group"; id: string; label: string; x: number; y: number } | null>(null);
  /** 拖拽的落点：undefined = 不是有效目标，null = 根层级，字符串 = 分组 ID */
  const dropRef = useRef<string | null | undefined>(undefined);
  const suppressClick = useRef(false);
  const expandTimer = useRef<number | null>(null);

  const q = query.trim().toLowerCase();
  const visibleConns = useMemo(
    () =>
      q
        ? connections.filter((c) =>
            [c.name, c.host, c.username, KINDS[c.kind].label].some((s) => s.toLowerCase().includes(q)),
          )
        : connections,
    [connections, q],
  );

  /** 搜索时只显示包含匹配连接的分组（含祖先），并全部展开 */
  const visibleGroups = useMemo(() => {
    if (!q) return groups;
    const byId = new Map(groups.map((g) => [g.id, g]));
    const keep = new Set<string>();
    for (const c of visibleConns) {
      let gid = c.groupId;
      while (gid && !keep.has(gid)) {
        keep.add(gid);
        gid = byId.get(gid)?.parentId ?? null;
      }
    }
    for (const g of groups) if (g.name.toLowerCase().includes(q)) keep.add(g.id);
    return groups.filter((g) => keep.has(g.id));
  }, [groups, visibleConns, q]);

  const toggle = (id: string) =>
    setExpanded((s) => {
      const n = new Set(s);
      if (n.has(id)) n.delete(id);
      else n.add(id);
      return n;
    });
  /** 展开某个分组及它的所有祖先（新建 / 移入 / 导入后让用户看得到） */
  const expandChain = (groupId: string | null, all: Group[] = groups) => {
    if (!groupId) return;
    const byId = new Map(all.map((g) => [g.id, g]));
    setExpanded((s) => {
      const n = new Set(s);
      let cur: string | null = groupId;
      while (cur && !n.has(cur)) {
        n.add(cur);
        cur = byId.get(cur)?.parentId ?? null;
      }
      return n;
    });
  };
  const expandAll = () => setExpanded(new Set(groups.map((g) => g.id)));
  const collapseAll = () => setExpanded(new Set());

  // 对话框（新建 / 编辑 / 导入）打开时记下快照，关闭后对比出新增的连接 / 分组，展开它们的分组链。
  // 注意只在「从没有对话框 → 打开对话框」这一刻取快照：保存时 store 会先刷新、对话框后关闭，
  // 若在关闭前的每次渲染都刷新快照，新连接就被当成旧的、不会展开。
  const snapshot = useRef<{ conns: Set<string>; groups: Set<string> } | null>(null);
  const prevDialog = useRef<typeof dialog>(null);
  useEffect(() => {
    if (prevDialog.current === null && dialog !== null) {
      snapshot.current = { conns: new Set(connections.map((c) => c.id)), groups: new Set(groups.map((g) => g.id)) };
    }
    prevDialog.current = dialog;
  }, [dialog, connections, groups]);
  const closeDialog = () => {
    const snap = snapshot.current;
    setDialog(null);
    if (!snap) return;
    // 对话框的提交函数是异步的，拿到的 onClose 可能是保存前那次渲染的闭包；
    // 所以这里直接读 store 的最新数据，而不是用渲染时捕获的 connections / groups
    const latest = useConnections.getState();
    for (const c of latest.connections) if (!snap.conns.has(c.id)) expandChain(c.groupId, latest.groups);
    for (const g of latest.groups) if (!snap.groups.has(g.id)) expandChain(g.parentId, latest.groups);
  };

  const newConn = (kind: ConnectionKind, groupId: string | null) =>
    setDialog({ type: "conn", target: { editing: null, kind, groupId } });

  /** 拖拽结束后紧跟着的 click / dblclick 要忽略，避免误打开连接 */
  const blocked = () => suppressClick.current;

  /**
   * 用指针事件实现拖拽，而不是 HTML5 拖放：Tauri 的 WKWebView 里 HTML5 拖放不可靠。
   * 连接和分组都能拖：落到分组行上进入该分组，落到空白处移到根层级。
   */
  const beginDrag = (e: React.PointerEvent, kind: "conn" | "group", id: string, label: string) => {
    if (e.button !== 0) return;
    const sx = e.clientX;
    const sy = e.clientY;
    let active = false;
    dropRef.current = undefined;
    const move = (ev: PointerEvent) => {
      if (!active) {
        if (Math.hypot(ev.clientX - sx, ev.clientY - sy) < 4) return;
        active = true;
        document.body.style.cursor = "grabbing";
      }
      setDrag({ kind, id, label, x: ev.clientX, y: ev.clientY });
      const el = (document.elementFromPoint(ev.clientX, ev.clientY) as HTMLElement | null)?.closest<HTMLElement>("[data-drop]");
      const key = el?.dataset.drop;
      const next = key === undefined ? undefined : key === "root" ? null : key;
      if (next === dropRef.current) return;
      dropRef.current = next;
      setDropTarget(key === undefined ? null : key);
      if (expandTimer.current) window.clearTimeout(expandTimer.current);
      // 悬停在折叠的分组上 0.5 秒自动展开，方便拖进它的子分组
      if (next && !expanded.has(next)) expandTimer.current = window.setTimeout(() => toggle(next), 500);
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      if (expandTimer.current) {
        window.clearTimeout(expandTimer.current);
        expandTimer.current = null;
      }
      document.body.style.cursor = "";
      setDrag(null);
      setDropTarget(null);
      if (!active) return;
      // 浏览器在 pointerup 之后同步派发 click（同一轮事件处理），下一轮再恢复
      suppressClick.current = true;
      window.setTimeout(() => (suppressClick.current = false), 0);
      const target = dropRef.current;
      dropRef.current = undefined;
      if (target === undefined) return; // 拖到空白处，不做任何移动
      if (kind === "conn") {
        const c = connections.find((x) => x.id === id);
        if (c && c.groupId !== target) moveConnection(id, target).catch(() => {});
      } else {
        const g = groups.find((x) => x.id === id);
        // 拖到自己身上或自己当前父分组上都不处理；成环由后端拦截
        if (g && target !== id && g.parentId !== target) moveGroup(id, target).catch(() => {});
      }
      // 放进去的分组展开，让用户看到移动结果
      expandChain(target);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };

  const renderConn = (c: Connection, depth: number) => (
    <ContextMenu.Root key={c.id}>
      <ContextMenu.Trigger asChild>
        <Row
          depth={depth}
          selected={selected === c.id}
          onPointerDown={(e) => beginDrag(e, "conn", c.id, c.name)}
          onClick={() => !blocked() && setSelected(c.id)}
          onDoubleClick={() => !blocked() && openTab(c.id)}
          onKeyDown={(e) => e.key === "Enter" && openTab(c.id)}
          title={`${KINDS[c.kind].label}  ${c.username ? c.username + "@" : ""}${c.host}${c.port ? ":" + c.port : ""}`}
        >
          <span className={`absolute top-1 bottom-1 left-0 w-[3px] rounded-r ${ENV_CLASS[c.env]}`} />
          {/* 占住文件夹那个小箭头的位置。必须 shrink-0：名字长的时候它会被挤窄，同一个文件夹里的图标就对不齐了 */}
          <span className="w-3.5 shrink-0" />
          <KindIcon kind={c.kind} />
          <span className="truncate">{c.name}</span>
          {c.env === "prod" && (
            <span className={`ml-auto shrink-0 rounded px-1 text-[10px] text-white ${ENV_CLASS[c.env]}`} title="生产环境：危险操作需二次确认">
              {ENV_LABEL[c.env]}
            </span>
          )}
        </Row>
      </ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content className={menuCls}>
          <MenuItem onSelect={() => openTab(c.id)}>打开</MenuItem>
          <ContextMenu.Separator className="my-1 h-px bg-line" />
          <MenuItem onSelect={() => setDialog({ type: "conn", target: { editing: c, kind: c.kind, groupId: c.groupId } })}>
            编辑…
          </MenuItem>
          <MenuItem onSelect={() => setDialog({ type: "deleteConn", conn: c })} danger>
            删除
          </MenuItem>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );

  const renderGroup = (g: Group, depth: number): ReactNode => {
    const open = q !== "" || expanded.has(g.id);
    const childGroups = visibleGroups.filter((x) => x.parentId === g.id);
    const childConns = visibleConns.filter((c) => c.groupId === g.id);
    return (
      <div key={g.id} data-drop={g.id}>
        <ContextMenu.Root>
          <ContextMenu.Trigger asChild>
            <Row
              depth={depth}
              selected={selected === g.id}
              highlight={dropTarget === g.id}
              onPointerDown={(e) => beginDrag(e, "group", g.id, g.name)}
              onClick={() => {
                if (blocked()) return;
                setSelected(g.id);
                toggle(g.id);
              }}
            >
              {open ? <ChevronDown size={14} className="shrink-0 text-muted" /> : <ChevronRight size={14} className="shrink-0 text-muted" />}
              {open ? <FolderOpen size={15} className="shrink-0 text-muted" /> : <Folder size={15} className="shrink-0 text-muted" />}
              <span className="truncate">{g.name}</span>
              <span className="ml-auto text-[11px] text-muted">{countIn(g.id, groups, connections)}</span>
            </Row>
          </ContextMenu.Trigger>
          <ContextMenu.Portal>
            <ContextMenu.Content className={menuCls}>
              <ContextMenu.Sub>
                <ContextMenu.SubTrigger className={itemCls}>新建连接</ContextMenu.SubTrigger>
                <ContextMenu.Portal>
                  <ContextMenu.SubContent className={menuCls}>
                    {QUICK_KINDS.map((k) => (
                      <MenuItem key={k} onSelect={() => newConn(k, g.id)}>
                        <KindIcon kind={k} size={14} />
                        <span className="ml-2">{KINDS[k].label}</span>
                      </MenuItem>
                    ))}
                    <MenuItem onSelect={() => newConn("ssh", g.id)}>其他类型…</MenuItem>
                  </ContextMenu.SubContent>
                </ContextMenu.Portal>
              </ContextMenu.Sub>
              <MenuItem onSelect={() => setDialog({ type: "newGroup", parentId: g.id })}>新建子分组…</MenuItem>
              <ContextMenu.Separator className="my-1 h-px bg-line" />
              <MenuItem onSelect={() => setDialog({ type: "renameGroup", group: g })}>重命名…</MenuItem>
              <MenuItem
                danger
                disabled={countIn(g.id, groups, connections) > 0}
                title={countIn(g.id, groups, connections) > 0 ? `里面还有 ${countIn(g.id, groups, connections)} 个连接（包括子分组里的），先把它们移走或删掉` : undefined}
                onSelect={() => setDialog({ type: "deleteGroup", group: g })}
              >
                删除分组
              </MenuItem>
            </ContextMenu.Content>
          </ContextMenu.Portal>
        </ContextMenu.Root>
        {open && (
          <>
            {childGroups.map((cg) => renderGroup(cg, depth + 1))}
            {childConns.map((c) => renderConn(c, depth + 1))}
          </>
        )}
      </div>
    );
  };

  const rootGroups = visibleGroups.filter((g) => g.parentId === null);
  const rootConns = visibleConns.filter((c) => c.groupId === null);
  const empty = loaded && connections.length === 0 && groups.length === 0;

  return (
    <div className="flex h-full flex-col bg-panel">
      <QuickConnectBar />
      <div className="flex items-center gap-1 border-b border-line px-2 py-1.5">
        <div className="relative flex-1">
          <Search size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
          <input
            ref={searchRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => e.key === "Escape" && setQuery("")}
            placeholder="搜索连接"
            spellCheck={false}
            className="h-6 w-full rounded border border-line bg-bg pr-2 pl-7 text-[12px] outline-none focus:border-accent"
          />
        </div>
        <button className="rounded p-1 text-muted hover:bg-hover" title="展开全部分组" aria-label="展开全部分组" onClick={expandAll}>
          <ChevronsUpDown size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="收起全部分组" aria-label="收起全部分组" onClick={collapseAll}>
          <ChevronsDownUp size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="新建连接" onClick={() => newConn("ssh", null)}>
          <Plus size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="新建分组" onClick={() => setDialog({ type: "newGroup", parentId: null })}>
          <FolderPlus size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="导入会话与数据库连接（ssh config / Xshell / MobaXterm / Navicat / DBeaver / DataGrip）" onClick={() => setDialog({ type: "import" })}>
          <Import size={15} />
        </button>
      </div>

      <ContextMenu.Root>
        <ContextMenu.Trigger asChild>
          <div
            className={`min-h-0 flex-1 overflow-y-auto py-1 ${dropTarget === "root" ? "bg-selected/40" : ""}`}
            role="tree"
            data-drop="root"
          >
            {error && <div className="px-3 py-2 text-[12px] text-danger">{error}</div>}
            {empty && (
              <div className="px-4 py-8 text-center text-[12px] leading-6 text-muted">
                还没有连接
                <br />
                点上方 <Plus size={12} className="inline" /> 新建，或右键空白处
              </div>
            )}
            {q && visibleConns.length === 0 && <div className="px-3 py-2 text-[12px] text-muted">没有匹配的连接</div>}
            {rootGroups.map((g) => renderGroup(g, 0))}
            {rootConns.map((c) => renderConn(c, 0))}
          </div>
        </ContextMenu.Trigger>
        <ContextMenu.Portal>
          <ContextMenu.Content className={menuCls}>
            <MenuItem onSelect={() => newConn("ssh", null)}>新建连接…</MenuItem>
            <MenuItem onSelect={() => setDialog({ type: "newGroup", parentId: null })}>新建分组…</MenuItem>
            <ContextMenu.Separator className="my-1 h-px bg-line" />
            <MenuItem onSelect={() => setDialog({ type: "import" })}>导入连接…</MenuItem>
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>

      <TreeDialogs dialog={dialog} onClose={closeDialog} />
      {drag && (
        <div
          className="pointer-events-none fixed z-50 max-w-56 truncate rounded border border-accent bg-bg px-2 py-1 text-[12px] shadow-lg"
          style={{ left: drag.x + 12, top: drag.y + 8 }}
        >
          {drag.kind === "group" ? "📁 " : ""}
          {drag.label}
        </div>
      )}
    </div>
  );
}

function countIn(groupId: string, groups: Group[], conns: Connection[]): number {
  const ids = new Set([groupId]);
  let grew = true;
  while (grew) {
    grew = false;
    for (const g of groups)
      if (g.parentId && ids.has(g.parentId) && !ids.has(g.id)) {
        ids.add(g.id);
        grew = true;
      }
  }
  return conns.filter((c) => c.groupId && ids.has(c.groupId)).length;
}

function TreeDialogs({ dialog, onClose }: { dialog: Dialog | null; onClose: () => void }) {
  const { createGroup, renameGroup, deleteGroup, deleteConnection } = useConnections();
  const closeByConn = useTabs((s) => s.closeByConn);
  if (!dialog) return null;
  switch (dialog.type) {
    case "conn":
      return <ConnectionDialog target={dialog.target} onClose={onClose} />;
    case "import":
      return <ImportDialog onClose={onClose} />;
    case "newGroup":
      return <PromptDialog open title="新建分组" label="分组名称" onClose={onClose} onSubmit={(n) => createGroup(n, dialog.parentId)} />;
    case "renameGroup":
      return (
        <PromptDialog
          open
          title="重命名分组"
          label="分组名称"
          initial={dialog.group.name}
          onClose={onClose}
          onSubmit={(n) => renameGroup(dialog.group.id, n)}
        />
      );
    case "deleteGroup":
      return (
        <ConfirmDialog
          open
          title="删除分组"
          message={
            <>
              确定删除分组「{dialog.group.name}」吗？
              <br />
              它的子分组会移到上一级。分组里还有连接时不能删。
            </>
          }
          onClose={onClose}
          onConfirm={() => deleteGroup(dialog.group.id)}
        />
      );
    case "deleteConn":
      return (
        <ConfirmDialog
          open
          title="删除连接"
          message={
            <>
              确定删除连接「{dialog.conn.name}」吗？
              <br />
              已保存的密码会一并删除；以它作为隧道的连接将改为直连。此操作不可撤销。
            </>
          }
          onClose={onClose}
          onConfirm={async () => {
            await deleteConnection(dialog.conn.id);
            closeByConn(dialog.conn.id);
          }}
        />
      );
  }
}

type RowProps = React.HTMLAttributes<HTMLDivElement> & {
  depth: number;
  selected?: boolean;
  highlight?: boolean;
  draggable?: boolean;
};

const Row = forwardRef<HTMLDivElement, RowProps>(function Row({ depth, selected, highlight, className, style, children, ...rest }, ref) {
  return (
    <div
      ref={ref}
      role="treeitem"
      tabIndex={0}
      className={`relative flex h-[26px] cursor-default items-center gap-1.5 pr-2 text-[13px] outline-none select-none ${
        selected ? "bg-selected" : highlight ? "bg-selected/60" : "hover:bg-hover"
      } focus-visible:ring-1 focus-visible:ring-accent ${className ?? ""}`}
      {...rest}
      style={{ paddingLeft: 8 + depth * 14, ...style }}
    >
      {children}
    </div>
  );
});
