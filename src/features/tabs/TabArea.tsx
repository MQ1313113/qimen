import { Megaphone, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import * as ContextMenu from "@radix-ui/react-context-menu";

import { ConfirmDialog, KindIcon } from "../../components/ui";
import type { Connection, ConnectionKind } from "../../lib/ipc";
import { DRIVER_LABEL, ENV_CLASS, ENV_LABEL, KINDS } from "../../lib/kinds";
import { formatShortcut } from "../../lib/shortcuts";
import { useConnections } from "../../stores/connections";
import { usePrompts } from "../../stores/prompts";
import { closeWarning, tabStatus, useTabs, type Tab } from "../../stores/tabs";
import { DbView } from "../db/DbView";
import { RedisView } from "../redis/RedisView";
import { useBroadcast } from "../ssh/broadcast";
import { ComposeBar } from "../ssh/ComposeBar";
import { RECONNECT_PANES } from "../ssh/TerminalView";

/** 已有内置驱动的数据库类型 */
const DB_KINDS: ConnectionKind[] = ["mysql", "click_house", "postgres", "kingbase", "sqlite", "sql_server"];
import { PaneLayer } from "./PaneTree";

/** 各类型在哪个里程碑实现（占位页提示用） */
function milestone(): string {
  return "M4：数据库客户端（第二批 / JDBC 桥）";
}

export function TabArea() {
  const { tabs, activeId, activate, requestClose, confirmCloseId, cancelClose, close, confirmCloseMany, requestCloseMany, closeMany, confirmClosePaneId, closePane, duplicateTab, moveTab, moveTabTo } = useTabs();
  // 拖动标签换位置：按住往左 / 右拖过旁边的标签就和它换位（和浏览器标签一样）。不拖（没挪过 6 像素）就只是原来的点击切换
  const tablistRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState<string | null>(null);
  const beginDrag = (e: React.MouseEvent, id: string) => {
    if (e.button !== 0) return;
    const startX = e.clientX;
    let started = false;
    const onMove = (ev: MouseEvent) => {
      if (!started) {
        if (Math.abs(ev.clientX - startX) < 6) return;
        started = true;
        setDragging(id);
      }
      const list = tablistRef.current;
      if (!list) return;
      const els = Array.from(list.querySelectorAll<HTMLElement>('[role="tab"]'));
      if (els.length === 0) return;
      let to = -1;
      for (let i = 0; i < els.length; i++) {
        const r = els[i].getBoundingClientRect();
        if (ev.clientX >= r.left && ev.clientX <= r.right) {
          to = i;
          break;
        }
      }
      if (to < 0) to = ev.clientX < els[0].getBoundingClientRect().left ? 0 : els.length - 1;
      const cur = useTabs.getState().tabs.findIndex((t) => t.id === id);
      if (cur !== to) moveTabTo(id, to);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      setDragging(null);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };
  const connections = useConnections((s) => s.connections);
  const byId = new Map(connections.map((c) => [c.id, c]));

  const isSshTab = (t: Tab) => {
    const c = t.connId ? byId.get(t.connId) : undefined;
    return c?.kind === "ssh" || (!t.connId && !!t.adhoc);
  };
  const sshTabs = tabs.filter(isSshTab);
  const composeOpen = useBroadcast((s) => s.open);
  const setComposeOpen = useBroadcast((s) => s.setOpen);
  const activeIsSsh = sshTabs.some((t) => t.id === activeId);

  // 哪些标签在等用户回答（密码、主机指纹、动态口令…）。提问的对话框只在标签显示着的时候弹：
  // 重启后一口气恢复好几个标签、后台的标签自动重连时，等着的那几个原来只有一个闪着的小黄点，
  // 3 分钟没人理就按取消处理、连接失败，要挨个点过去才知道
  const asking = usePrompts((s) => s.queue);
  const waiting = (t: Tab) =>
    asking.some(
      (p) =>
        Object.keys(t.panes).some((id) => p.sessionId.startsWith(`${id}:`)) ||
        (!!t.connId && (p.sessionId.startsWith(`redis-tunnel-${t.connId}`) || p.sessionId.startsWith(`db-tunnel-${t.connId}`))),
    );

  // 当前标签滚进标签栏里看得到的地方：标签多到一排放不下时，新开的、用快捷键切过去的可能在外面
  useEffect(() => {
    document.querySelector('[role="tab"][aria-selected="true"]')?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [activeId, tabs.length]);

  if (tabs.length === 0) return <Welcome />;
  // 要关的那个标签里有没提交的修改（数据库）：确认框里说的是这件事
  const closeWarn = confirmCloseId ? closeWarning(confirmCloseId) : null;

  const titleOf = (connId: string | null, adhoc?: Tab["adhoc"]) => {
    const c = connId ? byId.get(connId) : undefined;
    if (c) return c.name;
    if (adhoc) return `${adhoc.username ? adhoc.username + "@" : ""}${adhoc.host}`;
    return "（已删除）";
  };
  const tabTitle = (t: Tab) => {
    const n = Object.keys(t.panes).length;
    return titleOf(t.connId, t.adhoc) + (n > 1 ? `（${n}）` : "");
  };
  /** 悬停时多说两句：连的是哪（几个会话连同一台、名字被截成一样的几个字时靠它分辨）、现在什么状态 */
  const tabHint = (t: Tab) => {
    const c = t.connId ? byId.get(t.connId) : undefined;
    const where = c
      ? c.kind === "sqlite"
        ? String(c.options.filePath ?? "")
        : `${c.username ? c.username + "@" : ""}${c.host}${c.port ? ":" + c.port : ""}`
      : t.adhoc
        ? `${t.adhoc.username || "root"}@${t.adhoc.host}${t.adhoc.port ? ":" + t.adhoc.port : ""}`
        : "";
    const panes = Object.values(t.panes);
    const ssh = isSshTab(t);
    const dropped = panes.filter((p) => p.status === "closed").length;
    const state = !ssh ? "" : panes.length > 1 ? `${panes.length} 个窗格${dropped ? `，其中 ${dropped} 个断开了` : ""}` : { connected: "已连接", connecting: "连接中", closed: "未连接", idle: "" }[tabStatus(t)];
    return [tabTitle(t), where, state].filter(Boolean).join("\n");
  };

  return (
    <div className="flex h-full flex-col">
      <div className="flex h-[34px] shrink-0 border-b border-line bg-panel">
      {/* 标签多到一排放不下时横向滚动。不显示滚动条：标签栏一共才 33 像素高，系统的横向滚动条会盖住标签的下半截
          （点上去点到的是滚动条）；Windows 和接了鼠标的 Mac 上滚动条是一直占着地方的，半个标签栏都没了。鼠标滚轮直接左右滚 */}
      <div
        ref={tablistRef}
        className="flex min-w-0 flex-1 items-end overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        role="tablist"
        onWheel={(e) => {
          if (e.deltaY !== 0 && e.deltaX === 0) e.currentTarget.scrollLeft += e.deltaY;
        }}
      >
        {tabs.map((t) => {
          const c = t.connId ? byId.get(t.connId) : undefined;
          const kind: ConnectionKind | undefined = c?.kind ?? (t.adhoc ? "ssh" : undefined);
          const isActive = t.id === activeId;
          const env = c?.env ?? "local";
          const idx = tabs.indexOf(t);
          const others = tabs.filter((x) => x.id !== t.id).map((x) => x.id);
          const left = tabs.slice(0, idx).map((x) => x.id);
          const right = tabs.slice(idx + 1).map((x) => x.id);
          return (
            <ContextMenu.Root key={t.id}>
            <ContextMenu.Trigger asChild>
            <div
              role="tab"
              aria-selected={isActive}
              onMouseDown={(e) => {
                if (e.button !== 0) return;
                activate(t.id);
                beginDrag(e, t.id);
              }}
              onAuxClick={(e) => e.button === 1 && requestClose(t.id)}
              data-tab-dragging={dragging === t.id || undefined}
              // 标签多时按比例缩窄（最窄 96px，保证标题还能看到几个字），再放不下才横向滚动
              className={`group relative flex h-[30px] max-w-[220px] min-w-[96px] flex-[1_1_180px] items-center gap-1.5 border-r border-line pl-2 text-[12px] ${
                isActive ? "bg-bg pr-6" : "pr-2 text-muted hover:bg-hover hover:pr-6"
              } ${dragging === t.id ? "opacity-60" : ""}`}
              title={tabHint(t)}
            >
              <span className={`absolute top-0 right-0 left-0 h-[2px] ${isActive && env !== "prod" ? "bg-accent" : ENV_CLASS[env]}`} />
              {kind && (
                <span className="shrink-0">
                  <KindIcon kind={kind} size={14} />
                </span>
              )}
              <span className="min-w-0 truncate">{tabTitle(t)}</span>
              {!isActive && waiting(t) && (
                <span className="shrink-0 rounded bg-amber-500 px-1 text-[10px] leading-4 font-medium text-white" data-tab-waiting title="这个标签在等你输入（密码、主机指纹确认…）。点过去回答；3 分钟没有回答会按取消处理">
                  等输入
                </span>
              )}
              {kind === "ssh" && <StatusDot status={tabStatus(t)} dropped={Object.values(t.panes).filter((p) => p.status === "closed").length} />}
              {/* 关闭按钮浮在右侧：非活动标签不占位，悬停才出现，窄标签把空间留给标题 */}
              <button
                className={`absolute top-1/2 right-1 -translate-y-1/2 rounded p-1 hover:bg-hover ${isActive ? "" : "hidden group-hover:block"}`}
                onMouseDown={(e) => e.stopPropagation()}
                onClick={() => requestClose(t.id)}
                aria-label="关闭标签"
              >
                <X size={12} />
              </button>
            </div>
            </ContextMenu.Trigger>
            <ContextMenu.Portal>
              <ContextMenu.Content className={menuCls}>
                {kind === "ssh" && <TabMenuItem onSelect={() => duplicateTab(t.id)}>复制标签（同一连接再开一个会话）</TabMenuItem>}
                {/* 断开了的会话：不用先切过去再按回车（分屏里断了好几个的时候一次都连上） */}
                {kind === "ssh" && (
                  <TabMenuItem disabled={closedPanes(t).length === 0} onSelect={() => window.dispatchEvent(new CustomEvent(RECONNECT_PANES, { detail: closedPanes(t) }))}>
                    重新连接{closedPanes(t).length > 1 ? `（${closedPanes(t).length} 个断开的窗格）` : ""}
                  </TabMenuItem>
                )}
                <TabMenuItem disabled={idx === 0} onSelect={() => moveTab(t.id, -1)}>
                  左移
                </TabMenuItem>
                <TabMenuItem disabled={idx === tabs.length - 1} onSelect={() => moveTab(t.id, 1)}>
                  右移
                </TabMenuItem>
                <ContextMenu.Separator className="my-1 h-px bg-line" />
                <TabMenuItem onSelect={() => requestClose(t.id)}>关闭</TabMenuItem>
                <TabMenuItem
                  disabled={others.length === 0}
                  onSelect={() => {
                    // 留下的就是右键的这个：先切过去，关完别的正好停在它上面
                    activate(t.id);
                    requestCloseMany(others);
                  }}
                >
                  关闭其他标签
                </TabMenuItem>
                <TabMenuItem disabled={left.length === 0} onSelect={() => requestCloseMany(left)}>
                  关闭左侧标签
                </TabMenuItem>
                <TabMenuItem disabled={right.length === 0} onSelect={() => requestCloseMany(right)}>
                  关闭右侧标签
                </TabMenuItem>
                <ContextMenu.Separator className="my-1 h-px bg-line" />
                <TabMenuItem onSelect={() => requestCloseMany(tabs.map((x) => x.id))}>关闭全部标签</TabMenuItem>
              </ContextMenu.Content>
            </ContextMenu.Portal>
            </ContextMenu.Root>
          );
        })}
      </div>
        {activeIsSsh && (
          <button
            className={`mx-1 my-auto shrink-0 rounded p-1 hover:bg-hover ${composeOpen ? "text-accent" : "text-muted"}`}
            title={`撰写栏：把命令发到多个终端 / 命令片段（${formatShortcut("mod+shift+b")}）`}
            aria-label="撰写栏"
            aria-pressed={composeOpen}
            onClick={() => setComposeOpen(!composeOpen)}
          >
            <Megaphone size={14} />
          </button>
        )}
      </div>
      <div className="relative min-h-0 flex-1">
        {/* 所有 SSH 窗格放在同一层（切换标签只隐藏，合并 / 拆出不重建终端） */}
        <div className="absolute inset-0">
          <PaneLayer tabs={sshTabs} activeId={activeId} titleOf={titleOf} />
        </div>
        {tabs.map((t) => {
          const c = t.connId ? byId.get(t.connId) : undefined;
          if (!c || isSshTab(t)) return null;
          const active = t.id === activeId;
          // Redis 视图保持挂载（切换标签只隐藏），避免每次切回来都重连
          if (c.kind === "redis") {
            return (
              <div key={t.id} className="absolute inset-0 bg-bg" style={{ visibility: active ? "visible" : "hidden" }}>
                <RedisView conn={c} active={active} tabId={t.id} />
              </div>
            );
          }
          if (DB_KINDS.includes(c.kind)) {
            return (
              <div key={t.id} className="absolute inset-0 bg-bg" style={{ visibility: active ? "visible" : "hidden" }}>
                <DbView conn={c} active={active} tabId={t.id} />
              </div>
            );
          }
          if (!active) return null;
          return (
            <div key={t.id} className="absolute inset-0 overflow-auto bg-bg">
              <Placeholder conn={c} />
            </div>
          );
        })}
      </div>
      {composeOpen && activeIsSsh && <ComposeBar />}
      <ConfirmDialog
        open={confirmCloseId !== null}
        title={closeWarn ? "关闭标签" : "关闭会话"}
        message={closeWarn ?? "该标签的 SSH 会话仍处于连接状态，关闭后会话将断开。确定关闭吗？"}
        confirmText={closeWarn ? "放弃修改并关闭" : "关闭"}
        tone={closeWarn ? "danger" : "normal"}
        onClose={cancelClose}
        onConfirm={async () => {
          if (confirmCloseId) close(confirmCloseId);
        }}
      />
      <ConfirmDialog
        open={confirmClosePaneId !== null && tabs.some((t) => confirmClosePaneId in t.panes)}
        title="关闭窗格"
        message={(() => {
          const t = tabs.find((x) => confirmClosePaneId !== null && confirmClosePaneId in x.panes);
          const pane = t && confirmClosePaneId ? t.panes[confirmClosePaneId] : undefined;
          return `这个窗格（${pane ? titleOf(pane.connId, pane.adhoc) : ""}）的 SSH 会话还连着，关闭后会话将断开。确定关闭吗？`;
        })()}
        confirmText="关闭"
        tone="normal"
        onClose={cancelClose}
        onConfirm={async () => {
          if (confirmClosePaneId) closePane(confirmClosePaneId);
        }}
      />
      <ConfirmDialog
        open={confirmCloseMany !== null}
        title="关闭多个标签"
        message={(() => {
          const ids = new Set(confirmCloseMany ?? []);
          const targets = tabs.filter((t) => ids.has(t.id));
          const live = targets.filter((t) => tabStatus(t) === "connected").length;
          const unsaved = targets.filter((t) => closeWarning(t.id)).length;
          const parts = [live ? `${live} 个的 SSH 会话还连着，关闭后会话将断开` : "", unsaved ? `${unsaved} 个里有没提交的表格修改，关闭后这些修改会丢失` : ""].filter(Boolean);
          return `要关闭 ${targets.length} 个标签，其中 ${parts.join("；")}。确定关闭吗？`;
        })()}
        confirmText="全部关闭"
        tone={(confirmCloseMany ?? []).some((id) => closeWarning(id)) ? "danger" : "normal"}
        onClose={cancelClose}
        onConfirm={async () => {
          if (confirmCloseMany) closeMany(confirmCloseMany);
        }}
      />
    </div>
  );
}

const menuCls = "z-50 min-w-[160px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";

/** 这个标签里已经断开的窗格 */
const closedPanes = (t: Tab) =>
  Object.values(t.panes)
    .filter((p) => p.status === "closed")
    .map((p) => p.id);

function TabMenuItem({ children, onSelect, disabled }: { children: ReactNode; onSelect: () => void; disabled?: boolean }) {
  return (
    <ContextMenu.Item
      disabled={disabled}
      className="flex cursor-default items-center rounded px-2 py-1 outline-none data-[disabled]:text-muted data-[disabled]:opacity-50 data-[highlighted]:bg-accent data-[highlighted]:text-white"
      onSelect={onSelect}
    >
      {children}
    </ContextMenu.Item>
  );
}

function StatusDot({ status, dropped }: { status: ReturnType<typeof tabStatus>; dropped: number }) {
  // 分屏的标签里有窗格断开了、别的还连着：不能只是一个绿点（断了的那个被它盖住，看不出来）
  const partial = status === "connected" && dropped > 0;
  const cls = partial ? "bg-amber-500" : status === "connected" ? "bg-green-500" : status === "connecting" ? "animate-pulse bg-amber-500" : "bg-gray-400";
  const label = partial ? `有 ${dropped} 个窗格断开了` : status === "connected" ? "已连接" : status === "connecting" ? "连接中" : "未连接";
  return <span className={`inline-block h-1.5 w-1.5 shrink-0 rounded-full ${cls}`} title={label} data-tab-status={partial ? "partial" : status} />;
}

function Placeholder({ conn }: { conn: Connection }) {
  const meta = KINDS[conn.kind];
  const tunnel = useConnections((s) => s.connections.find((c) => c.id === conn.tunnelId));
  const rows: [string, string][] = [
    ["类型", meta.label],
    ["地址", conn.kind === "sqlite" ? String(conn.options.filePath ?? "") : `${conn.host}${conn.port ? ":" + conn.port : ""}`],
    ["用户", conn.username || "—"],
    ["环境", ENV_LABEL[conn.env]],
    ["驱动", DRIVER_LABEL[conn.driverMode]],
    ["隧道", tunnel ? tunnel.name : "直连"],
    ["已存凭据", conn.savedSecrets.length ? conn.savedSecrets.join("、") : "无"],
  ];
  return (
    <div className="flex h-full items-center justify-center">
      <div className="w-[380px] rounded-lg border border-line p-5">
        <div className="mb-4 flex items-center gap-2">
          <KindIcon kind={conn.kind} size={24} />
          <span className="text-[15px] font-semibold">{conn.name}</span>
        </div>
        <table className="selectable w-full text-[12px]">
          <tbody>
            {rows.map(([k, v]) => (
              <tr key={k}>
                <td className="w-20 py-0.5 text-muted">{k}</td>
                <td className="py-0.5 break-all">{v}</td>
              </tr>
            ))}
          </tbody>
        </table>
        <div className="mt-4 rounded bg-panel px-3 py-2 text-[12px] text-muted">该类型的连接功能将在 {milestone()} 实现。</div>
      </div>
    </div>
  );
}

function Welcome() {
  const tips: [string, string][] = [
    [formatShortcut("mod+k"), "快速打开连接"],
    [formatShortcut("mod+n"), "新建连接"],
    [formatShortcut("mod+f"), "搜索连接树 / 终端内查找"],
    [formatShortcut("mod+w"), "关闭标签 / 窗格"],
    [formatShortcut("mod+d") + " / " + formatShortcut("mod+shift+d"), "分屏（与其他标签并排）"],
    [formatShortcut("mod+]"), "切换到下一个窗格"],
    [formatShortcut("mod+1"), "切换到第 1–9 个标签"],
  ];
  return (
    <div className="flex h-full flex-col items-center justify-center gap-6 text-muted">
      <div className="text-[28px] font-light tracking-[0.3em] text-fg">QIMEN</div>
      <table className="text-[12px]">
        <tbody>
          {tips.map(([k, v]) => (
            <tr key={v}>
              <td className="py-1 pr-4 text-right font-mono">{k}</td>
              <td className="py-1">{v}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <div className="text-[12px]">双击左侧连接即可打开</div>
    </div>
  );
}
