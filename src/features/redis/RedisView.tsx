import * as ContextMenu from "@radix-ui/react-context-menu";
import { Activity, ArrowDownWideNarrow, ArrowUpNarrowWide, Binary, Braces, Check, ChevronDown, ChevronRight, ChevronRight as Caret, ChevronsDownUp, ChevronsUpDown, Copy, Loader2, Pencil, Plus, Radio, RefreshCw, Save, Search, ShieldAlert, Terminal, Trash2, Unplug, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { Button, ConfirmDialog, Empty, ErrorState, Field, FormError, Loading, Modal, PromptDialog, Select, TextInput } from "../../components/ui";
import { errorMessage, isConnectionLost, redisApi, type AppError, type Connection, type RedisInfo, type RedisKeyInfo, type RedisKeyValue, type RedisNewKind } from "../../lib/ipc";
import { formatShortcut } from "../../lib/shortcuts";
import { PromptHost } from "../ssh/PromptDialogs";
import { completeCommand, describeCommand, type RedisCmd } from "./commands";
import { setCloseGuard } from "../../stores/tabs";
import { toastError, toastInfo, toastSuccess, UNDO_TTL } from "../../stores/toast";
import { DecodeDialog, isBinaryValue, toRawValue } from "./Decode";
import { detectJsonStyle, formatJson, minifyJson, restyleJson, type JsonStyle } from "./jsonText";
import { copyableKey, displayKey, idOfName, isBinaryKey, keyParts, rawOfId } from "./keyName";
import { RedisMonitor } from "./Monitor";
import { RedisPubSub } from "./PubSub";

/**
 * 后端把 hash / zset 的平铺数组转成 [字段, 值] / [成员, 分数] 对；RESP3 下 hash 可能是对象。
 * 第一个是名字的编号（idOfName：不是文本的名字也能原样送回后端），显示的时候再换成给人看的写法
 */
function pairs(v: unknown): [string, string][] {
  if (v && typeof v === "object" && !Array.isArray(v)) return Object.entries(v as Record<string, unknown>).map(([k, x]) => [idOfName(k), cellStr(x)]);
  const out: [string, string][] = [];
  if (!Array.isArray(v)) return out;
  for (let i = 0; i + 1 < v.length; i += 2) out.push([idOfName(v[i]), cellStr(v[i + 1])]);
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

/** 「撤销删除」的组号：一次删除（或一轮批量删除的几批）用同一个，删之前后端按它记快照 */
function newUndoGroup(): string {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function fmtBytes(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "";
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

/** 连接设置里会影响「怎么连、连上之后能做什么」的那几项（名字、分组、排序不算），和数据库那边一样 */
const settingsOf = (c: Connection) => JSON.stringify([c.kind, c.host, c.port, c.username, c.tunnelId, c.env, c.options]);

const KEYS_WIDTH_KEY = "qimen.redis.keysWidth";
const KEYS_MIN = 200;
const KEYS_MAX = 720;
const CONSOLE_HEIGHT_KEY = "qimen.redis.consoleHeight";
const CONSOLE_MIN = 120;
const CONSOLE_MAX = 600;
/** 集合类一次多显示多少项；后端最多给 2 万 */
const VALUE_STEP = 1000;
const VALUE_MAX = 20000;
/** 带着匹配模式、又一个都还没找到时，自动接着扫几轮（后端一轮最多扫一秒） */
const SCAN_ROUNDS = 10;
/** ZSet 是不是倒着看（分数从高到低），记在本地 */
const ZSET_DESC_KEY = "qimen.redis.zsetDesc";
/** List 是不是从尾巴看起（最后推进来的在最上面），记在本地 */
const LIST_TAIL_KEY = "qimen.redis.listTail";
/** 保活：闲着的连接隔这么久发一个 PING，免得被防火墙 / SSH 隧道 / 服务器的空闲超时掐掉 */
const KEEPALIVE_MS = 240_000;
/** 保活没探通：等这么久再探一次（直连的 Redis 连接断了会自己重连，这点时间够它连回来） */
const KEEPALIVE_RETRY_MS = 2000;
/** 「已复制…」显示多久 */
const COPIED_MS = 1600;
/** 前缀 → 匹配它下面全部键的模式。前缀里的 * ? [ ] \ 要转义：不然 a*b 这个前缀会连 axxb 下面的键一起匹配上 */
const underPrefix = (prefix: string) => `${prefix.replace(/[\\*?[\]]/g, "\\$&")}:*`;
/** 界面上会看的类型；别的（RedisJSON 这类模块自己的类型）只说明看不了 */
const KNOWN_TYPES = ["string", "hash", "list", "set", "zset", "stream", "none"];
/** 命令行里这些命令只是看，不会让键多出来或者少掉：跑完不用重新扫键（原来每跑一条都从头扫，「加载更多」出来的键就没了） */
const READ_ONLY = new Set(
  "GET MGET STRLEN GETRANGE SUBSTR EXISTS TYPE TTL PTTL EXPIRETIME PEXPIRETIME KEYS SCAN DBSIZE RANDOMKEY DUMP OBJECT MEMORY HGET HGETALL HMGET HKEYS HVALS HLEN HEXISTS HSCAN HSTRLEN HRANDFIELD LRANGE LLEN LINDEX LPOS SMEMBERS SCARD SISMEMBER SMISMEMBER SSCAN SRANDMEMBER SINTER SUNION SDIFF ZRANGE ZREVRANGE ZRANGEBYSCORE ZREVRANGEBYSCORE ZRANGEBYLEX ZCARD ZSCORE ZMSCORE ZRANK ZREVRANK ZCOUNT ZLEXCOUNT ZSCAN ZRANDMEMBER XRANGE XREVRANGE XLEN XINFO XPENDING BITCOUNT GETBIT BITPOS PFCOUNT GEOPOS GEODIST GEOHASH GEOSEARCH INFO PING ECHO TIME ROLE LASTSAVE CLIENT SLOWLOG COMMAND CLUSTER PUBSUB PUBLISH LATENCY ACL CONFIG"
    .split(" "),
);
/** 没写通配符的当成「名字里带这几个字」：order → *order*（原来只找名字正好叫 order 的键，等于找不到） */
function globOf(text: string): string {
  const t = text.trim();
  return t === "" || /[*?[]/.test(t) ? t : `*${t}*`;
}
/** 输入框里按回车做一件事（输入法正在选字的那一下回车不算） */
function onEnter(fn: () => void) {
  return (e: React.KeyboardEvent) => {
    if (e.key !== "Enter" || e.nativeEvent.isComposing || e.keyCode === 229) return;
    e.preventDefault();
    fn();
  };
}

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

/** 复制到剪贴板；返回成了没有 */
async function copyText(t: string): Promise<boolean> {
  try {
    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
    await writeText(t);
    return true;
  } catch {
    return false;
  }
}

export function RedisView({ conn, active, tabId }: { conn: Connection; active: boolean; tabId?: string }) {
  const [status, setStatus] = useState<"connecting" | "ready" | "error">("connecting");
  const [info, setInfo] = useState<RedisInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** 连上之后断了：断开的原因。顶上出一条提示，带「重新连接」 */
  const [lost, setLost] = useState<string | null>(null);
  /** 一开始就没连上的原因（右边整块说明，带「重新连接」） */
  const [connError, setConnError] = useState<string | null>(null);
  /** 点一次「重新连接」加一：连接的那个 effect 跟着重跑 */
  const [attempt, setAttempt] = useState(0);
  /** 连上的那一刻连接是怎么设置的：之后在设置里改了（去掉只读、换地址…），这里还是按原来的连着，要说一声 */
  const [connectedAs, setConnectedAs] = useState<string | null>(null);
  /** 各库的键数（INFO keyspace）；null = 问不出来（INFO 被禁用了），这时只知道当前库的（dbSize） */
  const [counts, setCounts] = useState<Map<number, number> | null>(null);
  const [dbSize, setDbSize] = useState<number | null>(null);
  const [db, setDb] = useState(Number(conn.options.db ?? 0));
  /** 正在换到哪个库（换库 = 带着新库号重开连接，经隧道时要一两秒）：下拉框先显示它、这期间不能再选 */
  const [switching, setSwitching] = useState<number | null>(null);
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
  const [pending, setPending] = useState<
    | { type: "deleteKey" | "rename" | "discard"; key: string }
    | { type: "discardDb"; db: number }
    | { type: "deleteItem"; label: string; op: () => Promise<unknown> }
    | null
  >(null);
  /** 右边这个键读不出来的原因（原来读不出来时右边一直停在「读取中…」） */
  const [readError, setReadError] = useState<string | null>(null);
  /** 集合类一次显示多少项（点「再多显示」时调大）；null = 默认的 1000；换键时回到默认 */
  const [valueLimit, setValueLimit] = useState<number | null>(null);
  /** ZSet 倒着看（分数从高到低）：排行榜要看的多半是最高的那几个，原来只能从最低的看起 */
  const [zsetDesc, setZsetDesc] = useState(() => localStorage.getItem(ZSET_DESC_KEY) === "1");
  /** 同上，给异步的流程看（点了切换马上重新读，那一刻 state 还没更新） */
  const zsetDescRef = useRef(zsetDesc);
  /** List 从尾巴看起：队列里刚推进来的在尾巴上，原来只能从头看，长一点的列表根本到不了尾巴 */
  const [listTail, setListTail] = useState(() => localStorage.getItem(LIST_TAIL_KEY) === "1");
  const listTailRef = useRef(listTail);
  /** 刚复制了什么：「已复制键名」闪一下（原来点了复制什么反应都没有，不知道复制上了没有） */
  const [copied, setCopied] = useState<string | null>(null);
  const copiedTimer = useRef(0);
  /** String 值打开时的样子：raw 服务器上的原文，shown 文本框里一开始放的（JSON 排了版），style 原文的排版 */
  const [loaded, setLoaded] = useState<{ key: string; raw: string; shown: string; style: JsonStyle | null } | null>(null);
  /** TTL 那一格打开时的内容：没动过它，保存值的时候就不碰过期时间 */
  const [ttlLoaded, setTtlLoaded] = useState("");
  /** 值刚保存成功：下一次重新读要拿服务器上的新值把文本框换掉 */
  const savedRef = useRef(false);
  const [edit, setEdit] = useState<{ kind: "hash" | "list" | "zset"; a: string; b: number | string } | null>(null);
  const [newKey, setNewKey] = useState<{ prefix: string } | null>(null);
  /** 「按模式批量删除」开着：initial 是打开时就带着的模式（有的话马上预览） */
  const [bulk, setBulk] = useState<{ initial: string } | null>(null);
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
  /** 正看着历史里的第几条；等于历史的条数 = 没在翻历史（输入框里是自己正在打的那一行） */
  const histIdx = useRef(0);
  /** 翻历史之前输入框里打了一半的那一行：翻回最下面时还给用户（原来一按 ↑ 就没了） */
  const stash = useRef("");
  const consoleRef = useRef<HTMLDivElement>(null);
  const cmdRef = useRef<HTMLInputElement>(null);
  const patternRef = useRef<HTMLInputElement>(null);
  const hashFieldRef = useRef<HTMLInputElement>(null);
  const itemRef = useRef<HTMLInputElement>(null);

  const guard = useRef(0);
  /** 读键列表 / 读一个键各自的先后号：后发的请求先回来时，先发的那次回来的结果不要了 */
  const scanSeq = useRef(0);
  const pickSeq = useRef(0);
  /** 有一个写操作正在做（比 busy 这个状态早一步生效，连点两下只做一次） */
  const busyRef = useRef(false);
  /** 最新的几样东西。异步的流程里（重连之后接着读、读到一半用户又打了字）闭包里的是旧值，要看这里 */
  const live = useRef({ db, applied, sel, draft, loaded, memberFilter, valueLimit });
  useEffect(() => {
    live.current = { db, applied, sel, draft, loaded, memberFilter, valueLimit };
  });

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

  // 命令行的高度：拖它上边的那条线，记在本地
  const [consoleHeight, setConsoleHeight] = useState(() => {
    const n = Number(localStorage.getItem(CONSOLE_HEIGHT_KEY));
    return n >= CONSOLE_MIN && n <= CONSOLE_MAX ? n : 200;
  });
  const startConsoleResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = consoleHeight;
    let h = startH;
    const onMove = (ev: MouseEvent) => {
      h = Math.min(CONSOLE_MAX, Math.max(CONSOLE_MIN, startH - (ev.clientY - startY)));
      setConsoleHeight(h);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      localStorage.setItem(CONSOLE_HEIGHT_KEY, String(h));
    };
    document.body.style.cursor = "row-resize";
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  // 连接。attempt 变了（点了「重新连接」）就重新连一次：留在原来的库、原来的搜索、原来选中的键上，
  // 文本框里没保存的修改也留着（pickKey 里：还是这个键、有没保存的修改，就不拿服务器上的值冲掉）
  useEffect(() => {
    const gen = ++guard.current;
    setStatus("connecting");
    setError(null);
    (async () => {
      try {
        const i = await redisApi.connect(conn.id);
        if (guard.current !== gen) return;
        const want = live.current;
        // 新连上的会话在连接设置里的那个库上：之前切到了别的库就再切过去
        if (attempt > 0 && i.mode !== "cluster" && want.db !== i.db) {
          await redisApi.select(conn.id, want.db);
          if (guard.current !== gen) return;
        }
        setInfo(i);
        setStatus("ready");
        setConnectedAs(settingsOf(conn));
        setLost(null);
        setConnError(null);
        setDbSize(want.db === i.db || attempt === 0 ? i.dbSize : null);
        void refreshCounts();
        await loadKeys(0, want.applied);
        if (guard.current === gen && want.sel) await pickKey(want.sel, want.memberFilter, want.valueLimit);
      } catch (e) {
        if (guard.current !== gen) return;
        setStatus("error");
        // 连上过、这次是重连没连上：提示留在顶上那一条里，键和没保存的修改都不动
        if (attempt > 0) setLost(errorMessage(e));
        setConnError(errorMessage(e));
      }
    })();
    const g = guard;
    return () => {
      g.current++;
      redisApi.close(conn.id).catch(() => {});
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conn.id, attempt]);

  useEffect(() => {
    if (consoleRef.current) consoleRef.current.scrollTop = consoleRef.current.scrollHeight;
  }, [lines, consoleOpen]);

  // 打开命令行：光标直接在输入框里
  useEffect(() => {
    if (consoleOpen) cmdRef.current?.focus();
  }, [consoleOpen]);

  // ⌘F / Ctrl+F：这个标签在前面时，焦点放到键的搜索框里
  useEffect(() => {
    if (!active) return;
    const onFind = (e: Event) => {
      e.preventDefault();
      patternRef.current?.focus();
      patternRef.current?.select();
    };
    window.addEventListener("qimen:redis-find", onFind);
    return () => window.removeEventListener("qimen:redis-find", onFind);
  }, [active]);

  // TTL 本地倒计时：每秒减 1，到 0 时键已过期，刷新
  useEffect(() => {
    if (ttlLive < 0 || !sel) return;
    const t = window.setInterval(() => {
      setTtlLive((v) => {
        if (v <= 1) {
          window.clearInterval(t);
          // 过期：重新读一次（读到「不存在」时 pickKey 会把它从左边的列表里去掉）
          void pickKey(sel);
          return 0;
        }
        return v - 1;
      });
    }, 1000);
    return () => window.clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ttlLive >= 0, sel]);

  /** 出错了。连接断了的单独一条提示（带「重新连接」），别的显示在红色的那一条里 */
  const report = (e: unknown) => {
    if (isConnectionLost(e)) setLost(errorMessage(e));
    else setError(errorMessage(e));
  };
  /** 有命令做成了：之前报的「连接断了」已经过去了（直连的 Redis 连接会自己重连），提示收起来 */
  const recovered = () => setLost(null);
  const reconnect = () => setAttempt((n) => n + 1);
  /** 现在读写的是哪几个节点：哨兵 / 集群切了主节点之后，顶上那一格跟着换（原来一直是刚连上时的地址） */
  const syncNodes = (nodes: string[] | null) => {
    if (nodes && nodes.length > 0) setInfo((i) => (i && i.nodes.join("\n") !== nodes.join("\n") ? { ...i, nodes } : i));
  };

  // 保活：连接闲着的时候每隔几分钟发一个 PING，免得被防火墙 / SSH 隧道 / 服务器的空闲超时掐掉
  // （原来闲久了再点，头一下要么报错要么卡半天）。探不通的话等两秒再探一次——直连的 Redis 连接断了会自己连回来，
  // 那就不用打扰人；还不通才出「重新连接」那一条。回来的节点地址顺手更新到顶栏上
  useEffect(() => {
    if (status !== "ready" || lost) return;
    const gen = guard.current;
    let busy = false;
    let retry = 0;
    const probe = (first: boolean) => {
      void redisApi.ping(conn.id).then(
        (nodes) => {
          busy = false;
          if (guard.current === gen) syncNodes(nodes);
        },
        (e) => {
          if (guard.current !== gen || !isConnectionLost(e)) {
            busy = false;
          } else if (first) {
            retry = window.setTimeout(() => probe(false), KEEPALIVE_RETRY_MS);
          } else {
            busy = false;
            report(e);
          }
        },
      );
    };
    const timer = window.setInterval(() => {
      if (busy) return;
      busy = true;
      probe(true);
    }, KEEPALIVE_MS);
    return () => {
      window.clearInterval(timer);
      window.clearTimeout(retry);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status, lost !== null, conn.id]);

  /** 复制，并且说一声 */
  const copy = (text: string, what: string) => {
    void copyText(text).then((ok) => {
      if (!ok) return setError(`没能把${what}复制到剪贴板`);
      setCopied(what);
      window.clearTimeout(copiedTimer.current);
      copiedTimer.current = window.setTimeout(() => setCopied(null), COPIED_MS);
    });
  };

  /** 各库的键数：顶栏的键数、库下拉框里每个库后面的数。键多了少了之后都重新问一次 */
  async function refreshCounts() {
    const gen = guard.current;
    try {
      const list = await redisApi.keyspace(conn.id);
      if (guard.current !== gen) return;
      setCounts(new Map(list.map((x) => [x.db, x.keys])));
    } catch {
      // INFO 用不了（托管的 Redis、限了权限的账号）：只问当前这个库有多少个键
      try {
        const n = await redisApi.dbsize(conn.id);
        if (guard.current !== gen) return;
        setCounts(null);
        setDbSize(n);
      } catch {
        // 也问不出来：顶栏上不显示键数
      }
    }
  }

  /**
   * 读键列表。pat 显式传入：setApplied 之后同一轮事件里 state 还没更新，不能靠闭包。
   * 后端一次最多扫一秒；带着匹配模式又一个都还没找到时这里接着扫几轮，
   * 不让人对着「没找到」一下一下地点（原来扫了头几百个键没有，就说「没有匹配的键」）
   */
  async function loadKeys(from: number, pat: string = applied) {
    const seq = ++scanSeq.current;
    setScanning(true);
    try {
      let cur = from;
      // 这一次拿到了几个（「加载更多」「继续扫描」也一样：扫到有新的为止，不让人对着没变化的列表一下一下地点）
      let got = 0;
      for (let round = 0; ; round++) {
        const page = await redisApi.scan(conn.id, cur, pat);
        // 这期间又搜了别的 / 换了库：这一次的结果不要了
        if (scanSeq.current !== seq) return;
        const fresh = from === 0 && round === 0;
        setKeys((old) => (fresh ? page.keys : [...new Set([...old, ...page.keys])]));
        setCursor(page.cursor);
        cur = page.cursor;
        got += page.keys.length;
        if (cur === 0 || got > 0 || round + 1 >= SCAN_ROUNDS) break;
      }
      recovered();
    } catch (e) {
      if (scanSeq.current !== seq) return;
      report(e);
    } finally {
      if (scanSeq.current === seq) setScanning(false);
    }
  }

  /** 搜索键（搜索框里按回车、点放大镜、点叉清空） */
  const search = (text: string = pattern) => {
    const pat = globOf(text);
    setApplied(pat);
    void loadKeys(0, pat);
  };

  /** 从头刷新：键列表和各库的键数；哨兵 / 集群顺带问一下现在读写的是哪个节点 */
  const refresh = async () => {
    void refreshCounts();
    await loadKeys(0);
    if (info && info.mode !== "standalone") void redisApi.ping(conn.id).then(syncNodes, () => {});
  };

  /** 撤销删除：把这一组（单键是一个组号，批量删除是一串组号）删掉的键放回去，然后把键列表和键数刷新 */
  async function undoDelete(groups: string[]) {
    let restored = 0;
    let total = 0;
    try {
      for (const g of groups) {
        const r = await redisApi.undoDelete(conn.id, g);
        restored += r.restored;
        total += r.total;
      }
    } catch (e) {
      toastError(errorMessage(e));
      return;
    }
    if (total === 0) {
      toastError("没能恢复：已经不记得删的是哪些键了（重连过，或者又删了别的键）");
      return;
    }
    void refreshCounts();
    void loadKeys(0, applied);
    if (restored < total) {
      toastInfo(`已恢复 ${restored} 个键，还有 ${total - restored} 个没能恢复（同名的键已经重新建了，或者已经过期）`);
    } else {
      toastSuccess(`已恢复 ${restored} 个键`);
    }
  }

  async function pickKey(key: string, filter: string = "", limit: number | null = null) {
    const seq = ++pickSeq.current;
    setSel(key);
    setReadError(null);
    if (key !== live.current.sel) {
      setKv(null);
      setKeyInfo(null);
      setMemberFilter("");
      setValueLimit(null);
      filter = "";
      limit = null;
    }
    try {
      const [i, v] = await Promise.all([redisApi.keyInfo(conn.id, key), redisApi.keyValue(conn.id, key, filter || null, limit, zsetDescRef.current, listTailRef.current)]);
      // 这期间又点了别的键：这次读到的不要了（原来哪个后回来就显示哪个，键名和内容会对不上）
      if (pickSeq.current !== seq) return;
      setKeyInfo(i);
      setKv(v);
      if (v.type === "string") {
        // 还是这个键、文本框里有没保存的修改：不拿服务器上的值把它冲掉
        // （比如只是设了一下 TTL、在命令行里跑了条命令、断线重连——原来这样一来刚改的内容就没了）
        const now = live.current;
        const keep = !savedRef.current && now.sel === key && now.loaded?.key === key && now.draft !== now.loaded.shown;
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
      // 这个键已经不在了（刚删掉最后一项、过期了、被别的程序删了）：左边的列表里跟着去掉
      if (v.type === "none") {
        setKeys((old) => (old.includes(key) ? old.filter((k) => k !== key) : old));
        void refreshCounts();
      }
      recovered();
    } catch (e) {
      if (pickSeq.current !== seq) return;
      // 读不出来：原因显示在右边；是连接断了的话顶上另有一条带「重新连接」的提示
      setReadError(errorMessage(e));
      if (isConnectionLost(e)) report(e);
    }
  }

  /** 重新读右边开着的这个键（筛选、显示多少项都照现在的） */
  async function reloadKey() {
    const now = live.current;
    if (now.sel) await pickKey(now.sel, now.memberFilter, now.valueLimit);
  }

  /**
   * 写操作统一走这里：做完重新读当前这个键。返回做成了没有（没做成的原因显示在顶上）。
   * 不再把键列表从头扫一遍——原来每保存 / 添加 / 删除一次，「加载更多」出来的键就都没了
   */
  async function write(op: () => Promise<unknown>): Promise<boolean> {
    if (busyRef.current) return false;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    try {
      try {
        await op();
      } catch (e) {
        report(e);
        return false;
      }
      recovered();
      await reloadKey();
      return true;
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }

  /**
   * 换库：先在服务器上切成了，界面才跟着换
   * （原来下拉框先变：切不成的时候，下拉框写着新的库，树和命令其实还在原来的库上）
   */
  const switchDb = async (n: number) => {
    setSwitching(n);
    try {
      await redisApi.select(conn.id, n);
    } finally {
      setSwitching(null);
    }
    setDb(n);
    setSel(null);
    setKv(null);
    setKeyInfo(null);
    setLoaded(null);
    setReadError(null);
    setDbSize(null);
    void refreshCounts();
    await loadKeys(0);
  };
  /** 添加一项：做成了才清空输入框（原来没加成也清掉，要重打一遍），光标回到第一个框里接着加下一项 */
  const addHash = async () => {
    if (!sel || busy || !newHash[0].trim()) return;
    if (await write(() => redisApi.hashSet(conn.id, sel, newHash[0], newHash[1]))) {
      setNewHash(["", ""]);
      hashFieldRef.current?.focus();
    }
  };
  const addItem = async (op: (value: string) => Promise<unknown>) => {
    if (!sel || busy || !newItem.trim()) return;
    if (await write(() => op(newItem))) {
      setNewItem("");
      itemRef.current?.focus();
    }
  };
  const scoreOk = newScore.trim() !== "" && !Number.isNaN(Number(newScore));

  /** ZSet 换个方向看：记住这个选择，马上重新读 */
  const toggleZsetOrder = () => {
    const next = !zsetDesc;
    zsetDescRef.current = next;
    setZsetDesc(next);
    localStorage.setItem(ZSET_DESC_KEY, next ? "1" : "0");
    void reloadKey();
  };

  /** List 换一头看：记住这个选择，马上重新读 */
  const toggleListTail = () => {
    const next = !listTail;
    listTailRef.current = next;
    setListTail(next);
    localStorage.setItem(LIST_TAIL_KEY, next ? "1" : "0");
    void reloadKey();
  };

  /** 大的集合：再多显示一批（原来只看得到前 1000 项，后面的怎么都到不了） */
  const showMore = () => {
    if (!sel) return;
    const next = Math.min(VALUE_MAX, cap + VALUE_STEP);
    setValueLimit(next);
    void pickKey(sel, memberFilter, next);
  };

  /** 删集合里的一项：生产环境先问一句（原来一点就删）；别的直接删 */
  const removeItem = (label: string, op: () => Promise<unknown>) => {
    if (info?.protected) setPending({ type: "deleteItem", label, op });
    else void write(op);
  };

  /** 设过期时间（TTL 那一格里按回车、点「应用」） */
  const applyTtl = () => {
    if (!sel || busy) return;
    const text = ttlDraft.trim();
    // EXPIRE key 0 = 立刻删掉这个键：多半是想写「不过期」
    if (text !== "" && Number(text) === 0) {
      setError("TTL 填 0 等于立刻删掉这个键，所以没有执行。要它永不过期，把这一格清空再点「应用」；要删掉它，用右边的「删除」");
      return;
    }
    void write(() => redisApi.keyExpire(conn.id, sel, text === "" ? null : Number(text)));
  };

  const groups = useMemo(() => buildTree(keys), [keys]);
  /** 库下拉框：0～15，加上 INFO 里看到的更靠后的库和现在所在的库；问得到键数时每个库后面带着（原来要一个个点进去才知道哪个库有东西） */
  const dbs = useMemo(() => {
    const ids = new Set<number>(Array.from({ length: 16 }, (_, i) => i));
    counts?.forEach((_, n) => ids.add(n));
    ids.add(db);
    if (switching !== null) ids.add(switching);
    return [...ids]
      .sort((a, b) => a - b)
      .map((n) => {
        const k = counts?.get(n) ?? 0;
        return { value: String(n), label: !counts ? `DB ${n}` : k > 0 ? `DB ${n}（${k.toLocaleString()} 个键）` : `DB ${n}（空）` };
      });
  }, [counts, db, switching]);
  /** 当前库有多少个键：问得到各库的就用那个（跟着刷新），否则是单独问的 DBSIZE */
  const size = counts ? (counts.get(db) ?? 0) : dbSize;
  /** 右边开着的键给人看的名字（名字不是文本的键：读不出来的字节写成 \xHH）。sel 本身是编号，只拿去问后端 */
  const selText = sel === null ? "" : displayKey(sel);
  const selBinary = sel !== null && isBinaryKey(sel);
  /** 集合类现在最多显示多少项 */
  const cap = valueLimit ?? VALUE_STEP;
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
  /** 下拉框里选了另一个库：手上的值改了还没保存就先问 */
  const chooseDb = (n: number) => {
    if (n === db) return;
    if (dirty) setPending({ type: "discardDb", db: n });
    else switchDb(n).catch(report);
  };

  // 值改了还没保存时，关这个标签（点叉、⌘W）之前要问
  useEffect(() => {
    if (!tabId) return;
    setCloseGuard(tabId, dirty ? () => `「${conn.name}」里键「${selText}」的值改了还没保存，关闭后这些修改会丢失。确定关闭吗？` : null);
    return () => setCloseGuard(tabId, null);
  }, [tabId, dirty, conn.name, selText]);

  const toggleGroup = (path: string) =>
    setExpanded((s) => {
      const n = new Set(s);
      if (n.has(path)) n.delete(path);
      else n.add(path);
      return n;
    });
  /** 键树的键盘操作：↑ ↓ 走行，→ 展开，← 收起 / 回到上一级，回车 / 空格 = 点这一行，Home / End 到头尾 */
  const onTreeKey = (e: React.KeyboardEvent<HTMLDivElement>) => {
    const row = (e.target as HTMLElement).closest<HTMLElement>('[role="treeitem"]');
    if (!row || e.metaKey || e.ctrlKey || e.altKey) return;
    const rows = [...e.currentTarget.querySelectorAll<HTMLElement>('[role="treeitem"]')];
    const at = rows.indexOf(row);
    const go = (i: number) => rows[Math.max(0, Math.min(rows.length - 1, i))]?.focus();
    const state = row.getAttribute("aria-expanded");
    const path = row.dataset.path ?? "";
    switch (e.key) {
      case "ArrowDown":
        go(at + 1);
        break;
      case "ArrowUp":
        go(at - 1);
        break;
      case "Home":
        go(0);
        break;
      case "End":
        go(rows.length - 1);
        break;
      case "Enter":
      case " ":
        row.click();
        break;
      case "ArrowRight":
        if (state === "false") toggleGroup(path);
        else if (state === "true") go(at + 1);
        break;
      case "ArrowLeft":
        // 按模式搜索时整棵树都是展开的（收不起来），这时 ← 只用来回到上一级
        if (state === "true" && applied === "") toggleGroup(path);
        else {
          const depth = Number(row.dataset.depth ?? 0);
          for (let i = at - 1; i >= 0; i--) {
            if (Number(rows[i].dataset.depth ?? 0) < depth) {
              rows[i].focus();
              break;
            }
          }
        }
        break;
      default:
        return;
    }
    e.preventDefault();
  };
  const expandAll = () => setExpanded(new Set(allPrefixes(groups)));
  const collapseAll = () => setExpanded(new Set());
  /** 新建 / 定位某个键时，把它的所有前缀展开 */
  const expandPrefixes = (key: string) => {
    const parts = keyParts(key);
    setExpanded((s) => {
      const n = new Set(s);
      let path = "";
      for (let i = 0; i < parts.length - 1; i++) {
        path = i === 0 ? parts[i].ident : `${path}:${parts[i].ident}`;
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
    if (!confirmed) history.current.push(line);
    histIdx.current = history.current.length;
    stash.current = "";
    // SELECT：和上面的库下拉框走同一条路，下拉框、键树都跟着换（原来在这里切了库，下拉框还写着原来的）
    const select = /^select\s+["']?(\d+)["']?$/i.exec(line);
    if (select) {
      setCmd("");
      if (dirty) {
        setLines((l) => [...l, { input: line, output: `键「${selText}」的值改了还没保存。先保存或者放弃修改，再换库`, failed: true }]);
        return;
      }
      try {
        await switchDb(Number(select[1]));
        setLines((l) => [...l, { input: line, output: "OK" }]);
      } catch (e) {
        setLines((l) => [...l, { input: line, output: errorMessage(e), failed: true }]);
        if (isConnectionLost(e)) report(e);
      }
      return;
    }
    try {
      const out = await redisApi.exec(conn.id, line, confirmed);
      setCmd("");
      setLines((l) => [...l, { input: line, output: asText(out) }]);
      recovered();
      // 只是看的命令不用动；别的命令可能让键多了少了、让开着的键变了：重新扫键、重新读
      if (!READ_ONLY.has(line.split(/\s+/)[0].toUpperCase())) {
        await refresh();
        await reloadKey();
      }
    } catch (e) {
      if ((e as AppError)?.code === "needs_confirm") {
        setConfirmCmd(line);
        return;
      }
      setCmd("");
      setLines((l) => [...l, { input: line, output: errorMessage(e), failed: true }]);
      if (isConnectionLost(e)) report(e);
    }
  };

  const acceptHint = (c: RedisCmd) => {
    setCmd(c.name + " ");
    setHintIdx(0);
    cmdRef.current?.focus();
  };

  const renderNode = (n: Node, depth: number, first = false): React.ReactNode => {
    const hasChildren = n.children.length > 0;
    // 按模式过滤时结果通常不多，全部展开直接看
    const open = applied !== "" || expanded.has(n.path);
    const current = sel !== null && n.leaf === sel;
    const prefix = n.prefix;
    const row = (
      <div
        role="treeitem"
        // 整棵树只占一个 Tab 位置（选中的那个键，没有就是第一行）；行与行之间用方向键走
        tabIndex={current || first ? 0 : -1}
        data-path={n.path}
        data-depth={depth}
        aria-expanded={hasChildren ? open : undefined}
        aria-current={current ? "true" : undefined}
        className={`flex h-[24px] cursor-default items-center gap-1 pr-2 text-[12px] outline-none select-none focus-visible:ring-1 focus-visible:ring-accent focus-visible:ring-inset ${
          current ? "bg-selected" : "hover:bg-hover"
        }`}
        style={{ paddingLeft: 8 + depth * 14 }}
        aria-label={n.leaf !== undefined ? displayKey(n.leaf) : n.label}
        onClick={() => {
          if (n.leaf === undefined) return toggleGroup(n.path);
          chooseKey(n.leaf);
          // 既是一个键、下面又有别的键（job:1 和 job:1:logs）：点它是打开这个键，顺手把下面的展开
          // （原来这种键怎么点都展不开）。要收起来点前面的小箭头
          if (hasChildren && !expanded.has(n.path)) toggleGroup(n.path);
        }}
        title={n.leaf !== undefined ? displayKey(n.leaf) : n.label}
      >
        {hasChildren ? (
          <span
            className="flex shrink-0 items-center text-muted"
            data-tree-toggle
            onClick={(e) => {
              e.stopPropagation();
              toggleGroup(n.path);
            }}
          >
            {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          </span>
        ) : (
          <span className="w-[13px] shrink-0" />
        )}
        <span className={`truncate ${n.leaf === undefined ? "text-muted" : "font-mono"}`}>{n.name}</span>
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
                  <MenuItem onSelect={() => chooseKey(n.leaf!)}>打开</MenuItem>
                  <MenuItem onSelect={() => copy(copyableKey(n.leaf!), "键名")}>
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
                  {prefix !== null ? (
                    <>
                      <MenuItem onSelect={() => copy(prefix + ":", "前缀")}>
                        <Copy size={12} /> 复制前缀
                      </MenuItem>
                      <MenuItem onSelect={() => setNewKey({ prefix: prefix + ":" })}>
                        <Plus size={12} /> 在此前缀下新建键…
                      </MenuItem>
                      <MenuItem onSelect={() => setBulk({ initial: underPrefix(prefix) })} danger>
                        <Trash2 size={12} /> 删除此前缀下全部键…
                      </MenuItem>
                    </>
                  ) : (
                    // 这一层的名字不是文本（显示的是换过写法的）：拿它当前缀去新建、去匹配都对不上真正的键
                    <ContextMenu.Item disabled className="max-w-[260px] px-2 py-1 text-[11px] leading-snug text-muted outline-none" data-prefix-binary>
                      这个前缀不是文本，按前缀新建 / 批量删除在这里做不了。里面的键可以一个个打开、删除
                    </ContextMenu.Item>
                  )}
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
    <div className="relative flex h-full flex-col bg-bg">
      {/* 顶栏 */}
      <div className="flex h-[34px] shrink-0 items-center gap-2 border-b border-line px-2 text-[12px]">
        <span
          className={`h-2 w-2 shrink-0 rounded-full ${status === "connecting" ? "animate-pulse bg-amber-500" : status === "ready" && !lost ? "bg-green-500" : "bg-red-500"}`}
          data-redis-status={status === "connecting" ? "connecting" : status === "ready" && !lost ? "ready" : "lost"}
        />
        <span className="font-medium">{conn.name}</span>
        <span className="truncate text-muted">
          {conn.host}
          {conn.port ? `:${conn.port}` : ""}
          {info?.version ? ` · Redis ${info.version}` : ""}
          {info && size != null ? ` · ${size.toLocaleString()} 个键` : ""}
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
        <span className={`flex shrink-0 items-center ${info?.mode === "cluster" ? "hidden" : ""}`} data-redis-db>
          <span className="w-40">
            <Select value={String(switching ?? db)} disabled={status !== "ready" || switching !== null} onChange={(v) => chooseDb(Number(v))} options={dbs} />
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
          onClick={() => setBulk({ initial: applied && applied !== "*" ? applied : "" })}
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
          onClick={() => void refresh()}
          disabled={scanning || status !== "ready"}
        >
          <RefreshCw size={14} className={scanning ? "animate-spin" : ""} />
        </button>
      </div>

      {status === "ready" && !lost && connectedAs !== null && connectedAs !== settingsOf(conn) && (
        <div className="flex items-center gap-2 border-b border-line bg-accent/10 px-3 py-1.5 text-[12px]" data-redis-stale>
          <span className="min-w-0 flex-1">这个连接的设置改过了，这里还是按改之前的设置连着的（地址、账号、只读、生产环境都还是原来的）。重新连接之后才按新的来，打开的键和没保存的修改都留着。</span>
          <Button variant="primary" onClick={reconnect}>
            重新连接
          </Button>
        </div>
      )}
      {lost && info && (
        <div className="flex items-center gap-2 border-b border-line bg-amber-400/20 px-3 py-1.5 text-[12px] text-amber-900" data-redis-lost>
          <Unplug size={13} className="shrink-0" />
          <span className="selectable min-w-0 flex-1">
            和 Redis 的连接断开了：{lost.replace(/[。.]\s*$/, "")}。选中的键、没保存的修改都还在，重新连上接着用。
          </span>
          <Button variant="primary" disabled={status === "connecting"} onClick={reconnect}>
            {status === "connecting" ? "正在连接…" : "重新连接"}
          </Button>
        </div>
      )}
      {error && (
        <div className="flex items-start gap-2 border-b border-line bg-red-500/10 px-3 py-1 text-[12px] text-danger" data-redis-error>
          <span className="selectable line-clamp-3 min-w-0 flex-1 break-words whitespace-pre-wrap" title={error}>
            {error}
          </span>
          <button className="mt-0.5 shrink-0" onClick={() => setError(null)} aria-label="关闭提示">
            <X size={12} />
          </button>
        </div>
      )}

      {/* 一开始就没连上：说清是哪个连接、什么原因，给「重新连接」（原来只有顶上一行截断的字，标签里是空的） */}
      {status === "error" && !info && (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-8 text-center text-[12px]" data-redis-connect-error>
          <Unplug size={22} className="text-danger" />
          <div className="text-[13px] font-medium">没有连上「{conn.name}」</div>
          {connError && <div className="selectable max-w-[560px] break-words whitespace-pre-wrap text-danger">{connError}</div>}
          <Button variant="primary" onClick={reconnect}>
            重新连接
          </Button>
          <div className="max-w-[560px] text-[11px] leading-relaxed text-muted">地址、密码不对的话：在左边的连接上点右键 →「编辑」，改好保存，再回来点「重新连接」。</div>
        </div>
      )}

      <div className={`min-h-0 flex-1 ${status === "error" && !info ? "hidden" : "flex"}`}>
        {/* 左侧 key 树 */}
        <div className="flex shrink-0 flex-col bg-panel" style={{ width: keysWidth }}>
          <div className="flex items-center gap-1 border-b border-line px-2 py-1.5">
            <div className="relative flex-1">
              <Search size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
              <input
                ref={patternRef}
                value={pattern}
                onChange={(e) => setPattern(e.target.value)}
                onKeyDown={onEnter(() => search())}
                placeholder="搜索键：order 或 user:*"
                aria-label="搜索键"
                spellCheck={false}
                className="h-6 w-full rounded border border-line bg-bg pr-6 pl-7 font-mono text-[12px] outline-none focus:border-accent"
              />
              {pattern !== "" && (
                <button
                  className="absolute top-1/2 right-1 -translate-y-1/2 rounded p-1 text-muted hover:bg-hover"
                  title="清空搜索，回到全部键"
                  aria-label="清空搜索"
                  onClick={() => {
                    setPattern("");
                    search("");
                    patternRef.current?.focus();
                  }}
                >
                  <X size={11} />
                </button>
              )}
            </div>
            <button className="rounded p-1 text-muted hover:bg-hover" title="搜索（也可以在框里按回车）" onClick={() => search()}>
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
              <div className="min-h-0 flex-1 overflow-auto py-1" role="tree" aria-label="Redis 键" onKeyDown={onTreeKey}>
                {/* 没写通配符的搜索词是按「名字里带这几个字」找的：说一声实际用的模式 */}
                {applied !== "" && applied !== pattern.trim() && applied === globOf(pattern) && (
                  <div className="px-3 pb-1 text-[11px] text-muted" data-redis-pattern-note>
                    按 <span className="font-mono">{applied}</span> 找（名字里带这几个字的键）
                  </div>
                )}
                {status === "connecting" && keys.length === 0 && <div className="px-3 py-2 text-[12px] text-muted">正在连接…</div>}
                {status !== "connecting" && scanning && keys.length === 0 && (
                  <div className="flex items-center gap-1 px-3 py-2 text-[12px] text-muted" data-redis-scanning>
                    <Loader2 size={12} className="animate-spin" /> {applied === "" ? "正在读取键…" : "正在找匹配的键…"}
                  </div>
                )}
                {status === "ready" &&
                  keys.length === 0 &&
                  !scanning &&
                  (cursor !== 0 ? (
                    // 库大、匹配的键少：扫了一阵还没碰到。不能说「没有」——大部分键还没看过
                    <div className="px-3 py-2 text-[12px] text-muted" data-redis-scan-unfinished>
                      还没扫完，暂时没找到匹配的键。
                      <button className="ml-1 text-accent hover:underline" onClick={() => loadKeys(cursor)}>
                        继续扫描
                      </button>
                    </div>
                  ) : (
                    <Empty className="px-3 py-2 text-left [&>div]:text-[12px]" data-redis-empty title={applied === "" ? "这个库是空的" : "没有匹配的键"} />
                  ))}
                {groups.map((g, i) => renderNode(g, 0, i === 0))}
                {cursor !== 0 && status === "ready" && keys.length > 0 && (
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
                <MenuItem onSelect={() => void refresh()}>
                  <RefreshCw size={12} /> 刷新
                </MenuItem>
              </ContextMenu.Content>
            </ContextMenu.Portal>
          </ContextMenu.Root>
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
              // 竖着排、至少占满这一块：String 的文本框占掉标题行以下剩下的高度，「保存」正好在最底下。
              // 原来文本框那一块写的是「和这一块一样高」，加上标题行就超出去了，「保存」按钮总在屏幕外面，要往下滚才看得到
              <div className="flex min-h-full flex-col">
                <div className="mb-2 flex flex-wrap items-center gap-2 text-[12px]">
                  <span className="selectable max-w-[50%] truncate font-mono font-semibold" title={selText} data-redis-key-name>
                    {selText}
                  </span>
                  <button className="rounded p-1 text-muted hover:bg-hover" title="复制键名" aria-label="复制键名" onClick={() => copy(copyableKey(sel), "键名")}>
                    <Copy size={12} />
                  </button>
                  {selBinary && (
                    <span
                      className="rounded bg-amber-400/20 px-1.5 py-0.5 text-[11px] text-amber-800"
                      data-tip
                      data-redis-binary-key
                      title={"这个键的名字不是 UTF-8 文本，这里按 redis-cli 的写法显示：读不出来的字节写成 \\xHH。\n「复制键名」给的是带双引号的写法，可以直接贴进命令行用"}
                    >
                      名字不是文本
                    </span>
                  )}
                  {keyInfo && <span className="rounded bg-panel px-1.5 py-0.5 text-[11px] text-muted">{TYPE_LABEL[keyInfo.kind] ?? keyInfo.kind}</span>}
                  {keyInfo?.encoding && <span className="text-[11px] text-muted">{keyInfo.encoding}</span>}
                  {keyInfo?.len != null && <span className="text-[11px] text-muted">{keyInfo.kind === "string" ? `${keyInfo.len} 字节` : `${keyInfo.len} 项`}</span>}
                  {keyInfo?.memory != null && fmtBytes(keyInfo.memory) !== "" && (
                    <span className="text-[11px] text-muted" title="MEMORY USAGE：这个键连同名字一共占的内存">
                      占用 {fmtBytes(keyInfo.memory)}
                    </span>
                  )}
                  <span className="flex items-center gap-1 text-[11px] text-muted">
                    TTL
                    <input
                      value={ttlDraft}
                      onChange={(e) => setTtlDraft(e.target.value.replace(/[^\d]/g, ""))}
                      onKeyDown={onEnter(applyTtl)}
                      placeholder="永久"
                      aria-label="TTL 秒"
                      className="h-5 w-16 rounded border border-line bg-bg px-1 text-[11px] outline-none focus:border-accent"
                    />
                    {/* 原来也叫「保存」，和下面保存值的按钮同名却不是一回事 */}
                    <Button disabled={busy} onClick={applyTtl} title="设置过期时间（秒；留空 = 永不过期）。在左边的框里按回车也一样。只动过期时间，不碰值">
                      应用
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

                {kv && ["hash", "list", "set", "zset"].includes(kv.type) && (
                  <div className="mb-2 flex flex-wrap items-center gap-2 text-[11px]">
                    <div className="relative w-64">
                      <Search size={12} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
                      <input
                        value={memberFilter}
                        onChange={(e) => setMemberFilter(e.target.value)}
                        onKeyDown={onEnter(() => void pickKey(sel, memberFilter, valueLimit))}
                        placeholder={kv.type === "list" ? "按内容筛选（本地）" : "按字段 / 成员筛选，支持 *"}
                        spellCheck={false}
                        className="h-6 w-full rounded border border-line bg-bg pr-2 pl-6 font-mono text-[11px] outline-none focus:border-accent"
                      />
                    </div>
                    {kv.type === "list" && (
                      <button
                        className="flex h-6 items-center gap-1 rounded border border-line px-1.5 text-[11px] hover:bg-hover disabled:opacity-50"
                        disabled={busy}
                        data-list-order={listTail ? "tail" : "head"}
                        title={listTail ? "现在是从尾巴看起：最后一项在最上面。点一下换成从头看" : "现在是从头看起：第 0 项在最上面。点一下换成从尾巴看（队列里刚推进来的在最上面）"}
                        onClick={toggleListTail}
                      >
                        {listTail ? <ArrowDownWideNarrow size={12} /> : <ArrowUpNarrowWide size={12} />}
                        {listTail ? "从尾巴看起" : "从头看起"}
                      </button>
                    )}
                    {kv.type === "zset" && (
                      <button
                        className="flex h-6 items-center gap-1 rounded border border-line px-1.5 text-[11px] hover:bg-hover disabled:opacity-50"
                        disabled={busy}
                        data-zset-order={zsetDesc ? "desc" : "asc"}
                        title={zsetDesc ? "现在是分数从高到低。点一下换成从低到高" : "现在是分数从低到高。点一下换成从高到低（看排行榜的前几名）"}
                        onClick={toggleZsetOrder}
                      >
                        {zsetDesc ? <ArrowDownWideNarrow size={12} /> : <ArrowUpNarrowWide size={12} />}
                        {zsetDesc ? "分数从高到低" : "分数从低到高"}
                      </button>
                    )}
                    {kv.truncated && (
                      <span className="flex flex-wrap items-center gap-x-1.5 rounded bg-amber-500/15 px-1.5 py-0.5 text-amber-700" data-truncated>
                        <span>
                          共 {kv.total ?? "?"} 项，只显示
                          {kv.type === "zset" && !memberFilter.trim() ? (zsetDesc ? "分数最高的" : "分数最低的") : kv.type === "list" && (kv.offset ?? 0) > 0 ? "最后" : "前"} {cap} 项
                          {kv.type === "list" ? "（筛选只在这些里找）" : "，用筛选缩小范围"}
                        </span>
                        {cap < VALUE_MAX ? (
                          <button className="text-accent hover:underline disabled:text-muted" disabled={busy} data-more onClick={showMore}>
                            再多显示 {VALUE_STEP} 项
                          </button>
                        ) : (
                          <span>· 这里最多显示 {VALUE_MAX} 项，再往后的在命令行里按范围看</span>
                        )}
                      </span>
                    )}
                    {!kv.truncated && kv.total != null && memberFilter && <span className="text-muted">共 {kv.total} 项</span>}
                  </div>
                )}
                {kv && kv.type === "stream" && (
                  <div className="mb-2 text-[11px] text-muted" data-stream-note>
                    {kv.truncated ? `共 ${kv.total ?? "?"} 条，这里是最新的 100 条（新的在前）；更早的在命令行里用 XRANGE 按范围看` : `共 ${kv.total ?? 0} 条（新的在前）`}
                  </div>
                )}

                {readError && (
                  <ErrorState className="mb-2 rounded bg-red-500/10 py-1.5" data-redis-read-error message={`这个键没读出来：${readError}`} onRetry={() => void reloadKey()} />
                )}
                {!kv && !readError && <Loading />}
                {kv && kv.type === "none" && <div className="text-[12px] text-muted">键不存在（可能已被删除或过期）</div>}
                {kv && !KNOWN_TYPES.includes(kv.type) && (
                  <div className="text-[12px] text-muted" data-redis-unknown-type>
                    暂不支持查看 {kv.type} 类型的键（多半是某个 Redis 模块自己的类型）。可以打开命令行，用这种类型自己的命令查看。
                  </div>
                )}
                {kv && kv.type === "string" && isBinaryValue(kv.value) && (
                  <div className="flex flex-col gap-2 text-[12px]" data-binary-value>
                    <div className="rounded bg-amber-400/15 px-2 py-1.5 text-amber-800">
                      这个值是二进制（{(kv.value.$binaryHex.length / 2).toLocaleString()} 字节），不是文本，不能在这里直接编辑——按文本保存会把它写坏。
                    </div>
                    <div>
                      <Button variant="primary" onClick={() => setDecoding({ raw: kv.value as { $binaryHex: string }, title: selText })}>
                        <Binary size={13} /> 解码查看
                      </Button>
                    </div>
                    <pre className="selectable max-h-40 overflow-auto rounded border border-line bg-panel p-2 font-mono text-[11px] break-all whitespace-pre-wrap text-muted">{kv.value.$binaryHex}</pre>
                  </div>
                )}
                {kv && kv.type === "string" && !isBinaryValue(kv.value) && (
                  <div className="flex min-h-[200px] flex-1 flex-col gap-2" data-string-editor>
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
                      <button className="flex items-center gap-1 rounded px-1.5 py-0.5 text-muted hover:bg-hover" title="按 MsgPack / gzip 等方式解码查看（看的是服务器上保存的值，不含未保存的修改）" onClick={() => setDecoding({ raw: String(kv.value ?? ""), title: selText })}>
                        <Binary size={12} /> 解码查看
                      </button>
                      <button className="rounded p-1 text-muted hover:bg-hover" title="复制值" aria-label="复制值" onClick={() => copy(draft, "值")}>
                        <Copy size={12} />
                      </button>
                    </div>
                    <textarea
                      value={draft}
                      onChange={(e) => setDraft(e.target.value)}
                      onKeyDown={(e) => {
                        // ⌘S / Ctrl+S：保存
                        if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "s") {
                          e.preventDefault();
                          if (!busy) void saveString();
                        }
                      }}
                      spellCheck={false}
                      aria-label="值"
                      className="min-h-[160px] flex-1 resize-none rounded border border-line bg-panel p-2 font-mono text-[12px] outline-none focus:border-accent"
                    />
                    <div className="flex items-center gap-2">
                      <Button variant="primary" loading={busy} onClick={() => void saveString()} title={`保存值（${formatShortcut("mod+s")}）。过期时间不动，除非上面 TTL 那一格也改了`}>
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
                    nameCol={0}
                    onDecode={(r) => setDecoding({ raw: toRawValue(r[1]), title: `${selText} · ${displayKey(r[0])}` })}
                    rows={pairs(kv.value)}
                    busy={busy}
                    onEdit={(r) => setEdit({ kind: "hash", a: r[0], b: r[1] })}
                    onDelete={(r) => removeItem(`字段「${displayKey(r[0])}」`, () => redisApi.hashDel(conn.id, sel, r[0]))}
                    onCopy={(r) => copy(r[1], "值")}
                    add={
                      <>
                        <span className="w-40">
                          <TextInput
                            ref={hashFieldRef}
                            value={newHash[0]}
                            onChange={(e) => setNewHash([e.target.value, newHash[1]])}
                            onKeyDown={onEnter(() => void addHash())}
                            placeholder="字段"
                          />
                        </span>
                        <span className="flex-1">
                          <TextInput value={newHash[1]} onChange={(e) => setNewHash([newHash[0], e.target.value])} onKeyDown={onEnter(() => void addHash())} placeholder="值" />
                        </span>
                        <Button disabled={busy || !newHash[0].trim()} onClick={() => void addHash()} title="添加（在输入框里按回车也一样）；字段已经有了就是改它的值">
                          <Plus size={13} /> 添加
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "list" && (
                  <Rows
                    cols={["#", "值"]}
                    onDecode={(r) => setDecoding({ raw: toRawValue(r[1]), title: `${selText} · ${r[0]}` })}
                    // 先按真实的下标编号、再筛选：「修改 / 删除」是按下标做的，筛完再编号的话动的就是另一个元素
                    rows={listRows(kv, memberFilter, listTail)}
                    busy={busy}
                    onEdit={(r) => setEdit({ kind: "list", a: r[1], b: Number(r[0]) })}
                    onDelete={(r) => removeItem(`第 ${r[0]} 项`, () => redisApi.listRemove(conn.id, sel, Number(r[0])))}
                    onCopy={(r) => copy(r[1], "值")}
                    add={
                      <>
                        <span className="flex-1">
                          <TextInput
                            ref={itemRef}
                            value={newItem}
                            onChange={(e) => setNewItem(e.target.value)}
                            onKeyDown={onEnter(() => void addItem((v) => redisApi.listPush(conn.id, sel, v, false)))}
                            placeholder="值"
                          />
                        </span>
                        <Button disabled={busy || !newItem.trim()} onClick={() => void addItem((v) => redisApi.listPush(conn.id, sel, v, false))} title="加到列表末尾（在输入框里按回车也是它）">
                          右推
                        </Button>
                        <Button disabled={busy || !newItem.trim()} onClick={() => void addItem((v) => redisApi.listPush(conn.id, sel, v, true))} title="加到列表最前面">
                          左推
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "set" && (
                  <Rows
                    cols={["成员"]}
                    nameCol={0}
                    onDecode={(r) => setDecoding({ raw: rawOfId(r[0]), title: `${selText} · ${displayKey(r[0])}` })}
                    rows={Array.isArray(kv.value) ? kv.value.map((v) => [idOfName(v)]) : []}
                    busy={busy}
                    onDelete={(r) => removeItem(`成员「${displayKey(r[0])}」`, () => redisApi.setRemove(conn.id, sel, r[0]))}
                    onCopy={(r) => copy(copyableKey(r[0]), "成员")}
                    add={
                      <>
                        <span className="flex-1">
                          <TextInput
                            ref={itemRef}
                            value={newItem}
                            onChange={(e) => setNewItem(e.target.value)}
                            onKeyDown={onEnter(() => void addItem((v) => redisApi.setAdd(conn.id, sel, v)))}
                            placeholder="成员"
                          />
                        </span>
                        <Button disabled={busy || !newItem.trim()} onClick={() => void addItem((v) => redisApi.setAdd(conn.id, sel, v))} title="添加（在输入框里按回车也一样）">
                          <Plus size={13} /> 添加
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "zset" && (
                  <Rows
                    cols={["成员", "分数"]}
                    nameCol={0}
                    onDecode={(r) => setDecoding({ raw: rawOfId(r[0]), title: `${selText} · ${displayKey(r[0])}` })}
                    rows={pairs(kv.value)}
                    busy={busy}
                    onEdit={(r) => setEdit({ kind: "zset", a: r[0], b: r[1] })}
                    onDelete={(r) => removeItem(`成员「${displayKey(r[0])}」`, () => redisApi.zsetRemove(conn.id, sel, r[0]))}
                    onCopy={(r) => copy(copyableKey(r[0]), "成员")}
                    add={
                      <>
                        <span className="flex-1">
                          <TextInput
                            ref={itemRef}
                            value={newItem}
                            onChange={(e) => setNewItem(e.target.value)}
                            onKeyDown={onEnter(() => scoreOk && void addItem((v) => redisApi.zsetAdd(conn.id, sel, v, Number(newScore))))}
                            placeholder="成员"
                          />
                        </span>
                        <span className="w-24">
                          <TextInput
                            value={newScore}
                            onChange={(e) => setNewScore(e.target.value)}
                            onKeyDown={onEnter(() => scoreOk && void addItem((v) => redisApi.zsetAdd(conn.id, sel, v, Number(newScore))))}
                            placeholder="分数"
                          />
                        </span>
                        <Button
                          disabled={busy || !newItem.trim() || !scoreOk}
                          onClick={() => void addItem((v) => redisApi.zsetAdd(conn.id, sel, v, Number(newScore)))}
                          title="添加（在输入框里按回车也一样）；成员已经有了就是改它的分数"
                        >
                          <Plus size={13} /> 添加
                        </Button>
                      </>
                    }
                  />
                )}
                {kv && kv.type === "stream" && <StreamRows value={kv.value} />}
              </div>
            )}
          </div>

          {consoleOpen && (
            <div className="flex shrink-0 flex-col bg-panel" style={{ height: consoleHeight }} data-redis-console>
              <div
                role="separator"
                aria-orientation="horizontal"
                aria-label="调整命令行高度"
                className="h-1 shrink-0 cursor-row-resize border-t border-line hover:bg-accent/40"
                onMouseDown={startConsoleResize}
              />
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
                        e.preventDefault();
                        // 开始翻历史：先把正在打的这一行记下，翻回最下面时还回来（原来一按 ↑ 这一行就没了）
                        if (histIdx.current >= history.current.length) stash.current = cmd;
                        histIdx.current = Math.max(0, Math.min(histIdx.current, history.current.length) - 1);
                        setCmd(history.current[histIdx.current] ?? "");
                      }
                    }
                    if (e.key === "ArrowDown") {
                      if (hints.length > 1) {
                        e.preventDefault();
                        setHintIdx((i) => (i + 1) % hints.length);
                      } else if (histIdx.current < history.current.length) {
                        e.preventDefault();
                        histIdx.current += 1;
                        setCmd(histIdx.current >= history.current.length ? stash.current : history.current[histIdx.current]);
                      }
                    }
                  }}
                  placeholder="输入 Redis 命令，如 GET user:1、SCAN 0 MATCH a* COUNT 100"
                  spellCheck={false}
                  className="h-6 flex-1 bg-transparent font-mono text-[12px] outline-none"
                />
                <Button
                  disabled={lines.length === 0}
                  onClick={() => {
                    setLines([]);
                    cmdRef.current?.focus();
                  }}
                  title="清空上面的输出（敲过的命令还在，按 ↑ 翻）"
                >
                  清空
                </Button>
                <Button disabled={status !== "ready"} onClick={() => runCommand()}>
                  执行
                </Button>
              </div>
            </div>
          )}
        </div>
      </div>

      {copied && (
        <div
          className="pointer-events-none absolute bottom-12 left-1/2 z-10 flex -translate-x-1/2 items-center gap-1 rounded-full bg-fg/85 px-3 py-1 text-[12px] text-bg shadow"
          role="status"
          data-redis-copied
        >
          <Check size={12} /> 已复制{copied}
        </div>
      )}
      {pending?.type === "deleteKey" && (
        <ConfirmDialog
          open
          title="删除键"
          message={<>确定删除键「{displayKey(pending.key)}」吗？删掉之后可以点右下角提示里的「撤销」恢复。</>}
          confirmText="删除"
          onClose={() => setPending(null)}
          onConfirm={async () => {
            const key = pending.key;
            const group = newUndoGroup();
            // 没删成：原因显示在对话框里，右边开着的键不动（原来不管成没成都把它收起来，像是删掉了）
            await redisApi.keyDelete(conn.id, key, group);
            if (sel === key) {
              setSel(null);
              setKv(null);
              setLoaded(null);
            }
            setPending(null);
            // 只把它从左边去掉，不从头重新扫（「加载更多」出来的键还在）
            setKeys((list) => list.filter((k) => k !== key));
            void refreshCounts();
            toastSuccess(`已删除键「${displayKey(key)}」`, {
              ttl: UNDO_TTL,
              action: { label: "撤销", run: () => void undoDelete([group]) },
            });
          }}
        />
      )}
      {pending?.type === "discard" && (
        <ConfirmDialog
          open
          title="放弃修改？"
          message={<>键「{selText}」的值改了还没保存，切到别的键这些修改就没了。</>}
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
      {pending?.type === "discardDb" && (
        <ConfirmDialog
          open
          title="放弃修改？"
          message={<>键「{selText}」的值改了还没保存，换到别的库这些修改就没了。</>}
          confirmText="放弃修改"
          onClose={() => setPending(null)}
          onConfirm={async () => {
            // 没切成（没有这个库、没权限）：原因显示在对话框里，还留在原来的库上
            await switchDb(pending.db);
            setPending(null);
          }}
        />
      )}
      {pending?.type === "deleteItem" && (
        <ConfirmDialog
          open
          title="删除这一项"
          message={
            <>
              当前连接标记为<b>生产环境</b>。确定从键「{selText}」里删除{pending.label}吗？此操作不可撤销。
            </>
          }
          confirmText="删除"
          onClose={() => setPending(null)}
          onConfirm={async () => {
            await pending.op();
            setPending(null);
            void reloadKey();
          }}
        />
      )}
      {pending?.type === "rename" && (
        <PromptDialog
          open
          title="重命名键"
          label="新的键名"
          // 名字不是文本的键：显示出来的是换过写法的（\xHH），照着它改出来的是另一个名字，所以不摆上去
          initial={isBinaryKey(pending.key) ? "" : pending.key}
          hint={isBinaryKey(pending.key) ? `原来的名字不是文本（${displayKey(pending.key)}），没法照着改：填一个新的、文本的名字` : undefined}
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
              // 左边的列表里只换这一个名字（不从头重新扫），新名字换了前缀的话把它那几层展开
              setKeys((list) => [...new Set(list.map((k) => (k === old ? n : k)))]);
              expandPrefixes(n);
            }
            setPending(null);
          }}
        />
      )}
      {edit && sel && (
        <ItemEditDialog
          title={edit.kind === "hash" ? "修改字段值" : edit.kind === "list" ? "修改列表元素" : "修改成员分数"}
          label={edit.kind === "hash" ? `字段 ${displayKey(edit.a)}` : edit.kind === "list" ? `第 ${edit.b} 项` : `成员 ${displayKey(edit.a)}`}
          initial={edit.kind === "list" ? edit.a : String(edit.b)}
          numeric={edit.kind === "zset"}
          onClose={() => setEdit(null)}
          onSave={async (v) => {
            if (edit.kind === "hash") await redisApi.hashSet(conn.id, sel, edit.a, v);
            else if (edit.kind === "list") await redisApi.listSet(conn.id, sel, Number(edit.b), v);
            else await redisApi.zsetAdd(conn.id, sel, edit.a, Number(v));
            void reloadKey();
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
            // 加进左边的列表（不从头重新扫）
            setKeys((list) => (list.includes(key) ? list : [...list, key]));
            void refreshCounts();
            expandPrefixes(key);
            await pickKey(key);
          }}
        />
      )}
      {bulk && (
        <BulkDeleteDialog
          connId={conn.id}
          initial={bulk.initial}
          protectedConn={!!info?.protected}
          onClose={() => setBulk(null)}
          onDeleted={(gone, groups, total) => {
            const set = new Set(gone);
            setKeys((list) => list.filter((k) => !set.has(k)));
            if (sel && set.has(sel)) {
              setSel(null);
              setKv(null);
              setLoaded(null);
            }
            void refreshCounts();
            toastSuccess(`已删除 ${total} 个键`, {
              ttl: UNDO_TTL,
              action: { label: "撤销", run: () => void undoDelete([...groups]) },
            });
          }}
        />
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
      {pubsubOpen && <RedisPubSub connId={conn.id} cluster={info?.mode === "cluster"} onClose={() => setPubsubOpen(false)} />}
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
          <Button variant="primary" type="submit" form="new-key-form" disabled={!key.trim() || (kind !== "string" && !text.trim())} loading={busy}>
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

/**
 * 修改集合里的一项。原来是单行的输入框：值里的换行会丢、前后的空格被去掉、不能改成空的；
 * 没改成的时候对话框照样关，打的字也没了。现在是多行的、原样保存，没改成就留着并说明原因
 */
function ItemEditDialog(props: {
  title: string;
  label: string;
  initial: string;
  /** 改的是分数：单行的数字 */
  numeric?: boolean;
  onClose: () => void;
  onSave: (value: string) => Promise<void>;
}) {
  const [value, setValue] = useState(props.initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const bad = !!props.numeric && (value.trim() === "" || Number.isNaN(Number(value)));
  const submit = async () => {
    if (busy || bad) return;
    setBusy(true);
    setError(null);
    try {
      await props.onSave(value);
      props.onClose();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal
      open
      onOpenChange={(o) => !o && props.onClose()}
      title={props.title}
      width={props.numeric ? 380 : 560}
      confirmDiscard
      footer={
        <>
          <Button onClick={props.onClose}>取消</Button>
          <Button variant="primary" disabled={bad} loading={busy} onClick={() => void submit()}>
            保存
          </Button>
        </>
      }
    >
      <div data-item-edit>
        {error && <FormError className="mb-2 text-[12px]">{error}</FormError>}
        <div className="selectable mb-1.5 text-[12px] break-all text-muted">{props.label}</div>
        {props.numeric ? (
          <TextInput autoFocus aria-label="分数" value={value} onChange={(e) => setValue(e.target.value)} onKeyDown={onEnter(() => void submit())} />
        ) : (
          <>
            <textarea
              autoFocus
              aria-label="值"
              rows={9}
              value={value}
              onChange={(e) => setValue(e.target.value)}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  void submit();
                }
              }}
              spellCheck={false}
              className="w-full resize-y rounded border border-line bg-bg p-2 font-mono text-[12px] outline-none focus:border-accent"
            />
            <div className="mt-1 text-[11px] text-muted">原样保存：换行、前后的空格都算在内，也可以留空。{formatShortcut("mod+enter")} 保存</div>
          </>
        )}
      </div>
    </Modal>
  );
}

/**
 * 按模式批量删除：先预览，再删预览里列出来的那些。
 * 一打开就在（带着模式进来的马上预览，库大的时候要等一会儿——原来这段时间界面上什么都没有）；
 * 出错、删了多少都显示在这里面（原来出错的话写在被遮住的页面上，删了多少只记在命令行里）；
 * 一次列不完的（超过 500 个）删完这一批接着列下一批，不用关了重开
 */
function BulkDeleteDialog(props: {
  connId: string;
  initial: string;
  protectedConn: boolean;
  onClose: () => void;
  /** 删掉了这些键：界面上跟着去掉；groups 是这次打开以来每批删除的撤销组号，total 是一共删了多少个 */
  onDeleted: (keys: string[], groups: string[], total: number) => void;
}) {
  const [pattern, setPattern] = useState(props.initial);
  const [preview, setPreview] = useState<{ pattern: string; keys: string[]; more: boolean } | null>(null);
  const [loading, setLoading] = useState(props.initial !== "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** 这次打开以来一共删了多少个 */
  const [deleted, setDeleted] = useState<number | null>(null);
  /** 这次打开以来每批删除的撤销组号（撤销时一起恢复） */
  const groupsRef = useRef<string[]>([]);
  const seq = useRef(0);

  /** 问一次预览。这期间又问了一次的话，先问的那次回来的结果不要了 */
  const ask = (pat: string) => {
    const id = ++seq.current;
    return redisApi.keysPreview(props.connId, pat).then(
      (r) => {
        if (seq.current !== id) return;
        setPreview({ pattern: pat, keys: r.keys, more: r.more });
        setError(null);
        setLoading(false);
      },
      (e) => {
        if (seq.current !== id) return;
        setPreview(null);
        setError(errorMessage(e));
        setLoading(false);
      },
    );
  };
  const run = (pat: string) => {
    // 换了一个模式：上一个模式删了多少那句话收起来（留着的话像是在说这个模式）
    if (preview && pat.trim() !== preview.pattern) {
      setDeleted(null);
      groupsRef.current = [];
    }
    setLoading(true);
    setError(null);
    void ask(pat.trim());
  };
  // 带着模式打开的（「删除此前缀下全部键」、正搜着某个模式）：马上预览
  useEffect(() => {
    if (props.initial !== "") void ask(props.initial);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const remove = async () => {
    if (!preview || preview.keys.length === 0 || busy) return;
    setBusy(true);
    setError(null);
    try {
      const group = newUndoGroup();
      const n = await redisApi.keysDelete(props.connId, preview.keys, group);
      groupsRef.current = [...groupsRef.current, group];
      const total = (deleted ?? 0) + n;
      props.onDeleted(preview.keys, [...groupsRef.current], total);
      setDeleted(total);
      if (preview.more) {
        // 还有没列出来的：接着预览下一批
        setLoading(true);
        await ask(preview.pattern);
      } else {
        setPreview({ pattern: preview.pattern, keys: [], more: false });
      }
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const done = deleted !== null && !loading && preview !== null && preview.keys.length === 0;
  return (
    <Modal
      open
      onOpenChange={(o) => !o && props.onClose()}
      title="按模式批量删除"
      width={520}
      footer={
        <>
          <Button onClick={props.onClose}>{done ? "关闭" : "取消"}</Button>
          {!done && (
            <Button variant="danger" loading={busy} disabled={loading || !preview || preview.keys.length === 0} onClick={() => void remove()}>
              {busy ? "正在删除…" : `删除这 ${preview?.keys.length ?? 0} 个键${preview?.more ? "（先删列出的这些）" : ""}`}
            </Button>
          )}
        </>
      }
    >
      <div data-bulk-delete>
        <Field label="模式" hint="用 SCAN 匹配，不允许空或 *。先预览，确认无误再删除。">
          <span className="flex gap-2">
            <TextInput
              value={pattern}
              onChange={(e) => setPattern(e.target.value)}
              onKeyDown={(e) => {
                if (e.key !== "Enter" || e.nativeEvent.isComposing || e.keyCode === 229) return;
                e.preventDefault();
                if (!busy && !loading) run(pattern);
              }}
              placeholder="如 session:* 或 cache:user:*"
              disabled={busy}
              autoFocus
            />
            <Button disabled={busy || loading} onClick={() => run(pattern)}>
              预览
            </Button>
          </span>
        </Field>
        {error && <FormError className="mb-2 text-[12px]">{error}</FormError>}
        {deleted !== null && (
          <div className="mb-2 rounded bg-green-500/10 px-2 py-1.5 text-[12px] text-green-700" data-bulk-result>
            已删除 {deleted} 个键。{done ? "" : "下面是接着匹配到的，要继续删就再点一次。"}
          </div>
        )}
        {loading && (
          <div className="flex items-center gap-1.5 py-2 text-[12px] text-muted" data-bulk-loading>
            <Loader2 size={12} className="animate-spin" /> 正在找匹配的键…（库大的时候要等一会儿）
          </div>
        )}
        {!loading && preview && !done && (
          <div className="text-[12px]">
            <div className="mb-1 text-muted">
              模式 <span className="font-mono text-fg">{preview.pattern}</span>
              {preview.more ? ` 匹配的键不止这些：先列出 ${preview.keys.length} 个，删掉这一批之后会接着列出下一批` : ` 匹配 ${preview.keys.length} 个键`}
              {props.protectedConn && <span className="ml-2 text-danger">生产环境，请仔细核对</span>}
            </div>
            <div className="selectable max-h-[240px] overflow-auto rounded border border-line bg-panel p-2 font-mono text-[11px]" data-bulk-list>
              {preview.keys.length === 0 ? <span className="text-muted">没有匹配的键</span> : preview.keys.map((k) => <div key={k}>{displayKey(k)}</div>)}
            </div>
          </div>
        )}
      </div>
    </Modal>
  );
}

/** Stream：一行一条，新的在前。自动生成的 ID 前半截是毫秒时间戳，顺手换成时间 */
function StreamRows({ value }: { value: unknown }) {
  const entries = Array.isArray(value) ? value : [];
  const time = (id: string) => {
    const ms = Number(id.split("-")[0]);
    // 自己指定的 ID 不一定是时间：不像毫秒时间戳的不硬换
    if (!Number.isFinite(ms) || ms < 1e11 || ms > 1e14) return "";
    const d = new Date(ms);
    const p = (n: number) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
  };
  return (
    <div className="overflow-x-auto rounded border border-line text-[12px]" data-stream>
      <table className="w-full">
        <thead className="bg-panel text-left text-[11px] text-muted">
          <tr>
            <th className="px-2 py-1 font-normal">ID</th>
            <th className="px-2 py-1 font-normal">时间</th>
            <th className="px-2 py-1 font-normal">内容</th>
          </tr>
        </thead>
        <tbody>
          {entries.map((e, i) => {
            const id = cellStr(Array.isArray(e) ? e[0] : e);
            const fields = Array.isArray(e) ? e[1] : [];
            return (
              <tr key={i} className="border-t border-line align-top">
                <td className="selectable px-2 py-1 font-mono whitespace-nowrap">{id}</td>
                <td className="px-2 py-1 whitespace-nowrap text-muted">{time(id)}</td>
                <td className="selectable px-2 py-1 font-mono break-all">
                  {pairs(fields).map(([k, v], j) => (
                    <div key={j}>
                      <span className="text-muted">{k} = </span>
                      {v}
                    </div>
                  ))}
                </td>
              </tr>
            );
          })}
          {entries.length === 0 && (
            <tr>
              <td colSpan={3} className="px-2 py-2 text-muted">
                空
              </td>
            </tr>
          )}
        </tbody>
      </table>
    </div>
  );
}

/**
 * List 的行：[下标, 值]。下标是它在列表里真实的位置（offset + 第几个）——「修改 / 删除」是按下标做的。
 * 先编好下标再筛选、再倒过来（从尾巴看起时最后一项在最上面），动的才是看到的那一项
 */
function listRows(kv: RedisKeyValue, filter: string, tail: boolean): string[][] {
  const offset = kv.offset ?? 0;
  const word = filter.trim().toLowerCase();
  const rows = asList(kv.value)
    .map((v, i) => [String(offset + i), v])
    .filter((r) => !word || r[1].toLowerCase().includes(word));
  return tail ? rows.reverse() : rows;
}

/** 通用表格：字段 + 值，行内编辑 / 删除 */
const isBinaryCell = (c: string) => c.startsWith('{"$binaryHex"');

function Rows(props: {
  cols: string[];
  rows: string[][];
  /** 有写操作正在做：行上的按钮先不能点（列表是按下标删的，连点两下会删掉两项） */
  busy?: boolean;
  /** 哪一列是名字（Hash 的字段、Set / ZSet 的成员）：行里放的是它的编号，显示时换成给人看的写法（不是文本的写成 \xHH） */
  nameCol?: number;
  onEdit?: (row: string[]) => void;
  onDelete: (row: string[]) => void;
  onCopy?: (row: string[]) => void;
  /** 「解码查看」这一行的值 */
  onDecode?: (row: string[]) => void;
  add: React.ReactNode;
}) {
  const shown = (r: string[], j: number) => (j === props.nameCol ? displayKey(r[j]) : r[j]);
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
                {props.cols.map((_, j) => {
                  const binary = j === props.nameCol && isBinaryKey(r[j]);
                  return (
                    <td
                      key={j}
                      className={`selectable max-w-[420px] truncate px-2 py-1 font-mono ${binary ? "text-amber-800" : ""}`}
                      title={binary ? `${shown(r, j)}\n这个名字不是文本：读不出来的字节写成 \\xHH` : shown(r, j)}
                      data-binary-name={binary || undefined}
                    >
                      {shown(r, j)}
                    </td>
                  );
                })}
                <td className="px-2 py-1 text-right whitespace-nowrap">
                  {props.onDecode && (
                    <button className="mr-2 text-muted hover:text-fg" title="解码查看" onClick={() => props.onDecode!(r)}>
                      <Binary size={12} />
                    </button>
                  )}
                  {/* 二进制的值不能当文本改（会写坏），只能解码查看 */}
                  {props.onEdit && !r.some(isBinaryCell) && (
                    <button className="mr-2 text-muted hover:text-fg disabled:opacity-40" title="修改此项" disabled={props.busy} onClick={() => props.onEdit!(r)}>
                      <Pencil size={12} />
                    </button>
                  )}
                  <button className="text-muted hover:text-danger disabled:opacity-40" title="删除此项" disabled={props.busy} onClick={() => props.onDelete(r)}>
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
  /** 这一层显示的名字 */
  name: string;
  /** 这个节点的身份（React 的 key、展开了哪些都靠它）：各层的 ident 用 ":" 连起来。键名是文本的，它就是到这一层为止的键名 */
  path: string;
  /** 到这一层为止给人看的名字 */
  label: string;
  /** 到这一层为止真正的前缀；有哪一层的名字不是文本（显示的是换过写法的）就是 null——按前缀新建 / 批量删除用不了 */
  prefix: string | null;
  children: Node[];
  /** 到这个节点为止本身就是完整的键（键的编号） */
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

/** 按名字排：数字按大小（user:2 在 user:10 前面） */
const byName = new Intl.Collator(undefined, { numeric: true });

function buildTree(keys: string[]): Node[] {
  const roots: Node[] = [];
  // 每一层按身份建个索引：键多的时候（几万个平铺的键）不用每次都从头找
  const index = new Map<Node[], Map<string, Node>>();
  const find = (list: Node[], ident: string, make: () => Node): Node => {
    let names = index.get(list);
    if (!names) {
      names = new Map();
      index.set(list, names);
    }
    let n = names.get(ident);
    if (!n) {
      n = make();
      names.set(ident, n);
      list.push(n);
    }
    return n;
  };
  for (const key of keys) {
    // 名字不是文本的键按字节分段，每一段显示成 \xHH 的写法；文本的键和原来一样按 ":" 分
    const parts = keyParts(key);
    let list = roots;
    let path = "";
    let label = "";
    let prefix: string | null = "";
    let node: Node | undefined;
    for (let i = 0; i < parts.length; i++) {
      const p = parts[i];
      path = i === 0 ? p.ident : `${path}:${p.ident}`;
      label = i === 0 ? p.name : `${label}:${p.name}`;
      prefix = prefix !== null && p.plain ? (i === 0 ? p.name : `${prefix}:${p.name}`) : null;
      const here = { path, label, prefix };
      node = find(list, p.ident, () => ({ name: p.name, children: [], ...here }));
      list = node.children;
    }
    if (node) node.leaf = key;
  }
  // 排好序：带着下一层的前缀在前，然后是键；各自按名字排。
  // 原来是服务器扫出来的顺序（等于乱的），前缀和键混在一起，找一个键要从头看到尾
  const sort = (list: Node[]) => {
    list.sort((a, b) => Number(b.children.length > 0) - Number(a.children.length > 0) || byName.compare(a.name, b.name));
    list.forEach((n) => sort(n.children));
  };
  sort(roots);
  return roots;
}
