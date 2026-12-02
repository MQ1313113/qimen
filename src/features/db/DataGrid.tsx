import * as ContextMenu from "@radix-ui/react-context-menu";
import { ArrowDown, ArrowUp, Copy } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { Button, Modal } from "../../components/ui";
import type { DbCell, DbColumn, DbSort } from "../../lib/ipc";

const ROW_H = 26;
const HEADER_H = 28;
const OVERSCAN = 8;

const menuCls = "min-w-[180px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

function MenuItem({ children, onSelect }: { children: ReactNode; onSelect: () => void }) {
  return (
    <ContextMenu.Item className={itemCls} onSelect={onSelect}>
      {children}
    </ContextMenu.Item>
  );
}

export async function copyText(t: string) {
  const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
  await writeText(t).catch(() => {});
}

/** 单元格显示文本 */
export function cellText(v: DbCell): string {
  if (v === null || v === undefined) return "";
  if (typeof v === "string") return v;
  if (typeof v === "number" || typeof v === "boolean") return String(v);
  if (typeof v === "object" && !Array.isArray(v) && "$hex" in v) return "0x" + String((v as { $hex: string }).$hex);
  return JSON.stringify(v);
}

function isHex(v: DbCell): v is { $hex: string } {
  return typeof v === "object" && v !== null && !Array.isArray(v) && "$hex" in v;
}

