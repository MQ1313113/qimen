// MQ 调试：类似 MQTTX 的 MQ 客户端界面，支持 MQTT（含 EMQX）、RabbitMQ（AMQP 0-9-1）、RocketMQ。
// 左边是保存的连接（localStorage），中间上面是连接设置，下面左边订阅 / 发布、右边消息流。
// 协议在后端（src-tauri/src/mq/）：mq/mod.rs 是 MQTT（3.1.1 / 5.0，QoS 0 / 1 / 2、Retain、TLS），
// amqp.rs 是 RabbitMQ，rocket.rs 是 RocketMQ。表单和订阅 / 发布区按连接类型换字段。
// 切到别的工作区时这个页面会卸载，连接跟着断开（后端的会话随事件通道一起结束）。
import { Channel } from "@tauri-apps/api/core";
import { Copy, Eraser, Pause, Play, Plus, Send, Trash2, Wifi, WifiOff, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { Button, Checkbox, ConfirmDialog, Select, TextInput } from "../../components/ui";
import { copyText } from "../../lib/clipboard";
import { errorMessage, mqApi, type MqConfig, type MqEvent, type MqInfo, type MqKind, type MqMessage, type MqPayloadFormat } from "../../lib/ipc";

export interface MqSub {
  topic: string;
  qos: number;
  /** 只给 RocketMQ：按标签过滤（"*" 或留空 = 全部，多个用 || 隔开） */
  tag?: string;
}
export interface MqProfile extends MqConfig {
  id: string;
  name: string;
  /** 订阅清单：连着的时候直接订阅；没连着时等连上自动订阅 */
  subscriptions: MqSub[];
}

const KEY_PROFILES = "qimen.mq.profiles";
const KEY_SELECTED = "qimen.mq.selected";
const KEY_PUBLISH = "qimen.mq.publish";

/** 消息流最多留多少条（多了丢最旧的） */
const MAX_MESSAGES = 1000;
/** 暂停显示时最多暂存多少条 */
const MAX_HELD = 5000;
/** 一条消息的正文最多显示 / 复制多少字符（大的有效载荷只显示开头） */
const TEXT_LIMIT = 64 * 1024;

const QOS_OPTS = [
  { value: "0", label: "QoS 0" },
  { value: "1", label: "QoS 1" },
  { value: "2", label: "QoS 2" },
] as const;
const FORMAT_OPTS: readonly { value: MqPayloadFormat; label: string }[] = [
  { value: "json", label: "JSON" },
  { value: "text", label: "纯文本" },
  { value: "hex", label: "HEX" },
  { value: "base64", label: "Base64" },
];
const VERSION_OPTS = [
  { value: "4", label: "MQTT 3.1.1" },
  { value: "5", label: "MQTT 5.0" },
] as const;
const KIND_OPTS: readonly { value: MqKind; label: string }[] = [
  { value: "mqtt", label: "MQTT" },
  { value: "emqx", label: "EMQX" },
  { value: "rabbitmq", label: "RabbitMQ" },
  { value: "rocketmq", label: "RocketMQ" },
];

const isMqttKind = (k: MqKind) => k === "mqtt" || k === "emqx";
/** 各类型的默认端口（按开没开 TLS） */
function defaultPort(kind: MqKind, tls: boolean): number {
  if (kind === "rabbitmq") return tls ? 5671 : 5672;
  if (kind === "rocketmq") return 9876;
  return tls ? 8883 : 1883;
}
/** 地址栏里显示的协议前缀 */
function schemeOf(kind: MqKind, tls: boolean): string {
  if (kind === "rabbitmq") return tls ? "amqps" : "amqp";
  if (kind === "rocketmq") return "rocketmq";
  return tls ? "mqtts" : "mqtt";
}

const PALETTE = ["#2563eb", "#16a34a", "#d97706", "#9333ea", "#0891b2", "#dc2626", "#db2777", "#65a30d"];

interface PublishDraft {
  topic: string;
  qos: number;
  retain: boolean;
  format: MqPayloadFormat;
  payload: string;
  /** RabbitMQ 的交换机（留空 = 默认交换机，按路由键 = 队列名路由） */
  exchange: string;
  /** RocketMQ 的消息标签 */
  tag: string;
  /** RocketMQ 的业务键（KEYS） */
  key: string;
}
const PUBLISH_DEFAULT: PublishDraft = { topic: "", qos: 0, retain: false, format: "json", payload: '{\n  "msg": "hello"\n}', exchange: "", tag: "", key: "" };

const newId = () => `mq-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;

export function defaultProfile(name = "新连接", kind: MqKind = "mqtt"): MqProfile {
  return {
    id: newId(),
    name,
    kind,
    host: "localhost",
    port: defaultPort(kind, false),
    clientId: "",
    username: kind === "rabbitmq" ? "guest" : "",
    password: kind === "rabbitmq" ? "guest" : "",
    keepAlive: 60,
    cleanSession: true,
    version: 4,
    tls: false,
    tlsVerify: true,
    tlsCaPath: "",
    vhost: kind === "rabbitmq" ? "/" : "",
    group: kind === "rocketmq" ? "qimen-debug" : "",
    subscriptions: [],
  };
}

function fixProfile(raw: unknown): MqProfile {
  const base = defaultProfile();
  if (!raw || typeof raw !== "object") return base;
  const r = raw as Record<string, unknown>;
  const kind: MqKind = r.kind === "emqx" || r.kind === "rabbitmq" || r.kind === "rocketmq" ? r.kind : "mqtt";
  const subs = Array.isArray(r.subscriptions)
    ? r.subscriptions
        .filter((s): s is MqSub => !!s && typeof s === "object" && typeof (s as MqSub).topic === "string")
        .map((s) => ({ topic: s.topic, qos: Number(s.qos) || 0, ...(typeof s.tag === "string" && s.tag ? { tag: s.tag } : {}) }))
    : [];
  return {
    ...base,
    ...(typeof r.id === "string" && r.id ? { id: r.id } : {}),
    name: typeof r.name === "string" ? r.name : base.name,
    kind,
    host: typeof r.host === "string" ? r.host : base.host,
    port: typeof r.port === "number" && r.port > 0 ? r.port : defaultPort(kind, r.tls === true),
    clientId: typeof r.clientId === "string" ? r.clientId : "",
    username: typeof r.username === "string" ? r.username : "",
    password: typeof r.password === "string" ? r.password : "",
    keepAlive: typeof r.keepAlive === "number" ? r.keepAlive : 60,
    cleanSession: typeof r.cleanSession === "boolean" ? r.cleanSession : true,
    version: r.version === 5 ? 5 : 4,
    tls: r.tls === true,
    tlsVerify: typeof r.tlsVerify === "boolean" ? r.tlsVerify : true,
    tlsCaPath: typeof r.tlsCaPath === "string" ? r.tlsCaPath : "",
    vhost: typeof r.vhost === "string" ? r.vhost : kind === "rabbitmq" ? "/" : "",
    group: typeof r.group === "string" ? r.group : kind === "rocketmq" ? "qimen-debug" : "",
    subscriptions: subs,
  };
}

function loadProfiles(): MqProfile[] {
  try {
    const raw = localStorage.getItem(KEY_PROFILES);
    const list = raw ? (JSON.parse(raw) as unknown) : null;
    if (Array.isArray(list)) {
      const fixed = list.map(fixProfile);
      if (fixed.length) return fixed;
    }
  } catch {
    // 读不出来就用一个默认的
  }
  return [defaultProfile("本地 MQTT")];
}

function saveProfiles(list: MqProfile[]) {
  try {
    localStorage.setItem(KEY_PROFILES, JSON.stringify(list));
  } catch {
    // 存不下不要紧，只是下次记不住
  }
}

function loadPublish(): PublishDraft {
  try {
    const raw = localStorage.getItem(KEY_PUBLISH);
    if (raw) {
      const p = JSON.parse(raw) as Partial<PublishDraft>;
      const format: MqPayloadFormat = p.format === "text" || p.format === "hex" || p.format === "base64" || p.format === "json" ? p.format : "json";
      return {
        topic: typeof p.topic === "string" ? p.topic : "",
        qos: typeof p.qos === "number" && p.qos >= 0 && p.qos <= 2 ? p.qos : 0,
        retain: p.retain === true,
        format,
        payload: typeof p.payload === "string" ? p.payload : PUBLISH_DEFAULT.payload,
        exchange: typeof p.exchange === "string" ? p.exchange : "",
        tag: typeof p.tag === "string" ? p.tag : "",
        key: typeof p.key === "string" ? p.key : "",
      };
    }
  } catch {
    // 同上
  }
  return PUBLISH_DEFAULT;
}

/** 把忘在服务器地址里的 `mqtt://host:1883`、`amqp://…`、`rocketmq://…` 拆开 */
function parseServer(input: string): { host: string; port?: number; tls: boolean; kind?: MqKind } | null {
  const m = /^(mqtt|mqtts|tcp|ssl|tls|amqp|amqps|rabbitmq|rocketmq):\/\/([^/\s]+)\/?$/i.exec(input.trim());
  if (!m) return null;
  const scheme = m[1].toLowerCase();
  const rest = m[2];
  const pm = /^(.*):(\d+)$/.exec(rest);
  const host = pm ? pm[1] : rest;
  const port = pm ? Number(pm[2]) : undefined;
  const tls = scheme !== "mqtt" && scheme !== "tcp" && scheme !== "amqp" && scheme !== "rocketmq";
  const kind: MqKind = scheme === "amqp" || scheme === "amqps" ? "rabbitmq" : scheme === "rocketmq" ? "rocketmq" : "mqtt";
  return { host, port: port && port > 0 && port <= 65535 ? port : undefined, tls, kind };
}

/** MQTT 主题过滤匹配（+ 一层，# 后面全部） */
function topicMatches(filter: string, topic: string): boolean {
  const f = filter.split("/");
  const t = topic.split("/");
  for (let i = 0; i < f.length; i++) {
    if (f[i] === "#") return true;
    if (i >= t.length) return false;
    if (f[i] !== "+" && f[i] !== t[i]) return false;
  }
  return f.length === t.length;
}

/** 这条消息算不算这个订阅的：MQTT 按主题通配符；RabbitMQ 按队列名（投递的 routing key 或 detail 里的队列）；RocketMQ 按主题 */
function subMatches(kind: MqKind, sub: MqSub, m: MqMessage): boolean {
  if (isMqttKind(kind)) return topicMatches(sub.topic, m.topic);
  if (kind === "rabbitmq") return m.topic === sub.topic || (m.detail ?? "").startsWith(`队列 ${sub.topic} · `);
  return m.topic === sub.topic;
}

function topicColor(kind: MqKind, topic: string, subs: MqSub[], detail?: string): string {
  const i = subs.findIndex((s) => subMatches(kind, s, { direction: "in", topic, payloadHex: "", text: null, bytes: 0, qos: 0, retain: false, dup: false, packetId: null, ts: 0, detail }));
  if (i >= 0) return PALETTE[i % PALETTE.length];
  let h = 0;
  for (let k = 0; k < topic.length; k++) h = (h * 31 + topic.charCodeAt(k)) >>> 0;
  return PALETTE[h % PALETTE.length];
}

/** 订阅被拒时服务器给的原因（和后端 proto::suback_text 同一套） */
function subackError(code: number): string {
  switch (code) {
    case 0x80:
      return "服务器没有给出原因";
    case 0x83:
      return "服务器内部实现有问题";
    case 0x87:
      return "没有权限订阅这个主题";
    case 0x8f:
      return "主题过滤写法不对";
    case 0x91:
      return "报文编号不对";
    case 0x97:
      return "超出配额";
    case 0x9e:
      return "服务器不支持这种通配符";
    case 0xa1:
      return "服务器不支持订阅";
    case 0xa2:
      return "服务器不支持这个订阅选项";
    default:
      return `结果码 0x${code.toString(16).toUpperCase().padStart(2, "0")}`;
  }
}

function fmtTime(ts: number): string {
  const d = new Date(ts);
  const p = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`;
}

function spacedHex(hex: string): string {
  return hex.replace(/(..)/g, "$1 ").trim();
}

function prettyJson(text: string): string | null {
  const t = text.trim();
  if (!(t.startsWith("{") || t.startsWith("["))) return null;
  try {
    return JSON.stringify(JSON.parse(t), null, 2);
  } catch {
    return null;
  }
}

/** 消息正文显示成什么（HEX 视图 / 不是文本 / 超长截断 / 格式化 JSON） */
function shownPayload(m: MqMessage, hexView: boolean, pretty: boolean): string {
  if (hexView || m.text === null) {
    let s = spacedHex(m.payloadHex);
    if (s.length > TEXT_LIMIT * 3) s = `${s.slice(0, TEXT_LIMIT * 3)}\n…（共 ${m.bytes} 字节，只显示了开头）`;
    return m.text === null && !hexView ? `（不是 UTF-8 文本，按十六进制显示）\n${s}` : s;
  }
  let s = m.text;
  if (pretty) {
    const p = prettyJson(s);
    if (p !== null) s = p;
  }
  if (s.length > TEXT_LIMIT) s = `${s.slice(0, TEXT_LIMIT)}\n…（共 ${m.bytes} 字节，只显示了开头）`;
  return s;
}

function fullPayload(m: MqMessage, hexView: boolean): string {
  if (hexView || m.text === null) return m.payloadHex;
  return m.text;
}

interface ShownMsg extends MqMessage {
  seq: number;
}

type Status = "disconnected" | "connecting" | "connected";
type SubRuntime = "wait" | "ok" | "error";

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="flex items-center gap-1.5 text-[12px]">
      <span className="w-[62px] shrink-0 text-right text-muted">{label}</span>
      <span className="flex min-w-0 flex-1">{children}</span>
    </label>
  );
}

export function MqWorkspace({ sidebarWidth, switcher }: { sidebarWidth: number; switcher: React.ReactNode }) {
  const [profiles, setProfiles] = useState<MqProfile[]>(loadProfiles);
  const [selectedId, setSelectedId] = useState<string>(() => {
    try {
      return localStorage.getItem(KEY_SELECTED) ?? "";
    } catch {
      return "";
    }
  });
  const profile = profiles.find((p) => p.id === selectedId) ?? profiles[0];

  const [status, setStatus] = useState<Status>("disconnected");
  const [info, setInfo] = useState<MqInfo | null>(null);
  const [connError, setConnError] = useState<string | null>(null);
  const [closeReason, setCloseReason] = useState<string | null>(null);
  const [showForm, setShowForm] = useState(true);
  const sessionRef = useRef<string | null>(null);

  const [notice, setNotice] = useState<string | null>(null);
  const [subTopic, setSubTopic] = useState("");
  const [subQos, setSubQos] = useState<"0" | "1" | "2">("0");
  const [subTag, setSubTag] = useState("*");
  const [subError, setSubError] = useState<string | null>(null);
  const [subState, setSubState] = useState<Record<string, SubRuntime>>({});

  const [pub, setPubState] = useState<PublishDraft>(loadPublish);
  const [publishing, setPublishing] = useState(false);
  const [pubError, setPubError] = useState<string | null>(null);

  const [messages, setMessages] = useState<ShownMsg[]>([]);
  const pendingRef = useRef<ShownMsg[]>([]);
  const seqRef = useRef(0);
  const [paused, setPaused] = useState(false);
  const pausedRef = useRef(false);
  const [held, setHeld] = useState(0);
  const [search, setSearch] = useState("");
  const [hexView, setHexView] = useState(false);
  const [pretty, setPretty] = useState(true);
  const [autoScroll, setAutoScroll] = useState(true);
  const listRef = useRef<HTMLDivElement | null>(null);

  const [deletingId, setDeletingId] = useState<string | null>(null);

  useEffect(() => {
    pausedRef.current = paused;
  }, [paused]);

  // 消息先攒在 ref 里，每 100ms 刷一次屏（来的快时不会一条一条重画）
  useEffect(() => {
    const t = window.setInterval(() => {
      const pend = pendingRef.current;
      if (pausedRef.current) {
        if (pend.length > 0) setHeld(pend.length);
        return;
      }
      if (pend.length === 0) {
        setHeld(0);
        return;
      }
      const batch = pend.splice(0);
      setHeld(0);
      setMessages((prev) => [...prev, ...batch].slice(-MAX_MESSAGES));
    }, 100);
    return () => window.clearInterval(t);
  }, []);

  // 卸载（切到别的工作区）：断开连接
  useEffect(
    () => () => {
      const sid = sessionRef.current;
      sessionRef.current = null;
      if (sid) void mqApi.disconnect(sid).catch(() => {});
    },
    [],
  );

  const setProfilesAndSave = (next: MqProfile[]) => {
    saveProfiles(next);
    setProfiles(next);
  };

  const selectProfile = (id: string) => {
    if (id === profile?.id) return;
    if (status !== "disconnected") void disconnect();
    setSelectedId(id);
    try {
      localStorage.setItem(KEY_SELECTED, id);
    } catch {
      // 同上
    }
    setConnError(null);
    setCloseReason(null);
    setNotice(null);
    setSubError(null);
    setSubState({});
  };

  const updateProfile = (patch: Partial<MqProfile>) => {
    if (!profile) return;
    setProfilesAndSave(profiles.map((p) => (p.id === profile.id ? { ...p, ...patch } : p)));
  };

  const setPub = (patch: Partial<PublishDraft>) => {
    const next = { ...pub, ...patch };
    setPubState(next);
    try {
      localStorage.setItem(KEY_PUBLISH, JSON.stringify(next));
    } catch {
      // 同上
    }
  };

  const onHostChange = (v: string) => {
    if (!profile) return;
    const parsed = parseServer(v);
    if (!parsed) {
      updateProfile({ host: v });
      return;
    }
    // 地址里带了协议前缀：mqtt:// 留在 MQTT 族（mqtt / emqx 不变），amqp:// 换 RabbitMQ，rocketmq:// 换 RocketMQ
    const kind: MqKind = parsed.kind === "mqtt" ? (isMqttKind(profile.kind) ? profile.kind : "mqtt") : (parsed.kind ?? profile.kind);
    const tls = kind === "rocketmq" ? false : parsed.tls;
    const port = parsed.port ?? defaultPort(kind, tls);
    updateProfile({
      host: parsed.host,
      port,
      tls,
      kind,
      ...(kind === "rabbitmq" && !profile.vhost ? { vhost: "/" } : {}),
      ...(kind === "rocketmq" && !profile.group ? { group: "qimen-debug" } : {}),
    });
  };

  const onTlsChange = (tls: boolean) => {
    if (!profile) return;
    // 端口还是默认的就跟着换（MQTT 1883 <-> 8883，RabbitMQ 5672 <-> 5671）
    const oldDef = defaultPort(profile.kind, profile.tls);
    const port = profile.port === oldDef ? defaultPort(profile.kind, tls) : profile.port;
    updateProfile({ tls, port });
  };

  const changeKind = (kind: MqKind) => {
    if (!profile || profile.kind === kind) return;
    const oldDef = defaultPort(profile.kind, profile.tls);
    const tls = kind === "rocketmq" ? false : profile.tls;
    const port = profile.port === oldDef ? defaultPort(kind, tls) : profile.port;
    const patch: Partial<MqProfile> = { kind, tls, port };
    if (kind === "rabbitmq") {
      if (!profile.username && !profile.password) {
        patch.username = "guest";
        patch.password = "guest";
      }
      if (!profile.vhost) patch.vhost = "/";
    }
    if (kind === "rocketmq" && !profile.group) patch.group = "qimen-debug";
    updateProfile(patch);
  };

  const subscribeOne = async (topic: string, qos: number, tag?: string) => {
    const sid = sessionRef.current;
    if (!sid) return;
    setSubState((s) => ({ ...s, [topic]: "wait" }));
    try {
      const codes = await mqApi.subscribe(sid, topic, qos, tag);
      const code = codes[0] ?? 0;
      if (code >= 0x80) {
        setSubState((s) => ({ ...s, [topic]: "error" }));
        setSubError(`${topic}：服务器拒绝订阅（${subackError(code)}）`);
      } else {
        setSubState((s) => ({ ...s, [topic]: "ok" }));
      }
    } catch (e) {
      setSubState((s) => ({ ...s, [topic]: "error" }));
      setSubError(`${topic}：${errorMessage(e)}`);
    }
  };

  const connect = async () => {
    if (!profile || status !== "disconnected") return;
    setStatus("connecting");
    setConnError(null);
    setCloseReason(null);
    setNotice(null);
    setSubError(null);
    const subs = profile.subscriptions;
    const cfg: MqConfig = {
      kind: profile.kind,
      host: profile.host,
      port: profile.port,
      clientId: profile.clientId,
      username: profile.username,
      password: profile.password,
      keepAlive: profile.keepAlive,
      cleanSession: profile.cleanSession,
      version: profile.version,
      tls: profile.tls,
      tlsVerify: profile.tlsVerify,
      tlsCaPath: profile.tlsCaPath,
      vhost: profile.vhost,
      group: profile.group,
    };
    const ch = new Channel<MqEvent>();
    ch.onmessage = (ev) => {
      if (ev.kind === "message") {
        pendingRef.current.push({ ...ev.message, seq: ++seqRef.current });
        if (pendingRef.current.length > MAX_HELD) pendingRef.current.splice(0, pendingRef.current.length - MAX_HELD);
      } else if (ev.kind === "notice") {
        setNotice(ev.reason || "服务器发来一条提醒");
      } else if (ev.kind === "closed") {
        sessionRef.current = null;
        setStatus("disconnected");
        setInfo(null);
        setSubState({});
        setCloseReason(ev.reason || "连接已断开");
      }
    };
    const sid = `mq-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
    try {
      const got = await mqApi.connect(sid, cfg, ch);
      sessionRef.current = sid;
      setInfo(got);
      setStatus("connected");
      setShowForm(false);
      for (const s of subs) void subscribeOne(s.topic, s.qos, s.tag);
    } catch (e) {
      setStatus("disconnected");
      setConnError(errorMessage(e));
    }
  };

  const disconnect = async () => {
    const sid = sessionRef.current;
    sessionRef.current = null;
    setStatus("disconnected");
    setInfo(null);
    setNotice(null);
    setSubState({});
    if (sid) {
      try {
        await mqApi.disconnect(sid);
      } catch {
        // 已经断了
      }
    }
  };

  const addSub = () => {
    if (!profile) return;
    const kind = profile.kind;
    const topic = subTopic.trim();
    if (!topic) {
      setSubError(kind === "rabbitmq" ? "先填要订阅的队列名" : "先填要订阅的主题");
      return;
    }
    if (profile.subscriptions.some((s) => s.topic === topic)) {
      setSubError(kind === "rabbitmq" ? "这个队列已经在订阅列表里了" : "这个主题已经在订阅列表里了");
      return;
    }
    setSubError(null);
    const qos = kind === "rabbitmq" ? 0 : Number(subQos);
    const tag = kind === "rocketmq" ? subTag.trim() || "*" : undefined;
    updateProfile({ subscriptions: [...profile.subscriptions, { topic, qos, ...(tag !== undefined ? { tag } : {}) }] });
    setSubTopic("");
    if (status === "connected") void subscribeOne(topic, qos, tag);
  };

  const removeSub = (topic: string) => {
    if (!profile) return;
    updateProfile({ subscriptions: profile.subscriptions.filter((s) => s.topic !== topic) });
    setSubState((s) => {
      const next = { ...s };
      delete next[topic];
      return next;
    });
    const sid = sessionRef.current;
    if (sid) void mqApi.unsubscribe(sid, topic).catch(() => {});
  };

  const publish = async () => {
    const sid = sessionRef.current;
    if (status !== "connected" || !sid) {
      setPubError("先连接到服务器");
      return;
    }
    const kind = profile?.kind ?? "mqtt";
    const topic = pub.topic.trim();
    if (!topic) {
      setPubError(kind === "rabbitmq" ? "路由键不能为空（用默认交换机时，路由键就是队列名）" : "发布主题不能为空");
      return;
    }
    setPublishing(true);
    setPubError(null);
    try {
      await mqApi.publish(sid, topic, pub.payload, pub.format, pub.qos, pub.retain, {
        exchange: kind === "rabbitmq" ? pub.exchange.trim() : undefined,
        tag: kind === "rocketmq" ? pub.tag.trim() : undefined,
        key: kind === "rocketmq" ? pub.key.trim() : undefined,
      });
    } catch (e) {
      setPubError(errorMessage(e));
    } finally {
      setPublishing(false);
    }
  };

  const clearMessages = () => {
    pendingRef.current = [];
    setHeld(0);
    setMessages([]);
  };

  const addProfile = () => {
    const p = defaultProfile(`新连接 ${profiles.length + 1}`);
    setProfilesAndSave([...profiles, p]);
    selectProfile(p.id);
    setShowForm(true);
  };

  const deleteProfile = async () => {
    const id = deletingId;
    if (!id) return;
    if (id === profile?.id && status !== "disconnected") await disconnect();
    const rest = profiles.filter((p) => p.id !== id);
    const next = rest.length ? rest : [defaultProfile("本地 MQTT")];
    setProfilesAndSave(next);
    if (id === profile?.id) {
      setSelectedId(next[0].id);
      try {
        localStorage.setItem(KEY_SELECTED, next[0].id);
      } catch {
        // 同上
      }
    }
  };

  const kind: MqKind = profile?.kind ?? "mqtt";
  const mqttKind = isMqttKind(kind);

  const subCounts = useMemo(() => {
    const c: Record<string, number> = {};
    const subs = profile?.subscriptions ?? [];
    for (const s of subs) c[s.topic] = 0;
    for (const m of messages) {
      if (m.direction !== "in") continue;
      for (const s of subs) if (subMatches(kind, s, m)) c[s.topic] = (c[s.topic] ?? 0) + 1;
    }
    return c;
  }, [messages, profile?.subscriptions, kind]);

  const shown = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return messages;
    return messages.filter((m) => {
      const body = hexView ? spacedHex(m.payloadHex) : (m.text ?? m.payloadHex);
      return m.topic.toLowerCase().includes(q) || body.toLowerCase().includes(q);
    });
  }, [messages, search, hexView]);

  useEffect(() => {
    const el = listRef.current;
    if (el && autoScroll) el.scrollTop = el.scrollHeight;
  }, [shown.length, autoScroll]);

  const locked = status !== "disconnected";
  const deleting = profiles.find((p) => p.id === deletingId);
  const statusText = status === "connected" ? "已连接" : status === "connecting" ? "连接中…" : "未连接";

  return (
    <div className="flex h-full bg-bg text-[12px]" data-mq-workspace>
      <aside className="flex shrink-0 flex-col border-r border-line bg-panel" style={{ width: sidebarWidth }}>
        {switcher}
        <div className="flex items-center justify-between px-2 py-1.5">
          <span className="text-[12px] font-medium">MQ 调试</span>
          <Button onClick={addProfile} title="新建一个 MQ 连接配置" data-mq-new>
            <Plus size={12} />
            新建连接
          </Button>
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-1.5" data-mq-profiles>
          {profiles.map((p) => (
            <div key={p.id} className={`group flex items-center gap-1 rounded px-2 py-1.5 ${p.id === profile?.id ? "bg-accent/10" : "hover:bg-hover"}`} data-mq-profile={p.name}>
              <button className="min-w-0 flex-1 text-left" onClick={() => selectProfile(p.id)}>
                <span className="block truncate text-[12px] font-medium">{p.name || "（没填名字）"}</span>
                <span className="block truncate text-[11px] text-muted">
                  {schemeOf(p.kind, p.tls)}://{p.host || "（没填地址）"}:{p.port}
                </span>
              </button>
              <button title="删除这个连接" aria-label="删除这个连接" className="rounded p-1 text-muted opacity-0 group-hover:opacity-100 hover:text-danger group-focus-within:opacity-100" onClick={() => setDeletingId(p.id)}>
                <Trash2 size={12} />
              </button>
            </div>
          ))}
        </div>
        <div className="border-t border-line p-2 text-[11px] leading-snug text-muted">MQTT / EMQX（3.1.1 / 5.0）· RabbitMQ（AMQP 0-9-1）· RocketMQ。切到别的工作区时连接会断开。</div>
      </aside>

      <main className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="flex flex-wrap items-center gap-2 border-b border-line bg-panel px-3 py-2">
          <span
            className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] ${status === "connected" ? "bg-accent/15 text-accent" : status === "connecting" ? "bg-env-test/15 text-env-test" : "bg-hover text-muted"}`}
            data-mq-status={status}
          >
            {status === "connected" ? <Wifi size={12} /> : <WifiOff size={12} />}
            {statusText}
          </span>
          <span className="font-medium" data-mq-title>
            {profile?.name || "（没填名字）"}
          </span>
          {profile && (
            <span className="text-muted">
              {profile.host}:{profile.port}
            </span>
          )}
          {status === "connected" && info && (
            <span className="text-muted" data-mq-info>
              {kind === "rabbitmq"
                ? `${info.protocol}${info.server ? ` · ${info.server}` : ""} · 虚拟主机 ${profile?.vhost || "/"}`
                : kind === "rocketmq"
                  ? `${info.protocol} · NameServer ${profile?.host}:${profile?.port} · 消费组 ${profile?.group || "qimen-debug"}`
                  : `MQTT ${info.protocol} · 客户端 ${info.clientId}`}
            </span>
          )}
          <span className="ml-auto flex items-center gap-2">
            <Button onClick={() => setShowForm(!showForm)} data-mq-toggle-form>
              {showForm ? "收起设置" : "连接设置"}
            </Button>
            {status === "connected" ? (
              <Button onClick={() => void disconnect()} data-mq-disconnect>
                断开
              </Button>
            ) : (
              <Button variant="primary" loading={status === "connecting"} onClick={() => void connect()} data-mq-connect>
                连接
              </Button>
            )}
          </span>
        </div>
        {connError && (
          <div className="border-b border-danger/30 bg-danger/10 px-3 py-1.5 text-danger" data-mq-connect-error>
            连接失败：{connError}
          </div>
        )}
        {closeReason && status === "disconnected" && (
          <div className="border-b border-line bg-panel px-3 py-1.5 text-muted" data-mq-closed>
            连接已断开：{closeReason}
          </div>
        )}
        {notice && (
          <div className="flex items-center gap-2 border-b border-env-test/30 bg-env-test/10 px-3 py-1.5" data-mq-notice>
            <span className="min-w-0 flex-1">{notice}</span>
            <button title="关闭提示" aria-label="关闭提示" className="shrink-0 rounded p-1 text-muted hover:text-fg" onClick={() => setNotice(null)}>
              <X size={12} />
            </button>
          </div>
        )}

        {showForm && profile && (
          <div className="grid grid-cols-1 gap-x-3 gap-y-1.5 border-b border-line bg-panel/60 px-3 py-2 sm:grid-cols-2 xl:grid-cols-3" data-mq-form>
            <Row label="名称">
              <TextInput aria-label="名称" value={profile.name} onChange={(e) => updateProfile({ name: e.target.value })} disabled={locked} />
            </Row>
            <Row label="类型">
              <Select value={profile.kind} onChange={changeKind} options={KIND_OPTS} disabled={locked} />
            </Row>
            <Row label="服务器">
              <TextInput
                aria-label="服务器"
                placeholder={`localhost 或 ${schemeOf(profile.kind, false)}://host:${defaultPort(profile.kind, false)}`}
                value={profile.host}
                onChange={(e) => onHostChange(e.target.value)}
                disabled={locked}
                data-mq-host
              />
            </Row>
            <Row label="端口">
              <TextInput
                aria-label="端口"
                inputMode="numeric"
                value={profile.port ? String(profile.port) : ""}
                onChange={(e) => updateProfile({ port: Number(e.target.value.replace(/\D/g, "").slice(0, 5)) || 0 })}
                disabled={locked}
                data-mq-port
              />
            </Row>
            {mqttKind && (
              <>
                <Row label="客户端 ID">
                  <TextInput aria-label="客户端 ID" placeholder="留空自动生成" value={profile.clientId} onChange={(e) => updateProfile({ clientId: e.target.value })} disabled={locked} />
                </Row>
                <Row label="用户名">
                  <TextInput aria-label="用户名" value={profile.username} onChange={(e) => updateProfile({ username: e.target.value })} disabled={locked} />
                </Row>
                <Row label="密码">
                  <TextInput aria-label="密码" type="password" autoComplete="off" value={profile.password} onChange={(e) => updateProfile({ password: e.target.value })} disabled={locked} />
                </Row>
                <Row label="MQTT 版本">
                  <Select value={String(profile.version) as "4" | "5"} onChange={(v) => updateProfile({ version: Number(v) as 4 | 5 })} options={VERSION_OPTS} disabled={locked} />
                </Row>
                <Row label="心跳（秒）">
                  <TextInput
                    aria-label="心跳（秒）"
                    inputMode="numeric"
                    value={String(profile.keepAlive)}
                    onChange={(e) => updateProfile({ keepAlive: Math.min(65535, Number(e.target.value.replace(/\D/g, "").slice(0, 5)) || 0) })}
                    disabled={locked}
                  />
                </Row>
                <div className="flex flex-wrap items-center gap-x-3">
                  <Checkbox checked={profile.cleanSession} onChange={(v) => updateProfile({ cleanSession: v })} label="清除会话" disabled={locked} />
                  <Checkbox checked={profile.tls} onChange={onTlsChange} label="使用 TLS" disabled={locked} />
                  {profile.tls && <Checkbox checked={profile.tlsVerify} onChange={(v) => updateProfile({ tlsVerify: v })} label="校验证书" disabled={locked} />}
                </div>
                {profile.tls && (
                  <Row label="CA 证书">
                    <TextInput aria-label="CA 证书" placeholder="PEM 文件路径（可选）" value={profile.tlsCaPath} onChange={(e) => updateProfile({ tlsCaPath: e.target.value })} disabled={locked} />
                  </Row>
                )}
              </>
            )}
            {profile.kind === "rabbitmq" && (
              <>
                <Row label="用户名">
                  <TextInput aria-label="用户名" value={profile.username} onChange={(e) => updateProfile({ username: e.target.value })} disabled={locked} />
                </Row>
                <Row label="密码">
                  <TextInput aria-label="密码" type="password" autoComplete="off" value={profile.password} onChange={(e) => updateProfile({ password: e.target.value })} disabled={locked} />
                </Row>
                <Row label="虚拟主机">
                  <TextInput aria-label="虚拟主机" placeholder="/" value={profile.vhost} onChange={(e) => updateProfile({ vhost: e.target.value })} disabled={locked} data-mq-vhost />
                </Row>
                <div className="flex flex-wrap items-center gap-x-3">
                  <Checkbox checked={profile.tls} onChange={onTlsChange} label="使用 TLS" disabled={locked} />
                  {profile.tls && <Checkbox checked={profile.tlsVerify} onChange={(v) => updateProfile({ tlsVerify: v })} label="校验证书" disabled={locked} />}
                </div>
                {profile.tls && (
                  <Row label="CA 证书">
                    <TextInput aria-label="CA 证书" placeholder="PEM 文件路径（可选）" value={profile.tlsCaPath} onChange={(e) => updateProfile({ tlsCaPath: e.target.value })} disabled={locked} />
                  </Row>
                )}
              </>
            )}
            {profile.kind === "rocketmq" && (
              <Row label="消费组">
                <TextInput aria-label="消费组" placeholder="qimen-debug" value={profile.group} onChange={(e) => updateProfile({ group: e.target.value })} disabled={locked} data-mq-group />
              </Row>
            )}
          </div>
        )}

        <div className="flex min-h-0 flex-1">
          <section className="flex w-[340px] shrink-0 flex-col border-r border-line">
            <div className="border-b border-line p-2">
              <div className="mb-1.5 text-[12px] font-medium">订阅</div>
              <div className="flex gap-1.5">
                <TextInput
                  aria-label={kind === "rabbitmq" ? "订阅队列" : "订阅主题"}
                  placeholder={kind === "rabbitmq" ? "队列名（不存在会自动建一个临时队列）" : kind === "rocketmq" ? "主题名" : "主题，如 a/+/b 或 a/#"}
                  value={subTopic}
                  onChange={(e) => setSubTopic(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      addSub();
                    }
                  }}
                  data-mq-sub-topic
                />
                {mqttKind && (
                  <label className="w-[74px] shrink-0">
                    <span className="sr-only">订阅 QoS</span>
                    <Select value={subQos} onChange={setSubQos} options={QOS_OPTS} />
                  </label>
                )}
                <Button onClick={addSub} data-mq-sub-add>
                  订阅
                </Button>
              </div>
              {kind === "rocketmq" && (
                <div className="mt-1.5">
                  <TextInput aria-label="订阅标签" placeholder="标签过滤，* = 全部（多个用 || 隔开）" value={subTag} onChange={(e) => setSubTag(e.target.value)} data-mq-sub-tag />
                </div>
              )}
              {subError && (
                <div className="mt-1 text-[11px] text-danger" data-mq-sub-error>
                  {subError}
                </div>
              )}
              <div className="mt-1.5 flex max-h-[150px] flex-col gap-0.5 overflow-auto" data-mq-subs>
                {(!profile || profile.subscriptions.length === 0) && (
                  <div className="text-[11px] text-muted">{kind === "rabbitmq" ? "还没有订阅的队列。连接后会自动订阅列表里的队列。" : "还没有订阅的主题。连接后会自动订阅列表里的主题。"}</div>
                )}
                {profile?.subscriptions.map((s) => {
                  const st = status === "connected" ? (subState[s.topic] ?? "ok") : undefined;
                  return (
                    <div key={s.topic} className="flex items-center gap-1.5 rounded bg-panel px-1.5 py-1" data-mq-sub={s.topic}>
                      <span className="h-2 w-2 shrink-0 rounded-full" style={{ background: topicColor(kind, s.topic, profile.subscriptions) }} />
                      <span className="min-w-0 flex-1 truncate font-mono text-[11px]" title={s.topic}>
                        {s.topic}
                      </span>
                      {kind === "rocketmq" && <span className="shrink-0 text-[11px] text-muted" data-mq-sub-tag-label>标签 {s.tag || "*"}</span>}
                      {mqttKind && <span className="text-[11px] text-muted">Q{s.qos}</span>}
                      <span className="text-[11px] text-muted" data-mq-sub-count>
                        {subCounts[s.topic] ?? 0} 条
                      </span>
                      {st && (
                        <span className={`text-[11px] ${st === "error" ? "text-danger" : st === "wait" ? "text-muted" : "text-accent"}`} data-mq-sub-state={st}>
                          {st === "ok" ? "已订阅" : st === "wait" ? "订阅中…" : "失败"}
                        </span>
                      )}
                      <button title="取消订阅" aria-label="取消订阅" className="rounded p-0.5 text-muted hover:text-danger" onClick={() => removeSub(s.topic)}>
                        <X size={12} />
                      </button>
                    </div>
                  );
                })}
              </div>
            </div>
            <div className="flex min-h-0 flex-1 flex-col p-2">
              <div className="mb-1.5 text-[12px] font-medium">发布</div>
              {kind === "rabbitmq" && (
                <div className="mb-1.5">
                  <TextInput aria-label="交换机" placeholder="交换机（留空 = 默认交换机，按队列名路由）" value={pub.exchange} onChange={(e) => setPub({ exchange: e.target.value })} data-mq-pub-exchange />
                </div>
              )}
              <div className="flex gap-1.5">
                <TextInput
                  aria-label={kind === "rabbitmq" ? "路由键" : "发布主题"}
                  placeholder={kind === "rabbitmq" ? "路由键（默认交换机时 = 队列名）" : "主题"}
                  value={pub.topic}
                  onChange={(e) => setPub({ topic: e.target.value })}
                  data-mq-pub-topic
                />
                {mqttKind && (
                  <label className="w-[74px] shrink-0">
                    <span className="sr-only">发布 QoS</span>
                    <Select value={String(pub.qos) as "0" | "1" | "2"} onChange={(v) => setPub({ qos: Number(v) })} options={QOS_OPTS} />
                  </label>
                )}
              </div>
              {kind === "rocketmq" && (
                <div className="mt-1.5 flex gap-1.5">
                  <TextInput aria-label="消息标签" placeholder="标签（Tag，可空）" value={pub.tag} onChange={(e) => setPub({ tag: e.target.value })} data-mq-pub-tag />
                  <TextInput aria-label="消息键" placeholder="消息键（Key，可空）" value={pub.key} onChange={(e) => setPub({ key: e.target.value })} data-mq-pub-key />
                </div>
              )}
              <div className="mt-1.5 flex items-center gap-2">
                <label className="w-[110px] shrink-0">
                  <span className="sr-only">数据格式</span>
                  <Select value={pub.format} onChange={(v) => setPub({ format: v })} options={FORMAT_OPTS} />
                </label>
                {mqttKind && <Checkbox checked={pub.retain} onChange={(v) => setPub({ retain: v })} label="保留消息（Retain）" />}
              </div>
              <textarea
                aria-label="消息内容"
                data-mq-pub-payload
                className="mt-1.5 min-h-[90px] flex-1 resize-none rounded border border-line bg-bg p-2 font-mono text-[12px] outline-none focus:border-accent"
                placeholder='消息内容，如 {"msg":"hello"}'
                value={pub.payload}
                onChange={(e) => setPub({ payload: e.target.value })}
                onKeyDown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                    e.preventDefault();
                    void publish();
                  }
                }}
              />
              {pubError && (
                <div className="mt-1 text-[11px] text-danger" data-mq-pub-error>
                  {pubError}
                </div>
              )}
              <div className="mt-1.5 flex items-center gap-2">
                <Button variant="primary" onClick={() => void publish()} loading={publishing} disabled={status !== "connected"} title={status === "connected" ? "发布（⌘/Ctrl + Enter）" : "先连接服务器"} data-mq-pub-send>
                  <Send size={12} />
                  发布
                </Button>
                <span className="text-[11px] text-muted">⌘/Ctrl + Enter 发送</span>
              </div>
            </div>
          </section>

          <section className="flex min-h-0 min-w-0 flex-1 flex-col">
            <div className="flex flex-wrap items-center gap-2 border-b border-line bg-panel px-3 py-1.5">
              <div className="w-[180px]">
                <TextInput aria-label="搜索消息" placeholder="搜索主题或内容" value={search} onChange={(e) => setSearch(e.target.value)} data-mq-search />
              </div>
              <Checkbox checked={hexView} onChange={setHexView} label="HEX 显示" />
              <Checkbox checked={pretty} onChange={setPretty} label="格式化 JSON" />
              <Checkbox checked={autoScroll} onChange={setAutoScroll} label="自动滚动" />
              <span className="ml-auto flex items-center gap-2">
                <span className="text-[11px] text-muted" data-mq-msg-count>
                  共 {shown.length} 条{held > 0 ? `（已暂停，暂存 ${held} 条）` : ""}
                </span>
                <Button onClick={() => setPaused(!paused)} data-mq-pause title={paused ? "继续显示新消息" : "暂停显示（消息照常接收、暂存）"}>
                  {paused ? <Play size={12} /> : <Pause size={12} />}
                  {paused ? "继续" : "暂停"}
                </Button>
                <Button onClick={clearMessages} data-mq-clear>
                  <Eraser size={12} />
                  清空
                </Button>
              </span>
            </div>
            <div ref={listRef} className="min-h-0 flex-1 overflow-auto" data-mq-messages>
              {shown.length === 0 ? (
                <div className="flex h-full items-center justify-center px-6 text-center text-muted" data-mq-empty>
                  {messages.length === 0 ? (kind === "rabbitmq" ? "还没有消息。连接后订阅队列，或往队列发一条消息。" : "还没有消息。连接后订阅主题，或发布一条消息。") : "没有匹配的消息。"}
                </div>
              ) : (
                shown.map((m) => (
                  <div
                    key={m.seq}
                    className="border-b border-line/60 px-2 py-1.5"
                    data-mq-msg={m.direction}
                    style={{ borderLeft: `3px solid ${topicColor(kind, m.topic, profile?.subscriptions ?? [], m.detail)}` }}
                  >
                    <div className="flex items-center gap-1.5 text-[11px] text-muted">
                      <span className="shrink-0 tabular-nums">{fmtTime(m.ts)}</span>
                      <span className={`shrink-0 rounded px-1 py-px text-[10px] font-medium ${m.direction === "out" ? "bg-accent/15 text-accent" : "bg-env-test/15 text-env-test"}`}>{m.direction === "out" ? "发" : "收"}</span>
                      <span className="min-w-0 truncate font-medium text-fg" title={m.topic} data-mq-msg-topic>
                        {m.topic}
                      </span>
                      {mqttKind && <span className="shrink-0 rounded border border-line px-1">QoS {m.qos}</span>}
                      {mqttKind && m.retain && <span className="shrink-0 rounded border border-line px-1">RETAIN</span>}
                      {mqttKind && m.dup && <span className="shrink-0 rounded border border-line px-1">DUP</span>}
                      <span className="shrink-0">{m.bytes} B</span>
                      <button title="复制消息内容" aria-label="复制消息内容" className="ml-auto shrink-0 rounded p-1 hover:bg-hover" onClick={() => void copyText(fullPayload(m, hexView), "已复制消息内容")}>
                        <Copy size={12} />
                      </button>
                    </div>
                    {m.detail && (
                      <div className="mt-0.5 truncate text-[11px] text-muted" title={m.detail} data-mq-msg-detail>
                        {m.detail}
                      </div>
                    )}
                    <pre className="mt-1 max-h-60 overflow-auto font-mono text-[12px] leading-snug break-all whitespace-pre-wrap" data-mq-msg-payload>
                      {shownPayload(m, hexView, pretty)}
                    </pre>
                  </div>
                ))
              )}
            </div>
          </section>
        </div>
      </main>

      <ConfirmDialog
        open={!!deletingId}
        title="删除这个连接？"
        message={<>会删掉「{deleting?.name || "（没填名字）"}」保存的设置和订阅列表。不影响服务器上的数据。</>}
        confirmText="删除"
        onClose={() => setDeletingId(null)}
        onConfirm={deleteProfile}
      />
    </div>
  );
}
