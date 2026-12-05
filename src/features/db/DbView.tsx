import * as ContextMenu from "@radix-ui/react-context-menu";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import {
  ChevronDown,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Copy,
  Database,
  Eye,
  FileCode2,
  History,
  LayoutList,
  Loader2,
  PencilRuler,
  Play,
  Plus,
  RefreshCw,
  Search,
  ShieldAlert,
  Square,
  Table2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";

import { Button, ConfirmDialog, Modal, Select, TextInput } from "../../components/ui";
import {
  dbApi,
  errorMessage,
  type AppError,
  type Connection,
  type DbCell,
  type DbEditInfo,
  type DbFilter,
  type DbFilterOp,
  type DbHistoryItem,
  type DbResultSet,
  type DbRowEdit,
  type DbSchema,
  type DbServerInfo,
  type DbSort,
  type DbTable,
  type DbTablePage,
} from "../../lib/ipc";
import { PromptHost } from "../ssh/PromptDialogs";
import { DataGrid, cellText, copyText, type GridEditing } from "./DataGrid";
import { Favorites } from "./Favorites";
import { ObjectList } from "./ObjectList";
import { SqlEditor, type SqlEditorHandle, type SqlSchemaHint } from "./SqlEditor";
import { StructureView } from "./StructureView";
import { TableDesigner } from "./TableDesigner";
import { ExportButton, ImportButton } from "./Transfer";

const TREE_WIDTH_KEY = "qimen.db.treeWidth";
const menuCls = "min-w-[180px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

function MenuItem({ children, onSelect, danger }: { children: ReactNode; onSelect: () => void; danger?: boolean }) {
  return (
    <ContextMenu.Item className={`${itemCls} ${danger ? "text-danger" : ""}`} onSelect={onSelect}>
      {children}
    </ContextMenu.Item>
  );
}

function fmtBytes(n: number | null): string {
  if (n == null) return "";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function fmtRows(n: number | null): string {
  if (n == null) return "";
  if (n < 10_000) return String(n);
  if (n < 1_000_000) return `${(n / 1000).toFixed(1)}k`;
  return `${(n / 1_000_000).toFixed(2)}M`;
}

type InnerTab =
  | { id: string; type: "table"; schema: string; table: string; kind: "table" | "view"; view: "data" | "structure"; title: string }
  | { id: string; type: "query"; schema: string | null; title: string }
  /** 一个库下所有表 / 视图的清单 */
  | { id: string; type: "objects"; schema: string; title: string };

let seq = 0;
const nid = () => `db-${Date.now().toString(36)}-${++seq}`;

export function DbView({ conn, active }: { conn: Connection; active: boolean }) {
  const [status, setStatus] = useState<"connecting" | "ready" | "error">("connecting");
  const [info, setInfo] = useState<DbServerInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [schemas, setSchemas] = useState<DbSchema[]>([]);
  const [tables, setTables] = useState<Record<string, DbTable[] | "loading">>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [showSystem, setShowSystem] = useState(false);
  const [search, setSearch] = useState("");
  const [tabs, setTabs] = useState<InnerTab[]>([]);
  const [activeTab, setActiveTab] = useState<string | null>(null);
  const [treeWidth, setTreeWidth] = useState(() => {
    const n = Number(localStorage.getItem(TREE_WIDTH_KEY));
    return n >= 180 && n <= 640 ? n : 260;
  });
  /** 查询补全用：表 → 字段（结构页读过的会补进来） */
  const [columnCache, setColumnCache] = useState<Record<string, string[]>>({});
  /** 有未提交修改的表标签（关闭前要问一句） */
  const [dirtyTabs, setDirtyTabs] = useState<Set<string>>(new Set());
  const [closeAsk, setCloseAsk] = useState<string | null>(null);
  /** 打开着的表设计器；table 为空 = 新建表 */
  const [designer, setDesigner] = useState<{ schema: string; table: string | null } | null>(null);
  /** 表结构改过的次数：变了就让结构页和数据页重新读 */
  const [structVersion, setStructVersion] = useState(0);
  const guard = useRef(0);

  const loadSchemas = useCallback(async () => {
    const list = await dbApi.schemas(conn.id);
    setSchemas(list);
    return list;
  }, [conn.id]);

  const loadTables = useCallback(
    async (schema: string) => {
      setTables((t) => ({ ...t, [schema]: "loading" }));
      try {
        const list = await dbApi.tables(conn.id, schema);
        setTables((t) => ({ ...t, [schema]: list }));
      } catch (e) {
        setTables((t) => {
          const n = { ...t };
          delete n[schema];
          return n;
        });
        setError(errorMessage(e));
      }
    },
    [conn.id],
  );

  useEffect(() => {
    const gen = ++guard.current;
    (async () => {
      try {
        const i = await dbApi.connect(conn.id);
        if (guard.current !== gen) return;
        setInfo(i);
        setStatus("ready");
        const list = await loadSchemas();
        if (guard.current !== gen) return;
        // 库默认收起；当前库的表列表先后台读好，点开立刻可见，编辑器补全也有数据
        const first = i.currentSchema ?? (list.filter((s) => !s.isSystem).length === 1 ? list.find((s) => !s.isSystem)?.name : undefined);
        if (first) loadTables(first);
      } catch (e) {
        if (guard.current !== gen) return;
        setStatus("error");
        setError(errorMessage(e));
      }
    })();
    const g = guard;
    return () => {
      g.current++;
      dbApi.close(conn.id).catch(() => {});
    };
  }, [conn.id, loadSchemas, loadTables]);

  const toggleSchema = (name: string) => {
    setExpanded((s) => {
      const n = new Set(s);
      if (n.has(name)) n.delete(name);
      else {
        n.add(name);
        if (!tables[name]) loadTables(name);
      }
      return n;
    });
  };

  const openTable = (schema: string, table: string, view: "data" | "structure" = "data", kind: "table" | "view" = "table") => {
    const existing = tabs.find((t) => t.type === "table" && t.schema === schema && t.table === table);
    if (existing && existing.type === "table") {
      setTabs((ts) => ts.map((t) => (t.id === existing.id ? { ...t, view } : t)));
      setActiveTab(existing.id);
      return;
    }
    const t: InnerTab = { id: nid(), type: "table", schema, table, kind, view, title: table };
    setTabs((ts) => [...ts, t]);
    setActiveTab(t.id);
  };

  const openObjects = (schema: string) => {
    const existing = tabs.find((t) => t.type === "objects" && t.schema === schema);
    if (existing) return setActiveTab(existing.id);
    if (!tables[schema]) loadTables(schema);
    const t: InnerTab = { id: nid(), type: "objects", schema, title: schema };
    setTabs((ts) => [...ts, t]);
    setActiveTab(t.id);
  };

  const openQuery = (schema: string | null) => {
    const n = tabs.filter((t) => t.type === "query").length + 1;
    const t: InnerTab = { id: nid(), type: "query", schema, title: `查询 ${n}` };
    setTabs((ts) => [...ts, t]);
    setActiveTab(t.id);
  };

  const closeTab = (id: string, force = false) => {
    if (!force && dirtyTabs.has(id)) {
      setActiveTab(id);
      setCloseAsk(id);
      return;
    }
    setDirtyTabs((d) => {
      if (!d.has(id)) return d;
      const n = new Set(d);
      n.delete(id);
      return n;
    });
    setTabs((ts) => {
      const idx = ts.findIndex((t) => t.id === id);
      const next = ts.filter((t) => t.id !== id);
      if (activeTab === id) setActiveTab(next[idx]?.id ?? next[idx - 1]?.id ?? null);
      return next;
    });
  };

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = treeWidth;
    let w = startW;
    const onMove = (ev: MouseEvent) => {
      w = Math.min(640, Math.max(180, startW + ev.clientX - startX));
      setTreeWidth(w);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      localStorage.setItem(TREE_WIDTH_KEY, String(w));
    };
    document.body.style.cursor = "col-resize";
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const q = search.trim().toLowerCase();
  const visibleSchemas = schemas.filter((s) => showSystem || !s.isSystem);
  const expandAll = () => {
    setExpanded(new Set(visibleSchemas.map((s) => s.name)));
    for (const s of visibleSchemas) if (!tables[s.name]) loadTables(s.name);
  };
  const collapseAll = () => setExpanded(new Set());

  const schemaHint = (schema: string | null): SqlSchemaHint => {
    const out: Record<string, string[]> = {};
    for (const [sc, list] of Object.entries(tables)) {
      if (list === "loading") continue;
      for (const t of list) {
        const cols = columnCache[`${sc}.${t.name}`] ?? [];
        out[`${sc}.${t.name}`] = cols;
        if (sc === schema) out[t.name] = cols;
      }
    }
    return { tables: out, defaultSchema: schema ?? undefined };
  };

  const renderSchema = (s: DbSchema) => {
    const open = expanded.has(s.name);
    const list = tables[s.name];
    const items = Array.isArray(list) ? list.filter((t) => !q || t.name.toLowerCase().includes(q)) : [];
    if (q && Array.isArray(list) && items.length === 0 && !s.name.toLowerCase().includes(q)) return null;
    return (
      <div key={s.name}>
        <ContextMenu.Root>
          <ContextMenu.Trigger asChild>
            <div
              role="treeitem"
              aria-expanded={open}
              aria-label={s.name}
              tabIndex={0}
              className="group flex h-[24px] cursor-default items-center gap-1 px-2 text-[12px] select-none hover:bg-hover"
              onClick={() => toggleSchema(s.name)}
            >
              {open ? <ChevronDown size={13} className="shrink-0 text-muted" /> : <ChevronRight size={13} className="shrink-0 text-muted" />}
              <Database size={13} className={`shrink-0 ${s.isSystem ? "text-muted" : "text-accent"}`} />
              <span className={`truncate ${s.isSystem ? "text-muted" : ""} ${info?.currentSchema === s.name ? "font-semibold" : ""}`}>{s.name}</span>
              <span className="flex-1" />
              <button
                className="hidden shrink-0 rounded p-0.5 text-muted group-hover:block hover:bg-selected"
                title="对象列表"
                aria-label={`${s.name} 的对象列表`}
                onClick={(e) => {
                  e.stopPropagation();
                  openObjects(s.name);
                }}
              >
                <LayoutList size={12} />
              </button>
              {Array.isArray(list) && <span className="text-[10px] text-muted">{list.length}</span>}
              {list === "loading" && <Loader2 size={12} className="animate-spin text-muted" />}
            </div>
          </ContextMenu.Trigger>
          <ContextMenu.Portal>
            <ContextMenu.Content className={menuCls}>
              <MenuItem onSelect={() => openObjects(s.name)}>
                <LayoutList size={12} /> 对象列表
              </MenuItem>
              <MenuItem onSelect={() => openQuery(s.name)}>
                <FileCode2 size={12} /> 在此库新建查询
              </MenuItem>
              {!info?.readOnly && (
                <MenuItem onSelect={() => setDesigner({ schema: s.name, table: null })}>
                  <Plus size={12} /> 新建表…
                </MenuItem>
              )}
              <MenuItem onSelect={() => loadTables(s.name)}>
                <RefreshCw size={12} /> 刷新表列表
              </MenuItem>
              <MenuItem onSelect={() => copyText(s.name)}>
                <Copy size={12} /> 复制库名
              </MenuItem>
            </ContextMenu.Content>
          </ContextMenu.Portal>
        </ContextMenu.Root>
        {open &&
          (Array.isArray(list)
            ? items.map((t) => (
                <ContextMenu.Root key={t.name}>
                  <ContextMenu.Trigger asChild>
                    <div
                      role="treeitem"
                      aria-label={`${s.name}.${t.name}`}
                      tabIndex={0}
                      className="flex h-[24px] cursor-default items-center gap-1.5 pr-2 pl-7 text-[12px] select-none hover:bg-hover"
                      title={[t.name, t.engine, t.comment, t.rows != null ? `${t.rows} 行` : "", fmtBytes(t.sizeBytes)].filter(Boolean).join("  ·  ")}
                      onDoubleClick={() => openTable(s.name, t.name, "data", t.kind)}
                      onKeyDown={(e) => e.key === "Enter" && openTable(s.name, t.name, "data", t.kind)}
                    >
                      {t.kind === "view" ? <Eye size={13} className="shrink-0 text-muted" /> : <Table2 size={13} className="shrink-0 text-muted" />}
                      <span className="truncate font-mono">{t.name}</span>
                      {t.comment && <span className="truncate text-[11px] text-muted">{t.comment}</span>}
                      <span className="ml-auto shrink-0 text-[10px] text-muted">{fmtRows(t.rows)}</span>
                    </div>
                  </ContextMenu.Trigger>
                  <ContextMenu.Portal>
                    <ContextMenu.Content className={menuCls}>
                      <MenuItem onSelect={() => openTable(s.name, t.name, "data", t.kind)}>
                        <Table2 size={12} /> 打开数据
                      </MenuItem>
                      <MenuItem onSelect={() => openTable(s.name, t.name, "structure", t.kind)}>
                        <FileCode2 size={12} /> 查看结构
                      </MenuItem>
                      {t.kind === "table" && !info?.readOnly && (
                        <MenuItem onSelect={() => setDesigner({ schema: s.name, table: t.name })}>
                          <PencilRuler size={12} /> 设计表…
                        </MenuItem>
                      )}
                      <ContextMenu.Separator className="my-1 h-px bg-line" />
                      <MenuItem onSelect={() => copyText(t.name)}>
                        <Copy size={12} /> 复制表名
                      </MenuItem>
                      <MenuItem onSelect={() => copyText(`SELECT * FROM \`${s.name}\`.\`${t.name}\` LIMIT 100;`)}>复制 SELECT 语句</MenuItem>
                    </ContextMenu.Content>
                  </ContextMenu.Portal>
                </ContextMenu.Root>
              ))
            : list === "loading" && <div className="py-1 pl-7 text-[11px] text-muted">读取中…</div>)}
        {open && Array.isArray(list) && list.length === 0 && <div className="py-1 pl-7 text-[11px] text-muted">空库</div>}
      </div>
    );
  };

  const current = tabs.find((t) => t.id === activeTab) ?? null;

  return (
    <div className="flex h-full flex-col bg-bg">
      {/* 顶栏 */}
      <div className="flex h-[34px] shrink-0 items-center gap-2 border-b border-line px-2 text-[12px]">
        <span className={`h-2 w-2 rounded-full ${status === "ready" ? "bg-green-500" : status === "connecting" ? "animate-pulse bg-amber-500" : "bg-red-500"}`} />
        <span className="font-medium">{conn.name}</span>
        <span className="truncate text-muted">
          {conn.host}
          {conn.port ? `:${conn.port}` : ""}
          {info ? ` · ${info.product} ${info.version}` : ""}
          {info?.viaTunnel ? " · 经 SSH 隧道" : ""}
        </span>
        {info?.protected && (
          <span className="flex items-center gap-1 rounded bg-danger/15 px-1.5 py-0.5 text-[11px] text-danger" title="生产环境：DROP / TRUNCATE / 无 WHERE 的 UPDATE、DELETE 需二次确认">
            <ShieldAlert size={12} /> 生产保护
          </span>
        )}
        {info?.readOnly && <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] text-amber-700">只读</span>}
        <span className="flex-1" />
        <Button disabled={status !== "ready"} onClick={() => openQuery(info?.currentSchema ?? null)}>
          <Plus size={13} /> 新建查询
        </Button>
        <button
          className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50"
          title="刷新库列表"
          aria-label="刷新库列表"
          disabled={status !== "ready"}
          onClick={() => {
            loadSchemas().catch((e) => setError(errorMessage(e)));
            for (const s of expanded) loadTables(s);
          }}
        >
          <RefreshCw size={14} />
        </button>
      </div>

      {error && (
        <div className="flex items-center gap-2 border-b border-line bg-red-500/10 px-3 py-1 text-[12px] text-danger">
          <span className="min-w-0 flex-1 truncate" title={error}>
            {error}
          </span>
          <button onClick={() => setError(null)} aria-label="关闭提示">
            <X size={12} />
          </button>
        </div>
      )}

      <div className="flex min-h-0 flex-1">
        {/* 左侧对象树 */}
        <div className="flex shrink-0 flex-col bg-panel" style={{ width: treeWidth }}>
          <div className="flex items-center gap-1 border-b border-line px-2 py-1.5">
            <div className="relative flex-1">
              <Search size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
              <input
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder="搜索表"
                spellCheck={false}
                className="h-6 w-full rounded border border-line bg-bg pr-2 pl-7 text-[12px] outline-none focus:border-accent"
              />
            </div>
            <button
              className={`rounded px-1.5 py-0.5 text-[10px] hover:bg-hover ${showSystem ? "text-accent" : "text-muted"}`}
              title="显示系统库"
              onClick={() => setShowSystem((v) => !v)}
            >
              系统库
            </button>
            <button className="rounded p-1 text-muted hover:bg-hover" title="展开全部" aria-label="展开全部库" onClick={expandAll}>
              <ChevronsUpDown size={13} />
            </button>
            <button className="rounded p-1 text-muted hover:bg-hover" title="收起全部" aria-label="收起全部库" onClick={collapseAll}>
              <ChevronsDownUp size={13} />
            </button>
          </div>
          <div className="min-h-0 flex-1 overflow-auto py-1" role="tree" aria-label="数据库对象">
            {status === "connecting" && <div className="px-3 py-2 text-[12px] text-muted">正在连接…</div>}
            {status === "ready" && visibleSchemas.map(renderSchema)}
          </div>
        </div>

        <div role="separator" aria-orientation="vertical" aria-label="调整对象树宽度" className="w-1 shrink-0 cursor-col-resize border-r border-line hover:bg-accent/40" onMouseDown={startResize} />

        {/* 右侧：内部标签 */}
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="flex h-[30px] shrink-0 items-end overflow-x-auto border-b border-line bg-panel" role="tablist" aria-label="数据库标签">
            {tabs.map((t) => (
              <div
                key={t.id}
                role="tab"
                aria-selected={t.id === activeTab}
                className={`group relative flex h-[28px] max-w-[200px] min-w-[90px] flex-[1_1_160px] items-center gap-1.5 border-r border-line pl-2 text-[12px] ${
                  t.id === activeTab ? "bg-bg pr-6" : "pr-2 text-muted hover:bg-hover hover:pr-6"
                }`}
                onMouseDown={(e) => e.button === 0 && setActiveTab(t.id)}
                onAuxClick={(e) => e.button === 1 && closeTab(t.id)}
                title={t.type === "table" ? `${t.schema}.${t.table}` : t.type === "objects" ? `${t.schema} 的对象列表` : t.title}
              >
                {t.type === "table" ? <Table2 size={12} className="shrink-0 text-muted" /> : t.type === "objects" ? <LayoutList size={12} className="shrink-0 text-muted" /> : <FileCode2 size={12} className="shrink-0 text-muted" />}
                <span className="min-w-0 truncate">{t.title}</span>
                {dirtyTabs.has(t.id) && <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-500" title="有未提交的修改" />}
                <button
                  className={`absolute top-1/2 right-1 -translate-y-1/2 rounded p-0.5 hover:bg-hover ${t.id === activeTab ? "" : "hidden group-hover:block"}`}
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={() => closeTab(t.id)}
                  aria-label="关闭"
                >
                  <X size={11} />
                </button>
              </div>
            ))}
            {tabs.length === 0 && <span className="px-3 pb-1.5 text-[11px] text-muted">双击左侧的表打开数据，或点「新建查询」</span>}
          </div>
          <div className="relative min-h-0 flex-1">
            {tabs.map((t) => (
              <div key={t.id} className="absolute inset-0 flex flex-col" style={{ visibility: t.id === activeTab ? "visible" : "hidden" }}>
                {t.type === "table" ? (
                  <TableTab
                    connId={conn.id}
                    tab={t}
                    protectedConn={!!info?.protected}
                    readOnly={!!info?.readOnly}
                    structVersion={structVersion}
                    onDesign={() => setDesigner({ schema: t.schema, table: t.table })}
                    onDirty={(dirty) =>
                      setDirtyTabs((d) => {
                        if (d.has(t.id) === dirty) return d;
                        const n = new Set(d);
                        if (dirty) n.add(t.id);
                        else n.delete(t.id);
                        return n;
                      })
                    }
                    onView={(v) => setTabs((ts) => ts.map((x) => (x.id === t.id ? { ...x, view: v } : x)))}
                    onColumns={(cols) => setColumnCache((c) => ({ ...c, [`${t.schema}.${t.table}`]: cols }))}
                  />
                ) : t.type === "objects" ? (
                  <ObjectList
                    schema={t.schema}
                    tables={tables[t.schema]}
                    readOnly={!!info?.readOnly}
                    onOpen={(tb, view) => openTable(t.schema, tb.name, view, tb.kind)}
                    onDesign={(tb) => setDesigner({ schema: t.schema, table: tb.name })}
                    onCreate={() => setDesigner({ schema: t.schema, table: null })}
                    onRefresh={() => loadTables(t.schema)}
                  />
                ) : (
                  <QueryTab conn={conn} schema={t.schema} hint={schemaHint(t.schema)} visible={t.id === activeTab && active} onError={setError} />
                )}
              </div>
            ))}
            {!current && status === "ready" && (
              <div className="flex h-full items-center justify-center text-[12px] text-muted">在左侧双击一张表，或新建查询</div>
            )}
          </div>
        </div>
      </div>
      <PromptHost sessionPrefix={`db-tunnel-${conn.id}`} visible={active} />
      {designer && (
        <TableDesigner
          connId={conn.id}
          kind={conn.kind}
          schema={designer.schema}
          table={designer.table}
          protectedConn={!!info?.protected}
          onClose={() => setDesigner(null)}
          onDone={(name) => {
            const { schema, table } = designer;
            setDesigner(null);
            setStructVersion((v) => v + 1);
            loadTables(schema);
            // 列变了：补全缓存作废；新建的表直接打开结构页
            setColumnCache((c) => {
              const n = { ...c };
              delete n[`${schema}.${name}`];
              return n;
            });
            if (table === null) {
              setExpanded((s) => new Set(s).add(schema));
              openTable(schema, name, "structure");
            }
          }}
        />
      )}
      {closeAsk && (
        <ConfirmDialog
          open
          title="放弃未提交的修改？"
          message="这张表里还有没提交的修改，关闭标签后这些修改会丢失（数据库里的数据不受影响）。"
          confirmText="放弃并关闭"
          onClose={() => setCloseAsk(null)}
          onConfirm={async () => closeTab(closeAsk, true)}
        />
      )}
    </div>
  );
}

// ---------------- 表数据 / 结构 ----------------

/** 攒着没提交的改动；只对 `owner` 这一次读到的数据有效 */
interface Pending {
  owner: DbTablePage;
  /** 行号 → 列号 → 新值 */
  changes: Record<number, Record<number, string | null>>;
  deleted: number[];
  /** 新增的行：列号 → 值（没填的列走默认值） */
  added: Record<number, string | null>[];
}

function pendingCount(p: Pending | null): number {
  if (!p) return 0;
  const changedRows = Object.keys(p.changes).filter((r) => !p.deleted.includes(Number(r))).length;
  return changedRows + p.deleted.length + p.added.length;
}

const OPS: { value: DbFilterOp; label: string; needsValue: boolean }[] = [
  { value: "=", label: "=", needsValue: true },
  { value: "!=", label: "≠", needsValue: true },
  { value: ">", label: ">", needsValue: true },
  { value: ">=", label: "≥", needsValue: true },
  { value: "<", label: "<", needsValue: true },
  { value: "<=", label: "≤", needsValue: true },
  { value: "like", label: "LIKE", needsValue: true },
  { value: "notLike", label: "NOT LIKE", needsValue: true },
  { value: "in", label: "IN（逗号分隔）", needsValue: true },
  { value: "isNull", label: "IS NULL", needsValue: false },
  { value: "isNotNull", label: "IS NOT NULL", needsValue: false },
];

const PAGE_SIZES = [100, 500, 1000, 5000];

function TableTab({
  connId,
  tab,
  protectedConn,
  readOnly,
  structVersion,
  onDesign,
  onDirty,
  onView,
  onColumns,
}: {
  connId: string;
  tab: Extract<InnerTab, { type: "table" }>;
  protectedConn: boolean;
  readOnly: boolean;
  structVersion: number;
  onDesign: () => void;
  onDirty: (dirty: boolean) => void;
  onView: (v: "data" | "structure") => void;
  onColumns: (cols: string[]) => void;
}) {
  const [sort, setSort] = useState<DbSort | null>(null);
  const [filters, setFilters] = useState<DbFilter[]>([]);
  const [draftFilters, setDraftFilters] = useState<DbFilter[]>([]);
  const [pageSize, setPageSize] = useState(500);
  const [page, setPage] = useState(0);
  const [withCount, setWithCount] = useState(true);
  const [tick, setTick] = useState(0);
  // 请求参数的指纹：结果带着自己的指纹回来，指纹不一致就是「加载中」（不在 effect 里同步 setState）
  const reqKey = JSON.stringify([sort, filters, pageSize, page, withCount, tick, structVersion]);
  const [res, setRes] = useState<{ key: string; page?: DbTablePage; error?: string } | null>(null);
  // 父组件每次渲染都会传新的回调；放进 ref 里，避免成为请求 effect 的依赖
  const onColumnsRef = useRef(onColumns);
  useEffect(() => {
    onColumnsRef.current = onColumns;
  });

  // 行内编辑
  const [editInfo, setEditInfo] = useState<DbEditInfo | null>(null);
  const [pendingState, setPendingState] = useState<Pending | null>(null);
  const [commit, setCommit] = useState<{ edits: DbRowEdit[]; statements?: string[]; error?: string; busy?: boolean } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const pending = pendingState && pendingState.owner === res?.page ? pendingState : null;
  const nPending = pendingCount(pending);
  const dirty = nPending > 0;
  const dirtyRef = useRef(dirty);
  useEffect(() => {
    dirtyRef.current = dirty;
  });
  const editable = tab.kind === "table" && !readOnly;

  useEffect(() => {
    if (!editable || tab.view !== "data") return;
    let alive = true;
    dbApi
      .editInfo(connId, tab.schema, tab.table)
      .then((i) => alive && setEditInfo(i))
      .catch(() => alive && setEditInfo(null));
    return () => {
      alive = false;
    };
  }, [connId, tab.schema, tab.table, tab.view, editable, structVersion]);

  useEffect(() => {
    if (tab.view !== "data") return;
    // 有未提交的修改时不重新读（从「结构」切回来不能把改了一半的数据冲掉）
    if (dirtyRef.current) return;
    let alive = true;
    dbApi
      .tableRows(connId, tab.schema, tab.table, { sort, filters, limit: pageSize, offset: page * pageSize, withCount })
      .then((r) => {
        if (!alive) return;
        setRes({ key: reqKey, page: r });
        onColumnsRef.current(r.set.columns.map((c) => c.name));
      })
      .catch((e) => alive && setRes({ key: reqKey, error: errorMessage(e) }));
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connId, tab.schema, tab.table, reqKey, tab.view]);

  const load = () => setTick((t) => t + 1);
  const loading = tab.view === "data" && res?.key !== reqKey;
  const set = res?.page?.set ?? null;
  const total = res?.key === reqKey ? (res?.page?.total ?? null) : null;
  const sql = res?.page?.sql ?? "";
  const error = res?.key === reqKey ? (res?.error ?? null) : null;

  const baseRows = set?.rows ?? [];
  const cols = set?.columns ?? [];
  const setPending = (f: (p: Pending) => Pending) => {
    const owner = res?.page;
    if (!owner) return;
    const next = f(pending ?? { owner, changes: {}, deleted: [], added: [] });
    setPendingState(next);
    setNotice(null);
    onDirty(pendingCount(next) > 0);
  };
  const discard = () => {
    setPendingState(null);
    onDirty(false);
  };
  // 显示用的行：已有的行套上改动，后面接新增的行
  const rows: DbCell[][] = pending
    ? [
        ...baseRows.map((row, r) => {
          const ch = pending.changes[r];
          return ch ? row.map((v, c) => (c in ch ? ch[c] : v)) : row;
        }),
        ...pending.added.map((a) => cols.map((_, c) => (c in a ? a[c] : null))),
      ]
    : baseRows;
  const grid: GridEditing | undefined =
    editable && editInfo && (editInfo.canModify || editInfo.canInsert)
      ? {
          canModify: editInfo.canModify,
          rowState: (r) => (r >= baseRows.length ? "new" : pending?.deleted.includes(r) ? "deleted" : undefined),
          isChanged: (r, c) => (r >= baseRows.length ? c in (pending?.added[r - baseRows.length] ?? {}) : c in (pending?.changes[r] ?? {})),
          onChange: (r, c, value) =>
            setPending((p) => {
              if (r >= baseRows.length) {
                const i = r - baseRows.length;
                return { ...p, added: p.added.map((a, j) => (j === i ? { ...a, [c]: value } : a)) };
              }
              const orig = baseRows[r]?.[c] ?? null;
              const row = { ...(p.changes[r] ?? {}) };
              // 改回原值就不算改动
              if ((orig === null && value === null) || (orig !== null && value !== null && cellText(orig) === value)) delete row[c];
              else row[c] = value;
              const changes = { ...p.changes };
              if (Object.keys(row).length) changes[r] = row;
              else delete changes[r];
              return { ...p, changes };
            }),
          onToggleDelete: (r) =>
            setPending((p) => {
              if (r >= baseRows.length) return { ...p, added: p.added.filter((_, j) => j !== r - baseRows.length) };
              return { ...p, deleted: p.deleted.includes(r) ? p.deleted.filter((x) => x !== r) : [...p.deleted, r] };
            }),
        }
      : undefined;

  const buildEdits = (): DbRowEdit[] => {
    if (!pending || !editInfo) return [];
    const keyIdx = editInfo.keyColumns.map((k) => cols.findIndex((c) => c.name === k));
    const keyOf = (r: number) => editInfo.keyColumns.map((k, i) => ({ column: k, value: baseRows[r]?.[keyIdx[i]] ?? null }));
    const out: DbRowEdit[] = [];
    // 先删、再改、最后增：腾出唯一值再插入
    for (const r of [...pending.deleted].sort((a, b) => a - b)) out.push({ op: "delete", key: keyOf(r) });
    for (const [rs, ch] of Object.entries(pending.changes)) {
      const r = Number(rs);
      if (pending.deleted.includes(r)) continue;
      out.push({ op: "update", key: keyOf(r), set: Object.entries(ch).map(([c, v]) => ({ column: cols[Number(c)].name, value: v })) });
    }
    for (const a of pending.added) out.push({ op: "insert", values: Object.entries(a).map(([c, v]) => ({ column: cols[Number(c)].name, value: v })) });
    return out;
  };

  const startCommit = () => {
    const edits = buildEdits();
    if (!edits.length) return;
    setCommit({ edits });
    dbApi
      .editPreview(connId, tab.schema, tab.table, edits)
      .then((statements) => setCommit((c) => (c && c.edits === edits ? { ...c, statements } : c)))
      .catch((e) => setCommit((c) => (c && c.edits === edits ? { ...c, error: errorMessage(e) } : c)));
  };

  const applyCommit = async () => {
    if (!commit?.statements) return;
    const { edits } = commit;
    setCommit({ ...commit, busy: true, error: undefined });
    try {
      // 用户已经在这个预览框里看过 SQL 并点了执行，生产连接不再弹第二次
      const out = await dbApi.editApply(connId, tab.schema, tab.table, edits, true);
      setCommit(null);
      setPendingState(null);
      dirtyRef.current = false;
      onDirty(false);
      setNotice(`已提交 ${out.statements.length} 条语句，影响 ${out.affected} 行`);
      setTick((t) => t + 1);
    } catch (e) {
      setCommit((c) => (c ? { ...c, busy: false, error: errorMessage(e) } : c));
    }
  };

  const from = page * pageSize + 1;
  const to = page * pageSize + baseRows.length;
  const hasNext = set?.truncated ?? false;

  const applyFilters = () => {
    setFilters(draftFilters.filter((f) => f.column && (OPS.find((o) => o.value === f.op)?.needsValue === false || (f.value ?? "") !== "")));
    setPage(0);
  };

  return (
    <div
      className="flex h-full min-h-0 flex-col"
      onKeyDown={(e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s" && dirty && !commit) {
          e.preventDefault();
          startCommit();
        }
      }}
    >
      <div className="flex h-[30px] shrink-0 items-center gap-1 border-b border-line px-2 text-[12px]">
        <span className="font-mono text-muted">
          {tab.schema}.<span className="text-fg">{tab.table}</span>
        </span>
        <span className="mx-2 h-4 w-px bg-line" />
        {(["data", "structure"] as const).map((v) => (
          <button key={v} className={`rounded px-2 py-0.5 ${tab.view === v ? "bg-selected" : "text-muted hover:bg-hover"}`} onClick={() => onView(v)}>
            {v === "data" ? "数据" : "结构"}
          </button>
        ))}
        <span className="flex-1" />
        {tab.view === "data" && (
          <>
            {dirty && (
              <span className="flex items-center gap-1" data-pending>
                <span className="text-[11px] text-amber-700">{nPending} 处修改未提交</span>
                <Button variant="primary" onClick={startCommit}>
                  提交
                </Button>
                <Button onClick={discard}>放弃</Button>
                <span className="mx-1 h-4 w-px bg-line" />
              </span>
            )}
            {grid && editInfo && !editInfo.canModify && (
              <span className="text-[11px] text-muted" title={editInfo.reason ?? ""} data-edit-hint>
                只能新增行
              </span>
            )}
            {grid && editInfo?.canInsert && (
              <button
                className="flex items-center gap-1 rounded px-2 py-0.5 text-[11px] text-muted hover:bg-hover disabled:opacity-50"
                disabled={!set}
                onClick={() => setPending((p) => ({ ...p, added: [...p.added, {}] }))}
              >
                <Plus size={12} /> 新增行
              </button>
            )}
            <ExportButton connId={connId} source={{ type: "table", schema: tab.schema, table: tab.table, sort, filters }} disabled={!set} />
            {editable && (
              <ImportButton
                connId={connId}
                schema={tab.schema}
                table={tab.table}
                protectedConn={protectedConn}
                transactional={editInfo?.transactional ?? true}
                disabled={!set || dirty}
                title={dirty ? "先提交或放弃修改" : undefined}
                onDone={load}
              />
            )}
            <button
              disabled={dirty}
              title={dirty ? "先提交或放弃修改" : undefined}
              className={`rounded px-2 py-0.5 text-[11px] ${draftFilters.length ? "text-accent" : "text-muted"} hover:bg-hover disabled:opacity-50`}
              onClick={() => setDraftFilters((d) => (d.length ? d : [{ column: set?.columns[0]?.name ?? "", op: "=", value: "" }]))}
            >
              筛选{filters.length ? `（${filters.length}）` : ""}
            </button>
            <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50" title={dirty ? "先提交或放弃修改" : "刷新"} aria-label="刷新数据" onClick={load} disabled={loading || dirty}>
              <RefreshCw size={13} className={loading ? "animate-spin" : ""} />
            </button>
          </>
        )}
      </div>

      {tab.view === "structure" ? (
        <StructureView key={structVersion} connId={connId} schema={tab.schema} table={tab.table} onDesign={editable ? onDesign : undefined} />
      ) : (
        <>
          {draftFilters.length > 0 && (
            <div className="flex flex-col gap-1 border-b border-line bg-panel px-2 py-1.5 text-[12px]" data-filter-bar>
              {draftFilters.map((f, i) => {
                const op = OPS.find((o) => o.value === f.op);
                return (
                  <div key={i} className="flex items-center gap-1">
                    <span className="w-44">
                      <Select
                        value={f.column}
                        onChange={(v) => setDraftFilters((d) => d.map((x, j) => (j === i ? { ...x, column: v } : x)))}
                        options={(set?.columns ?? []).map((c) => ({ value: c.name, label: c.name }))}
                      />
                    </span>
                    <span className="w-36">
                      <Select
                        value={f.op}
                        onChange={(v) => setDraftFilters((d) => d.map((x, j) => (j === i ? { ...x, op: v as DbFilterOp } : x)))}
                        options={OPS.map((o) => ({ value: o.value, label: o.label }))}
                      />
                    </span>
                    {op?.needsValue !== false && (
                      <span className="flex-1">
                        <TextInput
                          value={f.value ?? ""}
                          placeholder={f.op === "like" || f.op === "notLike" ? "用 % 通配，如 %abc%" : "值"}
                          onChange={(e) => setDraftFilters((d) => d.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))}
                          onKeyDown={(e) => e.key === "Enter" && applyFilters()}
                        />
                      </span>
                    )}
                    <button className="rounded p-1 text-muted hover:bg-hover" aria-label="删除条件" onClick={() => setDraftFilters((d) => d.filter((_, j) => j !== i))}>
                      <X size={12} />
                    </button>
                  </div>
                );
              })}
              <div className="flex items-center gap-2">
                <Button onClick={() => setDraftFilters((d) => [...d, { column: set?.columns[0]?.name ?? "", op: "=", value: "" }])}>
                  <Plus size={12} /> 条件
                </Button>
                <Button variant="primary" disabled={dirty} onClick={applyFilters}>
                  应用
                </Button>
                <Button
                  disabled={dirty}
                  onClick={() => {
                    setDraftFilters([]);
                    setFilters([]);
                    setPage(0);
                  }}
                >
                  清除
                </Button>
                {sql && (
                  <span className="ml-auto truncate font-mono text-[11px] text-muted" title={sql}>
                    {sql}
                  </span>
                )}
              </div>
            </div>
          )}
          {error && <div className="border-b border-line bg-red-500/10 px-3 py-1 text-[12px] text-danger">{error}</div>}
          {notice && !dirty && (
            <div className="flex items-center border-b border-line bg-green-500/10 px-3 py-1 text-[12px] text-green-700" data-edit-notice>
              <span className="flex-1">{notice}</span>
              <button onClick={() => setNotice(null)} aria-label="关闭提示">
                <X size={12} />
              </button>
            </div>
          )}
          <div className="min-h-0 flex-1">
            {set ? (
              <DataGrid
                columns={set.columns}
                rows={rows}
                sort={sort}
                // 有未提交的修改时不让排序（排序会重新读数据）
                onSort={
                  dirty
                    ? undefined
                    : (s) => {
                        setSort(s);
                        setPage(0);
                      }
                }
                edit={grid}
                insertTable={`\`${tab.schema}\`.\`${tab.table}\``}
                rowOffset={page * pageSize}
                emptyText={filters.length ? "没有符合条件的行" : "空表"}
              />
            ) : (
              <div className="p-3 text-[12px] text-muted">{loading ? "读取中…" : ""}</div>
            )}
          </div>
          {/* 分页条 */}
          <div className="flex h-[28px] shrink-0 items-center gap-2 border-t border-line bg-panel px-2 text-[11px] text-muted" data-pager>
            <Button disabled={page === 0 || loading || dirty} onClick={() => setPage((p) => Math.max(0, p - 1))}>
              上一页
            </Button>
            <Button disabled={!hasNext || loading || dirty} onClick={() => setPage((p) => p + 1)}>
              下一页
            </Button>
            <span data-range>
              {baseRows.length ? `第 ${from}–${to} 行` : "0 行"}
              {total != null ? `，共 ${total.toLocaleString()} 行` : ""}
            </span>
            <span className="flex-1" />
            <label className="flex items-center gap-1">
              <input type="checkbox" checked={withCount} disabled={dirty} onChange={(e) => setWithCount(e.target.checked)} /> 统计总数
            </label>
            <span className="w-24">
              <Select
                value={String(pageSize)}
                onChange={(v) => {
                  if (dirty) return;
                  setPageSize(Number(v));
                  setPage(0);
                }}
                options={PAGE_SIZES.map((n) => ({ value: String(n), label: `${n} 行/页` }))}
              />
            </span>
            {protectedConn && <span className="text-danger">生产</span>}
          </div>
        </>
      )}

      {commit && (
        <Modal
          open
          onOpenChange={(o) => !o && !commit.busy && setCommit(null)}
          title={`提交修改 · ${tab.schema}.${tab.table}`}
          width={680}
          footer={
            <>
              <Button disabled={commit.busy} onClick={() => setCommit(null)}>
                取消
              </Button>
              {commit.statements && (
                <Button onClick={() => copyText(commit.statements!.join(";\n") + ";")}>
                  <Copy size={13} /> 复制 SQL
                </Button>
              )}
              <Button variant={protectedConn ? "danger" : "primary"} disabled={!commit.statements || commit.busy} onClick={applyCommit}>
                {commit.busy ? "执行中…" : `执行 ${commit.statements?.length ?? ""} 条语句`}
              </Button>
            </>
          }
        >
          <div className="text-[12px] leading-relaxed" data-commit>
            {protectedConn && (
              <div className="mb-2 flex items-center gap-1 rounded bg-danger/15 px-2 py-1 text-danger">
                <ShieldAlert size={13} /> 这是生产环境的连接，请逐条核对下面的语句。
              </div>
            )}
            <div className="mb-1 text-muted">
              {editInfo?.transactional === false
                ? "这个库没有事务：语句逐条执行，中途失败时前面的已经生效。"
                : "下面的语句会在一个事务里执行：任何一条失败，全部回滚。"}
            </div>
            {commit.statements ? (
              <pre className="selectable max-h-[46vh] overflow-auto rounded border border-line bg-panel p-2 font-mono text-[12px] whitespace-pre-wrap break-all">
                {commit.statements.map((s) => s + ";").join("\n")}
              </pre>
            ) : !commit.error ? (
              <div className="text-muted">正在生成 SQL…</div>
            ) : null}
            {commit.error && (
              <div className="selectable mt-2 rounded bg-red-500/10 px-2 py-1 font-mono whitespace-pre-wrap text-danger" data-commit-error>
                {commit.error}
              </div>
            )}
          </div>
        </Modal>
      )}
    </div>
  );
}

// ---------------- 查询 ----------------

function QueryTab({
  conn,
  schema,
  hint,
  visible,
  onError,
}: {
  conn: Connection;
  schema: string | null;
  hint: SqlSchemaHint;
  visible: boolean;
  onError: (e: string | null) => void;
}) {
  const editor = useRef<SqlEditorHandle>(null);
  const [sets, setSets] = useState<DbResultSet[]>([]);
  const [activeSet, setActiveSet] = useState(0);
  const [running, setRunning] = useState(false);
  const [limit, setLimit] = useState(500);
  const [confirm, setConfirm] = useState<{ sql: string; reason: string } | null>(null);
  const [history, setHistory] = useState<DbHistoryItem[]>([]);
  const [resultH, setResultH] = useState(() => Number(localStorage.getItem("qimen.db.resultH")) || 260);

  useEffect(() => {
    if (visible) setTimeout(() => editor.current?.focus(), 0);
  }, [visible]);

  const run = async (sql: string, confirmed = false) => {
    if (!sql.trim()) return;
    setRunning(true);
    onError(null);
    try {
      const r = await dbApi.query(conn.id, sql, limit, confirmed);
      setSets(r);
      setActiveSet(Math.max(0, r.length - 1));
    } catch (e) {
      const err = e as AppError;
      if (err?.code === "needs_confirm") {
        setConfirm({ sql, reason: err.message });
      } else {
        setSets([{ statement: sql, columns: [], rows: [], truncated: false, affected: null, elapsedMs: 0, error: errorMessage(e) }]);
        setActiveSet(0);
      }
    } finally {
      setRunning(false);
    }
  };

  const explain = () => {
    const s = editor.current?.getRunnable() ?? "";
    if (s.trim()) run(`EXPLAIN ${s}`);
  };

  const loadHistory = async () => {
    try {
      setHistory(await dbApi.history(conn.id, 50));
    } catch {
      setHistory([]);
    }
  };

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = resultH;
    let h = startH;
    const onMove = (ev: MouseEvent) => {
      h = Math.min(800, Math.max(100, startH - (ev.clientY - startY)));
      setResultH(h);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      localStorage.setItem("qimen.db.resultH", String(h));
    };
    document.body.style.cursor = "row-resize";
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const cur = sets[activeSet];

  return (
    <div className="flex h-full min-h-0 flex-col" data-query-tab>
      <div className="flex h-[30px] shrink-0 items-center gap-1 border-b border-line px-2 text-[12px]">
        <Button variant="primary" disabled={running} onClick={() => run(editor.current?.getRunnable() ?? "")}>
          <Play size={12} /> 执行
        </Button>
        <Button disabled={running} onClick={() => run(editor.current?.getValue() ?? "")}>
          执行全部
        </Button>
        <Button disabled={running} onClick={explain}>
          解释
        </Button>
        <Button
          disabled={!running}
          onClick={() => dbApi.cancel(conn.id).catch((e) => onError(errorMessage(e)))}
        >
          <Square size={11} /> 停止
        </Button>
        <span className="mx-1 h-4 w-px bg-line" />
        <span className="text-[11px] text-muted">最多</span>
        <span className="w-24">
          <Select value={String(limit)} onChange={(v) => setLimit(Number(v))} options={PAGE_SIZES.map((n) => ({ value: String(n), label: `${n} 行` }))} />
        </span>
        <span className="flex-1" />
        {schema && <span className="font-mono text-[11px] text-muted">{schema}</span>}
        <Favorites connId={conn.id} getSql={() => editor.current?.getValue() ?? ""} onLoad={(sql) => editor.current?.setValue(sql)} />
        <DropdownMenu.Root onOpenChange={(o) => o && loadHistory()}>
          <DropdownMenu.Trigger asChild>
            <button className="rounded p-1 text-muted hover:bg-hover" title="查询历史" aria-label="查询历史">
              <History size={14} />
            </button>
          </DropdownMenu.Trigger>
          <DropdownMenu.Portal>
            <DropdownMenu.Content align="end" className="max-h-[360px] w-[460px] overflow-auto rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg">
              {history.length === 0 && <div className="px-2 py-1 text-muted">没有历史</div>}
              {history.map((h) => (
                <DropdownMenu.Item
                  key={h.id}
                  className="cursor-default rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white"
                  onSelect={() => editor.current?.setValue(h.sql)}
                >
                  <div className="truncate font-mono">{h.sql}</div>
                  <div className="text-[10px] opacity-70">
                    {new Date(h.createdAt).toLocaleString()} · {h.ok ? `${h.rows ?? 0} 行 · ${h.elapsedMs} ms` : "失败"}
                  </div>
                </DropdownMenu.Item>
              ))}
              {history.length > 0 && (
                <>
                  <DropdownMenu.Separator className="my-1 h-px bg-line" />
                  <DropdownMenu.Item
                    className="cursor-default rounded px-2 py-1 text-danger outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white"
                    onSelect={() => dbApi.historyClear(conn.id).then(() => setHistory([]))}
                  >
                    清空历史
                  </DropdownMenu.Item>
                </>
              )}
            </DropdownMenu.Content>
          </DropdownMenu.Portal>
        </DropdownMenu.Root>
      </div>

      <div className="min-h-0 flex-1">
        <SqlEditor ref={editor} kind={conn.kind} schema={hint} onRun={(s) => run(s)} />
      </div>

      <div role="separator" aria-orientation="horizontal" aria-label="调整结果区高度" className="h-1 shrink-0 cursor-row-resize border-t border-line hover:bg-accent/40" onMouseDown={startResize} />

      <div className="flex shrink-0 flex-col" style={{ height: resultH }}>
        <div className="flex h-[26px] shrink-0 items-center gap-1 border-b border-line bg-panel px-2 text-[11px]" data-result-bar>
          {sets.map((s, i) => (
            <button
              key={i}
              className={`rounded px-2 py-0.5 ${i === activeSet ? "bg-selected" : "text-muted hover:bg-hover"} ${s.error ? "text-danger" : ""}`}
              onClick={() => setActiveSet(i)}
              title={s.statement}
            >
              {s.error ? "错误" : s.columns.length ? `结果 ${i + 1}` : `消息 ${i + 1}`}
            </button>
          ))}
          <span className="flex-1" />
          {cur && !cur.error && cur.columns.length > 0 && !running && (
            <ExportButton connId={conn.id} source={{ type: "rows", name: "result", columns: cur.columns, rows: cur.rows, truncated: cur.truncated }} />
          )}
          {running && (
            <span className="flex items-center gap-1 text-muted">
              <Loader2 size={11} className="animate-spin" /> 执行中…
            </span>
          )}
          {cur && !running && (
            <span className="text-muted" data-result-status>
              {cur.error
                ? ""
                : cur.columns.length
                  ? `${cur.rows.length} 行${cur.truncated ? `（只取了前 ${cur.rows.length} 行）` : ""} · ${cur.elapsedMs} ms`
                  : `影响 ${cur.affected ?? 0} 行 · ${cur.elapsedMs} ms`}
            </span>
          )}
        </div>
        <div className="min-h-0 flex-1">
          {cur?.error ? (
            <div className="selectable p-3 font-mono text-[12px] whitespace-pre-wrap text-danger" data-result-error>
              {cur.error}
              <div className="mt-2 text-[11px] text-muted">{cur.statement}</div>
            </div>
          ) : cur && cur.columns.length ? (
            <DataGrid columns={cur.columns} rows={cur.rows} emptyText="查询没有返回行" />
          ) : cur ? (
            <div className="p-3 text-[12px] text-muted">
              执行成功，影响 {cur.affected ?? 0} 行。<div className="mt-1 font-mono text-[11px]">{cur.statement}</div>
            </div>
          ) : (
            <div className="p-3 text-[12px] text-muted">结果会显示在这里</div>
          )}
        </div>
      </div>

      {confirm && (
        <ConfirmDialog
          open
          title="生产环境：确认执行危险语句"
          message={
            <>
              {confirm.reason}
              <pre className="mt-2 max-h-48 overflow-auto rounded bg-panel p-2 font-mono text-[12px] whitespace-pre-wrap">{confirm.sql}</pre>
            </>
          }
          confirmText="执行"
          onClose={() => setConfirm(null)}
          onConfirm={async () => {
            const s = confirm.sql;
            setConfirm(null);
            await run(s, true);
          }}
        />
      )}
    </div>
  );
}
