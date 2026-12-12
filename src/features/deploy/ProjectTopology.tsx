// 一个项目的架构拓扑图 + 连接信息（同一个对话框的两页）。
// 拓扑图：左边一列是部署（装的是什么），右边一列是服务器（装在哪台），连线 = 这套部署用到了这台服务器，
// 线直接连到服务器框里它自己的那一行。竖着排是因为对话框宽度有限：部署一多，横着排一行放不下。
// 只用 Qimen 里保存的信息画（不连服务器）：画的是「打算 / 已经这么部署」，不代表服务现在是不是在运行。
import { Maximize2, Minus, Plus } from "lucide-react";
import { useState } from "react";
import { Modal } from "../../components/ui";
import type { Connection, DeployPackEntry, Deployment } from "../../lib/ipc";
import { ConnInfoPanel } from "./ConnInfo";

const COLORS = ["#3b82f6", "#10b981", "#f59e0b", "#ef4444", "#8b5cf6", "#06b6d4", "#ec4899", "#84cc16"];
const DW = 210; // 部署框
const DH = 46;
const DGAP = 10;
const SW = 290; // 服务器框
const SGAP = 14;
const ITEM_H = 36;
const SERVER_HEAD = 42;
const COL_GAP = 150; // 两列之间留给连线
const PAD = 8;
const MODAL_W = 980;
const ZOOMS = [0.4, 0.5, 0.6, 0.75, 0.9, 1, 1.25, 1.5, 2];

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

/** 两列各自从上往下排，矮的那一列竖着居中。返回每个框的位置和整张图的大小（没有缩放时的像素） */
export function layoutTopology(nodeCount: number, serverItems: number[]) {
  const hS = (items: number) => SERVER_HEAD + Math.max(1, items) * ITEM_H + 6;
  const colD = nodeCount * DH + Math.max(0, nodeCount - 1) * DGAP;
  const colS = serverItems.reduce((a, n) => a + hS(n), 0) + Math.max(0, serverItems.length - 1) * SGAP;
  const inner = Math.max(colD, colS);
  const topD = PAD + (inner - colD) / 2;
  let y = PAD + (inner - colS) / 2;
  const servers = serverItems.map((n) => {
    const box = { x: PAD + DW + COL_GAP, y, h: hS(n) };
    y += box.h + SGAP;
    return box;
  });
  return {
    width: PAD * 2 + DW + COL_GAP + SW,
    height: inner + PAD * 2,
    deploys: Array.from({ length: nodeCount }, (_, i) => ({ x: PAD, y: topD + i * (DH + DGAP) })),
    servers,
  };
}

/** 刚打开时用多大：整张图放得进对话框就原样大小，放不进就缩到放得进（最小缩到 50%，再小字就看不清了） */
export function fitZoom(width: number, height: number, roomW: number, roomH: number): number {
  const z = Math.min(1, roomW / width, roomH / height);
  return Math.max(0.5, Math.round(z * 100) / 100);
}

