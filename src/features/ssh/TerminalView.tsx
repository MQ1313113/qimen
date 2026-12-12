import { Channel } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { BookmarkPlus, ChevronDown, ChevronUp, Columns2, ExternalLink, FolderTree, RotateCw, Rows2, Search, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import { errorMessage, sshApi, type ForwardStatus, type OpenTarget, type SessionEvent } from "../../lib/ipc";
import { formatShortcut, isMac } from "../../lib/shortcuts";
import { useConnections } from "../../stores/connections";
import { usePrompts } from "../../stores/prompts";
import { getSettings, useSettings } from "../../stores/settings";
import { useTabs } from "../../stores/tabs";
import { useTransfers } from "../../stores/transfers";
import { ConnectionDialog } from "../connections/ConnectionDialog";
import { broadcastFrom, registerSender } from "./broadcast";
import { MonitorBar } from "./MonitorBar";
import { PromptHost } from "./PromptDialogs";
import { SftpPanel } from "./SftpPanel";
import { resolveTheme } from "./terminalSettings";

/** 自动重连的退避：2s、4s、8s … 最长 30s */
const RECONNECT_DELAYS = [2, 4, 8, 15, 30];

const ANSI = {
  dim: (s: string) => `\x1b[2m${s}\x1b[0m`,
  red: (s: string) => `\x1b[31m${s}\x1b[0m`,
  yellow: (s: string) => `\x1b[33m${s}\x1b[0m`,
};

type Phase = "connecting" | "connected" | "closed";

export interface SplitActions {
  /** 可以并进来的其他标签 */
  others: { id: string; title: string; panes: number }[];
  /** 同一连接再开一个会话 */
  duplicate: (dir: "row" | "col") => void;
  /** 把某个标签整个并进来 */
  merge: (sourceTabId: string, dir: "row" | "col") => void;
  /** 拆成独立标签（多窗格时可用） */
  detach?: () => void;
}

const menuCls = "z-50 min-w-[220px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white data-[disabled]:opacity-40";

/** 分屏菜单：选一个已打开的标签并到当前窗格旁边；也可以同一连接再开一个 */
function SplitMenu({ split, dir }: { split: SplitActions; dir: "row" | "col" }) {
  const label = dir === "row" ? "左右分屏" : "上下分屏";
  const combo = dir === "row" ? "mod+d" : "mod+shift+d";
  // 快捷键（App 里的 openSplit）给这个按钮发 qimen:open-menu 来打开菜单
  const [open, setOpen] = useState(false);
  const btn = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const el = btn.current;
    if (!el) return;
    const on = () => setOpen(true);
    el.addEventListener("qimen:open-menu", on);
    return () => el.removeEventListener("qimen:open-menu", on);
  }, []);
  return (
    <DropdownMenu.Root open={open} onOpenChange={setOpen}>
      <DropdownMenu.Trigger asChild>
        <button ref={btn} className="rounded p-1 hover:bg-hover" title={`${label}（${formatShortcut(combo, true)}）`} aria-label={label}>
          {dir === "row" ? <Columns2 size={13} /> : <Rows2 size={13} />}
        </button>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content className={menuCls} align="end" sideOffset={4}>
          <DropdownMenu.Label className="px-2 py-1 text-[11px] text-muted">{label}：把哪个标签并进来</DropdownMenu.Label>
          {split.others.length === 0 && <div className="px-2 py-1 text-muted">没有其他已打开的标签</div>}
          {split.others.map((o) => (
            <DropdownMenu.Item key={o.id} className={itemCls} onSelect={() => split.merge(o.id, dir)}>
              <span className="truncate">{o.title}</span>
              {o.panes > 1 && <span className="ml-auto text-[11px] text-muted">{o.panes} 个窗格</span>}
            </DropdownMenu.Item>
          ))}
          <DropdownMenu.Separator className="my-1 h-px bg-line" />
          <DropdownMenu.Item className={itemCls} onSelect={() => split.duplicate(dir)}>
            同一连接再开一个会话
          </DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}

/** 焦点在终端以外的输入控件里（快速连接栏、搜索框、对话框…） */
function userTypingElsewhere(): boolean {
  const el = document.activeElement;
  if (!(el instanceof HTMLElement)) return false;
  if (el.closest(".xterm")) return false;
  return el.matches("input, textarea, select, [contenteditable=true]") || !!el.closest("[role=dialog]");
}

const SFTP_OPEN_KEY = "qimen.sftp.open";
const SFTP_WIDTH_KEY = "qimen.sftp.width";

