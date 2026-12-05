// Redis 监控：各节点的 INFO 概览 + 慢日志。数据都是后端按节点取回来的，这里只做展示和换算。
import { ArrowDown, RefreshCw, Search, ShieldAlert, Trash2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";

import { Button, ConfirmDialog, Modal } from "../../components/ui";
import { errorMessage, redisApi, type RedisNodeInfo, type RedisSlowLog } from "../../lib/ipc";

const REFRESH_MS = 3000;

function get(n: RedisNodeInfo, section: string, key: string): string | undefined {
  return n.sections.find((s) => s.name.toLowerCase() === section.toLowerCase())?.items.find(([k]) => k === key)?.[1];
}
const num = (v: string | undefined) => (v === undefined || v === "" || Number.isNaN(Number(v)) ? undefined : Number(v));

function fmtBytes(n: number | undefined): string {
  if (n === undefined) return "—";
  if (n < 1024) return `${n} B`;
  if (n < 1024 ** 2) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 ** 3) return `${(n / 1024 ** 2).toFixed(1)} MB`;
  return `${(n / 1024 ** 3).toFixed(2)} GB`;
}

function fmtUptime(sec: number | undefined): string {
  if (sec === undefined) return "—";
  const d = Math.floor(sec / 86400);
  const h = Math.floor((sec % 86400) / 3600);
  const m = Math.floor((sec % 3600) / 60);
  if (d > 0) return `${d} 天 ${h} 小时`;
  if (h > 0) return `${h} 小时 ${m} 分`;
  return m > 0 ? `${m} 分钟` : `${sec} 秒`;
}

/** 微秒 → 人能读的耗时 */
export function fmtMicros(us: number): string {
  if (us < 1000) return `${us} µs`;
  if (us < 1_000_000) return `${(us / 1000).toFixed(us < 10_000 ? 2 : 1)} ms`;
  return `${(us / 1_000_000).toFixed(2)} s`;
}

/** Keyspace 小节里各库的键数之和（`db0: keys=3,expires=0,…`） */
function totalKeys(n: RedisNodeInfo): number | undefined {
  const ks = n.sections.find((s) => s.name.toLowerCase() === "keyspace");
  if (!ks) return n.error ? undefined : 0;
  return ks.items.reduce((a, [, v]) => a + (Number(/keys=(\d+)/.exec(v)?.[1]) || 0), 0);
}

function hitRate(n: RedisNodeInfo): string {
  const [h, m] = [num(get(n, "Stats", "keyspace_hits")), num(get(n, "Stats", "keyspace_misses"))];
  if (h === undefined || m === undefined || h + m === 0) return "—";
  return `${((h / (h + m)) * 100).toFixed(1)}%`;
}

