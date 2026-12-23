// 一个项目里所有部署的连接信息：业务系统要对接时用——每个服务连哪个地址、哪个端口、用什么账号，管理界面在哪。
// 只用 Qimen 里保存的信息算（不连服务器）：端口、账号来自部署的参数，地址来自部署选的服务器；
// 「连哪些端口」由各个包在清单里用 [[endpoint]] 声明。密码不显示：点「复制」由后端直接放进剪贴板。
import { Copy } from "lucide-react";
import { useState } from "react";
import { Button } from "../../components/ui";
import { deployApi, deployParamValue, errorMessage, type Connection, type DeployEndpoint, type DeployPack, type DeployPackEntry, type Deployment } from "../../lib/ipc";

export interface ConnAddr {
  /** 外网 = 部署里填的外网地址（没填就是 Qimen 连这台服务器用的地址）；内网 = 部署里填的内网地址；两个一样时只有一条「地址」 */
  kind: "地址" | "外网" | "内网" | "VIP";
  server: string;
  host: string;
  /** 拼好的「协议://地址:端口路径」 */
  url: string;
}
export interface ConnRow {
  label: string;
  kind: "service" | "console";
  port: string;
  /** 账号；没有账号这回事（或者还没设置）是空的 */
  user: string;
  /** 密码是哪个参数；null = 这个连接点没有密码 */
  passwordKey: string | null;
  passwordLabel: string;
  /** 密码已经保存在部署里了（可以复制） */
  hasPassword: boolean;
  note: string | null;
  addrs: ConnAddr[];
}
export interface ConnGroup {
  deployment: Deployment;
  packName: string;
  layoutLabel: string;
  /** 这个包没有声明连接点（如「服务器准备」）时是空的 */
  rows: ConnRow[];
  /** 为什么一条都没有（没选服务器 / 包不可用）；有连接点时是 null */
  empty: string | null;
}

function valueOf(pack: DeployPack, d: Deployment, key: string): string {
  const fixed = pack.layouts.find((l) => l.id === d.layout)?.params ?? {};
  if (key in fixed) return fixed[key];
  return deployParamValue(pack.params.find((p) => p.key === key), d.params, key);
}
/** 把 `${参数}` 换成部署里的值 */
function fill(pack: DeployPack, d: Deployment, text: string): string {
  return text.replace(/\$\{([A-Za-z0-9_]+)\}/g, (_, k: string) => valueOf(pack, d, k));
}
const truthy = (v: string) => v.trim() !== "" && v.trim() !== "false";

function urlOf(e: DeployEndpoint, host: string, port: string, path: string): string {
  // 一个连接点有好几个端口（Kafka 单机集群的三个对外端口）：每个都拼上地址
  const hp = port
    .split(",")
    .map((p) => `${host.includes(":") ? `[${host}]` : host}:${p.trim()}`)
    .join(",");
  return `${e.scheme ? `${e.scheme}://` : ""}${hp}${path}`;
}

/** 一套部署的连接信息。纯计算，方便单独测 */
export function connRowsOf(d: Deployment, pack: DeployPack, connections: Connection[]): ConnRow[] {
  const rows: ConnRow[] = [];
  for (const e of pack.endpoints ?? []) {
    if (e.layouts.length > 0 && !e.layouts.includes(d.layout)) continue;
    if (e.when && !truthy(valueOf(pack, d, e.when))) continue;
    if (e.unless && truthy(valueOf(pack, d, e.unless))) continue;
    const port = fill(pack, d, e.port)
      .split(",")
      .map((p) => p.trim())
      .filter(Boolean)
      .join(",");
    if (!port) continue;
    const path = e.path ? fill(pack, d, e.path) : "";
    const addrs: ConnAddr[] = [];
    const vip = e.vip ? valueOf(pack, d, e.vip).trim() : "";
    if (vip) addrs.push({ kind: "VIP", server: "VIP（在入口节点之间漂移）", host: vip, url: urlOf(e, vip, port, path) });
    for (const n of d.nodes) {
      if (e.on.length > 0 && !n.roles.some((r) => e.on.includes(r))) continue;
      const conn = connections.find((c) => c.id === n.connId);
      const server = conn?.name ?? "（连接已删除）";
      // 外网 = 外面连服务用的（部署里填的外网地址，没填就是连接的主机地址）；内网 = 服务之间用的
      const outer = n.publicAddress?.trim() || conn?.host || "";
      const inner = n.address?.trim() ?? "";
      if (inner && outer && inner !== outer) {
        addrs.push({ kind: "外网", server, host: outer, url: urlOf(e, outer, port, path) });
        addrs.push({ kind: "内网", server, host: inner, url: urlOf(e, inner, port, path) });
      } else if (inner || outer) {
        const host = inner || outer;
        addrs.push({ kind: "地址", server, host, url: urlOf(e, host, port, path) });
      }
    }
    if (addrs.length === 0) continue;
    const pw = e.password ? pack.params.find((p) => p.key === e.password) : undefined;
    rows.push({
      label: e.label,
      kind: e.kind,
      port,
      user: e.user ? fill(pack, d, e.user).trim() : "",
      passwordKey: e.password ?? null,
      passwordLabel: pw?.label ?? "密码",
      hasPassword: !!e.password && d.secretKeys.includes(e.password),
      note: e.note ?? null,
      addrs,
    });
  }
  return rows;
}

