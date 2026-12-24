// 对象列表页：一个库（schema）下所有表和视图的清单——名称、行数、大小、引擎、注释。可筛选、可按列排序。
import * as ContextMenu from "@radix-ui/react-context-menu";
import { ArrowDown, ArrowUp, Eraser, Eye, FileCode2, FileDown, FileUp, PencilRuler, PenLine, Plus, RefreshCw, Search, Table2, Trash2 } from "lucide-react";
import { useMemo, useRef, useState } from "react";

import { Button, Empty, ErrorState, Loading } from "../../components/ui";
import type { DbTable } from "../../lib/ipc";
import type { TableOpKind } from "./Manage";

const menuCls = "min-w-[180px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg";
const itemCls = "flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white";

function fmtBytes(n: number | null): string {
  if (n == null) return "";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

type SortKey = "name" | "kind" | "rows" | "sizeBytes" | "engine" | "comment";
const COLUMNS: { key: SortKey; label: string; numeric?: boolean }[] = [
  { key: "name", label: "名称" },
  { key: "kind", label: "类型" },
  { key: "rows", label: "行数（估计）", numeric: true },
  { key: "sizeBytes", label: "大小", numeric: true },
  { key: "engine", label: "引擎" },
  { key: "comment", label: "注释" },
];

export function ObjectList({
  schema,
  tables,
  readOnly,
  onOpen,
  onDesign,
  onCreate,
  onRefresh,
  onDump,
  onRunFile,
  onTableOp,
  error,
}: {
  schema: string;
  tables: DbTable[] | "loading" | undefined;
  /** 表列表读不出来的原因 */
  error?: string;
  readOnly: boolean;
  onOpen: (table: DbTable, view: "data" | "structure") => void;
  onDesign: (table: DbTable) => void;
  onCreate: () => void;
  onRefresh: () => void;
  /** 转储 SQL 文件：给了表名就是只转储那一张，否则是整个库 */
  onDump: (only?: string) => void;
  onRunFile: () => void;
  onTableOp: (table: DbTable, op: TableOpKind) => void;
}) {
  const [q, setQ] = useState("");
  const [sort, setSort] = useState<{ key: SortKey; desc: boolean }>({ key: "name", desc: false });
  const list = Array.isArray(tables) ? tables : null;
  // 键盘走到的那一行（没有用「当前打开的表」——那个是另一件事）
  const [cursor, setCursor] = useState<string | null>(null);
  const boxRef = useRef<HTMLDivElement>(null);

  const shown = useMemo(() => {
    if (!list) return [];
    const needle = q.trim().toLowerCase();
    const rows = needle ? list.filter((t) => t.name.toLowerCase().includes(needle) || (t.comment ?? "").toLowerCase().includes(needle)) : [...list];
    const dir = sort.desc ? -1 : 1;
    rows.sort((a, b) => {
      const [x, y] = [a[sort.key], b[sort.key]];
      // 没有值的永远排在最后，不管升序降序
      if (x == null && y == null) return a.name.localeCompare(b.name);
      if (x == null) return 1;
      if (y == null) return -1;
      const c = typeof x === "number" && typeof y === "number" ? x - y : String(x).localeCompare(String(y), undefined, { numeric: true });
      return c === 0 ? a.name.localeCompare(b.name) : c * dir;
    });
    return rows;
  }, [list, q, sort]);

  const curIdx = cursor ? shown.findIndex((t) => t.name === cursor) : -1;
  const moveTo = (i: number) => {
    const row = shown[Math.max(0, Math.min(shown.length - 1, i))];
    if (!row) return;
    setCursor(row.name);
    requestAnimationFrame(() => {
      boxRef.current?.querySelector(`[data-object="${CSS.escape(row.name)}"]`)?.scrollIntoView({ block: "nearest" });
    });
  };
  // 列表里的键盘操作：↑ ↓ 走行、Home / End 到头尾、PageUp / PageDown 翻一屏、回车打开数据、F5 / ⌘R 刷新、Esc 取消选中
  const onListKey = (e: React.KeyboardEvent) => {
    if (!list || shown.length === 0) return;
    const mod = e.metaKey || e.ctrlKey;
    const at = curIdx < 0 ? 0 : curIdx;
    if (e.key === "ArrowDown") moveTo(curIdx < 0 ? 0 : at + 1);
    else if (e.key === "ArrowUp") moveTo(curIdx < 0 ? shown.length - 1 : at - 1);
    else if (e.key === "PageDown") moveTo(at + 10);
    else if (e.key === "PageUp") moveTo(at - 10);
    else if (e.key === "Home") moveTo(0);
    else if (e.key === "End") moveTo(shown.length - 1);
    else if (e.key === "Enter") {
      if (curIdx >= 0) onOpen(shown[curIdx], "data");
      else return;
    } else if (e.key === "F5" || (mod && e.key.toLowerCase() === "r")) onRefresh();
    else if (e.key === "Escape") setCursor(null);
    else return;
    e.preventDefault();
  };

  const nTables = list?.filter((t) => t.kind === "table").length ?? 0;
  const nViews = (list?.length ?? 0) - nTables;
  const totalBytes = list?.reduce((a, t) => a + (t.sizeBytes ?? 0), 0) ?? 0;
  const summary = `${nTables} 张表${nViews ? `，${nViews} 个视图` : ""}${totalBytes ? `，共 ${fmtBytes(totalBytes)}` : ""}`;

  return (
    <div className="flex h-full min-h-0 flex-col text-[12px]" data-object-list>
      <div className="flex h-[30px] shrink-0 items-center gap-2 border-b border-line px-2">
        <span className="shrink-0 font-mono">{schema}</span>
        {list && (
          <span className="min-w-0 truncate text-[11px] text-muted" data-object-summary title={summary}>
            {summary}
          </span>
        )}
        <span className="flex-1" />
        <div className="relative w-44 min-w-[110px] shrink-[100]">
          <Search size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
          <input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown" && shown.length > 0) {
                e.preventDefault();
                boxRef.current?.focus();
                moveTo(curIdx < 0 ? 0 : curIdx);
              }
            }}
            placeholder="按名称或注释筛选"
            spellCheck={false}
            className="h-6 w-full rounded border border-line bg-bg pr-2 pl-7 text-[12px] outline-none focus:border-accent"
          />
        </div>
        <Button onClick={() => onDump()}>
          <FileDown size={12} /> 转储 SQL 文件
        </Button>
        {!readOnly && (
          <Button onClick={onRunFile}>
            <FileUp size={12} /> 运行 SQL 文件
          </Button>
        )}
        {!readOnly && (
          <Button onClick={onCreate}>
            <Plus size={12} /> 新建表
          </Button>
        )}
        <button className="rounded p-1 text-muted hover:bg-hover" title="刷新对象列表" aria-label="刷新对象列表" onClick={onRefresh}>
          <RefreshCw size={13} className={tables === "loading" ? "animate-spin" : ""} />
        </button>
      </div>
      <div ref={boxRef} tabIndex={0} onKeyDown={onListKey} data-own-keys aria-label="对象列表" className="min-h-0 flex-1 overflow-auto">
        {!list ? (
          error && tables !== "loading" ? (
            <ErrorState data-objects-error message={`这个库的表读不出来：${error}`} onRetry={onRefresh} />
          ) : (
            <Loading className="p-3" />
          )
        ) : (
          <table className="w-full border-collapse">
            <thead className="sticky top-0 z-10 bg-panel text-left text-[11px] text-muted select-none">
              <tr>
                {COLUMNS.map((c) => (
                  <th
                    key={c.key}
                    className={`cursor-pointer border-b border-line px-2 py-1 font-medium hover:bg-hover ${c.numeric ? "text-right" : ""}`}
                    aria-sort={sort.key === c.key ? (sort.desc ? "descending" : "ascending") : "none"}
                    onClick={() => setSort((s) => (s.key === c.key ? { key: c.key, desc: !s.desc } : { key: c.key, desc: !!c.numeric }))}
                  >
                    <span className={`inline-flex items-center gap-1 ${c.numeric ? "flex-row-reverse" : ""}`}>
                      {c.label}
                      {sort.key === c.key && (sort.desc ? <ArrowDown size={11} /> : <ArrowUp size={11} />)}
                    </span>
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {shown.map((t) => (
                <ContextMenu.Root key={t.name}>
                  <ContextMenu.Trigger asChild>
                    <tr
                      className={`cursor-default border-b border-line/60 hover:bg-hover ${cursor === t.name ? "bg-selected hover:bg-selected" : ""}`}
                      data-object={t.name}
                      data-object-cursor={cursor === t.name || undefined}
                      aria-selected={cursor === t.name}
                      onClick={() => {
                        setCursor(t.name);
                        boxRef.current?.focus({ preventScroll: true });
                      }}
                      onDoubleClick={() => onOpen(t, "data")}
                    >
                      <td className="px-2 py-1">
                        <span className="flex items-center gap-1.5">
                          {t.kind === "view" ? <Eye size={13} className="shrink-0 text-muted" /> : <Table2 size={13} className="shrink-0 text-muted" />}
                          <span className="selectable font-mono">{t.name}</span>
                        </span>
                      </td>
                      <td className="px-2 py-1 text-muted">{t.kind === "view" ? "视图" : "表"}</td>
                      <td className="px-2 py-1 text-right font-mono">{t.rows == null ? "" : t.rows.toLocaleString()}</td>
                      <td className="px-2 py-1 text-right font-mono">{fmtBytes(t.sizeBytes)}</td>
                      <td className="px-2 py-1 text-muted">{t.engine ?? ""}</td>
                      <td className="selectable max-w-[360px] truncate px-2 py-1" title={t.comment ?? ""}>
                        {t.comment ?? ""}
                      </td>
                    </tr>
                  </ContextMenu.Trigger>
                  <ContextMenu.Portal>
                    <ContextMenu.Content className={menuCls}>
                      <ContextMenu.Item className={itemCls} onSelect={() => onOpen(t, "data")}>
                        <Table2 size={12} /> 打开数据
                      </ContextMenu.Item>
                      <ContextMenu.Item className={itemCls} onSelect={() => onOpen(t, "structure")}>
                        <FileCode2 size={12} /> 查看结构
                      </ContextMenu.Item>
                      {t.kind === "table" && !readOnly && (
                        <ContextMenu.Item className={itemCls} onSelect={() => onDesign(t)}>
                          <PencilRuler size={12} /> 设计表…
                        </ContextMenu.Item>
                      )}
                      <ContextMenu.Separator className="my-1 h-px bg-line" />
                      <ContextMenu.Item className={itemCls} onSelect={() => onDump(t.name)}>
                        <FileDown size={12} /> 转储 SQL 文件…
                      </ContextMenu.Item>
                      {!readOnly && (
                        <>
                          <ContextMenu.Separator className="my-1 h-px bg-line" />
                          <ContextMenu.Item className={itemCls} onSelect={() => onTableOp(t, "rename")}>
                            <PenLine size={12} /> 重命名…
                          </ContextMenu.Item>
                          {t.kind === "table" && (
                            <ContextMenu.Item className={`${itemCls} text-danger`} onSelect={() => onTableOp(t, "truncate")}>
                              <Eraser size={12} /> 清空表…
                            </ContextMenu.Item>
                          )}
                          <ContextMenu.Item className={`${itemCls} text-danger`} onSelect={() => onTableOp(t, "drop")}>
                            <Trash2 size={12} /> 删除{t.kind === "view" ? "视图" : "表"}…
                          </ContextMenu.Item>
                        </>
                      )}
                    </ContextMenu.Content>
                  </ContextMenu.Portal>
                </ContextMenu.Root>
              ))}
            </tbody>
          </table>
        )}
        {list && shown.length === 0 && <Empty className="py-6" title={list.length === 0 ? "这个库里还没有表" : "没有符合条件的表"} />}
      </div>
    </div>
  );
}