export function RedisMonitor({ connId, protectedConn, onClose }: { connId: string; protectedConn: boolean; onClose: () => void }) {
  const [tab, setTab] = useState<"overview" | "slowlog">("overview");
  const [nodes, setNodes] = useState<RedisNodeInfo[] | null>(null);
  const [infoError, setInfoError] = useState<string | null>(null);
  const [auto, setAuto] = useState(true);
  const [picked, setPicked] = useState<string | null>(null);
  const [filter, setFilter] = useState("");
  const [slow, setSlow] = useState<RedisSlowLog | null>(null);
  const [slowError, setSlowError] = useState<string | null>(null);
  const [slowBusy, setSlowBusy] = useState(false);
  const [byDuration, setByDuration] = useState(false);
  const [confirmReset, setConfirmReset] = useState(false);

  const loadInfo = useCallback(
    () =>
      redisApi
        .info(connId)
        .then((n) => {
          setNodes(n);
          setInfoError(null);
        })
        .catch((e) => setInfoError(errorMessage(e))),
    [connId],
  );
  const loadSlow = useCallback(() => {
    setSlowBusy(true);
    return redisApi
      .slowlog(connId, 128)
      .then((s) => {
        setSlow(s);
        setSlowError(null);
      })
      .catch((e) => setSlowError(errorMessage(e)))
      .finally(() => setSlowBusy(false));
  }, [connId]);

  // 概览页：打开时取一次，之后每几秒刷新（可关）
  useEffect(() => {
    if (tab !== "overview") return;
    void loadInfo();
    if (!auto) return;
    const t = setInterval(() => void loadInfo(), REFRESH_MS);
    return () => clearInterval(t);
  }, [tab, auto, loadInfo]);

  const current = nodes?.find((n) => n.node === picked) ?? nodes?.find((n) => !n.error) ?? nodes?.[0] ?? null;
  const q = filter.trim().toLowerCase();
  const sections = useMemo(() => {
    if (!current) return [];
    return current.sections.map((s) => ({ ...s, items: q ? s.items.filter(([k, v]) => k.toLowerCase().includes(q) || v.toLowerCase().includes(q)) : s.items })).filter((s) => s.items.length > 0);
  }, [current, q]);

  const entries = useMemo(() => {
    if (!slow) return [];
    return byDuration ? [...slow.entries].sort((a, b) => b.micros - a.micros) : slow.entries;
  }, [slow, byDuration]);
  const multiNode = (nodes?.length ?? 0) > 1 || new Set(slow?.entries.map((e) => e.node)).size > 1;

  const th = "border-b border-line px-2 py-1 font-medium";
  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title="Redis 监控" width={940}>
      <div className="text-[12px]" data-redis-monitor>
        <div className="mb-2 flex items-center gap-1">
          {(["overview", "slowlog"] as const).map((t) => (
            <button key={t} role="tab" aria-selected={tab === t} className={`rounded px-2.5 py-1 ${tab === t ? "bg-selected" : "text-muted hover:bg-hover"}`}
              onClick={() => {
                setTab(t);
                // 每次切到慢日志都重新取一次
                if (t === "slowlog") void loadSlow();
              }}
            >
              {t === "overview" ? "概览" : "慢日志"}
            </button>
          ))}
          <span className="flex-1" />
          {tab === "overview" ? (
            <>
              <label className="flex items-center gap-1 text-[11px] text-muted">
                <input type="checkbox" checked={auto} onChange={(e) => setAuto(e.target.checked)} /> 每 {REFRESH_MS / 1000} 秒自动刷新
              </label>
              <button className="rounded p-1 text-muted hover:bg-hover" title="立即刷新" aria-label="立即刷新" onClick={() => void loadInfo()}>
                <RefreshCw size={13} />
              </button>
            </>
          ) : (
            <>
              <button className="rounded p-1 text-muted hover:bg-hover" title="刷新慢日志" aria-label="刷新慢日志" onClick={() => void loadSlow()}>
                <RefreshCw size={13} className={slowBusy ? "animate-spin" : ""} />
              </button>
              <Button disabled={!slow || (slow.total ?? slow.entries.length) === 0} onClick={() => setConfirmReset(true)}>
                <Trash2 size={12} /> 清空慢日志
              </Button>
            </>
          )}
        </div>

        {tab === "overview" && (
          <>
            {infoError && <div className="mb-2 rounded bg-red-500/10 px-2 py-1 text-danger">{infoError}</div>}
            {!nodes && !infoError && <div className="text-muted">读取中…</div>}
            {nodes && (
              <>
                <div className="overflow-x-auto rounded border border-line">
                  <table className="w-full border-collapse" data-monitor-nodes>
                    <thead className="bg-panel text-left text-[11px] text-muted">
                      <tr>
                        <th className={th}>节点</th>
                        <th className={th}>角色</th>
                        <th className={th}>版本</th>
                        <th className={th}>已运行</th>
                        <th className={`${th} text-right`}>内存</th>
                        <th className={`${th} text-right`}>上限</th>
                        <th className={`${th} text-right`}>客户端</th>
                        <th className={`${th} text-right`}>每秒命令</th>
                        <th className={`${th} text-right`}>键数</th>
                        <th className={`${th} text-right`}>命中率</th>
                      </tr>
                    </thead>
                    <tbody>
                      {nodes.map((n) => {
                        const max = num(get(n, "Memory", "maxmemory"));
                        const replicas = num(get(n, "Replication", "connected_slaves"));
                        const role = get(n, "Replication", "role");
                        return (
                          <tr
                            key={n.node}
                            data-node={n.node}
                            className={`cursor-default border-t border-line ${current?.node === n.node ? "bg-selected/50" : "hover:bg-hover"}`}
                            onClick={() => setPicked(n.node)}
                          >
                            <td className="selectable px-2 py-1 font-mono">{n.node}</td>
                            {n.error ? (
                              <td colSpan={9} className="px-2 py-1 text-danger" title={n.error}>
                                取不到：{n.error}
                              </td>
                            ) : (
                              <>
                                <td className="px-2 py-1">
                                  {role === "master" ? "主" : role === "slave" ? "从" : (role ?? "—")}
                                  {replicas ? <span className="text-muted">（{replicas} 个从节点）</span> : null}
                                </td>
                                <td className="px-2 py-1">{get(n, "Server", "redis_version") ?? "—"}</td>
                                <td className="px-2 py-1">{fmtUptime(num(get(n, "Server", "uptime_in_seconds")))}</td>
                                <td className="px-2 py-1 text-right font-mono">{fmtBytes(num(get(n, "Memory", "used_memory")))}</td>
                                <td className="px-2 py-1 text-right font-mono">{max === undefined ? "—" : max === 0 ? "不限" : fmtBytes(max)}</td>
                                <td className="px-2 py-1 text-right font-mono">{get(n, "Clients", "connected_clients") ?? "—"}</td>
                                <td className="px-2 py-1 text-right font-mono">{get(n, "Stats", "instantaneous_ops_per_sec") ?? "—"}</td>
                                <td className="px-2 py-1 text-right font-mono">{totalKeys(n)?.toLocaleString() ?? "—"}</td>
                                <td className="px-2 py-1 text-right font-mono">{hitRate(n)}</td>
                              </>
                            )}
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
                {nodes.length > 1 && (
                  <div className="mt-1 text-[11px] text-muted" data-monitor-sum>
                    合计：内存 {fmtBytes(nodes.reduce((a, n) => a + (num(get(n, "Memory", "used_memory")) ?? 0), 0))}，键数 {nodes.reduce((a, n) => a + (totalKeys(n) ?? 0), 0).toLocaleString()}，每秒命令{" "}
                    {nodes.reduce((a, n) => a + (num(get(n, "Stats", "instantaneous_ops_per_sec")) ?? 0), 0)}
                    。点某一行看它的全部指标。
                  </div>
                )}

                {current && !current.error && (
                  <>
                    <div className="mt-3 mb-1 flex items-center gap-2">
                      <span className="text-[11px] font-medium text-muted">
                        全部指标 · <span className="font-mono">{current.node}</span>
                      </span>
                      <span className="flex-1" />
                      <div className="relative w-56">
                        <Search size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
                        <input value={filter} onChange={(e) => setFilter(e.target.value)} placeholder="筛选指标，如 memory" spellCheck={false} className="h-6 w-full rounded border border-line bg-bg pr-2 pl-7 text-[12px] outline-none focus:border-accent" />
                      </div>
                    </div>
                    <div className="max-h-[38vh] overflow-auto rounded border border-line" data-monitor-detail>
                      {sections.map((s) => (
                        <div key={s.name}>
                          <div className="sticky top-0 bg-panel px-2 py-0.5 text-[11px] font-medium text-muted">{s.name || "其他"}</div>
                          <div className="grid grid-cols-2 gap-x-4 px-2 py-1">
                            {s.items.map(([k, v]) => (
                              <div key={k} className="flex gap-2 border-b border-line/40 py-0.5">
                                <span className="selectable shrink-0 font-mono text-muted">{k}</span>
                                <span className="selectable ml-auto min-w-0 truncate font-mono" title={v}>
                                  {v}
                                </span>
                              </div>
                            ))}
                          </div>
                        </div>
                      ))}
                      {sections.length === 0 && <div className="px-2 py-3 text-muted">没有符合的指标</div>}
                    </div>
                  </>
                )}
              </>
            )}
          </>
        )}

        {tab === "slowlog" && (
          <>
            {slowError && <div className="mb-2 rounded bg-red-500/10 px-2 py-1 text-danger">{slowError}</div>}
            {!slow && !slowError && <div className="text-muted">读取中…</div>}
            {slow && (
              <>
                <div className="mb-1 text-muted" data-slow-summary>
                  {slow.thresholdMicros === null
                    ? "记录阈值未知（服务器不允许读取配置）。"
                    : slow.thresholdMicros < 0
                      ? "慢日志现在是关闭的（slowlog-log-slower-than 为负数），下面是之前留下的记录。"
                      : `服务器记录执行超过 ${fmtMicros(slow.thresholdMicros)} 的命令。`}
                  {slow.total !== null && ` 现存 ${slow.total.toLocaleString()} 条${slow.total > slow.entries.length ? `，这里显示最近 ${slow.entries.length} 条` : ""}。`}
                  {" "}耗时只算命令执行本身，不含排队和网络。
                </div>
                {slow.errors.map((e) => (
                  <div key={e} className="mb-1 rounded bg-red-500/10 px-2 py-1 text-danger">
                    {e}
                  </div>
                ))}
                <div className="max-h-[52vh] overflow-auto rounded border border-line">
                  <table className="w-full border-collapse" data-slowlog>
                    <thead className="sticky top-0 bg-panel text-left text-[11px] text-muted">
                      <tr>
                        <th className={`${th} cursor-pointer hover:bg-hover`} onClick={() => setByDuration(false)} aria-sort={byDuration ? "none" : "descending"}>
                          <span className="inline-flex items-center gap-1">时间{!byDuration && <ArrowDown size={11} />}</span>
                        </th>
                        <th className={`${th} cursor-pointer text-right hover:bg-hover`} onClick={() => setByDuration(true)} aria-sort={byDuration ? "descending" : "none"}>
                          <span className="inline-flex items-center gap-1">耗时{byDuration && <ArrowDown size={11} />}</span>
                        </th>
                        <th className={th}>命令</th>
                        <th className={th}>客户端</th>
                        {multiNode && <th className={th}>节点</th>}
                      </tr>
                    </thead>
                    <tbody>
                      {entries.map((e) => (
                        <tr key={`${e.node}#${e.id}`} className="border-t border-line align-top">
                          <td className="px-2 py-1 whitespace-nowrap text-muted">{new Date(e.time * 1000).toLocaleString()}</td>
                          <td className={`px-2 py-1 text-right font-mono whitespace-nowrap ${e.micros >= 100_000 ? "text-danger" : ""}`}>{fmtMicros(e.micros)}</td>
                          <td className="selectable px-2 py-1 font-mono break-all">{e.command}</td>
                          <td className="px-2 py-1 font-mono whitespace-nowrap text-muted">
                            {e.client ?? ""}
                            {e.clientName ? ` (${e.clientName})` : ""}
                          </td>
                          {multiNode && <td className="px-2 py-1 font-mono whitespace-nowrap text-muted">{e.node}</td>}
                        </tr>
                      ))}
                    </tbody>
                  </table>
                  {entries.length === 0 && <div className="px-2 py-6 text-center text-muted">没有慢日志</div>}
                </div>
              </>
            )}
          </>
        )}
      </div>

      {confirmReset && (
        <ConfirmDialog
          open
          title="清空慢日志？"
          message={
            <>
              {protectedConn && (
                <div className="mb-2 flex items-center gap-1 rounded bg-danger/15 px-2 py-1 text-danger">
                  <ShieldAlert size={13} /> 这是生产环境的连接。
                </div>
              )}
              会清掉服务器上{multiNode ? "所有节点" : ""}保存的慢日志记录（SLOWLOG RESET），其他人也看不到了。数据不受影响。
            </>
          }
          confirmText="清空"
          onClose={() => setConfirmReset(false)}
          onConfirm={async () => {
            try {
              // 用户已在这个确认框里点了清空，生产连接不再弹第二次
              await redisApi.slowlogReset(connId, true);
              await loadSlow();
            } catch (e) {
              setSlowError(errorMessage(e));
            }
          }}
        />
      )}
    </Modal>
  );
}
