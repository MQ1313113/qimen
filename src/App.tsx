import { Network, Rocket, Settings } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { useBroadcast } from "./features/ssh/broadcast";
import { ConnectionDialog } from "./features/connections/ConnectionDialog";
import { ConnectionTree } from "./features/connections/ConnectionTree";
import { DeployWorkspace } from "./features/deploy/DeployWorkspace";
import { QuickOpen } from "./features/connections/QuickOpen";
import { TooltipLayer } from "./components/TooltipLayer";
import { SettingsDialog } from "./features/settings/SettingsDialog";
import { TabArea } from "./features/tabs/TabArea";
import { formatShortcut, inTerminal, useShortcuts } from "./lib/shortcuts";
import { useConnections } from "./stores/connections";
import { loadSnapshot, useTabs } from "./stores/tabs";
import { useSettings } from "./stores/settings";

const SIDEBAR_KEY = "qimen.sidebarWidth";

/** 侧栏最上面的切换：连接（连接树 + 标签）/ 部署 */
function WorkspaceSwitch({ deploy, onChange }: { deploy: boolean; onChange: (deploy: boolean) => void }) {
  const item = (on: boolean, label: string, hint: string, icon: React.ReactNode, target: boolean) => (
    <button
      className={`flex h-6 flex-1 items-center justify-center gap-1 rounded text-[12px] ${on ? "bg-bg font-medium shadow-sm" : "text-muted hover:text-fg"}`}
      title={hint}
      aria-pressed={on}
      onClick={() => onChange(target)}
    >
      {icon}
      {label}
    </button>
  );
  return (
    <div className="flex shrink-0 gap-1 border-b border-line bg-panel p-1.5" data-workspace-switch>
      <div className="flex flex-1 gap-0.5 rounded-md bg-hover p-0.5">
        {item(!deploy, "连接", "连接树和打开的标签", <Network size={13} />, false)}
        {item(deploy, "部署", "把集群装到连接树里的服务器上", <Rocket size={13} />, true)}
      </div>
    </div>
  );
}

export default function App() {
  const { load, connections, loaded, toast, setToast } = useConnections();
  const tabs = useTabs();
  const [quickOpen, setQuickOpen] = useState(false);
  const [newConn, setNewConn] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [deployOpen, setDeployOpen] = useState(false);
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
    const usable = snap.tabs.filter((t) => t.connIds.every((id) => alive.has(id)));
    if (usable.length > 0) useTabs.getState().restore({ ...snap, tabs: usable });
  }, [loaded, connections, tabs.tabs.length]);

  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 6000);
    return () => clearTimeout(t);
  }, [toast, setToast]);

  const openSplit = (dir: "row" | "col") => {
    const t = tabs.tabs.find((x) => x.id === tabs.activeId);
    if (!t) return;
    if (tabs.tabs.length > 1) {
      const btn = document.querySelector<HTMLButtonElement>(`[data-pane-id="${t.focusedPane}"] button[aria-label="${dir === "row" ? "左右分屏" : "上下分屏"}"]`);
      btn?.click();
    } else {
      tabs.splitPane(t.focusedPane, dir);
    }
  };

  useShortcuts({
    "mod+k": () => setQuickOpen(true),
    "mod+n": () => setNewConn(true),
    "mod+,": () => setSettingsOpen(true),
    "mod+f": () => {
      if (inTerminal()) window.dispatchEvent(new Event("qimen:terminal-find"));
      else searchRef.current?.focus();
    },
    "mod+w": () => {
      const t = tabs.tabs.find((x) => x.id === tabs.activeId);
      if (!t) return;
      // 多窗格时只关当前窗格；单窗格关整个标签（已连接会确认）
      if (Object.keys(t.panes).length > 1) tabs.closePane(t.focusedPane);
      else tabs.requestClose(t.id);
    },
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

  return (
    <div className="flex h-full flex-col">
      {/* isolate：这一块自成一层。里面的部署页面再怎么垫高，也压不到对话框上面
          （对话框挂在 body 末尾；不隔开的话 z-20 的部署页面会把它盖住——踩过的坑） */}
      <div className="relative isolate flex min-h-0 flex-1">
        {/* 部署工作区盖在连接树和标签上面：下面的终端 / 查询标签不卸载，回来时原样还在 */}
        {deployOpen && (
          <div className="absolute inset-0 z-20">
            <DeployWorkspace sidebarWidth={sidebar} switcher={<WorkspaceSwitch deploy onChange={setDeployOpen} />} />
          </div>
        )}
        {/* 被盖住的时候不接收键盘和鼠标，辅助技术也不读它 */}
        <div className="flex min-h-0 min-w-0 flex-1" inert={deployOpen} aria-hidden={deployOpen || undefined}>
          <aside style={{ width: sidebar }} className="flex shrink-0 flex-col border-r border-line">
            <WorkspaceSwitch deploy={false} onChange={setDeployOpen} />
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
        {toast && (
          <span className="ml-auto truncate text-danger" title={toast} onClick={() => setToast(null)}>
            {toast}
          </span>
        )}
        <button
          className={`${toast ? "" : "ml-auto"} rounded p-0.5 hover:bg-hover hover:text-fg`}
          title={`设置（${formatShortcut("mod+,")}）`}
          aria-label="设置"
          onClick={() => setSettingsOpen(true)}
        >
          <Settings size={13} />
        </button>
      </footer>
      <SettingsDialog open={settingsOpen} onClose={() => setSettingsOpen(false)} />

      <QuickOpen open={quickOpen} onClose={() => setQuickOpen(false)} />
      {newConn && (
        <ConnectionDialog target={{ editing: null, kind: "ssh", groupId: null }} onClose={() => setNewConn(false)} />
      )}
      <TooltipLayer />
    </div>
  );
}
