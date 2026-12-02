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
  Loader2,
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

import { Button, ConfirmDialog, Select, TextInput } from "../../components/ui";
import {
  dbApi,
  errorMessage,
  type AppError,
  type Connection,
  type DbFilter,
  type DbFilterOp,
  type DbHistoryItem,
  type DbResultSet,
  type DbSchema,
  type DbServerInfo,
  type DbSort,
  type DbTable,
  type DbTablePage,
} from "../../lib/ipc";
import { PromptHost } from "../ssh/PromptDialogs";
import { DataGrid, copyText } from "./DataGrid";
import { SqlEditor, type SqlEditorHandle, type SqlSchemaHint } from "./SqlEditor";
import { StructureView } from "./StructureView";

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
  | { id: string; type: "table"; schema: string; table: string; view: "data" | "structure"; title: string }
  | { id: string; type: "query"; schema: string | null; title: string };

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

  const openTable = (schema: string, table: string, view: "data" | "structure" = "data") => {
    const existing = tabs.find((t) => t.type === "table" && t.schema === schema && t.table === table);
    if (existing && existing.type === "table") {
      setTabs((ts) => ts.map((t) => (t.id === existing.id ? { ...t, view } : t)));
      setActiveTab(existing.id);
      return;
    }
    const t: InnerTab = { id: nid(), type: "table", schema, table, view, title: table };
    setTabs((ts) => [...ts, t]);
    setActiveTab(t.id);
  };

  const openQuery = (schema: string | null) => {
    const n = tabs.filter((t) => t.type === "query").length + 1;
    const t: InnerTab = { id: nid(), type: "query", schema, title: `查询 ${n}` };
    setTabs((ts) => [...ts, t]);
    setActiveTab(t.id);
  };

  const closeTab = (id: string) => {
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
              className="flex h-[24px] cursor-default items-center gap-1 px-2 text-[12px] select-none hover:bg-hover"
              onClick={() => toggleSchema(s.name)}
            >
              {open ? <ChevronDown size={13} className="shrink-0 text-muted" /> : <ChevronRight size={13} className="shrink-0 text-muted" />}
              <Database size={13} className={`shrink-0 ${s.isSystem ? "text-muted" : "text-accent"}`} />
              <span className={`truncate ${s.isSystem ? "text-muted" : ""} ${info?.currentSchema === s.name ? "font-semibold" : ""}`}>{s.name}</span>
              {Array.isArray(list) && <span className="ml-auto text-[10px] text-muted">{list.length}</span>}
              {list === "loading" && <Loader2 size={12} className="ml-auto animate-spin text-muted" />}
            </div>
          </ContextMenu.Trigger>
          <ContextMenu.Portal>
            <ContextMenu.Content className={menuCls}>
              <MenuItem onSelect={() => openQuery(s.name)}>
                <FileCode2 size={12} /> 在此库新建查询
              </MenuItem>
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
                      onDoubleClick={() => openTable(s.name, t.name)}
                      onKeyDown={(e) => e.key === "Enter" && openTable(s.name, t.name)}
                    >
                      {t.kind === "view" ? <Eye size={13} className="shrink-0 text-muted" /> : <Table2 size={13} className="shrink-0 text-muted" />}
                      <span className="truncate font-mono">{t.name}</span>
                      {t.comment && <span className="truncate text-[11px] text-muted">{t.comment}</span>}
                      <span className="ml-auto shrink-0 text-[10px] text-muted">{fmtRows(t.rows)}</span>
                    </div>
                  </ContextMenu.Trigger>
                  <ContextMenu.Portal>
                    <ContextMenu.Content className={menuCls}>
                      <MenuItem onSelect={() => openTable(s.name, t.name, "data")}>
                        <Table2 size={12} /> 打开数据
                      </MenuItem>
                      <MenuItem onSelect={() => openTable(s.name, t.name, "structure")}>
                        <FileCode2 size={12} /> 查看结构
                      </MenuItem>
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
                title={t.type === "table" ? `${t.schema}.${t.table}` : t.title}
              >
                {t.type === "table" ? <Table2 size={12} className="shrink-0 text-muted" /> : <FileCode2 size={12} className="shrink-0 text-muted" />}
                <span className="min-w-0 truncate">{t.title}</span>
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
                    onView={(v) => setTabs((ts) => ts.map((x) => (x.id === t.id ? { ...x, view: v } : x)))}
                    onColumns={(cols) => setColumnCache((c) => ({ ...c, [`${t.schema}.${t.table}`]: cols }))}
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
    </div>
  );
}

// ---------------- 表数据 / 结构 ----------------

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
  onView,
  onColumns,
}: {
  connId: string;
  tab: Extract<InnerTab, { type: "table" }>;
  protectedConn: boolean;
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
  const reqKey = JSON.stringify([sort, filters, pageSize, page, withCount, tick]);
  const [res, setRes] = useState<{ key: string; page?: DbTablePage; error?: string } | null>(null);
  // 父组件每次渲染都会传新的回调；放进 ref 里，避免成为请求 effect 的依赖
  const onColumnsRef = useRef(onColumns);
  useEffect(() => {
    onColumnsRef.current = onColumns;
  });

  useEffect(() => {
    if (tab.view !== "data") return;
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

  const rows = set?.rows ?? [];
  const from = page * pageSize + 1;
  const to = page * pageSize + rows.length;
  const hasNext = set?.truncated ?? false;

  const applyFilters = () => {
    setFilters(draftFilters.filter((f) => f.column && (OPS.find((o) => o.value === f.op)?.needsValue === false || (f.value ?? "") !== "")));
    setPage(0);
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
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
            <button
              className={`rounded px-2 py-0.5 text-[11px] ${draftFilters.length ? "text-accent" : "text-muted"} hover:bg-hover`}
              onClick={() => setDraftFilters((d) => (d.length ? d : [{ column: set?.columns[0]?.name ?? "", op: "=", value: "" }]))}
            >
              筛选{filters.length ? `（${filters.length}）` : ""}
            </button>
            <button className="rounded p-1 text-muted hover:bg-hover" title="刷新" aria-label="刷新数据" onClick={load} disabled={loading}>
              <RefreshCw size={13} className={loading ? "animate-spin" : ""} />
            </button>
          </>
        )}
      </div>

      {tab.view === "structure" ? (
        <StructureView connId={connId} schema={tab.schema} table={tab.table} />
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
                <Button variant="primary" onClick={applyFilters}>
                  应用
                </Button>
                <Button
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
          <div className="min-h-0 flex-1">
            {set ? (
              <DataGrid
                columns={set.columns}
                rows={rows}
                sort={sort}
                onSort={(s) => {
                  setSort(s);
                  setPage(0);
                }}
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
            <Button disabled={page === 0 || loading} onClick={() => setPage((p) => Math.max(0, p - 1))}>
              上一页
            </Button>
            <Button disabled={!hasNext || loading} onClick={() => setPage((p) => p + 1)}>
              下一页
            </Button>
            <span data-range>
              {rows.length ? `第 ${from}–${to} 行` : "0 行"}
              {total != null ? `，共 ${total.toLocaleString()} 行` : ""}
            </span>
            <span className="flex-1" />
            <label className="flex items-center gap-1">
              <input type="checkbox" checked={withCount} onChange={(e) => setWithCount(e.target.checked)} /> 统计总数
            </label>
            <span className="w-24">
              <Select
                value={String(pageSize)}
                onChange={(v) => {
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
