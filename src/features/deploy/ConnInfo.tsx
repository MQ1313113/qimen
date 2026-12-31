// 一个项目里所有部署的连接信息：业务系统要对接时用——每个服务连哪个地址、哪个端口、用什么账号，管理界面在哪。
// 只用 Qimen 里保存的信息算（不连服务器）：端口、账号来自部署的参数，地址来自部署选的服务器；
// 「连哪些端口」由各个包在清单里用 [[endpoint]] 声明。密码不显示：点「复制」由后端直接放进剪贴板。
import { writeClipboard } from "../../lib/clipboard";
import { ChevronRight, Copy } from "lucide-react";
import { useState } from "react";
import { Button, Empty } from "../../components/ui";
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
  /** 清单里给这一行写的小标签（如「管理账号」「超级管理员」「只读账号」）；不写就按 kind 用默认的「管理界面」/「服务接口」 */
  badge: string | null;
  addrs: ConnAddr[];
}
/** 没有对应连接点（端口 / 地址）的账号和密钥：内部认证用的口令、另外加的账号、网站的访问密码…也要看得到、能复制 */
export interface SecretRow {
  label: string;
  /** 配对的账号（Router 账号、网站访问账号这种：同一个密码参数把 PASSWORD 换成 USER 的那个参数）；没有是空的 */
  user: string;
  passwordKey: string;
  passwordLabel: string;
  /** 密码已经保存在部署里了（可以复制） */
  hasPassword: boolean;
  note: string | null;
  /** 「账号」或「密钥」 */
  badge: string;
}
export interface ConnGroup {
  deployment: Deployment;
  packName: string;
  layoutLabel: string;
  /** 这个包没有声明连接点（如「服务器准备」）时是空的 */
  rows: ConnRow[];
  /** 剩下没被任何连接点用到的密码类参数（内部口令、VIP 口令、另外加的账号…）：全列出来，不漏 */
  secrets: SecretRow[];
  /** 为什么一条都没有（没选服务器 / 包不可用）；有连接点或账号时是 null */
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

/** 两行说的是不是同一个连接（地址、端口、账号、密码都一样）：单机上同时有「节点」和「入口」两种角色时，两行的地址一模一样 */
function sameConn(a: ConnRow, b: ConnRow): boolean {
  if (a.kind !== b.kind || a.port !== b.port || a.user !== b.user || a.passwordKey !== b.passwordKey) return false;
  if (a.addrs.length !== b.addrs.length) return false;
  const key = (x: ConnAddr) => `${x.kind}|${x.server}|${x.url}`;
  return a.addrs.map(key).sort().join("\n") === b.addrs.map(key).sort().join("\n");
}

/** 一套部署的连接点怎么摆：先给一个「应用连这个」（主接口），其余每一条（每个账号、每个接口）都直接列出来，不折叠。纯计算，方便单独测 */
export interface ConnView {
  /** 主接口：有 VIP 的优先，其次是入口（代理），再次是第一个服务接口 */
  primary: ConnRow | null;
  /** 管理/运维用的连接点（网页管理界面、管理账号、root、只读账号…），排在其它服务接口前面 */
  consoles: ConnRow[];
  /** 其它服务接口（同一种服务账号的别的端口 / 协议，如 Native 接口、只读入口） */
  others: ConnRow[];
}
/** 一行的小标签：清单里写了 badge 用写的，否则 console 是「管理界面」、service 是「服务接口」 */
export function badgeOf(r: ConnRow): string {
  return r.badge ?? (r.kind === "console" ? "管理界面" : "服务接口");
}
export function arrangeConnRows(rows: ConnRow[]): ConnView {
  const services = rows.filter((r) => r.kind === "service");
  const consoles = rows.filter((r) => r.kind === "console");
  const primary =
    services.find((r) => r.addrs.some((a) => a.kind === "VIP")) ?? services.find((r) => r.label.includes("入口")) ?? services[0] ?? null;
  return { primary, consoles, others: services.filter((r) => r !== primary) };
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
      badge: e.badge?.trim() || null,
      addrs,
    });
  }
  // 同一个连接只留一行（单机集群里节点和入口在同一台机器上时，两行的地址、端口、账号一模一样）
  return rows.filter((r, i) => rows.findIndex((x) => sameConn(x, r)) === i);
}

