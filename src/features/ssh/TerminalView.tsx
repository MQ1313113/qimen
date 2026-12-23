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
import { BookmarkPlus, ChevronDown, ChevronUp, CircleSlash, Columns2, ExternalLink, FolderTree, RotateCw, Rows2, Search, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import { Button, Checkbox, Modal } from "../../components/ui";
import { errorMessage, sshApi, type ForwardStatus, type OpenTarget, type SessionEvent } from "../../lib/ipc";
import { formatShortcut, isMac } from "../../lib/shortcuts";
import { useConnections } from "../../stores/connections";
import { usePrompts, wasAsked } from "../../stores/prompts";
import { getSettings, useSettings } from "../../stores/settings";
import { useTabs } from "../../stores/tabs";
import { useTransfers } from "../../stores/transfers";
import { ConnectionDialog } from "../connections/ConnectionDialog";
import { broadcastFrom, registerSender } from "./broadcast";
import { MonitorBar } from "./MonitorBar";
import { osc7Path } from "./osc7";
import { PromptHost } from "./PromptDialogs";
import { SftpPanel } from "./SftpPanel";
import { resolveTheme } from "./terminalSettings";

/** 自动重连的退避：2s、4s、8s … 最长 30s */
const RECONNECT_DELAYS = [2, 4, 8, 15, 30];
/** 自动重连最多连着试这么多次（间隔越来越长，后面每 30 秒一次：五分钟上下，够等一次服务器重启） */
const RECONNECT_MAX = 12;
/** 自动重连的那一次没连上，是这几类原因才接着试：网络那一层的（连不上、超时、读写出错）。认证不过、指纹被拒、用户取消了的不试 */
const RETRY_CODES = new Set(["ssh", "timeout", "io"]);

/**
 * 会话没了：把它留在终端上的状态收拾掉。终端自己不知道对面的程序已经不在了——
 * vim / top / less 开着的时候断线，终端还停在它们的全屏画面（备用屏幕）里：断线的提示、重连之后的 shell 都画在那上面，
 * 没有回滚；鼠标上报还开着的话，点一下、滚一下都会往新的 shell 里打一串字符。
 */
function resetModes(term: Terminal) {
  term.write(
    // 回到普通屏幕（用 47 不用 1049：后者会顺带「恢复光标位置」，不在备用屏幕里时光标会跳走）
    (term.buffer.active.type === "alternate" ? "\x1b[?47l" : "") +
      // 关掉鼠标上报
      "\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1016l" +
      // 软复位：整段粘贴、方向键 / 小键盘的应用模式、焦点上报、插入模式、滚动区域、字符集、颜色；光标重新显示
      "\x1b[!p",
  );
}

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
        <DropdownMenu.Content
          className={menuCls}
          align="end"
          sideOffset={4}
          // 菜单关掉后焦点默认回到这个小按钮：按钮在原来的窗格里，焦点一回去，刚并进来 / 新开的窗格就不是焦点窗格了，
          // 键盘也不在任何终端里。改成交还给焦点窗格的终端
          onCloseAutoFocus={(e) => {
            e.preventDefault();
            setTimeout(() => window.dispatchEvent(new Event(FOCUS_TERMINAL)), 0);
          }}
        >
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

/**
 * 右键要不要选中那个词。开着「右键粘贴」时不选；开着「选中即复制」时也不选——
 * 不然随手右键一下，剪贴板里原来的东西就被那个词顶掉了
 */
const rightClickSelects = (s: { rightClickPaste: boolean; copyOnSelect: boolean }) => !s.rightClickPaste && !s.copyOnSelect;

/** 粘贴带换行的文字之前给用户看一眼 */
function PasteConfirm({ text, onCancel, onPaste }: { text: string; onCancel: () => void; onPaste: (never: boolean) => void }) {
  const [never, setNever] = useState(false);
  const lines = text.replace(/\r\n?/g, "\n").replace(/\n+$/, "").split("\n");
  const SHOW = 12;
  const preview = lines
    .slice(0, SHOW)
    .map((l) => (l.length > 200 ? `${l.slice(0, 200)}…` : l))
    .join("\n");
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onCancel()}
      title="粘贴带换行的文字"
      width={520}
      footer={
        <>
          <Button onClick={onCancel}>取消</Button>
          <Button variant="primary" onClick={() => onPaste(never)}>
            粘贴
          </Button>
        </>
      }
    >
      <div className="text-[12px] leading-relaxed" data-paste-confirm>
        <p className="mb-2">
          {lines.length > 1 ? `要粘贴的内容有 ${lines.length} 行。` : "要粘贴的内容末尾带着换行。"}
          终端里现在的程序会把每个换行当成一次回车：{lines.length > 1 ? "每一行都会当成一条命令立刻执行。" : "贴进去就会立刻执行。"}
          看清楚是你要的再粘贴。
        </p>
        <pre className="selectable mb-2 max-h-48 overflow-auto rounded bg-panel p-2 font-mono text-[11px] break-all whitespace-pre-wrap">
          {preview}
          {lines.length > SHOW && `\n…（还有 ${lines.length - SHOW} 行）`}
        </pre>
        <Checkbox label="以后不再问（可以在「设置 → 终端行为」里改回来）" checked={never} onChange={setNever} />
      </div>
    </Modal>
  );
}

