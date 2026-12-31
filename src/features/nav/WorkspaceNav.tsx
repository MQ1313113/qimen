// 侧栏最上面的两层导航：
//   第一层「服务器 / 工具」（分段开关）
//   第二层是这个分组下的页：服务器 = 连接 / 部署；工具 = 烧录 / 压测 / 全部工具
// 每个分组记住上次停在哪一页（点「工具」回到上次用的那个工具）。
// 后台在跑的事两层都看得到：二级页签上转圈；不在这个分组时，一级按钮上有个小圆点。
// 以后加工具：在 TOOLS 里加一项，App 里加一个盖在上面的工作区。
import { Cpu, Gauge, GitBranch, LayoutGrid, Loader2, MessageSquare, Network, Rocket, Server, Wrench } from "lucide-react";

import { useDeploy } from "../../stores/deploy";
import { useStress } from "../../stores/stress";

export type Workspace = "conn" | "deploy" | "flash" | "stress" | "git" | "mq" | "tools";
type Group = "server" | "tool";

export interface ToolInfo {
  id: Exclude<Workspace, "conn" | "deploy" | "tools">;
  label: string;
  icon: typeof Cpu;
  hint: string;
  detail: string[];
}

/** 工具清单：「工具」分组的二级页签和「全部工具」页面都按它画 */
export const TOOLS: ToolInfo[] = [
  { id: "flash", label: "烧录", icon: Cpu, hint: "给 MCU 和 WIFI 模组烧录固件", detail: ["MCU：CMSIS-DAP 探针 · SWD · HC32", "WIFI 模组：乐鑫 ESP · 串口", "串口日志 · 烧录记录"] },
  { id: "stress", label: "压测", icon: Gauge, hint: "整机模拟 + MQTT 并发压测", detail: ["先整机模拟：A 板参数 + B 板行为", "再用模拟数据并发压测：N 台、统计、曲线", "云端调试"] },
  { id: "git", label: "Git", icon: GitBranch, hint: "管理本机的 Git 仓库", detail: ["仓库列表 · 更改 / 暂存 / 提交 · 差异对比", "历史 · 分支 · 标签 · 贮藏", "拉取 / 推送 / 抓取 · 合并冲突处理"] },
  { id: "mq", label: "MQ 调试", icon: MessageSquare, hint: "类似 MQTTX 的 MQTT 客户端：连接、订阅、发布、看消息", detail: ["MQTT 3.1.1 / 5.0 · 明文或 TLS", "订阅（+ / # 通配）· 发布 QoS 0 / 1 / 2 · Retain", "JSON / 文本 / HEX / Base64 · 保存多个连接"] },
];

const SERVER_KEY = "qimen.nav.server";
const TOOL_KEY = "qimen.nav.tool";

export const groupOf = (w: Workspace): Group => (w === "conn" || w === "deploy" ? "server" : "tool");

export const rememberWorkspace = (w: Workspace) => {
  try {
    localStorage.setItem(groupOf(w) === "server" ? SERVER_KEY : TOOL_KEY, w);
  } catch {
    // 存不下不要紧，只是下次不记得
  }
};

/** 点一级按钮时去哪一页：这个分组上次停的那页 */
const lastOf = (g: Group): Workspace => {
  const v = localStorage.getItem(g === "server" ? SERVER_KEY : TOOL_KEY);
  if (g === "server") return v === "deploy" ? "deploy" : "conn";
  return v === "stress" || v === "tools" || v === "flash" || v === "git" || v === "mq" ? v : "flash";
};

export const workspaceTitle = (w: Workspace): string | null =>
  w === "deploy" ? "部署" : w === "tools" ? "工具" : (TOOLS.find((t) => t.id === w)?.label ?? null);

export function WorkspaceNav({ workspace, onChange }: { workspace: Workspace; onChange: (w: Workspace) => void }) {
  const deployBusy = useDeploy((s) => Object.values(s.runs).some((r) => r.status === "running"));
  const stressBusy = useStress((s) => s.loadRunning || s.deviceRunning);
  const group = groupOf(workspace);
  const go = (w: Workspace) => {
    rememberWorkspace(w);
    onChange(w);
  };

  const top = (g: Group, label: string, icon: React.ReactNode, hint: string, dot: string | null) => {
    const on = group === g;
    return (
      <button
        className={`relative flex h-7 flex-1 items-center justify-center gap-1.5 rounded-[5px] text-[12px] transition-colors ${on ? "bg-bg font-medium text-fg shadow-sm" : "text-muted hover:text-fg"}`}
        title={dot ?? hint}
        aria-pressed={on}
        data-nav-group={g}
        onClick={() => (on ? undefined : go(lastOf(g)))}
      >
        {icon}
        {label}
        {!on && dot && <span className="absolute top-1 right-1.5 h-1.5 w-1.5 rounded-full bg-accent" data-nav-dot />}
      </button>
    );
  };

  const sub = (w: Workspace, label: string, icon: React.ReactNode, hint: string, busy = false, busyAttr?: Record<string, string>) => {
    const on = workspace === w;
    return (
      <button
        key={w}
        className={`relative flex h-8 min-w-0 items-center gap-1 px-1.5 text-[12px] transition-colors ${on ? "font-medium text-fg" : "text-muted hover:text-fg"}`}
        title={hint}
        aria-pressed={on}
        onClick={() => go(w)}
      >
        <span className="shrink-0">{icon}</span>
        <span className="truncate">{label}</span>
        {busy && <Loader2 size={11} className="shrink-0 animate-spin text-accent" {...busyAttr} />}
        <span className={`absolute inset-x-1 -bottom-px h-0.5 rounded-full ${on ? "bg-accent" : "bg-transparent"}`} />
      </button>
    );
  };

  return (
    <div className="shrink-0 border-b border-line bg-panel" data-workspace-switch>
      <div className="px-2 pt-2">
        <div className="flex gap-0.5 rounded-md bg-hover p-0.5" role="group" aria-label="大菜单">
          {top("server", "服务器", <Server size={13} />, "连接服务器、把集群部署到服务器上", deployBusy ? "有部署命令正在执行" : null)}
          {top("tool", "工具", <Wrench size={13} />, "烧录、压测等工具", stressBusy ? "压测正在进行" : null)}
        </div>
      </div>
      <nav className="flex items-center gap-1 px-1.5" aria-label={group === "server" ? "服务器" : "工具"}>
        {group === "server" ? (
          <>
            {sub("conn", "连接", <Network size={13} />, "连接树和打开的标签")}
            {sub("deploy", "部署", <Rocket size={13} />, deployBusy ? "有部署命令正在执行" : "把集群装到连接树里的服务器上", deployBusy, { "data-deploy-busy": "" })}
          </>
        ) : (
          <>
            {TOOLS.map((t) => sub(t.id, t.label, <t.icon size={13} />, t.hint, t.id === "stress" && stressBusy, { "data-stress-busy": "" }))}
            <span className="ml-auto" />
            {sub("tools", "全部", <LayoutGrid size={13} />, "全部工具（还有待集成的）")}
          </>
        )}
      </nav>
    </div>
  );
}