/**
 * 上面连接点没列出来的密码类参数（内部认证用的口令、VIP 口令、另外加的账号、网站的访问密码…）：
 * 连接点是给「外面连得上的接口」用的，这些没有自己的端口和地址，但账号 / 密码也得在连接信息里看得到、能复制。
 * 判断「列没列出来」看的是这次真的画出来的连接点（`rows`）：清单里写了连接点、但这种部署方式 / 这几台角色上没有它
 * 的那些密码（没有 Router 时的 root 密码、没有入口时的状态页密码…）也落到这里，不能悄悄漏掉。
 * 配对的账号：同一个密码参数把 PASSWORD 换成 USER 的那个 string 参数（ROUTER_PASSWORD ↔ ROUTER_USER、AUTH_PASSWORD ↔ AUTH_USER）
 */
export function secretRowsOf(d: Deployment, pack: DeployPack, rows: ConnRow[]): SecretRow[] {
  const shown = new Set(rows.map((r) => r.passwordKey).filter((k): k is string => !!k));
  const out: SecretRow[] = [];
  for (const p of pack.params) {
    if (p.type !== "password" || shown.has(p.key)) continue;
    if (p.layouts.length > 0 && !p.layouts.includes(d.layout)) continue;
    const userKey = p.key.replace(/PASSWORD$/, "USER");
    const up = userKey !== p.key ? pack.params.find((x) => x.key === userKey && x.type === "string") : undefined;
    const user = up ? valueOf(pack, d, up.key).trim() : "";
    const missing = up && !user ? up.label : null;
    out.push({
      label: p.label,
      user,
      passwordKey: p.key,
      passwordLabel: p.label,
      hasPassword: d.secretKeys.includes(p.key),
      note: missing ? `还没有填「${missing}」，这个现在用不上。${p.hint ?? ""}`.trim() : p.hint,
      badge: user || missing || /账号/.test(p.label) ? "账号" : "密钥",
    });
  }
  return out;
}

export function buildConnInfo(deployments: Deployment[], packs: DeployPackEntry[], connections: Connection[]): ConnGroup[] {
  return [...deployments]
    .sort((a, b) => a.name.localeCompare(b.name, "zh"))
    .map((d) => {
      const pack = packs.find((e) => e.id === d.packId)?.pack ?? null;
      const rows = pack ? connRowsOf(d, pack, connections) : [];
      const secrets = pack ? secretRowsOf(d, pack, rows) : [];
      let empty: string | null = null;
      if (!pack) empty = `包「${d.packId}」不可用，算不出连接信息`;
      else if ((pack.endpoints ?? []).length === 0) empty = "这类部署不是一个对外的服务，没有连接信息";
      else if (d.nodes.length === 0) empty = "还没有选服务器";
      else if (rows.length === 0) empty = "按现在的参数，没有对外的连接点";
      return {
        deployment: d,
        packName: pack?.meta.name ?? d.packId,
        layoutLabel: pack?.layouts.find((l) => l.id === d.layout)?.label ?? "",
        rows,
        secrets,
        empty,
      };
    });
}

/** 整份连接信息的文字版（不含密码），给「复制全部」用 */
export function connInfoText(project: string, groups: ConnGroup[]): string {
  const out: string[] = [`「${project}」的连接信息（不含密码；密码在 Qimen 的部署页面上复制）`, ""];
  for (const g of groups) {
    if (g.rows.length === 0 && g.secrets.length === 0) continue;
    const { primary, consoles, others } = arrangeConnRows(g.rows);
    out.push(`## ${g.deployment.name}${g.packName !== g.deployment.name ? `（${g.packName}）` : ""}${g.layoutLabel ? ` · ${g.layoutLabel}` : ""}`);
    for (const r of [...(primary ? [primary] : []), ...consoles, ...others]) {
      const tag = r === primary ? "【应用连这个】" : `[${badgeOf(r)}] `;
      out.push(`- ${tag}${r.label}`);
      for (const a of r.addrs) out.push(`    ${a.kind}${a.kind === "VIP" ? "" : `（${a.server}）`}：${a.url}`);
      if (r.user) out.push(`    账号：${r.user}`);
      if (r.passwordKey) out.push(`    密码：${r.hasPassword ? `见 Qimen「${g.deployment.name}」的「${r.passwordLabel}」` : "还没有设置"}`);
      if (r.note) out.push(`    说明：${r.note}`);
    }
    if (g.secrets.length > 0) {
      out.push("- 其它账号和密钥（没有连接地址：内部认证、口令、另外加的账号…）");
      for (const s of g.secrets) {
        out.push(`    [${s.badge}] ${s.label}${s.user ? `（账号：${s.user}）` : ""}`);
        out.push(`      密码：${s.hasPassword ? `见 Qimen「${g.deployment.name}」的「${s.passwordLabel}」` : "还没有设置"}`);
        if (s.note) out.push(`      说明：${s.note}`);
      }
    }
    out.push("");
  }
  return out.join("\n").trimEnd() + "\n";
}

