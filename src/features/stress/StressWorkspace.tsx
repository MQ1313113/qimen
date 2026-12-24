// 压测工作区：照 DeskBoxSim（用户给的 Windows 压测工具）重做的「整机模拟压测」——
// 原工具两页：「整机模拟」（A 板传感器数据 + B 板 MQTT 行为）和「并发测试」（N 台假设备连 MQTT broker），
// 并发测试直接用整机模拟页 A 板面板里的参数。这里合成一个页面、一个三级菜单：
// 上面是两边共用的 Broker 和 A 板参数面板，下面按步骤切 ① 整机模拟（先拿 1 台验证）→ ② 并发压测。
// 协议和帧都在后端（src-tauri/src/stress/）；这里管界面、参数（localStorage）和曲线。
// 两步的面板都挂着只隐藏；切到别的工作区时状态在 store 里（src/stores/stress.ts），测试照跑。
import { Activity, FlaskConical, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, Checkbox, Field, Select, TextInput } from "../../components/ui";
import { errorMessage, stressApi, type StressBroker, type StressDeviceConfig, type StressLoadConfig, type StressPattern, type StressSensor } from "../../lib/ipc";
import { useStress, type StressLog, type StressPoint } from "../../stores/stress";

// ---------------------------------------------------------------- 默认值 / 存取

const LOAD_KEY = "qimen.stress.load";
const DEVICE_KEY = "qimen.stress.device";
const PAGE_KEY = "qimen.stress.page";

const BROKER_DEFAULT: StressBroker = { host: "broker.example.com", port: 1883, username: "admin", password: "public" };

export const SENSOR_DEFAULT: StressSensor = {
  rate: 16,
  strokeRisk: 0,
  onbedRatio: 60,
  stateInBed: 1,
  bodyMovement: 1,
  sosFlag: 0,
  currentThreshold: 30,
  leaveSensitivity: 0,
  sittingSensitivity: 0,
  mergedAlarm: 0,
  alarmCounter: 0,
  runtime: 0,
  bodyMovementFlag: 0,
  breathTh: 6,
  awakeState: 0,
  onbedRatioMinute: 60,
  onbedState: 1,
  rateMinute: 16,
  bedType: 66,
  version: [5, 1, 2],
  pattern: "supine",
};

interface LoadSettings extends StressBroker {
  count: number;
  startMac: string;
  reportIntervalMs: number;
  connectIntervalMs: number;
  deviceInfo: boolean;
  heartbeat: boolean;
  replyQuery: boolean;
  durationSecs: number;
}
const LOAD_DEFAULT: LoadSettings = { ...BROKER_DEFAULT, count: 100, startMac: "000000000000", reportIntervalMs: 2000, connectIntervalMs: 50, deviceInfo: true, heartbeat: true, replyQuery: true, durationSecs: 0 };

interface DeviceSettings extends StressBroker {
  mac: string;
  subscribe: string;
  serverTopic: string;
  reportIntervalMs: number;
  minuteIntervalMs: number;
  autoRealtime: boolean;
  autoMinute: boolean;
  sensor: StressSensor;
}
const DEVICE_DEFAULT: DeviceSettings = {
  ...BROKER_DEFAULT,
  mac: "000000000001",
  subscribe: "",
  serverTopic: "/server/4g",
  reportIntervalMs: 2000,
  minuteIntervalMs: 60000,
  autoRealtime: true,
  autoMinute: true,
  sensor: SENSOR_DEFAULT,
};