/** SQL 字面量（INSERT 复制用） */
function sqlLiteral(v: DbCell, numeric: boolean): string {
  if (v === null || v === undefined) return "NULL";
  if (typeof v === "number") return String(v);
  if (typeof v === "boolean") return v ? "1" : "0";
  if (isHex(v)) return "0x" + v.$hex;
  const s = typeof v === "string" ? v : JSON.stringify(v);
  if (numeric && /^-?\d+(\.\d+)?$/.test(s)) return s;
  return "'" + s.replace(/\\/g, "\\\\").replace(/'/g, "\\'") + "'";
}

function csvField(s: string): string {
  return /[",\n\r]/.test(s) ? '"' + s.replace(/"/g, '""') + '"' : s;
}

export function rowsToCsv(columns: DbColumn[], rows: DbCell[][]): string {
  const head = columns.map((c) => csvField(c.name)).join(",");
  return [head, ...rows.map((r) => r.map((v) => csvField(cellText(v))).join(","))].join("\n");
}

export function rowsToJson(columns: DbColumn[], rows: DbCell[][]): string {
  return JSON.stringify(
    rows.map((r) => Object.fromEntries(columns.map((c, i) => [c.name, r[i] ?? null]))),
    null,
    2,
  );
}

export function rowsToInsert(table: string, columns: DbColumn[], rows: DbCell[][]): string {
  const cols = columns.map((c) => "`" + c.name.replace(/`/g, "``") + "`").join(", ");
  return rows.map((r) => `INSERT INTO ${table} (${cols}) VALUES (${r.map((v, i) => sqlLiteral(v, columns[i]?.numeric ?? false)).join(", ")});`).join("\n");
}

function defaultWidth(c: DbColumn, sample: DbCell[]): number {
  if (c.numeric) return 96;
  let max = c.name.length;
  for (const v of sample) max = Math.max(max, cellText(v).length);
  return Math.min(320, Math.max(90, 24 + max * 7.2));
}

export interface DataGridProps {
  columns: DbColumn[];
  rows: DbCell[][];
  /** 排序状态与回调；不传则表头不可点 */
  sort?: DbSort | null;
  onSort?: (s: DbSort | null) => void;
  /** 复制为 INSERT 时的表名（不传则菜单里不显示该项） */
  insertTable?: string;
  /** 行号起始（分页时显示真实行号） */
  rowOffset?: number;
  emptyText?: string;
}

/**
 * 虚拟滚动数据网格：只渲染可见行；列宽可拖；点表头排序；双击单元格看完整值；右键复制。
 */
export function DataGrid({ columns, rows, sort, onSort, insertTable, rowOffset = 0, emptyText = "没有数据" }: DataGridProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportH, setViewportH] = useState(400);
  // 列集合变化时列宽 / 选中都按新列集合重新派生（不用 effect 里 setState）
  const colKey = columns.map((c) => c.name + ":" + c.typeName).join("|");
  const defaultWidths = useMemo(
    () => columns.map((c, i) => defaultWidth(c, rows.slice(0, 50).map((r) => r[i]))),
    // 只在列变化时重算，行数据变化不改列宽
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [colKey],
  );
  const [widthOverride, setWidthOverride] = useState<{ key: string; widths: number[] } | null>(null);
  const widths = widthOverride?.key === colKey ? widthOverride.widths : defaultWidths;
  const setWidths = (f: (w: number[]) => number[]) => setWidthOverride({ key: colKey, widths: f(widths) });
  const [selState, setSelState] = useState<{ key: string; r: number; c: number } | null>(null);
  const sel = selState?.key === colKey ? selState : null;
  const setSel = (v: { r: number; c: number } | null) => setSelState(v ? { key: colKey, ...v } : null);
  const [detail, setDetail] = useState<{ r: number; c: number } | null>(null);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    // ResizeObserver 首次 observe 就会回调一次，不需要在 effect 里同步 setState
    const ro = new ResizeObserver(([e]) => setViewportH(e.contentRect.height));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const total = rows.length;
  const start = Math.max(0, Math.floor(scrollTop / ROW_H) - OVERSCAN);
  const end = Math.min(total, Math.ceil((scrollTop + viewportH) / ROW_H) + OVERSCAN);
  const template = useMemo(() => ["48px", ...widths.map((w) => `${w}px`)].join(" "), [widths]);
  const totalWidth = 48 + widths.reduce((a, b) => a + b, 0);

  const startResize = (i: number) => (e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const startX = e.clientX;
    const startW = widths[i];
    const onMove = (ev: MouseEvent) => {
      const w = Math.max(40, Math.min(900, startW + ev.clientX - startX));
      setWidths((ws) => ws.map((x, j) => (j === i ? w : x)));
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
    };
    document.body.style.cursor = "col-resize";
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const copyCell = useCallback((r: number, c: number) => copyText(cellText(rows[r]?.[c] ?? null)), [rows]);
  const copyRow = (r: number, fmt: "tsv" | "json" | "insert") => {
    const row = rows[r];
    if (!row) return;
    if (fmt === "tsv") return copyText(row.map(cellText).join("\t"));
    if (fmt === "json") return copyText(rowsToJson(columns, [row]));
    return copyText(rowsToInsert(insertTable ?? "`table`", columns, [row]));
  };

  // 键盘：方向键移动选中，⌘C 复制单元格
  const onKeyDown = (e: React.KeyboardEvent) => {
    if (!sel) return;
    const mod = e.metaKey || e.ctrlKey;
    if (mod && e.key.toLowerCase() === "c") {
      e.preventDefault();
      copyCell(sel.r, sel.c);
      return;
    }
    const move = (dr: number, dc: number) => {
      e.preventDefault();
      const r = Math.max(0, Math.min(total - 1, sel.r + dr));
      const c = Math.max(0, Math.min(columns.length - 1, sel.c + dc));
      setSel({ r, c });
      const el = scrollRef.current;
      if (el) {
        const top = r * ROW_H;
        if (top < el.scrollTop) el.scrollTop = top;
        else if (top + ROW_H > el.scrollTop + viewportH) el.scrollTop = top + ROW_H - viewportH;
      }
    };
    if (e.key === "ArrowDown") move(1, 0);
    else if (e.key === "ArrowUp") move(-1, 0);
    else if (e.key === "ArrowLeft") move(0, -1);
    else if (e.key === "ArrowRight") move(0, 1);
    else if (e.key === "Enter") setDetail(sel);
  };

  const sortIcon = (name: string) =>
    sort && sort.column === name ? (sort.desc ? <ArrowDown size={11} className="shrink-0" /> : <ArrowUp size={11} className="shrink-0" />) : null;

  const headerClick = (name: string) => {
    if (!onSort) return;
    if (!sort || sort.column !== name) onSort({ column: name, desc: false });
    else if (!sort.desc) onSort({ column: name, desc: true });
    else onSort(null);
  };

  const detailValue = detail ? (rows[detail.r]?.[detail.c] ?? null) : null;
  const detailText = useMemo(() => {
    if (detail === null) return "";
    const v = detailValue;
    if (typeof v === "string") {
      const t = v.trim();
      if (t.startsWith("{") || t.startsWith("[")) {
        try {
          return JSON.stringify(JSON.parse(t), null, 2);
        } catch {
          return v;
        }
      }
      return v;
    }
    return v === null ? "NULL" : typeof v === "object" ? JSON.stringify(v, null, 2) : String(v);
  }, [detail, detailValue]);

  return (
    <div className="flex h-full min-h-0 flex-col text-[12px]" data-grid>
      <div
        ref={scrollRef}
        className="relative min-h-0 flex-1 overflow-auto outline-none"
        tabIndex={0}
        onScroll={(e) => setScrollTop(e.currentTarget.scrollTop)}
        onKeyDown={onKeyDown}
        role="grid"
        aria-rowcount={total}
        aria-colcount={columns.length}
      >
        <div style={{ width: totalWidth, minWidth: "100%" }}>
          {/* 表头 */}
          <div
            className="sticky top-0 z-10 grid border-b border-line bg-panel text-[11px] font-medium text-muted select-none"
            style={{ gridTemplateColumns: template, height: HEADER_H }}
            role="row"
          >
            <div className="flex items-center justify-center border-r border-line">#</div>
            {columns.map((c, i) => (
              <div
                key={i}
                role="columnheader"
                aria-sort={sort?.column === c.name ? (sort.desc ? "descending" : "ascending") : "none"}
                className={`relative flex items-center gap-1 overflow-hidden border-r border-line px-2 ${onSort ? "cursor-pointer hover:bg-hover" : ""} ${c.numeric ? "justify-end" : ""}`}
                title={`${c.name}  ${c.typeName}`}
                onClick={() => headerClick(c.name)}
              >
                <span className="truncate text-fg">{c.name}</span>
                {sortIcon(c.name)}
                <span className="ml-auto shrink-0 pl-1 font-normal text-muted/70">{c.typeName}</span>
                <span
                  role="separator"
                  aria-orientation="vertical"
                  aria-label={`调整「${c.name}」列宽`}
                  className="absolute top-0 right-0 bottom-0 w-[6px] cursor-col-resize hover:bg-accent/40"
                  onMouseDown={startResize(i)}
                  onClick={(e) => e.stopPropagation()}
                />
              </div>
            ))}
          </div>

          {total === 0 && <div className="px-3 py-6 text-center text-muted">{emptyText}</div>}
          {/* 可见行之前的占位 */}
          {start > 0 && <div style={{ height: start * ROW_H }} />}
          {rows.slice(start, end).map((row, k) => {
            const r = start + k;
            return (
              <ContextMenu.Root key={r}>
                <ContextMenu.Trigger asChild>
                  <div
                    role="row"
                    aria-rowindex={r + 1}
                    className={`grid border-b border-line/60 ${sel?.r === r ? "bg-selected/40" : r % 2 ? "bg-panel/40" : ""} hover:bg-hover`}
                    style={{ gridTemplateColumns: template, height: ROW_H }}
                  >
                    <div className="flex items-center justify-center border-r border-line/60 font-mono text-[11px] text-muted">{rowOffset + r + 1}</div>
                    {columns.map((c, ci) => {
                      const v = row[ci] ?? null;
                      const selected = sel?.r === r && sel?.c === ci;
                      return (
                        <div
                          key={ci}
                          role="gridcell"
                          aria-selected={selected}
                          className={`flex items-center overflow-hidden border-r border-line/60 px-2 whitespace-nowrap ${c.numeric ? "justify-end font-mono" : ""} ${
                            selected ? "ring-1 ring-accent ring-inset" : ""
                          }`}
                          onMouseDown={() => {
                            setSel({ r, c: ci });
                            scrollRef.current?.focus();
                          }}
                          onDoubleClick={() => setDetail({ r, c: ci })}
                          title={cellText(v)}
                        >
                          {v === null ? (
                            <span className="text-muted/70 italic">NULL</span>
                          ) : isHex(v) ? (
                            <span className="truncate font-mono text-muted">{cellText(v)}</span>
                          ) : (
                            <span className="truncate">{cellText(v)}</span>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </ContextMenu.Trigger>
                <ContextMenu.Portal>
                  <ContextMenu.Content className={menuCls}>
                    <MenuItem onSelect={() => copyCell(r, sel?.r === r ? sel.c : 0)}>
                      <Copy size={12} /> 复制单元格
                    </MenuItem>
                    <MenuItem onSelect={() => copyRow(r, "tsv")}>复制整行（Tab 分隔）</MenuItem>
                    <MenuItem onSelect={() => copyRow(r, "json")}>复制整行为 JSON</MenuItem>
                    {insertTable && <MenuItem onSelect={() => copyRow(r, "insert")}>复制整行为 INSERT</MenuItem>}
                    <ContextMenu.Separator className="my-1 h-px bg-line" />
                    <MenuItem onSelect={() => copyText(rowsToCsv(columns, rows))}>复制全部为 CSV</MenuItem>
                    <MenuItem onSelect={() => copyText(rowsToJson(columns, rows))}>复制全部为 JSON</MenuItem>
                    {insertTable && <MenuItem onSelect={() => copyText(rowsToInsert(insertTable, columns, rows))}>复制全部为 INSERT</MenuItem>}
                    <ContextMenu.Separator className="my-1 h-px bg-line" />
                    <MenuItem onSelect={() => setDetail({ r, c: sel?.r === r ? sel.c : 0 })}>查看完整值…</MenuItem>
                  </ContextMenu.Content>
                </ContextMenu.Portal>
              </ContextMenu.Root>
            );
          })}
          {end < total && <div style={{ height: (total - end) * ROW_H }} />}
        </div>
      </div>

      {detail && (
        <Modal
          open
          onOpenChange={(o) => !o && setDetail(null)}
          title={`${columns[detail.c]?.name ?? ""}  ·  第 ${rowOffset + detail.r + 1} 行`}
          width={640}
          footer={
            <>
              <Button onClick={() => copyText(detailText)}>
                <Copy size={13} /> 复制
              </Button>
              <Button variant="primary" onClick={() => setDetail(null)}>
                关闭
              </Button>
            </>
          }
        >
          <div className="mb-1 text-[11px] text-muted">{columns[detail.c]?.typeName}</div>
          <pre className="selectable max-h-[60vh] overflow-auto rounded border border-line bg-panel p-2 font-mono text-[12px] whitespace-pre-wrap break-all">{detailText}</pre>
        </Modal>
      )}
    </div>
  );
}
