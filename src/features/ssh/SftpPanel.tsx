import * as ContextMenu from "@radix-ui/react-context-menu";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import {
  ArrowUp,
  Crosshair,
  File as FileIcon,
  FileSymlink,
  Folder,
  FolderPlus,
  Home,
  Link2,
  MoreHorizontal,
  RefreshCw,
  RotateCw,
  Upload,
  X,
} from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";

import { Button, ConfirmDialog, Field, FormError, Modal, PromptDialog, TextInput } from "../../components/ui";
import { copyText } from "../../lib/clipboard";
import { errorMessage, sftpApi, type OnExists, type SftpEntry } from "../../lib/ipc";
import { isMac } from "../../lib/shortcuts";
import { paneOf, useTransfers, type Transfer } from "../../stores/transfers";

const menuCls = "min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls =
  "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

// 2026-12-29 用户要求：目标已存在时默认「自动改名」，**不再提供「覆盖」**（传错一个文件就把服务器上的原文件换掉了，太危险）。
// 要换掉服务器上的文件：先在列表里删掉 / 改名旧的，再上传。
// 续传只比文件大小：目标比源小就从断的地方接着传，一样大或更大就跳过。
// 文件内容改过的时候用它，要么被跳过（没传上去）、要么新文件的后半截接在旧文件后面（传坏了）
const ON_EXISTS: { value: OnExists; label: string }[] = [
  { value: "rename", label: "自动改名" },
  { value: "skip", label: "跳过" },
  { value: "resume", label: "续传（只比文件大小）" },
];
const ON_EXISTS_KEY = "qimen.sftp.onExists";
/** 读记住的选择：以前存过「覆盖」的（或者认不出来的）一律当成「自动改名」 */
const loadOnExists = (): OnExists => {
  const v = localStorage.getItem(ON_EXISTS_KEY);
  return v === "skip" || v === "resume" || v === "rename" ? v : "rename";
};
const COLS_KEY = "qimen.sftp.cols";
const SORT_KEY = "qimen.sftp.sort";

/** 列表按什么排（文件夹总在前面）。点表头换；再点一次反过来 */
type SortBy = "name" | "time" | "size";
type Sort = { by: SortBy; desc: boolean };
/** 第一次点某一列时的方向：名称从 A 起；时间新的在前、大小大的在前（找「刚改过的」「最占地方的」用） */
const firstDesc = (by: SortBy) => by !== "name";
function loadSort(): Sort {
  try {
    const v = JSON.parse(localStorage.getItem(SORT_KEY) ?? "") as Partial<Sort>;
    if ((v.by === "name" || v.by === "time" || v.by === "size") && typeof v.desc === "boolean") return { by: v.by, desc: v.desc };
  } catch {
    // 没存过
  }
  return { by: "name", desc: false };
}

/**
 * 每个窗格上次停在哪个目录。面板收起再打开（面板是重新画的）、断线重连（会话换了）之后回到原来的目录，
 * 不用每次都从主目录重新点进去。只在这次运行期间记着
 */
const lastPaths = new Map<string, string>();

/** 列宽（px）：大小 / 时间 / 权限；名称列占剩余宽度 */
type ColWidths = { size: number; time: number; mode: number };
const DEFAULT_COLS: ColWidths = { size: 48, time: 80, mode: 72 };
const COL_MIN: ColWidths = { size: 0, time: 0, mode: 0 };
const COL_MAX = 240;
/** 名称列至少保留这么宽；不够时从右往左自动收起列（面板拉宽后自动恢复） */
const NAME_MIN = 100;
const COL_ORDER: (keyof ColWidths)[] = ["size", "time", "mode"];
/** 行内固定开销：左右 padding 8+8、图标列 16 */
const ROW_FIXED = 32;
const GAP = 6;

function loadCols(): ColWidths {
  try {
    const v = JSON.parse(localStorage.getItem(COLS_KEY) ?? "");
    const num = (x: unknown, d: number) => (typeof x === "number" && x >= 0 && x <= COL_MAX ? x : d);
    return { size: num(v?.size, DEFAULT_COLS.size), time: num(v?.time, DEFAULT_COLS.time), mode: num(v?.mode, DEFAULT_COLS.mode) };
  } catch {
    return DEFAULT_COLS;
  }
}

export function formatSize(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}

