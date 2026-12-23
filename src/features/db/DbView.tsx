import * as ContextMenu from "@radix-ui/react-context-menu";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import {
  ChevronDown,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Copy,
  Database,
  Eraser,
  Eye,
  FileCode2,
  FileDown,
  FileUp,
  History,
  LayoutList,
  Loader2,
  PencilRuler,
  PenLine,
  Play,
  Plus,
  RefreshCw,
  Search,
  ShieldAlert,
  Square,
  Table2,
  Trash2,
  Unplug,
  X,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";

import { Button, ConfirmDialog, Modal, Select, TextInput } from "../../components/ui";
import {
  dbApi,
  errorMessage,
  isConnectionLost,
  type AppError,
  type Connection,
  type ConnectionKind,
  type DbCell,
  type DbColumn,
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
import { setCloseGuard } from "../../stores/tabs";
import { PromptHost } from "../ssh/PromptDialogs";
import { ActivityContext, useActivity, type Activity, type ActivityHub } from "./activity";
import { DataGrid, cellText, copyText, type GridEditing } from "./DataGrid";
import { canPickSchema, qualified, selectSample, databaseOfUse } from "./dialect";
import { statementsIn } from "./statements";
import { Favorites } from "./Favorites";
import { CreateDatabaseDialog, DropDatabaseDialog, TableOpDialog, namespaceLabel, type TableOpKind } from "./Manage";
import { ObjectList } from "./ObjectList";
import { SqlEditor, type SqlEditorHandle, type SqlSchemaHint } from "./SqlEditor";
import { DumpDialog, RunSqlFileDialog } from "./SqlFile";
import { StructureView } from "./StructureView";
import { TableDesigner } from "./TableDesigner";
import { ExportButton, ImportButton } from "./Transfer";

const TREE_WIDTH_KEY = "qimen.db.treeWidth";
/** 连接闲着的时候多久发一次保活（防火墙、SSH 隧道、服务器的空闲超时都会掐掉闲着的连接） */
const KEEPALIVE_MS = 240_000;
/** ClickHouse 走 HTTP、SQLite 是本地文件，用不着保活 */
const KEEPALIVE_KINDS: ConnectionKind[] = ["mysql", "postgres", "kingbase", "sql_server"];
/** 搜索表的时候，没读过表名的库不超过这个数就自动读进来 */
const SEARCH_LOAD_MAX = 30;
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

/** 开着的对话框（新建 / 删除库、表上的操作） */
type DbDialog =
  | { type: "createDb" }
  | { type: "dropDb"; name: string }
  | { type: "tableOp"; schema: string; table: string; kind: "table" | "view"; op: TableOpKind };

/**
 * 转储、运行 SQL 文件的对话框。和上面的分开放：它们的任务可以「放到后台」接着跑，这时候还能再开别的对话框——
 * 混在一起的话，一开别的，后台那个的对话框就被换掉了（任务没人管了）
 */
type JobDialog =
  | { key: string; type: "dump"; schema: string; /** 有值 = 只转储这几张表 */ only?: string[] }
  | { key: string; type: "runFile"; schema: string | null };

let seq = 0;
const nid = () => `db-${Date.now().toString(36)}-${++seq}`;

/** 连接设置里会影响「怎么连、连上之后能做什么」的那几项（名字、分组、排序不算） */
const settingsOf = (c: Connection) => JSON.stringify([c.kind, c.host, c.port, c.username, c.tunnelId, c.env, c.options]);

export function DbView({ conn, active, tabId }: { conn: Connection; active: boolean; tabId?: string }) {
  const [status, setStatus] = useState<"connecting" | "ready" | "error">("connecting");
  const [info, setInfo] = useState<DbServerInfo | null>(null);
  /** MySQL 的会话开着 NO_BACKSLASH_ESCAPES（连上时问到的；用户在查询页里改了 sql_mode 之后再问一次） */
  const [nbe, setNbe] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [schemas, setSchemas] = useState<DbSchema[]>([]);
  const [tables, setTables] = useState<Record<string, DbTable[] | "loading">>({});
  /** 表列表读不出来的库：原因。对象列表页、树里靠它说明并给「重试」（原来一直停在「读取中…」） */
  const [tableErrors, setTableErrors] = useState<Record<string, string>>({});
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
  /** 里面的 SQL 还没执行过、也没收藏的查询标签（关闭前要问一句：关掉就找不回来了） */
  const [draftTabs, setDraftTabs] = useState<Set<string>>(new Set());
  const [closeAsk, setCloseAsk] = useState<string | null>(null);
  /** 打开着的表设计器；table 为空 = 新建表 */
  const [designer, setDesigner] = useState<{ schema: string; table: string | null } | null>(null);
  /** 表结构改过的次数：变了就让结构页和数据页重新读 */
  const [structVersion, setStructVersion] = useState(0);
  const [dialog, setDialog] = useState<DbDialog | null>(null);
  const [jobDialogs, setJobDialogs] = useState<JobDialog[]>([]);
  // 这条连接上正在进行的事（见 activity.ts）
  const [acts, setActs] = useState<Record<string, Activity>>({});
  const actSeq = useRef(0);
  const setAct = useCallback((key: string, a: Omit<Activity, "seq"> | null) => {
    const seq = ++actSeq.current;
    setActs((m) => {
      if (a === null) {
        if (!(key in m)) return m;
        const n = { ...m };
        delete n[key];
        return n;
      }
      return { ...m, [key]: { ...a, seq: m[key]?.seq ?? seq } };
    });
  }, []);
  const hubOf = (scope: string): ActivityHub => ({ scope, all: acts, set: setAct });
  /** 关掉这个范围（小标签的 id；不给 = 整个连接）就会中断的任务叫什么 */
  const jobsIn = (scope?: string) =>
    Object.values(acts)
      .filter((a) => a.job && (scope === undefined || a.scope === scope))
      .sort((x, y) => x.seq - y.seq)
      .map((a) => a.label);
  /** 连接这一层的错误：连不上 / 重新连接失败的原因 */
  const [connError, setConnError] = useState<string | null>(null);
  /** 连上之后又断了：开着的标签都留着，等用户点「重新连接」 */
  const [lost, setLost] = useState(false);
  const [reconnecting, setReconnecting] = useState(false);
  const querySeq = useRef(0);
  const guard = useRef(0);
  // 连上的那一刻连接是怎么设置的。之后在连接设置里改了（去掉只读、换了地址…），这里还是按原来的连着——
  // 原来一点提示都没有：明明去掉了「只读」，这边还是不让改
  const [connectedAs, setConnectedAs] = useState<string | null>(null);
  const settingsNow = settingsOf(conn);
  const settingsRef = useRef(settingsNow);
  useEffect(() => {
    settingsRef.current = settingsNow;
  });

  const markLost = useCallback((e?: unknown) => {
    setLost(true);
    if (e !== undefined) setConnError(errorMessage(e));
  }, []);
  /** 一般的失败显示在上面的红条里；连接断了的归到「重新连接」那条横幅 */
  const fail = useCallback(
    (e: unknown) => {
      if (isConnectionLost(e)) markLost(e);
      else setError(errorMessage(e));
    },
    [markLost],
  );

  const loadSchemas = useCallback(async () => {
    const list = await dbApi.schemas(conn.id);
    setSchemas(list);
    return list;
  }, [conn.id]);

  /** quiet：搜索时顺手读的，读不出来（比如没权限）不弹红条 */
  const loadTables = useCallback(
    async (schema: string, quiet = false) => {
      setTables((t) => ({ ...t, [schema]: "loading" }));
      const forget = (m: Record<string, string>) => {
        if (!(schema in m)) return m;
        const n = { ...m };
        delete n[schema];
        return n;
      };
      setTableErrors(forget);
      try {
        const list = await dbApi.tables(conn.id, schema);
        setTables((t) => ({ ...t, [schema]: list }));
      } catch (e) {
        setTables((t) => {
          const n = { ...t };
          delete n[schema];
          return n;
        });
        setTableErrors((m) => ({ ...m, [schema]: errorMessage(e) }));
        if (isConnectionLost(e)) markLost(e);
        else if (!quiet) setError(errorMessage(e));
      }
    },
    [conn.id, markLost],
  );

  /** 连上（或重新连上）并读库列表。gen 对不上 = 这一次已经过时了（视图卸载了，或者又点了一次） */
  const connectOnce = useCallback(
    async (gen: number): Promise<boolean> => {
      try {
        const i = await dbApi.connect(conn.id);
        if (guard.current !== gen) return false;
        setInfo(i);
        setNbe(!!i.noBackslashEscapes);
        setConnectedAs(settingsRef.current);
        setStatus("ready");
        setLost(false);
        setConnError(null);
        setError(null);
        let list: DbSchema[];
        try {
          list = await loadSchemas();
        } catch (e) {
          if (guard.current === gen) fail(e);
          return true;
        }
        if (guard.current !== gen) return false;
        // 库默认收起；当前库的表列表先后台读好，点开立刻可见，编辑器补全也有数据
        const first = i.currentSchema ?? (list.filter((s) => !s.isSystem).length === 1 ? list.find((s) => !s.isSystem)?.name : undefined);
        if (first) void loadTables(first);
        return true;
      } catch (e) {
        if (guard.current !== gen) return false;
        // 从来没连上过：整个视图是「没连上」；连上过又断了的：标签都留着，原因写在横幅里
        setStatus((st) => (st === "ready" ? st : "error"));
        setConnError(errorMessage(e));
        return false;
      }
    },
    [conn.id, loadSchemas, loadTables, fail],
  );

  useEffect(() => {
    const gen = ++guard.current;
    void connectOnce(gen);
    const g = guard;
    return () => {
      g.current++;
      dbApi.close(conn.id).catch(() => {});
    };
  }, [conn.id, connectOnce]);

  // 保活：连接闲着的时候每隔几分钟发一个最轻的请求，免得被防火墙 / SSH 隧道 / 服务器的空闲超时掐掉；
  // 探到已经断了就直接提示重新连接，不用等到下一次操作才发现
  useEffect(() => {
    if (status !== "ready" || lost || !KEEPALIVE_KINDS.includes(conn.kind)) return;
    let busy = false;
    const timer = window.setInterval(() => {
      if (busy) return;
      busy = true;
      dbApi
        .ping(conn.id)
        .catch((e) => {
          if (isConnectionLost(e)) markLost(e);
        })
        .finally(() => {
          busy = false;
        });
    }, KEEPALIVE_MS);
    return () => window.clearInterval(timer);
  }, [status, lost, conn.id, conn.kind, markLost]);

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
    // 编号只增不减：关掉「查询 1」再新建，不会出现两个「查询 2」
    const t: InnerTab = { id: nid(), type: "query", schema, title: `查询 ${++querySeq.current}` };
    setTabs((ts) => [...ts, t]);
    setActiveTab(t.id);
    // 补全要用这个库的表名
    if (schema && !tables[schema]) void loadTables(schema, true);
  };

  const without = (id: string) => (d: Set<string>) => {
    if (!d.has(id)) return d;
    const n = new Set(d);
    n.delete(id);
    return n;
  };
  /** 关掉会丢东西的标签：表里没提交的修改、查询页里没执行过也没收藏的 SQL */
  const unsaved = (id: string) => dirtyTabs.has(id) || draftTabs.has(id) || jobsIn(id).length > 0;
  const closeTab = (id: string, force = false) => {
    if (!force && unsaved(id)) {
      setActiveTab(id);
      setCloseAsk(id);
      return;
    }
    setDirtyTabs(without(id));
    setDraftTabs(without(id));
    setTabs((ts) => {
      const idx = ts.findIndex((t) => t.id === id);
      const next = ts.filter((t) => t.id !== id);
      if (activeTab === id) setActiveTab(next[idx]?.id ?? next[idx - 1]?.id ?? null);
      return next;
    });
  };

  /** 关掉符合条件的标签（它们指的库 / 表已经没有了），不问「放弃修改」 */
  const closeTabsWhere = (pred: (t: InnerTab) => boolean) => {
    const doomed = tabs.filter(pred).map((t) => t.id);
    if (doomed.length === 0) return;
    const drop = (d: Set<string>) => {
      const n = new Set(d);
      for (const id of doomed) n.delete(id);
      return n;
    };
    setDirtyTabs(drop);
    setDraftTabs(drop);
    setTabs((ts) => ts.filter((t) => !doomed.includes(t.id)));
    if (activeTab && doomed.includes(activeTab)) setActiveTab(tabs.find((t) => !doomed.includes(t.id))?.id ?? null);
  };

  /** 库列表和已经读过的表列表都重新读一遍（建库、删库、跑完 SQL 文件之后）；没有了的库连同它的标签一起收掉 */
  const refreshAll = async () => {
    try {
      const list = await loadSchemas();
      const alive = new Set(list.map((x) => x.name));
      const gone = Object.keys(tables).filter((x) => !alive.has(x));
      if (gone.length > 0) {
        setTables((t) => {
          const n = { ...t };
          for (const x of gone) delete n[x];
          return n;
        });
        setExpanded((e) => {
          const n = new Set(e);
          for (const x of gone) n.delete(x);
          return n;
        });
        closeTabsWhere((t) => t.schema !== null && gone.includes(t.schema));
      }
      for (const x of Object.keys(tables)) if (alive.has(x)) void loadTables(x);
      setStructVersion((v) => v + 1);
      setColumnCache({});
    } catch (e) {
      fail(e);
    }
  };

  // 有没提交的表格修改时，关整个连接标签（点叉、⌘W、右键关闭）之前要问一句
  const dirtyCount = dirtyTabs.size;
  const draftCount = draftTabs.size;
  const jobText = jobsIn().join("」「");
  useEffect(() => {
    if (!tabId) return;
    const lose = [dirtyCount > 0 ? `${dirtyCount} 张表的修改还没提交` : "", draftCount > 0 ? `${draftCount} 个查询页的 SQL 还没执行过也没收藏` : ""].filter(Boolean);
    const text = jobText
      ? lose.length > 0
        ? `「${conn.name}」里「${jobText}」还在进行，另外有 ${lose.join("、")}。关闭会中断正在进行的任务，没提交的修改、没存的 SQL 也会丢失。确定关闭吗？`
        : `「${conn.name}」里「${jobText}」还在进行，关闭会中断它。确定关闭吗？`
      : dirtyCount > 0 && draftCount > 0
        ? `「${conn.name}」里有 ${dirtyCount} 张表的修改还没提交、${draftCount} 个查询页的 SQL 还没执行过也没收藏，关闭后这些都会丢失（数据库里的数据不受影响）。确定关闭吗？`
        : dirtyCount > 0
          ? `「${conn.name}」里有 ${dirtyCount} 张表的修改还没提交，关闭后这些修改会丢失（数据库里的数据不受影响）。确定关闭吗？`
          : draftCount > 0
            ? `「${conn.name}」里有 ${draftCount} 个查询页的 SQL 还没执行过、也没收藏，关闭后就找不回来了。确定关闭吗？`
            : null;
    setCloseGuard(tabId, text ? () => text : null);
    return () => setCloseGuard(tabId, null);
  }, [tabId, dirtyCount, draftCount, jobText, conn.name]);

  // ⌘W：先关里面当前的小标签（走它自己的「放弃未提交的修改？」），里面没有了才轮到整个连接标签
  const closeInner = useRef<() => boolean>(() => false);
  useEffect(() => {
    closeInner.current = () => {
      if (!activeTab) return false;
      closeTab(activeTab);
      return true;
    };
  });
  useEffect(() => {
    if (!active) return;
    const on = (e: Event) => {
      if (closeInner.current()) e.preventDefault();
    };
    window.addEventListener("qimen:close-inner", on);
    return () => window.removeEventListener("qimen:close-inner", on);
  }, [active]);

  /** 对象树上那一层的叫法：数据库 / 模式 */
  const ns = namespaceLabel(conn.kind);
  // SQLite 一个文件就是一个库，没有「新建数据库」
  const canManageNs = conn.kind !== "sqlite" && !info?.readOnly;
  const openDump = (schema: string, only?: string[]) => {
    if (!tables[schema]) void loadTables(schema);
    setJobDialogs((l) => [...l, { key: nid(), type: "dump", schema, only }]);
  };
  const openRunFile = (schema: string | null) => setJobDialogs((l) => [...l, { key: nid(), type: "runFile", schema }]);
  const closeJobDialog = (key: string) => setJobDialogs((l) => l.filter((x) => x.key !== key));

  /** 新开的查询页、运行 SQL 文件默认用哪个库：正在看的那个 > 连接的当前库 > 只有一个库时就是它 */
  const defaultSchema = (): string | null => {
    const cur = tabs.find((t) => t.id === activeTab);
    if (cur?.schema) return cur.schema;
    if (info?.currentSchema) return info.currentSchema;
    const user = schemas.filter((x) => !x.isSystem);
    return user.length === 1 ? user[0].name : null;
  };

  const reconnect = async () => {
    if (reconnecting) return;
    setReconnecting(true);
    const gen = ++guard.current;
    const ok = await connectOnce(gen);
    if (guard.current !== gen) return;
    setReconnecting(false);
    if (ok) {
      // 读过的表列表、开着的数据页和结构页都重新读一遍
      for (const x of Object.keys(tables)) void loadTables(x, true);
      setStructVersion((v) => v + 1);
    }
  };

  /** 一次关几个标签。有未提交修改的先留着（切过去问一句），其余的直接关；keep = 关完之后停在哪个标签上 */
  const closeTabs = (ids: string[], keep?: string) => {
    if (ids.length === 0) return;
    const hold = ids.filter(unsaved);
    const gone = ids.filter((id) => !unsaved(id));
    if (gone.length > 0) {
      const alive = (t: InnerTab) => !gone.includes(t.id);
      const idx = tabs.findIndex((t) => t.id === activeTab);
      setTabs((ts) => ts.filter(alive));
      if (keep) setActiveTab(keep);
      else if (activeTab && gone.includes(activeTab)) setActiveTab((tabs.slice(idx + 1).find(alive) ?? [...tabs.slice(0, Math.max(idx, 0))].reverse().find(alive))?.id ?? null);
    }
    if (hold.length > 0) {
      setActiveTab(hold[0]);
      setCloseAsk(hold[0]);
    }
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
  /** 还没读过表名的库（搜索搜不到它们里面的表） */
  const unloaded = visibleSchemas.filter((s) => !tables[s.name]);
  const current = tabs.find((t) => t.id === activeTab) ?? null;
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
    const list = tables[s.name];
    // 表名或注释里带着搜的字
    const items = Array.isArray(list) ? list.filter((t) => !q || t.name.toLowerCase().includes(q) || (t.comment ?? "").toLowerCase().includes(q)) : [];
    if (q && Array.isArray(list) && items.length === 0 && !s.name.toLowerCase().includes(q)) return null;
    // 搜索时有命中的库自动展开：不然搜到了也看不见
    const open = expanded.has(s.name) || (q !== "" && items.length > 0);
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
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  toggleSchema(s.name);
                }
              }}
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
              <ContextMenu.Separator className="my-1 h-px bg-line" />
              <MenuItem onSelect={() => openDump(s.name)}>
                <FileDown size={12} /> 转储 SQL 文件…
              </MenuItem>
              {!info?.readOnly && (
                <MenuItem onSelect={() => openRunFile(s.name)}>
                  <FileUp size={12} /> 运行 SQL 文件…
                </MenuItem>
              )}
              {canManageNs && (
                <>
                  <ContextMenu.Separator className="my-1 h-px bg-line" />
                  <MenuItem onSelect={() => setDialog({ type: "createDb" })}>
                    <Plus size={12} /> 新建{ns}…
                  </MenuItem>
                  {!s.isSystem && (
                    <MenuItem danger onSelect={() => setDialog({ type: "dropDb", name: s.name })}>
                      <Trash2 size={12} /> 删除{ns}…
                    </MenuItem>
                  )}
                </>
              )}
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
                      aria-current={current?.type === "table" && current.schema === s.name && current.table === t.name ? "true" : undefined}
                      className={`flex h-[24px] cursor-default items-center gap-1.5 pr-2 pl-7 text-[12px] select-none hover:bg-hover ${
                        current?.type === "table" && current.schema === s.name && current.table === t.name ? "bg-selected" : ""
                      }`}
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
                      <MenuItem onSelect={() => copyText(selectSample(conn.kind, s.name, t.name))}>复制 SELECT 语句</MenuItem>
                      <ContextMenu.Separator className="my-1 h-px bg-line" />
                      <MenuItem onSelect={() => openDump(s.name, [t.name])}>
                        <FileDown size={12} /> 转储 SQL 文件…
                      </MenuItem>
                      {!info?.readOnly && (
                        <>
                          <ContextMenu.Separator className="my-1 h-px bg-line" />
                          <MenuItem onSelect={() => setDialog({ type: "tableOp", schema: s.name, table: t.name, kind: t.kind, op: "rename" })}>
                            <PenLine size={12} /> 重命名…
                          </MenuItem>
                          {t.kind === "table" && (
                            <MenuItem danger onSelect={() => setDialog({ type: "tableOp", schema: s.name, table: t.name, kind: t.kind, op: "truncate" })}>
                              <Eraser size={12} /> 清空表…
                            </MenuItem>
                          )}
                          <MenuItem danger onSelect={() => setDialog({ type: "tableOp", schema: s.name, table: t.name, kind: t.kind, op: "drop" })}>
                            <Trash2 size={12} /> 删除{t.kind === "view" ? "视图" : "表"}…
                          </MenuItem>
                        </>
                      )}
                    </ContextMenu.Content>
                  </ContextMenu.Portal>
                </ContextMenu.Root>
              ))
            : list === "loading" && <div className="py-1 pl-7 text-[11px] text-muted">读取中…</div>)}
        {open && Array.isArray(list) && list.length === 0 && <div className="py-1 pl-7 text-[11px] text-muted">空库</div>}
      </div>
    );
  };

  return (
    <div className="flex h-full flex-col bg-bg">
      {/* 顶栏 */}
      <div className="flex h-[34px] shrink-0 items-center gap-2 border-b border-line px-2 text-[12px]">
        <span className={`h-2 w-2 shrink-0 rounded-full ${status === "connecting" || reconnecting ? "animate-pulse bg-amber-500" : status === "ready" && !lost ? "bg-green-500" : "bg-red-500"}`} />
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
        {!info?.readOnly && (
          <Button disabled={status !== "ready"} onClick={() => openRunFile(defaultSchema())}>
            <FileUp size={13} /> 运行 SQL 文件
          </Button>
        )}
        <Button disabled={status !== "ready"} onClick={() => openQuery(defaultSchema())}>
          <Plus size={13} /> 新建查询
        </Button>
        <button
          className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50"
          title="刷新库列表"
          aria-label="刷新库列表"
          disabled={status !== "ready"}
          onClick={() => {
            loadSchemas().catch(fail);
            for (const s of expanded) loadTables(s);
          }}
        >
          <RefreshCw size={14} />
        </button>
      </div>

      {lost && status === "ready" && (
        <div className="flex items-center gap-2 border-b border-line bg-amber-400/20 px-3 py-1.5 text-[12px] text-amber-900" data-db-lost>
          <Unplug size={13} className="shrink-0" />
          <span className="selectable min-w-0 flex-1">
            和服务器的连接断开了{connError ? `：${connError.replace(/[。.]\s*$/, "")}` : ""}。开着的标签和写了一半的 SQL 都还在，重新连上接着用。
          </span>
          <Button variant="primary" disabled={reconnecting} onClick={() => void reconnect()}>
            {reconnecting ? "正在连接…" : "重新连接"}
          </Button>
        </div>
      )}
      {status === "ready" && !lost && connectedAs !== null && connectedAs !== settingsNow && (
        <div className="flex items-center gap-2 border-b border-line bg-accent/10 px-3 py-1.5 text-[12px]" data-db-stale>
          <span className="min-w-0 flex-1">这个连接的设置改过了，这里还是按改之前的设置连着的（只读、生产环境、地址、账号都还是原来的）。重新连接之后才按新的来，开着的标签都留着。</span>
          <Button variant="primary" disabled={reconnecting} onClick={() => void reconnect()}>
            {reconnecting ? "正在连接…" : "重新连接"}
          </Button>
        </div>
      )}
      {error && (
        <div className="flex items-start gap-2 border-b border-line bg-red-500/10 px-3 py-1 text-[12px] text-danger" data-db-error>
          <span className="selectable line-clamp-3 min-w-0 flex-1 break-words whitespace-pre-wrap" title={error}>
            {error}
          </span>
          <button className="mt-0.5 shrink-0" onClick={() => setError(null)} aria-label="关闭提示">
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
                onChange={(e) => {
                  const v = e.target.value;
                  setSearch(v);
                  // 没读过表名的库搜不到：开始搜的时候把它们读进来（库特别多的服务器不一次全读，列表下面有提示）
                  if (v.trim() && unloaded.length <= SEARCH_LOAD_MAX) for (const x of unloaded) void loadTables(x.name, true);
                }}
                placeholder="搜索表"
                spellCheck={false}
                className="h-6 w-full rounded border border-line bg-bg pr-2 pl-7 text-[12px] outline-none focus:border-accent"
              />
            </div>
            {canManageNs && (
              <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50" title={`新建${ns}`} aria-label={`新建${ns}`} disabled={status !== "ready"} onClick={() => setDialog({ type: "createDb" })}>
                <Plus size={13} />
              </button>
            )}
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
            {status === "ready" && q && unloaded.length > 0 && (
              <div className="px-3 py-1.5 text-[11px] leading-relaxed text-muted" data-search-partial>
                还有 {unloaded.length} 个{ns}没读过表名，搜不到它们里面的表。
                <button className="text-accent hover:underline" onClick={() => unloaded.forEach((x) => void loadTables(x.name, true))}>
                  都读进来
                </button>
              </div>
            )}
          </div>
        </div>

        <div role="separator" aria-orientation="vertical" aria-label="调整对象树宽度" className="w-1 shrink-0 cursor-col-resize border-r border-line hover:bg-accent/40" onMouseDown={startResize} />

        {/* 右侧：内部标签 */}
        <div className="flex min-w-0 flex-1 flex-col">
          {/* 不显示滚动条（一共 30 像素高，滚动条会盖住标签的下半截），滚轮直接左右滚——和外面的标签栏一个做法 */}
          <div
            className="flex h-[30px] shrink-0 items-end overflow-x-auto border-b border-line bg-panel [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
            role="tablist"
            aria-label="数据库标签"
            onWheel={(e) => {
              if (e.deltaY !== 0 && e.deltaX === 0) e.currentTarget.scrollLeft += e.deltaY;
            }}
          >
            {tabs.map((t, ti) => (
              <ContextMenu.Root key={t.id}>
                <ContextMenu.Trigger asChild>
              <div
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
                {draftTabs.has(t.id) && <span className="h-1.5 w-1.5 shrink-0 rounded-full border border-muted" title="里面的 SQL 还没执行过、也没收藏（关掉就找不回来了）" data-tab-draft />}
                <button
                  className={`absolute top-1/2 right-1 -translate-y-1/2 rounded p-0.5 hover:bg-hover ${t.id === activeTab ? "" : "hidden group-hover:block"}`}
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={() => closeTab(t.id)}
                  aria-label="关闭"
                >
                  <X size={11} />
                </button>
              </div>
                </ContextMenu.Trigger>
                <ContextMenu.Portal>
                  <ContextMenu.Content className={menuCls}>
                    <MenuItem onSelect={() => closeTab(t.id)}>关闭</MenuItem>
                    {tabs.length > 1 && <MenuItem onSelect={() => closeTabs(tabs.filter((x) => x.id !== t.id).map((x) => x.id), t.id)}>关闭其他</MenuItem>}
                    {ti < tabs.length - 1 && <MenuItem onSelect={() => closeTabs(tabs.slice(ti + 1).map((x) => x.id))}>关闭右侧</MenuItem>}
                    {tabs.length > 1 && <MenuItem onSelect={() => closeTabs(tabs.map((x) => x.id))}>关闭全部</MenuItem>}
                  </ContextMenu.Content>
                </ContextMenu.Portal>
              </ContextMenu.Root>
            ))}
          </div>
          <div className="relative min-h-0 flex-1">
            {tabs.map((t) => (
              // 当前的小标签不写 visible（让它跟着外层走）：写死的话，整个连接标签藏到后面时它照样显示，
              // 表头（粘在顶上、带 z-index）会透到别的连接的界面上来
              <div key={t.id} className="absolute inset-0 flex flex-col" style={{ visibility: t.id === activeTab ? undefined : "hidden" }}>
                <ActivityContext.Provider value={hubOf(t.id)}>
                {t.type === "table" ? (
                  <TableTab
                    connId={conn.id}
                    kind={conn.kind}
                    onLost={markLost}
                    tab={t}
                    protectedConn={!!info?.protected}
                    readOnly={!!info?.readOnly}
                    noBackslash={nbe}
                    structVersion={structVersion}
                    estRows={Array.isArray(tables[t.schema]) ? ((tables[t.schema] as DbTable[]).find((x) => x.name === t.table)?.rows ?? null) : null}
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
                    error={tableErrors[t.schema]}
                    readOnly={!!info?.readOnly}
                    onOpen={(tb, view) => openTable(t.schema, tb.name, view, tb.kind)}
                    onDesign={(tb) => setDesigner({ schema: t.schema, table: tb.name })}
                    onCreate={() => setDesigner({ schema: t.schema, table: null })}
                    onRefresh={() => loadTables(t.schema)}
                    onDump={(only) => openDump(t.schema, only ? [only] : undefined)}
                    onRunFile={() => openRunFile(t.schema)}
                    onTableOp={(tb, op) => setDialog({ type: "tableOp", schema: t.schema, table: tb.name, kind: tb.kind, op })}
                  />
                ) : (
                  <QueryTab
                    conn={conn}
                    schema={t.schema}
                    schemas={schemas}
                    hint={schemaHint(t.schema)}
                    visible={t.id === activeTab && active}
                    noBackslash={nbe}
                    onNoBackslash={setNbe}
                    onError={setError}
                    onLost={markLost}
                    onSchema={(sc) => {
                      setTabs((ts) => ts.map((x) => (x.id === t.id && x.type === "query" ? { ...x, schema: sc } : x)));
                      if (sc && !tables[sc]) void loadTables(sc, true);
                    }}
                    onDraft={(draft) =>
                      setDraftTabs((d) => {
                        if (d.has(t.id) === draft) return d;
                        const n = new Set(d);
                        if (draft) n.add(t.id);
                        else n.delete(t.id);
                        return n;
                      })
                    }
                    title={t.title}
                  />
                )}
                </ActivityContext.Provider>
              </div>
            ))}
            {!current && status === "ready" && (
              <div className="flex h-full items-center justify-center text-[12px] text-muted">在左侧双击一张表，或新建查询</div>
            )}
            {status === "error" && (
              <div className="flex h-full flex-col items-center justify-center gap-3 px-8 text-center text-[12px]" data-db-connect-error>
                <Unplug size={22} className="text-danger" />
                <div className="text-[13px] font-medium">没有连上「{conn.name}」</div>
                {connError && <div className="selectable max-w-[560px] break-words whitespace-pre-wrap text-danger">{connError}</div>}
                <Button variant="primary" disabled={reconnecting} onClick={() => void reconnect()}>
                  {reconnecting ? "正在连接…" : "重新连接"}
                </Button>
                <div className="max-w-[560px] text-[11px] leading-relaxed text-muted">地址、账号或密码不对的话：在左边的连接上点右键 →「编辑」，改好保存，再回来点「重新连接」。</div>
              </div>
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
          onChanged={() => {
            setStructVersion((v) => v + 1);
            void loadTables(designer.schema);
          }}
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
      {dialog?.type === "createDb" && (
        <CreateDatabaseDialog
          connId={conn.id}
          onClose={() => setDialog(null)}
          onDone={() => {
            setDialog(null);
            void refreshAll();
          }}
        />
      )}
      {dialog?.type === "dropDb" && (
        <DropDatabaseDialog
          connId={conn.id}
          name={dialog.name}
          label={ns}
          protectedConn={!!info?.protected}
          onClose={() => setDialog(null)}
          onDone={() => {
            setDialog(null);
            void refreshAll();
          }}
        />
      )}
      {dialog?.type === "tableOp" && (
        <TableOpDialog
          connId={conn.id}
          schema={dialog.schema}
          table={dialog.table}
          kind={dialog.kind}
          op={dialog.op}
          protectedConn={!!info?.protected}
          onClose={() => setDialog(null)}
          onDone={() => {
            const { schema, table, op } = dialog;
            setDialog(null);
            // 表没了 / 改名了：指着旧名字的标签关掉；清空的话让开着的数据页重新读
            if (op !== "truncate") closeTabsWhere((t) => t.type === "table" && t.schema === schema && t.table === table);
            setColumnCache((c) => {
              const n = { ...c };
              delete n[`${schema}.${table}`];
              return n;
            });
            setStructVersion((v) => v + 1);
            void loadTables(schema);
          }}
        />
      )}
      <ActivityContext.Provider value={hubOf("conn")}>
        {jobDialogs.map((d) =>
          d.type === "dump" ? (
            <DumpDialog
              key={d.key}
              connId={conn.id}
              kind={conn.kind}
              schema={d.schema}
              only={d.only}
              tables={Array.isArray(tables[d.schema]) ? (tables[d.schema] as DbTable[]) : undefined}
              onClose={() => closeJobDialog(d.key)}
            />
          ) : (
            <RunSqlFileDialog
              key={d.key}
              connId={conn.id}
              kind={conn.kind}
              schema={d.schema}
              schemas={schemas}
              protectedConn={!!info?.protected}
              onClose={() => closeJobDialog(d.key)}
              onDone={() => void refreshAll()}
            />
          ),
        )}
      </ActivityContext.Provider>
      {closeAsk && dirtyTabs.has(closeAsk) && (
        <ConfirmDialog
          open
          title="放弃未提交的修改？"
          message="这张表里还有没提交的修改，关闭标签后这些修改会丢失（数据库里的数据不受影响）。"
          confirmText="放弃并关闭"
          onClose={() => setCloseAsk(null)}
          onConfirm={async () => closeTab(closeAsk, true)}
        />
      )}
      {closeAsk && !dirtyTabs.has(closeAsk) && jobsIn(closeAsk).length > 0 && (
        <ConfirmDialog
          open
          title="中断正在进行的任务？"
          message={`这个标签里的「${jobsIn(closeAsk).join("」「")}」还在进行，关闭标签会中断它。`}
          confirmText="中断并关闭"
          onClose={() => setCloseAsk(null)}
          onConfirm={async () => closeTab(closeAsk, true)}
        />
      )}
      {closeAsk && !dirtyTabs.has(closeAsk) && jobsIn(closeAsk).length === 0 && (
        <ConfirmDialog
          open
          title="关闭这个查询页？"
          message="里面的 SQL 还没执行过、也没收藏，关闭后就找不回来了（执行过的在「查询历史」里还找得到）。"
          confirmText="关闭"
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
const COUNT_KEY = "qimen.db.withCount";
/** 估计的行数超过这个数的表，打开时先不数总数 */
const BIG_TABLE_ROWS = 1_000_000;

function TableTab({
  connId,
  kind,
  onLost,
  tab,
  protectedConn,
  readOnly,
  noBackslash,
  structVersion,
  estRows,
  onDesign,
  onDirty,
  onView,
  onColumns,
}: {
  connId: string;
  kind: ConnectionKind;
  /** MySQL 的会话开着 NO_BACKSLASH_ESCAPES（复制为 INSERT 时的写法跟着变） */
  noBackslash: boolean;
  /** 读数据时发现连接断了 */
  onLost: (e?: unknown) => void;
  tab: Extract<InnerTab, { type: "table" }>;
  protectedConn: boolean;
  readOnly: boolean;
  structVersion: number;
  /** 这张表大约有多少行（数据库自己的估计；不知道就不给） */
  estRows?: number | null;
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
  // 「统计总数」= 每读一页另外数一遍这张表有多少行。大表上这一遍很慢（InnoDB、PostgreSQL 要把表扫一遍），
  // 原来每张表一打开都数，几千万行的表要等它数完才看得到数据。
  // 现在：用户自己勾过 / 去掉过的照他的来（记着，对所有表都一样）；没动过的，估计超过 100 万行的表先不数
  const [countPref, setCountPref] = useState<"on" | "off" | null>(() => {
    const v = localStorage.getItem(COUNT_KEY);
    return v === "on" || v === "off" ? v : null;
  });
  // ClickHouse 数总数用不着扫表
  const big = kind !== "click_house" && estRows != null && estRows > BIG_TABLE_ROWS;
  const withCount = countPref ? countPref === "on" : !big;
  const [tick, setTick] = useState(0);
  // 请求参数的指纹：结果带着自己的指纹回来，指纹不一致就是「加载中」（不在 effect 里同步 setState）
  const reqKey = JSON.stringify([sort, filters, pageSize, page, withCount, tick, structVersion]);
  // cols：最近一次读成功时的列。读取失败（比如筛选条件写错了）的时候筛选栏里还要靠它列出列名——
  // 原来一失败列的下拉框就空了，条件改不回来
  const [res, setRes] = useState<{ key: string; page?: DbTablePage; error?: string; cols?: DbColumn[] } | null>(null);
  // 父组件每次渲染都会传新的回调；放进 ref 里，避免成为请求 effect 的依赖
  const onColumnsRef = useRef(onColumns);
  const onLostRef = useRef(onLost);
  useEffect(() => {
    onColumnsRef.current = onColumns;
    onLostRef.current = onLost;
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
      .catch((e) => {
        if (!alive) return;
        if (isConnectionLost(e)) onLostRef.current(e);
        setRes((old) => ({ key: reqKey, error: errorMessage(e), cols: old?.page?.set.columns ?? old?.cols }));
      });
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connId, tab.schema, tab.table, reqKey, tab.view]);

  const load = () => setTick((t) => t + 1);
  // 这条连接上占着的事（别的查询在执行、在转储、在导入）：读数据要等它
  const waitingOn = useActivity(false, "");
  // 手里的数据是不是「这一次要的」。有没提交的修改时是不去重新读的（见上面），这时候不算在读——
  // 原来照样算：外面一刷新（重新连接、改了表结构…），这里就一直转圈，点「放弃修改」之后也不会去读，刷新按钮还是灰的
  const stale = res?.key !== reqKey;
  const loading = tab.view === "data" && stale && !dirty;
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
    // 改着的时候跳过了一次读取：现在补上
    if (stale) load();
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
  // 最后一页是第几页：用上一次读到的总数算（翻页读取中也不闪）
  const knownTotal = res?.page?.total ?? null;
  const lastPage = knownTotal != null ? Math.max(0, Math.ceil(knownTotal / pageSize) - 1) : null;

  const applyFilters = () => {
    setFilters(draftFilters.filter((f) => f.column && (OPS.find((o) => o.value === f.op)?.needsValue === false || (f.value ?? "") !== "")));
    setPage(0);
  };

  return (
    <div
      className="flex h-full min-h-0 flex-col"
      onKeyDown={(e) => {
        const mod = e.metaKey || e.ctrlKey;
        if (mod && e.key.toLowerCase() === "s" && dirty && !commit) {
          e.preventDefault();
          startCommit();
        } else if (((mod && e.key.toLowerCase() === "r") || e.key === "F5") && tab.view === "data") {
          // 刷新这张表（Navicat 的习惯）；有没提交的修改时不动
          e.preventDefault();
          if (!dirty && !loading) load();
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
            {loading && waitingOn && (
              <span className="text-[11px] text-amber-700" data-waiting-on title="一条连接同时只执行一条语句">
                在等「{waitingOn}」做完…
              </span>
            )}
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
                        options={(set?.columns ?? res?.cols ?? []).map((c) => ({ value: c.name, label: c.name }))}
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
          {error && <div className="selectable border-b border-line bg-red-500/10 px-3 py-1 text-[12px] break-words whitespace-pre-wrap text-danger">{error}</div>}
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
                dialect={kind}
                noBackslash={noBackslash}
                insertTable={qualified(kind, tab.schema, tab.table)}
                // 右键一个格子直接按它的值筛选（有未提交的修改时不让：筛选会重新读数据）
                onFilter={
                  dirty
                    ? undefined
                    : (column, op, value) => {
                        const next = [...filters.filter((x) => !(x.column === column && x.op === op && (x.value ?? null) === value)), { column, op, value }];
                        setDraftFilters(next);
                        setFilters(next);
                        setPage(0);
                      }
                }
                rowOffset={page * pageSize}
                emptyText={filters.length ? "没有符合条件的行" : "空表"}
              />
            ) : (
              <div className="p-3 text-[12px] text-muted">{loading ? "读取中…" : ""}</div>
            )}
          </div>
          {/* 分页条 */}
          <div className="flex h-[28px] shrink-0 items-center gap-2 border-t border-line bg-panel px-2 text-[11px] text-muted" data-pager>
            <Button disabled={page === 0 || loading || dirty} onClick={() => setPage(0)}>
              首页
            </Button>
            <Button disabled={page === 0 || loading || dirty} onClick={() => setPage((p) => Math.max(0, p - 1))}>
              上一页
            </Button>
            <Button disabled={!hasNext || loading || dirty} onClick={() => setPage((p) => p + 1)}>
              下一页
            </Button>
            {lastPage !== null && (
              <Button disabled={page >= lastPage || loading || dirty} onClick={() => setPage(lastPage)}>
                末页
              </Button>
            )}
            <span data-range>
              {baseRows.length ? `第 ${from}–${to} 行` : "0 行"}
              {total != null ? `，共 ${total.toLocaleString()} 行` : ""}
              {total == null && !withCount && estRows != null && filters.length === 0 && (
                <span data-rows-estimate title="数据库自己估的数，不准。要准数勾右边的「统计总数」（大表上要等一会儿）">，大约 {estRows.toLocaleString()} 行（估计）</span>
              )}
            </span>
            {lastPage !== null && lastPage > 0 && (
              <span data-page>
                第 {Math.min(page, lastPage) + 1} / {lastPage + 1} 页
              </span>
            )}
            <span className="flex-1" />
            <label className="flex items-center gap-1">
              <input
                type="checkbox"
                checked={withCount}
                disabled={dirty}
                onChange={(e) => {
                  const v = e.target.checked ? "on" : "off";
                  localStorage.setItem(COUNT_KEY, v);
                  setCountPref(v);
                }}
              />{" "}
              统计总数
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
  schemas,
  hint,
  visible,
  onError,
  onLost,
  onSchema,
  onDraft,
  title,
  noBackslash,
  onNoBackslash,
}: {
  conn: Connection;
  /** MySQL 的会话开着 NO_BACKSLASH_ESCAPES：拆语句时引号里的反斜杠不算转义 */
  noBackslash: boolean;
  onNoBackslash: (on: boolean) => void;
  /** 这个查询页里的语句在哪个库 / 模式里执行 */
  schema: string | null;
  schemas: DbSchema[];
  hint: SqlSchemaHint;
  visible: boolean;
  onError: (e: string | null) => void;
  onLost: (e?: unknown) => void;
  onSchema: (s: string | null) => void;
  /** 编辑器里有没有「关掉就找不回来」的 SQL（没执行过、也没收藏） */
  onDraft: (draft: boolean) => void;
  /** 这个查询页叫什么（查询 2） */
  title: string;
}) {
  // SQL Server 的默认模式跟着账号走、SQLite 只有 main：没得选
  const pick = canPickSchema(conn.kind);
  const nsLabel = namespaceLabel(conn.kind);
  const editor = useRef<SqlEditorHandle>(null);
  const [sets, setSets] = useState<DbResultSet[]>([]);
  const [activeSet, setActiveSet] = useState(0);
  const [running, setRunning] = useState(false);
  /** 同上，比 state 早一步生效：按钮灰了之后再按 ⌘Enter，看的是它 */
  const runningRef = useRef(false);
  // 一条连接同时只执行一条语句：这条连接上还有别的事没做完时，这里是在排队，说清在等谁（原来只有一个「执行中…」）
  const waitingOn = useActivity(running, title, { blocks: true });
  const [limit, setLimit] = useState(500);
  const [confirm, setConfirm] = useState<{ sql: string; reason: string } | null>(null);
  /** MySQL：这一页没选库，而连接现在在某个库里——问一句要不要在那个库里执行 */
  const [whereAsk, setWhereAsk] = useState<{ sql: string; confirmed: boolean; database: string } | null>(null);
  const nbeRef = useRef(noBackslash);
  useEffect(() => {
    nbeRef.current = noBackslash;
  }, [noBackslash]);
  const [history, setHistory] = useState<DbHistoryItem[]>([]);
  /** 要清空历史：先问一句（一共几条） */
  const [clearAsk, setClearAsk] = useState<number | null>(null);
  const [resultH, setResultH] = useState(() => Number(localStorage.getItem("qimen.db.resultH")) || 260);

  // 编辑器里的 SQL 关掉标签就没了。哪些算「找得回来」：执行过的（在查询历史里）、从历史 / 收藏里取来的、收藏了的。
  // 别的（写了还没执行、也没收藏）在关标签之前要问一句
  const executed = useRef(new Set<string>());
  const saved = useRef("");
  const draftTimer = useRef<number | undefined>(undefined);
  const onDraftRef = useRef(onDraft);
  useEffect(() => {
    onDraftRef.current = onDraft;
  });
  useEffect(() => () => window.clearTimeout(draftTimer.current), []);
  const checkDraft = (text: string) => {
    const t = text.trim();
    let draft = false;
    // 很长的内容不逐条去认，直接算
    if (t && t !== saved.current.trim()) draft = t.length > 200_000 || statementsIn(text, conn.kind, nbeRef.current).some((s) => !executed.current.has(s.text));
    onDraftRef.current(draft);
  };
  const remember = (sql: string) => {
    for (const s of statementsIn(sql, conn.kind, nbeRef.current)) executed.current.add(s.text);
  };
  /** 从历史 / 收藏里取回来的：接在编辑器里已有内容的后面，不把写了一半的换掉 */
  const loadSql = (sql: string) => {
    remember(sql);
    if (!(editor.current?.getValue() ?? "").trim()) saved.current = sql;
    editor.current?.insert(sql);
    editor.current?.focus();
  };

  useEffect(() => {
    if (visible) setTimeout(() => editor.current?.focus(), 0);
  }, [visible]);

  /** inDb：这一次就在这个库里执行（没选库时问过用户之后） */
  const run = async (sql: string, confirmed = false, inDb: string | null = null) => {
    if (!sql.trim()) return;
    // 上一条还在执行：不再发。「执行」按钮这时候是灰的，可 ⌘Enter 原来照样发得出去——
    // 以为没按上再按一次，同一条 UPDATE 就排着队执行了两遍
    if (runningRef.current) return;
    runningRef.current = true;
    setRunning(true);
    onError(null);
    try {
      let target = pick ? (inDb ?? schema) : null;
      if (conn.kind === "mysql" && !target) {
        // MySQL 没有「不在任何库里」的切法：这条连接上别的页面用过哪个库，它就还在哪个库里。
        // 原来没选库的查询页里，不带库名的语句就悄悄落在那个库里。先看一眼连接在哪：在某个库里就问清楚
        const st = await dbApi.sessionState(conn.id).catch(() => null);
        if (st) onNoBackslash(st.noBackslashEscapes);
        if (st?.database) {
          setWhereAsk({ sql, confirmed, database: st.database });
          return;
        }
        // 空字符串 = 明说「没选库」：后端执行前会再看一次，连接在某个库里就不执行（这中间被别的页面切走也拦得住）
        target = "";
      }
      const r = await dbApi.query(conn.id, sql, limit, confirmed, target);
      // 发出去了：这几条在查询历史里找得回来
      remember(sql);
      setSets(r);
      setActiveSet(Math.max(0, r.length - 1));
      // 这一批里 USE 过别的库：这个查询页跟着换过去（和在命令行里 USE 之后一样）
      let next = schema;
      for (const x of r) {
        if (x.error) break;
        next = databaseOfUse(conn.kind, x.statement) ?? next;
      }
      if (next !== schema) onSchema(next);
      if (r.some((x) => x.lost)) onLost();
      // 改过 sql_mode：反斜杠是不是转义可能变了，编辑器找「光标所在的那条语句」要跟着换规矩
      if (conn.kind === "mysql" && (/sql_mode/i.test(sql) || r.some((x) => x.error?.includes("NO_BACKSLASH_ESCAPES")))) {
        void dbApi
          .sessionState(conn.id)
          .then((st) => onNoBackslash(st.noBackslashEscapes))
          .catch(() => {});
      }
    } catch (e) {
      const err = e as AppError;
      if (err?.code === "needs_confirm") {
        setConfirm({ sql, reason: err.message });
      } else {
        if (isConnectionLost(e)) onLost(e);
        setSets([{ statement: sql, columns: [], rows: [], truncated: false, affected: null, elapsedMs: 0, error: errorMessage(e) }]);
        setActiveSet(0);
      }
    } finally {
      runningRef.current = false;
      setRunning(false);
      checkDraft(editor.current?.getValue() ?? "");
    }
  };

  const explain = () => {
    // 选中了好几条语句时每一条都加上 EXPLAIN。原来只在最前面加一个：第一条是看计划，后面几条被真的执行了
    const list = statementsIn(editor.current?.getRunnable() ?? "", conn.kind, nbeRef.current);
    if (list.length === 0) return;
    if (list.some((x) => !x.plain)) {
      onError("选中的内容里有存储过程 / 触发器这类正文里带分号的语句，解释不了（没有执行）。把光标放在一条普通的语句上再点「解释」");
      return;
    }
    const word = conn.kind === "sqlite" ? "EXPLAIN QUERY PLAN" : "EXPLAIN";
    void run(list.map((x) => `${word} ${x.text}`).join(";\n"));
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
        {/* 点完按钮焦点回到编辑器：可以接着打字、接着按快捷键 */}
        <Button
          variant="primary"
          disabled={running}
          onClick={() => {
            void run(editor.current?.getRunnable() ?? "");
            editor.current?.focus();
          }}
        >
          <Play size={12} /> 执行
        </Button>
        <Button
          disabled={running}
          onClick={() => {
            void run(editor.current?.getValue() ?? "");
            editor.current?.focus();
          }}
        >
          执行全部
        </Button>
        {/* SQL Server 的执行计划要先 SET SHOWPLAN，一句 EXPLAIN 看不了 */}
        {conn.kind !== "sql_server" && (
          <Button disabled={running} onClick={explain}>
            解释
          </Button>
        )}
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
        {pick && (
          <label className="flex items-center gap-1 text-[11px] text-muted" title={`这个查询页里的语句在哪个${nsLabel}里执行（不带${nsLabel}名的表就在它里面找）`}>
            {nsLabel}
            <select
              aria-label={`执行所在的${nsLabel}`}
              value={schema ?? ""}
              disabled={running}
              onChange={(e) => onSchema(e.target.value || null)}
              className="h-6 max-w-[170px] rounded border border-line bg-bg px-1 font-mono text-[11px] text-fg outline-none focus:border-accent disabled:opacity-60"
            >
              {(schema === null || !schemas.some((x) => x.name === schema)) && <option value={schema ?? ""}>{schema ?? "（没选）"}</option>}
              {[...schemas.filter((x) => !x.isSystem), ...schemas.filter((x) => x.isSystem)].map((x) => (
                <option key={x.name} value={x.name}>
                  {x.name}
                </option>
              ))}
            </select>
          </label>
        )}
        <Favorites
          connId={conn.id}
          getSql={() => editor.current?.getValue() ?? ""}
          onLoad={loadSql}
          onCloseFocus={() => editor.current?.focus()}
          onSaved={(sql) => {
            saved.current = sql;
            checkDraft(editor.current?.getValue() ?? "");
          }}
        />
        <DropdownMenu.Root onOpenChange={(o) => o && loadHistory()}>
          <DropdownMenu.Trigger asChild>
            <button className="rounded p-1 text-muted hover:bg-hover" title="查询历史" aria-label="查询历史">
              <History size={14} />
            </button>
          </DropdownMenu.Trigger>
          <DropdownMenu.Portal>
            <DropdownMenu.Content
              align="end"
              className="max-h-[360px] w-[460px] overflow-auto rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg"
              // 菜单关掉之后键盘回到编辑器（默认是回到那个小按钮上）：取回来一条，接着按执行就行
              onCloseAutoFocus={(e) => {
                e.preventDefault();
                editor.current?.focus();
              }}
            >
              {history.length === 0 && <div className="px-2 py-1 text-muted">没有历史</div>}
              {history.map((h) => (
                <DropdownMenu.Item
                  key={h.id}
                  className="cursor-default rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white"
                  onSelect={() => loadSql(h.sql)}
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
                    onSelect={() => setClearAsk(history.length)}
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
        <SqlEditor
          ref={editor}
          kind={conn.kind}
          schema={hint}
          noBackslash={noBackslash}
          onRun={(s) => run(s)}
          onChange={(text) => {
            // 平常的长短当场就算（刚打完字马上关标签也拦得住）；很长的停下来再算，不用每敲一个字都把整段拆一遍
            window.clearTimeout(draftTimer.current);
            if (text.length < 20_000) checkDraft(text);
            else draftTimer.current = window.setTimeout(() => checkDraft(text), 250);
          }}
        />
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
              {waitingOn && <span data-waiting-on>在等这条连接上的「{waitingOn}」做完（一条连接同时只执行一条语句）</span>}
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

      {clearAsk !== null && (
        <ConfirmDialog
          open
          title="清空查询历史"
          message={`这个连接的查询历史（最近 ${clearAsk} 条）都会清掉，清掉就找不回来了。收藏的查询不受影响。`}
          confirmText="清空"
          onClose={() => setClearAsk(null)}
          onConfirm={async () => {
            await dbApi.historyClear(conn.id);
            setHistory([]);
          }}
        />
      )}
      {whereAsk && (
        <ConfirmDialog
          open
          title="这个查询页没有选库"
          message={
            <div data-query-where={whereAsk.database}>
              这条连接现在在库「{whereAsk.database}」里（别的页面用过它），语句里不带库名的表会落在「{whereAsk.database}」里。
              <div className="mt-1 text-muted">要在别的库里执行：点「取消」，在工具条上选好库再执行。</div>
            </div>
          }
          confirmText={`在 ${whereAsk.database} 里执行`}
          onClose={() => setWhereAsk(null)}
          onConfirm={async () => {
            const w = whereAsk;
            setWhereAsk(null);
            // 这一页以后就在这个库里（工具条上看得到）
            onSchema(w.database);
            await run(w.sql, w.confirmed, w.database);
          }}
        />
      )}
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
