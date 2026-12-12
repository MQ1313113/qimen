import * as ContextMenu from "@radix-ui/react-context-menu";
import { Activity, Binary, Braces, ChevronDown, ChevronRight, ChevronRight as Caret, ChevronsDownUp, ChevronsUpDown, Copy, Loader2, Plus, Radio, RefreshCw, Save, Search, ShieldAlert, Terminal, Trash2, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { Button, ConfirmDialog, Field, Modal, PromptDialog, Select, TextInput } from "../../components/ui";
import { errorMessage, redisApi, type AppError, type Connection, type RedisInfo, type RedisKeyInfo, type RedisKeyValue, type RedisNewKind } from "../../lib/ipc";
import { PromptHost } from "../ssh/PromptDialogs";
import { completeCommand, describeCommand, type RedisCmd } from "./commands";
import { setCloseGuard } from "../../stores/tabs";
import { DecodeDialog, isBinaryValue, toRawValue } from "./Decode";
import { detectJsonStyle, formatJson, minifyJson, restyleJson, type JsonStyle } from "./jsonText";
import { RedisMonitor } from "./Monitor";
import { RedisPubSub } from "./PubSub";

/** 后端把 hash / zset 的平铺数组转成 [字段, 值] / [成员, 分数] 对；RESP3 下 hash 可能是对象 */
function pairs(v: unknown): [string, string][] {
  if (v && typeof v === "object" && !Array.isArray(v)) return Object.entries(v as Record<string, unknown>).map(([k, x]) => [k, cellStr(x)]);
  const out: [string, string][] = [];
  if (!Array.isArray(v)) return out;
  for (let i = 0; i + 1 < v.length; i += 2) out.push([cellStr(v[i]), cellStr(v[i + 1])]);
  return out;
}

/** 单元格文本：字符串原样；二进制等对象写成 JSON 文本（如 {"$binaryHex":"…"}），不能用 String()，那会变成 [object Object] */
function cellStr(x: unknown): string {
  return typeof x === "string" ? x : JSON.stringify(x);
}

function asList(v: unknown): string[] {
  return Array.isArray(v) ? v.map((x) => (typeof x === "string" ? x : JSON.stringify(x))) : [];
}

function asText(v: unknown): string {
  return typeof v === "string" ? v : JSON.stringify(v, null, 2);
}

function fmtBytes(n: number | null | undefined): string {
  if (n == null) return "";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

function fmtTtl(secs: number): string {
  if (secs < 0) return "永久";
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m ${secs % 60}s`;
  if (secs < 86400) return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
  return `${Math.floor(secs / 86400)}d ${Math.floor((secs % 86400) / 3600)}h`;
}

const KEYS_WIDTH_KEY = "qimen.redis.keysWidth";
const KEYS_MIN = 200;
const KEYS_MAX = 720;

const TYPE_LABEL: Record<string, string> = {
  string: "String",
  hash: "Hash",
  list: "List",
  set: "Set",
  zset: "ZSet",
  stream: "Stream",
  none: "不存在",
};

const menuCls = "min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

function MenuItem({ children, onSelect, danger }: { children: ReactNode; onSelect: () => void; danger?: boolean }) {
  return (
    <ContextMenu.Item className={`${itemCls} ${danger ? "text-danger" : ""}`} onSelect={onSelect}>
      {children}
    </ContextMenu.Item>
  );
}

async function copyText(t: string) {
  const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
  await writeText(t).catch(() => {});
}

export function RedisView({ conn, active, tabId }: { conn: Connection; active: boolean; tabId?: string }) {
  const [status, setStatus] = useState<"connecting" | "ready" | "error">("connecting");
  const [info, setInfo] = useState<RedisInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [db, setDb] = useState(Number(conn.options.db ?? 0));
  const [pattern, setPattern] = useState("");
  const [applied, setApplied] = useState("");
  const [keys, setKeys] = useState<string[]>([]);
  const [cursor, setCursor] = useState(0);
  const [scanning, setScanning] = useState(false);
  /** 展开的前缀路径；默认全部收起 */
  const [expanded, setExpanded] = useState<Set<string>>(new Set());

  const [sel, setSel] = useState<string | null>(null);
  const [keyInfo, setKeyInfo] = useState<RedisKeyInfo | null>(null);
  const [kv, setKv] = useState<RedisKeyValue | null>(null);
  const [draft, setDraft] = useState("");
  const [ttlDraft, setTtlDraft] = useState("");
  /** 本地倒计时的 TTL（秒）；-1 永久 */
  const [ttlLive, setTtlLive] = useState(-1);
  const [memberFilter, setMemberFilter] = useState("");
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<{ type: "deleteKey" | "rename" | "discard"; key: string } | null>(null);
  /** String 值打开时的样子：raw 服务器上的原文，shown 文本框里一开始放的（JSON 排了版），style 原文的排版 */
  const [loaded, setLoaded] = useState<{ key: string; raw: string; shown: string; style: JsonStyle | null } | null>(null);
  /** TTL 那一格打开时的内容：没动过它，保存值的时候就不碰过期时间 */
  const [ttlLoaded, setTtlLoaded] = useState("");
  /** 值刚保存成功：下一次重新读要拿服务器上的新值把文本框换掉 */
  const savedRef = useRef(false);
  const [edit, setEdit] = useState<{ kind: "hash" | "list" | "zset"; a: string; b: number | string } | null>(null);
  const [newKey, setNewKey] = useState<{ prefix: string } | null>(null);
  const [bulk, setBulk] = useState<{ pattern: string; keys: string[]; more: boolean } | null>(null);
  const [bulkPattern, setBulkPattern] = useState("");
  const [confirmCmd, setConfirmCmd] = useState<string | null>(null);

  // 新增行的输入
  const [newHash, setNewHash] = useState<[string, string]>(["", ""]);
  const [newItem, setNewItem] = useState("");
  const [newScore, setNewScore] = useState("0");

  // 命令行
  const [consoleOpen, setConsoleOpen] = useState(false);
  const [monitorOpen, setMonitorOpen] = useState(false);
  const [pubsubOpen, setPubsubOpen] = useState(false);
  /** 正在「解码查看」的值 */
  const [decoding, setDecoding] = useState<{ raw: string | { $binaryHex: string }; title: string } | null>(null);
  const [lines, setLines] = useState<{ input: string; output: string; failed?: boolean }[]>([]);
  const [cmd, setCmd] = useState("");
  const [hintIdx, setHintIdx] = useState(0);
  const history = useRef<string[]>([]);
  const histIdx = useRef(-1);
  const consoleRef = useRef<HTMLDivElement>(null);
  const cmdRef = useRef<HTMLInputElement>(null);

  const guard = useRef(0);

  // 左侧键栏宽度：可拖拽，记在本地
  const [keysWidth, setKeysWidth] = useState(() => {
    const n = Number(localStorage.getItem(KEYS_WIDTH_KEY));
    return n >= KEYS_MIN && n <= KEYS_MAX ? n : 340;
  });
  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = keysWidth;
    let w = startW;
    const onMove = (ev: MouseEvent) => {
      w = Math.min(KEYS_MAX, Math.max(KEYS_MIN, startW + ev.clientX - startX));
      setKeysWidth(w);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      localStorage.setItem(KEYS_WIDTH_KEY, String(w));
    };
    document.body.style.cursor = "col-resize";
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  useEffect(() => {
    const gen = ++guard.current;
    setStatus("connecting");
    setError(null);
    (async () => {
      try {
        const i = await redisApi.connect(conn.id);
        if (guard.current !== gen) return;
        setInfo(i);
        setStatus("ready");
        await loadKeys(0);
      } catch (e) {
        if (guard.current !== gen) return;
        setStatus("error");
        setError(errorMessage(e));
      }
    })();
    const g = guard;
    return () => {
      g.current++;
      redisApi.close(conn.id).catch(() => {});
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conn.id]);

  useEffect(() => {
    if (consoleRef.current) consoleRef.current.scrollTop = consoleRef.current.scrollHeight;
  }, [lines, consoleOpen]);

  // TTL 本地倒计时：每秒减 1，到 0 时键已过期，刷新
  useEffect(() => {
    if (ttlLive < 0 || !sel) return;
    const t = window.setInterval(() => {
      setTtlLive((v) => {
        if (v <= 1) {
          window.clearInterval(t);
          // 过期：重新读一次（会变成 none），并刷新列表
          pickKey(sel).then(() => loadKeys(0));
          return 0;
        }
        return v - 1;
      });
    }, 1000);
    return () => window.clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ttlLive >= 0, sel]);

  /** pat 显式传入：setApplied 之后同一轮事件里 state 还没更新，不能靠闭包 */
  async function loadKeys(from: number, pat: string = applied) {
    setScanning(true);
    try {
      const page = await redisApi.scan(conn.id, from, pat);
      setKeys((old) => (from === 0 ? page.keys : [...new Set([...old, ...page.keys])]));
      setCursor(page.cursor);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setScanning(false);
    }
  }

  async function pickKey(key: string, filter: string = "") {
    setSel(key);
    if (key !== sel) {
      setKv(null);
      setKeyInfo(null);
      setMemberFilter("");
      filter = "";
    }
    try {
      const [i, v] = await Promise.all([redisApi.keyInfo(conn.id, key), redisApi.keyValue(conn.id, key, filter || null)]);
      setKeyInfo(i);
      setKv(v);
      if (v.type === "string") {
        // 同一个键、文本框里还有没保存的修改：不拿服务器上的值把它冲掉
        // （比如只是设了一下 TTL、在命令行里跑了条命令——原来这样一来刚改的内容就没了）
        const keep = !savedRef.current && key === sel && loaded?.key === key && draft !== loaded.shown;
        if (!keep) {
          const raw = typeof v.value === "string" ? v.value : asText(v.value);
          const shown = typeof v.value === "string" ? (formatJson(raw) ?? raw) : raw;
          setLoaded({ key, raw, shown, style: typeof v.value === "string" ? detectJsonStyle(raw) : null });
          setDraft(shown);
        }
      } else {
        setLoaded(null);
      }
      savedRef.current = false;
      const t = v.ttl >= 0 ? String(v.ttl) : "";
      setTtlDraft(t);
      setTtlLoaded(t);
      setTtlLive(v.ttl);
    } catch (e) {
      setError(errorMessage(e));
    }
  }

  async function reloadKey() {
    if (sel) await pickKey(sel, memberFilter);
    await loadKeys(0);
  }

  /** 写操作统一走这里：执行后刷新当前 key 和列表 */
  async function write(op: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await op();
      await reloadKey();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  }

  const groups = useMemo(() => buildTree(keys), [keys]);
  const dbs = Array.from({ length: 16 }, (_, i) => ({ value: String(i), label: `DB ${i}` }));
  const draftJson = useMemo(() => formatJson(draft), [draft]);
  const draftIsJsonLike = draft.trim().startsWith("{") || draft.trim().startsWith("[");
  /** String 值改了还没保存 */
  const dirty = kv?.type === "string" && loaded !== null && loaded.key === sel && draft !== loaded.shown;
  /** 服务器上是一行的 JSON、这里排了版显示：保存时照原来的一行写回去 */
  const oneLine = loaded !== null && loaded.key === sel && loaded.style?.indent === null && loaded.shown !== loaded.raw;

  /** 保存时写回去的内容：没改就是原文；在排好版的样子上改的，照原文的排版写；用户自己另排过的（压成一行 / 手工排）照他看到的写 */
  const stringToSave = () => {
    if (!loaded || loaded.key !== sel) return draft;
    if (draft === loaded.shown) return loaded.raw;
    if (loaded.style && formatJson(draft) === draft) return restyleJson(draft, loaded.style) ?? draft;
    return draft;
  };
  const saveString = () =>
    write(async () => {
      // 没动 TTL 那一格：过期时间原样留着（原来会重设成打开这个键那一刻的秒数）
      const ttlTouched = ttlDraft !== ttlLoaded;
      await redisApi.stringSet(conn.id, sel!, stringToSave(), ttlTouched && ttlDraft.trim() !== "" ? Number(ttlDraft) : null, !ttlTouched);
      savedRef.current = true;
    });
  /** 点了树上的一个键：手上的值改了还没保存就先问一句 */
  const chooseKey = (key: string) => {
    if (dirty && key !== sel) setPending({ type: "discard", key });
    else void pickKey(key);
  };

  // 值改了还没保存时，关这个标签（点叉、⌘W）之前要问
  useEffect(() => {
    if (!tabId) return;
    setCloseGuard(tabId, dirty ? () => `「${conn.name}」里键「${sel}」的值改了还没保存，关闭后这些修改会丢失。确定关闭吗？` : null);
    return () => setCloseGuard(tabId, null);
  }, [tabId, dirty, conn.name, sel]);

  const toggleGroup = (path: string) =>
    setExpanded((s) => {
      const n = new Set(s);
      if (n.has(path)) n.delete(path);
      else n.add(path);
      return n;
    });
  const expandAll = () => setExpanded(new Set(allPrefixes(groups)));
  const collapseAll = () => setExpanded(new Set());
  /** 新建 / 定位某个键时，把它的所有前缀展开 */
  const expandPrefixes = (key: string) => {
    const parts = key.split(":");
    setExpanded((s) => {
      const n = new Set(s);
      let path = "";
      for (let i = 0; i < parts.length - 1; i++) {
        path = path ? `${path}:${parts[i]}` : parts[i];
        n.add(path);
      }
      return n;
    });
  };

  const hints = useMemo(() => {
    const first = cmd.trimStart();
    if (!first || /\s/.test(first)) return [] as RedisCmd[];
    return completeCommand(first);
  }, [cmd]);
  const syntax = useMemo(() => describeCommand(cmd), [cmd]);

  const runCommand = async (confirmed = false) => {
    const line = cmd.trim();
    if (!line) return;
    if (!confirmed) {
      history.current.push(line);
      histIdx.current = history.current.length;
    }
    try {
      const out = await redisApi.exec(conn.id, line, confirmed);
      setCmd("");
      setLines((l) => [...l, { input: line, output: asText(out) }]);
      // 结构可能变了，刷新
      await loadKeys(0);
      if (sel) await pickKey(sel, memberFilter);
    } catch (e) {
      if ((e as AppError)?.code === "needs_confirm") {
        setConfirmCmd(line);
        return;
      }
      setCmd("");
      setLines((l) => [...l, { input: line, output: errorMessage(e), failed: true }]);
    }
  };

  const acceptHint = (c: RedisCmd) => {
    setCmd(c.name + " ");
    setHintIdx(0);
    cmdRef.current?.focus();
  };

  const openBulk = async (pat: string) => {
    setError(null);
    try {
      const r = await redisApi.keysPreview(conn.id, pat);
      setBulk({ pattern: pat, keys: r.keys, more: r.more });
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const renderNode = (n: Node, depth: number): React.ReactNode => {
    const hasChildren = n.children.length > 0;
    // 既是一个键、又有子节点的前缀（如 a 和 a:b 同时存在）
    const isLeaf = n.leaf !== undefined && !hasChildren;
    // 按模式过滤时结果通常不多，全部展开直接看
    const open = applied !== "" || expanded.has(n.path);
    const row = (
      <div
        role="treeitem"
        tabIndex={0}
        className={`flex h-[24px] cursor-default items-center gap-1 pr-2 text-[12px] select-none hover:bg-hover ${
          sel !== null && n.leaf === sel ? "bg-selected" : ""
        }`}
        style={{ paddingLeft: 8 + depth * 14 }}
        aria-label={n.leaf ?? n.path}
        onClick={() => {
          if (isLeaf) chooseKey(n.leaf!);
          else if (n.leaf) chooseKey(n.leaf);
          else toggleGroup(n.path);
        }}
        title={n.leaf ?? n.path}
      >
        {hasChildren ? (
          open ? (
            <ChevronDown size={13} className="shrink-0 text-muted" />
          ) : (
            <ChevronRight size={13} className="shrink-0 text-muted" />
          )
        ) : (
          <span className="w-[13px] shrink-0" />
        )}
        <span className={`truncate ${hasChildren ? "text-muted" : "font-mono"}`}>{n.name}</span>
        {hasChildren && <span className="ml-auto text-[10px] text-muted">{countLeaves(n)}</span>}
      </div>
    );
    return (
      <div key={n.path}>
        <ContextMenu.Root>
          <ContextMenu.Trigger asChild>{row}</ContextMenu.Trigger>
          <ContextMenu.Portal>
            <ContextMenu.Content className={menuCls}>
              {n.leaf !== undefined && (
                <>
                  <MenuItem onSelect={() => pickKey(n.leaf!)}>打开</MenuItem>
                  <MenuItem onSelect={() => copyText(n.leaf!)}>
                    <Copy size={12} /> 复制键名
                  </MenuItem>
                  <MenuItem onSelect={() => setPending({ type: "rename", key: n.leaf! })}>重命名…</MenuItem>
                  <MenuItem onSelect={() => setPending({ type: "deleteKey", key: n.leaf! })} danger>
                    删除键
                  </MenuItem>
                </>
              )}
              {hasChildren && (
                <>
                  {n.leaf !== undefined && <ContextMenu.Separator className="my-1 h-px bg-line" />}
                  <MenuItem onSelect={() => copyText(n.path + ":")}>
                    <Copy size={12} /> 复制前缀
                  </MenuItem>
                  <MenuItem onSelect={() => setNewKey({ prefix: n.path + ":" })}>
                    <Plus size={12} /> 在此前缀下新建键…
                  </MenuItem>
                  <MenuItem onSelect={() => openBulk(n.path + ":*")} danger>
                    <Trash2 size={12} /> 删除此前缀下全部键…
                  </MenuItem>
                </>
              )}
            </ContextMenu.Content>
          </ContextMenu.Portal>
        </ContextMenu.Root>
        {hasChildren && open && n.children.map((c) => renderNode(c, depth + 1))}
      </div>
    );
  };

  const ttlText = kv ? fmtTtl(ttlLive) : "";
  const protectedBadge = info?.protected && (
    <span className="flex items-center gap-1 rounded bg-danger/15 px-1.5 py-0.5 text-[11px] text-danger" title="生产环境：清库 / 批量删除等危险操作需二次确认">
      <ShieldAlert size={12} /> 生产保护
    </span>
  );

  return (
    <div className="flex h-full flex-col bg-bg">
      {/* 顶栏 */}
      <div className="flex h-[34px] shrink-0 items-center gap-2 border-b border-line px-2 text-[12px]">
        <span className={`h-2 w-2 rounded-full ${status === "ready" ? "bg-green-500" : status === "connecting" ? "animate-pulse bg-amber-500" : "bg-red-500"}`} />
        <span className="font-medium">{conn.name}</span>
        <span className="truncate text-muted">
          {conn.host}
          {conn.port ? `:${conn.port}` : ""}
          {info?.version ? ` · Redis ${info.version}` : ""}
          {info ? ` · ${info.dbSize} keys` : ""}
          {info?.viaTunnel ? " · 经 SSH 隧道" : ""}
        </span>
        {info?.mode === "cluster" && (
          <span className="shrink-0 rounded bg-accent/15 px-1.5 py-0.5 text-[11px] text-accent" title={`主节点：\n${info.nodes.join("\n")}`} data-redis-mode>
            集群 · {info.nodes.length} 个主节点
          </span>
        )}
        {info?.mode === "sentinel" && (
          <span className="shrink-0 rounded bg-accent/15 px-1.5 py-0.5 text-[11px] text-accent" title="上面的地址是哨兵；读写的是哨兵指出的当前主节点，主节点切换后自动跟过去" data-redis-mode>
            哨兵 · 主节点 {info.nodes[0]}
          </span>
        )}
        {protectedBadge}
        <span className="flex-1" />
        {/* 集群只有 db0，不显示切库 */}
        <span className={`flex items-center gap-1 ${info?.mode === "cluster" ? "hidden" : ""}`} data-redis-db>
          DB
          <span className="w-24">
            <Select
              value={String(db)}
              disabled={status !== "ready"}
              onChange={(v) => {
                const n = Number(v);
                setDb(n);
                setSel(null);
                setKv(null);
                redisApi
                  .select(conn.id, n)
                  .then(() => loadKeys(0))
                  .catch((e) => setError(errorMessage(e)));
              }}
              options={dbs}
            />
          </span>
        </span>
        <button
          className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50"
          title="新建键"
          aria-label="新建键"
          disabled={status !== "ready"}
          onClick={() => setNewKey({ prefix: "" })}
        >
          <Plus size={14} />
        </button>
        <button
          className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50"
          title="按模式批量删除"
          aria-label="按模式批量删除"
          disabled={status !== "ready"}
          onClick={() => {
            setBulkPattern(applied && applied !== "*" ? applied : "");
            setBulk({ pattern: "", keys: [], more: false });
          }}
        >
          <Trash2 size={14} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50" title="发布 / 订阅" aria-label="发布订阅" disabled={status !== "ready"} onClick={() => setPubsubOpen(true)}>
          <Radio size={14} />
        </button>
        <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-50" title="监控（INFO / 慢日志）" aria-label="监控" disabled={status !== "ready"} onClick={() => setMonitorOpen(true)}>
          <Activity size={14} />
        </button>
        <button
          className={`rounded p-1 hover:bg-hover ${consoleOpen ? "text-accent" : "text-muted"}`}
          title="命令行"
          onClick={() => setConsoleOpen((v) => !v)}
        >
          <Terminal size={14} />
        </button>
        <button
          className="rounded p-1 text-muted hover:bg-hover"
          title="刷新"
          onClick={() => loadKeys(0)}
          disabled={scanning || status !== "ready"}
        >
          <RefreshCw size={14} className={scanning ? "animate-spin" : ""} />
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
        {/* 左侧 key 树 */}
        <div className="flex shrink-0 flex-col bg-panel" style={{ width: keysWidth }}>
          <div className="flex items-center gap-1 border-b border-line px-2 py-1.5">
            <div className="relative flex-1">
              <Search size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
              <input
                value={pattern}
                onChange={(e) => setPattern(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    setApplied(pattern.trim());
                    loadKeys(0, pattern.trim());
                  }
                }}
                placeholder="匹配模式，如 user:*"
                spellCheck={false}
                className="h-6 w-full rounded border border-line bg-bg pr-2 pl-7 font-mono text-[12px] outline-none focus:border-accent"
              />
            </div>
            <button
              className="rounded p-1 text-muted hover:bg-hover"
              title="按模式重新扫描"
              onClick={() => {
                setApplied(pattern.trim());
                loadKeys(0, pattern.trim());
              }}
            >
              <Search size={13} />
            </button>
            <button className="rounded p-1 text-muted hover:bg-hover" title="展开全部" aria-label="展开全部键" onClick={expandAll}>
              <ChevronsUpDown size={13} />
            </button>
            <button className="rounded p-1 text-muted hover:bg-hover" title="收起全部" aria-label="收起全部键" onClick={collapseAll}>
              <ChevronsDownUp size={13} />
            </button>
          </div>
          <ContextMenu.Root>
            <ContextMenu.Trigger asChild>
              <div className="min-h-0 flex-1 overflow-auto py-1" role="tree" aria-label="Redis 键">
                {status === "connecting" && <div className="px-3 py-2 text-[12px] text-muted">正在连接…</div>}
                {status === "ready" && keys.length === 0 && !scanning && <div className="px-3 py-2 text-[12px] text-muted">没有匹配的键</div>}
                {groups.map((g) => renderNode(g, 0))}
                {cursor !== 0 && status === "ready" && (
                  <button
                    className="mt-1 w-full px-3 py-1 text-left text-[12px] text-accent hover:underline disabled:text-muted"
                    disabled={scanning}
                    onClick={() => loadKeys(cursor)}
                  >
                    {scanning ? "加载中…" : "加载更多…"}
                  </button>
                )}
              </div>
            </ContextMenu.Trigger>
            <ContextMenu.Portal>
              <ContextMenu.Content className={menuCls}>
                <MenuItem onSelect={() => setNewKey({ prefix: "" })}>
                  <Plus size={12} /> 新建键…
                </MenuItem>
                <MenuItem onSelect={() => loadKeys(0)}>
                  <RefreshCw size={12} /> 刷新
                </MenuItem>
              </ContextMenu.Content>
            </ContextMenu.Portal>
          </ContextMenu.Root>
          {scanning && cursor === 0 && (
            <div className="flex items-center gap-1 px-3 py-1 text-[11px] text-muted">
              <Loader2 size={12} className="animate-spin" /> 扫描中
            </div>
          )}
        </div>

        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="调整键栏宽度"
          className="w-1 shrink-0 cursor-col-resize border-r border-line hover:bg-accent/40"
          onMouseDown={startResize}
        />

        {/* 右侧值 */}
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="min-h-0 flex-1 overflow-auto p-3">
            {!sel && <div className="pt-16 text-center text-[12px] text-muted">在左侧选择一个键查看和编辑</div>}
            {sel && (
              <>
                <div className="mb-2 flex flex-wrap items-center gap-2 text-[12px]">
                  <span className="selectable max-w-[50%] truncate font-mono font-semibold" title={sel}>
                    {sel}
                  </span>
                  <button className="rounded p-0.5 text-muted hover:bg-hover" title="复制键名" aria-label="复制键名" onClick={() => copyText(sel)}>
                    <Copy size={12} />
                  </button>
                  {keyInfo && <span className="rounded bg-panel px-1.5 py-0.5 text-[11px] text-muted">{TYPE_LABEL[keyInfo.kind] ?? keyInfo.kind}</span>}
                  {keyInfo?.encoding && <span className="text-[11px] text-muted">{keyInfo.encoding}</span>}
                  {keyInfo?.len != null && <span className="text-[11px] text-muted">{keyInfo.kind === "string" ? `${keyInfo.len} 字节` : `${keyInfo.len} 项`}</span>}
                  {keyInfo?.memory != null && (
                    <span className="text-[11px] text-muted" title="MEMORY USAGE">
                      {fmtBytes(keyInfo.memory)}
                    </span>
                  )}
                  <span className="flex items-center gap-1 text-[11px] text-muted">
                    TTL
                    <input
                      value={ttlDraft}
                      onChange={(e) => setTtlDraft(e.target.value.replace(/[^\d]/g, ""))}
                      placeholder="永久"
                      aria-label="TTL 秒"
                      className="h-5 w-16 rounded border border-line bg-bg px-1 text-[11px] outline-none focus:border-accent"
                    />
                    <Button
                      disabled={busy}
                      onClick={() =>
                        write(() => redisApi.keyExpire(conn.id, sel, ttlDraft.trim() === "" ? null : Number(ttlDraft)))
                      }
                    >
                      保存
                    </Button>
                    <span className={`ml-1 font-mono ${ttlLive >= 0 && ttlLive < 60 ? "text-danger" : ""}`} data-ttl-live>
                      {ttlText}
                    </span>
                  </span>
                  <span className="flex-1" />
                  <Button onClick={() => setPending({ type: "rename", key: sel })}>重命名</Button>
                  <Button variant="danger" onClick={() => setPending({ type: "deleteKey", key: sel })}>
                    删除
                  </Button>
                </div>

                {kv && kv.type !== "string" && kv.type !== "none" && (
                  <div className="mb-2 flex items-center gap-2 text-[11px]">
                    <div className="relative w-64">
                      <Search size={12} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
                      <input
                        value={memberFilter}
                        onChange={(e) => setMemberFilter(e.target.value)}
                        onKeyDown={(e) => e.key === "Enter" && pickKey(sel, memberFilter)}
                        placeholder={kv.type === "list" ? "按内容筛选（本地）" : "按字段 / 成员筛选，支持 *"}
                        spellCheck={false}
                        className="h-6 w-full rounded border border-line bg-bg pr-2 pl-6 font-mono text-[11px] outline-none focus:border-accent"
                      />
                    </div>
                    {kv.truncated && (
                      <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-amber-700" data-truncated>
                        共 {kv.total ?? "?"} 项，只显示前 {kv.type === "stream" ? 100 : 1000} 项，用筛选缩小范围
                      </span>
                    )}
                    {!kv.truncated && kv.total != null && memberFilter && <span className="text-muted">共 {kv.total} 项</span>}
                  </div>
                )}

                {!kv && <div className="text-[12px] text-muted">读取中…</div>}
                {kv && kv.type === "none" && <div className="text-[12px] text-muted">键不存在（可能已被删除或过期）</div>}
                {kv && kv.type === "string" && isBinaryValue(kv.value) && (
                  <div className="flex flex-col gap-2 text-[12px]" data-binary-value>
                    <div className="rounded bg-amber-400/15 px-2 py-1.5 text-amber-800">
                      这个值是二进制（{(kv.value.$binaryHex.length / 2).toLocaleString()} 字节），不是文本，不能在这里直接编辑——按文本保存会把它写坏。
                    </div>
                    <div>
                      <Button variant="primary" onClick={() => setDecoding({ raw: kv.value as { $binaryHex: string }, title: sel })}>
                        <Binary size={13} /> 解码查看
                      </Button>
                    </div>
                    <pre className="selectable max-h-40 overflow-auto rounded border border-line bg-panel p-2 font-mono text-[11px] break-all whitespace-pre-wrap text-muted">{kv.value.$binaryHex}</pre>
                  </div>
                )}
                {kv && kv.type === "string" && !isBinaryValue(kv.value) && (
                  <div className="flex h-full min-h-[200px] flex-col gap-2">
                    <div className="flex items-center gap-2 text-[11px]">
                      {draftIsJsonLike && (
                        <span className={`flex items-center gap-1 ${draftJson ? "text-green-600" : "text-danger"}`} data-json-state={draftJson ? "valid" : "invalid"}>
                          <Braces size={12} /> {draftJson ? "JSON 有效" : "JSON 格式错误"}
                        </span>
                      )}
                      {draftJson && draftJson !== draft && (
                        <Button onClick={() => setDraft(draftJson)}>格式化</Button>
                      )}
                      {draftJson && (
                        <Button onClick={() => setDraft(minifyJson(draft) ?? draft)}>压缩成一行</Button>
                      )}
                      <span className="flex-1" />
                      <button className="flex items-center gap-1 rounded px-1.5 py-0.5 text-muted hover:bg-hover" title="按 MsgPack / gzip 等方式解码查看（看的是服务器上保存的值，不含未保存的修改）" onClick={() => setDecoding({ raw: String(kv.value ?? ""), title: sel })}>
                        <Binary size={12} /> 解码查看
                      </button>
                      <button className="rounded p-0.5 text-muted hover:bg-hover" title="复制值" aria-label="复制值" onClick={() => copyText(draft)}>
                        <Copy size={12} />
                      </button>
                    </div>
                    <textarea
                      value={draft}
                      onChange={(e) => setDraft(e.target.value)}
                      spellCheck={false}
                      className="min-h-[160px] flex-1 resize-none rounded border border-line bg-panel p-2 font-mono text-[12px] outline-none focus:border-accent"
                    />
                    <div className="flex items-center gap-2">
                      <Button variant="primary" disabled={busy} onClick={() => void saveString()}>
                        <Save size={13} /> 保存
                      </Button>
                      {dirty && (
                        <span className="text-[11px] text-amber-700" data-redis-dirty>
                          有修改还没保存
                        </span>
                      )}
                      {oneLine && (
                        <span className="text-[11px] text-muted" data-json-oneline>
                          服务器上这个值是一行的 JSON，这里排了版方便看；保存时仍然按原来的一行写回去
                        </span>
                      )}
                    </div>
                  </div>
                )}
                {kv && kv.type === "hash" && (
                  <Rows
                    cols={["字段", "值"]}
                    onDecode={(r) => setDecoding({ raw: toRawValue(r[1]), title: `${sel} · ${r[0]}` })}
                    rows={pairs(kv.value)}
                    onEdit={(r) => setEdit({ kind: "hash", a: r[0], b: r[1] })}
                    onDelete={(r) => write(() => redisApi.hashDel(conn.id, sel, r[0]))}
                    onCopy={(r) => copyText(r[1])}
                    add={
                      <>
                        <span className="w-40">
                          <TextInput value={newHash[0]} onChange={(e) => setNewHash([e.target.value, newHash[1]])} placeholder="字段" />
                        </span>
                        <span className="flex-1">
                          <TextInput value={newHash[1]} onChange={(e) => setNewHash([newHash[0], e.target.value])} placeholder="值" />
                        </span>
                        <Button
                          disabled={busy || !newHash[0].trim()}
                          onClick={() =>
                            write(() => redisApi.hashSet(conn.id, sel, newHash[0], newHash[1])).then(() => setNewHash(["", ""]))
                          }
                        >
                          <Plus size={13} /> 添加
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "list" && (
                  <Rows
                    cols={["#", "值"]}
                    onDecode={(r) => setDecoding({ raw: toRawValue(r[1]), title: `${sel} · ${r[0]}` })}
                    // 先按真实的下标编号、再筛选：「修改 / 删除」是按下标做的，筛完再编号的话动的就是另一个元素
                    rows={asList(kv.value)
                      .map((v, i) => [String(i), v])
                      .filter((r) => !memberFilter.trim() || r[1].toLowerCase().includes(memberFilter.trim().toLowerCase()))}
                    onEdit={(r) => setEdit({ kind: "list", a: r[1], b: Number(r[0]) })}
                    onDelete={(r) => write(() => redisApi.listRemove(conn.id, sel, Number(r[0])))}
                    onCopy={(r) => copyText(r[1])}
                    add={
                      <>
                        <span className="flex-1">
                          <TextInput value={newItem} onChange={(e) => setNewItem(e.target.value)} placeholder="值" />
                        </span>
                        <Button
                          disabled={busy || !newItem.trim()}
                          onClick={() => write(() => redisApi.listPush(conn.id, sel, newItem, false)).then(() => setNewItem(""))}
                        >
                          右推
                        </Button>
                        <Button
                          disabled={busy || !newItem.trim()}
                          onClick={() => write(() => redisApi.listPush(conn.id, sel, newItem, true)).then(() => setNewItem(""))}
                        >
                          左推
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "set" && (
                  <Rows
                    cols={["成员"]}
                    onDecode={(r) => setDecoding({ raw: toRawValue(r[0]), title: `${sel} · ${r[0]}` })}
                    rows={asList(kv.value).map((v) => [v])}
                    onDelete={(r) => write(() => redisApi.setRemove(conn.id, sel, r[0]))}
                    onCopy={(r) => copyText(r[0])}
                    add={
                      <>
                        <span className="flex-1">
                          <TextInput value={newItem} onChange={(e) => setNewItem(e.target.value)} placeholder="成员" />
                        </span>
                        <Button
                          disabled={busy || !newItem.trim()}
                          onClick={() => write(() => redisApi.setAdd(conn.id, sel, newItem)).then(() => setNewItem(""))}
                        >
                          <Plus size={13} /> 添加
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "zset" && (
                  <Rows
                    cols={["成员", "分数"]}
                    onDecode={(r) => setDecoding({ raw: toRawValue(r[0]), title: `${sel} · ${r[0]}` })}
                    rows={pairs(kv.value)}
                    onEdit={(r) => setEdit({ kind: "zset", a: r[0], b: r[1] })}
                    onDelete={(r) => write(() => redisApi.zsetRemove(conn.id, sel, r[0]))}
                    onCopy={(r) => copyText(r[0])}
                    add={
                      <>
                        <span className="flex-1">
                          <TextInput value={newItem} onChange={(e) => setNewItem(e.target.value)} placeholder="成员" />
                        </span>
                        <span className="w-24">
                          <TextInput value={newScore} onChange={(e) => setNewScore(e.target.value)} placeholder="分数" />
                        </span>
                        <Button
                          disabled={busy || !newItem.trim() || Number.isNaN(Number(newScore))}
                          onClick={() => write(() => redisApi.zsetAdd(conn.id, sel, newItem, Number(newScore))).then(() => setNewItem(""))}
                        >
                          <Plus size={13} /> 添加
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "stream" && (
                  <pre className="selectable overflow-auto rounded border border-line bg-panel p-2 font-mono text-[11px]">
                    {asText(kv.value)}
                  </pre>
                )}
              </>
            )}
          </div>

          {consoleOpen && (
            <div className="flex h-[200px] shrink-0 flex-col border-t border-line bg-panel">
              <div ref={consoleRef} className="selectable min-h-0 flex-1 overflow-auto px-2 py-1 font-mono text-[12px]">
                {lines.map((l, i) => (
                  <div key={i} className="mb-1">
                    <div className="text-muted">&gt; {l.input}</div>
                    <pre className={`whitespace-pre-wrap ${l.failed ? "text-danger" : ""}`}>{l.output}</pre>
                  </div>
                ))}
              </div>
              {/* 语法提示 / 补全候选 */}
              {(hints.length > 0 || syntax) && (
                <div className="border-t border-line bg-bg px-2 py-1 text-[11px]" data-cmd-hints>
                  {hints.length > 0 ? (
                    <div className="flex flex-wrap gap-x-3 gap-y-0.5">
                      {hints.map((h, i) => (
                        <button
                          key={h.name}
                          className={`rounded px-1 font-mono ${i === hintIdx ? "bg-accent text-white" : "hover:bg-hover"}`}
                          onMouseDown={(e) => e.preventDefault()}
                          onClick={() => acceptHint(h)}
                          title={h.summary}
                        >
                          {h.name}
                          {h.danger && <span className="ml-1 text-[9px]">⚠</span>}
                        </button>
                      ))}
                      <span className="text-muted">Tab 补全</span>
                    </div>
                  ) : (
                    syntax && (
                      <div className="truncate font-mono text-muted">
                        <span className="text-fg">{syntax.name}</span> {syntax.args} <span className="ml-2 font-sans">{syntax.summary}</span>
                      </div>
                    )
                  )}
                </div>
              )}
              <div className="flex items-center gap-1 border-t border-line px-2 py-1">
                <Caret size={13} className="text-muted" />
                <input
                  ref={cmdRef}
                  value={cmd}
                  onChange={(e) => {
                    setCmd(e.target.value);
                    setHintIdx(0);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      // 阻止默认：否则同一次按键的 keypress 会落到刚弹出的确认框按钮上，把它立刻关掉
                      e.preventDefault();
                      runCommand();
                      return;
                    }
                    if (e.key === "Tab" && hints.length) {
                      e.preventDefault();
                      acceptHint(hints[hintIdx] ?? hints[0]);
                      return;
                    }
                    if (e.key === "ArrowRight" && hints.length > 1 && e.altKey) {
                      e.preventDefault();
                      setHintIdx((i) => (i + 1) % hints.length);
                      return;
                    }
                    if (e.key === "ArrowUp") {
                      if (hints.length > 1) {
                        e.preventDefault();
                        setHintIdx((i) => (i - 1 + hints.length) % hints.length);
                      } else if (history.current.length) {
                        histIdx.current = Math.max(0, histIdx.current - 1);
                        setCmd(history.current[histIdx.current] ?? "");
                      }
                    }
                    if (e.key === "ArrowDown") {
                      if (hints.length > 1) {
                        e.preventDefault();
                        setHintIdx((i) => (i + 1) % hints.length);
                      } else if (history.current.length) {
                        histIdx.current = Math.min(history.current.length, histIdx.current + 1);
                        setCmd(history.current[histIdx.current] ?? "");
                      }
                    }
                  }}
                  placeholder="输入 Redis 命令，如 GET user:1、SCAN 0 MATCH a* COUNT 100"
                  spellCheck={false}
                  className="h-6 flex-1 bg-transparent font-mono text-[12px] outline-none"
                />
                <Button disabled={status !== "ready"} onClick={() => runCommand()}>
                  执行
                </Button>
              </div>
            </div>
          )}
        </div>
      </div>

      {pending?.type === "deleteKey" && (
        <ConfirmDialog
          open
          title="删除键"
          message={<>确定删除键「{pending.key}」吗？此操作不可撤销。</>}
          confirmText="删除"
          onClose={() => setPending(null)}
          onConfirm={async () => {
            const key = pending.key;
            // 没删成：原因显示在对话框里，右边开着的键不动（原来不管成没成都把它收起来，像是删掉了）
            await redisApi.keyDelete(conn.id, key);
            if (sel === key) {
              setSel(null);
              setKv(null);
              setLoaded(null);
            }
            setPending(null);
            await loadKeys(0);
          }}
        />
      )}
      {pending?.type === "discard" && (
        <ConfirmDialog
          open
          title="放弃修改？"
          message={<>键「{sel}」的值改了还没保存，切到别的键这些修改就没了。</>}
          confirmText="放弃修改"
          onClose={() => setPending(null)}
          onConfirm={async () => {
            const next = pending.key;
            setPending(null);
            // 放弃：下一次读这个键时拿服务器上的值
            setLoaded(null);
            await pickKey(next);
          }}
        />
      )}
      {pending?.type === "rename" && (
        <PromptDialog
          open
          title="重命名键"
          label="新的键名"
          initial={pending.key}
          onClose={() => setPending(null)}
          onSubmit={async (n) => {
            const old = pending.key;
            if (n !== old) {
              // 没改成（新名字已经有键占着、键已经不在了）：原因显示在对话框里
              await redisApi.keyRename(conn.id, old, n);
              // 改名不动值：右边开着的正是它时，只把名字换过去（文本框里没保存的修改留着），不用重新读
              // （原来改完去读的是旧名字，右边停在「键不存在」上）
              if (sel === old) {
                setSel(n);
                setLoaded((l) => (l && l.key === old ? { ...l, key: n } : l));
              }
              await loadKeys(0);
            }
            setPending(null);
          }}
        />
      )}
      {edit && (
        <PromptDialog
          open
          title={edit.kind === "hash" ? "修改字段值" : edit.kind === "list" ? "修改列表元素" : "修改成员分数"}
          label={edit.kind === "hash" ? edit.a : edit.kind === "list" ? `第 ${edit.b} 项` : edit.a}
          initial={edit.kind === "list" ? edit.a : String(edit.b)}
          onClose={() => setEdit(null)}
          onSubmit={async (v) => {
            const e = edit;
            setEdit(null);
            if (!sel) return;
            if (e.kind === "hash") await write(() => redisApi.hashSet(conn.id, sel, e.a, v));
            else if (e.kind === "list") await write(() => redisApi.listSet(conn.id, sel, Number(e.b), v));
            else await write(() => redisApi.zsetAdd(conn.id, sel, e.a, Number(v)));
          }}
        />
      )}
      {newKey && (
        <NewKeyDialog
          prefix={newKey.prefix}
          onClose={() => setNewKey(null)}
          onCreate={async (key, kind, value, ttl) => {
            await redisApi.keyCreate(conn.id, key, kind, value, ttl);
            setNewKey(null);
            await loadKeys(0);
            expandPrefixes(key);
            await pickKey(key);
          }}
        />
      )}
      {bulk && (
        <Modal
          open
          onOpenChange={(o) => !o && setBulk(null)}
          title="按模式批量删除"
          width={520}
          footer={
            <>
              <Button onClick={() => setBulk(null)}>取消</Button>
              <Button
                variant="danger"
                disabled={busy || bulk.keys.length === 0}
                onClick={async () => {
                  setBusy(true);
                  try {
                    const n = await redisApi.keysDelete(conn.id, bulk.keys);
                    setBulk(null);
                    if (sel && bulk.keys.includes(sel)) {
                      setSel(null);
                      setKv(null);
                    }
                    setLines((l) => [...l, { input: `# 批量删除 ${bulk.pattern}`, output: `已删除 ${n} 个键` }]);
                    await loadKeys(0);
                  } catch (e) {
                    setError(errorMessage(e));
                  } finally {
                    setBusy(false);
                  }
                }}
              >
                删除这 {bulk.keys.length} 个键{bulk.more ? "（仅已列出的）" : ""}
              </Button>
            </>
          }
        >
          <Field label="模式" hint="用 SCAN 匹配，不允许空或 *。先预览，确认无误再删除。">
            <span className="flex gap-2">
              <TextInput
                value={bulkPattern}
                onChange={(e) => setBulkPattern(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && openBulk(bulkPattern)}
                placeholder="如 session:* 或 cache:user:*"
                autoFocus
              />
              <Button onClick={() => openBulk(bulkPattern)}>预览</Button>
            </span>
          </Field>
          {bulk.pattern && (
            <div className="text-[12px]">
              <div className="mb-1 text-muted">
                匹配 {bulk.keys.length} 个键{bulk.more ? "（超过 500，只列出前 500；删除后可再次预览继续）" : ""}
                {info?.protected && <span className="ml-2 text-danger">生产环境，请仔细核对</span>}
              </div>
              <div className="selectable max-h-[240px] overflow-auto rounded border border-line bg-panel p-2 font-mono text-[11px]" data-bulk-list>
                {bulk.keys.length === 0 ? <span className="text-muted">没有匹配的键</span> : bulk.keys.map((k) => <div key={k}>{k}</div>)}
              </div>
            </div>
          )}
        </Modal>
      )}
      {confirmCmd && (
        <ConfirmDialog
          open
          title="生产环境：确认执行危险命令"
          message={
            <>
              当前连接标记为<b>生产环境</b>。确定执行以下命令吗？
              <pre className="mt-2 rounded bg-panel p-2 font-mono text-[12px]">{confirmCmd}</pre>
            </>
          }
          confirmText="执行"
          onClose={() => setConfirmCmd(null)}
          onConfirm={async () => {
            setConfirmCmd(null);
            await runCommand(true);
          }}
        />
      )}
      {pubsubOpen && <RedisPubSub connId={conn.id} onClose={() => setPubsubOpen(false)} />}
      {decoding && <DecodeDialog raw={decoding.raw} title={decoding.title} onClose={() => setDecoding(null)} />}
      {monitorOpen && <RedisMonitor connId={conn.id} protectedConn={!!info?.protected} onClose={() => setMonitorOpen(false)} />}
      <PromptHost sessionPrefix={`redis-tunnel-${conn.id}`} visible={active} />
    </div>
  );
}