/** 列表里显示的时间：当年省略年份；跨年只显示 "YY-MM-DD"，避免一行放不下折成两行（完整时间见悬停提示） */
function formatTime(ts: number | null, full = false): string {
  if (!ts) return "";
  const d = new Date(ts * 1000);
  const pad = (x: number) => String(x).padStart(2, "0");
  const md = `${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
  const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  if (full) return `${d.getFullYear()}-${md} ${hm}`;
  const sameYear = d.getFullYear() === new Date().getFullYear();
  return sameYear ? `${md} ${hm}` : `${String(d.getFullYear()).slice(2)}-${md}`;
}

export function formatMode(mode: number): string {
  const bits = "rwxrwxrwx";
  let s = "";
  for (let i = 0; i < 9; i++) s += mode & (1 << (8 - i)) ? bits[i] : "-";
  return s;
}

function parentOf(p: string): string {
  if (p === "/" || !p) return "/";
  const i = p.replace(/\/+$/, "").lastIndexOf("/");
  return i <= 0 ? "/" : p.slice(0, i);
}

function joinPath(dir: string, name: string): string {
  return dir.endsWith("/") ? dir + name : `${dir}/${name}`;
}

function baseName(p: string): string {
  return p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? p;
}

export interface SftpPanelProps {
  sessionId: string;
  connected: boolean;
  /** 终端上报的当前目录（OSC 7）；跟随开启时切换到这里 */
  shellCwd: string | null;
  onClose: () => void;
}

type Dialog =
  | { type: "mkdir" }
  | { type: "rename"; entry: SftpEntry }
  | { type: "delete"; entries: SftpEntry[] }
  | { type: "chmod"; entry: SftpEntry };

export function SftpPanel({ sessionId, connected, shellCwd, onClose }: SftpPanelProps) {
  const [path, setPath] = useState<string>("");
  const [pathInput, setPathInput] = useState("");
  const [entries, setEntries] = useState<SftpEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  /** 键盘走到的那一行（路径）。列表拿着键盘焦点时这一行有个框 */
  const [cursor, setCursor] = useState<string | null>(null);
  /** 按住 Shift 连着选时的起点 */
  const anchor = useRef<string | null>(null);
  const [listFocused, setListFocused] = useState(false);
  /** 在列表里直接打字找文件：打过的几个字、最后一次按键的时间 */
  const typed = useRef({ text: "", at: 0 });
  const rowId = useId();
  const [follow, setFollow] = useState(() => localStorage.getItem("qimen.sftp.follow") !== "0");
  const [showHidden, setShowHidden] = useState(() => localStorage.getItem("qimen.sftp.hidden") === "1");
  const showHiddenRef = useRef(showHidden);
  useEffect(() => {
    showHiddenRef.current = showHidden;
  }, [showHidden]);
  // 没选过时默认「自动改名」：不会动服务器上已有的文件。没有「覆盖」这一项（见 ON_EXISTS 上面的说明）
  const [onExists, setOnExists] = useState<OnExists>(loadOnExists);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  /** 有文件从系统拖到面板上方；dropDir 是落点目录（悬停某个文件夹行时是那个文件夹） */
  const [dropActive, setDropActive] = useState(false);
  const [dropDir, setDropDir] = useState<string | null>(null);
  const [syncing, setSyncing] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const [cols, setCols] = useState<ColWidths>(loadCols);
  const [sort, setSort] = useState<Sort>(loadSort);
  const sortBy = (by: SortBy) =>
    setSort((old) => {
      const next = old.by === by ? { by, desc: !old.desc } : { by, desc: firstDesc(by) };
      localStorage.setItem(SORT_KEY, JSON.stringify(next));
      return next;
    });
  /** 显示 / 收起一列（列被拖到最窄会收起来，表头也跟着没了：从「更多」里能再打开） */
  const toggleCol = (key: keyof ColWidths, on: boolean) =>
    setCols((old) => {
      const next = { ...old, [key]: on ? DEFAULT_COLS[key] : 0 };
      localStorage.setItem(COLS_KEY, JSON.stringify(next));
      return next;
    });
  const toggleHidden = (on: boolean) => {
    setShowHidden(on);
    localStorage.setItem("qimen.sftp.hidden", on ? "1" : "0");
  };
  const [panelWidth, setPanelWidth] = useState(0);
  useEffect(() => {
    const el = rootRef.current;
    if (!el) return;
    const ro = new ResizeObserver(([entry]) => setPanelWidth(entry.contentRect.width));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  /** 实际显示的列：用户设为 0 的不显示；面板太窄时从右往左自动收起，保证名称列 ≥ NAME_MIN */
  const shown = useMemo(() => {
    const visible = new Set(COL_ORDER.filter((k) => cols[k] > 0));
    if (panelWidth > 0) {
      const nameWidth = () => panelWidth - ROW_FIXED - GAP * visible.size - [...visible].reduce((a, k) => a + cols[k], 0);
      for (const k of [...COL_ORDER].reverse()) {
        if (nameWidth() >= NAME_MIN) break;
        visible.delete(k);
      }
    }
    return visible;
  }, [cols, panelWidth]);
  // 名称列 minmax(0,1fr)：面板再窄网格也不会撑出面板（否则最后一列会压到终端上）
  const gridCols = useMemo(() => {
    const parts = ["16px", "minmax(0,1fr)"];
    for (const k of COL_ORDER) if (shown.has(k)) parts.push(`${cols[k]}px`);
    return parts.join(" ");
  }, [cols, shown]);
  const startColResize = (key: keyof ColWidths) => (e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const startX = e.clientX;
    const startW = cols[key];
    // 拖宽的上限：名称列不能被挤到 NAME_MIN 以下
    const others = [...shown].filter((k) => k !== key).reduce((a, k) => a + cols[k], 0);
    const room = panelWidth > 0 ? panelWidth - ROW_FIXED - GAP * shown.size - others - NAME_MIN : COL_MAX;
    let next = cols;
    const onMove = (ev: MouseEvent) => {
      // 拖动表头右缘：向右拉大该列（名称列相应缩小）
      const w = Math.min(COL_MAX, Math.max(room, startW), Math.max(COL_MIN[key], startW + ev.clientX - startX));
      next = { ...next, [key]: w < 24 ? 0 : w };
      setCols(next);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      localStorage.setItem(COLS_KEY, JSON.stringify(next));
    };
    document.body.style.cursor = "col-resize";
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };
  const listRef = useRef<HTMLDivElement>(null);
  // 选择器必须返回稳定引用（filter 每次都是新数组会导致无限重渲染），所以先取全部再 useMemo
  const allTransfers = useTransfers((s) => s.items);
  // 按窗格认，不按会话认：断线重连后会话换了，断线之前没传完的那几条还得看得到（好重试）
  const pane = paneOf(sessionId);
  const transfers = useMemo(() => allTransfers.filter((t) => paneOf(t.sessionId) === pane), [allTransfers, pane]);
  const { enqueue, cancel, remove, clearFinished, onFinished } = useTransfers();

  const pathRef = useRef(path);
  /** 第几次读目录：只认最后发起的那一次 */
  const loadSeq = useRef(0);
  /** 读一个目录。读成了返回 true（被后来的一次顶掉也算），读不了返回 false 并把原因显示出来 */
  const load = useCallback(
    async (p: string): Promise<boolean> => {
      const mine = ++loadSeq.current;
      setLoading(true);
      setError(null);
      try {
        const l = await sftpApi.list(sessionId, p);
        // 等的工夫里又去了别的目录：以后发起的那次为准（原来慢的那次晚回来，会把人拉回它那个目录）
        if (loadSeq.current !== mine) return true;
        const from = pathRef.current;
        const moved = l.path !== from;
        pathRef.current = l.path;
        lastPaths.set(paneOf(sessionId), l.path);
        setPath(l.path);
        setPathInput(l.path);
        setEntries(l.entries);
        if (moved) {
          // 回到上一级：选中刚才出来的那个文件夹（接着按 ↓ ↑ 就从它那里走；它没显示出来——隐藏的——就不选）
          const back = parentOf(from) === l.path && l.entries.some((e) => e.path === from) && (showHiddenRef.current || !baseName(from).startsWith(".")) ? from : null;
          setSelected(new Set(back ? [back] : []));
          setCursor(back);
          anchor.current = back;
          if (!back) listRef.current?.scrollTo(0, 0);
        } else {
          // 还是这个目录（刷新、传完一个文件、改名 / 删除之后）：滚到哪、选着什么都留着，只去掉已经不在了的。
          // 原来每次都跳回第一行、清空选中——目录长的时候，批量上传期间列表在手底下一直跳
          const still = new Set(l.entries.map((e) => e.path));
          setSelected((prev) => ([...prev].every((x) => still.has(x)) ? prev : new Set([...prev].filter((x) => still.has(x)))));
        }
        return true;
      } catch (e) {
        if (loadSeq.current === mine) setError(errorMessage(e));
        return false;
      } finally {
        if (loadSeq.current === mine) setLoading(false);
      }
    },
    [sessionId],
  );

  // 连接后：先回这个窗格上次停着的目录；没有（或者那个目录已经不在了）就进主目录
  useEffect(() => {
    if (!connected) return;
    let alive = true;
    void (async () => {
      const last = lastPaths.get(paneOf(sessionId));
      if (last && (await load(last))) return;
      if (!alive) return;
      try {
        const h = await sftpApi.home(sessionId);
        if (alive) await load(h);
      } catch (e) {
        if (alive) setError(errorMessage(e));
      }
    })();
    return () => {
      alive = false;
    };
  }, [connected, sessionId, load]);

  // 跟随终端目录（shell 上报的目录变化属于外部事件，在回调里加载）
  useEffect(() => {
    pathRef.current = path;
  }, [path]);
  useEffect(() => {
    if (!follow || !shellCwd || !connected || shellCwd === pathRef.current) return;
    const id = setTimeout(() => load(shellCwd), 0);
    return () => clearTimeout(id);
  }, [shellCwd, follow, connected, load]);

  const uploadPaths = useCallback(
    (paths: string[], into?: string) => {
      const dir = into ?? pathRef.current;
      for (const p of paths) enqueue({ sessionId, direction: "upload", local: p, remote: joinPath(dir, baseName(p)), onExists });
    },
    [enqueue, sessionId, onExists],
  );

  // 传输结束后刷新当前目录
  useEffect(
    () =>
      onFinished((t) => {
        if (t.sessionId === sessionId && t.status === "done" && t.direction === "upload") load(path);
      }),
    [onFinished, sessionId, load, path],
  );

  // 从 Finder / 资源管理器拖入：wry 在 macOS 上给的是逻辑坐标，Windows 上可能是物理像素，
  // 两种换算都试一次，命中面板即为有效落点。
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    const hit = (pos: { x: number; y: number }): { inPanel: boolean; dir: string } => {
      const dpr = window.devicePixelRatio || 1;
      for (const [x, y] of [[pos.x, pos.y], [pos.x / dpr, pos.y / dpr]]) {
        const el = document.elementFromPoint(x, y);
        if (!el || !rootRef.current?.contains(el)) continue;
        // 落在某个子文件夹行上 → 上传进这个文件夹
        const row = (el as HTMLElement).closest<HTMLElement>("[data-drop-path]");
        return { inPanel: true, dir: row?.dataset.dropPath || pathRef.current };
      }
      return { inPanel: false, dir: pathRef.current };
    };
    import("@tauri-apps/api/webview")
      .then(({ getCurrentWebview }) =>
        getCurrentWebview().onDragDropEvent((e) => {
          if (e.payload.type === "leave") {
            setDropActive(false);
            setDropDir(null);
          } else if (e.payload.type === "enter" || e.payload.type === "over") {
            const h = hit(e.payload.position);
            setDropActive(h.inPanel);
            setDropDir(h.inPanel ? h.dir : null);
          } else if (e.payload.type === "drop") {
            setDropActive(false);
            setDropDir(null);
            const h = hit(e.payload.position);
            if (h.inPanel && connected) uploadPaths(e.payload.paths, h.dir);
          }
        }),
      )
      .then((u) => (cancelled ? u() : (unlisten = u)))
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [connected, uploadPaths]);

  const pickUpload = async (directory: boolean) => {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const r = await open({ multiple: true, directory, title: directory ? "选择要上传的文件夹" : "选择要上传的文件" }).catch(() => null);
    if (!r) return;
    uploadPaths(Array.isArray(r) ? r : [r]);
  };

  const download = async (items: SftpEntry[]) => {
    const dlg = await import("@tauri-apps/plugin-dialog");
    const pathApi = await import("@tauri-apps/api/path");
    const downloads = await pathApi.downloadDir().catch(() => undefined);
    if (items.length === 1 && items[0].kind === "file") {
      const target = await dlg
        .save({ title: "保存到", defaultPath: downloads ? await pathApi.join(downloads, items[0].name) : items[0].name })
        .catch(() => null);
      // 系统保存框已确认覆盖
      if (target) enqueue({ sessionId, direction: "download", local: target, remote: items[0].path, onExists: "overwrite" });
      return;
    }
    const dir = await dlg.open({ directory: true, multiple: false, title: "下载到文件夹", defaultPath: downloads }).catch(() => null);
    if (typeof dir !== "string") return;
    // 名字是服务器给的。拼出来的路径必须正好是「这个文件夹里的一项」：名字里带路径分隔符（Windows 上反斜杠也算）、
    // 或者是 .. 的，会落到选的文件夹外面去（被人动过手脚的服务器可以给出这样的名字）。这样的不下载，说清是哪个
    const base = await pathApi.join(dir);
    const odd: string[] = [];
    for (const it of items) {
      const local = await pathApi.join(dir, it.name);
      const parent = await pathApi.dirname(local).catch(() => "");
      if (parent !== base) {
        odd.push(it.name);
        continue;
      }
      enqueue({ sessionId, direction: "download", local, remote: it.path, onExists });
    }
    if (odd.length) setError(`没有下载 ${odd.map((n) => `「${n}」`).join("、")}：这个名字不能直接当成本机的文件名（里面有路径分隔符，或者是 ..），照着它保存会写到你选的文件夹外面去`);
  };

  const syncToShell = async () => {
    setSyncing(true);
    try {
      const cwd = await sftpApi.detectCwd(sessionId);
      if (cwd) await load(cwd);
      else setError("无法获取终端目录（仅支持 Linux 服务器，且需与登录用户相同），请手动输入路径");
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSyncing(false);
    }
  };

  const visible = useMemo(() => {
    const list = showHidden ? entries : entries.filter((e) => !e.name.startsWith("."));
    const isDir = (e: SftpEntry) => e.kind === "dir" || !!e.linkIsDir;
    const byName = (a: SftpEntry, b: SftpEntry) => a.name.localeCompare(b.name, "zh-Hans-CN", { numeric: true, sensitivity: "base" });
    // 文件夹没有「大小」可比：按大小排时文件夹之间还是按名字
    const key = (a: SftpEntry, b: SftpEntry) => (sort.by === "time" ? (a.mtime ?? 0) - (b.mtime ?? 0) : sort.by === "size" ? (isDir(a) && isDir(b) ? 0 : a.size - b.size) : byName(a, b));
    return [...list].sort((a, b) => (isDir(a) ? 0 : 1) - (isDir(b) ? 0 : 1) || (sort.desc ? -key(a, b) : key(a, b)) || byName(a, b));
  }, [entries, showHidden, sort]);
  /** 没显示出来的隐藏文件有几个 */
  const hiddenCount = showHidden ? 0 : entries.length - visible.length;

  const selectedEntries = visible.filter((e) => selected.has(e.path));

  const onRowClick = (e: React.MouseEvent, entry: SftpEntry, index: number) => {
    const mod = e.metaKey || e.ctrlKey;
    setCursor(entry.path);
    const start = anchor.current;
    if (!e.shiftKey) anchor.current = entry.path;
    setSelected((prev) => {
      const next = new Set(mod ? prev : []);
      if (e.shiftKey && prev.size) {
        const at = start ? visible.findIndex((x) => x.path === start) : -1;
        const anchorIdx = at >= 0 ? at : visible.findIndex((x) => prev.has(x.path));
        const [a, b] = [Math.min(anchorIdx, index), Math.max(anchorIdx, index)];
        for (let i = a; i <= b; i++) next.add(visible[i].path);
      } else if (mod && prev.has(entry.path)) next.delete(entry.path);
      else next.add(entry.path);
      return next;
    });
  };

  const enter = (entry: SftpEntry) => {
    if (entry.kind === "dir" || entry.linkIsDir) load(entry.path);
    else download([entry]);
  };

  /**
   * 行上的对话框（改名 / 删除 / 权限）关掉之后把键盘还给列表：
   * Radix 的对话框只会把焦点还给「触发它的按钮」，这几个是从行上（键盘、右键菜单）开出来的，关掉后焦点哪儿都不在
   */
  const closeRowDialog = () => {
    setDialog(null);
    requestAnimationFrame(() => listRef.current?.focus({ preventScroll: true }));
  };

  // 键盘走到的那一行滚进看得见的地方
  useEffect(() => {
    if (cursor) listRef.current?.querySelector('[data-cursor="true"]')?.scrollIntoView({ block: "nearest" });
  }, [cursor]);

  /** 键盘走到第几行。extend = 按着 Shift：从起点到这一行都选上 */
  const moveTo = (index: number, extend: boolean) => {
    if (visible.length === 0) return;
    const i = Math.max(0, Math.min(visible.length - 1, index));
    const target = visible[i].path;
    setCursor(target);
    if (extend) {
      const start = visible.findIndex((x) => x.path === (anchor.current ?? cursor));
      const from = start < 0 ? i : start;
      if (start < 0) anchor.current = target;
      setSelected(new Set(visible.slice(Math.min(from, i), Math.max(from, i) + 1).map((x) => x.path)));
    } else {
      anchor.current = target;
      setSelected(new Set([target]));
    }
  };

  /**
   * 列表的键盘操作（原来这个列表只能拿鼠标点）：
   * ↑ ↓ / PageUp / PageDown / Home / End 走行（按着 Shift 连着选），回车 = 双击（进文件夹 / 下载文件），
   * 退格 / ⌘↑ 回上一级，Delete / ⌘⌫ 删除，F2 改名，F5 刷新，⌘A 全选，Esc 不选了，直接打字跳到名字以这几个字开头的那一项
   */
  const onListKey = (e: React.KeyboardEvent<HTMLDivElement>) => {
    // 只管焦点在列表本身上的时候（里面的按钮自己处理自己的键）；输入法正在选字的不算
    if (e.target !== e.currentTarget || e.nativeEvent.isComposing || e.keyCode === 229) return;
    const mod = e.metaKey || e.ctrlKey;
    const at = cursor ? visible.findIndex((x) => x.path === cursor) : -1;
    const cur = at >= 0 ? visible[at] : null;
    const page = Math.max(1, Math.floor((listRef.current?.clientHeight ?? 240) / 24) - 1);
    const up = () => path !== "/" && void load(parentOf(path));
    /** 删除 / 下载这类动的是选中的那几项；没有选中的就是光标所在的那一项 */
    const targets = selectedEntries.length ? selectedEntries : cur ? [cur] : [];
    if (mod && e.key.toLowerCase() === "a") {
      setSelected(new Set(visible.map((x) => x.path)));
    } else if (e.key === "ArrowUp" && (mod || e.altKey)) {
      up();
    } else if (e.key === "Backspace" && mod) {
      if (targets.length === 0) return;
      setDialog({ type: "delete", entries: targets });
    } else if (mod || e.altKey) {
      return;
    } else if (e.key === "ArrowDown") moveTo(at + 1, e.shiftKey);
    else if (e.key === "ArrowUp") moveTo(at < 0 ? visible.length - 1 : at - 1, e.shiftKey);
    else if (e.key === "PageDown") moveTo(Math.max(at, 0) + page, e.shiftKey);
    else if (e.key === "PageUp") moveTo(Math.max(at, 0) - page, e.shiftKey);
    else if (e.key === "Home") moveTo(0, e.shiftKey);
    else if (e.key === "End") moveTo(visible.length - 1, e.shiftKey);
    else if (e.key === "Enter") {
      if (!cur) return;
      enter(cur);
    } else if (e.key === "Backspace") up();
    else if (e.key === "Delete") {
      if (targets.length === 0) return;
      setDialog({ type: "delete", entries: targets });
    } else if (e.key === "F2") {
      if (!cur) return;
      setDialog({ type: "rename", entry: cur });
    } else if (e.key === "F5") void load(path);
    else if (e.key === "Escape") {
      if (selected.size === 0) return;
      setSelected(new Set());
    } else {
      // 直接打字：跳到名字以这几个字开头的那一项（停 0.7 秒重新算）；同一个字连着按，在以它开头的几项之间轮着走
      const t = typed.current;
      const now = Date.now();
      if (e.key.length !== 1 || (e.key === " " && (t.text === "" || now - t.at > 700))) return;
      t.text = now - t.at > 700 ? e.key : t.text + e.key;
      t.at = now;
      const text = t.text.toLowerCase();
      const same = [...text].every((c) => c === text[0]);
      const prefix = same ? text[0] : text;
      const start = same ? at + 1 : Math.max(at, 0);
      const hit = [...visible.slice(start), ...visible.slice(0, start)].find((x) => x.name.toLowerCase().startsWith(prefix));
      if (hit) moveTo(visible.indexOf(hit), false);
    }
    e.preventDefault();
  };

  const copyPath = (p: string) => void copyText(p);

  const toolbarBtn = "rounded p-1 text-muted hover:bg-hover disabled:opacity-40";

  return (
    <div ref={rootRef} className={`relative flex h-full flex-col border-r border-line bg-panel text-[12px] ${dropActive ? "ring-2 ring-accent ring-inset" : ""}`}>
      <div className="flex h-7 shrink-0 items-center gap-0.5 border-b border-line px-1">
        <button className={toolbarBtn} title="上一级" disabled={!connected || path === "/"} onClick={() => load(parentOf(path))}>
          <ArrowUp size={14} />
        </button>
        <button className={toolbarBtn} title="主目录" disabled={!connected} onClick={() => sftpApi.home(sessionId).then(load).catch((e) => setError(errorMessage(e)))}>
          <Home size={14} />
        </button>
        <button className={toolbarBtn} title="刷新" disabled={!connected} onClick={() => load(path)}>
          <RefreshCw size={14} className={loading ? "animate-spin" : ""} />
        </button>
        <button className={toolbarBtn} title="新建文件夹" disabled={!connected} onClick={() => setDialog({ type: "mkdir" })}>
          <FolderPlus size={14} />
        </button>
        <button className={toolbarBtn} title="上传文件…（也可直接拖入）" disabled={!connected} onClick={() => pickUpload(false)}>
          <Upload size={14} />
        </button>
        <button
          className={`${toolbarBtn} ${follow ? (shellCwd || !connected ? "text-accent" : "text-accent/50") : ""}`}
          title={
            !follow
              ? "跟随终端目录：shell 上报目录时自动切换（点击开启）"
              : shellCwd || !connected
                ? "正在跟随终端目录（点击关闭）"
                : "跟随开着，但终端还没有上报过当前目录（这台服务器的 shell 没有配置上报的话不会跟着走）。可以点右边那个准星按钮，直接读一次终端现在所在的目录。点击关闭跟随"
          }
          aria-pressed={follow}
          onClick={() =>
            setFollow((v) => {
              localStorage.setItem("qimen.sftp.follow", v ? "0" : "1");
              return !v;
            })
          }
        >
          <Link2 size={14} />
        </button>
        <button className={toolbarBtn} title="同步到终端当前目录（不向终端发送任何命令）" disabled={!connected || syncing} onClick={syncToShell}>
          <Crosshair size={14} className={syncing ? "animate-pulse" : ""} />
        </button>
        {/* 上传文件夹、显示隐藏文件原来只在「列表空白处的右键菜单」里：目录里的文件占满了面板就没有空白处可点 */}
        <DropdownMenu.Root>
          <DropdownMenu.Trigger asChild>
            <button className={toolbarBtn} title="更多：上传文件夹、显示隐藏文件、显示哪几列、怎么排序" aria-label="更多">
              <MoreHorizontal size={14} />
            </button>
          </DropdownMenu.Trigger>
          <DropdownMenu.Portal>
            <DropdownMenu.Content className={`z-50 ${menuCls}`} align="start" sideOffset={4} data-sftp-more>
              <DropdownMenu.Item className={`${itemCls} data-[disabled]:opacity-40`} disabled={!connected} onSelect={() => pickUpload(true)}>
                上传文件夹…
              </DropdownMenu.Item>
              <DropdownMenu.CheckboxItem className={itemCls} checked={showHidden} onCheckedChange={(v) => toggleHidden(!!v)}>
                <span className="w-3">{showHidden && "✓"}</span>
                显示隐藏文件
              </DropdownMenu.CheckboxItem>
              <DropdownMenu.Separator className="my-1 h-px bg-line" />
              <DropdownMenu.Label className="px-2 py-0.5 text-[11px] text-muted">显示哪几列</DropdownMenu.Label>
              {COL_ORDER.map((k) => (
                <DropdownMenu.CheckboxItem key={k} className={itemCls} checked={cols[k] > 0} onCheckedChange={(v) => toggleCol(k, !!v)}>
                  <span className="w-3">{cols[k] > 0 && "✓"}</span>
                  {COL_LABEL[k]}
                </DropdownMenu.CheckboxItem>
              ))}
              <DropdownMenu.Separator className="my-1 h-px bg-line" />
              <DropdownMenu.Label className="px-2 py-0.5 text-[11px] text-muted">排序（也可以点表头）</DropdownMenu.Label>
              {(["name", "time", "size"] as SortBy[]).map((by) => (
                <DropdownMenu.Item key={by} className={itemCls} onSelect={() => sortBy(by)}>
                  <span className="w-3">{sort.by === by && (sort.desc ? "↓" : "↑")}</span>
                  {by === "name" ? "按名称" : by === "time" ? "按修改时间" : "按大小"}
                </DropdownMenu.Item>
              ))}
              <DropdownMenu.Separator className="my-1 h-px bg-line" />
              <DropdownMenu.Label className="max-w-[230px] px-2 py-0.5 text-[11px] leading-relaxed text-muted" data-sftp-keys>
                键盘：点一下列表后，↑ ↓ 走行（按着 Shift 连着选），回车打开，退格回上一级，{isMac ? "⌘⌫" : "Delete"} 删除，F2 改名，直接打字找文件
              </DropdownMenu.Label>
            </DropdownMenu.Content>
          </DropdownMenu.Portal>
        </DropdownMenu.Root>
        <span className="flex-1" />
        <button className={toolbarBtn} title="关闭文件面板" onClick={onClose}>
          <X size={14} />
        </button>
      </div>

      <form
        className="flex shrink-0 border-b border-line px-1 py-1"
        onSubmit={(e) => {
          e.preventDefault();
          if (pathInput.trim()) load(pathInput.trim());
        }}
      >
        <input
          value={pathInput}
          onChange={(e) => setPathInput(e.target.value)}
          spellCheck={false}
          disabled={!connected}
          placeholder={connected ? "/path" : "连接后可用"}
          className="selectable h-6 w-full rounded border border-line bg-bg px-2 font-mono text-[11px] outline-none focus:border-accent"
        />
      </form>

      {/* 表头：拖动列右缘调宽；拖到最窄即隐藏该列 */}
      <div
        className="grid h-[20px] shrink-0 items-center gap-1.5 overflow-hidden border-b border-line px-2 text-[10px] text-muted select-none"
        style={{ gridTemplateColumns: gridCols }}
        role="row"
        aria-label="列标题"
      >
        <span />
        <SortLabel label="名称" sort={sort} by="name" onSort={sortBy} />
        {shown.has("size") && <ColHeader label="大小" align="right" onResize={startColResize("size")} sort={sort} by="size" onSort={sortBy} />}
        {shown.has("time") && <ColHeader label="修改时间" align="right" onResize={startColResize("time")} sort={sort} by="time" onSort={sortBy} />}
        {shown.has("mode") && <ColHeader label="权限" onResize={startColResize("mode")} />}
      </div>
      {/* 读不了目录这类报错：固定在列表上方（原来是列表里的第一行，往下翻着的时候双击一个进不去的文件夹，看着像没反应） */}
      {error && (
        <div className="flex shrink-0 items-start gap-1 border-b border-line bg-red-500/10 px-2 py-1 text-danger" role="alert" data-sftp-error>
          <span className="selectable min-w-0 flex-1 break-all">{error}</span>
          <button className="shrink-0 rounded p-1 hover:bg-danger/10" title="知道了" aria-label="知道了" onClick={() => setError(null)}>
            <X size={11} />
          </button>
        </div>
      )}

      <ContextMenu.Root>
        <ContextMenu.Trigger asChild>
          <div
            ref={listRef}
            className="min-h-0 flex-1 overflow-auto outline-none focus-visible:ring-1 focus-visible:ring-accent/50 focus-visible:ring-inset"
            role="listbox"
            aria-multiselectable
            aria-label="远程文件"
            // 能拿键盘焦点（整个列表只占一个 Tab 位置）；data-own-keys：终端不把焦点抢回去
            tabIndex={0}
            data-own-keys
            aria-activedescendant={cursor ? `${rowId}-${visible.findIndex((x) => x.path === cursor)}` : undefined}
            onKeyDown={onListKey}
            onFocus={() => setListFocused(true)}
            onBlur={() => setListFocused(false)}
            onClick={(e) => e.target === e.currentTarget && setSelected(new Set())}
          >
            {connected && !loading && visible.length === 0 && (
              <div className="px-2 py-3 text-center text-muted" data-sftp-empty>
                {hiddenCount > 0 ? (
                  // 只有隐藏文件的目录不能说是「空目录」
                  <>
                    这里只有隐藏文件（{hiddenCount} 个）。
                    <button className="text-accent hover:underline" onClick={() => toggleHidden(true)}>
                      显示隐藏文件
                    </button>
                  </>
                ) : (
                  !error && "空目录"
                )}
              </div>
            )}
            {visible.map((entry, i) => (
              <ContextMenu.Root key={entry.path}>
                <ContextMenu.Trigger asChild>
                  <div
                    role="option"
                    id={`${rowId}-${i}`}
                    aria-selected={selected.has(entry.path)}
                    data-cursor={cursor === entry.path}
                    data-drop-path={entry.kind === "dir" || entry.linkIsDir ? entry.path : undefined}
                    title={`${entry.path}${entry.linkTarget ? " → " + entry.linkTarget : ""}\n${formatMode(entry.mode)}  ${entry.owner ?? ""}:${entry.group ?? ""}`}
                    className={`grid h-[24px] cursor-default items-center gap-1.5 overflow-hidden px-2 ${
                      selected.has(entry.path) ? "bg-selected" : "hover:bg-hover"
                    } ${dropDir && dropDir === entry.path ? "bg-accent/20 ring-1 ring-accent ring-inset" : listFocused && cursor === entry.path ? "ring-1 ring-accent/60 ring-inset" : ""}`}
                    style={{ gridTemplateColumns: gridCols }}
                    onClick={(e) => onRowClick(e, entry, i)}
                    onDoubleClick={() => enter(entry)}
                    onContextMenu={() => !selected.has(entry.path) && setSelected(new Set([entry.path]))}
                  >
                    {entry.kind === "dir" || entry.linkIsDir ? (
                      <Folder size={14} className="text-amber-500" />
                    ) : entry.kind === "symlink" ? (
                      <FileSymlink size={14} className="text-muted" />
                    ) : (
                      <FileIcon size={14} className="text-muted" />
                    )}
                    <span className="selectable min-w-0 truncate">{entry.name}</span>
                    {shown.has("size") && (
                      <span className="truncate text-right font-mono text-[11px] whitespace-nowrap text-muted">
                        {entry.kind === "file" || (entry.kind === "symlink" && !entry.linkIsDir) ? formatSize(entry.size) : ""}
                      </span>
                    )}
                    {shown.has("time") && (
                      <span className="truncate text-right font-mono text-[11px] whitespace-nowrap text-muted" title={formatTime(entry.mtime, true)}>
                        {formatTime(entry.mtime)}
                      </span>
                    )}
                    {shown.has("mode") && (
                      <span
                        className="truncate font-mono text-[11px] whitespace-nowrap text-muted"
                        title={`${entry.mode.toString(8).padStart(4, "0")}  ${entry.owner ?? ""}:${entry.group ?? ""}`}
                      >
                        {entry.kind === "dir" ? "d" : entry.kind === "symlink" ? "l" : "-"}
                        {formatMode(entry.mode)}
                      </span>
                    )}
                  </div>
                </ContextMenu.Trigger>
                <ContextMenu.Portal>
                  <ContextMenu.Content className={menuCls}>
                    <Item onSelect={() => download(selectedEntries.length ? selectedEntries : [entry])}>下载{selectedEntries.length > 1 ? `（${selectedEntries.length} 项）` : ""}</Item>
                    {(entry.kind === "dir" || entry.linkIsDir) && <Item onSelect={() => load(entry.path)}>打开</Item>}
                    <ContextMenu.Separator className="my-1 h-px bg-line" />
                    <Item onSelect={() => setDialog({ type: "rename", entry })}>重命名…</Item>
                    <Item onSelect={() => setDialog({ type: "chmod", entry })}>权限…</Item>
                    <Item onSelect={() => copyPath(entry.path)}>复制路径</Item>
                    <ContextMenu.Separator className="my-1 h-px bg-line" />
                    <Item danger onSelect={() => setDialog({ type: "delete", entries: selectedEntries.length ? selectedEntries : [entry] })}>
                      删除{selectedEntries.length > 1 ? `（${selectedEntries.length} 项）` : ""}
                    </Item>
                  </ContextMenu.Content>
                </ContextMenu.Portal>
              </ContextMenu.Root>
            ))}
          </div>
        </ContextMenu.Trigger>
        <ContextMenu.Portal>
          <ContextMenu.Content className={menuCls}>
            <Item onSelect={() => pickUpload(false)}>上传文件…</Item>
            <Item onSelect={() => pickUpload(true)}>上传文件夹…</Item>
            <Item onSelect={() => setDialog({ type: "mkdir" })}>新建文件夹…</Item>
            <ContextMenu.Separator className="my-1 h-px bg-line" />
            <Item onSelect={() => load(path)}>刷新</Item>
            <ContextMenu.CheckboxItem
              className={itemCls}
              checked={showHidden}
              onCheckedChange={(v) => toggleHidden(!!v)}
            >
              <ContextMenu.ItemIndicator>✓</ContextMenu.ItemIndicator>
              显示隐藏文件
            </ContextMenu.CheckboxItem>
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>

      <div className="flex h-6 shrink-0 items-center gap-1 border-t border-line px-2 text-[11px] text-muted">
        <span className="truncate" data-sftp-count>
          {selected.size ? `已选 ${selected.size} 项` : `${visible.length} 项`}
          {hiddenCount > 0 && `（另有 ${hiddenCount} 个隐藏的）`}
        </span>
        <span className="flex-1" />
        <span title={"上传 / 下载时，目标位置已经有同名文件怎么办。\n自动改名：另存成「名字 (1).扩展名」，原来的文件不动。\n不提供「覆盖」：要换掉已有的文件，先把它删掉或改名，再传。\n续传只比文件大小：目标比源文件小就从断的地方接着传，一样大或更大就跳过——只适合接着传上次没传完的大文件，文件内容改过的时候不要用。"}>已存在：</span>
        <select
          className="h-5 rounded border border-line bg-bg px-1 text-[11px] outline-none"
          value={onExists}
          onChange={(e) => {
            setOnExists(e.target.value as OnExists);
            localStorage.setItem(ON_EXISTS_KEY, e.target.value);
          }}
          aria-label="已存在时"
        >
          {ON_EXISTS.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      </div>

      {transfers.length > 0 && (
        <TransferList
          items={transfers}
          onCancel={cancel}
          onRemove={remove}
          onClear={() => clearFinished(pane)}
          // 没传成的（断线、取消、出错）再传一次：设置和上次一样，用现在这次连接
          onRetry={
            connected
              ? (t) => {
                  enqueue({ sessionId, direction: t.direction, local: t.local, remote: t.remote, onExists: t.onExists });
                  remove(t.id);
                }
              : undefined
          }
        />
      )}

      {dropActive && (
        <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center bg-accent/10 text-[13px] font-medium text-accent">
          松开即上传到 {dropDir ?? path}
        </div>
      )}

      {dialog?.type === "mkdir" && (
        <PromptDialog open title="新建文件夹" label="名称" onClose={() => setDialog(null)} onSubmit={(n) => sftpApi.mkdir(sessionId, joinPath(path, n)).then(() => load(path)).then(() => undefined)} />
      )}
      {dialog?.type === "rename" && (
        <PromptDialog
          open
          title="重命名"
          label="新名称"
          initial={dialog.entry.name}
          onClose={closeRowDialog}
          onSubmit={(n) => sftpApi.rename(sessionId, dialog.entry.path, joinPath(parentOf(dialog.entry.path), n)).then(() => load(path)).then(() => undefined)}
        />
      )}
      {dialog?.type === "delete" && (
        <ConfirmDialog
          open
          title="删除"
          message={
            <>
              确定删除以下 {dialog.entries.length} 项吗？文件夹会连同其中所有内容一起删除，<b>无法恢复</b>。
              <ul className="selectable mt-2 max-h-40 list-disc overflow-auto pl-5 font-mono text-[11px]">
                {dialog.entries.map((e) => (
                  <li key={e.path}>{e.name}</li>
                ))}
              </ul>
            </>
          }
          onClose={closeRowDialog}
          onConfirm={async () => {
            // 一项删不掉不耽误别的：都试一遍，列表照样刷新，最后把没删掉的和原因列出来
            // （原来第一项失败就停下，前面删掉的在列表里还显示着，后面的也没删）
            const failed: { entry: SftpEntry; why: string }[] = [];
            for (const e of dialog.entries) {
              try {
                await sftpApi.remove(sessionId, e.path);
              } catch (err) {
                failed.push({ entry: e, why: errorMessage(err) });
              }
            }
            await load(path);
            if (failed.length > 0) {
              const done = dialog.entries.length - failed.length;
              // 对话框里只留没删掉的那几项
              setDialog({ type: "delete", entries: failed.map((f) => f.entry) });
              throw new Error(`${done > 0 ? `${done} 项已删除，` : ""}${failed.length} 项没删掉：\n${failed.map((f) => `${f.entry.name}：${f.why}`).join("\n")}`);
            }
          }}
        />
      )}
      {dialog?.type === "chmod" && <ChmodDialog entry={dialog.entry} onClose={closeRowDialog} onSubmit={(m) => sftpApi.chmod(sessionId, dialog.entry.path, (dialog.entry.mode & 0o7000) | m).then(() => load(path)).then(() => undefined)} />}
    </div>
  );
}


function Item({ children, onSelect, danger }: { children: ReactNode; onSelect: () => void; danger?: boolean }) {
  return (
    <ContextMenu.Item className={`${itemCls} ${danger ? "text-danger" : ""}`} onSelect={onSelect}>
      {children}
    </ContextMenu.Item>
  );
}

function ChmodDialog({ entry, onClose, onSubmit }: { entry: SftpEntry; onClose: () => void; onSubmit: (mode: number) => Promise<void> }) {
  const [mode, setMode] = useState(entry.mode & 0o777);
  const [text, setText] = useState((entry.mode & 0o777).toString(8).padStart(3, "0"));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const bit = (i: number) => !!(mode & (1 << i));
  const toggle = (i: number) => {
    const m = mode ^ (1 << i);
    setMode(m);
    setText(m.toString(8).padStart(3, "0"));
  };
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={`权限 · ${entry.name}`}
      width={360}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button
            variant="primary"
            // 八进制那一格没填满三位时不能点：那时候上面的勾选还是改之前的样子，点了会把旧的权限再写一遍
            disabled={busy || text.length !== 3}
            onClick={async () => {
              setBusy(true);
              setError(null);
              try {
                await onSubmit(mode);
                onClose();
              } catch (e) {
                // 没改成：原因显示在对话框里（面板上那条在对话框的遮罩后面）
                setError(errorMessage(e));
              } finally {
                setBusy(false);
              }
            }}
          >
            应用
          </Button>
        </>
      }
    >
      {error && <FormError className="mb-3 text-[12px]">{error}</FormError>}
      <table className="mb-3 w-full text-center text-[12px]">
        <thead>
          <tr className="text-muted">
            <th />
            <th>读</th>
            <th>写</th>
            <th>执行</th>
          </tr>
        </thead>
        <tbody>
          {["所有者", "用户组", "其他"].map((who, r) => (
            <tr key={who}>
              <td className="py-1 text-left text-muted">{who}</td>
              {[2, 1, 0].map((c) => {
                const i = (2 - r) * 3 + c;
                return (
                  <td key={c}>
                    <input type="checkbox" checked={bit(i)} onChange={() => toggle(i)} aria-label={`${who}${["执行", "写", "读"][c]}`} />
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
      <Field label="八进制">
        <TextInput
          value={text}
          onChange={(e) => {
            const v = e.target.value.replace(/[^0-7]/g, "").slice(0, 3);
            setText(v);
            if (v.length === 3) setMode(parseInt(v, 8));
          }}
        />
      </Field>
      <div className="font-mono text-[12px] text-muted">{formatMode(mode)}</div>
      {(entry.mode & 0o7000) !== 0 && (
        <div className="mt-1 text-[11px] text-muted" data-special-bits>
          另有特殊权限位（setuid / setgid / 粘滞位，八进制 {(entry.mode & 0o7000).toString(8)}）：保持不变
        </div>
      )}
    </Modal>
  );
}

function TransferList({ items, onCancel, onRemove, onClear, onRetry }: { items: Transfer[]; onCancel: (id: string) => void; onRemove: (id: string) => void; onClear: () => void; onRetry?: (t: Transfer) => void }) {
  const active = items.filter((t) => t.status === "queued" || t.status === "running").length;
  return (
    <div className="max-h-[40%] shrink-0 overflow-auto border-t border-line bg-bg" aria-label="传输队列">
      <div className="flex h-6 items-center px-2 text-[11px] text-muted">
        <span>传输 {active ? `· ${active} 进行中` : "完成"}</span>
        <span className="flex-1" />
        <button className="hover:text-fg" onClick={onClear}>
          清除已完成
        </button>
      </div>
      {[...items].reverse().map((t) => {
        const pct = t.total ? Math.min(100, (t.transferred / t.total) * 100) : 0;
        const name = baseName(t.direction === "upload" ? t.local : t.remote);
        return (
          <div key={t.id} className="px-2 py-1 text-[11px]" role="listitem">
            <div className="flex items-center gap-1">
              <span className="text-muted">{t.direction === "upload" ? "↑" : "↓"}</span>
              <span className="truncate" title={`${t.local} ↔ ${t.remote}`}>
                {name}
              </span>
              <span className="ml-auto shrink-0 text-muted">
                {/* 传文件夹时说到第几个了（原来只有字节数，两千个小文件看不出进度） */}
                {t.status === "running" && `${t.totalFiles > 1 ? `第 ${Math.min(t.filesDone + 1, t.totalFiles)} / ${t.totalFiles} 个 · ` : ""}${formatSize(t.transferred)} / ${formatSize(t.total)}${t.speed ? ` · ${formatSize(t.speed)}/s` : ""}`}
                {t.status === "queued" && "排队中"}
                {t.status === "done" &&
                  (t.filesFailed ? (
                    // 文件夹里有没传成的：别的照传了，但不能显示成「完成」
                    <span className="text-danger" data-transfer-failed>
                      {t.filesDone ? `传了 ${t.filesDone} 个，${t.filesFailed} 个没传成` : `${t.filesFailed} 个都没传成`}
                      {t.filesSkipped ? `，跳过 ${t.filesSkipped} 个已存在的` : ""}
                    </span>
                  ) : t.filesSkipped ? (
                    // 有文件因为目标已存在没有传：不能和真的传完了显示成一个样
                    <span className="text-amber-700" data-transfer-skipped title="目标位置已经有同名的文件，按「已存在」的设置没有传。要传的话，把下面的「已存在」改成「自动改名」再传一次；要换掉旧文件，先把它删掉或改名">
                      {t.filesDone ? `完成，跳过 ${t.filesSkipped} 个已存在的` : t.filesSkipped > 1 ? `没有传：${t.filesSkipped} 个都已存在` : "没有传：目标已存在"}
                    </span>
                  ) : (
                    "完成"
                  ))}
                {t.status === "cancelled" && "已取消"}
                {t.status === "error" && <span className="text-danger">失败</span>}
              </span>
              {(t.status === "cancelled" || t.status === "error" || (t.status === "done" && t.filesFailed > 0)) && onRetry && (
                <button className="rounded p-1 hover:bg-hover" title="再传一次（设置和上次一样）" aria-label={`重试 ${name}`} onClick={() => onRetry(t)}>
                  <RotateCw size={12} />
                </button>
              )}
              {t.status === "running" || t.status === "queued" ? (
                <button className="rounded p-1 hover:bg-hover" title="取消" onClick={() => onCancel(t.id)}>
                  <X size={12} />
                </button>
              ) : (
                <button className="rounded p-1 hover:bg-hover" title="移除" onClick={() => onRemove(t.id)}>
                  <X size={12} />
                </button>
              )}
            </div>
            {(t.status === "running" || t.status === "queued") && (
              <div className="mt-0.5 h-1 w-full overflow-hidden rounded bg-line">
                <div className="h-full bg-accent transition-[width]" style={{ width: `${pct}%` }} />
              </div>
            )}
            {t.status === "error" && <div className="selectable text-danger">{t.error}</div>}
            {t.status === "done" && t.filesFailed > 0 && <FailedFiles t={t} />}
            {t.status === "done" &&
              t.notes.map((n) => (
                <div key={n} className="selectable text-amber-700" data-transfer-note>
                  {n}
                </div>
              ))}
          </div>
        );
      })}
    </div>
  );
}

/** 传文件夹时没传成的那几个：是谁、为什么。多了先列前几个，其余的点开看 */
function FailedFiles({ t }: { t: Transfer }) {
  const [all, setAll] = useState(false);
  const shown = all ? t.failed : t.failed.slice(0, FAILED_BRIEF);
  // 后端最多带一百个的名字和原因过来，个数是照实报的
  const untold = t.filesFailed - t.failed.length;
  return (
    <div className="selectable text-danger" data-transfer-failures>
      {shown.map((f) => (
        <div key={f.name} className="break-all">
          {f.name}：{f.message}
        </div>
      ))}
      {t.failed.length > FAILED_BRIEF && (
        <button className="text-accent hover:underline" onClick={() => setAll(!all)}>
          {all ? "收起" : `其余 ${t.failed.length - FAILED_BRIEF} 个…`}
        </button>
      )}
      {all && untold > 0 && <div className="text-muted">另外还有 {untold} 个没有列出来</div>}
      <div className="text-muted">点右边的重试会把整个文件夹再传一遍（设置和上次一样）</div>
    </div>
  );
}

const FAILED_BRIEF = 3;

const COL_LABEL: Record<keyof ColWidths, string> = { size: "大小", time: "修改时间", mode: "权限" };

/** 能点着排序的列名：现在按它排时带一个小箭头 */
function SortLabel({ label, sort, by, onSort }: { label: string; sort: Sort; by: SortBy; onSort: (by: SortBy) => void }) {
  const on = sort.by === by;
  return (
    <button
      type="button"
      className={`min-w-0 truncate text-left hover:text-fg ${on ? "text-fg" : ""}`}
      title={`按${label}排序（再点一次反过来）`}
      aria-label={`按${label}排序`}
      data-sorted={on ? (sort.desc ? "desc" : "asc") : undefined}
      onClick={() => onSort(by)}
    >
      {label}
      {on && (sort.desc ? " ↓" : " ↑")}
    </button>
  );
}

/** 列标题：右缘可拖动调宽；给了 by 的可以点着排序 */
function ColHeader({ label, align, onResize, sort, by, onSort }: { label: string; align?: "right"; onResize: (e: React.MouseEvent) => void; sort?: Sort; by?: SortBy; onSort?: (by: SortBy) => void }) {
  return (
    <span className={`relative flex items-center ${align === "right" ? "justify-end" : ""}`}>
      {sort && by && onSort ? <SortLabel label={label} sort={sort} by={by} onSort={onSort} /> : <span className="truncate">{label}</span>}
      <span
        role="separator"
        aria-orientation="vertical"
        aria-label={`调整「${label}」列宽`}
        className="absolute top-0 right-0 bottom-0 w-[6px] cursor-col-resize hover:bg-accent/40"
        onMouseDown={onResize}
      />
    </span>
  );
}
