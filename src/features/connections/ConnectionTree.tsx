import * as ContextMenu from "@radix-ui/react-context-menu";
import { ChevronDown, ChevronRight, ChevronsDownUp, ChevronsUpDown, Folder, FolderOpen, FolderPlus, Import, Plus, Search, X } from "lucide-react";
import { forwardRef, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { ConfirmDialog, KindIcon, PromptDialog } from "../../components/ui";
import { dbApi, errorMessage, type Connection, type ConnectionKind, type Group } from "../../lib/ipc";
import { ENV_CLASS, ENV_LABEL, KINDS } from "../../lib/kinds";
import { useConnections } from "../../stores/connections";
import { useDeploy } from "../../stores/deploy";
import { useTabs } from "../../stores/tabs";
import { toastError, toastSuccess, UNDO_TTL } from "../../stores/toast";
import { copyText } from "../deploy/ConnInfo";
import { QuickConnectBar } from "../ssh/QuickConnectBar";
import { ConnectionDialog, groupOptions, lastNewKind, type ConnectionDialogTarget } from "./ConnectionDialog";
import { ExportDialog } from "../settings/BackupSection";
import { ImportDialog } from "./ImportDialog";

type Dialog =
  | { type: "conn"; target: ConnectionDialogTarget }
  | { type: "newGroup"; parentId: string | null }
  | { type: "renameGroup"; group: Group }
  | { type: "deleteGroup"; group: Group }
  | { type: "deleteConn"; conn: Connection }
  | { type: "import" }
  | { type: "exportGroup"; group: Group; hasChildren: boolean };

const menuCls = "min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

/** reason：灰掉的原因，直接写在这一项后面（灰掉的菜单项收不到鼠标，悬停说明出不来） */
function MenuItem({ children, onSelect, danger, disabled, reason }: { children: ReactNode; onSelect: () => void; danger?: boolean; disabled?: boolean; reason?: string }) {
  return (
    <ContextMenu.Item className={`${itemCls} ${danger ? "text-danger" : ""} ${disabled ? "data-[disabled]:pointer-events-none" : ""}`} disabled={disabled} onSelect={onSelect}>
      <span className={`flex items-center ${disabled ? "opacity-40" : ""}`}>{children}</span>
      {disabled && reason && <span className="ml-2 text-[11px] text-muted">{reason}</span>}
    </ContextMenu.Item>
  );
}

/** 子菜单的那一项：右边带个小箭头（原来和普通的项长得一样，看不出点了会再出一层） */
function SubItem({ children }: { children: ReactNode }) {
  return (
    <ContextMenu.SubTrigger className={`${itemCls} data-[state=open]:bg-accent data-[state=open]:text-white`}>
      {children}
      <ChevronRight size={12} className="ml-auto pl-0.5 opacity-60" />
    </ContextMenu.SubTrigger>
  );
}

const QUICK_KINDS: ConnectionKind[] = ["ssh", "redis", "mysql", "postgres", "sql_server", "oracle", "dameng", "kingbase"];
/** 拖着的时候，指针离列表上 / 下边多近就开始自动滚 */
const DRAG_EDGE = 28;

/** 「复制地址」复制的东西：主机（端口不是默认的就带上）；SQLite 是文件路径，自定义 JDBC 是它的 URL */
function addressOf(c: Connection): string {
  const meta = KINDS[c.kind];
  if (meta.layout === "sqlite") return String(c.options.filePath ?? c.options.database ?? "");
  if (meta.layout === "jdbc") return String(c.options.jdbcUrl ?? "");
  return c.port && c.port !== meta.defaultPort ? `${c.host}:${c.port}` : c.host;
}

export function ConnectionTree({ searchRef }: { searchRef: React.RefObject<HTMLInputElement | null> }) {
  const { groups, connections: allConnections, loaded, error, moveConnection, moveGroup } = useConnections();
  // 部署服务器（绑定在部署项目上的 SSH 连接）只出现在部署页面里，不进连接树
  const connections = useMemo(() => allConnections.filter((c) => c.deployProject == null), [allConnections]);
  const openTab = useTabs((s) => s.open);
  const tabs = useTabs((s) => s.tabs);
  /** 开着标签的连接：树上给个小圆点（原来看不出哪些已经打开了） */
  const openIds = useMemo(() => new Set(tabs.flatMap((t) => Object.values(t.panes).map((p) => p.connId))), [tabs]);
  const treeRef = useRef<HTMLDivElement>(null);
  /** 刚新建的连接：等它那一行画出来之后滚到看得见的地方 */
  const revealRef = useRef<string | null>(null);
  useEffect(() => {
    const id = revealRef.current;
    if (!id) return;
    const row = treeRef.current?.querySelector(`[data-conn="${CSS.escape(id)}"]`);
    if (!row) return;
    revealRef.current = null;
    row.scrollIntoView({ block: "nearest" });
  });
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
  /**
   * 搜索：连接按名称 / 主机 / 用户 / 类型找；分组按名字找——分组名对得上的，它里面的东西（连同子分组里的）整个留下。
   * 留下的连接和分组都带着上级分组，并全部展开。
   * （原来搜分组名只剩一个空文件夹加一句「没有匹配的连接」，分组在第二层时连文件夹都不出来）
   */
  const { visibleConns, visibleGroups } = useMemo(() => {
    if (!q) return { visibleConns: connections, visibleGroups: groups };
    const byId = new Map(groups.map((g) => [g.id, g]));
    const whole = new Set(groups.filter((g) => g.name.toLowerCase().includes(q)).map((g) => g.id));
    for (let grew = true; grew; ) {
      grew = false;
      for (const g of groups)
        if (g.parentId && whole.has(g.parentId) && !whole.has(g.id)) {
          whole.add(g.id);
          grew = true;
        }
    }
    const conns = connections.filter(
      (c) => (c.groupId !== null && whole.has(c.groupId)) || [c.name, c.host, c.username, KINDS[c.kind].label].some((s) => s.toLowerCase().includes(q)),
    );
    const keep = new Set<string>();
    const withParents = (gid: string | null) => {
      while (gid && !keep.has(gid)) {
        keep.add(gid);
        gid = byId.get(gid)?.parentId ?? null;
      }
    };
    for (const c of conns) withParents(c.groupId);
    for (const id of whole) withParents(id);
    return { visibleConns: conns, visibleGroups: groups.filter((g) => keep.has(g.id)) };
  }, [groups, connections, q]);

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
    const fresh = latest.connections.filter((c) => c.deployProject == null && !snap.conns.has(c.id));
    for (const c of fresh) expandChain(c.groupId, latest.groups);
    for (const g of latest.groups) if (!snap.groups.has(g.id)) expandChain(g.parentId, latest.groups);
    // 新建了一个连接（不是导入的一批）：选中它、滚到看得见的地方（原来只展开分组，连接多的时候要自己去找）
    if (fresh.length === 1) {
      setSelected(fresh[0].id);
      revealRef.current = fresh[0].id;
    }
  };

  /**
   * 键盘：↑ ↓ 走行（第一行再往上回到搜索框），→ 展开 / 进去，← 收起 / 回到上一级，
   * 回车打开连接 / 展开收起分组，Home / End 到头尾（原来只有连接行认回车，方向键走不了）
   */
  const onTreeKey = (e: React.KeyboardEvent<HTMLDivElement>) => {
    const row = (e.target as HTMLElement).closest<HTMLElement>('[role="treeitem"]');
    if (!row || e.metaKey || e.ctrlKey || e.altKey) return;
    const rows = [...e.currentTarget.querySelectorAll<HTMLElement>('[role="treeitem"]')];
    const at = rows.indexOf(row);
    const go = (i: number) => rows[Math.max(0, Math.min(rows.length - 1, i))]?.focus();
    const state = row.getAttribute("aria-expanded");
    const group = row.dataset.group;
    const conn = row.dataset.conn;
    switch (e.key) {
      case "ArrowDown":
        go(at + 1);
        break;
      case "ArrowUp":
        if (at === 0) searchRef.current?.focus();
        else go(at - 1);
        break;
      case "Home":
        go(0);
        break;
      case "End":
        go(rows.length - 1);
        break;
      case "Enter":
        if (conn) openTab(conn);
        else if (group) toggle(group);
        break;
      case " ":
        if (!group) return;
        toggle(group);
        break;
      case "ArrowRight":
        if (state === "false" && group) toggle(group);
        else if (state === "true") go(at + 1);
        break;
      case "ArrowLeft":
        // 搜索的时候整棵树都是展开的（收不起来），这时 ← 只用来回到上一级
        if (state === "true" && group && q === "") toggle(group);
        else {
          const depth = Number(row.dataset.depth ?? 0);
          for (let i = at - 1; i >= 0; i--) {
            if (Number(rows[i].dataset.depth ?? 0) < depth) {
              rows[i].focus();
              break;
            }
          }
        }
        break;
      default:
        return;
    }
    e.preventDefault();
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
    /** 指针停在这里：算一下落在哪个分组上 */
    const hover = (x: number, y: number) => {
      const el = (document.elementFromPoint(x, y) as HTMLElement | null)?.closest<HTMLElement>("[data-drop]");
      const key = el?.dataset.drop;
      const next = key === undefined ? undefined : key === "root" ? null : key;
      if (next === dropRef.current) return;
      dropRef.current = next;
      setDropTarget(key === undefined ? null : key);
      if (expandTimer.current) window.clearTimeout(expandTimer.current);
      // 悬停在折叠的分组上 0.5 秒自动展开，方便拖进它的子分组
      if (next && !expanded.has(next)) expandTimer.current = window.setTimeout(() => toggle(next), 500);
    };
    // 拖着的时候指针到了列表的上 / 下边（或者更外面）：列表自己慢慢滚。
    // 原来不会滚——要去的分组在屏幕外面时根本拖不过去
    const scroll = { dir: 0, raf: 0, x: 0, y: 0 };
    const tick = () => {
      const tree = treeRef.current;
      if (!scroll.dir || !tree) {
        scroll.raf = 0;
        return;
      }
      const before = tree.scrollTop;
      tree.scrollTop += scroll.dir * 8;
      // 列表在指针底下动了：落点跟着重新算
      if (tree.scrollTop !== before) hover(scroll.x, scroll.y);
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
      const box = treeRef.current?.getBoundingClientRect();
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
          // 整棵树只占一个 Tab 位置（选中的那一行，没有就是第一行）；行与行之间用方向键走
          tabIndex={selected === c.id || firstRow === c.id ? 0 : -1}
          data-conn={c.id}
          data-depth={depth}
          onPointerDown={(e) => beginDrag(e, "conn", c.id, c.name)}
          onClick={() => !blocked() && setSelected(c.id)}
          onFocus={() => setSelected(c.id)}
          // 右键的那一行也选中：菜单开着的时候看得出在操作哪一个
          onContextMenu={() => setSelected(c.id)}
          onDoubleClick={() => !blocked() && openTab(c.id)}
          title={`${c.name}\n${KINDS[c.kind].label}  ${c.username ? c.username + "@" : ""}${c.host}${c.port ? ":" + c.port : ""}`}
        >
          <span className={`absolute top-1 bottom-1 left-0 w-[3px] rounded-r ${ENV_CLASS[c.env]}`} />
          {/* 占住文件夹那个小箭头的位置。必须 shrink-0：名字长的时候它会被挤窄，同一个文件夹里的图标就对不齐了 */}
          <span className="w-3.5 shrink-0" />
          <KindIcon kind={c.kind} />
          <span className="truncate">{c.name}</span>
          {openIds.has(c.id) && <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-accent" data-conn-open aria-label="已经打开" />}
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
          {/* 照着它再建一个：设置都带过去，只有保存的密码不带（明文不出后端） */}
          <MenuItem onSelect={() => setDialog({ type: "conn", target: { editing: null, kind: c.kind, groupId: c.groupId, copyOf: c } })}>复制一份…</MenuItem>
          {groups.length > 0 && (
            <ContextMenu.Sub>
              <SubItem>移到</SubItem>
              <ContextMenu.Portal>
                <ContextMenu.SubContent className={menuCls}>
                  {groupOptions(groups).map((o) => (
                    <MenuItem
                      key={o.value}
                      disabled={(c.groupId ?? "") === o.value}
                      onSelect={() => {
                        moveConnection(c.id, o.value || null).catch(() => {});
                        expandChain(o.value || null);
                      }}
                    >
                      {o.label}
                    </MenuItem>
                  ))}
                </ContextMenu.SubContent>
              </ContextMenu.Portal>
            </ContextMenu.Sub>
          )}
          <MenuItem onSelect={() => void copyText(addressOf(c))}>复制地址</MenuItem>
          <ContextMenu.Separator className="my-1 h-px bg-line" />
          <MenuItem onSelect={() => setDialog({ type: "deleteConn", conn: c })} danger>
            删除
          </MenuItem>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );

  /** 分组 g 可以挪到哪些地方：最外层，和除了它自己、它下面的分组以外的所有分组 */
  const groupTargets = (g: Group) => {
    const inside = new Set([g.id]);
    for (let grew = true; grew; ) {
      grew = false;
      for (const x of groups)
        if (x.parentId && inside.has(x.parentId) && !inside.has(x.id)) {
          inside.add(x.id);
          grew = true;
        }
    }
    return groupOptions(groups.filter((x) => !inside.has(x.id))).map((o) => (o.value === "" ? { value: "", label: "（最外层）" } : o));
  };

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
              tabIndex={selected === g.id || firstRow === g.id ? 0 : -1}
              data-group={g.id}
              data-depth={depth}
              aria-expanded={open}
              title={g.name}
              onPointerDown={(e) => beginDrag(e, "group", g.id, g.name)}
              onClick={(e) => {
                if (blocked()) return;
                setSelected(g.id);
                // 双击算一下（原来双击是展开又收起，等于没动）
                if (e.detail <= 1) toggle(g.id);
              }}
              onFocus={() => setSelected(g.id)}
              onContextMenu={() => setSelected(g.id)}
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
                <SubItem>新建连接</SubItem>
                <ContextMenu.Portal>
                  <ContextMenu.SubContent className={menuCls}>
                    {QUICK_KINDS.map((k) => (
                      <MenuItem key={k} onSelect={() => newConn(k, g.id)}>
                        <KindIcon kind={k} size={14} />
                        <span className="ml-2">{KINDS[k].label}</span>
                      </MenuItem>
                    ))}
                    <MenuItem onSelect={() => newConn(lastNewKind(), g.id)}>其他类型…</MenuItem>
                  </ContextMenu.SubContent>
                </ContextMenu.Portal>
              </ContextMenu.Sub>
              <MenuItem onSelect={() => setDialog({ type: "newGroup", parentId: g.id })}>新建子分组…</MenuItem>
              <ContextMenu.Separator className="my-1 h-px bg-line" />
              <MenuItem onSelect={() => setDialog({ type: "renameGroup", group: g })}>重命名…</MenuItem>
              {/* 挪到别的分组下面 / 挪回最外层：不用拖。它自己和它下面的分组不列（挪进去就成环了） */}
              {groups.length > 1 && (
                <ContextMenu.Sub>
                  <SubItem>移到</SubItem>
                  <ContextMenu.Portal>
                    <ContextMenu.SubContent className={menuCls}>
                      {groupTargets(g).map((o) => (
                        <MenuItem
                          key={o.value}
                          disabled={(g.parentId ?? "") === o.value}
                          onSelect={() => {
                            moveGroup(g.id, o.value || null).catch(() => {});
                            expandChain(o.value || null);
                          }}
                        >
                          {o.label}
                        </MenuItem>
                      ))}
                    </ContextMenu.SubContent>
                  </ContextMenu.Portal>
                </ContextMenu.Sub>
              )}
              <MenuItem onSelect={() => setDialog({ type: "exportGroup", group: g, hasChildren: groups.some((x) => x.parentId === g.id) })}>导出…</MenuItem>
              <ContextMenu.Separator className="my-1 h-px bg-line" />
              <MenuItem
                danger
                disabled={countIn(g.id, groups, connections) > 0}
                reason={`里面还有 ${countIn(g.id, groups, connections)} 个连接，先移走或删掉`}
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
  /** 最上面那一行（没有选中的行时，Tab 进来落在它上面） */
  const firstRow = rootGroups[0]?.id ?? rootConns[0]?.id ?? null;
  const empty = loaded && connections.length === 0 && groups.length === 0;

  return (
    <div className="flex h-full flex-col bg-panel">
      <QuickConnectBar />
      {/* 搜索框至少 150 宽：侧栏窄的时候（默认宽度就是）五个按钮自己换到下一行。原来挤在一行里，搜索框只剩七八十像素 */}
      <div className="flex flex-wrap items-center gap-1 border-b border-line px-2 py-1.5">
        <div className="relative min-w-[150px] flex-1">
          <Search size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
          <input
            ref={searchRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") return setQuery("");
              // ↓ / 回车：进到列表里（搜着东西的时候落在第一个连接上，再按回车就打开它）
              if ((e.key !== "ArrowDown" && e.key !== "Enter") || e.nativeEvent.isComposing || e.keyCode === 229) return;
              const tree = treeRef.current;
              const row = (q ? tree?.querySelector<HTMLElement>('[role="treeitem"][data-conn]') : null) ?? tree?.querySelector<HTMLElement>('[role="treeitem"]');
              if (!row) return;
              e.preventDefault();
              row.focus();
            }}
            placeholder="搜索连接"
            title="按名称、主机、用户、类型或分组名找；↓ 或回车进到列表里"
            spellCheck={false}
            className="h-6 w-full rounded border border-line bg-bg pr-6 pl-7 text-[12px] outline-none focus:border-accent"
          />
          {query !== "" && (
            <button
              className="absolute top-1/2 right-1 -translate-y-1/2 rounded p-1 text-muted hover:bg-hover"
              title="清空搜索"
              aria-label="清空连接的搜索"
              onClick={() => {
                setQuery("");
                searchRef.current?.focus();
              }}
            >
              <X size={11} />
            </button>
          )}
        </div>
        <div className="ml-auto flex items-center gap-1">
        <button className="rounded p-1 text-muted hover:bg-hover" title="展开全部分组" aria-label="展开全部分组" onClick={expandAll}>
          <ChevronsUpDown size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="收起全部分组" aria-label="收起全部分组" onClick={collapseAll}>
          <ChevronsDownUp size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="新建连接" onClick={() => newConn(lastNewKind(), null)}>
          <Plus size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="新建分组" onClick={() => setDialog({ type: "newGroup", parentId: null })}>
          <FolderPlus size={15} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover" title="导入会话与数据库连接（ssh config / Xshell / MobaXterm / Navicat / DBeaver / DataGrip）" onClick={() => setDialog({ type: "import" })}>
          <Import size={15} />
        </button>
        </div>
      </div>

      <ContextMenu.Root>
        <ContextMenu.Trigger asChild>
          <div
            ref={treeRef}
            className={`min-h-0 flex-1 overflow-y-auto py-1 ${dropTarget === "root" ? "bg-selected/40" : ""}`}
            role="tree"
            aria-label="连接"
            data-drop="root"
            onKeyDown={onTreeKey}
          >
            {error && <div className="px-3 py-2 text-[12px] text-danger">{error}</div>}
            {empty && (
              <div className="px-4 py-8 text-center text-[12px] leading-6 text-muted">
                还没有连接
                <br />
                点上方 <Plus size={12} className="inline" /> 新建，或右键空白处
              </div>
            )}
            {q && visibleConns.length === 0 && visibleGroups.length === 0 && <div className="px-3 py-2 text-[12px] text-muted">没有匹配的连接</div>}
            {rootGroups.map((g) => renderGroup(g, 0))}
            {rootConns.map((c) => renderConn(c, 0))}
          </div>
        </ContextMenu.Trigger>
        <ContextMenu.Portal>
          <ContextMenu.Content className={menuCls}>
            <MenuItem onSelect={() => newConn(lastNewKind(), null)}>新建连接…</MenuItem>
            <MenuItem onSelect={() => setDialog({ type: "newGroup", parentId: null })}>新建分组…</MenuItem>
            <ContextMenu.Separator className="my-1 h-px bg-line" />
            <MenuItem onSelect={() => setDialog({ type: "import" })}>导入连接…</MenuItem>
            {/* 备份在「设置」的最下面，想找它的人多半先到这里来找 */}
            <MenuItem onSelect={() => window.dispatchEvent(new CustomEvent("qimen:open-settings", { detail: "backup" }))}>备份 / 恢复…</MenuItem>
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

/**
 * 删除连接的确认框：说清会连带影响谁——经它连出去的连接、拿它当服务器的部署、它开着的标签、它名下收藏的查询。
 * 原来只有一句「以它作为隧道的连接将改为直连」，不说是哪几个；部署和标签的事提都没提
 */
function DeleteConnDialog({ conn, onClose }: { conn: Connection; onClose: () => void }) {
  const { connections, deleteConnection, undoDeleteConnection } = useConnections();
  const closeByConn = useTabs((s) => s.closeByConn);
  const tabs = useTabs((s) => s.tabs);
  const deployments = useDeploy((s) => s.deployments);
  const [favorites, setFavorites] = useState(0);
  const isDb = ["sql", "sqlite"].includes(KINDS[conn.kind].layout);
  useEffect(() => {
    // 没进过「部署」页的话部署列表还没读：读一次，才知道哪些部署用到了它
    if (!useDeploy.getState().loaded) void useDeploy.getState().load();
    if (isDb)
      dbApi
        .favorites(conn.id)
        .then((list) => setFavorites(list.length))
        .catch(() => {});
  }, [conn.id, isDb]);
  const via = connections.filter((c) => c.tunnelId === conn.id).map((c) => c.name);
  const used = deployments.filter((d) => d.nodes.some((n) => n.connId === conn.id)).map((d) => d.name);
  const panes = tabs.reduce((n, t) => n + Object.values(t.panes).filter((p) => p.connId === conn.id).length, 0);
  const names = (list: string[]) => (list.length > 6 ? `${list.slice(0, 6).join("、")} 等 ${list.length} 个` : list.join("、"));
  const impact = via.length > 0 || used.length > 0 || panes > 0 || favorites > 0;
  return (
    <ConfirmDialog
      open
      title="删除连接"
      width={impact ? 460 : undefined}
      message={
        <>
          确定删除连接「{conn.name}」吗？已保存的密码会一并删除。删掉之后可以点右下角提示里的「撤销」放回来。
          {impact && (
            <ul className="mt-2 list-disc space-y-1 pl-5" data-delete-impact>
              {via.length > 0 && (
                <li>
                  有 {via.length} 个连接经它连出去（拿它当跳板机 / SSH 隧道），删掉之后它们会改成直连：{names(via)}
                </li>
              )}
              {used.length > 0 && (
                <li>
                  有 {used.length} 套部署拿它当服务器，删掉之后那几套部署就执行不了了，要到部署里换一台（部署本身不会删）：{names(used)}
                </li>
              )}
              {favorites > 0 && <li>它名下收藏的 {favorites} 条查询会一起删掉</li>}
              {panes > 0 && <li>它开着的 {panes} 个标签 / 窗格会一起关掉</li>}
            </ul>
          )}
        </>
      }
      onClose={onClose}
      onConfirm={async () => {
        await deleteConnection(conn.id);
        closeByConn(conn.id);
        toastSuccess(`已删除连接「${conn.name}」`, {
          ttl: UNDO_TTL,
          action: {
            label: "撤销",
            run: () => {
              // 提示里点「撤销」：把连接（连同密码和收藏）放回去，树跟着刷新
              void undoDeleteConnection(conn.id).then(
                () => toastSuccess(`已恢复连接「${conn.name}」`),
                (e) => toastError(errorMessage(e)),
              );
            },
          },
        });
      }}
    />
  );
}

function TreeDialogs({ dialog, onClose }: { dialog: Dialog | null; onClose: () => void }) {
  const { createGroup, renameGroup, deleteGroup } = useConnections();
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
      return <DeleteConnDialog conn={dialog.conn} onClose={onClose} />;
    case "exportGroup":
      return (
        <ExportDialog
          onClose={onClose}
          target={{ scope: { kind: "group", id: dialog.group.id, recursive: true }, label: `分组「${dialog.group.name}」`, name: dialog.group.name, hasChildren: dialog.hasChildren }}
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
      aria-selected={!!selected}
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