/** 新建键：选类型、填值、可设 TTL */
function NewKeyDialog(props: {
  prefix: string;
  onClose: () => void;
  onCreate: (key: string, kind: RedisNewKind, value: unknown, ttl: number | null) => Promise<void>;
}) {
  const [key, setKey] = useState(props.prefix);
  const [kind, setKind] = useState<RedisNewKind>("string");
  const [text, setText] = useState("");
  const [ttl, setTtl] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const hint =
    kind === "string"
      ? "直接填值；JSON 会原样保存"
      : kind === "hash"
        ? "每行一个「字段 值」或「字段=值」，也可以粘贴 JSON 对象"
        : kind === "zset"
          ? "每行一个「成员 分数」，也可以粘贴 JSON 对象 {成员: 分数}"
          : "每行一个元素，也可以粘贴 JSON 数组";

  const parse = (): unknown => {
    const t = text.trim();
    if (kind === "string") return text;
    if (t.startsWith("{") || t.startsWith("[")) return JSON.parse(t);
    const lines = t.split("\n").map((l) => l.trim()).filter(Boolean);
    if (kind === "list" || kind === "set") return lines;
    const obj: Record<string, string> = {};
    for (const l of lines) {
      const m = l.match(/^(\S+?)\s*(?:=|\s)\s*(.*)$/);
      if (!m) throw new Error(`「${l}」缺少值`);
      obj[m[1]] = m[2];
    }
    return obj;
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setErr(null);
    setBusy(true);
    try {
      const v = parse();
      await props.onCreate(key.trim(), kind, v, ttl.trim() ? Number(ttl) : null);
    } catch (ex) {
      setErr(errorMessage(ex));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && props.onClose()}
      title="新建键"
      width={480}
      footer={
        <>
          {err && <span className="mr-auto self-center text-[12px] text-danger">{err}</span>}
          <Button onClick={props.onClose}>取消</Button>
          <Button variant="primary" type="submit" form="new-key-form" disabled={busy || !key.trim() || (kind !== "string" && !text.trim())}>
            创建
          </Button>
        </>
      }
    >
      <form id="new-key-form" onSubmit={submit}>
        <Field label="键名">
          <TextInput autoFocus value={key} onChange={(e) => setKey(e.target.value)} placeholder="如 user:1001" />
        </Field>
        <Field label="类型">
          <Select
            value={kind}
            onChange={setKind}
            options={[
              { value: "string", label: "String" },
              { value: "hash", label: "Hash" },
              { value: "list", label: "List" },
              { value: "set", label: "Set" },
              { value: "zset", label: "ZSet" },
            ]}
          />
        </Field>
        <Field label="值" hint={hint}>
          <textarea
            value={text}
            onChange={(e) => setText(e.target.value)}
            spellCheck={false}
            rows={6}
            aria-label="值"
            className="w-full resize-y rounded border border-line bg-bg p-2 font-mono text-[12px] outline-none focus:border-accent"
          />
        </Field>
        <Field label="TTL（秒）" hint="留空永不过期">
          <TextInput value={ttl} inputMode="numeric" onChange={(e) => setTtl(e.target.value.replace(/[^\d]/g, ""))} placeholder="永久" />
        </Field>
      </form>
    </Modal>
  );
}

