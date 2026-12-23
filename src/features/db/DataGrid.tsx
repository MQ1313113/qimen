import * as ContextMenu from "@radix-ui/react-context-menu";
import { ArrowDown, ArrowUp, Copy, Pencil, Trash2, Undo2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { Button, Modal } from "../../components/ui";
import type { ConnectionKind, DbCell, DbColumn, DbSort } from "../../lib/ipc";
import { boolLiteral, hexLiteral, quoteIdent, quoteString } from "./dialect";

const ROW_H = 26;
const HEADER_H = 28;
const OVERSCAN = 8;

const menuCls = "min-w-[180px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

function MenuItem({ children, onSelect, danger }: { children: ReactNode; onSelect: () => void; danger?: boolean }) {
  return (
    <ContextMenu.Item className={`${itemCls} ${danger ? "text-danger" : ""}`} onSelect={onSelect}>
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

/** SQL 字面量（INSERT 复制用）。kind：按哪种数据库的写法（不给 = MySQL） */
function sqlLiteral(v: DbCell, numeric: boolean, kind?: ConnectionKind, noBackslash = false): string {
  if (v === null || v === undefined) return "NULL";
  if (typeof v === "number") return String(v);
  if (typeof v === "boolean") return boolLiteral(kind, v);
  if (isHex(v)) return hexLiteral(kind, v.$hex);
  const s = typeof v === "string" ? v : JSON.stringify(v);
  if (numeric && /^-?\d+(\.\d+)?$/.test(s)) return s;
  return quoteString(kind, s, noBackslash);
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

/** table：已经按这种数据库的写法加好引号的表名 */
export function rowsToInsert(table: string, columns: DbColumn[], rows: DbCell[][], kind?: ConnectionKind, noBackslash = false): string {
  const cols = columns.map((c) => quoteIdent(kind ?? "mysql", c.name)).join(", ");
  return rows.map((r) => `INSERT INTO ${table} (${cols}) VALUES (${r.map((v, i) => sqlLiteral(v, columns[i]?.numeric ?? false, kind, noBackslash)).join(", ")});`).join("\n");
}

/** 估一段文字画出来有多宽（中日韩文字按两个字符算） */
function textWidth(s: string, perChar = 7.2): number {
  let n = 0;
  for (const ch of s) n += ch.charCodeAt(0) > 0x2e7f ? 2 : 1;
  return n * perChar;
}

/** 表头里列名 / 列名加类型各要多宽（字号 11px；含两边的留白和排序箭头的位置） */
function headWidth(c: DbColumn): { name: number; full: number } {
  const name = textWidth(c.name, 6.6) + 24;
  return { name, full: name + textWidth(c.typeName, 6.2) + 8 };
}

/**
 * 默认列宽：内容放得下；**列名一定放得下**；类型在不把列撑得太宽的前提下也放下（放不下时先省略的是类型）。
 * 原来只看内容：数字列固定 96，`id int unsigned` 这种表头里列名被挤成「i…」
 */
function defaultWidth(c: DbColumn, sample: DbCell[]): number {
  let content = 0;
  for (const v of sample) content = Math.max(content, textWidth(cellText(v)));
  const body = 20 + content;
  const head = headWidth(c);
  const base = Math.max(c.numeric ? 72 : 90, body, head.name);
  return Math.round(Math.min(360, Math.max(base, Math.min(head.full, base + 80))));
}

/** 行内编辑：改动由调用方攒着（`rows` 里已经是改过的值），网格只负责交互 */
export interface GridEditing {
  /** 已有的行能不能改 / 删（没有主键的表只能新增） */
  canModify: boolean;
  rowState: (r: number) => "new" | "deleted" | undefined;
  /** 这个格子有没有未提交的改动（新增行里表示「填过值」） */
  isChanged: (r: number, c: number) => boolean;
  onChange: (r: number, c: number, value: string | null) => void;
  /** 已有的行：标记删除 / 取消标记；新增的行：直接去掉 */
  onToggleDelete: (r: number) => void;
}

/** 能直接在格子里改的值：文本、数字、布尔、NULL（二进制和数组 / 对象不行） */
function isEditableValue(v: DbCell): boolean {
  return v === null || typeof v === "string" || typeof v === "number" || typeof v === "boolean";
}

/** 多行或很长的文本不能放进单行输入框（换行会丢），改用弹框里的多行编辑 */
function needsBigEditor(v: DbCell): boolean {
  return typeof v === "string" && (v.length > 200 || /[\r\n]/.test(v));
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
  /** 传了就能行内编辑 */
  edit?: GridEditing;
  /** 哪种数据库（复制为 INSERT 时的引号和字面量写法；不传按 MySQL） */
  dialect?: ConnectionKind;
  /** MySQL 的会话开着 NO_BACKSLASH_ESCAPES：复制为 INSERT 时字符串换成两种读法都对的写法 */
  noBackslash?: boolean;
  /** 传了的话，右键菜单里多出「按这个格子的值筛选」 */
  onFilter?: (column: string, op: "=" | "!=" | "isNull" | "isNotNull", value: string | null) => void;
}

/**
 * 虚拟滚动数据网格：只渲染可见行；列宽可拖；点表头排序；双击单元格看完整值；右键复制。
 */
export function DataGrid({ columns, rows, sort, onSort, insertTable, rowOffset = 0, emptyText = "没有数据", edit, dialect, noBackslash, onFilter }: DataGridProps) {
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
  // typed：选中格子后直接打字开始的修改（光标放在打的那个字后面，不全选）
  const [editing, setEditing] = useState<{ r: number; c: number; text: string; typed?: boolean } | null>(null);
  const [draft, setDraft] = useState<{ r: number; c: number; text: string } | null>(null);

  const canEdit = (r: number, c: number) => {
    if (!edit) return false;
    const st = edit.rowState(r);
    if (st === "deleted") return false;
    if (st === "new") return true;
    return edit.canModify && isEditableValue(rows[r]?.[c] ?? null);
  };
  // Enter / Esc / Tab 自己处理了提交或放弃；随后输入框卸载可能再触发一次 blur，要跳过
  const skipBlur = useRef(false);
  const closeDetail = () => {
    setDetail(null);
    setDraft(null);
  };
  const beginEdit = (r: number, c: number) => {
    skipBlur.current = false;
    const v = rows[r]?.[c] ?? null;
    if (needsBigEditor(v)) {
      setSel({ r, c });
      setDetail({ r, c });
      return;
    }
    setSel({ r, c });
    setEditing({ r, c, text: cellText(v) });
  };
  const commitEdit = (e: { r: number; c: number; text: string }) => {
    const v = rows[e.r]?.[e.c] ?? null;
    setEditing(null);
    // 原来是 NULL、什么都没填：不算改动（要空字符串可以用右键菜单）
    if (v === null && e.text === "") return;
    if (v !== null && cellText(v) === e.text) return;
    edit?.onChange(e.r, e.c, e.text);
  };

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    // ResizeObserver 首次 observe 就会回调一次，不需要在 effect 里同步 setState
    const ro = new ResizeObserver(([e]) => setViewportH(e.contentRect.height));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const total = rows.length;
  // 新增行出现在最后：滚到底让它可见
  const lastIsNew = total > 0 && edit?.rowState(total - 1) === "new";
  const prevTotal = useRef(total);
  useEffect(() => {
    if (lastIsNew && total > prevTotal.current && scrollRef.current) scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    prevTotal.current = total;
  }, [total, lastIsNew]);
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

  /** 双击列的分隔线：按这一页里最宽的内容和表头自动调整列宽 */
  const autoFit = (i: number) => {
    const c = columns[i];
    if (!c) return;
    // 普通文字是比例字体，量一下才准；数字列是等宽字体，按字数算就行
    const el = scrollRef.current;
    const ctx = c.numeric || !el ? null : document.createElement("canvas").getContext("2d");
    if (ctx && el) {
      const cs = getComputedStyle(el);
      ctx.font = `${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
    }
    let content = 0;
    for (const row of rows) {
      const t = cellText(row[i] ?? null);
      content = Math.max(content, ctx ? ctx.measureText(t).width : textWidth(t));
      if (content > 900) break;
    }
    const w = Math.round(Math.min(900, Math.max(60, content + 22, headWidth(c).full)));
    setWidths((ws) => ws.map((x, j) => (j === i ? w : x)));
  };

  /** 右键菜单里「按这个格子的值筛选」的几项（值太长、二进制、新增的行不给） */
  const filterItems = (r: number) => {
    if (!onFilter || sel?.r !== r || edit?.rowState(r) === "new") return null;
    const col = columns[sel.c];
    const v = rows[r]?.[sel.c] ?? null;
    if (!col || !isEditableValue(v)) return null;
    const text = v === null ? null : cellText(v);
    if (text !== null && text.length > 200) return null;
    const short = text === null ? "" : text.length > 24 ? `${text.slice(0, 24)}…` : text;
    return (
      <>
        <ContextMenu.Separator className="my-1 h-px bg-line" />
        {text === null ? (
          <>
            <MenuItem onSelect={() => onFilter(col.name, "isNull", null)}>筛选：{col.name} 是 NULL</MenuItem>
            <MenuItem onSelect={() => onFilter(col.name, "isNotNull", null)}>筛选：{col.name} 不是 NULL</MenuItem>
          </>
        ) : (
          <>
            <MenuItem onSelect={() => onFilter(col.name, "=", text)}>
              筛选：{col.name} = {short}
            </MenuItem>
            <MenuItem onSelect={() => onFilter(col.name, "!=", text)}>
              筛选：{col.name} ≠ {short}
            </MenuItem>
          </>
        )}
      </>
    );
  };

  const copyCell = useCallback((r: number, c: number) => copyText(cellText(rows[r]?.[c] ?? null)), [rows]);
  const copyRow = (r: number, fmt: "tsv" | "json" | "insert") => {
    const row = rows[r];
    if (!row) return;
    if (fmt === "tsv") return copyText(row.map(cellText).join("\t"));
    if (fmt === "json") return copyText(rowsToJson(columns, [row]));
    return copyText(rowsToInsert(insertTable ?? "`table`", columns, [row], dialect, noBackslash));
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
        // 竖直方向：表头粘在顶上，占掉可视区域最上面的一条（原来没算它，往下走时选中的那一行会被底边挡住）
        const top = r * ROW_H;
        if (top < el.scrollTop) el.scrollTop = top;
        else if (top + ROW_H + HEADER_H > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW_H + HEADER_H - el.clientHeight;
        // 水平方向：选中的格子要整个看得见（原来左右走出屏幕之后不跟着滚）
        const left = 48 + widths.slice(0, c).reduce((a, b) => a + b, 0);
        if (left < el.scrollLeft) el.scrollLeft = left;
        else if (left + widths[c] > el.scrollLeft + el.clientWidth) el.scrollLeft = left + widths[c] - el.clientWidth;
      }
    };
    const pageRows = Math.max(1, Math.floor((viewportH - HEADER_H) / ROW_H) - 1);
    if (e.key === "ArrowDown") move(1, 0);
    else if (e.key === "ArrowUp") move(-1, 0);
    else if (e.key === "ArrowLeft") move(0, -1);
    else if (e.key === "ArrowRight") move(0, 1);
    else if (e.key === "PageDown") move(pageRows, 0);
    else if (e.key === "PageUp") move(-pageRows, 0);
    else if (e.key === "Home") move(mod ? -total : 0, -columns.length);
    else if (e.key === "End") move(mod ? total : 0, columns.length);
    else if (e.key === "Enter" || e.key === "F2") {
      e.preventDefault();
      if (canEdit(sel.r, sel.c)) beginEdit(sel.r, sel.c);
      else setDetail(sel);
    } else if (e.key.length === 1 && !mod && !e.altKey && !e.nativeEvent.isComposing && canEdit(sel.r, sel.c) && !needsBigEditor(rows[sel.r]?.[sel.c] ?? null)) {
      // 选中格子直接打字 = 开始修改，打的字换掉原来的内容（Excel / Navicat 的习惯）。
      // 改动只是先攒着：格子会标黄，提交前还要看一遍 SQL；按 Esc 放弃这一格
      e.preventDefault();
      skipBlur.current = false;
      setEditing({ r: sel.r, c: sel.c, text: e.key, typed: true });
    }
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

  const detailEditable = !!detail && canEdit(detail.r, detail.c);
  // 草稿只属于当前打开的那个格子（换格子自动作废，不用 effect 清）
  const detailDraft = detail && draft && draft.r === detail.r && draft.c === detail.c ? draft.text : null;
  // 当前内容是 JSON 且还没排版：给一个「格式化」按钮（要用户自己点，不擅自改动内容）
  const detailCurrent = detailDraft ?? (typeof detailValue === "string" ? detailValue : "");
  const detailPretty = (() => {
    const t = detailCurrent.trim();
    if (!detailEditable || !(t.startsWith("{") || t.startsWith("["))) return null;
    try {
      const p = JSON.stringify(JSON.parse(t), null, 2);
      return p === detailCurrent ? null : p;
    } catch {
      return null;
    }
  })();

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
                <span className="min-w-0 truncate text-fg" data-col-name>
                  {c.name}
                </span>
                {sortIcon(c.name)}
                {/* 列窄的时候先省略的是类型，列名尽量留全 */}
                <span className="ml-auto min-w-0 shrink-[9999] truncate pl-1 font-normal text-muted/70">{c.typeName}</span>
                <span
                  role="separator"
                  aria-orientation="vertical"
                  aria-label={`调整「${c.name}」列宽`}
                  title="拖动调整列宽；双击按内容自动调整"
                  className="absolute top-0 right-0 bottom-0 w-[6px] cursor-col-resize hover:bg-accent/40"
                  onMouseDown={startResize(i)}
                  onClick={(e) => e.stopPropagation()}
                  onDoubleClick={(e) => {
                    e.stopPropagation();
                    autoFit(i);
                  }}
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
                    data-row-state={edit?.rowState(r)}
                    className={`grid border-b border-line/60 ${
                      edit?.rowState(r) === "deleted"
                        ? "bg-red-500/15 text-muted line-through"
                        : edit?.rowState(r) === "new"
                          ? "bg-green-500/15"
                          : sel?.r === r
                            ? "bg-selected/40"
                            : r % 2
                              ? "bg-panel/40"
                              : ""
                    } hover:bg-hover`}
                    style={{ gridTemplateColumns: template, height: ROW_H }}
                  >
                    <div className="flex items-center justify-center border-r border-line/60 font-mono text-[11px] text-muted">{rowOffset + r + 1}</div>
                    {columns.map((c, ci) => {
                      const v = row[ci] ?? null;
                      const selected = sel?.r === r && sel?.c === ci;
                      const changed = !!edit?.isChanged(r, ci);
                      const isNewRow = edit?.rowState(r) === "new";
                      if (editing && editing.r === r && editing.c === ci) {
                        return (
                          <div key={ci} role="gridcell" className="border-r border-line/60">
                            <input
                              autoFocus
                              aria-label={`编辑 ${c.name}`}
                              spellCheck={false}
                              value={editing.text}
                              onChange={(e) => setEditing({ r, c: ci, text: e.target.value })}
                              onFocus={(e) => {
                                // 直接打字开始的修改：光标放在打的那个字后面（全选的话下一个字会把它盖掉）
                                const n = e.currentTarget.value.length;
                                if (editing.typed) e.currentTarget.setSelectionRange(n, n);
                                else e.currentTarget.select();
                              }}
                              onBlur={() => {
                                if (skipBlur.current) skipBlur.current = false;
                                else commitEdit(editing);
                              }}
                              onKeyDown={(e) => {
                                e.stopPropagation();
                                if (e.key === "Enter") {
                                  e.preventDefault();
                                  skipBlur.current = true;
                                  commitEdit(editing);
                                  scrollRef.current?.focus();
                                } else if (e.key === "Escape") {
                                  e.preventDefault();
                                  skipBlur.current = true;
                                  setEditing(null);
                                  scrollRef.current?.focus();
                                } else if (e.key === "Tab") {
                                  e.preventDefault();
                                  skipBlur.current = true;
                                  commitEdit(editing);
                                  const nc = ci + (e.shiftKey ? -1 : 1);
                                  if (nc >= 0 && nc < columns.length && canEdit(r, nc)) beginEdit(r, nc);
                                  else scrollRef.current?.focus();
                                }
                              }}
                              className={`h-full w-full bg-bg px-2 outline-none ring-2 ring-accent ring-inset ${c.numeric ? "text-right font-mono" : ""}`}
                            />
                          </div>
                        );
                      }
                      return (
                        <div
                          key={ci}
                          role="gridcell"
                          aria-selected={selected}
                          data-changed={changed && !isNewRow ? "" : undefined}
                          className={`flex items-center overflow-hidden border-r border-line/60 px-2 whitespace-nowrap ${c.numeric ? "justify-end font-mono" : ""} ${
                            selected ? "ring-1 ring-accent ring-inset" : ""
                          } ${changed && !isNewRow ? "bg-amber-400/30" : ""}`}
                          onMouseDown={() => {
                            setSel({ r, c: ci });
                            scrollRef.current?.focus();
                          }}
                          onDoubleClick={() => (canEdit(r, ci) ? beginEdit(r, ci) : setDetail({ r, c: ci }))}
                          title={cellText(v)}
                        >
                          {isNewRow && !changed ? (
                            <span className="text-muted/60 italic">默认值</span>
                          ) : v === null ? (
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
                    {insertTable && <MenuItem onSelect={() => copyText(rowsToInsert(insertTable, columns, rows, dialect, noBackslash))}>复制全部为 INSERT</MenuItem>}
                    <ContextMenu.Separator className="my-1 h-px bg-line" />
                    <MenuItem onSelect={() => setDetail({ r, c: sel?.r === r ? sel.c : 0 })}>{canEdit(r, sel?.r === r ? sel.c : 0) ? "查看 / 编辑完整值…" : "查看完整值…"}</MenuItem>
                    {filterItems(r)}
                    {edit && (edit.canModify || edit.rowState(r) === "new") && (
                      <>
                        <ContextMenu.Separator className="my-1 h-px bg-line" />
                        {sel?.r === r && canEdit(r, sel.c) && (
                          <>
                            <MenuItem onSelect={() => beginEdit(r, sel.c)}>
                              <Pencil size={12} /> 修改单元格
                            </MenuItem>
                            <MenuItem onSelect={() => edit.onChange(r, sel.c, null)}>设为 NULL</MenuItem>
                            <MenuItem onSelect={() => edit.onChange(r, sel.c, "")}>设为空字符串</MenuItem>
                          </>
                        )}
                        {edit.rowState(r) === "deleted" ? (
                          <MenuItem onSelect={() => edit.onToggleDelete(r)}>
                            <Undo2 size={12} /> 恢复这一行
                          </MenuItem>
                        ) : (
                          <MenuItem danger onSelect={() => edit.onToggleDelete(r)}>
                            <Trash2 size={12} /> {edit.rowState(r) === "new" ? "去掉这一行" : "删除这一行"}
                          </MenuItem>
                        )}
                      </>
                    )}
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
          onOpenChange={(o) => !o && closeDetail()}
          title={`${columns[detail.c]?.name ?? ""}  ·  第 ${rowOffset + detail.r + 1} 行`}
          width={640}
          footer={
            <>
              <Button onClick={() => copyText(detailDraft ?? detailText)}>
                <Copy size={13} /> 复制
              </Button>
              {detailEditable && detailPretty !== null && (
                <Button onClick={() => setDraft({ r: detail.r, c: detail.c, text: detailPretty })}>格式化 JSON</Button>
              )}
              {detailEditable && (
                <Button
                  disabled={detailDraft === null}
                  onClick={() => {
                    if (detailDraft !== null) edit?.onChange(detail.r, detail.c, detailDraft);
                    closeDetail();
                  }}
                >
                  应用修改
                </Button>
              )}
              <Button variant="primary" onClick={closeDetail}>
                关闭
              </Button>
            </>
          }
        >
          <div className="mb-1 text-[11px] text-muted">
            {columns[detail.c]?.typeName}
            {detailEditable && " · 可以直接在下面修改，点「应用修改」后和其他改动一起提交"}
          </div>
          {detailEditable ? (
            <textarea
              aria-label="完整值"
              spellCheck={false}
              className="selectable h-[50vh] w-full resize-none rounded border border-line bg-panel p-2 font-mono text-[12px] outline-none focus:border-accent"
              value={detailDraft ?? (detailValue === null ? "" : cellText(detailValue))}
              onChange={(e) => setDraft({ r: detail.r, c: detail.c, text: e.target.value })}
            />
          ) : (
            <pre className="selectable max-h-[60vh] overflow-auto rounded border border-line bg-panel p-2 font-mono text-[12px] whitespace-pre-wrap break-all">{detailText}</pre>
          )}
        </Modal>
      )}
    </div>
  );
}