export function buildConnInfo(deployments: Deployment[], packs: DeployPackEntry[], connections: Connection[]): ConnGroup[] {
  return [...deployments]
    .sort((a, b) => a.name.localeCompare(b.name, "zh"))
    .map((d) => {
      const pack = packs.find((e) => e.id === d.packId)?.pack ?? null;
      const rows = pack ? connRowsOf(d, pack, connections) : [];
      let empty: string | null = null;
      if (!pack) empty = `包「${d.packId}」不可用，算不出连接信息`;
      else if ((pack.endpoints ?? []).length === 0) empty = "这类部署不是一个对外的服务，没有连接信息";
      else if (d.nodes.length === 0) empty = "还没有选服务器";
      else if (rows.length === 0) empty = "按现在的参数，没有对外的连接点";
      return { deployment: d, packName: pack?.meta.name ?? d.packId, layoutLabel: pack?.layouts.find((l) => l.id === d.layout)?.label ?? "", rows, empty };
    });
}

/** 整份连接信息的文字版（不含密码），给「复制全部」用 */
export function connInfoText(project: string, groups: ConnGroup[]): string {
  const out: string[] = [`「${project}」的连接信息（不含密码；密码在 Qimen 的部署页面上复制）`, ""];
  for (const g of groups) {
    if (g.rows.length === 0) continue;
    out.push(`## ${g.deployment.name}${g.packName !== g.deployment.name ? `（${g.packName}）` : ""}${g.layoutLabel ? ` · ${g.layoutLabel}` : ""}`);
    for (const r of g.rows) {
      out.push(`- ${r.kind === "console" ? "[管理界面] " : ""}${r.label}`);
      for (const a of r.addrs) out.push(`    ${a.kind}${a.kind === "VIP" ? "" : `（${a.server}）`}：${a.url}`);
      if (r.user) out.push(`    账号：${r.user}`);
      if (r.passwordKey) out.push(`    密码：${r.hasPassword ? `见 Qimen「${g.deployment.name}」的「${r.passwordLabel}」` : "还没有设置"}`);
      if (r.note) out.push(`    说明：${r.note}`);
    }
    out.push("");
  }
  return out.join("\n").trimEnd() + "\n";
}

export async function copyText(text: string): Promise<void> {
  try {
    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
    await writeText(text);
  } catch {
    await navigator.clipboard?.writeText(text).catch(() => {});
  }
}

