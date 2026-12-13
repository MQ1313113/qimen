// 终端底部的一行服务器状态：系统、CPU、负载、内存、硬盘、网络、运行时长（参考 MobaXterm）。
// 后端另开通道执行一段固定的只读脚本，不往用户的 shell 里输入任何东西；这里只管定时取样和换算。
import { useEffect, useState } from "react";

import { errorMessage, monitorApi, type MonitorSample } from "../../lib/ipc";

/** 两次取样的间隔 */
const INTERVAL_MS = 3000;
/** 取不到时放慢，别一直去烦一台不让执行命令的服务器 */
const RETRY_MS = 30000;

interface State {
  /** 这份数据属于哪个会话：换了会话（重连）就不算数 */
  sessionId: string;
  cur: MonitorSample | null;
  prev: MonitorSample | null;
  error: string;
}

export function fmtKb(kb: number): string {
  if (kb >= 1024 * 1024 * 1024) return `${(kb / 1024 / 1024 / 1024).toFixed(1)}T`;
  if (kb >= 1024 * 1024) return `${(kb / 1024 / 1024).toFixed(1)}G`;
  if (kb >= 1024) return `${Math.round(kb / 1024)}M`;
  return `${kb}K`;
}

export function fmtRate(bytesPerSec: number): string {
  if (bytesPerSec >= 1024 * 1024) return `${(bytesPerSec / 1024 / 1024).toFixed(1)} MB/s`;
  if (bytesPerSec >= 1024) return `${(bytesPerSec / 1024).toFixed(1)} KB/s`;
  return `${Math.round(bytesPerSec)} B/s`;
}

export function fmtUptime(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return `${d} 天 ${h} 小时`;
  if (h > 0) return `${h} 小时 ${m} 分`;
  return `${m} 分钟`;
}

/** CPU 使用率（%）：相邻两次的差。只有一次取样、或者计数没动（倒退了：服务器重启过）时算不出来 */
export function cpuPercent(prev: MonitorSample | null, cur: MonitorSample): number | null {
  if (!prev || prev.cpuTotal == null || prev.cpuIdle == null || cur.cpuTotal == null || cur.cpuIdle == null) return null;
  const total = cur.cpuTotal - prev.cpuTotal;
  const idle = cur.cpuIdle - prev.cpuIdle;
  if (total <= 0 || idle < 0) return null;
  return Math.min(100, Math.max(0, (1 - idle / total) * 100));
}

/** 网络速率（字节 / 秒）：[收, 发] */
export function netRate(prev: MonitorSample | null, cur: MonitorSample): [number, number] | null {
  if (!prev || prev.netRx == null || prev.netTx == null || cur.netRx == null || cur.netTx == null) return null;
  const secs = (cur.atMs - prev.atMs) / 1000;
  const rx = cur.netRx - prev.netRx;
  const tx = cur.netTx - prev.netTx;
  if (secs <= 0 || rx < 0 || tx < 0) return null;
  return [rx / secs, tx / secs];
}

function tone(pct: number): string {
  return pct >= 90 ? "text-red-500" : pct >= 75 ? "text-amber-500" : "";
}

function Item({ name, label, title, className, children }: { name: string; label?: string; title?: string; className?: string; children: React.ReactNode }) {
  return (
    <span data-monitor={name} title={title} className={`shrink-0 whitespace-nowrap ${className ?? ""}`}>
      {label && <span className="text-muted">{label} </span>}
      {children}
    </span>
  );
}

