// 串口日志：从串口收设备的日志，实时落盘（每行带毫秒时间戳）、按大小 / 时间分割、关键字命中记进事件文件、断线自动重连。
// 从用户自己的 UartLogger（Go，Windows）搬过来；采集在后端的线程里跑（src-tauri/src/uartlog/），
// 这一页只是看和操作：离开烧录工作区、切到别的页，采集照常进行，回来时从后端取回屏幕上的内容和事件。
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { listen } from "@tauri-apps/api/event";
import { Bookmark, Check, ChevronDown, FilePlus2, FolderOpen, Loader2, Pause, Play, RefreshCw, Send, Square, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, Checkbox, ConfirmDialog, FormError, Select, TextInput } from "../../components/ui";
import { errorMessage, flashApi, uartlogApi, UARTLOG_PUSH, type SerialPortEntry, type UartNotice, type UartOptions, type UartPush, type UartStatus } from "../../lib/ipc";

export const UARTLOG_KEY = "qimen.uartlog";

interface UartSettings extends UartOptions {
  sendHex: boolean;
  eol: "crlf" | "cr" | "lf" | "none";
  escape: boolean;
  loopMs: string;
}
const DEFAULT: UartSettings = {
  port: "",
  baud: 115200,
  dataBits: 8,
  parity: "N",
  stopBits: "1",
  dtr: true,
  rts: true,
  logDir: "",
  splitMb: 100,
  splitHours: 0,
  keepFiles: 0,
  timestamp: true,
  hex: false,
  saveRaw: false,
  encoding: "gbk",
  keywords: "error|fail|exception|assert|hardfault|reset",
  logTx: true,
  beep: true,
  sendHex: false,
  eol: "crlf",
  escape: false,
  loopMs: "1000",
};
function loadSettings(): UartSettings {
  try {
    const v = localStorage.getItem(UARTLOG_KEY);
    return v == null ? DEFAULT : { ...DEFAULT, ...JSON.parse(v) };
  } catch {
    return DEFAULT;
  }
}

/** 屏幕上最多留多少字（后端也只留 80 万字节；文件里是全的） */
const SCREEN_MAX = 600_000;
const AUTOREFRESH_MS = 2000;
/** macOS 自带的虚拟口（和 src-tauri/src/flash/esp.rs 的 is_virtual_port 同一份名单）：后端不再列出来，旧设置里存着的当成没选 */
const VIRTUAL_PORTS = new Set(["/dev/cu.Bluetooth-Incoming-Port", "/dev/cu.debug-console"]);

const human = (n: number) => (n >= 1 << 30 ? `${(n / (1 << 30)).toFixed(2)} GB` : n >= 1 << 20 ? `${(n / (1 << 20)).toFixed(1)} MB` : n >= 1024 ? `${(n / 1024).toFixed(1)} KB` : `${n} B`);
const duration = (s: number) => {
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h ? `${h} 小时 ${m} 分` : m ? `${m} 分 ${s % 60} 秒` : `${s} 秒`;
};
const baseName = (p: string) => p.split(/[\\/]/).pop() || p;
const cap = (s: string) => (s.length > SCREEN_MAX ? s.slice(s.length - SCREEN_MAX) : s);

/** 关键字命中 / 断开时响一声（WebView 里没有系统蜂鸣，用 WebAudio 放一个短音） */
function beep() {
  try {
    const Ctx = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctx) return;
    const ctx = new Ctx();
    const o = ctx.createOscillator();
    const g = ctx.createGain();
    o.frequency.value = 1000;
    g.gain.value = 0.15;
    o.connect(g);
    g.connect(ctx.destination);
    o.start();
    o.stop(ctx.currentTime + 0.25);
    o.onended = () => void ctx.close();
  } catch {
    // 放不出声音不要紧
  }
}

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="mb-1.5 grid grid-cols-[72px_1fr] items-center gap-2">
      <span className="text-right text-[12px] text-muted">{label}</span>
      <span className="min-w-0">{children}</span>
    </label>
  );
}