async function readClipboard(): Promise<string> {
  const { readText } = await import("@tauri-apps/plugin-clipboard-manager");
  return (await readText().catch(() => "")) ?? "";
}

async function writeClipboard(text: string) {
  const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
  await writeText(text).catch(() => {});
}

/**
 * 一个 SSH 会话标签。终端实例在标签存活期间一直保留（切换标签只是隐藏），
 * 断线后按回车在同一个终端里重连，保留之前的输出。
 */
export function TerminalView({
  tabId,
  target,
  active,
  focused = active,
  title,
  split,
  onClosePane,
}: {
  /** 窗格 ID（也用作会话 ID 前缀） */
  tabId: string;
  target: OpenTarget;
  /** 所在标签是否可见 */
  active: boolean;
  /** 是否为当前焦点窗格 */
  focused?: boolean;
  title: string;
  /** 分屏能力：把其他标签并进来 / 同一连接再开一个 / 拆出去 */
  split?: SplitActions;
  /** 有多个窗格时提供：关闭本窗格 */
  onClosePane?: () => void;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const searchRef = useRef<SearchAddon | null>(null);
  const phaseRef = useRef<Phase>("connecting");
  /** 每次（重新）连接用新的会话 ID，旧会话迟到的事件不会串到新会话 */
  const sessionRef = useRef<string>("");
  const [phase, setPhase] = useState<Phase>("connecting");
  const [route, setRoute] = useState<string>("");
  const [forwards, setForwards] = useState<ForwardStatus[]>([]);
  const [sftpOpen, setSftpOpen] = useState(() => localStorage.getItem(SFTP_OPEN_KEY) === "1");
  const [sftpWidth, setSftpWidth] = useState(() => Number(localStorage.getItem(SFTP_WIDTH_KEY)) || 300);
  /** shell 通过 OSC 7 上报的当前目录 */
  const [shellCwd, setShellCwd] = useState<string | null>(null);
  const [sessionId, setSessionId] = useState("");
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchText, setSearchText] = useState("");
  const [saveDialog, setSaveDialog] = useState(false);
  /** 自动重连倒计时（秒）；null 表示没有在倒计时 */
  const [countdown, setCountdown] = useState<number | null>(null);
  const reconnectAttempt = useRef(0);
  const countdownTimer = useRef<number | null>(null);
  const setStatus = useTabs((s) => s.setStatus);
  const bindConnection = useTabs((s) => s.bindConnection);
  const targetRef = useRef(target);
  useEffect(() => {
    targetRef.current = target;
  }, [target]);
  const settings = useSettings((s) => s.terminal);
  const theme = resolveTheme(settings);
  // 已保存连接的「自动重连」开关
  const autoReconnect = useConnections((s) =>
    target.type === "saved" ? !!s.connections.find((c) => c.id === target.connId)?.options.autoReconnect : false,
  );
  const autoReconnectRef = useRef(autoReconnect);
  useEffect(() => {
    autoReconnectRef.current = autoReconnect;
  }, [autoReconnect]);

  const cancelCountdown = useCallback(() => {
    if (countdownTimer.current !== null) {
      window.clearInterval(countdownTimer.current);
      countdownTimer.current = null;
    }
    setCountdown(null);
  }, []);

  const updatePhase = useCallback(
    (p: Phase) => {
      phaseRef.current = p;
      setPhase(p);
      setStatus(tabId, p === "connected" ? "connected" : p === "connecting" ? "connecting" : "closed");
    },
    [setStatus, tabId],
  );

  /** connect 在下面定义；倒计时结束时通过 ref 调用，避免两者互相依赖 */
  const connectRef = useRef<() => void>(() => {});

  const scheduleReconnect = useCallback(
    (seconds: number) => {
      cancelCountdown();
      let left = seconds;
      setCountdown(left);
      countdownTimer.current = window.setInterval(() => {
        left -= 1;
        if (left <= 0) {
          cancelCountdown();
          connectRef.current();
        } else {
          setCountdown(left);
        }
      }, 1000);
    },
    [cancelCountdown],
  );

  /** 建立（或重新建立）SSH 会话 */
  const connect = useCallback(async () => {
    const term = termRef.current;
    if (!term) return;
    cancelCountdown();
    const sessionId = `${tabId}:${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
    if (sessionRef.current) usePrompts.getState().dropSession(sessionRef.current);
    sessionRef.current = sessionId;
    setSessionId(sessionId);
    setShellCwd(null);
    updatePhase("connecting");

    const unlisten = await listen<SessionEvent>(`ssh://session/${sessionId}`, (e) => {
      if (sessionRef.current !== sessionId) return;
      const ev = e.payload;
      if (ev.type === "progress") {
        term.write(ANSI.dim(ev.message) + "\r\n");
      } else if (ev.type === "forwards") {
        setForwards(ev.items);
        for (const f of ev.items.filter((x) => x.error)) term.write(ANSI.red(`端口转发 ${f.label} 未启动：${f.error}`) + "\r\n");
      } else if (ev.type === "connected") {
        setRoute(ev.route);
        reconnectAttempt.current = 0;
        if (ev.banner) term.write(ev.banner.replace(/\r?\n/g, "\r\n"));
        updatePhase("connected");
      } else if (ev.type === "closed") {
        unlisten();
        setForwards([]);
        useTransfers.getState().cancelSession(sessionId);
        if (ev.reason === "closed") return;
        const color = ev.reason === "exited" ? ANSI.yellow : ANSI.red;
        updatePhase("closed");
        // 只有网络断开才自动重连：用户 exit、登录失败都不重连
        if (ev.reason === "disconnected" && autoReconnectRef.current) {
          const delay = RECONNECT_DELAYS[Math.min(reconnectAttempt.current, RECONNECT_DELAYS.length - 1)];
          reconnectAttempt.current += 1;
          term.write(`\r\n${color(ev.message)}  ${ANSI.dim(`· ${delay} 秒后自动重连（按任意键取消）`)}\r\n`);
          scheduleReconnect(delay);
        } else {
          term.write(`\r\n${color(ev.message)}  ${ANSI.dim("· 按回车重新连接")}\r\n`);
        }
      }
    });

    const output = new Channel<ArrayBuffer>();
    output.onmessage = (buf) => {
      if (sessionRef.current !== sessionId) return;
      const bytes = new Uint8Array(buf);
      // 渲染完成后确认，后端据此做背压
      term.write(bytes, () => {
        sshApi.ack(sessionId, bytes.byteLength).catch(() => {});
      });
    };

    try {
      await sshApi.open(sessionId, targetRef.current, term.cols, term.rows, output);
    } catch (e) {
      unlisten();
      term.write(`\r\n${ANSI.red(errorMessage(e))}  ${ANSI.dim("· 按回车重试")}\r\n`);
      updatePhase("closed");
    }
  }, [tabId, updatePhase, cancelCountdown, scheduleReconnect]);

  useEffect(() => {
    connectRef.current = connect;
  }, [connect]);

  // 设置变化时实时应用到终端
  useEffect(() => {
    const term = termRef.current;
    if (!term) return;
    term.options.fontFamily = settings.fontFamily;
    term.options.fontSize = settings.fontSize;
    term.options.lineHeight = settings.lineHeight;
    term.options.scrollback = settings.scrollback;
    term.options.cursorStyle = settings.cursorStyle;
    term.options.cursorBlink = settings.cursorBlink;
    term.options.rightClickSelectsWord = !settings.rightClickPaste;
    term.options.theme = theme;
    if (active) requestAnimationFrame(() => fitRef.current?.fit());
    // eslint-disable-next-line react-hooks/exhaustive-deps -- theme 由 settings 派生
  }, [settings, active]);

  // 创建终端（只执行一次）
  useEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    const settings = getSettings();
    const term = new Terminal({
      fontFamily: settings.fontFamily,
      fontSize: settings.fontSize,
      lineHeight: settings.lineHeight,
      scrollback: settings.scrollback,
      cursorStyle: settings.cursorStyle,
      cursorBlink: settings.cursorBlink,
      theme: resolveTheme(settings),
      allowProposedApi: true,
      macOptionIsMeta: true,
      rightClickSelectsWord: !settings.rightClickPaste,
      drawBoldTextInBrightColors: true,
    });
    const fit = new FitAddon();
    const search = new SearchAddon();
    term.loadAddon(fit);
    term.loadAddon(search);
    term.loadAddon(new Unicode11Addon());
    term.unicode.activeVersion = "11";
    term.loadAddon(
      new WebLinksAddon((ev, uri) => {
        // 与常见终端一致：按住 ⌘/Ctrl 点击才打开链接，避免误触
        if (!(isMac ? ev.metaKey : ev.ctrlKey)) return;
        import("@tauri-apps/plugin-opener").then(({ openUrl }) => openUrl(uri)).catch(() => {});
      }),
    );
    term.open(el);
    // WebGL 渲染更快；不可用或上下文丢失时退回默认渲染
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      term.loadAddon(webgl);
    } catch {
      // 默认 DOM 渲染
    }
    termRef.current = term;
    fitRef.current = fit;
    // 供 UI 测试读取终端文字（WebGL 渲染到画布，DOM 里没有文字）
    if (import.meta.env.DEV) {
      (el as HTMLDivElement & { readOptions?: () => unknown }).readOptions = () => ({ ...term.options });
      (el as HTMLDivElement & { readText?: () => string }).readText = () => {
        const b = term.buffer.active;
        const lines: string[] = [];
        for (let i = 0; i < b.length; i++) lines.push(b.getLine(i)?.translateToString(true) ?? "");
        return lines.join("\n");
      };
    }
    searchRef.current = search;
    fit.fit();

    // 登记发送口：撰写栏和「同步键盘输入」经它把数据直接写进这个会话
    const unregister = registerSender(tabId, {
      send: (data) => void sshApi.write(sessionRef.current, data).catch(() => {}),
      connected: () => phaseRef.current === "connected",
    });
    term.onData((data) => {
      if (phaseRef.current === "connected") {
        sshApi.write(sessionRef.current, data).catch(() => {});
        // 开着「同步键盘输入」时，同样的键也发给范围内的其他终端
        broadcastFrom(tabId, data);
      } else if (phaseRef.current === "closed") {
        if (countdownTimer.current !== null) {
          // 倒计时中按任意键：取消自动重连，改为手动
          cancelCountdown();
          term.write(ANSI.dim("已取消自动重连 · 按回车重新连接") + "\r\n");
        } else if (data === "\r" || data === "\n") {
          term.write("\r\n");
          connectRef.current();
        }
      }
    });
    term.onBinary((data) => {
      if (phaseRef.current === "connected") sshApi.write(sessionRef.current, data).catch(() => {});
    });
    term.onResize(({ cols, rows }) => {
      if (phaseRef.current === "connected") sshApi.resize(sessionRef.current, cols, rows).catch(() => {});
    });
    // 被动识别 shell 上报的当前目录（OSC 7: file://host/path），供文件面板跟随；不往 shell 发任何东西
    term.parser.registerOscHandler(7, (data) => {
      const m = /^file:\/\/[^/]*(\/.*)$/.exec(data);
      if (m) setShellCwd(decodeURIComponent(m[1]));
      return true;
    });
    term.onSelectionChange(() => {
      if (getSettings().copyOnSelect && term.hasSelection()) writeClipboard(term.getSelection());
    });

    // 复制粘贴快捷键：macOS ⌘C/⌘V；Windows Ctrl+Shift+C/V、Ctrl+Insert/Shift+Insert。
    // 普通 Ctrl+C 照常发给服务器（中断程序）。
    term.attachCustomKeyEventHandler((e) => {
      if (e.type !== "keydown") return true;
      const k = e.code;
      const copy = isMac ? e.metaKey && k === "KeyC" : (e.ctrlKey && e.shiftKey && k === "KeyC") || (e.ctrlKey && k === "Insert");
      const paste = isMac ? e.metaKey && k === "KeyV" : (e.ctrlKey && e.shiftKey && k === "KeyV") || (e.shiftKey && k === "Insert");
      if (copy) {
        if (term.hasSelection()) writeClipboard(term.getSelection());
        e.preventDefault();
        return false;
      }
      if (paste) {
        readClipboard().then((t) => t && term.paste(t));
        e.preventDefault();
        return false;
      }
      // macOS ⌘ 组合键都不发给 shell（交给应用快捷键）
      if (isMac && e.metaKey) return false;
      return true;
    });

    const onContext = (e: MouseEvent) => {
      if (!getSettings().rightClickPaste) return;
      e.preventDefault();
      readClipboard().then((t) => t && term.paste(t));
    };
    el.addEventListener("contextmenu", onContext);

    const ro = new ResizeObserver(() => {
      // 隐藏的标签尺寸为 0，不调整
      if (el.offsetWidth > 0 && el.offsetHeight > 0) fit.fit();
    });
    ro.observe(el);

    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onScheme = () => (term.options.theme = resolveTheme(getSettings()));
    media.addEventListener("change", onScheme);

    connect();

    return () => {
      unregister();
      cancelCountdown();
      media.removeEventListener("change", onScheme);
      el.removeEventListener("contextmenu", onContext);
      ro.disconnect();
      const sid = sessionRef.current;
      sessionRef.current = "";
      if (sid) {
        sshApi.close(sid).catch(() => {});
        // 关闭时还在等待回答的提问一并丢弃（后端会因会话中止而不再等待）
        usePrompts.getState().dropSession(sid);
      }
      term.dispose();
      termRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 终端只创建一次
  }, []);

  // 切回标签 / 布局变化时重新适配尺寸；焦点窗格获得键盘焦点（用户正在别的输入框里打字时不抢）
  useEffect(() => {
    if (!active) return;
    requestAnimationFrame(() => {
      fitRef.current?.fit();
      if (focused && !userTypingElsewhere()) termRef.current?.focus();
    });
  }, [active, focused]);

  const doSearch = (dir: 1 | -1) => {
    const s = searchRef.current;
    if (!s || !searchText) return;
    const opts = { caseSensitive: false, decorations: { matchOverviewRuler: "#888", activeMatchColorOverviewRuler: "#f80" } };
    if (dir === 1) s.findNext(searchText, opts);
    else s.findPrevious(searchText, opts);
  };

  // 弹框（指纹 / 密码 / rz/sz 文件选择）关闭后把键盘焦点还给终端
  const hasPrompt = usePrompts((s) => s.queue.some((p) => p.sessionId.startsWith(`${tabId}:`)));
  const hadPrompt = useRef(false);
  useEffect(() => {
    if (hadPrompt.current && !hasPrompt && focused) {
      requestAnimationFrame(() => {
        if (!userTypingElsewhere()) termRef.current?.focus();
      });
    }
    hadPrompt.current = hasPrompt;
  }, [hasPrompt, focused]);

  // App 在焦点位于终端时把「查找」快捷键转发为这个事件（只有焦点窗格响应）
  useEffect(() => {
    if (!focused) return;
    const open = () => setSearchOpen(true);
    window.addEventListener("qimen:terminal-find", open);
    return () => window.removeEventListener("qimen:terminal-find", open);
  }, [focused]);

  return (
    <div className="flex h-full flex-col">
      <div className="flex h-7 shrink-0 items-center gap-3 border-b border-line bg-panel px-3 text-[11px] text-muted">
        <span className="flex items-center gap-1.5">
          <span
            className={`inline-block h-2 w-2 rounded-full ${
              phase === "connected" ? "bg-green-500" : phase === "connecting" ? "animate-pulse bg-amber-500" : "bg-gray-400"
            }`}
          />
          {phase === "connected" ? "已连接" : phase === "connecting" ? "连接中…" : "未连接"}
        </span>
        {route && route.includes("→") && <span title="连接路径">{route}</span>}
        {forwards.map((f) => (
          <span
            key={f.label}
            className={`selectable rounded px-1.5 py-0.5 font-mono ${
              f.error ? "bg-danger/15 text-danger" : "bg-green-500/15 text-green-700 dark:text-green-400"
            }`}
            title={
              f.error ??
              (f.kind === "remote"
                ? `服务器上的端口${f.serverPort ? ` ${f.serverPort}` : ""} 已转发到本机`
                : f.kind === "socks"
                  ? `本机 SOCKS5 代理：socks5://127.0.0.1:${f.localPort}`
                  : `本机端口 ${f.localPort} 已转发到服务器侧的 ${f.label.split(" → ")[1]}`)
            }
          >
            {f.error ? "✕ " : ""}
            {f.kind === "remote"
              ? f.label
              : f.kind === "socks"
                ? f.localPort
                  ? `SOCKS ${f.localPort}`
                  : f.label
                : f.localPort
                  ? f.label.replace(/:\d+ →/, `:${f.localPort} →`)
                  : f.label}
          </span>
        ))}
        <span className="ml-auto flex items-center gap-1">
          {split && (
            <>
              <SplitMenu split={split} dir="row" />
              <SplitMenu split={split} dir="col" />
              {split.detach && (
                <button className="rounded p-1 hover:bg-hover" title="拆成独立标签" aria-label="拆成独立标签" onClick={split.detach}>
                  <ExternalLink size={13} />
                </button>
              )}
            </>
          )}
          {onClosePane && (
            <button className="rounded p-1 hover:bg-hover" title="关闭此窗格" aria-label="关闭此窗格" onClick={onClosePane}>
              <X size={13} />
            </button>
          )}
          <button
            className={`rounded p-1 hover:bg-hover ${sftpOpen ? "text-accent" : ""}`}
            title={sftpOpen ? "隐藏文件面板" : "显示文件面板（SFTP）"}
            aria-pressed={sftpOpen}
            onClick={() =>
              setSftpOpen((v) => {
                localStorage.setItem(SFTP_OPEN_KEY, v ? "0" : "1");
                return !v;
              })
            }
          >
            <FolderTree size={13} />
          </button>
          {target.type === "adhoc" && (
            <button
              className="flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-hover"
              title="把这个临时连接保存到连接树"
              onClick={() => setSaveDialog(true)}
            >
              <BookmarkPlus size={12} /> 保存为连接
            </button>
          )}
          {phase === "closed" && (
            <button className="flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-hover" onClick={() => connect()}>
              <RotateCw size={12} /> {countdown !== null ? `立即重连（${countdown}s）` : "重新连接"}
            </button>
          )}
          <button
            className="rounded p-1 hover:bg-hover"
            title={`查找（${formatShortcut("mod+f", true)}）`}
            onClick={() => setSearchOpen((v) => !v)}
          >
            <Search size={13} />
          </button>
        </span>
      </div>
      {searchOpen && (
        <div className="flex h-8 shrink-0 items-center gap-1 border-b border-line bg-panel px-2">
          <input
            autoFocus
            value={searchText}
            spellCheck={false}
            onChange={(e) => setSearchText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") doSearch(e.shiftKey ? -1 : 1);
              if (e.key === "Escape") {
                setSearchOpen(false);
                searchRef.current?.clearDecorations();
                termRef.current?.focus();
              }
            }}
            placeholder="在终端输出中查找"
            className="h-6 w-56 rounded border border-line bg-bg px-2 text-[12px] outline-none focus:border-accent"
          />
          <button className="rounded p-1 hover:bg-hover" onClick={() => doSearch(-1)} title="上一个（Shift+回车）">
            <ChevronUp size={14} />
          </button>
          <button className="rounded p-1 hover:bg-hover" onClick={() => doSearch(1)} title="下一个（回车）">
            <ChevronDown size={14} />
          </button>
          <button
            className="rounded p-1 hover:bg-hover"
            onClick={() => {
              setSearchOpen(false);
              searchRef.current?.clearDecorations();
              termRef.current?.focus();
            }}
            title="关闭"
          >
            <X size={14} />
          </button>
        </div>
      )}
      <div className="flex min-h-0 flex-1">
        {sftpOpen && (
          <>
            <div style={{ width: sftpWidth }} className="shrink-0">
              <SftpPanel
                sessionId={sessionId}
                connected={phase === "connected"}
                shellCwd={shellCwd}
                onClose={() => {
                  setSftpOpen(false);
                  localStorage.setItem(SFTP_OPEN_KEY, "0");
                }}
              />
            </div>
            <div
              data-sftp-resizer
              className="w-1 shrink-0 cursor-col-resize hover:bg-accent/40"
              onMouseDown={(e) => {
                e.preventDefault();
                const startX = e.clientX;
                const startW = sftpWidth;
                let w = startW;
                const onMove = (ev: MouseEvent) => {
                  w = Math.min(640, Math.max(200, startW + ev.clientX - startX));
                  setSftpWidth(w);
                };
                const onUp = () => {
                  window.removeEventListener("mousemove", onMove);
                  window.removeEventListener("mouseup", onUp);
                  localStorage.setItem(SFTP_WIDTH_KEY, String(w));
                };
                window.addEventListener("mousemove", onMove);
                window.addEventListener("mouseup", onUp);
              }}
            />
          </>
        )}
        <div className="relative min-h-0 min-w-0 flex-1" style={{ background: theme.background }}>
          <div ref={hostRef} className="absolute inset-0 m-1" aria-label={`${title} 终端`} />
        </div>
      </div>
      {settings.monitorBar && phase === "connected" && <MonitorBar sessionId={sessionId} enabled={active} />}
      <PromptHost sessionPrefix={`${tabId}:`} visible={active} />
      {saveDialog && target.type === "adhoc" && (
        <ConnectionDialog
          target={{
            editing: null,
            kind: "ssh",
            groupId: null,
            prefill: {
              name: `${target.username ? target.username + "@" : ""}${target.host}`,
              host: target.host,
              port: target.port,
              username: target.username,
            },
            onSaved: (conn) => bindConnection(tabId, conn.id),
          }}
          onClose={() => setSaveDialog(false)}
        />
      )}
    </div>
  );
}
