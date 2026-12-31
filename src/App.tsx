import { Settings } from "lucide-react";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useRef, useState } from "react";

import { useBroadcast } from "./features/ssh/broadcast";
import { DEFAULT_SETTINGS, FONT_SIZE_MAX, FONT_SIZE_MIN } from "./features/ssh/terminalSettings";
import { ConnectionDialog, lastNewKind } from "./features/connections/ConnectionDialog";
import { ConnectionTree } from "./features/connections/ConnectionTree";
import { DeployPrompts } from "./features/deploy/DeployPrompts";
import { DeployWorkspace } from "./features/deploy/DeployWorkspace";
import { FlashWorkspace } from "./features/flash/FlashWorkspace";
import { StressWorkspace } from "./features/stress/StressWorkspace";
import { ToolsHome } from "./features/nav/ToolsHome";
import { GitWorkspace } from "./features/git/GitWorkspace";
import { MqWorkspace } from "./features/mq/MqWorkspace";
import { rememberWorkspace, WorkspaceNav, workspaceTitle, type Workspace } from "./features/nav/WorkspaceNav";
import { QuickOpen } from "./features/connections/QuickOpen";
import { TooltipLayer } from "./components/TooltipLayer";
import { Toasts } from "./components/Toasts";
import { SettingsDialog } from "./features/settings/SettingsDialog";
import { useAutoBackupTimer } from "./features/settings/AutoBackup";
import { TabArea } from "./features/tabs/TabArea";
import { formatShortcut, inTerminal, useShortcuts } from "./lib/shortcuts";
import { useConnections } from "./stores/connections";
import { loadSnapshot, useTabs } from "./stores/tabs";
import { useSettings } from "./stores/settings";
import { pendingVersion, useUpdate } from "./stores/update";
import { useUpdateTimer } from "./features/settings/useUpdateTimer";
import { toastError } from "./stores/toast";

const SIDEBAR_KEY = "qimen.sidebarWidth";

