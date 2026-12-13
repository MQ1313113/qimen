import { useMemo } from "react";

import type { OpenTarget } from "../../lib/ipc";
import { useTabs, type Layout, type Tab } from "../../stores/tabs";
import { useBroadcast } from "../ssh/broadcast";
import { TerminalView } from "../ssh/TerminalView";

interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface Placement {
  panes: { paneId: string; rect: Rect }[];
  /** 分隔条：所在容器矩形、方向、在布局树中的路径（用于改比例） */
  separators: { path: number[]; dir: "row" | "col"; container: Rect; pos: number }[];
}

/** 把布局树换算成每个窗格的百分比矩形 */
function place(layout: Layout, rect: Rect, path: number[], out: Placement) {
  if (layout.type === "leaf") {
    out.panes.push({ paneId: layout.paneId, rect });
    return;
  }
  const row = layout.dir === "row";
  const size = row ? rect.w : rect.h;
  const first = size * layout.ratio;
  const a: Rect = row ? { ...rect, w: first } : { ...rect, h: first };
  const b: Rect = row ? { ...rect, x: rect.x + first, w: size - first } : { ...rect, y: rect.y + first, h: size - first };
  out.separators.push({ path, dir: layout.dir, container: rect, pos: row ? a.x + a.w : a.y + a.h });
  place(layout.a, a, [...path, 0], out);
  place(layout.b, b, [...path, 1], out);
}

type TitleOf = (connId: string | null, adhoc?: Tab["adhoc"]) => string;

/**
 * 所有 SSH 标签的窗格放在同一层渲染，按窗格 ID 排序、key 固定：
 * 窗格在标签之间搬动（合并 / 拆出）时 React 不会卸载终端，会话和输出都保留。
 * 每个窗格的位置和可见性由它当前所属的标签决定。
 */
export function PaneLayer({ tabs, activeId, titleOf }: { tabs: Tab[]; activeId: string | null; titleOf: TitleOf }) {
  const { focusPane, setRatio, splitPane, requestClosePane, mergeTab, detachPane } = useTabs();

  const placements = useMemo(() => {
    const byPane = new Map<string, { tab: Tab; rect: Rect; multi: boolean }>();
    const seps: { tabId: string; sep: Placement["separators"][number] }[] = [];
    for (const tab of tabs) {
      const out: Placement = { panes: [], separators: [] };
      place(tab.layout, { x: 0, y: 0, w: 100, h: 100 }, [], out);
      const multi = Object.keys(tab.panes).length > 1;
      for (const p of out.panes) byPane.set(p.paneId, { tab, rect: p.rect, multi });
      for (const sep of out.separators) seps.push({ tabId: tab.id, sep });
    }
    return { byPane, seps };
  }, [tabs]);

  const allPanes = useMemo(() => [...placements.byPane.keys()].sort(), [placements]);
  const live = useBroadcast((s) => s.live);
  const liveScope = useBroadcast((s) => s.scope);

  const startDrag = (e: React.MouseEvent<HTMLDivElement>, tabId: string, sep: Placement["separators"][number]) => {
    e.preventDefault();
    const root = e.currentTarget.parentElement!.getBoundingClientRect();
    const onMove = (ev: MouseEvent) => {
      const frac =
        sep.dir === "row"
          ? ((ev.clientX - root.left) / root.width) * 100 - sep.container.x
          : ((ev.clientY - root.top) / root.height) * 100 - sep.container.y;
      const size = sep.dir === "row" ? sep.container.w : sep.container.h;
      setRatio(tabId, sep.path, Math.min(0.85, Math.max(0.15, frac / size)));
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const pct = (r: Rect) => ({ left: `${r.x}%`, top: `${r.y}%`, width: `${r.w}%`, height: `${r.h}%` });

  return (
    <div className="relative h-full w-full">
      {allPanes.map((paneId) => {
        const info = placements.byPane.get(paneId)!;
        const { tab, rect, multi } = info;
        const pane = tab.panes[paneId];
        const target: OpenTarget = pane.adhoc ?? { type: "saved", connId: pane.connId! };
        const active = tab.id === activeId;
        const focused = tab.focusedPane === pane.id;
        // 可合并的其他标签（排除自己）
        // 「同步键盘输入」开着、这个窗格在范围内、范围里不止它一个：标出来，让人一眼知道敲的键会到这里
        const inScope = liveScope === "all" ? allPanes.length : liveScope === "tab" && tab.id === activeId ? Object.keys(tab.panes).length : 0;
        const receiving = live && inScope > 1;
        const others = tabs.filter((t) => t.id !== tab.id).map((t) => ({ id: t.id, title: titleOf(t.connId, t.adhoc), panes: Object.keys(t.panes).length }));
        return (
          <div
            key={pane.id}
            className={`absolute min-h-0 min-w-0 ${multi ? "p-[2px]" : ""}`}
            style={{ ...pct(rect), visibility: active ? "visible" : "hidden" }}
            onMouseDownCapture={() => focusPane(pane.id)}
            onFocusCapture={() => focusPane(pane.id)}
            data-pane-id={pane.id}
            data-tab-id={tab.id}
            data-focused={focused || undefined}
            data-broadcasting={receiving || undefined}
          >
            {receiving && <div className="pointer-events-none absolute right-4 bottom-2 z-10 rounded bg-danger px-1.5 py-0.5 text-[10px] font-medium text-white shadow">同步输入中</div>}
            <div className="relative h-full w-full">
              <TerminalView
                tabId={pane.id}
                target={target}
                active={active}
                focused={active && focused}
                title={titleOf(pane.connId, pane.adhoc)}
                split={{
                  others,
                  duplicate: (dir) => splitPane(pane.id, dir),
                  merge: (sourceTabId, dir) => mergeTab(pane.id, sourceTabId, dir),
                  detach: multi ? () => detachPane(pane.id) : undefined,
                }}
                onClosePane={multi ? () => requestClosePane(pane.id) : undefined}
              />
              {/* 焦点框 / 「同步输入中」的红框：单独一层盖在内容上面。
                  原来是画在外面那层上的内描边——终端、标题栏、文件面板都有自己的底色，把它整个盖住了，
                  分屏时看不出键盘在哪个窗格，开着同步输入时红框也只露出底下一条 */}
              {(receiving || (multi && focused)) && (
                <div className={`pointer-events-none absolute inset-0 z-10 ring-inset ${receiving ? "ring-2 ring-danger" : "ring-1 ring-accent"}`} data-pane-ring={receiving ? "broadcast" : "focus"} />
              )}
            </div>
          </div>
        );
      })}
      {placements.seps
        .filter(({ tabId }) => tabId === activeId)
        .map(({ tabId, sep }) => (
          <div
            key={`${tabId}:${sep.path.join("-")}`}
            role="separator"
            aria-orientation={sep.dir === "row" ? "vertical" : "horizontal"}
            className={`absolute z-10 bg-line hover:bg-accent/60 ${sep.dir === "row" ? "w-1 cursor-col-resize" : "h-1 cursor-row-resize"}`}
            style={
              sep.dir === "row"
                ? { left: `calc(${sep.pos}% - 2px)`, top: `${sep.container.y}%`, height: `${sep.container.h}%` }
                : { top: `calc(${sep.pos}% - 2px)`, left: `${sep.container.x}%`, width: `${sep.container.w}%` }
            }
            onMouseDown={(e) => startDrag(e, tabId, sep)}
          />
        ))}
    </div>
  );
}