function load<T extends object>(key: string, fallback: T): T {
  try {
    const v = localStorage.getItem(key);
    if (v == null) return fallback;
    const parsed = JSON.parse(v) as Record<string, unknown>;
    const out = { ...fallback, ...parsed } as T;
    // 里面嵌着 sensor 的（整机模拟的设置）：只取认得的字段，缺的用默认值补上（以后加了新字段，老数据也能用）
    const base = (fallback as { sensor?: StressSensor }).sensor;
    if (base && parsed.sensor && typeof parsed.sensor === "object") (out as { sensor: StressSensor }).sensor = { ...base, ...(parsed.sensor as Partial<StressSensor>) };
    return out;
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

/** 合并之前「整机模拟」和「并发测试」各存一份 Broker 设置；现在共用一份（以整机模拟的为准，
 *  没存过整机模拟、只填过并发测试的，沿用并发测试里填的那套），老数据照旧读得出来。 */
function initialSettings(): { device: DeviceSettings; load: LoadSettings } {
  const device = load(DEVICE_KEY, DEVICE_DEFAULT);
  let l = load(LOAD_KEY, LOAD_DEFAULT);
  try {
    if (localStorage.getItem(DEVICE_KEY) == null && localStorage.getItem(LOAD_KEY) != null) {
      const b = { host: l.host, port: l.port, username: l.username, password: l.password };
      Object.assign(device, b);
      l = { ...l, ...b };
    }
  } catch {
    // localStorage 用不了就用默认值
  }
  return { device, load: { ...l, host: device.host, port: device.port, username: device.username, password: device.password } };
}

// ---------------------------------------------------------------- 小工具

const MAC_RE = /^[0-9a-fA-F]{12}$/;
const cleanMac = (s: string) => s.replace(/[:\-\s]/g, "");
/** 起始 MAC + 台数 → 结束 MAC；起始 MAC 不对时是 null */
function macRange(start: string, count: number): { from: string; to: string } | null {
  const h = cleanMac(start);
  if (!MAC_RE.test(h) || !Number.isFinite(count) || count < 1) return null;
  const from = BigInt("0x" + h);
  const to = (from + BigInt(Math.floor(count) - 1)) & 0xffffffffffffn;
  return { from: h.toUpperCase(), to: to.toString(16).toUpperCase().padStart(12, "0") };
}
const fmtInt = (n: number) => n.toLocaleString("en-US");
const fmtBytes = (n: number) => (n >= 1024 * 1024 ? `${(n / 1024 / 1024).toFixed(2)} MB` : n >= 1024 ? `${(n / 1024).toFixed(1)} KB` : `${n} B`);
const fmtSecs = (ms: number) => {
  const s = Math.floor(ms / 1000);
  return `${String(Math.floor(s / 60)).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
};
const byte255 = (s: string) => {
  const n = Number(s);
  if (!Number.isFinite(n)) return 0;
  return Math.max(0, Math.min(255, Math.floor(n)));
};

// ---------------------------------------------------------------- 公共小件

function Card({ title, children, right }: { title: string; children: React.ReactNode; right?: React.ReactNode }) {
  return (
    <section className="rounded border border-line bg-panel">
      <header className="flex h-8 items-center border-b border-line px-3 text-[12px] font-medium">
        {title}
        <span className="ml-auto">{right}</span>
      </header>
      <div className="p-3">{children}</div>
    </section>
  );
}

function LogPanel({ lines, onClear, label }: { lines: StressLog[]; onClear: () => void; label: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [lines]);
  return (
    <div className="flex min-h-0 flex-1 flex-col rounded border border-line">
      <div className="flex h-7 shrink-0 items-center border-b border-line px-2 text-[11px] text-muted">
        日志（{lines.length} 条）
        <button className="ml-auto rounded p-1 hover:bg-hover hover:text-fg" title="清空日志" aria-label={`清空${label}日志`} onClick={onClear}>
          <Trash2 size={12} />
        </button>
      </div>
      <div ref={ref} className="selectable min-h-0 flex-1 overflow-auto px-2 py-1 font-mono text-[11px] leading-5" aria-label={`${label}日志`} data-stress-log>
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

function BrokerFields({ value, onChange, disabled, labels }: { value: StressBroker; onChange: (v: StressBroker) => void; disabled?: boolean; labels?: { host?: string } }) {
  return (
    <div className="grid grid-cols-2 gap-x-6">
      <Field label="Broker 地址">
        <TextInput value={value.host} disabled={disabled} aria-label={labels?.host ?? "Broker 地址"} placeholder="例如 broker.example.com" onChange={(e) => onChange({ ...value, host: e.target.value })} />
      </Field>
      <Field label="端口">
        <TextInput type="number" value={String(value.port)} disabled={disabled} onChange={(e) => onChange({ ...value, port: bytePort(e.target.value) })} />
      </Field>
      <Field label="用户名">
        <TextInput value={value.username} disabled={disabled} onChange={(e) => onChange({ ...value, username: e.target.value })} />
      </Field>
      <Field label="密码">
        <TextInput type="password" value={value.password} disabled={disabled} onChange={(e) => onChange({ ...value, password: e.target.value })} />
      </Field>
    </div>
  );
}
const bytePort = (s: string) => {
  const n = Number(s);
  return Number.isFinite(n) ? Math.max(0, Math.min(65535, Math.floor(n))) : 0;
};

// ---------------------------------------------------------------- 曲线

const SERIES_COLOR = { online: "#16a34a", send: "#2563eb", recv: "#9333ea" };

function niceMax(v: number): number {
  if (v <= 1) return 1;
  const mag = 10 ** Math.floor(Math.log10(v));
  for (const m of [1, 2, 2.5, 5, 10]) {
    if (m * mag >= v) return m * mag;
  }
  return 10 * mag;
}

function LineChart({ title, unit, points, series, chart }: { title: string; unit: string; points: StressPoint[]; series: { key: "online" | "sendRate" | "recvRate"; label: string; color: string }[]; chart: string }) {
  const [hover, setHover] = useState<number | null>(null);
  const W = 560;
  const H = 128;
  const L = 46;
  const R = 10;
  const T = 8;
  const B = 20;
  const n = points.length;
  const t0 = n ? points[0].t : 0;
  const t1 = n ? points[n - 1].t : 1;
  const max = niceMax(Math.max(1, ...points.flatMap((p) => series.map((s) => p[s.key]))));
  const x = (t: number) => L + (t1 > t0 ? ((t - t0) / (t1 - t0)) * (W - L - R) : (W - L - R) / 2);
  const y = (v: number) => T + (1 - v / max) * (H - T - B);
  const path = (key: "online" | "sendRate" | "recvRate") => points.map((p, i) => `${i ? "L" : "M"}${x(p.t).toFixed(1)},${y(p[key]).toFixed(1)}`).join(" ");
  const hi = hover != null && hover < n ? hover : null;
  const fmt = (v: number) => (Number.isInteger(v) || v >= 100 ? Math.round(v).toLocaleString("en-US") : v >= 10 ? v.toFixed(1) : v.toFixed(2));
  const ticks = [0, max / 2, max];
  return (
    <div className="rounded border border-line bg-panel p-2" data-chart={chart}>
      <div className="mb-1 flex items-center gap-3 text-[11px]">
        <span className="font-medium text-fg">{title}</span>
        {series.map((s) => (
          <span key={s.key} className="flex items-center gap-1 text-muted">
            <span className="inline-block h-0.5 w-3 rounded" style={{ background: s.color }} />
            {s.label}
            <b className="font-mono font-normal text-fg" data-chart-value={s.key}>
              {n ? fmt(points[n - 1][s.key]) : "0"}
            </b>
          </span>
        ))}
        <span className="ml-auto text-muted">{unit}</span>
      </div>
      <div className="relative">
        <svg
          viewBox={`0 0 ${W} ${H}`}
          className="block w-full select-none"
          role="img"
          aria-label={title}
          onMouseMove={(e) => {
            if (!n) return;
            const r = e.currentTarget.getBoundingClientRect();
            const px = ((e.clientX - r.left) / r.width) * W;
            const ratio = Math.max(0, Math.min(1, (px - L) / (W - L - R)));
            setHover(Math.round(ratio * (n - 1)));
          }}
          onMouseLeave={() => setHover(null)}
        >
          {ticks.map((v) => (
            <g key={v}>
              <line x1={L} x2={W - R} y1={y(v)} y2={y(v)} stroke="var(--color-line)" strokeWidth={1} />
              <text x={L - 5} y={y(v) + 3} textAnchor="end" fontSize={9} fill="var(--color-muted)">
                {v >= 1000 ? `${(v / 1000).toFixed(v % 1000 ? 1 : 0)}k` : Number.isInteger(v) ? v : v.toFixed(1)}
              </text>
            </g>
          ))}
          <line x1={L} x2={L} y1={T} y2={H - B} stroke="var(--color-line)" strokeWidth={1} />
          <text x={L} y={H - 6} fontSize={9} fill="var(--color-muted)">
            0s
          </text>
          <text x={W - R} y={H - 6} fontSize={9} textAnchor="end" fill="var(--color-muted)">
            {Math.round(t1)}s
          </text>
          {n === 1 && series.map((s) => <circle key={s.key} cx={x(points[0].t)} cy={y(points[0][s.key])} r={2.5} fill={s.color} />)}
          {n >= 2 &&
            series.map((s) => (
              <path key={s.key} d={path(s.key)} fill="none" stroke={s.color} strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" data-series={s.key} />
            ))}
          {hi != null && (
            <g>
              <line x1={x(points[hi].t)} x2={x(points[hi].t)} y1={T} y2={H - B} stroke="var(--color-muted)" strokeWidth={1} strokeDasharray="3 3" />
              {series.map((s) => (
                <circle key={s.key} cx={x(points[hi].t)} cy={y(points[hi][s.key])} r={3.5} fill={s.color} stroke="var(--color-panel)" strokeWidth={2} />
              ))}
            </g>
          )}
        </svg>
        {hi != null && (
          <div
            className="pointer-events-none absolute top-1 rounded border border-line bg-bg px-2 py-1 text-[11px] shadow-sm"
            style={{ left: `${Math.min(80, Math.max(0, (x(points[hi].t) / W) * 100))}%` }}
            data-chart-tip
          >
            <div className="text-muted">{points[hi].t.toFixed(1)} 秒</div>
            {series.map((s) => (
              <div key={s.key} className="flex items-center gap-1.5">
                <span className="inline-block h-1.5 w-1.5 rounded-full" style={{ background: s.color }} />
                {s.label} <span className="font-mono">{fmt(points[hi][s.key])}</span>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- 并发测试

const statCell = "flex flex-col rounded border border-line bg-bg px-2.5 py-1.5";
function Stat({ name, label, value, tone }: { name: string; label: string; value: string; tone?: "ok" | "warn" | "danger" }) {
  const cls = tone === "ok" ? "text-green-600" : tone === "warn" ? "text-amber-600" : tone === "danger" ? "text-danger" : "text-fg";
  return (
    <div className={statCell} data-stat={name}>
      <span className="text-[11px] text-muted">{label}</span>
      <span className={`font-mono text-[15px] leading-5 ${cls}`} data-stat-value>
        {value}
      </span>
    </div>
  );
}

function LoadPage({ settings: s, onChange: set, sensor }: { settings: LoadSettings; onChange: (patch: Partial<LoadSettings>) => void; sensor: StressSensor }) {
  const running = useStress((x) => x.loadRunning);
  const stopping = useStress((x) => x.loadStopping);
  const stats = useStress((x) => x.stats);
  const points = useStress((x) => x.points);
  const logs = useStress((x) => x.loadLogs);
  const { startLoad, stopLoad, clearLoad } = useStress.getState();
  const [formError, setFormError] = useState<string | null>(null);
  const range = macRange(s.startMac, s.count);

  // 切回来时和后端对一下（页面重新加载时 store 是空的）
  useEffect(() => {
    let alive = true;
    stressApi
      .loadStatus()
      .then((st) => {
        if (alive && st && !useStress.getState().stats) useStress.setState({ stats: st, loadRunning: st.running });
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  const start = () => {
    setFormError(null);
    if (!s.host.trim()) return setFormError("Broker 地址没有填");
    if (!range) return setFormError("起始 MAC 不对：要 12 位十六进制，如 000000000000");
    if (s.count < 1 || s.count > 10000) return setFormError("客户端数量要在 1～10000 之间");
    if (s.reportIntervalMs < 200) return setFormError("数据上报间隔不能小于 200 毫秒");
    const cfg: StressLoadConfig = { host: s.host, port: s.port, username: s.username, password: s.password, count: s.count, startMac: range.from, reportIntervalMs: s.reportIntervalMs, connectIntervalMs: s.connectIntervalMs, deviceInfo: s.deviceInfo, heartbeat: s.heartbeat, replyQuery: s.replyQuery, durationSecs: s.durationSecs, sensor };
    void startLoad(cfg);
  };
  const clear = () => {
    if (running) return;
    clearLoad();
  };
  const st = stats;
  const last = points.length ? points[points.length - 1] : null;

  return (
    <div className="flex flex-col gap-2">
      <Card title="并发压测配置（用上面 A 板参数，每台设备以 MAC 作为 ClientID 连接 MQTT）">
        <div className="grid grid-cols-2 gap-x-6">
          <Field label="客户端数量">
            <TextInput type="number" min={1} max={10000} value={String(s.count)} disabled={running} onChange={(e) => set({ count: Math.max(0, Math.floor(Number(e.target.value) || 0)) })} />
          </Field>
          <Field label="起始MAC(12位十六进制)">
            <TextInput value={s.startMac} disabled={running} placeholder="000000000000" className="font-mono" onChange={(e) => set({ startMac: e.target.value })} />
          </Field>
          <Field label="数据上报间隔（毫秒）">
            <TextInput type="number" value={String(s.reportIntervalMs)} disabled={running} onChange={(e) => set({ reportIntervalMs: Math.max(0, Math.floor(Number(e.target.value) || 0)) })} />
          </Field>
          <Field label="连接发起间隔（毫秒）">
            <TextInput type="number" value={String(s.connectIntervalMs)} disabled={running} onChange={(e) => set({ connectIntervalMs: Math.max(0, Math.floor(Number(e.target.value) || 0)) })} />
          </Field>
          <Field label="运行时长（秒，0 = 手动停止）">
            <TextInput type="number" min={0} value={String(s.durationSecs)} disabled={running} onChange={(e) => set({ durationSecs: Math.max(0, Math.floor(Number(e.target.value) || 0)) })} />
          </Field>
          <div className="mb-2.5 flex flex-col justify-end gap-0.5 pb-1 text-[11px]">
            <span className="text-muted">MAC范围</span>
            <span className="selectable font-mono text-fg" data-mac-range>
              {range ? `${range.from} ~ ${range.to}（共 ${fmtInt(s.count)} 台）` : <span className="text-danger">起始 MAC 不对：要 12 位十六进制，如 000000000000</span>}
            </span>
          </div>
        </div>
        <Field label="连上之后" group>
          <div className="grid grid-cols-2 gap-x-6">
            <Checkbox checked={s.deviceInfo} disabled={running} onChange={(v) => set({ deviceInfo: v })} label="连接后上报设备信息(0x25)" />
            <Checkbox checked={s.heartbeat} disabled={running} onChange={(v) => set({ heartbeat: v })} label="周期业务心跳(30s)" />
            <Checkbox checked={s.replyQuery} disabled={running} onChange={(v) => set({ replyQuery: v })} label="回复云端查询(0x25)" />
          </div>
        </Field>
        <p className="mb-2 text-[11px] leading-snug text-muted" data-load-sensor-hint>
          上报数据用上面「A 板模拟参数」当前的参数（呼吸率 {sensor.rate}、压力系数 {sensor.onbedRatio}、在床 {sensor.stateInBed}、体动 {sensor.bodyMovement}、报警 {sensor.mergedAlarm}）；每台的 IMEI 字段自动换成各自的 MAC。开始后再改 A 板参数不影响这次测试。
        </p>
        {formError && (
          <div className="mb-2 text-[12px] text-danger" role="alert" data-load-error>
            {formError}
          </div>
        )}
        <div className="flex items-center gap-2">
          {running ? (
            <Button variant="danger-outline" disabled={stopping} onClick={() => void stopLoad()}>
              {stopping ? "正在停止…" : "停止并发测试"}
            </Button>
          ) : (
            <Button variant="primary" onClick={start}>
              开始并发测试
            </Button>
          )}
          <Button disabled={running || !stats} onClick={clear}>
            清空统计
          </Button>
          <span className="ml-auto text-[11px] text-muted">{running ? "运行中" : st ? `已停止（用时 ${fmtSecs(st.elapsedMs)}）` : "未运行"}</span>
        </div>
      </Card>

      <div className="grid grid-cols-4 gap-2 lg:grid-cols-6" data-stress-stats>
        <Stat name="clients" label="客户端" value={fmtInt(st?.clients ?? s.count)} />
        <Stat name="online" label="在线" value={fmtInt(st?.online ?? 0)} tone="ok" />
        <Stat name="connecting" label="连接中" value={fmtInt(st?.connecting ?? 0)} tone="warn" />
        <Stat name="waiting" label="等待重连" value={fmtInt(st?.waiting ?? 0)} tone="warn" />
        <Stat name="connectedTotal" label="连接成功累计" value={fmtInt(st?.connectedTotal ?? 0)} />
        <Stat name="failed" label="连接失败" value={fmtInt(st?.failed ?? 0)} tone={(st?.failed ?? 0) > 0 ? "danger" : undefined} />
        <Stat name="sent" label="发送" value={fmtInt(st?.sent ?? 0)} />
        <Stat name="received" label="接收" value={fmtInt(st?.received ?? 0)} />
        <Stat name="sentBytes" label="发送字节" value={fmtBytes(st?.sentBytes ?? 0)} />
        <Stat name="recvBytes" label="接收字节" value={fmtBytes(st?.recvBytes ?? 0)} />
        <Stat name="elapsed" label="已运行" value={fmtSecs(st?.elapsedMs ?? 0)} />
        <Stat name="sendRate" label="发送速率（条/秒）" value={last ? last.sendRate.toFixed(1) : "0"} />
      </div>

      <div className="grid grid-cols-1 gap-2 xl:grid-cols-2">
        <LineChart title="在线客户端" unit="台" points={points} series={[{ key: "online", label: "在线", color: SERIES_COLOR.online }]} chart="online" />
        <LineChart
          title="消息速率"
          unit="条 / 秒"
          points={points}
          series={[
            { key: "sendRate", label: "发送", color: SERIES_COLOR.send },
            { key: "recvRate", label: "接收", color: SERIES_COLOR.recv },
          ]}
          chart="rate"
        />
      </div>

      <div className="flex h-64 min-h-0 shrink-0 flex-col">
        <LogPanel lines={logs} onClear={() => useStress.setState({ loadLogs: [] })} label="并发测试" />
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- 整机模拟

const SENSOR_NUM: { key: Exclude<keyof StressSensor, "version" | "pattern">; label: string }[] = [
  { key: "rate", label: "呼吸率 rate" },
  { key: "strokeRisk", label: "卒中风险 stroke_risk" },
  { key: "onbedRatio", label: "压力系数 onbed_ratio" },
  { key: "stateInBed", label: "在床状态 state_in_bed" },
  { key: "bodyMovement", label: "体动等级 body_movement" },
  { key: "sosFlag", label: "SOS标志 sos_flag" },
  { key: "mergedAlarm", label: "合并报警 merged_alarm" },
  { key: "alarmCounter", label: "预警计数 alarm_counter[0]" },
  { key: "currentThreshold", label: "在离床阈值 current_threshold" },
  { key: "leaveSensitivity", label: "离床报警灵敏度" },
  { key: "sittingSensitivity", label: "坐床边灵敏度" },
  { key: "runtime", label: "运行时长 runtime" },
  { key: "bodyMovementFlag", label: "体动标志 body_movement_flag" },
  { key: "breathTh", label: "呼吸门限 breath_th" },
  { key: "awakeState", label: "清醒状态 awake_state" },
  { key: "onbedState", label: "分钟在床状态 onbed_state" },
  { key: "rateMinute", label: "分钟呼吸率 rate_minute" },
  { key: "onbedRatioMinute", label: "分钟压力系数 onbed_ratio_minute" },
];

const QUERY_25 = '{"PkgType":"NonPassthrough","Command":"0x25","Seq":"1","DataSum":""}';
const PASSTHROUGH_60 = '{"PkgType":"Passthrough","Command":"0x60","Seq":"1","DataSum":"0102030405"}';
const PARAM_FC16 = '{"PkgType":"Passthrough","Command":"0x30","Seq":"1","DataSum":"FC1606"}';

const PHASE_TEXT: Record<string, string> = { connecting: "连接中", online: "在线", waiting: "等待重连", stopped: "已停止" };

function DevicePage({ device, onDevice }: { device: DeviceSettings; onDevice: (d: DeviceSettings) => void }) {
  const running = useStress((x) => x.deviceRunning);
  const stopping = useStress((x) => x.deviceStopping);
  const status = useStress((x) => x.device);
  const logs = useStress((x) => x.deviceLogs);
  const { startDevice, stopDevice, clearDeviceLogs } = useStress.getState();
  const [formError, setFormError] = useState<string | null>(null);
  const [cloudText, setCloudText] = useState(QUERY_25);
  const [sendError, setSendError] = useState<string | null>(null);
  const mac = cleanMac(device.mac);
  const macOk = MAC_RE.test(mac);
  const subTopic = device.subscribe.trim() || `/sensor/${macOk ? mac.toUpperCase() : "<MAC>"}`;

  const set = (patch: Partial<DeviceSettings>) => {
    const next = { ...device, ...patch };
    onDevice(next);
  };

  useEffect(() => {
    let alive = true;
    stressApi
      .deviceStatus()
      .then((d) => {
        if (alive && d && !useStress.getState().device) useStress.setState({ device: d, deviceRunning: d.running });
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  const start = () => {
    setFormError(null);
    if (!macOk) return setFormError("设备 ID（MAC）不对：要 12 位十六进制");
    if (!device.host.trim()) return setFormError("Broker 地址没有填");
    if (device.reportIntervalMs < 200) return setFormError("实时帧间隔不能小于 200 毫秒");
    const cfg: StressDeviceConfig = { host: device.host, port: device.port, username: device.username, password: device.password, mac: mac.toUpperCase(), reportIntervalMs: device.reportIntervalMs, minuteIntervalMs: device.minuteIntervalMs, autoRealtime: device.autoRealtime, autoMinute: device.autoMinute, sensor: device.sensor };
    void startDevice(cfg);
  };
  const publish = async (text: string) => {
    setSendError(null);
    try {
      await stressApi.devicePublish(text);
    } catch (e) {
      setSendError(errorMessage(e));
    }
  };
  const online = !!status && status.phase === "online";

  return (
    <div className="flex flex-col gap-2">
      <div className="grid grid-cols-1 gap-2 xl:grid-cols-2">
        <Card title="B 板模拟器（ESP32 通讯模组）">
          <div className="grid grid-cols-2 gap-x-6">
            <Field label="设备ID(MAC)">
              <TextInput value={device.mac} disabled={running} className="font-mono" onChange={(e) => set({ mac: e.target.value })} />
            </Field>
            <Field label="订阅 Topic" hint={`留空 = ${`/sensor/${macOk ? mac.toUpperCase() : "<MAC>"}`}`}>
              <TextInput value={device.subscribe} disabled={running} placeholder={`/sensor/${macOk ? mac.toUpperCase() : ""}`} onChange={(e) => set({ subscribe: e.target.value })} />
            </Field>
            <Field label="发布 Topic">
              <TextInput value={device.serverTopic} disabled={running} onChange={(e) => set({ serverTopic: e.target.value })} />
            </Field>
            <Field label="实时帧间隔（毫秒）">
              <TextInput type="number" value={String(device.reportIntervalMs)} disabled={running} onChange={(e) => set({ reportIntervalMs: Math.max(0, Math.floor(Number(e.target.value) || 0)) })} />
            </Field>
            <Field label="分钟帧间隔（毫秒）">
              <TextInput type="number" value={String(device.minuteIntervalMs)} disabled={running} onChange={(e) => set({ minuteIntervalMs: Math.max(0, Math.floor(Number(e.target.value) || 0)) })} />
            </Field>
            <Field label="自动发帧" group>
              <Checkbox checked={device.autoRealtime} onChange={(v) => set({ autoRealtime: v })} label="自动实时帧" hint="每「实时帧间隔」发一帧 56 字节的 0x30 数据" />
              <Checkbox checked={device.autoMinute} onChange={(v) => set({ autoMinute: v })} label="自动分钟帧" hint="每「分钟帧间隔」发一帧 1108 字节（带 32×32 压力矩阵），那一轮不再单发实时帧" />
            </Field>
          </div>
          <p className="mb-2 text-[11px] leading-snug text-muted">
            行为：连上后订阅 {subTopic}，上报设备信息（0x25），每 30 秒发业务心跳；合并报警是 10 / 14 时发报警帧（1029 字节，回到 0 才能再发）；收到云端 0x25 查询回设备信息，收到透传的 FC id val 记下参数。断开 10 秒后自动重连。
          </p>
          {formError && (
            <div className="mb-2 text-[12px] text-danger" role="alert" data-device-error>
              {formError}
            </div>
          )}
          <div className="flex items-center gap-2">
            {running ? (
              <Button variant="danger-outline" disabled={stopping} onClick={() => void stopDevice()}>
                {stopping ? "正在停止…" : "停止整机模拟"}
              </Button>
            ) : (
              <Button variant="primary" onClick={start}>
                开始整机模拟
              </Button>
            )}
            <span className="ml-auto flex items-center gap-1.5 text-[11px]">
              <span className={`h-2 w-2 rounded-full ${status?.phase === "online" ? "bg-green-500" : status?.phase === "connecting" || status?.phase === "waiting" ? "animate-pulse bg-amber-500" : "bg-line"}`} />
              <span data-device-phase>{status ? (PHASE_TEXT[status.phase] ?? status.phase) : "未运行"}</span>
              {status?.error && status.phase !== "online" && <span className="text-danger" data-device-err>{status.error}</span>}
            </span>
          </div>
        </Card>

        <Card title="上报状态" right={<span className="font-mono text-[11px] text-muted" data-device-frames>{status?.frames ?? 0} 帧</span>}>
          <div className="grid grid-cols-2 gap-x-6 gap-y-1 text-[12px]">
            <div>
              <span className="text-muted">设备：</span>
              <span className="font-mono" data-device-mac>
                {status?.mac || (macOk ? mac.toUpperCase() : "—")}
              </span>
            </div>
            <div>
              <span className="text-muted">Broker：</span>
              <span className="font-mono">{status?.broker || `${device.host}:${device.port}`}</span>
            </div>
            <div>
              <span className="text-muted">订阅：</span>
              <span className="font-mono" data-device-sub>
                {status?.subscribe || subTopic}
              </span>
            </div>
            <div>
              <span className="text-muted">连上时间：</span>
              <span className="font-mono">{status?.connectedAt ?? "—"}</span>
            </div>
          </div>
          <div className="mt-2 rounded border border-line bg-bg px-2.5 py-1.5 text-[12px]" data-device-last>
            {status?.last ? (
              <>
                <span className="text-muted">最近一帧：</span>
                <span className="font-mono">
                  {status.last.kind === "realtime" ? "实时帧" : status.last.kind === "minute" ? "分钟帧" : "报警帧"} {status.last.bytes}B · {status.last.at} · 呼吸={status.last.rate} 在床={status.last.stateInBed} 体动={status.last.bodyMovement} 报警={status.last.mergedAlarm}
                </span>
              </>
            ) : (
              <span className="text-muted">还没发过数据帧</span>
            )}
          </div>
          <div className="mt-2 text-[12px]">
            <span className="text-muted">云端下发的参数：</span>
            {status?.params.length ? (
              <span className="font-mono" data-device-params>
                {status.params.map((p) => `${p.name} = ${p.value}`).join("；")}
              </span>
            ) : (
              <span className="text-muted">还没有</span>
            )}
          </div>
        </Card>
      </div>

      <Card title="云端调试（模拟 broker 往设备的订阅 Topic 下发）">
        <div className="mb-2 flex flex-wrap items-center gap-2">
          <Button onClick={() => setCloudText(QUERY_25)}>查询设备信息 (0x25)</Button>
          <Button onClick={() => setCloudText(PASSTHROUGH_60)}>透传指令示例 (0x60)</Button>
          <Button onClick={() => setCloudText(PARAM_FC16)}>参数下发示例 (FC 16 06)</Button>
        </div>
        <div className="flex items-start gap-2">
          <textarea className="min-h-14 w-full rounded border border-line bg-bg px-2 py-1 font-mono text-[12px] outline-none focus:border-accent" aria-label="下发给设备的报文" value={cloudText} onChange={(e) => setCloudText(e.target.value)} />
          <Button variant="primary" disabled={!online} title={online ? undefined : "整机模拟连上 MQTT 之后才能发"} onClick={() => void publish(cloudText)}>
            发送到设备
          </Button>
        </div>
        {sendError && (
          <div className="mt-1 text-[12px] text-danger" role="alert" data-device-send-error>
            {sendError}
          </div>
        )}
      </Card>

      <div className="flex h-64 min-h-0 shrink-0 flex-col">
        <LogPanel lines={logs} onClear={clearDeviceLogs} label="整机模拟" />
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- A 板参数面板（整机模拟和并发压测共用）

function SensorCard({ sensor, onChange }: { sensor: StressSensor; onChange: (patch: Partial<StressSensor>) => void }) {
  return (
    <Card title="A 板模拟参数（HC32F4A0 传感器采集板）—— 整机模拟和并发压测共用">
      <div className="grid grid-cols-2 gap-x-6 md:grid-cols-3 2xl:grid-cols-4">
        {SENSOR_NUM.map((f) => (
          <label key={f.key} className="mb-1.5 flex items-center gap-2 text-[12px]">
            <span className="w-48 shrink-0 truncate text-muted" title={f.label}>
              {f.label}
            </span>
            <TextInput type="number" min={0} max={255} className="!w-20 font-mono" value={String(sensor[f.key])} onChange={(e) => onChange({ [f.key]: byte255(e.target.value) } as Partial<StressSensor>)} />
          </label>
        ))}
        <label className="mb-1.5 flex items-center gap-2 text-[12px]">
          <span className="w-48 shrink-0 truncate text-muted">床型 bed_type</span>
          <Select<"66" | "67"> value={String(sensor.bedType) === "67" ? "67" : "66"} onChange={(v) => onChange({ bedType: Number(v) })} options={[{ value: "66", label: "66 (1024矩阵)" }, { value: "67", label: "67 (160矩阵)" }]} />
        </label>
        <label className="mb-1.5 flex items-center gap-2 text-[12px]">
          <span className="w-48 shrink-0 truncate text-muted">压力矩阵图案</span>
          <Select<StressPattern> value={sensor.pattern} onChange={(v) => onChange({ pattern: v })} options={[{ value: "supine", label: "平躺" }, { value: "side", label: "侧躺" }, { value: "empty", label: "空床（全 0）" }]} />
        </label>
        <div className="mb-1.5 flex items-center gap-2 text-[12px]">
          <span className="w-48 shrink-0 truncate text-muted" title="分钟帧最后 3 字节：主 / 次 / 修订">
            MCU 版本（主 / 次 / 修订）
          </span>
          <div className="flex gap-1">
            {[0, 1, 2].map((i) => (
              <TextInput
                key={i}
                type="number"
                min={0}
                max={255}
                className="!w-14 font-mono"
                aria-label={`MCU 版本第 ${i + 1} 位`}
                value={String(sensor.version[i] ?? 0)}
                onChange={(e) => {
                  const v: [number, number, number] = [...sensor.version] as [number, number, number];
                  v[i] = byte255(e.target.value);
                  onChange({ version: v });
                }}
              />
            ))}
          </div>
        </div>
      </div>
      <p className="text-[11px] leading-snug text-muted">
        合并报警填 10（离床）或 14（坐床边）时马上发报警帧；体动标志从 1 改成 0（大体动结束）也发一帧。帧里的字段位置照 A 板源码 app_protocol.c。整机模拟运行中改这里，下一帧起生效；并发压测用的是点「开始并发测试」那一刻的参数。
      </p>
    </Card>
  );
}

// ---------------------------------------------------------------- 外壳

type Step = "device" | "load";

export function StressWorkspace({ sidebarWidth, switcher }: { sidebarWidth: number; switcher: React.ReactNode }) {
  const [init] = useState(initialSettings);
  const [step, setStepState] = useState<Step>(() => {
    try {
      return localStorage.getItem(PAGE_KEY) === "load" ? "load" : "device";
    } catch {
      return "device";
    }
  });
  const [device, setDeviceState] = useState<DeviceSettings>(init.device);
  const [loadS, setLoadState] = useState<LoadSettings>(init.load);
  const deviceRunning = useStress((x) => x.deviceRunning);
  const loadRunning = useStress((x) => x.loadRunning);
  const deviceStatus = useStress((x) => x.device);

  const setStep = (p: Step) => {
    setStepState(p);
    try {
      localStorage.setItem(PAGE_KEY, p);
    } catch {
      // 同上
    }
  };
  const setDevice = (d: DeviceSettings) => {
    setDeviceState(d);
    store(DEVICE_KEY, d);
  };
  const setLoadAll = (l: LoadSettings) => {
    setLoadState(l);
    store(LOAD_KEY, l);
  };
  const setLoad = (patch: Partial<LoadSettings>) => setLoadAll({ ...loadS, ...patch });
  // Broker 两边共用一份（原工具两页各填一套）：改一处，两份配置一起变
  const setBroker = (b: StressBroker) => {
    const bb = { host: b.host, port: b.port, username: b.username, password: b.password };
    setDevice({ ...device, ...bb });
    setLoadAll({ ...loadS, ...bb });
  };
  const setSensor = (patch: Partial<StressSensor>) => {
    const next = { ...device.sensor, ...patch };
    setDevice({ ...device, sensor: next });
    useStress.getState().pushSensor(next);
  };
  const locked = deviceRunning || loadRunning;
  const deviceText = deviceRunning ? (deviceStatus ? (PHASE_TEXT[deviceStatus.phase] ?? deviceStatus.phase) : "运行中") : "未运行";
  const loadText = loadRunning ? "运行中" : "未运行";
  const stepBtn = (p: Step, no: string, label: string, hint: string, state: string) => (
    <button
      role="tab"
      aria-selected={step === p}
      data-stress-step={p}
      className={`flex items-center gap-2 border-b-2 px-2 py-1.5 text-left ${step === p ? "border-accent text-fg" : "border-transparent text-muted hover:text-fg"}`}
      onClick={() => setStep(p)}
    >
      <span className={`flex h-5 w-5 shrink-0 items-center justify-center rounded-full text-[11px] font-medium ${step === p ? "bg-accent text-white" : "border border-line bg-bg"}`}>{no}</span>
      <span className="min-w-0">
        <span className="block text-[12px] font-medium">
          {label}
          <span className="ml-1.5 font-normal text-muted" data-step-state={p}>
            {state}
          </span>
        </span>
        <span className="block text-[11px] leading-snug text-muted">{hint}</span>
      </span>
    </button>
  );

  return (
    <div className="flex h-full bg-bg text-[12px]" data-stress-workspace>
      <aside className="flex shrink-0 flex-col border-r border-line bg-panel" style={{ width: sidebarWidth }}>
        {switcher}
        <nav className="flex flex-col gap-0.5 p-1.5" aria-label="压测">
          <button className="flex w-full items-start gap-2 rounded bg-accent/10 px-2 py-2 text-left text-fg" aria-current="page" data-stress-nav="merged">
            <span className="mt-px shrink-0">
              <Activity size={15} />
            </span>
            <span className="min-w-0">
              <span className="block text-[12px] font-medium">整机模拟压测</span>
              <span className="block text-[11px] leading-snug text-muted">A 板参数 + B 板 MQTT → 用模拟数据并发压测</span>
            </span>
          </button>
        </nav>
        <div className="mt-auto p-2 text-[11px] leading-snug text-muted">
          <FlaskConical size={12} className="mr-1 inline" />
          照 DeskBoxSim 重做：帧格式对照 A 板源码，MQTT 3.1.1 走明文 TCP（1883）。切到别的工作区测试照常跑。
        </div>
      </aside>
      <div className="flex min-w-0 flex-1 flex-col">
        <div role="tablist" aria-label="压测步骤" className="flex shrink-0 items-stretch gap-1 border-b border-line bg-panel px-2">
          {stepBtn("device", "1", "整机模拟", "A 板参数 + B 板 MQTT，先连 1 台验证", deviceText)}
          <span className="self-center text-muted" aria-hidden>→</span>
          {stepBtn("load", "2", "并发压测", "用同一套 A 板参数，N 台假设备压 broker", loadText)}
          <span className="ml-auto self-center pr-1 text-[11px] text-muted">Broker 和 A 板参数两步共用</span>
        </div>
        <div className="flex min-h-0 flex-1 flex-col overflow-auto p-3">
          <div className="flex flex-col gap-2">
            <Card title="MQTT Broker（整机模拟和并发压测共用）">
              <BrokerFields value={device} onChange={setBroker} disabled={locked} />
            </Card>
            <SensorCard sensor={device.sensor} onChange={setSensor} />
            <div className={`flex-col gap-2 ${step === "device" ? "flex" : "hidden"}`} data-stress-page="device">
              <DevicePage device={device} onDevice={setDevice} />
            </div>
            <div className={`flex-col gap-2 ${step === "load" ? "flex" : "hidden"}`} data-stress-page="load">
              <LoadPage settings={loadS} onChange={setLoad} sensor={device.sensor} />
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
