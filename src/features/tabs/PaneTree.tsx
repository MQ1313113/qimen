import { useMemo } from "react";

import type { OpenTarget } from "../../lib/ipc";
import { useTabs, type Layout, type Tab } from "../../stores/tabs";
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

/** 把布局树换算成每个窗格的百分比矩形。窗格始终作为同级元素渲染，分屏 / 关闭不会重建终端。 */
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

export function PaneTree({ tab, active, titleOf }: { tab: Tab; active: boolean; titleOf: (connId: string | null, adhoc?: Tab["adhoc"]) => string }) {
  const { focusPane, setRatio, splitPane, closePane } = useTabs();
  const multi = Object.keys(tab.panes).length > 1;
  const placement = useMemo(() => {
    const out: Placement = { panes: [], separators: [] };
    place(tab.layout, { x: 0, y: 0, w: 100, h: 100 }, [], out);
    return out;
  }, [tab.layout]);

  const startDrag = (e: React.MouseEvent<HTMLDivElement>, sep: Placement["separators"][number]) => {
    e.preventDefault();
    const root = e.currentTarget.parentElement!.getBoundingClientRect();
    const onMove = (ev: MouseEvent) => {
      // 鼠标位置 → 相对容器矩形的比例
      const frac =
        sep.dir === "row"
          ? ((ev.clientX - root.left) / root.width) * 100 - sep.container.x
          : ((ev.clientY - root.top) / root.height) * 100 - sep.container.y;
      const size = sep.dir === "row" ? sep.container.w : sep.container.h;
      setRatio(tab.id, sep.path, Math.min(0.85, Math.max(0.15, frac / size)));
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
      {/* 按窗格 ID 排序，保证 DOM 顺序稳定（布局变化只改样式） */}
      {[...placement.panes]
        .sort((a, b) => a.paneId.localeCompare(b.paneId))
        .map(({ paneId, rect }) => {
          const pane = tab.panes[paneId];
          if (!pane) return null;
          const target: OpenTarget = pane.adhoc ?? { type: "saved", connId: pane.connId! };
          const focused = tab.focusedPane === pane.id;
          return (
            <div
              key={pane.id}
              className={`absolute min-h-0 min-w-0 ${multi ? "p-[2px]" : ""}`}
              style={pct(rect)}
              onMouseDownCapture={() => focusPane(pane.id)}
              onFocusCapture={() => focusPane(pane.id)}
              data-pane-id={pane.id}
              data-focused={focused || undefined}
            >
              <div className={`h-full w-full ${multi && focused ? "ring-1 ring-accent ring-inset" : ""}`}>
                <TerminalView
                  tabId={pane.id}
                  target={target}
                  active={active}
                  focused={active && focused}
                  title={titleOf(pane.connId, pane.adhoc)}
                  onSplit={(dir) => splitPane(pane.id, dir)}
                  onClosePane={multi ? () => closePane(pane.id) : undefined}
                />
              </div>
            </div>
          );
        })}
      {placement.separators.map((sep) => (
        <div
          key={sep.path.join("-")}
          role="separator"
          aria-orientation={sep.dir === "row" ? "vertical" : "horizontal"}
          className={`absolute z-10 bg-line hover:bg-accent/60 ${sep.dir === "row" ? "w-1 cursor-col-resize" : "h-1 cursor-row-resize"}`}
          style={
            sep.dir === "row"
              ? { left: `calc(${sep.pos}% - 2px)`, top: `${sep.container.y}%`, height: `${sep.container.h}%` }
              : { top: `calc(${sep.pos}% - 2px)`, left: `${sep.container.x}%`, width: `${sep.container.w}%` }
          }
          onMouseDown={(e) => startDrag(e, sep)}
        />
      ))}
    </div>
  );
}