// 复制到剪贴板（统一带「已复制」提示）；下面自己有一行说明的地方用 writeClipboard，不重复提示
export { copyText } from "../../lib/clipboard";

function AddrLine({ a, onCopy }: { a: ConnAddr; onCopy: (url: string) => void }) {
  return (
    <div className="flex items-center gap-2" data-conn-addr={a.kind}>
      <span className={`w-9 shrink-0 ${a.kind === "VIP" ? "font-medium text-accent" : "text-muted"}`}>{a.kind}</span>
      <span className="min-w-0 truncate font-mono select-text" title={a.url}>
        {a.url}
      </span>
      <span className="shrink-0 truncate text-[11px] text-muted">{a.server}</span>
      <button className="ml-auto shrink-0 rounded p-1 text-muted hover:bg-hover" title="复制这个地址" aria-label={`复制地址 ${a.url}`} onClick={() => onCopy(a.url)}>
        <Copy size={12} />
      </button>
    </div>
  );
}

function ConnRowHead(props: { r: ConnRow; badge: string; badgeCls: string; onCopyPassword: () => void }) {
  const r = props.r;
  return (
    <div className="flex items-center gap-2">
      <span className={`shrink-0 rounded px-1 text-[10px] ${props.badgeCls}`} data-conn-badge={props.badge}>
        {props.badge}
      </span>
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
            <Button onClick={props.onCopyPassword}>
              <Copy size={12} /> 复制密码
            </Button>
          ) : (
            <span className="text-muted">密码还没有设置</span>
          ))}
      </span>
    </div>
  );
}

