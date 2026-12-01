import { ChevronDown, ChevronRight, ChevronRight as Caret, Loader2, Plus, RefreshCw, Save, Search, Terminal, Trash2, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { Button, ConfirmDialog, PromptDialog, Select, TextInput } from "../../components/ui";
import { errorMessage, redisApi, type Connection, type RedisInfo, type RedisKeyInfo, type RedisKeyValue } from "../../lib/ipc";
import { PromptHost } from "../ssh/PromptDialogs";

/** 后端把 hash / zset 的平铺数组转成 [字段, 值] / [成员, 分数] 对 */
function pairs(v: unknown): [string, string][] {
  const out: [string, string][] = [];
  if (!Array.isArray(v)) return out;
  for (let i = 0; i + 1 < v.length; i += 2) out.push([String(v[i]), String(v[i + 1])]);
  return out;
}

function asList(v: unknown): string[] {
  return Array.isArray(v) ? v.map((x) => (typeof x === "string" ? x : JSON.stringify(x))) : [];
}

function asText(v: unknown): string {
  return typeof v === "string" ? v : JSON.stringify(v, null, 2);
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

export function RedisView({ conn, active }: { conn: Connection; active: boolean }) {
  const [status, setStatus] = useState<"connecting" | "ready" | "error">("connecting");
  const [info, setInfo] = useState<RedisInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [db, setDb] = useState(Number(conn.options.db ?? 0));
  const [pattern, setPattern] = useState("");
  const [applied, setApplied] = useState("");
  const [keys, setKeys] = useState<string[]>([]);
  const [cursor, setCursor] = useState(0);
  const [scanning, setScanning] = useState(false);
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());

  const [sel, setSel] = useState<string | null>(null);
  const [keyInfo, setKeyInfo] = useState<RedisKeyInfo | null>(null);
  const [kv, setKv] = useState<RedisKeyValue | null>(null);
  const [draft, setDraft] = useState("");
  const [ttlDraft, setTtlDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<{ type: "deleteKey" | "rename"; key: string } | null>(null);
  const [edit, setEdit] = useState<{ kind: "hash" | "list" | "zset"; a: string; b: number | string } | null>(null);

  // 新增行的输入
  const [newHash, setNewHash] = useState<[string, string]>(["", ""]);
  const [newItem, setNewItem] = useState("");
  const [newScore, setNewScore] = useState("0");

  // 命令行
  const [consoleOpen, setConsoleOpen] = useState(false);
  const [lines, setLines] = useState<{ input: string; output: string; failed?: boolean }[]>([]);
  const [cmd, setCmd] = useState("");
  const history = useRef<string[]>([]);
  const histIdx = useRef(-1);
  const consoleRef = useRef<HTMLDivElement>(null);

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

  async function pickKey(key: string) {
    setSel(key);
    setKv(null);
    setKeyInfo(null);
    try {
      const [i, v] = await Promise.all([redisApi.keyInfo(conn.id, key), redisApi.keyValue(conn.id, key)]);
      setKeyInfo(i);
      setKv(v);
      setDraft(asText(v.value));
      setTtlDraft(v.ttl >= 0 ? String(v.ttl) : "");
    } catch (e) {
      setError(errorMessage(e));
    }
  }

  async function reloadKey() {
    if (sel) await pickKey(sel);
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

  const toggleGroup = (path: string) =>
    setCollapsed((s) => {
      const n = new Set(s);
      if (n.has(path)) n.delete(path);
      else n.add(path);
      return n;
    });

  const runCommand = async () => {
    const line = cmd.trim();
    if (!line) return;
    history.current.push(line);
    histIdx.current = history.current.length;
    setCmd("");
    try {
      const out = await redisApi.exec(conn.id, line);
      setLines((l) => [...l, { input: line, output: asText(out) }]);
      // 结构可能变了，刷新
      await loadKeys(0);
      if (sel) await pickKey(sel);
    } catch (e) {
      setLines((l) => [...l, { input: line, output: errorMessage(e), failed: true }]);
    }
  };

  const ttlText = kv && kv.ttl >= 0 ? `${kv.ttl}s` : "永久";

  const renderNode = (n: Node, depth: number): React.ReactNode => {
    const hasChildren = n.children.length > 0;
    // 既是一个键、又有子节点的前缀（如 a 和 a:b 同时存在）
    const isLeaf = n.leaf !== undefined && !hasChildren;
    const open = !collapsed.has(n.path);
    return (
      <div key={n.path}>
        <div
          role="treeitem"
          tabIndex={0}
          className={`flex h-[24px] cursor-default items-center gap-1 pr-2 text-[12px] select-none hover:bg-hover ${
            sel !== null && n.leaf === sel ? "bg-selected" : ""
          }`}
          style={{ paddingLeft: 8 + depth * 14 }}
          aria-label={n.leaf ?? n.path}
          onClick={() => {
            if (isLeaf) pickKey(n.leaf!);
            else if (n.leaf) pickKey(n.leaf);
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
        {hasChildren && open && n.children.map((c) => renderNode(c, depth + 1))}
      </div>
    );
  };

  return (
    <div className="flex h-full flex-col bg-bg">
      {/* 顶栏 */}
      <div className="flex h-[34px] shrink-0 items-center gap-2 border-b border-line px-2 text-[12px]">
        <span className={`h-2 w-2 rounded-full ${status === "ready" ? "bg-green-500" : status === "connecting" ? "animate-pulse bg-amber-500" : "bg-red-500"}`} />
        <span className="font-medium">{conn.name}</span>
        <span className="text-muted">
          {conn.host}
          {conn.port ? `:${conn.port}` : ""}
          {info?.version ? ` · Redis ${info.version}` : ""}
          {info ? ` · ${info.dbSize} keys` : ""}
          {info?.viaTunnel ? " · 经 SSH 隧道" : ""}
        </span>
        <span className="flex-1" />
        <span className="flex items-center gap-1">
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
          </div>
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
                  <span className="selectable max-w-[60%] truncate font-mono font-semibold" title={sel}>
                    {sel}
                  </span>
                  {keyInfo && <span className="rounded bg-panel px-1.5 py-0.5 text-[11px] text-muted">{TYPE_LABEL[keyInfo.kind] ?? keyInfo.kind}</span>}
                  {keyInfo?.encoding && <span className="text-[11px] text-muted">{keyInfo.encoding}</span>}
                  {keyInfo?.len != null && <span className="text-[11px] text-muted">{keyInfo.len} 项</span>}
                  <span className="flex items-center gap-1 text-[11px] text-muted">
                    TTL
                    <input
                      value={ttlDraft}
                      onChange={(e) => setTtlDraft(e.target.value.replace(/[^\d]/g, ""))}
                      placeholder="永久"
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
                    <span className="ml-1">{ttlText}</span>
                  </span>
                  <span className="flex-1" />
                  <Button onClick={() => setPending({ type: "rename", key: sel })}>重命名</Button>
                  <Button variant="danger" onClick={() => setPending({ type: "deleteKey", key: sel })}>
                    删除
                  </Button>
                </div>

                {!kv && <div className="text-[12px] text-muted">读取中…</div>}
                {kv && kv.type === "none" && <div className="text-[12px] text-muted">键不存在（可能已被删除或过期）</div>}
                {kv && kv.type === "string" && (
                  <div className="flex h-full min-h-[200px] flex-col gap-2">
                    <textarea
                      value={draft}
                      onChange={(e) => setDraft(e.target.value)}
                      spellCheck={false}
                      className="min-h-[160px] flex-1 resize-none rounded border border-line bg-panel p-2 font-mono text-[12px] outline-none focus:border-accent"
                    />
                    <div>
                      <Button
                        variant="primary"
                        disabled={busy}
                        onClick={() =>
                          write(() =>
                            redisApi.stringSet(conn.id, sel, draft, ttlDraft.trim() === "" ? null : Number(ttlDraft)),
                          )
                        }
                      >
                        <Save size={13} /> 保存
                      </Button>
                    </div>
                  </div>
                )}
                {kv && kv.type === "hash" && (
                  <Rows
                    cols={["字段", "值"]}
                    rows={pairs(kv.value)}
                    onEdit={(r) => setEdit({ kind: "hash", a: r[0], b: r[1] })}
                    onDelete={(r) => write(() => redisApi.hashDel(conn.id, sel, r[0]))}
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
                    rows={asList(kv.value).map((v, i) => [String(i), v])}
                    onEdit={(r) => setEdit({ kind: "list", a: r[1], b: Number(r[0]) })}
                    onDelete={(r) => write(() => redisApi.listRemove(conn.id, sel, Number(r[0])))}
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
                    rows={asList(kv.value).map((v) => [v])}
                    onDelete={(r) => write(() => redisApi.setRemove(conn.id, sel, r[0]))}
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
                    rows={pairs(kv.value)}
                    onEdit={(r) => setEdit({ kind: "zset", a: r[0], b: r[1] })}
                    onDelete={(r) => write(() => redisApi.zsetRemove(conn.id, sel, r[0]))}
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
            <div className="flex h-[180px] shrink-0 flex-col border-t border-line bg-panel">
              <div ref={consoleRef} className="selectable min-h-0 flex-1 overflow-auto px-2 py-1 font-mono text-[12px]">
                {lines.map((l, i) => (
                  <div key={i} className="mb-1">
                    <div className="text-muted">&gt; {l.input}</div>
                    <pre className={`whitespace-pre-wrap ${l.failed ? "text-danger" : ""}`}>{l.output}</pre>
                  </div>
                ))}
              </div>
              <div className="flex items-center gap-1 border-t border-line px-2 py-1">
                <Caret size={13} className="text-muted" />
                <input
                  value={cmd}
                  onChange={(e) => setCmd(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") runCommand();
                    if (e.key === "ArrowUp" && history.current.length) {
                      histIdx.current = Math.max(0, histIdx.current - 1);
                      setCmd(history.current[histIdx.current] ?? "");
                    }
                    if (e.key === "ArrowDown" && history.current.length) {
                      histIdx.current = Math.min(history.current.length, histIdx.current + 1);
                      setCmd(history.current[histIdx.current] ?? "");
                    }
                  }}
                  placeholder="输入 Redis 命令，如 GET user:1、SCAN 0 MATCH a* COUNT 100"
                  spellCheck={false}
                  className="h-6 flex-1 bg-transparent font-mono text-[12px] outline-none"
                />
                <Button disabled={status !== "ready"} onClick={runCommand}>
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
            await write(() => redisApi.keyDelete(conn.id, pending.key));
            setSel(null);
            setKv(null);
            setPending(null);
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
            await write(() => redisApi.keyRename(conn.id, old, n));
            setSel(n);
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
      <PromptHost sessionPrefix={`redis-tunnel-${conn.id}`} visible={active} />
    </div>
  );
}

/** 通用表格：字段 + 值，行内编辑 / 删除 */
function Rows(props: {
  cols: string[];
  rows: string[][];
  onEdit?: (row: string[]) => void;
  onDelete: (row: string[]) => void;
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
              <tr key={i} className="border-t border-line">
                {props.cols.map((_, j) => (
                  <td key={j} className="selectable max-w-[420px] truncate px-2 py-1 font-mono" title={r[j]}>
                    {r[j]}
                  </td>
                ))}
                <td className="px-2 py-1 text-right">
                  {props.onEdit && (
                    <button className="mr-2 text-muted hover:text-fg" title="修改此项" onClick={() => props.onEdit!(r)}>
                      <Save size={12} />
                    </button>
                  )}
                  <button className="text-muted hover:text-danger" title="删除此项" onClick={() => props.onDelete(r)}>
                    <Trash2 size={12} />
                  </button>
                </td>
              </tr>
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
