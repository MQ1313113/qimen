import * as ContextMenu from "@radix-ui/react-context-menu";
import {
  ArrowUp,
  Crosshair,
  File as FileIcon,
  FileSymlink,
  Folder,
  FolderPlus,
  Home,
  Link2,
  RefreshCw,
  Upload,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { Button, ConfirmDialog, Field, FormError, Modal, PromptDialog, TextInput } from "../../components/ui";
import { errorMessage, sftpApi, type OnExists, type SftpEntry } from "../../lib/ipc";
import { useTransfers, type Transfer } from "../../stores/transfers";

const menuCls = "min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls =
  "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

const ON_EXISTS: { value: OnExists; label: string }[] = [
  { value: "overwrite", label: "覆盖" },
  // 续传只比文件大小：目标比源小就从断的地方接着传，一样大或更大就跳过。
  // 文件内容改过的时候用它，要么被跳过（没传上去）、要么新文件的后半截接在旧文件后面（传坏了）
  { value: "resume", label: "续传（只比文件大小）" },
  { value: "skip", label: "跳过" },
  { value: "rename", label: "自动改名" },
];
const ON_EXISTS_KEY = "qimen.sftp.onExists";
const COLS_KEY = "qimen.sftp.cols";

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
  const [follow, setFollow] = useState(() => localStorage.getItem("qimen.sftp.follow") !== "0");
  const [showHidden, setShowHidden] = useState(() => localStorage.getItem("qimen.sftp.hidden") === "1");
  // 没选过时默认「覆盖」。原来默认是「续传」：把改过的文件再传一次，会被悄悄跳过，或者接成一个坏文件
  const [onExists, setOnExists] = useState<OnExists>(() => (localStorage.getItem(ON_EXISTS_KEY) as OnExists) || "overwrite");
  const [dialog, setDialog] = useState<Dialog | null>(null);
  /** 有文件从系统拖到面板上方；dropDir 是落点目录（悬停某个文件夹行时是那个文件夹） */
  const [dropActive, setDropActive] = useState(false);
  const [dropDir, setDropDir] = useState<string | null>(null);
  const [syncing, setSyncing] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const [cols, setCols] = useState<ColWidths>(loadCols);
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
  const transfers = useMemo(() => allTransfers.filter((t) => t.sessionId === sessionId), [allTransfers, sessionId]);
  const { enqueue, cancel, remove, clearFinished, onFinished } = useTransfers();

  const load = useCallback(
    async (p: string) => {
      setLoading(true);
      setError(null);
      try {
        const l = await sftpApi.list(sessionId, p);
        setPath(l.path);
        setPathInput(l.path);
        setEntries(l.entries);
        setSelected(new Set());
        listRef.current?.scrollTo(0, 0);
      } catch (e) {
        setError(errorMessage(e));
      } finally {
        setLoading(false);
      }
    },
    [sessionId],
  );

  // 连接后进入主目录
  useEffect(() => {
    if (!connected) return;
    let alive = true;
    sftpApi
      .home(sessionId)
      .then((h) => {
        if (alive) load(h);
      })
      .catch((e) => {
        if (alive) setError(errorMessage(e));
      });
    return () => {
      alive = false;
    };
  }, [connected, sessionId, load]);

  // 跟随终端目录（shell 上报的目录变化属于外部事件，在回调里加载）
  const pathRef = useRef(path);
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
    for (const it of items) enqueue({ sessionId, direction: "download", local: await pathApi.join(dir, it.name), remote: it.path, onExists });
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
    return [...list].sort((a, b) => {
      const da = a.kind === "dir" || a.linkIsDir ? 0 : 1;
      const db = b.kind === "dir" || b.linkIsDir ? 0 : 1;
      return da - db || a.name.localeCompare(b.name, "zh-Hans-CN", { numeric: true, sensitivity: "base" });
    });
  }, [entries, showHidden]);

  const selectedEntries = visible.filter((e) => selected.has(e.path));

  const onRowClick = (e: React.MouseEvent, entry: SftpEntry, index: number) => {
    const mod = e.metaKey || e.ctrlKey;
    setSelected((prev) => {
      const next = new Set(mod ? prev : []);
      if (e.shiftKey && prev.size) {
        const anchorIdx = visible.findIndex((x) => prev.has(x.path));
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

  const copyPath = async (p: string) => {
    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
    await writeText(p).catch(() => {});
  };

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
          className={`${toolbarBtn} ${follow ? "text-accent" : ""}`}
          title={follow ? "正在跟随终端目录（点击关闭）" : "跟随终端目录：shell 上报目录时自动切换（点击开启）"}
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
        <span className="truncate">名称</span>
        {shown.has("size") && (
          <ColHeader label="大小" align="right" onResize={startColResize("size")} />
        )}
        {shown.has("time") && (
          <ColHeader label="修改时间" align="right" onResize={startColResize("time")} />
        )}
        {shown.has("mode") && <ColHeader label="权限" onResize={startColResize("mode")} />}
      </div>

      <ContextMenu.Root>
        <ContextMenu.Trigger asChild>
          <div
            ref={listRef}
            className="min-h-0 flex-1 overflow-auto"
            role="listbox"
            aria-multiselectable
            aria-label="远程文件"
            onClick={(e) => e.target === e.currentTarget && setSelected(new Set())}
          >
            {error && <div className="px-2 py-2 text-danger">{error}</div>}
            {!error && connected && !loading && visible.length === 0 && <div className="px-2 py-3 text-center text-muted">空目录</div>}
            {visible.map((entry, i) => (
              <ContextMenu.Root key={entry.path}>
                <ContextMenu.Trigger asChild>
                  <div
                    role="option"
                    aria-selected={selected.has(entry.path)}
                    data-drop-path={entry.kind === "dir" || entry.linkIsDir ? entry.path : undefined}
                    title={`${entry.path}${entry.linkTarget ? " → " + entry.linkTarget : ""}\n${formatMode(entry.mode)}  ${entry.owner ?? ""}:${entry.group ?? ""}`}
                    className={`grid h-[24px] cursor-default items-center gap-1.5 overflow-hidden px-2 ${
                      selected.has(entry.path) ? "bg-selected" : "hover:bg-hover"
                    } ${dropDir && dropDir === entry.path ? "bg-accent/20 ring-1 ring-accent ring-inset" : ""}`}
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
              onCheckedChange={(v) => {
                setShowHidden(!!v);
                localStorage.setItem("qimen.sftp.hidden", v ? "1" : "0");
              }}
            >
              <ContextMenu.ItemIndicator>✓</ContextMenu.ItemIndicator>
              显示隐藏文件
            </ContextMenu.CheckboxItem>
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>

      <div className="flex h-6 shrink-0 items-center gap-1 border-t border-line px-2 text-[11px] text-muted">
        <span className="truncate">{selected.size ? `已选 ${selected.size} 项` : `${visible.length} 项`}</span>
        <span className="flex-1" />
        <span title={"上传 / 下载时，目标位置已经有同名文件怎么办。\n续传只比文件大小：目标比源文件小就从断的地方接着传，一样大或更大就跳过——只适合接着传上次没传完的大文件，文件内容改过的时候不要用。"}>已存在：</span>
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
        <TransferList items={transfers} onCancel={cancel} onRemove={remove} onClear={() => clearFinished(sessionId)} />
      )}

      {dropActive && (
        <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center bg-accent/10 text-[13px] font-medium text-accent">
          松开即上传到 {dropDir ?? path}
        </div>
      )}

      {dialog?.type === "mkdir" && (
        <PromptDialog open title="新建文件夹" label="名称" onClose={() => setDialog(null)} onSubmit={(n) => sftpApi.mkdir(sessionId, joinPath(path, n)).then(() => load(path))} />
      )}
      {dialog?.type === "rename" && (
        <PromptDialog
          open
          title="重命名"
          label="新名称"
          initial={dialog.entry.name}
          onClose={() => setDialog(null)}
          onSubmit={(n) => sftpApi.rename(sessionId, dialog.entry.path, joinPath(parentOf(dialog.entry.path), n)).then(() => load(path))}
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
          onClose={() => setDialog(null)}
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
      {dialog?.type === "chmod" && <ChmodDialog entry={dialog.entry} onClose={() => setDialog(null)} onSubmit={(m) => sftpApi.chmod(sessionId, dialog.entry.path, (dialog.entry.mode & 0o7000) | m).then(() => load(path))} />}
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

function TransferList({ items, onCancel, onRemove, onClear }: { items: Transfer[]; onCancel: (id: string) => void; onRemove: (id: string) => void; onClear: () => void }) {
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
                {t.status === "running" && `${formatSize(t.transferred)} / ${formatSize(t.total)}${t.speed ? ` · ${formatSize(t.speed)}/s` : ""}`}
                {t.status === "queued" && "排队中"}
                {t.status === "done" &&
                  (t.filesSkipped ? (
                    // 有文件因为目标已存在没有传：不能和真的传完了显示成一个样
                    <span className="text-amber-700" data-transfer-skipped title="目标位置已经有同名的文件，按「已存在」的设置没有传。要重新传的话，把下面的「已存在」改成「覆盖」再传一次">
                      {t.filesDone ? `完成，跳过 ${t.filesSkipped} 个已存在的` : t.filesSkipped > 1 ? `没有传：${t.filesSkipped} 个都已存在` : "没有传：目标已存在"}
                    </span>
                  ) : (
                    "完成"
                  ))}
                {t.status === "cancelled" && "已取消"}
                {t.status === "error" && <span className="text-danger">失败</span>}
              </span>
              {t.status === "running" || t.status === "queued" ? (
                <button className="rounded p-0.5 hover:bg-hover" title="取消" onClick={() => onCancel(t.id)}>
                  <X size={12} />
                </button>
              ) : (
                <button className="rounded p-0.5 hover:bg-hover" title="移除" onClick={() => onRemove(t.id)}>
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
          </div>
        );
      })}
    </div>
  );
}

/** 列标题：右缘可拖动调宽 */
function ColHeader({ label, align, onResize }: { label: string; align?: "right"; onResize: (e: React.MouseEvent) => void }) {
  return (
    <span className={`relative flex items-center ${align === "right" ? "justify-end" : ""}`}>
      <span className="truncate">{label}</span>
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