export default function App() {
  const { load, connections, loaded, toast, setToast } = useConnections();
  const tabs = useTabs();
  const [quickOpen, setQuickOpen] = useState(false);
  const [newConn, setNewConn] = useState(false);
  /** 设置开着没有；"backup" = 开着，并且直接滚到「备份与恢复」那一节 */
  const [settingsOpen, setSettingsOpen] = useState<boolean | "backup" | "update">(false);
  // 别处请它打开设置（连接树空白处右键的「备份 / 恢复…」）
  useEffect(() => {
    const onOpen = (e: Event) => {
      const d = (e as CustomEvent<string>).detail;
      setSettingsOpen(d === "backup" || d === "update" ? d : true);
    };
    window.addEventListener("qimen:open-settings", onOpen);
    // macOS 应用菜单里的「设置…」（⌘,）是后端发事件过来的。和别的快捷键一样：有对话框开着的时候不理
    let off: (() => void) | undefined;
    let gone = false;
    listen("qimen://open-settings", () => {
      if (!document.querySelector('[role="dialog"][data-state="open"]')) setSettingsOpen(true);
    })
      .then((un) => {
        if (gone) un();
        else off = un;
      })
      .catch(() => {});
    return () => {
      gone = true;
      off?.();
      window.removeEventListener("qimen:open-settings", onOpen);
    };
  }, []);
  const [workspace, setWorkspace] = useState<Workspace>("conn");
  // 提示里的「查看」按钮：切到对应的页面（部署 / 压测）
  useEffect(() => {
    const onShow = (e: Event) => {
      const w = (e as CustomEvent<Workspace>).detail;
      if (!w) return;
      rememberWorkspace(w);
      setWorkspace(w);
    };
    window.addEventListener("qimen:show-workspace", onShow);
    return () => window.removeEventListener("qimen:show-workspace", onShow);
  }, []);
  // 定时自动备份：到点了在后台做一份（没开就什么都不做）
  useAutoBackupTimer();
  // 自动检查更新：启动一会儿之后，一天最多查一次；查到了底栏提示，不自己装
  useUpdateTimer();
  const newVersion = useUpdate((s) => pendingVersion(s.phase));
  const deployOpen = workspace !== "conn";

  // 窗口标题跟着当前标签走：任务栏、「窗口」菜单、调度中心里看得出这个窗口开着的是哪个连接（原来永远是「Qimen」）
  const activeTab = tabs.tabs.find((x) => x.id === tabs.activeId);
  const activeName = !activeTab
    ? null
    : activeTab.connId
      ? (connections.find((c) => c.id === activeTab.connId)?.name ?? null)
      : activeTab.adhoc
        ? `${activeTab.adhoc.username ? activeTab.adhoc.username + "@" : ""}${activeTab.adhoc.host}`
        : null;
  const wsTitle = workspaceTitle(workspace);
  const windowTitle = wsTitle ? `${wsTitle} — Qimen` : activeName ? `${activeName} — Qimen` : "Qimen";
  useEffect(() => {
    void import("@tauri-apps/api/window")
      .then(({ getCurrentWindow }) => getCurrentWindow().setTitle(windowTitle))
      .catch(() => {});
  }, [windowTitle]);
  const searchRef = useRef<HTMLInputElement>(null);
  const [sidebar, setSidebar] = useState(() => Number(localStorage.getItem(SIDEBAR_KEY)) || 260);

  useEffect(() => {
    load();
  }, [load]);

  // 恢复上次打开的标签：等连接列表加载完再做（只做一次；StrictMode 双挂载时也不会恢复两遍）。
  // 只恢复仍然存在的连接；被删掉的连接所在标签直接跳过
  const restored = useRef(false);
  useEffect(() => {
    if (restored.current || !loaded || tabs.tabs.length > 0) return;
    restored.current = true;
    if (!useSettings.getState().terminal.restoreSessions) return;
    const snap = loadSnapshot();
    if (!snap) return;
    const alive = new Set(connections.map((c) => c.id));
    const kindOf = new Map(connections.map((c) => [c.id, c.kind]));
    // 数据库 / Redis 一个连接只开一个标签（以前存下的快照里可能有两个）
    const seen = new Set<string>();
    const usable = snap.tabs.filter((t) => {
      if (!t.connIds.every((id) => alive.has(id))) return false;
      const first = t.connIds[0];
      if (first && kindOf.get(first) !== "ssh") {
        if (seen.has(first)) return false;
        seen.add(first);
      }
      return true;
    });
    if (usable.length > 0) useTabs.getState().restore({ ...snap, tabs: usable });
  }, [loaded, connections, tabs.tabs.length]);

  // 连接操作失败原来是底栏一行红字（6 秒没了，还常被截断）——统一走右下角的提示
  useEffect(() => {
    if (!toast) return;
    toastError(toast);
    setToast(null);
  }, [toast, setToast]);

  const openSplit = (dir: "row" | "col") => {
    const t = tabs.tabs.find((x) => x.id === tabs.activeId);
    if (!t) return;
    // 分屏是终端的事：数据库 / Redis 标签上按了不该多出一个看不见的窗格
    const kind = t.connId ? connections.find((c) => c.id === t.connId)?.kind : "ssh";
    if (kind !== "ssh") return;
    if (tabs.tabs.length > 1) {
      const btn = document.querySelector<HTMLButtonElement>(`[data-pane-id="${t.focusedPane}"] button[aria-label="${dir === "row" ? "左右分屏" : "上下分屏"}"]`);
      // 不能用 click()：这个下拉菜单是按「鼠标按下」打开的，代码里触发的 click 打不开它
      // （所以原来开着两个以上标签时，分屏的快捷键按了没反应）。菜单自己听这个事件
      btn?.dispatchEvent(new Event("qimen:open-menu"));
    } else {
      tabs.splitPane(t.focusedPane, dir);
    }
  };

  const zoomTerminal = (delta: 1 | -1 | 0) => {
    const t = tabs.tabs.find((x) => x.id === tabs.activeId);
    const kind = t ? (t.connId ? connections.find((c) => c.id === t.connId)?.kind : "ssh") : undefined;
    if (kind !== "ssh") return;
    const st = useSettings.getState();
    st.update({ fontSize: delta === 0 ? DEFAULT_SETTINGS.fontSize : Math.min(FONT_SIZE_MAX, Math.max(FONT_SIZE_MIN, st.terminal.fontSize + delta)) });
  };

  // 和标签 / 窗格有关的快捷键。部署页面盖在上面的时候不响应：按了动的是下面看不见的标签
  const tabKeys: Record<string, () => void> = deployOpen
    ? {}
    : {
        "mod+f": () => {
          if (inTerminal()) return void window.dispatchEvent(new Event("qimen:terminal-find"));
          // Redis 标签上找的是键：焦点放到键的搜索框里（原来跑到左边的「搜索连接」去了）
          const t = tabs.tabs.find((x) => x.id === tabs.activeId);
          const kind = t?.connId ? connections.find((c) => c.id === t.connId)?.kind : undefined;
          if (kind === "redis") {
            const find = new CustomEvent("qimen:redis-find", { cancelable: true });
            window.dispatchEvent(find);
            if (find.defaultPrevented) return;
          }
          searchRef.current?.focus();
        },
        "mod+w": () => {
          const t = tabs.tabs.find((x) => x.id === tabs.activeId);
          if (!t) return;
          // 数据库标签：先关里面当前的那个小标签（表 / 查询），里面都关完了才关整个连接。
          // 原来一按就把整个连接关掉，开着的查询页、没提交的修改一起没了
          const inner = new CustomEvent("qimen:close-inner", { cancelable: true });
          window.dispatchEvent(inner);
          if (inner.defaultPrevented) return;
          // 多窗格时只关当前窗格；单窗格关整个标签。会话还连着的都先确认
          tabs.requestClosePane(t.focusedPane);
        },
        // 终端字号：⌘+ / ⌘− 放大缩小，⌘0 回到默认（只在终端标签上；和设置里的「字号」是同一个值）
        "mod+=": () => zoomTerminal(1),
        "mod+shift+=": () => zoomTerminal(1),
        "mod+-": () => zoomTerminal(-1),
        "mod+0": () => zoomTerminal(0),
        // 分屏：有其他标签时弹出选择菜单；只有一个标签时直接同一连接再开一个
        "mod+d": () => openSplit("row"),
        "mod+shift+d": () => openSplit("col"),
        // 撰写栏（多终端发送 / 命令片段）
        "mod+shift+b": () => useBroadcast.getState().setOpen(!useBroadcast.getState().open),
        "mod+]": () => tabs.cycleFocus(1),
        "mod+[": () => tabs.cycleFocus(-1),
        "ctrl+tab": () => tabs.cycle(1),
        "ctrl+shift+tab": () => tabs.cycle(-1),
        ...Object.fromEntries(Array.from({ length: 9 }, (_, i) => [`mod+${i + 1}`, () => tabs.activateIndex(i)])),
      };
  useShortcuts({
    "mod+k": () => setQuickOpen(true),
    "mod+n": () => setNewConn(true),
    "mod+,": () => setSettingsOpen(true),
    ...tabKeys,
  });

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = sidebar;
    let w = startW;
    const onMove = (ev: MouseEvent) => {
      w = Math.min(520, Math.max(180, startW + ev.clientX - startX));
      setSidebar(w);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      localStorage.setItem(SIDEBAR_KEY, String(w));
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const nav = <WorkspaceNav workspace={workspace} onChange={setWorkspace} />;

  return (
    <div className="flex h-full flex-col">
      {/* isolate：这一块自成一层。里面的部署页面再怎么垫高，也压不到对话框上面
          （对话框挂在 body 末尾；不隔开的话 z-20 的部署页面会把它盖住——踩过的坑） */}
      <div className="relative isolate flex min-h-0 flex-1">
        {/* 部署工作区盖在连接树和标签上面：下面的终端 / 查询标签不卸载，回来时原样还在 */}
        {workspace !== "conn" && (
          <div className="absolute inset-0 z-20">
            {workspace === "deploy" && <DeployWorkspace sidebarWidth={sidebar} switcher={nav} />}
            {workspace === "flash" && <FlashWorkspace sidebarWidth={sidebar} switcher={nav} />}
            {workspace === "stress" && <StressWorkspace sidebarWidth={sidebar} switcher={nav} />}
            {workspace === "git" && <GitWorkspace sidebarWidth={sidebar} switcher={nav} />}
            {workspace === "mq" && <MqWorkspace sidebarWidth={sidebar} switcher={nav} />}
            {workspace === "tools" && <ToolsHome sidebarWidth={sidebar} switcher={nav} onOpen={(w) => { rememberWorkspace(w); setWorkspace(w); }} />}
          </div>
        )}
        {/* 被盖住的时候不接收键盘和鼠标，辅助技术也不读它 */}
        <div className="flex min-h-0 min-w-0 flex-1" inert={deployOpen} aria-hidden={deployOpen || undefined}>
          <aside style={{ width: sidebar }} className="flex shrink-0 flex-col border-r border-line">
            <WorkspaceNav workspace="conn" onChange={setWorkspace} />
            <div className="min-h-0 flex-1">
              <ConnectionTree searchRef={searchRef} />
            </div>
          </aside>
          <div className="w-1 shrink-0 cursor-col-resize hover:bg-accent/40" onMouseDown={startResize} />
          <main className="min-w-0 flex-1">
            <TabArea />
          </main>
        </div>
      </div>
      <footer className="flex h-[22px] shrink-0 items-center gap-4 border-t border-line bg-panel px-3 text-[11px] text-muted">
        <span>{connections.length} 个连接</span>
        <span>{tabs.tabs.length} 个标签</span>
        {newVersion && (
          <button
            className="ml-auto rounded px-1.5 text-accent hover:bg-hover"
            title="有新版本，点开看看更新了什么"
            data-update-badge
            onClick={() => setSettingsOpen("update")}
          >
            新版本 v{newVersion}
          </button>
        )}
        <button
          className={`${newVersion ? "" : "ml-auto"} rounded p-1 hover:bg-hover hover:text-fg`}
          title={`设置（${formatShortcut("mod+,")}）`}
          aria-label="设置"
          onClick={() => setSettingsOpen(true)}
        >
          <Settings size={13} />
        </button>
      </footer>
      <SettingsDialog open={settingsOpen !== false} section={settingsOpen === true || settingsOpen === false ? undefined : settingsOpen} onClose={() => setSettingsOpen(false)} />

      {/* 在部署页面里用 ⌘K 打开连接：切回「连接」，不然标签开在部署页面后面，看着像没反应 */}
      <QuickOpen
        open={quickOpen}
        onClose={() => setQuickOpen(false)}
        onOpened={() => setWorkspace("conn")}
        workspace={workspace}
        onNewConnection={() => setNewConn(true)}
        onOpenSettings={() => setSettingsOpen(true)}
        onWorkspace={(w) => {
          rememberWorkspace(w);
          setWorkspace(w);
        }}
      />
      {newConn && (
        <ConnectionDialog target={{ editing: null, kind: lastNewKind(), groupId: null }} onClose={() => setNewConn(false)} onOpened={() => setWorkspace("conn")} />
      )}
      <DeployPrompts />
      <TooltipLayer />
      <Toasts />
    </div>
  );
}