/** 通用表格：字段 + 值，行内编辑 / 删除 */
const isBinaryCell = (c: string) => c.startsWith('{"$binaryHex"');

function Rows(props: {
  cols: string[];
  rows: string[][];
  onEdit?: (row: string[]) => void;
  onDelete: (row: string[]) => void;
  onCopy?: (row: string[]) => void;
  /** 「解码查看」这一行的值 */
  onDecode?: (row: string[]) => void;
  add: React.ReactNode;
}) {
  return (
    <div className="flex flex-col gap-2 text-[12px]">
      <div className="overflow-x-auto rounded border border-line">
        <table className="w-full">
          <thead className="bg-panel text-left text-[11px] text-muted">
            <tr>
              {props.cols.map((c) => (
                <th key={c} className="px-2 py-1 font-normal">
                  {c}
                </th>
              ))}
              <th className="w-24 px-2 py-1" />
            </tr>
          </thead>
          <tbody>
            {props.rows.map((r, i) => (
              <ContextMenu.Root key={i}>
                <ContextMenu.Trigger asChild>
              <tr className="border-t border-line">
                {props.cols.map((_, j) => (
                  <td key={j} className="selectable max-w-[420px] truncate px-2 py-1 font-mono" title={r[j]}>
                    {r[j]}
                  </td>
                ))}
                <td className="px-2 py-1 text-right whitespace-nowrap">
                  {props.onDecode && (
                    <button className="mr-2 text-muted hover:text-fg" title="解码查看" onClick={() => props.onDecode!(r)}>
                      <Binary size={12} />
                    </button>
                  )}
                  {/* 二进制的值不能当文本改（会写坏），只能解码查看 */}
                  {props.onEdit && !r.some(isBinaryCell) && (
                    <button className="mr-2 text-muted hover:text-fg" title="修改此项" onClick={() => props.onEdit!(r)}>
                      <Save size={12} />
                    </button>
                  )}
                  <button className="text-muted hover:text-danger" title="删除此项" onClick={() => props.onDelete(r)}>
                    <Trash2 size={12} />
                  </button>
                </td>
              </tr>
                </ContextMenu.Trigger>
                <ContextMenu.Portal>
                  <ContextMenu.Content className={menuCls}>
                    {props.onCopy && (
                      <MenuItem onSelect={() => props.onCopy!(r)}>
                        <Copy size={12} /> 复制值
                      </MenuItem>
                    )}
                    {props.onDecode && (
                      <MenuItem onSelect={() => props.onDecode!(r)}>
                        <Binary size={12} /> 解码查看…
                      </MenuItem>
                    )}
                    {props.onEdit && !r.some(isBinaryCell) && <MenuItem onSelect={() => props.onEdit!(r)}>修改…</MenuItem>}
                    <MenuItem onSelect={() => props.onDelete(r)} danger>
                      删除此项
                    </MenuItem>
                  </ContextMenu.Content>
                </ContextMenu.Portal>
              </ContextMenu.Root>
            ))}
            {props.rows.length === 0 && (
              <tr>
                <td colSpan={props.cols.length + 1} className="px-2 py-2 text-muted">
                  空
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
      <div className="flex items-center gap-2">{props.add}</div>
    </div>
  );
}

// ---------------- 按 ":" 分组的 key 树 ----------------

interface Node {
  name: string;
  path: string;
  children: Node[];
  /** 到这个节点为止本身就是完整的键 */
  leaf?: string;
}

/** 所有有子节点的前缀路径（展开全部用） */
function allPrefixes(nodes: Node[]): string[] {
  const out: string[] = [];
  const walk = (n: Node) => {
    if (n.children.length) {
      out.push(n.path);
      n.children.forEach(walk);
    }
  };
  nodes.forEach(walk);
  return out;
}

function countLeaves(n: Node): number {
  return (n.leaf ? 1 : 0) + n.children.reduce((sum, c) => sum + countLeaves(c), 0);
}

function buildTree(keys: string[]): Node[] {
  const roots: Node[] = [];
  const find = (list: Node[], name: string, path: string): Node => {
    let n = list.find((x) => x.name === name);
    if (!n) {
      n = { name, path, children: [] };
      list.push(n);
    }
    return n;
  };
  for (const key of keys) {
    const parts = key.split(":");
    let list = roots;
    let path = "";
    for (let i = 0; i < parts.length - 1; i++) {
      path = path ? `${path}:${parts[i]}` : parts[i];
      list = find(list, parts[i], path).children;
    }
    const node = find(list, parts[parts.length - 1], key);
    node.leaf = key;
  }
  return roots;
}