/** 焦点在终端以外的输入控件里（快速连接栏、搜索框、对话框…） */
function userTypingElsewhere(): boolean {
  const el = document.activeElement;
  if (!(el instanceof HTMLElement)) return false;
  if (el.closest(".xterm")) return false;
  // data-own-keys：自己接键盘的地方（文件面板的列表——在里面按 ↑ ↓、打字找文件），和输入框一样不抢
  return el.matches("input, textarea, select, [contenteditable=true], [data-own-keys]") || !!el.closest("[role=dialog]");
}

/** 别处做完事（关掉撰写栏、关掉分屏菜单…）发这个事件，把键盘交还给焦点窗格的终端 */
export const FOCUS_TERMINAL = "qimen:focus-terminal";
/** 事件：让这几个窗格（detail 是窗格 ID 的数组）里已经断开的重新连接——标签右键菜单里的「重新连接」 */
export const RECONNECT_PANES = "qimen:reconnect-panes";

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
  // 文件面板开不开跟着上次的选择；分屏里新开的窗格先不开（半个窗口宽，再占 300 像素终端就没法看了）
  const [sftpOpen, setSftpOpen] = useState(() => !onClosePane && localStorage.getItem(SFTP_OPEN_KEY) === "1");
  const [sftpWidth, setSftpWidth] = useState(() => Number(localStorage.getItem(SFTP_WIDTH_KEY)) || 300);
  /** shell 通过 OSC 7 上报的当前目录 */
  const [shellCwd, setShellCwd] = useState<string | null>(null);
  const [sessionId, setSessionId] = useState("");
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchText, setSearchText] = useState("");
  /** 查找的结果：第几个 / 一共几个（没找过是 null） */
  const [found, setFound] = useState<{ index: number; count: number } | null>(null);
  /** 查找时终端会把找到的那一处选中：这不是用户选的，「选中即复制」不该把它放进剪贴板 */
  const quietCopy = useRef(false);
  /** 等用户确认的多行粘贴 */
  const [pasteAsk, setPasteAsk] = useState<string | null>(null);
  /** 取消正在进行的连接时用来撤掉这次连接的事件监听 */
  const unlistenRef = useRef<(() => void) | null>(null);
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
  const connectRef = useRef<(auto?: boolean) => void>(() => {});
  /** 正在进行的这一次连接是不是自动重连发起的（倒计时到点，或者倒计时中点了「立即重连」） */
  const autoAttempt = useRef(false);

  const scheduleReconnect = useCallback(
    (seconds: number) => {
      cancelCountdown();
      let left = seconds;
      setCountdown(left);
      countdownTimer.current = window.setInterval(() => {
        left -= 1;
        if (left <= 0) {
          cancelCountdown();
          connectRef.current(true);
        } else {
          setCountdown(left);
        }
      }, 1000);
    },
    [cancelCountdown],
  );

  /** 建立（或重新建立）SSH 会话。auto = 这一次是自动重连发起的 */
  const connect = useCallback(async (auto = false) => {
    const term = termRef.current;
    if (!term) return;
    cancelCountdown();
    autoAttempt.current = auto;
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
        // 这个会话问到一半的（密码、指纹、rz / sz 存到哪）不留着：会话已经没了，填了也没有人收
        usePrompts.getState().dropSession(sessionId);
        if (ev.reason === "closed") return;
        resetModes(term);
        const color = ev.reason === "exited" ? ANSI.yellow : ANSI.red;
        updatePhase("closed");
        // 只有网络的问题才自动重连：用户 exit、登录失败都不重连。
        // 自动重连的那一次也没连上（网络还没好、服务器还在重启）：接着试，间隔越来越长。
        // 原来只试一次——第一次没连上就停了，那一串越来越长的间隔从来没用上
        const network =
          ev.reason === "disconnected" ||
          (ev.reason === "failed" && autoAttempt.current && RETRY_CODES.has(ev.code ?? "") && !wasAsked(sessionId));
        if (network && autoReconnectRef.current && reconnectAttempt.current < RECONNECT_MAX) {
          const delay = RECONNECT_DELAYS[Math.min(reconnectAttempt.current, RECONNECT_DELAYS.length - 1)];
          reconnectAttempt.current += 1;
          const nth = reconnectAttempt.current > 1 ? `第 ${reconnectAttempt.current} 次，` : "";
          term.write(`\r\n${color(ev.message)}  ${ANSI.dim(`· ${delay} 秒后自动重连（${nth}按任意键取消）`)}\r\n`);
          scheduleReconnect(delay);
        } else {
          const gaveUp = network && autoReconnectRef.current;
          term.write(`\r\n${color(ev.message)}  ${ANSI.dim(gaveUp ? `· 自动重连了 ${RECONNECT_MAX} 次都没连上，不再自动试了 · 按回车重新连接` : "· 按回车重新连接")}\r\n`);
          // 快速连接是拿密码去登录的：登不上多半是这台服务器只认私钥。原来只有一句「认证失败」，不知道下一步怎么办
          if (ev.reason === "failed" && targetRef.current.type === "adhoc" && ev.message.startsWith("认证失败"))
            term.write(ANSI.dim("快速连接是用密码登录的。这台服务器要用私钥的话：点上面的「保存为连接」，在连接设置里把认证方式改成「私钥」") + "\r\n");
        }
      }
    });

    // 等监听挂上的这一小会儿里，这个窗格可能已经关掉、取消了，或者又发起了新的一次连接
    // （开发模式下组件是「挂载 → 卸载 → 再挂载」，每个终端都会走到这里）。
    // 这一次就不能再去登录了：那边的「关闭」早就发过了（当时后端还没有这个会话，什么都没关），
    // 再去登录的话服务器上会多出一个没有人管的会话，一直连到 Qimen 退出
    if (sessionRef.current !== sessionId) {
      unlisten();
      return;
    }
    unlistenRef.current = unlisten;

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
      // 「打开」还在路上的时候窗格关了 / 取消了：那一次「关闭」可能比「打开」先到后端（等于没关），这里补关一次
      if (sessionRef.current !== sessionId) sshApi.close(sessionId).catch(() => {});
    } catch (e) {
      unlisten();
      // 已经被取消 / 被新的一次连接顶掉了：不再往终端里写
      if (sessionRef.current !== sessionId) return;
      term.write(`\r\n${ANSI.red(errorMessage(e))}  ${ANSI.dim("· 按回车重试")}\r\n`);
      updatePhase("closed");
    }
  }, [tabId, updatePhase, cancelCountdown, scheduleReconnect]);

  // 标签右键菜单里的「重新连接」：点到名的窗格里，已经断开的重新连
  useEffect(() => {
    const on = (e: Event) => {
      if ((e as CustomEvent<string[]>).detail.includes(tabId) && phaseRef.current === "closed") void connect();
    };
    window.addEventListener(RECONNECT_PANES, on);
    return () => window.removeEventListener(RECONNECT_PANES, on);
  }, [tabId, connect]);

  /** 把键盘交还给这个终端（用户正在别的输入框里打字时不抢） */
  const refocus = useCallback(() => {
    requestAnimationFrame(() => {
      if (!userTypingElsewhere()) termRef.current?.focus();
    });
  }, []);

  /** 还在握手 / 等回答的时候不想连了：后端直接中止（之后不会再有事件回来），这里自己收尾 */
  const cancelConnect = useCallback(() => {
    const sid = sessionRef.current;
    if (!sid || phaseRef.current !== "connecting") return;
    sessionRef.current = "";
    unlistenRef.current?.();
    unlistenRef.current = null;
    usePrompts.getState().dropSession(sid);
    sshApi.close(sid).catch(() => {});
    termRef.current?.write(`\r\n${ANSI.yellow("已取消连接")}  ${ANSI.dim("· 按回车重新连接")}\r\n`);
    updatePhase("closed");
    refocus();
  }, [updatePhase, refocus]);

  /**
   * 粘贴。带换行的文字先给用户看一眼：终端里的程序没开「整段粘贴」（bracketed paste）时，每个换行都是一次回车，
   * shell 会把每一行当成一条命令立刻执行——剪贴板里是什么往往记不清，在生产服务器上手滑一下就是几条命令跑出去。
   * 程序开了整段粘贴的（新一点的 bash / zsh、vim）是整段收下、等用户自己回车，不用问
   */
  const pasteText = useCallback((text: string) => {
    const term = termRef.current;
    if (!term || !text) return;
    if (phaseRef.current === "connected" && getSettings().confirmMultilinePaste && /[\r\n]/.test(text) && !term.modes.bracketedPasteMode) {
      setPasteAsk(text);
      return;
    }
    term.paste(text);
  }, []);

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
    term.options.rightClickSelectsWord = rightClickSelects(settings);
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
      rightClickSelectsWord: rightClickSelects(settings),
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
      // 测试用：模拟服务器发来的输出（比如程序打开 / 关掉「整段粘贴」）
      (el as HTMLDivElement & { feed?: (data: string) => Promise<void> }).feed = (data) => new Promise((done) => term.write(data, done));
      (el as HTMLDivElement & { readOptions?: () => unknown }).readOptions = () => ({ ...term.options });
      (el as HTMLDivElement & { readModes?: () => unknown }).readModes = () => ({ ...term.modes, alt: term.buffer.active.type === "alternate" });
      (el as HTMLDivElement & { readText?: () => string }).readText = () => {
        const b = term.buffer.active;
        const lines: string[] = [];
        for (let i = 0; i < b.length; i++) lines.push(b.getLine(i)?.translateToString(true) ?? "");
        return lines.join("\n");
      };
    }
    searchRef.current = search;
    search.onDidChangeResults((e) => setFound({ index: e.resultIndex, count: e.resultCount }));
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
      if (m) {
        const dir = osc7Path(m[1]);
        if (dir) setShellCwd(dir);
      }
      return true;
    });
    term.onSelectionChange(() => {
      if (getSettings().copyOnSelect && term.hasSelection() && !quietCopy.current) writeClipboard(term.getSelection());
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
        readClipboard().then(pasteText);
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
      readClipboard().then(pasteText);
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
      // 窗格没了，会话的监听也撤掉（原来一直留着，开一个终端就多留一个）
      unlistenRef.current?.();
      unlistenRef.current = null;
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
    quietCopy.current = true;
    try {
      const hit = dir === 1 ? s.findNext(searchText, opts) : s.findPrevious(searchText, opts);
      // 一处都没有时插件不一定会报结果数：自己记一下，好说「没有匹配」
      if (!hit) setFound({ index: -1, count: 0 });
    } finally {
      setTimeout(() => (quietCopy.current = false), 0);
    }
  };
  const closeSearch = () => {
    setSearchOpen(false);
    setFound(null);
    searchRef.current?.clearDecorations();
    termRef.current?.focus();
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

  // 别处做完事把键盘交还给终端（只有焦点窗格响应）
  useEffect(() => {
    if (!focused) return;
    window.addEventListener(FOCUS_TERMINAL, refocus);
    return () => window.removeEventListener(FOCUS_TERMINAL, refocus);
  }, [focused, refocus]);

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
        {phase === "connecting" && (
          <button className="flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-hover" title="不连了（地址填错了、对方一直没反应的时候不用干等）" onClick={cancelConnect}>
            <CircleSlash size={11} /> 取消
          </button>
        )}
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
                <button
                  className="rounded p-1 hover:bg-hover"
                  title="拆成独立标签"
                  aria-label="拆成独立标签"
                  onClick={() => {
                    split.detach?.();
                    refocus();
                  }}
                >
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
            onClick={() => {
              setSftpOpen((v) => {
                localStorage.setItem(SFTP_OPEN_KEY, v ? "0" : "1");
                return !v;
              });
              // 点完这些按钮，键盘回到终端（原来要再点一下终端才能接着打字）
              refocus();
            }}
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
            <button
              className="flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-hover"
              onClick={() => {
                void connect(countdown !== null);
                refocus();
              }}
            >
              <RotateCw size={12} /> {countdown !== null ? `立即重连（${countdown}s）` : "重新连接"}
            </button>
          )}
          <button
            className="rounded p-1 hover:bg-hover"
            title={`查找（${formatShortcut("mod+f", true)}）`}
            onClick={() => (searchOpen ? closeSearch() : setSearchOpen(true))}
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
            onChange={(e) => {
              setSearchText(e.target.value);
              setFound(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") doSearch(e.shiftKey ? -1 : 1);
              if (e.key === "Escape") closeSearch();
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
          {/* 找到几处、现在是第几处；一处都没有要说出来（原来按了回车什么反应都没有，分不清是没找到还是没在找） */}
          {found && searchText && (
            <span className={`text-[11px] ${found.count === 0 ? "text-danger" : "text-muted"}`} role="status" data-find-result>
              {found.count === 0 ? "没有匹配" : found.index >= 0 ? `${found.index + 1} / ${found.count}` : `${found.count} 处`}
            </span>
          )}
          <button className="rounded p-1 hover:bg-hover" onClick={closeSearch} title="关闭">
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
      <PromptHost sessionPrefix={`${tabId}:`} visible={active} canRemember={target.type !== "adhoc"} />
      {pasteAsk !== null && (
        <PasteConfirm
          text={pasteAsk}
          onCancel={() => {
            setPasteAsk(null);
            refocus();
          }}
          onPaste={(never) => {
            if (never) useSettings.getState().update({ confirmMultilinePaste: false });
            const text = pasteAsk;
            setPasteAsk(null);
            termRef.current?.paste(text);
            refocus();
          }}
        />
      )}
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
