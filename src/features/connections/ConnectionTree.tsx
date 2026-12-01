import * as ContextMenu from "@radix-ui/react-context-menu";
import { ChevronDown, ChevronRight, Folder, FolderOpen, FolderPlus, Import, Plus, Search } from "lucide-react";
import { forwardRef, useMemo, useState, type ReactNode } from "react";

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

const DRAG_MIME = "application/x-qimen-conn";

const menuCls = "min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

function MenuItem({ children, onSelect, danger }: { children: ReactNode; onSelect: () => void; danger?: boolean }) {
  return (
    <ContextMenu.Item className={`${itemCls} ${danger ? "text-danger" : ""}`} onSelect={onSelect}>
      {children}
    </ContextMenu.Item>
  );
}

const QUICK_KINDS: ConnectionKind[] = ["ssh", "redis", "mysql", "postgres", "sql_server", "oracle", "dameng", "kingbase"];

export function ConnectionTree({ searchRef }: { searchRef: React.RefObject<HTMLInputElement | null> }) {
  const { groups, connections, loaded, error, moveConnection } = useConnections();
  const openTab = useTabs((s) => s.open);
  const [query, setQuery] = useState("");
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [dropTarget, setDropTarget] = useState<string | null>(null);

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
    setCollapsed((s) => {
      const n = new Set(s);
      if (n.has(id)) n.delete(id);
      else n.add(id);
      return n;
    });

  const newConn = (kind: ConnectionKind, groupId: string | null) =>
    setDialog({ type: "conn", target: { editing: null, kind, groupId } });

  const onDrop = (e: React.DragEvent, groupId: string | null) => {
    e.preventDefault();
    e.stopPropagation();
    setDropTarget(null);
    const id = e.dataTransfer.getData(DRAG_MIME);
    const conn = connections.find((c) => c.id === id);
    if (conn && conn.groupId !== groupId) moveConnection(id, groupId).catch(() => {});
  };

  const dropProps = (key: string, groupId: string | null) => ({
    onDragOver: (e: React.DragEvent) => {
      if (!e.dataTransfer.types.includes(DRAG_MIME)) return;
      e.preventDefault();
      e.stopPropagation();
      setDropTarget(key);
    },
    onDragLeave: () => setDropTarget((t) => (t === key ? null : t)),
    onDrop: (e: React.DragEvent) => onDrop(e, groupId),
  });

  const renderConn = (c: Connection, depth: number) => (
    <ContextMenu.Root key={c.id}>
      <ContextMenu.Trigger asChild>
        <Row
          depth={depth}
          selected={selected === c.id}
          draggable
          onDragStart={(e) => {
            e.dataTransfer.setData(DRAG_MIME, c.id);
            e.dataTransfer.effectAllowed = "move";
          }}
          onClick={() => setSelected(c.id)}
          onDoubleClick={() => openTab(c.id)}
          onKeyDown={(e) => e.key === "Enter" && openTab(c.id)}
          title={`${KINDS[c.kind].label}  ${c.username ? c.username + "@" : ""}${c.host}${c.port ? ":" + c.port : ""}`}
        >
          <span className={`absolute top-1 bottom-1 left-0 w-[3px] rounded-r ${ENV_CLASS[c.env]}`} />
          <span className="w-3.5" />
          <KindIcon kind={c.kind} />
          <span className="truncate">{c.name}</span>
          {c.env !== "local" && (
            <span className={`ml-auto shrink-0 rounded px-1 text-[10px] text-white ${ENV_CLASS[c.env]}`}>{ENV_LABEL[c.env]}</span>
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
    const open = q !== "" || !collapsed.has(g.id);
    const childGroups = visibleGroups.filter((x) => x.parentId === g.id);
    const childConns = visibleConns.filter((c) => c.groupId === g.id);
    return (
      <div key={g.id} {...dropProps(g.id, g.id)}>
        <ContextMenu.Root>
          <ContextMenu.Trigger asChild>
            <Row depth={depth} selected={selected === g.id} highlight={dropTarget === g.id} onClick={() => {
                setSelected(g.id);
                toggle(g.id);
              }}>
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
              <MenuItem onSelect={() => setDialog({ type: "deleteGroup", group: g })} danger>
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
            {...dropProps("root", null)}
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

      <TreeDialogs dialog={dialog} onClose={() => setDialog(null)} />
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
              其中的连接和子分组会移到上一级，不会被删除。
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

const Row = forwardRef<HTMLDivElement, RowProps>(function Row({ depth, selected, highlight, className, children, ...rest }, ref) {
  return (
    <div
      ref={ref}
      role="treeitem"
      tabIndex={0}
      className={`relative flex h-[26px] items-center gap-1.5 pr-2 text-[13px] outline-none ${
        selected ? "bg-selected" : highlight ? "bg-selected/60" : "hover:bg-hover"
      } focus-visible:ring-1 focus-visible:ring-accent ${className ?? ""}`}
      style={{ paddingLeft: 8 + depth * 14 }}
      {...rest}
    >
      {children}
    </div>
  );
});
