import * as Dialog from "@radix-ui/react-dialog";
import { Cpu, Gauge, GitBranch, LayoutGrid, Plus, RefreshCw, Rocket, Server, Settings } from "lucide-react";
import { useMemo, useRef, useState, type ReactNode } from "react";

import { KindIcon, openerOfActive } from "../../components/ui";
import { ENV_CLASS, ENV_LABEL, KINDS } from "../../lib/kinds";
import { recentConnections } from "../../lib/recent";
import { formatShortcut } from "../../lib/shortcuts";
import { useConnections } from "../../stores/connections";
import { useTabs } from "../../stores/tabs";
import type { Workspace } from "../nav/WorkspaceNav";
import { groupPath } from "./ConnectionDialog";

/** 连接一次最多列这么多；再多的说一声，让用户接着输入缩小范围 */
const MAX = 50;

const WORKSPACES: { id: Workspace; label: string; keywords: string; icon: ReactNode }[] = [
  { id: "conn", label: "连接", keywords: "connections ssh terminal", icon: <Server size={14} /> },
  { id: "deploy", label: "部署", keywords: "deploy", icon: <Rocket size={14} /> },
  { id: "flash", label: "烧录", keywords: "flash mcu esp", icon: <Cpu size={14} /> },
  { id: "stress", label: "压测", keywords: "stress load test", icon: <Gauge size={14} /> },
  { id: "git", label: "Git", keywords: "git repo commit branch 仓库 提交 分支", icon: <GitBranch size={14} /> },
  { id: "tools", label: "工具箱", keywords: "tools toolbox", icon: <LayoutGrid size={14} /> },
];

interface Cmd {
  id: string;
  label: string;
  hint?: string;
  icon: ReactNode;
  /** 搜得到的别的词（英文、同义词） */
  keywords: string;
  run: () => void;
}

/**
 * ⌘K / Ctrl+K 快速打开：模糊匹配名称、主机、用户、类型、分组来打开连接；
 * 也能做别的事——新建连接、打开设置、切到别的工作区、刷新连接列表（输入命令的名字搜）。
 */
