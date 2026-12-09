// 一个项目的架构拓扑图：上面一排是部署（装的是什么），下面一排是服务器（装在哪台），
// 连线 = 这套部署用到了这台服务器；每台服务器的框里列出它上面装了什么、担任什么角色。
// 只用 Qimen 里保存的信息画（不连服务器）：画的是「打算 / 已经这么部署」，不代表服务现在是不是在运行。
import { Modal } from "../../components/ui";
import type { Connection, DeployPackEntry, Deployment } from "../../lib/ipc";

const COLORS = ["#3b82f6", "#10b981", "#f59e0b", "#ef4444", "#8b5cf6", "#06b6d4", "#ec4899", "#84cc16"];
const DW = 190; // 部署框
const DH = 54;
const SW = 230; // 服务器框
const GAP = 24;
const ITEM_H = 36;
const SERVER_HEAD = 44;
const TIER_GAP = 90;

interface ServerBox {
  connId: string;
  name: string;
  host: string;
  missing: boolean;
  items: { deployId: string; color: string; title: string; detail: string }[];
}

/** 把一组部署整理成「部署 / 服务器 / 连线」。纯计算，方便单独测 */
export function buildTopology(deployments: Deployment[], packs: DeployPackEntry[], connections: Connection[]) {
  const ordered = [...deployments].sort((a, b) => a.name.localeCompare(b.name, "zh"));
  const servers: ServerBox[] = [];
  const edges: { deployId: string; connId: string; color: string }[] = [];
  const nodes = ordered.map((d, i) => {
    const pack = packs.find((e) => e.id === d.packId)?.pack ?? null;
    const color = COLORS[i % COLORS.length];
    const layout = pack?.layouts.find((l) => l.id === d.layout) ?? null;
    for (const n of d.nodes) {
      let box = servers.find((s) => s.connId === n.connId);
      if (!box) {
        const conn = connections.find((c) => c.id === n.connId);
        box = { connId: n.connId, name: conn?.name ?? "（连接已删除）", host: conn?.host ?? "", missing: !conn, items: [] };
        servers.push(box);
      }
      const roles = n.roles.map((r) => pack?.roles.find((x) => x.id === r)?.label ?? r).join("、");
      // 一台服务器上起好几个节点的（单机集群）：说清是几个
      const many = layout && layout.nodes.length > 1 ? `${layout.label} · ${layout.nodes.length} 个节点` : "";
      box.items.push({
        deployId: d.id,
        color,
        title: pack && pack.meta.name !== d.name ? `${d.name}（${pack.meta.name}）` : d.name,
        detail: [many, roles].filter(Boolean).join("：") || "还没有指派角色",
      });
      edges.push({ deployId: d.id, connId: n.connId, color });
    }
    return { deployment: d, color, packName: pack?.meta.name ?? `包「${d.packId}」不可用`, layoutLabel: layout?.label ?? "" };
  });
  return { nodes, servers, edges };
}