export function ProjectTopology(props: {
  project: string;
  deployments: Deployment[];
  packs: DeployPackEntry[];
  connections: Connection[];
  /** 打开时先看哪一页 */
  tab?: "topology" | "connections";
  onPick: (deployId: string) => void;
  onClose: () => void;
}) {
  const [tab, setTab] = useState<"topology" | "connections">(props.tab ?? "topology");
  const { nodes, servers, edges } = buildTopology(props.deployments, props.packs, props.connections);
  const lay = layoutTopology(
    nodes.length,
    servers.map((s) => s.items.length),
  );
  // 对话框里能给图用的地方：宽度是对话框减去两边的留白；高度按窗口估（对话框最高占窗口的 85%，上下还有标题、说明、工具条）
  const roomW = MODAL_W - 34;
  const roomH = Math.max(240, (typeof window === "undefined" ? 800 : window.innerHeight) * 0.85 - 210);
  const fit = fitZoom(lay.width, lay.height, roomW, roomH);
  const [picked, setPicked] = useState<number | null>(null);
  const zoom = picked ?? fit;
  const step = (dir: 1 | -1) => {
    const next = dir > 0 ? ZOOMS.find((z) => z > zoom + 0.001) : [...ZOOMS].reverse().find((z) => z < zoom - 0.001);
    if (next) setPicked(next);
  };
  const empty = nodes.length === 0;

  return (
    <Modal open onOpenChange={(o) => !o && props.onClose()} title={`「${props.project}」的架构拓扑图`} width={empty ? 520 : MODAL_W}>
      <div className="text-[12px]" data-topology={props.project}>
        {empty ? (
          <div className="py-10 text-center text-muted">这个项目（连同它的子项目）里还没有部署</div>
        ) : (
          <>
            <div className="mb-2 flex items-center gap-2">
              <div role="tablist" aria-label="看什么" className="flex shrink-0 rounded border border-line p-0.5">
                {(
                  [
                    ["topology", "拓扑图"],
                    ["connections", "连接信息"],
                  ] as const
                ).map(([id, label]) => (
                  <button key={id} role="tab" aria-selected={tab === id} className={`rounded px-2.5 py-0.5 ${tab === id ? "bg-accent text-white" : "text-muted hover:bg-hover"}`} onClick={() => setTab(id)}>
                    {label}
                  </button>
                ))}
              </div>
              <span className="min-w-0 flex-1 truncate text-muted">
                {nodes.length} 套部署、{servers.length} 台服务器
              </span>
              {tab === "topology" && (
                <div className="flex shrink-0 items-center gap-1" data-topo-zoom={Math.round(zoom * 100)}>
                  <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-40" title="缩小" aria-label="缩小" disabled={zoom <= ZOOMS[0] + 0.001} onClick={() => step(-1)}>
                    <Minus size={13} />
                  </button>
                  <button className="w-11 rounded py-0.5 text-center tabular-nums hover:bg-hover" title="回到 100%" aria-label="缩放比例" onClick={() => setPicked(1)}>
                    {Math.round(zoom * 100)}%
                  </button>
                  <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-40" title="放大" aria-label="放大" disabled={zoom >= ZOOMS[ZOOMS.length - 1] - 0.001} onClick={() => step(1)}>
                    <Plus size={13} />
                  </button>
                  <button className="rounded p-1 text-muted hover:bg-hover" title="适应窗口：缩到整张图都看得见" aria-label="适应窗口" onClick={() => setPicked(null)}>
                    <Maximize2 size={13} />
                  </button>
                </div>
              )}
            </div>
            {tab === "connections" ? (
              <ConnInfoPanel project={props.project} deployments={props.deployments} packs={props.packs} connections={props.connections} onPick={props.onPick} />
            ) : (
              <>
                <div className="mb-2 text-muted">左边是部署，右边是服务器；连线表示这套部署装在了这台服务器上。点左边的部署可以直接打开它；按住 Ctrl / ⌘ 滚动鼠标滚轮也能缩放。</div>
                <div
                  className="overflow-auto rounded border border-line/60 bg-panel/40"
                  style={{ maxHeight: roomH + 16 }}
                  onWheel={(e) => {
                    if (!e.ctrlKey && !e.metaKey) return;
                    e.preventDefault();
                    step(e.deltaY < 0 ? 1 : -1);
                  }}
                >
                  {/* 外面这层按缩放后的大小占位（滚动条才对），里面那层按原始大小画、整体缩放 */}
                  <div className="relative mx-auto" style={{ width: lay.width * zoom, height: lay.height * zoom }}>
                    <div className="absolute top-0 left-0" style={{ width: lay.width, height: lay.height, transform: `scale(${zoom})`, transformOrigin: "0 0" }} data-topo-canvas>
                      <svg className="pointer-events-none absolute inset-0" width={lay.width} height={lay.height} aria-hidden>
                        {edges.map((e) => {
                          const di = nodes.findIndex((n) => n.deployment.id === e.deployId);
                          const si = servers.findIndex((s) => s.connId === e.connId);
                          const row = servers[si].items.findIndex((it) => it.deployId === e.deployId);
                          const x1 = lay.deploys[di].x + DW;
                          const y1 = lay.deploys[di].y + DH / 2;
                          const x2 = lay.servers[si].x;
                          const y2 = lay.servers[si].y + SERVER_HEAD + Math.max(0, row) * ITEM_H + ITEM_H / 2;
                          return (
                            <path
                              key={`${e.deployId}-${e.connId}`}
                              d={`M ${x1} ${y1} C ${x1 + COL_GAP / 2} ${y1}, ${x2 - COL_GAP / 2} ${y2}, ${x2} ${y2}`}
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
                          className="absolute overflow-hidden rounded-md border bg-bg px-2 py-1 text-left shadow-sm hover:bg-hover"
                          style={{ left: lay.deploys[i].x, top: lay.deploys[i].y, width: DW, height: DH, borderColor: n.color, borderLeftWidth: 4 }}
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
                          className={`absolute overflow-hidden rounded-md border bg-bg shadow-sm ${s.missing ? "border-danger" : "border-line"}`}
                          style={{ left: lay.servers[i].x, top: lay.servers[i].y, width: SW, height: lay.servers[i].h }}
                          data-topo-server={s.name}
                        >
                          <div className="border-b border-line bg-panel px-2 py-1" style={{ height: SERVER_HEAD }}>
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
                </div>
                <div className="mt-2 text-[11px] text-muted">
                  这张图是按 Qimen 里保存的部署画的，不连服务器：表示「按这样部署」，不代表服务现在在不在运行（要看运行情况，打开那套部署点「状态」）。各服务的地址、端口、账号在「连接信息」那一页。
                </div>
              </>
            )}
          </>
        )}
      </div>
    </Modal>
  );
}