export function QuickOpen({
  open,
  onClose,
  onOpened,
  workspace = "conn",
  onNewConnection,
  onOpenSettings,
  onWorkspace,
}: {
  open: boolean;
  onClose: () => void;
  onOpened?: () => void;
  workspace?: Workspace;
  onNewConnection?: () => void;
  onOpenSettings?: () => void;
  onWorkspace?: (w: Workspace) => void;
}) {
  const { connections, groups } = useConnections();
  const openTab = useTabs((s) => s.open);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);
  // 关掉之后把焦点还给打开它之前的地方（键盘用户不会一下子掉到页面开头）
  const opener = useRef<HTMLElement | null>(null);

  const commands = useMemo<Cmd[]>(() => {
    const cmds: Cmd[] = [];
    if (onNewConnection) {
      cmds.push({ id: "new-connection", label: "新建连接…", hint: formatShortcut("mod+n"), icon: <Plus size={14} />, keywords: "new connection 新建 连接", run: onNewConnection });
    }
    if (onOpenSettings) {
      cmds.push({ id: "open-settings", label: "打开设置…", hint: formatShortcut("mod+,"), icon: <Settings size={14} />, keywords: "settings preferences 设置 偏好", run: onOpenSettings });
    }
    cmds.push({
      id: "refresh-connections",
      label: "刷新连接列表",
      icon: <RefreshCw size={14} />,
      keywords: "refresh reload 刷新 重新加载",
      run: () => void useConnections.getState().load(),
    });
    if (onWorkspace) {
      for (const w of WORKSPACES) {
        if (w.id === workspace) continue; // 已经在那一页了，不列
        cmds.push({
          id: `workspace-${w.id}`,
          label: `切换到「${w.label}」`,
          icon: w.icon,
          keywords: `workspace switch 切到 ${w.keywords}`,
          run: () => onWorkspace(w.id),
        });
      }
    }
    return cmds;
  }, [onNewConnection, onOpenSettings, onWorkspace, workspace]);

  /** 分组连同上级的名字（「生产 / 订单」）：搜得到，也显示在每一行的末尾——两个分组里各有一个 web-01 时才分得清 */
  const paths = useMemo(() => new Map(groups.map((g) => [g.id, groupPath(groups, g.id)])), [groups]);
  const { results, more } = useMemo(() => {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    // 最近打开过的排在前面（新的在前），别的照原来的顺序。
    // 原来不输入时列的是库里的顺序（各分组的第 1 条、各分组的第 2 条…），常用的那几个不一定在里面
    const rank = new Map((open ? recentConnections() : []).map((id, i) => [id, i]));
    const order = (id: string) => rank.get(id) ?? MAX * 1000;
    const all = connections
      .filter((c) => {
        // 部署服务器不在快速打开里出现（只在部署页面按项目配置、选用）
        if (c.deployProject != null) return false;
        const hay = [c.name, c.host, c.username, KINDS[c.kind].label, c.groupId ? paths.get(c.groupId) : ""].join(" ").toLowerCase();
        return terms.every((t) => hay.includes(t));
      })
      .sort((a, b) => order(a.id) - order(b.id));
    const shown = all.slice(0, MAX);
    const cmds = commands.filter((c) => {
      const hay = `${c.label} ${c.keywords}`.toLowerCase();
      return terms.every((t) => hay.includes(t));
    });
    return {
      results: [...shown.map((c) => ({ kind: "conn" as const, conn: c })), ...cmds.map((c) => ({ kind: "cmd" as const, cmd: c }))],
      more: Math.max(0, all.length - MAX),
      connCount: shown.length,
    };
  }, [connections, paths, query, open, commands]);

  const choose = (i: number) => {
    const item = results[i];
    if (!item) return;
    if (item.kind === "conn") {
      openTab(item.conn.id);
      onOpened?.();
      close();
    } else {
      // 先关掉面板再做事：要打开的对话框 / 切到的页面不会被这个面板挡着
      close();
      item.cmd.run();
    }
  };
  const close = () => {
    setQuery("");
    setIndex(0);
    onClose();
  };
  /** 用键盘换了一行：让它滚到看得见的地方（原来结果多于一屏时，高亮的那一行会跑到看不见的地方去） */
  const move = (to: number) => {
    setIndex(to);
    requestAnimationFrame(() => listRef.current?.querySelector('[data-active="true"]')?.scrollIntoView({ block: "nearest" }));
  };
  const rowCls = (i: number) => `flex h-8 items-center gap-2 px-4 text-[13px] ${i === index ? "bg-selected" : ""}`;

  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && close()}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 bg-black/20" />
        <Dialog.Content
          className="fixed top-[15%] left-1/2 w-[560px] -translate-x-1/2 overflow-hidden rounded-lg border border-line bg-bg shadow-2xl outline-none"
          aria-describedby={undefined}
          onOpenAutoFocus={() => {
            opener.current = openerOfActive();
          }}
          onCloseAutoFocus={(e) => {
            e.preventDefault();
            const el = opener.current;
            opener.current = null;
            if (el && el.isConnected && !(el as HTMLButtonElement).disabled) el.focus({ preventScroll: true });
          }}
        >
          <Dialog.Title className="sr-only">快速打开连接</Dialog.Title>
          <input
            autoFocus
            value={query}
            spellCheck={false}
            placeholder="输入连接名称、主机、类型或分组…"
            onChange={(e) => {
              setQuery(e.target.value);
              setIndex(0);
            }}
            onKeyDown={(e) => {
              // 输入法正在选字：这一下回车 / 方向键是给输入法的，不是打开连接
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === "ArrowDown") {
                e.preventDefault();
                move(Math.min(index + 1, results.length - 1));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                move(Math.max(index - 1, 0));
              } else if (e.key === "Enter") {
                e.preventDefault();
                choose(index);
              }
            }}
            className="h-11 w-full border-b border-line bg-bg px-4 text-[14px] outline-none"
          />
          <div ref={listRef} className="max-h-[360px] overflow-y-auto py-1" data-quick-list>
            {results.length === 0 && <div className="px-4 py-3 text-[12px] text-muted">没有匹配的连接或命令</div>}
            {results.map((item, i) => {
              if (item.kind === "conn") {
                const c = item.conn;
                return (
                  <div key={c.id} data-active={i === index} onMouseMove={() => setIndex(i)} onClick={() => choose(i)} className={rowCls(i)}>
                    <KindIcon kind={c.kind} />
                    <span className="truncate">{c.name}</span>
                    <span className="truncate text-[12px] text-muted">
                      {c.username ? `${c.username}@` : ""}
                      {c.host}
                    </span>
                    <span className="ml-auto max-w-[40%] shrink-0 truncate text-[11px] text-muted" data-quick-group>
                      {c.groupId ? paths.get(c.groupId) : ""}
                    </span>
                    {c.env === "prod" && <span className={`shrink-0 rounded px-1 text-[10px] text-white ${ENV_CLASS[c.env]}`}>{ENV_LABEL[c.env]}</span>}
                  </div>
                );
              }
              const cmd = item.cmd;
              return (
                <div key={cmd.id} data-active={i === index} data-quick-cmd={cmd.id} onMouseMove={() => setIndex(i)} onClick={() => choose(i)} className={rowCls(i)}>
                  <span className="flex shrink-0 text-muted" aria-hidden>
                    {cmd.icon}
                  </span>
                  <span className="truncate">{cmd.label}</span>
                  {cmd.hint && <span className="ml-auto shrink-0 text-[11px] text-muted">{cmd.hint}</span>}
                </div>
              );
            })}
            {more > 0 && (
              <div className="px-4 py-1.5 text-[11px] text-muted" data-quick-more>
                还有 {more} 个没列出来，接着输入缩小范围
              </div>
            )}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
