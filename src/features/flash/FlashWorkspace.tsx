// 烧录工作区：MCU（CMSIS-DAP 探针 + SWD + Keil FLM）、WIFI 模组（乐鑫 ESP，串口）、烧录记录。
// 从「统一烧录工具」（网页版）搬过来，协议都在后端（src-tauri/src/flash/）；这里只管界面、设置和记录。
// 设置、固件路径、记录都记在本机（localStorage），重开 Qimen 还在。
import { Channel } from "@tauri-apps/api/core";
import { Cable, Cpu, Download, FileText, ListChecks, Loader2, RefreshCw, ScrollText, Trash2, Wifi, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { Button, Checkbox, ConfirmDialog, FileInput, FormError, Select, TextInput } from "../../components/ui";
import {
  errorMessage,
  flashApi,
  type EspFileProbe,
  type EspInfo,
  type FirmwareInfo,
  type FlashChip,
  type FlashEvent,
  type FlashFlmSummary,
  type FlashProbe,
  type McuConnected,
  type SerialPortEntry,
} from "../../lib/ipc";
import { FLASH_RESTORED } from "./backup";
import { UartLogPage } from "./UartLogPage";

// ---------------------------------------------------------------- 小工具

export const hex = (n: number, pad = 8) => "0x" + (n >>> 0).toString(16).toUpperCase().padStart(pad, "0");
const kb = (n: number) => (n >= 1024 * 1024 ? `${(n / 1024 / 1024).toFixed(n % (1024 * 1024) ? 2 : 0)} MB` : n >= 1024 ? `${(n / 1024).toFixed(n % 1024 ? 1 : 0)} KB` : `${n} B`);
/** 用户填的数字：0x 开头按十六进制，否则十进制；填错了是 null */
export function parseNum(s: string): number | null {
  const t = s.trim();
  if (/^0x[0-9a-f]+$/i.test(t)) return parseInt(t.slice(2), 16);
  if (/^\d+$/.test(t)) return parseInt(t, 10);
  return null;
}
/** 计时用（事件处理里调；单独一个函数，免得 lint 当成渲染时取时间） */
const clock = () => Date.now();
const baseName = (p: string) => p.split(/[\\/]/).pop() || p;

function load<T>(key: string, fallback: T): T {
  try {
    const v = localStorage.getItem(key);
    return v == null ? fallback : { ...fallback, ...JSON.parse(v) };
  } catch {
    return fallback;
  }
}
function store(key: string, v: unknown) {
  try {
    localStorage.setItem(key, JSON.stringify(v));
  } catch {
    // 存不了只是下次不记得
  }
}

// ---------------------------------------------------------------- 记录

export interface FlashRecord {
  t: string;
  kind: string;
  target: string;
  fw: string;
  ok: boolean;
  msg: string;
  sec: number;
}
const RECORDS_KEY = "qimen.flash.records";
const RECORDS_MAX = 5000;
function readRecords(): FlashRecord[] {
  try {
    const v = JSON.parse(localStorage.getItem(RECORDS_KEY) ?? "[]");
    return Array.isArray(v) ? v : [];
  } catch {
    return [];
  }
}
function addRecord(r: Omit<FlashRecord, "t">) {
  const all = readRecords();
  all.unshift({ t: new Date().toLocaleString("zh-CN", { hour12: false }), ...r });
  try {
    localStorage.setItem(RECORDS_KEY, JSON.stringify(all.slice(0, RECORDS_MAX)));
  } catch {
    // 满了：丢掉旧的一半再存
    localStorage.setItem(RECORDS_KEY, JSON.stringify(all.slice(0, RECORDS_MAX / 2)));
  }
  window.dispatchEvent(new Event("qimen:flash-records"));
}

// 探针 / 串口列表的自动刷新间隔
const AUTOREFRESH_MS = 2000;

// 定时刷新出来的列表，内容没变就沿用旧数组，免得多余的重画
const sameEntries = (a: readonly { path: string; label: string }[] | null, b: readonly { path: string; label: string }[]) =>
  !!a && a.length === b.length && a.every((x, i) => x.path === b[i].path && x.label === b[i].label);

// ---------------------------------------------------------------- 日志 / 进度

interface LogLine {
  id: number;
  text: string;
  level: "info" | "ok" | "error";
  at: string;
}
interface Progress {
  stage: string;
  done: number;
  total: number;
}
let logSeq = 0;

function useLog() {
  const [lines, setLines] = useState<LogLine[]>([]);
  const push = (text: string, level: LogLine["level"] = "info") =>
    setLines((l) => [...l.slice(-999), { id: ++logSeq, text, level, at: new Date().toLocaleTimeString("zh-CN", { hour12: false }) }]);
  return { lines, push, clear: () => setLines([]) };
}

function LogPanel({ lines, onClear, label }: { lines: LogLine[]; onClear: () => void; label: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [lines]);
  return (
    <div className="flex min-h-0 flex-1 flex-col rounded border border-line">
      <div className="flex h-7 shrink-0 items-center border-b border-line px-2 text-[11px] text-muted">
        <FileText size={12} className="mr-1" />
        日志
        <button className="ml-auto rounded p-0.5 hover:bg-hover hover:text-fg" title="清空日志" aria-label={`清空${label}日志`} onClick={onClear}>
          <Trash2 size={12} />
        </button>
      </div>
      <div ref={ref} className="selectable min-h-0 flex-1 overflow-auto px-2 py-1 font-mono text-[11px] leading-5" aria-label={`${label}日志`} data-flash-log>
        {lines.length === 0 && <div className="text-muted">（还没有输出）</div>}
        {lines.map((l) => (
          <div key={l.id} className={l.level === "error" ? "text-danger" : l.level === "ok" ? "text-green-600" : ""}>
            <span className="mr-2 text-muted">{l.at}</span>
            {l.text}
          </div>
        ))}
      </div>
    </div>
  );
}

function ProgressBar({ p, state }: { p: Progress | null; state: "idle" | "busy" | "ok" | "error" }) {
  const pct = p && p.total > 0 ? Math.min(100, (p.done / p.total) * 100) : 0;
  const color = state === "error" ? "bg-danger" : state === "ok" ? "bg-green-600" : "bg-accent";
  return (
    <div data-flash-progress={state}>
      <div className="h-2 overflow-hidden rounded bg-hover">
        <div className={`h-full ${color} transition-[width] duration-150`} style={{ width: `${state === "ok" ? 100 : pct}%` }} />
      </div>
      <div className="mt-1 flex text-[11px] text-muted">
        <span className="truncate">{p?.stage ?? (state === "idle" ? "等待" : "")}</span>
        {p && p.total > 1 && state === "busy" && <span className="ml-auto">{pct.toFixed(0)}%</span>}
      </div>
    </div>
  );
}

function Card({ title, children, right }: { title: string; children: React.ReactNode; right?: React.ReactNode }) {
  return (
    <section className="rounded border border-line bg-panel" aria-label={title}>
      <div className="flex h-8 items-center border-b border-line px-3 text-[12px] font-medium">
        {title}
        {right && <span className="ml-auto flex items-center gap-1">{right}</span>}
      </div>
      <div className="p-3">{children}</div>
    </section>
  );
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="mb-2 grid grid-cols-[84px_1fr] items-center gap-2">
      <span className="text-right text-[12px] text-muted">{label}</span>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

/** 错误里取出给人看的那句；被停止的统一说「已停止」 */
const failText = (e: unknown) => ((e as { code?: string })?.code === "cancelled" ? "已停止" : errorMessage(e));
const isCancelled = (e: unknown) => (e as { code?: string })?.code === "cancelled";

// ================================================================ MCU

const MCU_KEY = "qimen.flash.mcu";
interface McuSettings {
  chipId: string;
  /** 每个芯片自己加载的 FLM（没有 = 用内置的） */
  flm: Record<string, string>;
  /** 自定义芯片的 RAM */
  ramBase: string;
  ramSize: string;
  firmware: string;
  binAddress: string;
  clock: string;
  chipErase: boolean;
  verify: boolean;
  runAfter: boolean;
  probe: string;
}
const MCU_DEFAULT: McuSettings = {
  chipId: "hc32f4a0",
  flm: {},
  ramBase: "0x20000000",
  ramSize: "0x8000",
  firmware: "",
  binAddress: "0x0",
  clock: "4000000",
  chipErase: false,
  verify: true,
  runAfter: true,
  probe: "",
};

function McuPage() {
  // 整片擦除每次打开都是不勾的（不跟着上次记住）：勾着忘了去掉，会把存参数的扇区一起擦掉
  const [s, setS] = useState<McuSettings>(() => ({ ...load(MCU_KEY, MCU_DEFAULT), chipErase: false }));
  const set = (patch: Partial<McuSettings>) =>
    setS((o) => {
      const n = { ...o, ...patch };
      store(MCU_KEY, n);
      return n;
    });
  const [chips, setChips] = useState<FlashChip[]>([]);
  const [probes, setProbes] = useState<FlashProbe[] | null>(null);
  const [probeErr, setProbeErr] = useState<string | null>(null);
  const [conn, setConn] = useState<McuConnected | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [state, setState] = useState<"idle" | "busy" | "ok" | "error">("idle");
  const [prog, setProg] = useState<Progress | null>(null);
  const [flm, setFlm] = useState<{ key: string; info?: FlashFlmSummary; error?: string } | null>(null);
  const [fw, setFw] = useState<{ key: string; info?: FirmwareInfo; error?: string } | null>(null);
  const [confirmErase, setConfirmErase] = useState(false);
  const log = useLog();

  const chip = chips.find((c) => c.id === s.chipId) ?? chips[0];
  const custom = chip?.id === "custom";
  const flmPath = chip ? (s.flm[chip.id] ?? "") : "";
  const isBin = !!s.firmware && !/\.(hex|ihex)$/i.test(s.firmware);

  useEffect(() => {
    flashApi.chips().then(setChips).catch((e) => log.push(errorMessage(e), "error"));
    // 只在打开时取一次芯片表
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const loadProbes = () =>
    flashApi
      .probes()
      .then((list) => {
        setProbeErr(null);
        setProbes((prev) => (sameEntries(prev, list) ? prev : list));
        if (list.length && !list.some((p) => p.path === s.probe)) set({ probe: list[0].path });
      })
      .catch((e) => setProbeErr(errorMessage(e)));
  const refreshProbes = () => {
    setProbeErr(null);
    void loadProbes();
  };
  useEffect(() => {
    void loadProbes();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  // 自动刷新：插上 / 拔掉探针不用手动点刷新。连着探针或正在操作时不刷（探针是独占打开的）
  useEffect(() => {
    if (conn || busy) return;
    const t = window.setInterval(() => {
      if (!document.hidden) void loadProbes();
    }, AUTOREFRESH_MS);
    return () => window.clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conn, busy, s.probe]);

  // 连着的探针被拔掉了：列表里没有它了就当断开（探针拔掉后后端不会主动说，下次操作才报 NO_ACK / 读写失败）
  useEffect(() => {
    if (!conn || busy) return;
    const t = window.setInterval(() => {
      if (document.hidden) return;
      flashApi
        .probes()
        .then((list) => {
          if (list.some((p) => p.path === s.probe)) return;
          void flashApi.disconnect().catch(() => {});
          setConn(null);
          setState("idle");
          setProg(null);
          setProbes((prev) => (sameEntries(prev, list) ? prev : list));
          log.push("探针被拔掉了，已断开", "error");
        })
        .catch(() => {});
    }, AUTOREFRESH_MS);
    return () => window.clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conn, busy, s.probe]);

  // 离开页面（切到别的工作区）时断开探针，不占着它
  useEffect(
    () => () => {
      void flashApi.disconnect().catch(() => {});
    },
    [],
  );

  // 算法信息：芯片或 FLM 一变就重读
  const flmKey = chip ? `${chip.id}|${flmPath}` : "";
  useEffect(() => {
    if (!chip) return;
    if (!chip.hasFlm && !flmPath) return;
    let gone = false;
    flashApi
      .flmInfo(chip.id, flmPath || null)
      .then((info) => !gone && setFlm({ key: flmKey, info }))
      .catch((e) => !gone && setFlm({ key: flmKey, error: errorMessage(e) }));
    return () => {
      gone = true;
    };
  }, [chip, flmPath, flmKey]);
  const flmNow = flm?.key === flmKey ? flm : null;
  const algo = flmNow?.info;

  // 固件信息
  const binAddr = isBin ? parseNum(s.binAddress) : null;
  const fwKey = `${s.firmware}|${isBin ? s.binAddress : ""}`;
  useEffect(() => {
    if (!s.firmware) return;
    let gone = false;
    const t = setTimeout(() => {
      flashApi
        .firmwareInfo(s.firmware, isBin ? (binAddr ?? 0) : null)
        .then((info) => !gone && setFw({ key: fwKey, info }))
        .catch((e) => !gone && setFw({ key: fwKey, error: errorMessage(e) }));
    }, 200);
    return () => {
      gone = true;
      clearTimeout(t);
    };
  }, [s.firmware, isBin, binAddr, fwKey]);
  const fwNow = s.firmware && fw?.key === fwKey ? fw : null;

  const ramBase = custom ? parseNum(s.ramBase) : (chip?.ramBase ?? null);
  const ramSize = custom ? parseNum(s.ramSize) : (chip?.ramSize ?? null);

  // 固件超出 Flash 范围：先在界面上说
  const rangeProblem = useMemo(() => {
    const f = fwNow?.info;
    if (!f || !algo) return null;
    const end = algo.devAdr + algo.szDev;
    if (f.lo < algo.devAdr || f.hi > end) return `固件地址 ${hex(f.lo)}～${hex(f.hi)} 超出了 Flash 范围 ${hex(algo.devAdr)}～${hex(end)}`;
    return null;
  }, [fwNow, algo]);

  const connect = async () => {
    if (!s.probe) return;
    const clock = parseNum(s.clock) ?? 4_000_000;
    setBusy("连接");
    setState("busy");
    setProg({ stage: "连接中…", done: 0, total: 1 });
    try {
      const c = await flashApi.connect(s.probe, clock);
      setConn(c);
      setState("idle");
      setProg(null);
      log.push(`已连接：${c.probe}，固件 ${c.firmware || "未知"}，包长 ${c.packetSize}；内核 ${c.core}（CPUID ${hex(c.cpuid)}，DPIDR ${hex(c.dpidr)}）`, "ok");
    } catch (e) {
      setConn(null);
      setState("error");
      setProg(null);
      log.push("连接失败：" + errorMessage(e), "error");
    } finally {
      setBusy(null);
    }
  };
  const disconnect = async () => {
    await flashApi.disconnect().catch(() => {});
    setConn(null);
    setState("idle");
    setProg(null);
    log.push("已断开");
  };

  const run = async (op: "program" | "erase" | "reset") => {
    if (!chip || ramBase == null || ramSize == null) return;
    const label = op === "program" ? "烧录" : op === "erase" ? "整片擦除" : "复位运行";
    setBusy(label);
    setState("busy");
    setProg({ stage: label + "…", done: 0, total: 1 });
    const ch = new Channel<FlashEvent>();
    ch.onmessage = (e) => {
      if (e.type === "log") log.push(e.text, e.level);
      else if (e.type === "progress") setProg({ stage: e.stage, done: e.done, total: e.total });
    };
    const t0 = clock();
    try {
      const r = await flashApi.mcuRun(
        { op, chipId: chip.id, flmPath: flmPath || null, ramBase, ramSize, firmwarePath: op === "program" ? s.firmware : null, binAddress: op === "program" && isBin ? binAddr : null, chipErase: s.chipErase, verify: s.verify, runAfter: s.runAfter },
        ch,
      );
      setState("ok");
      setProg({ stage: `${label}完成，用时 ${r.seconds.toFixed(1)} 秒`, done: 1, total: 1 });
      log.push(`${label}完成（${r.seconds.toFixed(1)} 秒）${r.crc != null ? `，CRC32 ${hex(r.crc)}` : ""}`, "ok");
      if (op !== "reset") addRecord({ kind: "MCU " + label, target: chip.name, fw: op === "program" ? baseName(s.firmware) : "-", ok: true, msg: r.crc != null ? "CRC32 " + hex(r.crc) : "", sec: r.seconds });
    } catch (e) {
      const msg = failText(e);
      setState(isCancelled(e) ? "idle" : "error");
      setProg({ stage: isCancelled(e) ? "已停止" : `${label}失败`, done: 0, total: 1 });
      log.push(`${label}失败：${msg}`, isCancelled(e) ? "info" : "error");
      if (op !== "reset") addRecord({ kind: "MCU " + label, target: chip.name, fw: op === "program" ? baseName(s.firmware) : "-", ok: false, msg, sec: (clock() - t0) / 1000 });
    } finally {
      setBusy(null);
    }
  };

  const noAlgo = chip && !chip.hasFlm && !flmPath;
  const programBlock = !conn
    ? "先连接探针"
    : !s.firmware
      ? "先选固件"
      : noAlgo
        ? "这个芯片要先加载 .FLM 烧录算法"
        : ramBase == null || ramSize == null
          ? "RAM 地址 / 大小填得不对"
          : isBin && binAddr == null
            ? "BIN 的起始地址填得不对"
            : fwNow?.error
              ? "固件读不出来"
              : flmNow?.error
                ? "烧录算法读不出来"
                : rangeProblem
                  ? rangeProblem
                  : null;

  return (
    <div className="flex min-h-0 flex-1 gap-3 overflow-hidden p-3" data-flash-page="mcu">
      <div className="flex min-h-0 w-[460px] shrink-0 flex-col gap-3 overflow-auto">
        <Card title="1. 芯片与烧录算法">
          <Row label="芯片">
            <Select value={chip?.id ?? ""} onChange={(v) => set({ chipId: v })} options={chips.map((c) => ({ value: c.id, label: c.vendor ? `${c.vendor} ${c.name}` : c.name }))} />
          </Row>
          {chip?.note && <div className="mb-2 ml-[92px] text-[11px] text-muted">{chip.note}</div>}
          <Row label="烧录算法">
            <FileInput
              label="烧录算法文件"
              value={flmPath}
              onChange={(p) => set({ flm: { ...s.flm, [chip!.id]: p } })}
              placeholder={chip?.hasFlm ? `内置：${chip.flmName}（要换就选 Pack 里的 .FLM）` : "选 Keil Pack 里的 .FLM"}
              filters={[{ name: "Keil 烧录算法", extensions: ["FLM", "flm"] }]}
            />
          </Row>
          {flmPath && chip?.hasFlm && (
            <div className="mb-2 ml-[92px]">
              <button className="text-[11px] text-accent hover:underline" onClick={() => set({ flm: { ...s.flm, [chip.id]: "" } })}>
                改回内置的算法
              </button>
            </div>
          )}
          {custom && (
            <>
              <Row label="RAM 起始">
                <TextInput aria-label="RAM 起始地址" value={s.ramBase} onChange={(e) => set({ ramBase: e.target.value })} />
              </Row>
              <Row label="RAM 大小">
                <TextInput aria-label="RAM 大小" value={s.ramSize} onChange={(e) => set({ ramSize: e.target.value })} />
              </Row>
            </>
          )}
          {algo && (
            <div className="ml-[92px] text-[11px] leading-5 text-muted" data-flm-info>
              {algo.file}：{algo.name}，Flash {hex(algo.devAdr)} 起 {kb(algo.szDev)}，页 {kb(algo.szPage)}，{algo.sectorCount} 个扇区（{[...new Set(algo.sectorSizes)].map(kb).join(" / ")}）
              {!custom && ramBase != null && ramSize != null && (
                <>
                  <br />
                  算法装在 RAM {hex(ramBase)} 起 {kb(ramSize)}
                </>
              )}
            </div>
          )}
          {flmNow?.error && <FormError>{flmNow.error}</FormError>}
        </Card>

        <Card title="2. 固件">
          <Row label="文件">
            <FileInput label="固件文件" value={s.firmware} onChange={(p) => set({ firmware: p })} placeholder="选 .hex 或 .bin" filters={[{ name: "固件", extensions: ["hex", "ihex", "bin"] }]} />
          </Row>
          {isBin && (
            <Row label="起始地址">
              <TextInput aria-label="BIN 起始地址" value={s.binAddress} onChange={(e) => set({ binAddress: e.target.value })} placeholder="0x0" />
            </Row>
          )}
          {fwNow?.info && (
            <div className="ml-[92px] text-[11px] leading-5 text-muted" data-fw-info>
              {fwNow.info.kind.toUpperCase()}，{fwNow.info.segments.length} 段，共 {kb(fwNow.info.total)}，{hex(fwNow.info.lo)}～{hex(fwNow.info.hi)}，CRC32 {hex(fwNow.info.crc)}
            </div>
          )}
          {fwNow?.error && <FormError>{fwNow.error}</FormError>}
          {rangeProblem && <FormError>{rangeProblem}</FormError>}
        </Card>

        <Card title="3. 选项">
          <Checkbox checked={s.chipErase} onChange={(v) => set({ chipErase: v })} label="整片擦除后再烧" hint="不勾 = 只擦固件用到的扇区，别的区域（比如存参数的扇区）保持原样" />
          <Checkbox checked={s.verify} onChange={(v) => set({ verify: v })} label="烧完校验" hint="优先在芯片上算 CRC32，不行再逐字节读回比对" />
          <Checkbox checked={s.runAfter} onChange={(v) => set({ runAfter: v })} label="烧完复位运行" />
          <Row label="SWD 时钟">
            <Select
              value={s.clock}
              onChange={(v) => set({ clock: v })}
              options={[
                { value: "1000000", label: "1 MHz（线长 / 不稳时用）" },
                { value: "4000000", label: "4 MHz" },
                { value: "10000000", label: "10 MHz" },
              ]}
            />
          </Row>
        </Card>
      </div>

      <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-3">
        <Card
          title="探针"
          right={
            <button className="rounded p-1 text-muted hover:bg-hover hover:text-fg" title="刷新探针列表" aria-label="刷新探针列表" onClick={refreshProbes} disabled={!!busy}>
              <RefreshCw size={13} />
            </button>
          }
        >
          <div className="flex items-center gap-2">
            <div className="min-w-0 flex-1" data-mcu-probe>
              <Select
                value={s.probe}
                disabled={!!conn || !!busy}
                onChange={(v) => set({ probe: v })}
                options={probes && probes.length ? probes.map((p) => ({ value: p.path, label: p.label })) : [{ value: "", label: probes ? "（没有找到 CMSIS-DAP 探针）" : "读取中…" }]}
              />
            </div>
            {conn ? (
              <Button onClick={disconnect} disabled={!!busy}>
                断开
              </Button>
            ) : (
              <Button variant="primary" onClick={connect} disabled={!s.probe || !!busy}>
                {busy === "连接" ? <Loader2 size={13} className="animate-spin" /> : <Cable size={13} />} 连接
              </Button>
            )}
          </div>
          {probeErr && <FormError>{probeErr}</FormError>}
          {probes && probes.length === 0 && !probeErr && (
            <div className="mt-2 text-[11px] text-muted">插上探针后会自动出现（也可以点右上角刷新）。被 Keil、浏览器里的网页烧录工具占着时这里打不开，先关掉它们</div>
          )}
          {conn && (
            <div className="mt-2 text-[11px] leading-5 text-muted" data-mcu-connected>
              已连接 · {conn.core} · CPUID {hex(conn.cpuid)} · 探针固件 {conn.firmware || "未知"}
            </div>
          )}
        </Card>

        <Card title="操作">
          <ProgressBar p={prog} state={state} />
          <div className="mt-3 flex flex-wrap gap-2">
            <Button variant="primary" onClick={() => run("program")} disabled={!!busy || !!programBlock} title={programBlock ?? undefined}>
              {busy === "烧录" && <Loader2 size={13} className="animate-spin" />}
              烧录
            </Button>
            <Button variant="danger-outline" onClick={() => setConfirmErase(true)} disabled={!!busy || !conn || !!noAlgo || ramBase == null}>
              整片擦除
            </Button>
            <Button onClick={() => run("reset")} disabled={!!busy || !conn}>
              复位运行
            </Button>
            <Button onClick={() => void flashApi.cancel("mcu")} disabled={!busy || busy === "连接"}>
              停止
            </Button>
          </div>
          {programBlock && !busy && <div className="mt-2 text-[11px] text-muted" data-mcu-block>{programBlock}</div>}
        </Card>

        <LogPanel lines={log.lines} onClear={log.clear} label="MCU " />
      </div>

      <ConfirmDialog
        open={confirmErase}
        onClose={() => setConfirmErase(false)}
        title="整片擦除"
        message={`把 ${chip?.name ?? ""} 的 Flash 整个擦掉（包括存参数的扇区），不能撤销。继续吗？`}
        confirmText="擦除"
        onConfirm={async () => {
          setConfirmErase(false);
          await run("erase");
        }}
      />
    </div>
  );
}

// ================================================================ WIFI 模组

const ESP_KEY = "qimen.flash.esp";
interface EspSlot {
  enabled: boolean;
  path: string;
  address: string;
}
interface EspSettings {
  slots: EspSlot[];
  port: string;
  baud: string;
  /** SPI SPEED：40m / 26m / 20m / 80m */
  speed: string;
  /** SPI MODE：qio / qout / dio / dout */
  mode: string;
  doNotChgBin: boolean;
  eraseAll: boolean;
  /** 地址猜测按哪种芯片（没连过模组时） */
  chip: string;
}
const SLOT_COUNT = 8;
const emptySlot = (): EspSlot => ({ enabled: false, path: "", address: "" });
const ESP_DEFAULT: EspSettings = {
  slots: Array.from({ length: SLOT_COUNT }, emptySlot),
  port: "",
  baud: "115200",
  speed: "40m",
  mode: "dio",
  doNotChgBin: true,
  eraseAll: false,
  chip: "ESP32-C3",
};
// 镜像头里的编码（esptool 的约定）：第 2 字节模式，第 3 字节低 4 位频率
const MODE_CODE: Record<string, number> = { qio: 0, qout: 1, dio: 2, dout: 3 };
const FREQ_CODE: Record<string, number> = { "40m": 0, "26m": 1, "20m": 2, "80m": 0xf };

const PHASE_TEXT: Record<string, string> = { idle: "IDLE · 等待", sync: "SYNC · 同步中", download: "DOWNLOAD · 下载中", verify: "VERIFY · 校验中", erase: "ERASE · 擦除中", finish: "FINISH · 完成", error: "FAIL · 失败" };

function EspPage() {
  const [s, setS] = useState<EspSettings>(() => {
    const v = load(ESP_KEY, ESP_DEFAULT);
    const slots = [...(Array.isArray(v.slots) ? v.slots : []), ...Array.from({ length: SLOT_COUNT }, emptySlot)].slice(0, SLOT_COUNT);
    return { ...v, slots };
  });
  const set = (patch: Partial<EspSettings>) =>
    setS((o) => {
      const n = { ...o, ...patch };
      store(ESP_KEY, n);
      return n;
    });
  const setSlot = (i: number, patch: Partial<EspSlot>) => setS((o) => {
    const slots = o.slots.map((x, k) => (k === i ? { ...x, ...patch } : x));
    const n = { ...o, slots };
    store(ESP_KEY, n);
    return n;
  });
  const [ports, setPorts] = useState<SerialPortEntry[] | null>(null);
  const [portErr, setPortErr] = useState<string | null>(null);
  const [info, setInfo] = useState<EspInfo | null>(null);
  const [probes, setProbes] = useState<Record<string, EspFileProbe | { error: string }>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const [phase, setPhase] = useState<string>("idle");
  const [state, setState] = useState<"idle" | "busy" | "ok" | "error">("idle");
  const [prog, setProg] = useState<Progress | null>(null);
  const [confirmErase, setConfirmErase] = useState(false);
  const [combineMsg, setCombineMsg] = useState<string | null>(null);
  const log = useLog();
  const chipName = info?.chipName ?? s.chip;

  const loadPorts = () =>
    flashApi
      .serialPorts()
      .then((list) => {
        setPortErr(null);
        setPorts((prev) => (sameEntries(prev, list) ? prev : list));
        if (list.length && !list.some((p) => p.path === s.port)) set({ port: list[0].path });
      })
      .catch((e) => setPortErr(errorMessage(e)));
  const refreshPorts = () => {
    setPortErr(null);
    void loadPorts();
  };
  useEffect(() => {
    void loadPorts();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  // 自动刷新：插上 / 拔掉串口不用手动点刷新。正在烧录 / 读信息时不刷
  useEffect(() => {
    if (busy) return;
    const t = window.setInterval(() => {
      if (!document.hidden) void loadPorts();
    }, AUTOREFRESH_MS);
    return () => window.clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [busy, s.port]);

  // 选了文件：读大小 / 认合并固件 / 猜地址（地址空着才填）
  const pickFile = (i: number, path: string) => {
    setSlot(i, { path, enabled: !!path });
    if (!path) return;
    flashApi
      .probeEspFile(path, chipName)
      .then((p) => {
        setProbes((o) => ({ ...o, [path]: p }));
        setS((o) => {
          const slot = o.slots[i];
          if (slot.path !== path) return o;
          // 合并固件一律放 0x0（按名字猜放 0x10000 是原工具第一次真机失败的原因）
          const address = p.merged ? "0x0" : slot.address || (p.guess != null ? hex(p.guess, 1) : "0x10000");
          const slots = o.slots.map((x, k) => (k === i ? { ...x, address } : x));
          const n = { ...o, slots };
          store(ESP_KEY, n);
          return n;
        });
      })
      .catch((e) => setProbes((o) => ({ ...o, [path]: { error: errorMessage(e) } })));
  };
  // 记下的文件：打开页面时读一遍信息（不改地址）
  useEffect(() => {
    for (const slot of s.slots) {
      if (!slot.path) continue;
      flashApi
        .probeEspFile(slot.path, chipName)
        .then((p) => setProbes((o) => ({ ...o, [slot.path]: p })))
        .catch((e) => setProbes((o) => ({ ...o, [slot.path]: { error: errorMessage(e) } })));
    }
    // 只在打开时读一遍
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const chosen = s.slots.filter((x) => x.enabled && x.path);
  const slotProblem = (slot: EspSlot): string | null => {
    const p = probes[slot.path];
    if (p && "error" in p) return p.error;
    if (parseNum(slot.address) == null) return "地址填得不对";
    return null;
  };
  const block = !s.port ? "先选串口" : chosen.length === 0 ? "请至少勾选一个文件" : chosen.map(slotProblem).find(Boolean) ?? null;

  const files = () => chosen.map((x) => ({ name: baseName(x.path), path: x.path, address: parseNum(x.address)! }));

  const run = async (op: "write" | "erase" | "info") => {
    const label = op === "write" ? "烧录" : op === "erase" ? "整片擦除" : "读取信息";
    setBusy(label);
    setState("busy");
    setPhase("sync");
    setProg({ stage: "准备…", done: 0, total: 1 });
    const ch = new Channel<FlashEvent>();
    ch.onmessage = (e) => {
      if (e.type === "log") log.push(e.text, e.level);
      else if (e.type === "progress") setProg({ stage: e.stage, done: e.done, total: e.total });
      else setPhase(e.phase);
    };
    const t0 = clock();
    const fw = op === "write" ? chosen.map((x) => `${baseName(x.path)}@${x.address}`).join(" + ") : "-";
    try {
      const r = await flashApi.espRun(
        {
          op,
          port: s.port,
          options: {
            baud: Number(s.baud),
            flashMode: s.doNotChgBin ? null : MODE_CODE[s.mode],
            flashFreq: s.doNotChgBin ? null : FREQ_CODE[s.speed],
            eraseAll: s.eraseAll,
          },
          files: op === "write" ? files() : [],
        },
        ch,
      );
      setInfo(r.info);
      setState("ok");
      setPhase("finish");
      setProg({ stage: `${label}完成，用时 ${r.seconds.toFixed(1)} 秒`, done: 1, total: 1 });
      log.push(`${label}完成（${r.seconds.toFixed(1)} 秒）`, "ok");
      if (op !== "info") addRecord({ kind: "WIFI " + label, target: `${r.info.chipName} ${r.info.mac}`, fw, ok: true, msg: "", sec: r.seconds });
    } catch (e) {
      const msg = failText(e);
      const stopped = isCancelled(e);
      setState(stopped ? "idle" : "error");
      setPhase(stopped ? "idle" : "error");
      setProg({ stage: stopped ? "已停止" : `${label}失败`, done: 0, total: 1 });
      log.push(`${label}失败：${msg}`, stopped ? "info" : "error");
      if (op !== "info") addRecord({ kind: "WIFI " + label, target: info ? `${info.chipName} ${info.mac}` : "-", fw, ok: false, msg, sec: (clock() - t0) / 1000 });
    } finally {
      setBusy(null);
    }
  };

  const combine = async () => {
    setCombineMsg(null);
    const [{ save }, { dirname, join }] = await Promise.all([import("@tauri-apps/plugin-dialog"), import("@tauri-apps/api/path")]);
    const dir = await dirname(chosen[0].path).catch(() => "");
    const out = await save({ title: "合并后的固件存到", defaultPath: dir ? await join(dir, "target.bin") : "target.bin", filters: [{ name: "BIN", extensions: ["bin"] }] }).catch(() => null);
    if (!out) return;
    try {
      const n = await flashApi.espCombine(files(), out);
      setCombineMsg(`已合成 ${baseName(out)}（${kb(n)}），烧录时放在 0x0`);
      log.push(`CombineBin：${files().map((f) => `${f.name}@${hex(f.address, 1)}`).join(" + ")} → ${out}（${kb(n)}）`, "ok");
    } catch (e) {
      setCombineMsg(null);
      log.push("CombineBin 失败：" + errorMessage(e), "error");
    }
  };

  const radio = (name: string, value: string, label: string, cur: string, on: (v: string) => void) => (
    <label key={value} className="flex items-center gap-1 text-[12px]">
      <input type="radio" name={name} checked={cur === value} disabled={s.doNotChgBin} onChange={() => on(value)} />
      {label}
    </label>
  );

  return (
    <div className="flex min-h-0 flex-1 gap-3 overflow-hidden p-3" data-flash-page="esp">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-3 overflow-auto">
        <Card
          title="1. 要烧的文件（勾选 + 地址）"
          right={
            <Button onClick={combine} disabled={!!busy || chosen.length === 0 || !!block?.includes("地址")} title="把勾选的文件按地址合成一个从 0x0 开始的 bin（空隙填 0xFF）">
              CombineBin
            </Button>
          }
        >
          <div className="mb-2 text-[11px] text-muted">
            选了文件会自动填地址：合并好的完整固件放 0x0，分区表 0x8000，bootloader {chipName === "ESP32" ? "0x1000" : "0x0"}，ota_data 0xd000，其余 0x10000。地址按「{chipName}」猜
            {!info && (
              <>
                （还没连过模组，
                <select className="mx-0.5 rounded border border-line bg-bg text-[11px]" aria-label="按哪种芯片猜地址" value={s.chip} onChange={(e) => set({ chip: e.target.value })}>
                  <option>ESP32-C3</option>
                  <option>ESP32</option>
                  <option>ESP32-S3</option>
                  <option>ESP32-C6</option>
                </select>
                ）
              </>
            )}
          </div>
          <div className="flex flex-col gap-1.5" data-esp-slots>
            {s.slots.map((slot, i) => {
              const p = slot.path ? probes[slot.path] : undefined;
              const problem = slot.path ? slotProblem(slot) : null;
              return (
                <div key={i} className="grid grid-cols-[20px_1fr_110px_24px] items-center gap-2" data-esp-slot={i}>
                  <input type="checkbox" aria-label={`勾选第 ${i + 1} 个文件`} checked={slot.enabled} disabled={!slot.path} onChange={(e) => setSlot(i, { enabled: e.target.checked })} />
                  <div className="min-w-0">
                    <FileInput label={`第 ${i + 1} 个文件`} value={slot.path} onChange={(path) => pickFile(i, path)} placeholder="选 .bin" filters={[{ name: "BIN", extensions: ["bin"] }]} />
                    {p && !("error" in p) && (
                      <div className="mt-0.5 truncate text-[11px] text-muted">
                        {kb(p.size)}
                        {p.merged ? " · 合并好的完整固件" : p.partitionTable ? " · 分区表" : ""} · MD5 {p.md5.slice(0, 8)}…
                      </div>
                    )}
                    {problem && <div className="mt-0.5 text-[11px] text-danger">{problem}</div>}
                  </div>
                  <TextInput aria-label={`第 ${i + 1} 个文件的地址`} value={slot.address} placeholder="0x10000" onChange={(e) => setSlot(i, { address: e.target.value })} />
                  <button
                    className="rounded p-1 text-muted hover:bg-hover hover:text-fg disabled:opacity-30"
                    title="清掉这一行"
                    aria-label={`清掉第 ${i + 1} 个文件`}
                    disabled={!slot.path && !slot.address}
                    onClick={() => setSlot(i, emptySlot())}
                  >
                    <X size={13} />
                  </button>
                </div>
              );
            })}
          </div>
          {combineMsg && <div className="mt-2 text-[11px] text-green-600" data-combine-done>{combineMsg}</div>}
        </Card>

        <Card title="2. SPI Flash 设置">
          <div className="flex flex-wrap gap-x-8 gap-y-2">
            <div role="radiogroup" aria-label="SPI SPEED" className={s.doNotChgBin ? "opacity-50" : ""}>
              <div className="mb-1 text-[11px] text-muted">SPI SPEED</div>
              <div className="flex gap-3">{[["40m", "40MHz"], ["26m", "26.7MHz"], ["20m", "20MHz"], ["80m", "80MHz"]].map(([v, l]) => radio("esp-speed", v, l, s.speed, (x) => set({ speed: x })))}</div>
            </div>
            <div role="radiogroup" aria-label="SPI MODE" className={s.doNotChgBin ? "opacity-50" : ""}>
              <div className="mb-1 text-[11px] text-muted">SPI MODE</div>
              <div className="flex gap-3">{[["qio", "QIO"], ["qout", "QOUT"], ["dio", "DIO"], ["dout", "DOUT"]].map(([v, l]) => radio("esp-mode", v, l, s.mode, (x) => set({ mode: x })))}</div>
            </div>
          </div>
          <div className="mt-2">
            <Checkbox checked={s.doNotChgBin} onChange={(v) => set({ doNotChgBin: v })} label="DoNotChgBin（不改 bin 头里的 SPI 设置）" hint="按固件编译时的设置烧录（乐鑫官方工具默认勾选）。去掉勾才用上面的速率 / 模式" />
            <Checkbox checked={s.eraseAll} onChange={(v) => set({ eraseAll: v })} label="烧录前整片擦除" />
          </div>
          {info && (
            <div className="selectable mt-2 rounded bg-hover px-2 py-1.5 font-mono text-[11px] leading-5" data-esp-info>
              {info.chip} · MAC {info.mac} · Flash {info.flashSize} · 晶振 {info.crystal}
              {info.features && <div className="text-muted">{info.features}</div>}
            </div>
          )}
        </Card>
      </div>

      <div className="flex min-h-0 w-[380px] shrink-0 flex-col gap-3">
        <Card title="下载">
          <div className={`mb-2 rounded px-2 py-1.5 text-[12px] font-medium ${phase === "error" ? "bg-danger/10 text-danger" : phase === "finish" ? "bg-green-600/10 text-green-700" : phase === "idle" ? "bg-hover text-muted" : "bg-accent/10 text-accent"}`} data-esp-phase={phase}>
            {PHASE_TEXT[phase] ?? phase}
          </div>
          <ProgressBar p={prog} state={state} />
          <Row label="串口">
            <div className="flex gap-1">
              <div className="min-w-0 flex-1" data-esp-port>
                <Select
                  value={s.port}
                  disabled={!!busy}
                  onChange={(v) => set({ port: v })}
                  options={ports && ports.length ? ports.map((p) => ({ value: p.path, label: p.label })) : [{ value: "", label: ports ? "（没有找到串口）" : "读取中…" }]}
                />
              </div>
              <button className="rounded p-1 text-muted hover:bg-hover hover:text-fg" title="刷新串口列表" aria-label="刷新串口列表" onClick={refreshPorts} disabled={!!busy}>
                <RefreshCw size={13} />
              </button>
            </div>
          </Row>
          {portErr && <FormError>{portErr}</FormError>}
          <Row label="波特率">
            <Select value={s.baud} disabled={!!busy} onChange={(v) => set({ baud: v })} options={["115200", "230400", "460800", "921600", "1152000", "1500000"].map((v) => ({ value: v, label: v }))} />
          </Row>
          <div className="mt-2 grid grid-cols-3 gap-2">
            <Button variant="primary" onClick={() => run("write")} disabled={!!busy || !!block} title={block ?? undefined}>
              {busy === "烧录" && <Loader2 size={13} className="animate-spin" />}
              START
            </Button>
            <Button onClick={() => void flashApi.cancel("esp")} disabled={!busy} title="写入开始之后就停不下来了（停在一半模组起不来），只在同步 / 擦除阶段有用">
              STOP
            </Button>
            <Button variant="danger-outline" onClick={() => setConfirmErase(true)} disabled={!!busy || !s.port}>
              ERASE
            </Button>
          </div>
          <div className="mt-2">
            <Button onClick={() => run("info")} disabled={!!busy || !s.port}>
              只读取芯片信息
            </Button>
          </div>
          {block && !busy && <div className="mt-2 text-[11px] text-muted" data-esp-block>{block}</div>}
          <div className="mt-2 text-[11px] leading-snug text-muted">同步不上时：确认串口选对了、模组上了电；没有自动下载电路的板子先按住 BOOT 再上电；还不行把波特率降到 115200</div>
        </Card>
        <LogPanel lines={log.lines} onClear={log.clear} label="WIFI " />
      </div>

      <ConfirmDialog
        open={confirmErase}
        onClose={() => setConfirmErase(false)}
        title="整片擦除"
        message="把模组的 Flash 整个擦掉（固件、配网信息都没了），不能撤销。继续吗？"
        confirmText="擦除"
        onConfirm={async () => {
          setConfirmErase(false);
          await run("erase");
        }}
      />
    </div>
  );
}

// ================================================================ 记录

function RecordsPage() {
  const [records, setRecords] = useState<FlashRecord[]>(readRecords);
  const [filter, setFilter] = useState("");
  const [confirmClear, setConfirmClear] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);
  useEffect(() => {
    const on = () => setRecords(readRecords());
    window.addEventListener("qimen:flash-records", on);
    return () => window.removeEventListener("qimen:flash-records", on);
  }, []);
  const q = filter.trim().toLowerCase();
  const shown = q ? records.filter((r) => [r.t, r.kind, r.target, r.fw, r.msg].some((x) => String(x).toLowerCase().includes(q))) : records;
  const okCount = shown.filter((r) => r.ok).length;

  const exportCsv = async () => {
    setMsg(null);
    const [{ save }] = await Promise.all([import("@tauri-apps/plugin-dialog")]);
    const day = new Date().toISOString().slice(0, 10);
    const out = await save({ title: "导出烧录记录", defaultPath: `烧录记录_${day}.csv`, filters: [{ name: "CSV", extensions: ["csv"] }] }).catch(() => null);
    if (!out) return;
    const esc = (v: string) => `"${String(v).replace(/"/g, '""')}"`;
    const head = ["时间", "类型", "目标", "固件", "结果", "信息", "耗时(s)"];
    const lines = [head.join(","), ...shown.map((r) => [r.t, r.kind, r.target, r.fw, r.ok ? "成功" : "失败", r.msg, r.sec.toFixed(1)].map(esc).join(","))];
    try {
      await flashApi.saveText(out, lines.join("\r\n"));
      setMsg(`已导出 ${shown.length} 条到 ${baseName(out)}`);
    } catch (e) {
      setMsg("导出失败：" + errorMessage(e));
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 p-3" data-flash-page="records">
      <div className="flex items-center gap-2">
        <div className="w-[260px]">
          <TextInput aria-label="筛选烧录记录" placeholder="按目标 / 固件 / MAC 筛选" value={filter} onChange={(e) => setFilter(e.target.value)} />
        </div>
        <span className="text-muted" data-records-count>
          {shown.length} 条 · 成功 {okCount} · 失败 {shown.length - okCount}
        </span>
        <span className="ml-auto flex gap-2">
          <Button onClick={exportCsv} disabled={shown.length === 0}>
            <Download size={13} /> 导出 CSV
          </Button>
          <Button variant="danger-outline" onClick={() => setConfirmClear(true)} disabled={records.length === 0}>
            清空
          </Button>
        </span>
      </div>
      {msg && <div className="text-[11px] text-muted" data-records-msg>{msg}</div>}
      <div className="selectable min-h-0 flex-1 overflow-auto rounded border border-line">
        <table className="w-full text-[12px]" aria-label="烧录记录">
          <thead className="sticky top-0 bg-panel text-left text-muted">
            <tr>
              {["时间", "类型", "目标", "固件", "结果", "耗时"].map((h) => (
                <th key={h} className="border-b border-line px-2 py-1.5 font-normal">
                  {h}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {shown.length === 0 && (
              <tr>
                <td colSpan={6} className="px-2 py-8 text-center text-muted">
                  {records.length ? "没有匹配的记录" : "还没有烧录记录。每次烧录 / 擦除（成功或失败）都会记一条"}
                </td>
              </tr>
            )}
            {shown.map((r, i) => (
              <tr key={i} className="border-b border-line/60 hover:bg-hover" data-record={r.ok ? "ok" : "fail"}>
                <td className="px-2 py-1 whitespace-nowrap text-muted">{r.t}</td>
                <td className="px-2 py-1 whitespace-nowrap">{r.kind}</td>
                <td className="px-2 py-1">{r.target}</td>
                <td className="max-w-[260px] truncate px-2 py-1" title={r.fw}>
                  {r.fw}
                </td>
                <td className={`px-2 py-1 ${r.ok ? "text-green-600" : "text-danger"}`}>{r.ok ? `成功${r.msg ? "（" + r.msg + "）" : ""}` : `失败：${r.msg}`}</td>
                <td className="px-2 py-1 whitespace-nowrap text-muted">{r.sec.toFixed(1)} s</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <ConfirmDialog
        open={confirmClear}
        onClose={() => setConfirmClear(false)}
        title="清空烧录记录"
        message={`把全部 ${records.length} 条烧录记录删掉，不能撤销。要留底先导出 CSV。`}
        confirmText="清空"
        onConfirm={async () => {
          localStorage.removeItem(RECORDS_KEY);
          setRecords([]);
          setConfirmClear(false);
        }}
      />
    </div>
  );
}

// ================================================================ 外壳

type Page = "mcu" | "esp" | "uartlog" | "records";
const PAGE_KEY = "qimen.flash.page";

export function FlashWorkspace({ sidebarWidth, switcher }: { sidebarWidth: number; switcher: React.ReactNode }) {
  // 从备份恢复了烧录设置：四页整个重新挂一遍，按新的设置读
  const [generation, setGeneration] = useState(0);
  useEffect(() => {
    const on = () => setGeneration((g) => g + 1);
    window.addEventListener(FLASH_RESTORED, on);
    return () => window.removeEventListener(FLASH_RESTORED, on);
  }, []);
  const [page, setPageState] = useState<Page>(() => (["mcu", "esp", "uartlog", "records"].includes(localStorage.getItem(PAGE_KEY) ?? "") ? (localStorage.getItem(PAGE_KEY) as Page) : "mcu"));
  const setPage = (p: Page) => {
    setPageState(p);
    try {
      localStorage.setItem(PAGE_KEY, p);
    } catch {
      // 同上
    }
  };
  const item = (p: Page, label: string, hint: string, icon: React.ReactNode) => (
    <button
      key={p}
      className={`flex w-full items-start gap-2 rounded px-2 py-2 text-left ${page === p ? "bg-accent/10 text-fg" : "text-muted hover:bg-hover hover:text-fg"}`}
      aria-current={page === p ? "page" : undefined}
      onClick={() => setPage(p)}
    >
      <span className="mt-px shrink-0">{icon}</span>
      <span className="min-w-0">
        <span className="block text-[12px] font-medium">{label}</span>
        <span className="block text-[11px] leading-snug text-muted">{hint}</span>
      </span>
    </button>
  );
  return (
    <div className="flex h-full bg-bg text-[12px]" data-flash-workspace>
      <aside className="flex shrink-0 flex-col border-r border-line bg-panel" style={{ width: sidebarWidth }}>
        {switcher}
        <nav className="flex flex-col gap-0.5 p-1.5" aria-label="烧录">
          {item("mcu", "MCU 烧录", "CMSIS-DAP 探针 · SWD · HC32F4A0 / F460", <Cpu size={15} />)}
          {item("esp", "WIFI 模组", "乐鑫 ESP32-C3 / SOLO-1 · 串口", <Wifi size={15} />)}
          {item("uartlog", "串口日志", "接串口看设备日志 · 实时落盘 · 关键字告警", <ScrollText size={15} />)}
          {item("records", "烧录记录", "每次烧录的结果，可导出 CSV", <ListChecks size={15} />)}
        </nav>
        <div className="mt-auto p-2 text-[11px] leading-snug text-muted">
          探针走 USB HID（免驱）；WIFI 模组要先装好 USB 转串口驱动（CH340 / CP210x）
        </div>
      </aside>
      {/* 四页都挂着、只隐藏：切页时探针连接、日志、进度都还在 */}
      <div className={`min-w-0 flex-1 flex-col ${page === "mcu" ? "flex" : "hidden"}`}>
        <McuPage key={generation} />
      </div>
      <div className={`min-w-0 flex-1 flex-col ${page === "esp" ? "flex" : "hidden"}`}>
        <EspPage key={generation} />
      </div>
      <div className={`min-w-0 flex-1 flex-col ${page === "uartlog" ? "flex" : "hidden"}`}>
        <UartLogPage key={generation} />
      </div>
      <div className={`min-w-0 flex-1 flex-col ${page === "records" ? "flex" : "hidden"}`}>
        <RecordsPage key={generation} />
      </div>
    </div>
  );
}