export function ConnInfoPanel(props: { project: string; deployments: Deployment[]; packs: DeployPackEntry[]; connections: Connection[]; onPick: (deployId: string) => void }) {
  const groups = buildConnInfo(props.deployments, props.packs, props.connections);
  const [note, setNote] = useState<{ text: string; error?: boolean } | null>(null);
  const withRows = groups.filter((g) => g.rows.length > 0);
  const copyPassword = async (g: ConnGroup, r: ConnRow) => {
    if (!r.passwordKey) return;
    try {
      await deployApi.copySecret(g.deployment.id, r.passwordKey);
      setNote({ text: `已复制「${g.deployment.name}」的「${r.passwordLabel}」，30 秒后自动清空剪贴板` });
    } catch (e) {
      setNote({ text: errorMessage(e), error: true });
    }
  };
  if (groups.length === 0) return <div className="py-10 text-center text-muted">这个项目（连同它的子项目）里还没有部署</div>;
  return (
    <div className="text-[12px]" data-conn-info={props.project}>
      <div className="mb-2 flex items-start gap-2">
        <div className="min-w-0 flex-1 text-muted">
          业务系统对接时用：每个服务连哪个地址和端口、用什么账号，管理界面在哪。密码不在界面上显示，点「复制密码」直接放进剪贴板（30 秒后自动清空）。
          这里是按 Qimen 里保存的部署算出来的，不代表服务现在在不在运行。
        </div>
        <Button
          disabled={withRows.length === 0}
          onClick={() => {
            void copyText(connInfoText(props.project, groups));
            setNote({ text: "已复制全部连接信息（不含密码）" });
          }}
        >
          <Copy size={12} /> 复制全部（不含密码）
        </Button>
      </div>
      {note && (
        <div className={`mb-2 rounded px-2 py-1 ${note.error ? "bg-danger/10 text-danger" : "bg-hover"}`} role="status" data-conn-note>
          {note.text}
        </div>
      )}
      {groups.map((g) => (
        <section key={g.deployment.id} className="mb-3 rounded border border-line" data-conn-deploy={g.deployment.name}>
          <header className="flex items-center gap-2 border-b border-line bg-panel px-2 py-1.5">
            <button className="truncate font-semibold hover:underline" title={`打开部署「${g.deployment.name}」`} onClick={() => props.onPick(g.deployment.id)}>
              {g.deployment.name}
            </button>
            <span className="truncate text-muted">
              {g.packName !== g.deployment.name && g.packName}
              {g.layoutLabel && ` · ${g.layoutLabel}`}
            </span>
            {g.deployment.prod && <span className="shrink-0 rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
          </header>
          {g.empty && <div className="px-2 py-2 text-muted">{g.empty}</div>}
          {g.rows.map((r) => (
            <div key={r.label} className="border-b border-line/60 px-2 py-1.5 last:border-b-0" data-conn-row={r.label}>
              <div className="flex items-center gap-2">
                <span className={`shrink-0 rounded px-1 text-[10px] ${r.kind === "console" ? "bg-accent/15 text-accent" : "bg-hover text-muted"}`}>{r.kind === "console" ? "管理界面" : "服务"}</span>
                <span className="font-medium">{r.label}</span>
                <span className="text-muted">端口 {r.port}</span>
                <span className="ml-auto flex shrink-0 items-center gap-2">
                  {r.user ? (
                    <span>
                      <span className="text-muted">账号 </span>
                      <span className="font-mono select-text" data-conn-user>
                        {r.user}
                      </span>
                    </span>
                  ) : (
                    r.passwordKey && <span className="text-muted">账号见下面的说明</span>
                  )}
                  {r.passwordKey &&
                    (r.hasPassword ? (
                      <Button onClick={() => void copyPassword(g, r)}>
                        <Copy size={12} /> 复制密码
                      </Button>
                    ) : (
                      <span className="text-muted">密码还没有设置</span>
                    ))}
                </span>
              </div>
              <div className="mt-1 space-y-0.5">
                {r.addrs.map((a) => (
                  <div key={`${a.kind}-${a.server}-${a.host}`} className="flex items-center gap-2" data-conn-addr={a.kind}>
                    <span className="w-9 shrink-0 text-muted">{a.kind}</span>
                    <span className="min-w-0 truncate font-mono select-text" title={a.url}>
                      {a.url}
                    </span>
                    <span className="shrink-0 truncate text-[11px] text-muted">{a.server}</span>
                    <button
                      className="ml-auto shrink-0 rounded p-1 text-muted hover:bg-hover"
                      title="复制这个地址"
                      aria-label={`复制地址 ${a.url}`}
                      onClick={() => {
                        void copyText(a.url);
                        setNote({ text: `已复制 ${a.url}` });
                      }}
                    >
                      <Copy size={12} />
                    </button>
                  </div>
                ))}
              </div>
              {r.note && <div className="mt-1 text-[11px] text-muted">{r.note}</div>}
            </div>
          ))}
        </section>
      ))}
      <div className="text-[11px] text-muted">
        「外网」是 Qimen 连这台服务器用的地址，「内网」是部署里给它填的「集群内地址」；两个一样（没单独填集群内地址）时只列一个「地址」。同一个机房里的业务系统用内网地址。
        装好之后在服务器上另外改过的账号、密码、端口，以服务器为准。
      </div>
    </div>
  );
}