export function ProjectTopology(props: { project: string; deployments: Deployment[]; packs: DeployPackEntry[]; connections: Connection[]; onPick: (deployId: string) => void; onClose: () => void }) {
  const { nodes, servers, edges } = buildTopology(props.deployments, props.packs, props.connections);
  const rowD = nodes.length * DW + Math.max(0, nodes.length - 1) * GAP;
  const rowS = servers.length * SW + Math.max(0, servers.length - 1) * GAP;
  const width = Math.max(rowD, rowS, 420);
  const xD = (i: number) => (width - rowD) / 2 + i * (DW + GAP);
  const xS = (i: number) => (width - rowS) / 2 + i * (SW + GAP);
  const yD = 8;
  const yS = yD + DH + TIER_GAP;
  const hS = (s: ServerBox) => SERVER_HEAD + Math.max(1, s.items.length) * ITEM_H + 6;
  const height = yS + Math.max(0, ...servers.map(hS)) + 12;

  return (
    <Modal open onOpenChange={(o) => !o && props.onClose()} title={`「${props.project}」的架构拓扑图`} width={Math.min(Math.max(width + 48, 520), 1180)}>
      <div className="text-[12px]" data-topology={props.project}>
        {nodes.length === 0 ? (
          <div className="py-10 text-center text-muted">这个项目（连同它的子项目）里还没有部署</div>
        ) : (
          <>
            <div className="mb-2 text-muted">
              上面一排是部署，下面一排是服务器；连线表示这套部署用到了这台服务器。{nodes.length} 套部署、{servers.length} 台服务器。点上面的部署可以直接打开它。
            </div>
            <div className="overflow-auto pb-1">
              <div className="relative mx-auto" style={{ width, height }}>
                <svg className="pointer-events-none absolute inset-0" width={width} height={height} aria-hidden>
                  {edges.map((e) => {
                    const di = nodes.findIndex((n) => n.deployment.id === e.deployId);
                    const si = servers.findIndex((s) => s.connId === e.connId);
                    const x1 = xD(di) + DW / 2;
                    const y1 = yD + DH;
                    const x2 = xS(si) + SW / 2;
                    return (
                      <path
                        key={`${e.deployId}-${e.connId}`}
                        d={`M ${x1} ${y1} C ${x1} ${y1 + TIER_GAP / 2}, ${x2} ${yS - TIER_GAP / 2}, ${x2} ${yS}`}
                        fill="none"
                        stroke={e.color}
                        strokeWidth={1.5}
                        opacity={0.8}
                        data-topo-edge={`${nodes[di].deployment.name}→${servers[si].name}`}
                      />
                    );
                  })}
                </svg>
                {nodes.map((n, i) => (
                  <button
                    key={n.deployment.id}
                    className="absolute overflow-hidden rounded-md border bg-bg px-2 py-1.5 text-left shadow-sm hover:bg-hover"
                    style={{ left: xD(i), top: yD, width: DW, height: DH, borderColor: n.color, borderLeftWidth: 4 }}
                    title={`打开部署「${n.deployment.name}」`}
                    data-topo-deploy={n.deployment.name}
                    onClick={() => props.onPick(n.deployment.id)}
                  >
                    <span className="flex items-center gap-1">
                      <span className="truncate font-medium">{n.deployment.name}</span>
                      {n.deployment.prod && <span className="shrink-0 rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
                    </span>
                    <span className="block truncate text-[11px] text-muted">
                      {n.packName}
                      {n.layoutLabel && ` · ${n.layoutLabel}`}
                      {n.deployment.nodes.length === 0 && " · 还没有选服务器"}
                    </span>
                  </button>
                ))}
                {servers.map((s, i) => (
                  <div
                    key={s.connId}
                    className={`absolute overflow-hidden rounded-md border bg-panel shadow-sm ${s.missing ? "border-danger" : "border-line"}`}
                    style={{ left: xS(i), top: yS, width: SW, height: hS(s) }}
                    data-topo-server={s.name}
                  >
                    <div className="border-b border-line px-2 py-1" style={{ height: SERVER_HEAD }}>
                      <div className={`truncate font-medium ${s.missing ? "text-danger" : ""}`}>{s.name}</div>
                      <div className="truncate font-mono text-[11px] text-muted">{s.host || "—"}</div>
                    </div>
                    {s.items.map((it) => (
                      <div key={it.deployId} className="flex items-start gap-1.5 px-2 pt-1" style={{ height: ITEM_H }} data-topo-item={it.title}>
                        <span className="mt-1 h-2 w-2 shrink-0 rounded-full" style={{ background: it.color }} aria-hidden />
                        <span className="min-w-0">
                          <span className="block truncate" title={it.title}>
                            {it.title}
                          </span>
                          <span className="block truncate text-[11px] text-muted" title={it.detail}>
                            {it.detail}
                          </span>
                        </span>
                      </div>
                    ))}
                  </div>
                ))}
              </div>
            </div>
            <div className="mt-2 text-[11px] text-muted">这张图是按 Qimen 里保存的部署画的，不连服务器：表示「按这样部署」，不代表服务现在在不在运行（要看运行情况，打开那套部署点「状态」）。</div>
          </>
        )}
      </div>
    </Modal>
  );
}