export function MonitorBar({ sessionId, enabled }: { sessionId: string; enabled: boolean }) {
  const [state, setState] = useState<State>({ sessionId: "", cur: null, prev: null, error: "" });
  /** 用户在取不到状态时点了「不再显示」的那次连接（重新连接后是新的会话，会再试） */
  const [hiddenFor, setHiddenFor] = useState("");
  const hidden = hiddenFor === sessionId;

  useEffect(() => {
    if (!enabled || !sessionId || hidden) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      let next = INTERVAL_MS;
      try {
        const s = await monitorApi.sample(sessionId);
        if (stopped) return;
        setState((old) => ({ sessionId, cur: s, prev: old.sessionId === sessionId ? old.cur : null, error: "" }));
        // 这一次是等到时限才回来的（服务器上有东西卡住了）：别三秒一次地去催一台已经不对劲的服务器
        if (s.timedOut) next = RETRY_MS;
      } catch (e) {
        if (stopped) return;
        // 取不到：留着上一次的数没有意义（会让人以为是现在的），清掉并说明
        setState({ sessionId, cur: null, prev: null, error: errorMessage(e) });
        next = RETRY_MS;
      }
      timer = setTimeout(tick, next);
    };
    void tick();
    return () => {
      stopped = true;
      if (timer) clearTimeout(timer);
    };
  }, [sessionId, enabled, hidden]);

  if (hidden) return null;
  const mine = state.sessionId === sessionId;
  const cur = mine ? state.cur : null;
  const prev = mine ? state.prev : null;
  const error = mine ? state.error : "";

  if (!cur) {
    return (
      <div data-monitor-bar className="flex h-6 shrink-0 items-center border-t border-line px-2 text-[11px] text-muted" title={error || undefined}>
        {/* 后端的话里已经说了是「状态」的就不再加前缀（原来是「服务器状态取不到：…取不到运行状态」） */}
        <span className="truncate">{error ? (error.includes("状态") ? error : `服务器状态取不到：${error}`) : "正在读取服务器状态…"}</span>
        {error && (
          <button className="ml-auto shrink-0 rounded px-1 hover:bg-hover" title="这次连接不再显示这一栏（这台服务器取不到状态时不用一直占着一行；要全部关掉在「设置」里）" onClick={() => setHiddenFor(sessionId)}>
            不再显示
          </button>
        )}
      </div>
    );
  }

  const cpu = cpuPercent(prev, cur);
  const net = netRate(prev, cur);
  const memUsed = cur.memTotalKb != null && cur.memAvailKb != null ? cur.memTotalKb - cur.memAvailKb : null;
  const memPct = memUsed != null && cur.memTotalKb ? (memUsed / cur.memTotalKb) * 100 : null;
  const swapUsed = cur.swapTotalKb != null && cur.swapFreeKb != null ? cur.swapTotalKb - cur.swapFreeKb : null;
  // 负载高不高要看核数：超过核数就是有任务在排队
  const loadTone = cur.load1 != null && cur.cores ? (cur.load1 >= cur.cores * 1.5 ? "text-red-500" : cur.load1 >= cur.cores ? "text-amber-500" : "") : "";
  // 硬盘：根目录 + 最满的两个；其余的放在悬停说明里
  const root = cur.disks.find((d) => d.mount === "/");
  const rest = cur.disks.filter((d) => d.mount !== "/").sort((a, b) => b.usedKb / b.totalKb - a.usedKb / a.totalKb);
  const shown = [...(root ? [root] : []), ...rest.slice(0, 2)];
  const allDisks = cur.disks.map((d) => `${d.mount}：${fmtKb(d.usedKb)} / ${fmtKb(d.totalKb)}（${Math.round((d.usedKb / d.totalKb) * 100)}%）`).join("\n");

  return (
    <div data-monitor-bar className="flex h-6 shrink-0 items-center gap-3 overflow-hidden border-t border-line px-2 text-[11px] tabular-nums">
      <Item name="os" title={`${cur.os}\n内核：${cur.kernel}\n主机名：${cur.hostname}`} className="max-w-[260px] truncate">
        {cur.os}
        {cur.hostname && <span className="text-muted"> · {cur.hostname}</span>}
      </Item>
      {cur.cpuTotal != null && (
        <Item name="cpu" label="CPU" title={cur.cores ? `${cur.cores} 核` : undefined} className={cpu != null ? tone(cpu) : ""}>
          {cpu != null ? `${Math.round(cpu)}%` : "…"}
          {cur.cores ? <span className="text-muted">（{cur.cores} 核）</span> : null}
        </Item>
      )}
      {cur.cpuTotal == null && cur.cores != null && (
        <Item name="cores" label="CPU">
          {cur.cores} 核
        </Item>
      )}
      {cur.load1 != null && (
        <Item name="load" label="负载" title="最近 1 分钟的平均负载；超过核数说明有任务在排队" className={loadTone}>
          {cur.load1.toFixed(2)}
        </Item>
      )}
      {cur.memTotalKb != null && (
        <Item
          name="mem"
          label="内存"
          title={memUsed != null ? `已用 ${fmtKb(memUsed)}，可用 ${fmtKb(cur.memAvailKb ?? 0)}，共 ${fmtKb(cur.memTotalKb)}（缓存算可用）` : undefined}
          className={memPct != null ? tone(memPct) : ""}
        >
          {memUsed != null ? `${fmtKb(memUsed)} / ${fmtKb(cur.memTotalKb)}（${Math.round(memPct ?? 0)}%）` : `共 ${fmtKb(cur.memTotalKb)}`}
        </Item>
      )}
      {swapUsed != null && cur.swapTotalKb != null && cur.swapTotalKb > 0 && swapUsed > 0 && (
        <Item name="swap" label="交换" className={swapUsed / cur.swapTotalKb >= 0.5 ? "text-amber-500" : ""}>
          {fmtKb(swapUsed)} / {fmtKb(cur.swapTotalKb)}
        </Item>
      )}
      {cur.netRx != null && (
        <Item name="net" label="网络" title="除回环外所有网卡加起来">
          {net ? `↓ ${fmtRate(net[0])} ↑ ${fmtRate(net[1])}` : "…"}
        </Item>
      )}
      {shown.length > 0 && (
        <Item name="disk" label="硬盘" title={allDisks}>
          {shown.map((d, i) => {
            const pct = (d.usedKb / d.totalKb) * 100;
            return (
              <span key={d.mount} className={`${tone(pct)} ${i > 0 ? "ml-2" : ""}`}>
                {d.mount} {Math.round(pct)}%
              </span>
            );
          })}
          {cur.disks.length > shown.length && <span className="ml-2 text-muted">+{cur.disks.length - shown.length}</span>}
        </Item>
      )}
      {cur.diskStuck && (
        <Item
          name="disk-stuck"
          label="硬盘"
          title={"读硬盘用量的命令（df）一直没有回来，已经不等它了。\n多半是这台服务器上挂着的网络盘（NFS / CIFS）断了——在服务器上执行 mount 看看挂了哪些，再逐个 ls 试哪个卡住"}
          className="text-amber-500"
        >
          读不出来
        </Item>
      )}
      {cur.uptimeSecs != null && (
        <Item name="uptime" label="已运行">
          {fmtUptime(cur.uptimeSecs)}
        </Item>
      )}
      {cur.users != null && cur.users > 0 && (
        <Item name="users" label="在线">
          {cur.users} 人
        </Item>
      )}
    </div>
  );
}