export function UartLogPage() {
  const [s, setS] = useState<UartSettings>(loadSettings);
  const set = (patch: Partial<UartSettings>) =>
    setS((o) => {
      const n = { ...o, ...patch };
      try {
        localStorage.setItem(UARTLOG_KEY, JSON.stringify(n));
      } catch {
        // 存不了只是下次不记得
      }
      return n;
    });
  const [status, setStatus] = useState<UartStatus | null>(null);
  const running = !!status?.running;
  const [text, setText] = useState("");
  const [events, setEvents] = useState<UartNotice[]>([]);
  const [tab, setTab] = useState<"data" | "events">("data");
  const [paused, setPaused] = useState(false);
  const [follow, setFollow] = useState(true);
  const [busy, setBusy] = useState<"start" | "stop" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirmStop, setConfirmStop] = useState(false);
  const [ports, setPorts] = useState<SerialPortEntry[] | null>(null);
  const [portErr, setPortErr] = useState<string | null>(null);
  const [mark, setMark] = useState("");
  const [sendText, setSendText] = useState("");
  const [looping, setLooping] = useState(false);
  const [sendErr, setSendErr] = useState<string | null>(null);

  // 推过来的文字先攒着，每 100ms 往屏幕上放一次（设备一秒能打几千行）
  const pending = useRef("");
  const held = useRef("");
  const pausedRef = useRef(false);
  const beepRef = useRef(s.beep);
  useEffect(() => {
    pausedRef.current = paused;
    beepRef.current = s.beep;
  }, [paused, s.beep]);

  useEffect(() => {
    let alive = true;
    uartlogApi
      .snapshot()
      .then((snap) => {
        if (!alive) return;
        setStatus(snap.status);
        setText(cap(snap.display));
        setEvents(snap.events);
      })
      .catch(() => {});
    const un = listen<UartPush>(UARTLOG_PUSH, (e) => {
      const p = e.payload;
      if (p.type === "data") {
        if (pausedRef.current) held.current = cap(held.current + p.text);
        else pending.current += p.text;
      } else {
        setEvents((l) => [...l.slice(-1999), { level: p.level, text: p.text, beep: p.beep }]);
        if (p.beep && beepRef.current) beep();
      }
    });
    const t = window.setInterval(() => {
      if (!pending.current) return;
      const add = pending.current;
      pending.current = "";
      setText((o) => cap(o + add));
    }, 100);
    return () => {
      alive = false;
      window.clearInterval(t);
      void un.then((f) => f());
    };
  }, []);

  // 状态每秒问一次（采集中）
  useEffect(() => {
    if (!running) return;
    const t = window.setInterval(() => {
      uartlogApi.status().then(setStatus).catch(() => {});
    }, 1000);
    return () => window.clearInterval(t);
  }, [running]);

  // 串口列表：自动刷新（采集中不刷，设置是锁着的）
  const loadPorts = () =>
    flashApi
      .serialPorts()
      .then((list) => {
        setPortErr(null);
        setPorts((prev) => (prev && prev.length === list.length && prev.every((x, i) => x.path === list[i].path && x.label === list[i].label) ? prev : list));
        setS((o) => {
          // 旧版本没插设备时自动选上、存下来的 macOS 虚拟口（蓝牙 / 调试口）：当成没选
          const cur = VIRTUAL_PORTS.has(o.port) ? "" : o.port;
          // 选着的口还在就不动；没选、或者选着的口不在了（拔了）：自动换成检测到的第一个 USB 串口
          if (cur && list.some((p) => p.path === cur)) return cur === o.port ? o : { ...o, port: cur };
          const pick = list.find((p) => p.vid != null);
          const next = pick ? pick.path : cur;
          if (next === o.port) return o;
          const n = { ...o, port: next };
          try {
            localStorage.setItem(UARTLOG_KEY, JSON.stringify(n));
          } catch {
            // 同上
          }
          return n;
        });
      })
      .catch((e) => {
        setPortErr(errorMessage(e));
        setPorts([]);
      });
  useEffect(() => {
    void loadPorts();
    if (running) return;
    const t = window.setInterval(() => {
      if (!document.hidden) void loadPorts();
    }, AUTOREFRESH_MS);
    return () => window.clearInterval(t);
  }, [running]);

  // 自动滚到底
  const screen = useRef<HTMLPreElement>(null);
  useEffect(() => {
    const el = screen.current;
    if (el && follow && tab === "data") el.scrollTop = el.scrollHeight;
  }, [text, follow, tab]);
  const evList = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = evList.current;
    if (el && tab === "events") el.scrollTop = el.scrollHeight;
  }, [events, tab]);

  const start = async () => {
    setError(null);
    setBusy("start");
    try {
      const { sendHex: _a, eol: _b, escape: _c, loopMs: _d, ...options } = s;
      void _a;
      void _b;
      void _c;
      void _d;
      // 先清屏再开始：后端一开始就往外推「开始采集…」这几行，不能等 start 返回之后再清（会把它们清掉），
      // 也不能返回之后再去取一遍快照（这期间推过来的会算两次）
      setText("");
      held.current = "";
      pending.current = "";
      setEvents([]);
      setPaused(false);
      setStatus(await uartlogApi.start(options));
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(null);
    }
  };
  const stop = async () => {
    setBusy("stop");
    setLooping(false);
    try {
      setStatus(await uartlogApi.stop());
    } finally {
      setBusy(null);
    }
  };

  const doSend = async () => {
    setSendErr(null);
    try {
      await uartlogApi.send(sendText, s.sendHex, s.eol, s.escape);
      return true;
    } catch (e) {
      setSendErr(errorMessage(e));
      return false;
    }
  };
  // 循环发送：出错就停
  const sendRef = useRef(doSend);
  useEffect(() => {
    sendRef.current = doSend;
  });
  useEffect(() => {
    if (!looping || !running) return;
    const ms = Math.max(50, parseInt(s.loopMs, 10) || 1000);
    let stopped = false;
    const t = window.setInterval(() => {
      void sendRef.current().then((ok) => {
        if (!ok && !stopped) setLooping(false);
      });
    }, ms);
    return () => {
      stopped = true;
      window.clearInterval(t);
    };
  }, [looping, running, s.loopMs]);

  const reveal = async () => {
    const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
    await revealItemInDir(status?.file || status?.logDir || "").catch(() => {});
  };

  const togglePause = () => {
    if (paused) {
      const add = held.current;
      held.current = "";
      if (add) setText((o) => cap(o + add));
    }
    setPaused(!paused);
  };

  const portKnown = !s.port || !ports || ports.some((p) => p.path === s.port);
  const hits = events.filter((e) => e.level === "hit").length;
  const lock = running || !!busy;
  const num = (v: string, min = 0) => Math.max(min, parseInt(v, 10) || 0);

  return (
    <div className="flex min-h-0 flex-1 gap-3 overflow-hidden p-3" data-flash-page="uartlog">
      {/* 左边：设置（采集中锁住） */}
      <div className="flex w-[300px] shrink-0 flex-col gap-2 overflow-auto rounded border border-line bg-panel p-3" aria-label="串口日志设置" role="region">
        <div className="mb-1 text-[12px] font-medium">串口</div>
        <Field label="串口">
          <span className="flex gap-1">
            <TextInput value={s.port} disabled={lock} placeholder="/dev/cu.usbserial-… 或 COM3" onChange={(e) => set({ port: e.target.value })} aria-label="串口" data-uart-port />
            {/* 检测到的串口：点开就是一个看得见的列表（原来用 datalist，WKWebView 里点了不出列表、要打字才出，等于没有） */}
            <DropdownMenu.Root>
              <DropdownMenu.Trigger asChild>
                <button className="shrink-0 rounded border border-line bg-bg px-1 text-muted hover:bg-hover hover:text-fg disabled:opacity-60" title="从检测到的串口里选" aria-label="选择串口" disabled={lock} data-uart-port-pick>
                  <ChevronDown size={13} />
                </button>
              </DropdownMenu.Trigger>
              <DropdownMenu.Portal>
                <DropdownMenu.Content align="start" sideOffset={4} className="z-50 max-h-[320px] w-[300px] overflow-auto rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg" data-uart-port-menu>
                  {ports === null ? (
                    <div className="px-2 py-1 text-muted">正在读取串口…</div>
                  ) : ports.length === 0 ? (
                    <div className="px-2 py-1 text-muted">{portErr ?? "没有找到串口（插上后会自动出现）"}</div>
                  ) : (
                    ports.map((p) => (
                      <DropdownMenu.Item key={p.path} className="flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white" onSelect={() => set({ port: p.path })}>
                        <span className="min-w-0 flex-1">
                          <span className="block truncate font-medium">{p.label}</span>
                          <span className="block truncate font-mono text-[11px] opacity-70">{p.path}</span>
                        </span>
                        {p.path === s.port && <Check size={13} className="shrink-0" />}
                      </DropdownMenu.Item>
                    ))
                  )}
                  <DropdownMenu.Separator className="my-1 h-px bg-line" />
                  <DropdownMenu.Item className="cursor-default rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white" onSelect={() => void loadPorts()}>
                    重新读取串口列表
                  </DropdownMenu.Item>
                </DropdownMenu.Content>
              </DropdownMenu.Portal>
            </DropdownMenu.Root>
            <button className="rounded p-1 text-muted hover:bg-hover hover:text-fg" title="刷新串口列表" aria-label="刷新串口列表" disabled={lock} onClick={() => void loadPorts()}>
              <RefreshCw size={13} />
            </button>
          </span>
        </Field>
        <div className="-mt-1 mb-1 pl-[80px] text-[11px] leading-snug text-muted" data-uart-port-hint>
          {portErr ? <span className="text-danger">{portErr}</span> : s.port && !portKnown ? "现在没插着——开始采集后会一直等它插上" : ports && ports.length === 0 ? "没有找到串口（插上后会自动出现）" : (ports?.find((p) => p.path === s.port)?.label ?? "")}
        </div>
        <Field label="波特率">
          <span className="flex gap-1">
            <TextInput value={String(s.baud)} disabled={lock} onChange={(e) => set({ baud: num(e.target.value) })} aria-label="波特率" />
            <DropdownMenu.Root>
              <DropdownMenu.Trigger asChild>
                <button className="shrink-0 rounded border border-line bg-bg px-1 text-muted hover:bg-hover hover:text-fg disabled:opacity-60" title="常用波特率" aria-label="选择波特率" disabled={lock} data-uart-baud-pick>
                  <ChevronDown size={13} />
                </button>
              </DropdownMenu.Trigger>
              <DropdownMenu.Portal>
                <DropdownMenu.Content align="start" sideOffset={4} className="z-50 rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg" data-uart-baud-menu>
                  {[9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600, 1500000, 2000000].map((b) => (
                    <DropdownMenu.Item key={b} className="flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white" onSelect={() => set({ baud: b })}>
                      <span className="flex-1">{b}</span>
                      {s.baud === b && <Check size={13} className="shrink-0" />}
                    </DropdownMenu.Item>
                  ))}
                </DropdownMenu.Content>
              </DropdownMenu.Portal>
            </DropdownMenu.Root>
          </span>
        </Field>
        <div className="mb-1.5 grid grid-cols-3 gap-1.5 pl-[80px]">
          <span title="数据位">
            <Select value={String(s.dataBits) as "8"} disabled={lock} onChange={(v) => set({ dataBits: Number(v) })} options={["8", "7", "6", "5"].map((v) => ({ value: v as "8", label: `${v} 位` }))} />
          </span>
          <span title="校验">
            <Select value={s.parity} disabled={lock} onChange={(v) => set({ parity: v })} options={[{ value: "N", label: "无校验" }, { value: "E", label: "偶校验" }, { value: "O", label: "奇校验" }]} />
          </span>
          <span title="停止位">
            <Select value={s.stopBits} disabled={lock} onChange={(v) => set({ stopBits: v })} options={[{ value: "1", label: "1 停止" }, { value: "2", label: "2 停止" }]} />
          </span>
        </div>
        <div className="mb-1 flex gap-4 pl-[80px]">
          <Checkbox checked={s.dtr} onChange={(v) => !lock && set({ dtr: v })} label="DTR" />
          <Checkbox checked={s.rts} onChange={(v) => !lock && set({ rts: v })} label="RTS" />
        </div>

        <div className="mb-1 mt-1 border-t border-line pt-2 text-[12px] font-medium">保存</div>
        <Field label="日志目录">
          <span className="flex gap-1">
            <TextInput value={s.logDir} disabled={lock} placeholder="留空 = 文稿/Qimen串口日志" onChange={(e) => set({ logDir: e.target.value })} aria-label="日志目录" />
            <button
              className="rounded px-1.5 text-[11px] text-muted hover:bg-hover hover:text-fg"
              disabled={lock}
              onClick={async () => {
                const { open } = await import("@tauri-apps/plugin-dialog");
                const dir = await open({ directory: true, title: "日志存到哪个文件夹" });
                if (typeof dir === "string") set({ logDir: dir });
              }}
            >
              选…
            </button>
          </span>
        </Field>
        <Field label="分割">
          <span className="flex items-center gap-1 text-[11px] text-muted">
            <TextInput value={String(s.splitMb)} disabled={lock} onChange={(e) => set({ splitMb: num(e.target.value) })} aria-label="每个文件最大 MB" />
            MB
            <TextInput value={String(s.splitHours)} disabled={lock} onChange={(e) => set({ splitHours: num(e.target.value) })} aria-label="每隔几小时分割" />
            小时
          </span>
        </Field>
        <Field label="保留">
          <span className="flex items-center gap-1 text-[11px] text-muted">
            <TextInput value={String(s.keepFiles)} disabled={lock} onChange={(e) => set({ keepFiles: num(e.target.value) })} aria-label="最多保留几个文件" />
            个文件（0 = 全留；有关键字 / 断开的不删）
          </span>
        </Field>
        <Field label="编码">
          <Select value={s.encoding} disabled={lock} onChange={(v) => set({ encoding: v })} options={[{ value: "gbk", label: "GBK（中文设备常用）" }, { value: "utf8", label: "UTF-8" }]} />
        </Field>
        <div className="pl-[80px]">
          <Checkbox checked={s.timestamp} onChange={(v) => !lock && set({ timestamp: v })} label="每行加时间戳（毫秒）" />
          <Checkbox checked={s.hex} onChange={(v) => !lock && set({ hex: v })} label="HEX 模式" hint="按十六进制记，每行 32 字节；不做关键字匹配" />
          <Checkbox checked={s.saveRaw} onChange={(v) => !lock && set({ saveRaw: v })} label="另存一份原始数据（.bin）" />
          <Checkbox checked={s.logTx} onChange={(v) => !lock && set({ logTx: v })} label="发送的内容也记进日志" />
        </div>

        <div className="mb-1 mt-1 border-t border-line pt-2 text-[12px] font-medium">关键字</div>
        <TextInput value={s.keywords} disabled={lock} placeholder="error|fail|reset" onChange={(e) => set({ keywords: e.target.value })} aria-label="关键字" />
        <div className="text-[11px] leading-snug text-muted">多个用 | 隔开，不分大小写。命中的行记进 *_events.txt（带文件名和行号）</div>
        <Checkbox checked={s.beep} onChange={(v) => set({ beep: v })} label="命中 / 断开时响一声" hint="5 秒内最多响一次" />

        <div className="mt-auto pt-2">
          {error && <FormError>{error}</FormError>}
          {running ? (
            <Button variant="danger-outline" onClick={() => setConfirmStop(true)} disabled={!!busy}>
              {busy === "stop" ? <Loader2 size={13} className="animate-spin" /> : <Square size={13} />}
              停止采集
            </Button>
          ) : (
            <Button variant="primary" onClick={() => void start()} disabled={!!busy || !s.port.trim()} title={!s.port.trim() ? "先选串口" : undefined}>
              {busy === "start" ? <Loader2 size={13} className="animate-spin" /> : <Play size={13} />}
              开始采集
            </Button>
          )}
        </div>
      </div>

      {/* 右边：数据 / 事件 + 发送 + 状态栏 */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-2">
        <div className="flex items-center gap-1 border-b border-line">
          <button className={`px-3 py-1.5 text-[12px] ${tab === "data" ? "border-b-2 border-accent text-fg" : "text-muted hover:text-fg"}`} onClick={() => setTab("data")} aria-pressed={tab === "data"}>
            数据日志
          </button>
          <button className={`px-3 py-1.5 text-[12px] ${tab === "events" ? "border-b-2 border-accent text-fg" : "text-muted hover:text-fg"}`} onClick={() => setTab("events")} aria-pressed={tab === "events"} data-uart-events-tab>
            事件记录（{events.length}
            {hits ? ` · 命中 ${hits}` : ""}）
          </button>
          <span className="ml-auto flex items-center gap-1 pb-1">
            {tab === "data" && (
              <>
                <label className="flex items-center gap-1 text-[11px] text-muted">
                  <input type="checkbox" checked={follow} onChange={(e) => setFollow(e.target.checked)} />
                  自动滚动
                </label>
                <Button onClick={togglePause} title="只停屏幕，文件照常记录">
                  {paused ? <Play size={12} /> : <Pause size={12} />}
                  {paused ? "继续显示" : "暂停显示"}
                </Button>
              </>
            )}
            <Button
              onClick={() => {
                if (tab === "data") {
                  setText("");
                  held.current = "";
                  pending.current = "";
                } else setEvents([]);
              }}
              title="只清屏幕，文件不动"
            >
              <Trash2 size={12} />
              清除显示
            </Button>
          </span>
        </div>

        {tab === "data" ? (
          <pre ref={screen} className="selectable min-h-0 flex-1 overflow-auto whitespace-pre-wrap break-all rounded border border-line bg-bg px-2 py-1 font-mono text-[11px] leading-[1.45]" aria-label="串口数据" data-uart-screen data-paused={paused || undefined}>
            {text || <span className="text-muted">（还没有数据）</span>}
          </pre>
        ) : (
          <div ref={evList} className="selectable min-h-0 flex-1 overflow-auto rounded border border-line bg-bg px-2 py-1 font-mono text-[11px] leading-5" aria-label="事件记录" data-uart-events>
            {events.length === 0 && <div className="text-muted">（没有事件：关键字命中、断开 / 重连、标记都会记在这里）</div>}
            {events.map((e, i) => (
              <div key={i} className={e.level === "hit" ? "text-amber-600" : e.level === "alert" || e.level === "error" ? "text-danger" : e.level === "ok" ? "text-green-600" : ""} data-uart-event={e.level}>
                {e.text}
              </div>
            ))}
          </div>
        )}
        {paused && <div className="text-[11px] text-amber-600" data-uart-paused>屏幕已暂停（文件照常记录），点「继续显示」把这期间的补上</div>}

        {/* 标记 / 新建文件 / 打开目录 */}
        <div className="flex items-center gap-1.5">
          <div className="w-56">
            <TextInput
              value={mark}
              placeholder="标记内容（如：开始测试 A）"
              aria-label="标记内容"
              onChange={(e) => setMark(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && running) {
                  e.preventDefault();
                  void uartlogApi.mark(mark).then(() => setMark("")).catch((x) => setSendErr(errorMessage(x)));
                }
              }}
            />
          </div>
          <Button onClick={() => void uartlogApi.mark(mark).then(() => setMark("")).catch((x) => setSendErr(errorMessage(x)))} disabled={!running} title="在日志里插一行「===== 标记: … =====」，方便以后找">
            <Bookmark size={12} />
            插入标记
          </Button>
          <Button onClick={() => void uartlogApi.newFile().catch((x) => setSendErr(errorMessage(x)))} disabled={!running} title="马上换一个新文件接着记">
            <FilePlus2 size={12} />
            新建文件
          </Button>
          <Button onClick={() => void reveal()} disabled={!status?.file && !status?.logDir} title={status?.file || status?.logDir || "还没有开始过采集"}>
            <FolderOpen size={12} />
            打开目录
          </Button>
        </div>

        {/* 发送 */}
        <div className="flex items-center gap-1.5" role="group" aria-label="发送">
          <div className="min-w-0 flex-1">
            <TextInput
              value={sendText}
              placeholder={s.sendHex ? "41 54 0D 0A" : s.escape ? "AT\\r\\n（可以写 \\r \\n \\t \\xHH）" : "要发送的内容，回车发送"}
              aria-label="发送内容"
              onChange={(e) => setSendText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                  e.preventDefault();
                  if (running) void doSend();
                }
              }}
            />
          </div>
          <span className="w-[76px]" title="发送格式">
            <Select value={s.sendHex ? "hex" : "ascii"} onChange={(v) => set({ sendHex: v === "hex" })} options={[{ value: "ascii", label: "文本" }, { value: "hex", label: "HEX" }]} />
          </span>
          <span className="w-[84px]" title="结尾加什么（HEX 不加）">
            <Select value={s.eol} onChange={(v) => set({ eol: v })} options={[{ value: "crlf", label: "\\r\\n" }, { value: "cr", label: "\\r" }, { value: "lf", label: "\\n" }, { value: "none", label: "不加" }]} />
          </span>
          <label className="flex items-center gap-1 text-[11px] text-muted" title="把 \r \n \t \0 \\ \xHH 换成对应的字符">
            <input type="checkbox" checked={s.escape} onChange={(e) => set({ escape: e.target.checked })} />
            转义
          </label>
          <label className="flex items-center gap-1 text-[11px] text-muted" title="每隔这么多毫秒发一次，出错自动停">
            <input type="checkbox" checked={looping} disabled={!running} onChange={(e) => setLooping(e.target.checked)} aria-label="循环发送" />
            循环
            <input className="w-12 rounded border border-line bg-bg px-1 text-[11px]" value={s.loopMs} onChange={(e) => set({ loopMs: e.target.value.replace(/\D/g, "") })} aria-label="循环间隔毫秒" />
            ms
          </label>
          <Button variant="primary" onClick={() => void doSend()} disabled={!running || !sendText} title={!running ? "先开始采集" : undefined}>
            <Send size={12} />
            发送
          </Button>
        </div>
        {sendErr && <div className="text-[11px] text-danger" data-uart-send-error>{sendErr}</div>}

        {/* 状态栏 */}
        <div className="flex flex-wrap items-center gap-x-4 gap-y-0.5 rounded bg-hover px-2 py-1 text-[11px] text-muted" data-uart-status={running ? (status?.connected ? "connected" : "waiting") : "stopped"}>
          <span className={`font-medium ${running ? (status?.connected ? "text-green-600" : "text-amber-600") : ""}`}>
            {running ? (status?.connected ? `采集中 · ${status.port} ${status.frame}` : status?.waitReason || "等待串口") : "未采集"}
          </span>
          {status && (status.running || status.seconds > 0) && (
            <>
              <span>运行 {duration(status.seconds)}</span>
              <span>
                收 {human(status.rx)} · 发 {human(status.tx)}
              </span>
              <span data-uart-counts>
                命中 {status.hits} · 断开 {status.disconnects}
              </span>
              {status.diskFree != null && <span className={status.diskFree < 1 << 30 ? "text-danger" : ""}>磁盘剩 {human(status.diskFree)}</span>}
              {status.file && (
                <span className="min-w-0 truncate" title={status.file} data-uart-file>
                  {baseName(status.file)}（{human(status.size)}
                  {status.parts > 1 ? ` · 第 ${status.parts} 个` : ""}）
                </span>
              )}
            </>
          )}
        </div>
      </div>

      <ConfirmDialog
        open={confirmStop}
        title="停止采集"
        message="停止之后不再记录这个串口的数据（已经记下的都在文件里）。"
        confirmText="停止"
        tone="normal"
        onClose={() => setConfirmStop(false)}
        onConfirm={async () => {
          setConfirmStop(false);
          await stop();
        }}
      />
    </div>
  );
}