export function ConnInfoPanel(props: { project: string; deployments: Deployment[]; packs: DeployPackEntry[]; connections: Connection[]; onPick: (deployId: string) => void }) {
  const groups = buildConnInfo(props.deployments, props.packs, props.connections);
  const [note, setNote] = useState<{ text: string; error?: boolean } | null>(null);
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const toggle = (k: string) => setOpen((o) => ({ ...o, [k]: !o[k] }));
  const withRows = groups.filter((g) => g.rows.length > 0 || g.secrets.length > 0);
  const copyPassword = async (g: ConnGroup, key: string, label: string) => {
    try {
      await deployApi.copySecret(g.deployment.id, key);
      setNote({ text: `已复制「${g.deployment.name}」的「${label}」，30 秒后自动清空剪贴板` });
    } catch (e) {
      setNote({ text: errorMessage(e), error: true });
    }
  };
  const copyAddr = (url: string) => {
    void writeClipboard(url);
    setNote({ text: `已复制 ${url}` });
  };
  if (groups.length === 0) return <Empty className="py-10" title="这个项目（连同它的子项目）里还没有部署" />;
  return (
    <div className="text-[12px]" data-conn-info={props.project}>
      <div className="mb-2 flex items-start gap-2">
        <div className="min-w-0 flex-1 text-muted">
          每套部署先给一个「应用连这个」（主接口），不知道用哪个就先用它；下面把每个接口、每个账号都列出来（业务账号、管理账号、root、只读账号、监控账号、API Key、管理员账号、管理界面…），看标签就知道是哪种账号。没有连接地址的内部口令、另外加的账号、网站的访问密码也在每套部署的「其它账号和密钥」里，一个都不漏。
          密码不在界面上显示，点「复制密码」直接放进剪贴板（30 秒后自动清空）。这里是按 Qimen 里保存的部署算出来的，不代表服务现在在不在运行。
        </div>
        <Button
          disabled={withRows.length === 0}
          onClick={() => {
            void writeClipboard(connInfoText(props.project, groups));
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
      {groups.map((g) => {
        const { primary, consoles, others } = arrangeConnRows(g.rows);
        const vips = primary ? primary.addrs.filter((a) => a.kind === "VIP") : [];
        const direct = primary ? primary.addrs.filter((a) => a.kind !== "VIP") : [];
        const foldDirect = vips.length > 0 && direct.length > 0;
        const directKey = `${g.deployment.id}|direct`;
        // 除主接口外全部直接列出来（管理界面、管理账号、root、只读账号、其它接口…），每个账号一行，不再折叠
        const rest = [...consoles, ...others];
        return (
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
            {primary && (
              <div className="border-b border-line/60 bg-accent/5 px-2 py-2 last:border-b-0" data-conn-primary data-conn-row={primary.label}>
                <ConnRowHead r={primary} badge="应用连这个" badgeCls="bg-accent text-white" onCopyPassword={() => primary.passwordKey && void copyPassword(g, primary.passwordKey, primary.passwordLabel)} />
                <div className="mt-1 space-y-0.5">
                  {(foldDirect ? vips : primary.addrs).map((a) => (
                    <AddrLine key={`${a.kind}-${a.server}-${a.host}`} a={a} onCopy={copyAddr} />
                  ))}
                  {foldDirect && (
                    <button
                      className="flex items-center gap-1 rounded py-0.5 text-[11px] text-muted hover:bg-hover hover:text-fg"
                      aria-expanded={!!open[directKey]}
                      data-conn-direct
                      onClick={() => toggle(directKey)}
                    >
                      <ChevronRight size={11} className={`shrink-0 ${open[directKey] ? "rotate-90" : ""}`} />
                      各节点直连（{direct.length} 个地址）
                    </button>
                  )}
                  {foldDirect &&
                    open[directKey] &&
                    direct.map((a) => <AddrLine key={`${a.kind}-${a.server}-${a.host}`} a={a} onCopy={copyAddr} />)}
                </div>
                {primary.note && <div className="mt-1 text-[11px] text-muted">{primary.note}</div>}
              </div>
            )}
            {rest.map((r, i) => {
              const badge = badgeOf(r);
              const badgeCls = r.kind === "console" ? "bg-accent/15 text-accent" : "bg-hover text-muted";
              return (
                <div key={`${r.kind}-${r.label}-${i}`} className="border-b border-line/60 px-2 py-1.5 last:border-b-0" data-conn-row={r.label}>
                  <ConnRowHead r={r} badge={badge} badgeCls={badgeCls} onCopyPassword={() => r.passwordKey && void copyPassword(g, r.passwordKey, r.passwordLabel)} />
                  <div className="mt-1 space-y-0.5">
                    {r.addrs.map((a) => (
                      <AddrLine key={`${a.kind}-${a.server}-${a.host}`} a={a} onCopy={copyAddr} />
                    ))}
                  </div>
                  {r.note && <div className="mt-1 text-[11px] text-muted">{r.note}</div>}
                </div>
              );
            })}
            {g.secrets.length > 0 && (
              <div className="border-t border-line/60 bg-panel/40 px-2 py-1.5" data-conn-secrets>
                <div className="mb-1 text-[11px] text-muted">其它账号和密钥（没有连接地址：内部认证用的口令、另外加的账号、网站的访问密码…）</div>
                {g.secrets.map((s) => (
                  <div key={s.passwordKey} className="border-b border-line/40 py-1 last:border-b-0" data-conn-secret={s.label}>
                    <div className="flex items-center gap-2">
                      <span className={`shrink-0 rounded px-1 text-[10px] ${s.badge === "账号" ? "bg-accent/15 text-accent" : "bg-hover text-muted"}`} data-conn-badge={s.badge}>
                        {s.badge}
                      </span>
                      <span className="font-medium">{s.label}</span>
                      {s.user && (
                        <span>
                          <span className="text-muted">账号 </span>
                          <span className="font-mono select-text" data-conn-user>
                            {s.user}
                          </span>
                        </span>
                      )}
                      <span className="ml-auto flex shrink-0 items-center gap-2">
                        {s.hasPassword ? (
                          <Button onClick={() => void copyPassword(g, s.passwordKey, s.passwordLabel)}>
                            <Copy size={12} /> 复制密码
                          </Button>
                        ) : (
                          <span className="text-muted">密码还没有设置</span>
                        )}
                      </span>
                    </div>
                    {s.note && <div className="mt-0.5 text-[11px] text-muted">{s.note}</div>}
                  </div>
                ))}
              </div>
            )}
          </section>
        );
      })}
      <div className="text-[11px] text-muted">
        「应用连这个」优先选入口（有 VIP 用 VIP，没有入口就用节点直连）；每个账号（业务账号、管理账号、root、只读账号、监控账号、管理员账号、API Key…）各列一行，标签写的是哪种账号，端口和接口不同就分别列出；没有连接地址的内部口令、另外加的账号、网站的访问密码在每套部署最下面的「其它账号和密钥」里。
        「外网」是外面连服务用的地址（部署里填的外网地址，没填就是连接的主机地址），「内网」是部署里填的内网地址（服务之间互相访问用），两个一样时只列一个「地址」。同一个机房里的业务系统用内网地址。
        装好之后在服务器上另外改过的账号、密码、端口，以服务器为准。
      </div>
    </div>
  );
}
