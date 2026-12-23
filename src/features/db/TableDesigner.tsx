// 表设计器：改已有的表（加列 / 删列 / 改名 / 改类型 / 可空 / 默认值 / 注释 / 索引），或新建表。
// 这里只收集「改了什么」，SQL 由后端按各库的语法生成；执行前一定先看到 SQL。
import { ArrowLeft, Copy, KeyRound, Plus, ShieldAlert, Trash2, Undo2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, Modal } from "../../components/ui";
import { dbApi, errorMessage, type ConnectionKind, type DbColumnDef, type DbColumnInfo, type DbDesignOp, type DbIndex, type DbTableDef } from "../../lib/ipc";
import { copyText } from "./DataGrid";

interface Caps {
  /** 已有的列能不能改类型 / 可空 / 默认值 */
  alter: boolean;
  nullable: boolean;
  comment: boolean;
  indexes: boolean;
  autoIncrement: boolean;
  /** 结构修改能不能放进事务（失败全部回滚） */
  transactional: boolean;
  types: string[];
  note?: string;
}

function capsOf(kind: ConnectionKind): Caps {
  switch (kind) {
    case "postgres":
    case "kingbase":
      return { alter: true, nullable: true, comment: true, indexes: true, autoIncrement: false, transactional: true, types: ["integer", "bigint", "bigserial", "serial", "numeric(10,2)", "varchar(255)", "text", "boolean", "date", "timestamp", "timestamptz", "jsonb", "uuid", "bytea"], note: "自增请把类型写成 serial / bigserial。" };
    case "sqlite":
      return { alter: false, nullable: true, comment: false, indexes: true, autoIncrement: true, transactional: true, types: ["INTEGER", "TEXT", "REAL", "NUMERIC", "BLOB"], note: "SQLite 不能修改已有列的类型、可空和默认值（只能加列、删列、改列名）。" };
    case "click_house":
      return { alter: true, nullable: false, comment: true, indexes: false, autoIncrement: false, transactional: false, types: ["UInt64", "Int64", "UInt32", "Int32", "Float64", "Decimal(18, 2)", "String", "Nullable(String)", "LowCardinality(String)", "Date", "DateTime", "DateTime64(3)", "Bool", "Array(String)"], note: "可空写在类型里（Nullable(…)）；新建表用 MergeTree 引擎，主键列作为排序键。索引请用 SQL 管理。" };
    case "sql_server":
      return { alter: true, nullable: true, comment: false, indexes: true, autoIncrement: true, transactional: true, types: ["int", "bigint", "decimal(18,2)", "nvarchar(255)", "nvarchar(max)", "varchar(255)", "bit", "date", "datetime2", "uniqueidentifier", "varbinary(max)"], note: "SQL Server 的表设计还没有在真实服务器上验证过，执行前请仔细核对 SQL。" };
    default:
      return { alter: true, nullable: true, comment: true, indexes: true, autoIncrement: true, transactional: false, types: ["int", "bigint", "int unsigned", "bigint unsigned", "tinyint(1)", "decimal(10,2)", "varchar(255)", "char(32)", "text", "longtext", "date", "datetime", "timestamp", "json", "blob"] };
  }
}

interface ColRow {
  key: string;
  /** 已有的列；新增的列没有 */
  orig?: DbColumnInfo;
  name: string;
  typeName: string;
  nullable: boolean;
  /** 新的默认值表达式（留空 = 不改 / 没有） */
  defaultInput: string;
  dropDefault: boolean;
  comment: string;
  deleted: boolean;
  primary: boolean;
  autoIncrement: boolean;
}

interface IdxRow {
  key: string;
  orig?: DbIndex;
  name: string;
  columns: string;
  unique: boolean;
  deleted: boolean;
}

let seq = 0;
const rowKey = () => `r${++seq}`;
const newCol = (): ColRow => ({ key: rowKey(), name: "", typeName: "", nullable: true, defaultInput: "", dropDefault: false, comment: "", deleted: false, primary: false, autoIncrement: false });
const isPrimaryIndex = (i: DbIndex) => i.kind.toLowerCase() === "primary" || i.name === "PRIMARY";
const splitCols = (s: string) =>
  s
    .split(",")
    .map((x) => x.trim())
    .filter(Boolean);

const inputCls = "h-6 w-full rounded border border-line bg-bg px-1.5 font-mono text-[12px] outline-none focus:border-accent disabled:bg-panel disabled:text-muted";

export function TableDesigner({
  connId,
  kind,
  schema,
  table,
  protectedConn,
  onClose,
  onDone,
  onChanged,
}: {
  connId: string;
  kind: ConnectionKind;
  schema: string;
  /** 为空 = 新建表 */
  table: string | null;
  protectedConn: boolean;
  onClose: () => void;
  onDone: (table: string) => void;
  /** 执行没全做成，但表的结构已经变了（有的库改表结构不能回滚）：外面的表数据页、对象树要跟着刷新 */
  onChanged?: () => void;
}) {
  const caps = capsOf(kind);
  const creating = table === null;
  const [tableName, setTableName] = useState("");
  const [tableComment, setTableComment] = useState("");
  const [cols, setCols] = useState<ColRow[] | null>(() => (creating ? [{ ...newCol(), name: "id", typeName: caps.types[0] ?? "", nullable: false, primary: true }] : null));
  const [idx, setIdx] = useState<IdxRow[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // drift：执行失败之后发现表的结构已经和打开设计器时不一样了（前面的语句有的已经生效）
  const [review, setReview] = useState<{ statements: string[]; busy?: boolean; error?: string; drift?: boolean } | null>(null);
  /** 打开设计器时表的样子（列 + 索引），失败之后拿它比一比结构变了没有 */
  const baseline = useRef<string | null>(null);
  const [previewing, setPreviewing] = useState(false);

  useEffect(() => {
    if (table === null) return;
    let alive = true;
    Promise.all([dbApi.columns(connId, schema, table), dbApi.indexes(connId, schema, table)])
      .then(([c, i]) => {
        if (!alive) return;
        baseline.current = JSON.stringify([c, i]);
        setCols(c.map((o) => ({ ...newCol(), orig: o, name: o.name, typeName: o.typeName, nullable: o.nullable, comment: o.comment ?? "", primary: o.key === "PRI" || o.key === "PK" })));
        setIdx(i.map((o) => ({ key: rowKey(), orig: o, name: o.name, columns: o.columns.join(", "), unique: o.unique, deleted: false })));
      })
      .catch((e) => alive && setLoadError(errorMessage(e)));
    return () => {
      alive = false;
    };
  }, [connId, schema, table]);

  const setCol = (key: string, patch: Partial<ColRow>) => {
    setCols((cs) => cs && cs.map((c) => (c.key === key ? { ...c, ...patch } : c)));
    setError(null);
  };
  const setIx = (key: string, patch: Partial<IdxRow>) => {
    setIdx((is) => is.map((i) => (i.key === key ? { ...i, ...patch } : i)));
    setError(null);
  };

  /** 把界面上的改动整理成后端要的操作列表；有问题时返回给用户看的说明 */
  const buildOps = (): DbDesignOp[] | string => {
    if (!cols) return "还在读取表结构";
    const live = cols.filter((c) => !c.deleted);
    for (const c of live) {
      if (!c.name.trim()) return "有一列还没有填名称";
      if (!c.typeName.trim()) return `列「${c.name}」还没有填类型`;
    }
    const names = live.map((c) => c.name.trim());
    const dup = names.find((n, i) => names.indexOf(n) !== i);
    if (dup) return `列名「${dup}」重复了`;
    if (live.length === 0) return "表至少要保留一列";
    for (const i of idx.filter((x) => !x.orig && !x.deleted)) {
      if (!i.name.trim()) return "有一个索引还没有填名称";
      const cs = splitCols(i.columns);
      if (cs.length === 0) return `索引「${i.name}」还没有填字段`;
      const missing = cs.find((c) => !names.includes(c));
      if (missing) return `索引「${i.name}」用到了不存在的列「${missing}」`;
    }
    const ops: DbDesignOp[] = [];
    // 顺序：先删索引和列，再改名、改属性，最后加列、加索引
    for (const i of idx) if (i.orig && i.deleted) ops.push({ op: "dropIndex", name: i.orig.name });
    for (const c of cols) if (c.orig && c.deleted) ops.push({ op: "dropColumn", name: c.orig.name });
    for (const c of live) if (c.orig && c.name.trim() !== c.orig.name) ops.push({ op: "renameColumn", name: c.orig.name, to: c.name.trim() });
    for (const c of live) {
      if (!c.orig) continue;
      const op: Extract<DbDesignOp, { op: "alterColumn" }> = { op: "alterColumn", name: c.name.trim() };
      if (c.typeName.trim() !== c.orig.typeName) op.typeName = c.typeName.trim();
      if (caps.nullable && c.nullable !== c.orig.nullable) op.nullable = c.nullable;
      if (c.dropDefault) op.default = { kind: "drop" };
      else if (c.defaultInput.trim()) op.default = { kind: "set", value: c.defaultInput.trim() };
      if (caps.comment && c.comment.trim() !== (c.orig.comment ?? "")) op.comment = c.comment.trim();
      if (Object.keys(op).length > 2) ops.push(op);
    }
    for (const c of live) if (!c.orig) ops.push({ op: "addColumn", column: toDef(c) });
    for (const i of idx) if (!i.orig && !i.deleted) ops.push({ op: "addIndex", name: i.name.trim(), columns: splitCols(i.columns), unique: i.unique });
    return ops;
  };

  const toDef = (c: ColRow): DbColumnDef => ({
    name: c.name.trim(),
    typeName: c.typeName.trim(),
    nullable: c.nullable,
    default: c.defaultInput.trim() || null,
    comment: caps.comment ? c.comment.trim() || null : null,
    primary: c.primary,
    autoIncrement: c.autoIncrement,
  });

  const buildDef = (): DbTableDef | string => {
    if (!tableName.trim()) return "请填写表名";
    const ops = buildOps();
    if (typeof ops === "string") return ops;
    return {
      name: tableName.trim(),
      comment: tableComment.trim() || null,
      columns: (cols ?? []).filter((c) => !c.deleted).map(toDef),
      indexes: idx.filter((i) => !i.deleted).map((i) => ({ name: i.name.trim(), columns: splitCols(i.columns), unique: i.unique })),
    };
  };

  const preview = async () => {
    setError(null);
    const req = creating ? buildDef() : buildOps();
    if (typeof req === "string") return setError(req);
    if (Array.isArray(req) && req.length === 0) return setError("还没有任何修改");
    setPreviewing(true);
    try {
      const statements = creating ? await dbApi.createTablePreview(connId, schema, req as DbTableDef) : await dbApi.designPreview(connId, schema, table, req as DbDesignOp[]);
      setReview({ statements });
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setPreviewing(false);
    }
  };

  const apply = async () => {
    const req = creating ? buildDef() : buildOps();
    if (typeof req === "string" || !review) return;
    setReview({ ...review, busy: true, error: undefined });
    try {
      // 用户已经在这里看过 SQL 并点了执行，生产连接不再弹第二次
      if (creating) await dbApi.createTableApply(connId, schema, req as DbTableDef, true);
      else await dbApi.designApply(connId, schema, table, req as DbDesignOp[], true);
      onDone(creating ? (req as DbTableDef).name : table);
    } catch (e) {
      const message = errorMessage(e);
      // MySQL、ClickHouse 改表结构不能回滚：失败之前的那几条已经生效了。看一眼表现在的样子——
      // 变了的话，手里这份修改清单是照原来的结构算的，再执行会把做过的再做一遍（报一堆「列已存在」）
      let drift = false;
      if (table !== null) {
        try {
          const now = JSON.stringify(await Promise.all([dbApi.columns(connId, schema, table), dbApi.indexes(connId, schema, table)]));
          drift = baseline.current !== null && now !== baseline.current;
        } catch {
          // 读不出来：当成没变
        }
      }
      if (drift) onChanged?.();
      setReview((r) => (r ? { ...r, busy: false, error: message, drift } : r));
    }
  };

  /** 照表现在的样子重新开始（没做成的那部分要重新改一遍） */
  const reload = async () => {
    if (table === null) return;
    setReview(null);
    setCols(null);
    setLoadError(null);
    try {
      const [c, i] = await Promise.all([dbApi.columns(connId, schema, table), dbApi.indexes(connId, schema, table)]);
      baseline.current = JSON.stringify([c, i]);
      setCols(c.map((o) => ({ ...newCol(), orig: o, name: o.name, typeName: o.typeName, nullable: o.nullable, comment: o.comment ?? "", primary: o.key === "PRI" || o.key === "PK" })));
      setIdx(i.map((o) => ({ key: rowKey(), orig: o, name: o.name, columns: o.columns.join(", "), unique: o.unique, deleted: false })));
    } catch (e) {
      setLoadError(errorMessage(e));
    }
  };

  const title = creating ? `新建表 · ${schema}` : `设计表 · ${schema}.${table}`;
  const typeListId = `types-${kind}`;

  if (review) {
    return (
      <Modal
        open
        // 预览页上按 Esc / 点叉 = 回到上一步（原来是把整个设计器关掉，填的列全没了）
        onOpenChange={(o) => !o && !review.busy && setReview(null)}
        title={title}
        width={760}
        footer={
          <>
            {review.busy ? (
              // 执行中：大表上改结构可能要很久，不想等了可以请数据库停下这条语句
              <Button key="stop" onClick={() => void dbApi.cancel(connId).catch(() => {})} title="请数据库中断正在执行的这条语句">
                停止
              </Button>
            ) : review.drift ? (
              <Button key="reload" variant="primary" onClick={() => void reload()}>
                重新读取表结构
              </Button>
            ) : (
              <Button key="back" onClick={() => setReview(null)}>
                <ArrowLeft size={13} /> 返回修改
              </Button>
            )}
            <Button onClick={() => copyText(review.statements.join(";\n") + ";")}>
              <Copy size={13} /> 复制 SQL
            </Button>
            {/* 带 key：和上一步的「预览 SQL…」不是同一个按钮。不带的话 React 原地复用，键盘焦点留在上面，多按一下回车就执行了 */}
            <Button key="apply" variant={protectedConn ? "danger" : "primary"} disabled={review.busy || review.drift} onClick={() => void apply()}>
              {review.busy ? "执行中…" : `执行 ${review.statements.length} 条语句`}
            </Button>
          </>
        }
      >
        <div className="text-[12px] leading-relaxed" data-design-review>
          {protectedConn && (
            <div className="mb-2 flex items-center gap-1 rounded bg-danger/15 px-2 py-1 text-danger">
              <ShieldAlert size={13} /> 这是生产环境的连接，请逐条核对下面的语句。
            </div>
          )}
          <div className="mb-1 text-muted">
            {caps.transactional ? "下面的语句会在一个事务里执行：任何一条失败，全部回滚。" : "这个库的结构修改不能回滚：语句逐条执行，中途失败时前面的已经生效。"}
            {!creating && " 改类型、删列可能丢数据，大表上还可能锁表较久。"}
          </div>
          <pre className="selectable max-h-[52vh] overflow-auto rounded border border-line bg-panel p-2 font-mono text-[12px] whitespace-pre-wrap break-all">{review.statements.map((s) => s + ";").join("\n")}</pre>
          {review.error && (
            <div className="selectable mt-2 rounded bg-red-500/10 px-2 py-1 font-mono whitespace-pre-wrap text-danger" data-design-error>
              {review.error}
            </div>
          )}
          {review.drift && (
            <div className="mt-2 rounded bg-amber-400/20 px-2 py-1 text-amber-900" data-design-drift>
              表的结构已经和打开设计器的时候不一样了：上面的语句有的已经生效。这份修改清单是照原来的结构算的，不能再执行了。点「重新读取表结构」，照现在的样子把没做成的那部分重新改一遍。
            </div>
          )}
        </div>
      </Modal>
    );
  }

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={title}
      width={920}
      // 填过东西之后第一次 Esc 只提醒（原来按一下整个关掉，十几列白填）
      confirmDiscard
      footer={
        <>
          {error && <span className="mr-auto self-center text-[12px] text-danger">{error}</span>}
          <Button onClick={onClose}>取消</Button>
          <Button key="preview" variant="primary" disabled={!cols || previewing} onClick={() => void preview()}>
            预览 SQL…
          </Button>
        </>
      }
    >
      <div className="text-[12px]" data-designer>
        {loadError && <div className="rounded bg-red-500/10 px-2 py-1 text-danger">{loadError}</div>}
        {!cols && !loadError && <div className="text-muted">读取表结构…</div>}
        {cols && (
          <>
            {creating && (
              <div className="mb-3 grid grid-cols-[auto_1fr_auto_1fr] items-center gap-2">
                <span className="text-muted">表名</span>
                <input aria-label="表名" className={inputCls} value={tableName} onChange={(e) => setTableName(e.target.value)} spellCheck={false} autoFocus />
                {(kind === "mysql" || kind === "postgres" || kind === "kingbase" || kind === "click_house") && (
                  <>
                    <span className="text-muted">注释</span>
                    <input aria-label="表注释" className={inputCls.replace("font-mono ", "")} value={tableComment} onChange={(e) => setTableComment(e.target.value)} />
                  </>
                )}
              </div>
            )}
            {caps.note && <div className="mb-2 rounded bg-amber-400/15 px-2 py-1 text-amber-800">{caps.note}</div>}

            <datalist id={typeListId}>
              {caps.types.map((t) => (
                <option key={t} value={t} />
              ))}
            </datalist>
            <div className="mb-1 flex items-center text-[11px] font-medium text-muted">
              字段
              <span className="flex-1" />
              <button className="flex items-center gap-1 rounded px-2 py-0.5 hover:bg-hover" onClick={() => setCols((cs) => [...(cs ?? []), newCol()])}>
                <Plus size={12} /> 加一列
              </button>
            </div>
            <div className="overflow-x-auto rounded border border-line">
              <table className="w-full" data-design-columns>
                <thead className="bg-panel text-left text-[11px] text-muted">
                  <tr>
                    <th className="w-7 px-1 py-1 font-normal" />
                    <th className="px-1 py-1 font-normal">名称</th>
                    <th className="px-1 py-1 font-normal">类型</th>
                    {caps.nullable && <th className="w-10 px-1 py-1 text-center font-normal">可空</th>}
                    {creating && <th className="w-10 px-1 py-1 text-center font-normal">主键</th>}
                    {creating && caps.autoIncrement && <th className="w-10 px-1 py-1 text-center font-normal">自增</th>}
                    <th className="px-1 py-1 font-normal">默认值</th>
                    {caps.comment && <th className="px-1 py-1 font-normal">注释</th>}
                    <th className="w-8 px-1 py-1 font-normal" />
                  </tr>
                </thead>
                <tbody>
                  {cols.map((c) => {
                    const lockAttr = !!c.orig && !caps.alter;
                    return (
                      <tr key={c.key} className={`border-t border-line ${c.deleted ? "bg-red-500/10 line-through opacity-70" : !c.orig ? "bg-green-500/10" : ""}`} data-col-state={c.deleted ? "deleted" : c.orig ? "existing" : "new"}>
                        <td className="px-1 text-center">{c.primary && !creating ? <KeyRound size={11} className="inline text-amber-500" /> : null}</td>
                        <td className="px-1 py-0.5">
                          <input aria-label="列名" className={inputCls} value={c.name} disabled={c.deleted} spellCheck={false} onChange={(e) => setCol(c.key, { name: e.target.value })} />
                        </td>
                        <td className="px-1 py-0.5">
                          <input aria-label="类型" className={inputCls} list={typeListId} value={c.typeName} disabled={c.deleted || lockAttr} spellCheck={false} onChange={(e) => setCol(c.key, { typeName: e.target.value })} />
                        </td>
                        {caps.nullable && (
                          <td className="px-1 text-center">
                            <input type="checkbox" aria-label="可空" checked={c.nullable} disabled={c.deleted || lockAttr || (creating && c.primary)} onChange={(e) => setCol(c.key, { nullable: e.target.checked })} />
                          </td>
                        )}
                        {creating && (
                          <td className="px-1 text-center">
                            <input type="checkbox" aria-label="主键" checked={c.primary} onChange={(e) => setCol(c.key, { primary: e.target.checked, nullable: e.target.checked ? false : c.nullable, autoIncrement: e.target.checked ? c.autoIncrement : false })} />
                          </td>
                        )}
                        {creating && caps.autoIncrement && (
                          <td className="px-1 text-center">
                            <input type="checkbox" aria-label="自增" checked={c.autoIncrement} disabled={!c.primary && kind !== "sql_server"} onChange={(e) => setCol(c.key, { autoIncrement: e.target.checked })} />
                          </td>
                        )}
                        <td className="px-1 py-0.5">
                          <span className="flex items-center gap-1">
                            <input
                              aria-label="默认值"
                              className={inputCls}
                              value={c.dropDefault ? "" : c.defaultInput}
                              disabled={c.deleted || lockAttr || c.dropDefault}
                              spellCheck={false}
                              placeholder={c.dropDefault ? "（将去掉默认值）" : c.orig ? (c.orig.default === null ? "（无）" : `当前：${c.orig.default}`) : "如 0、'abc'、CURRENT_TIMESTAMP"}
                              onChange={(e) => setCol(c.key, { defaultInput: e.target.value })}
                            />
                            {c.orig && c.orig.default !== null && caps.alter && !c.deleted && (
                              <button
                                className={`shrink-0 rounded px-1 text-[10px] hover:bg-hover ${c.dropDefault ? "text-danger" : "text-muted"}`}
                                title={c.dropDefault ? "保留默认值" : "去掉默认值"}
                                onClick={() => setCol(c.key, { dropDefault: !c.dropDefault })}
                              >
                                {c.dropDefault ? "恢复" : "去掉"}
                              </button>
                            )}
                          </span>
                        </td>
                        {caps.comment && (
                          <td className="px-1 py-0.5">
                            <input aria-label="注释" className={inputCls.replace("font-mono ", "")} value={c.comment} disabled={c.deleted} onChange={(e) => setCol(c.key, { comment: e.target.value })} />
                          </td>
                        )}
                        <td className="px-1 text-center">
                          {c.deleted ? (
                            <button className="rounded p-0.5 text-muted hover:bg-hover" title="恢复这一列" onClick={() => setCol(c.key, { deleted: false })}>
                              <Undo2 size={12} />
                            </button>
                          ) : (
                            <button
                              className="rounded p-0.5 text-muted hover:bg-hover hover:text-danger"
                              title={c.orig ? "删除这一列（数据会一起删掉）" : "去掉这一列"}
                              onClick={() => (c.orig ? setCol(c.key, { deleted: true }) : setCols((cs) => cs && cs.filter((x) => x.key !== c.key)))}
                            >
                              <Trash2 size={12} />
                            </button>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <div className="mt-1 text-[11px] text-muted">默认值按 SQL 表达式原样写：数字直接写，文本要带引号（'abc'），函数直接写（CURRENT_TIMESTAMP）。</div>

            {caps.indexes && (
              <>
                <div className="mt-3 mb-1 flex items-center text-[11px] font-medium text-muted">
                  索引
                  <span className="flex-1" />
                  <button className="flex items-center gap-1 rounded px-2 py-0.5 hover:bg-hover" onClick={() => setIdx((is) => [...is, { key: rowKey(), name: "", columns: "", unique: false, deleted: false }])}>
                    <Plus size={12} /> 加索引
                  </button>
                </div>
                <div className="overflow-x-auto rounded border border-line">
                  <table className="w-full" data-design-indexes>
                    <thead className="bg-panel text-left text-[11px] text-muted">
                      <tr>
                        <th className="px-1 py-1 font-normal">名称</th>
                        <th className="px-1 py-1 font-normal">字段（逗号分隔）</th>
                        <th className="w-10 px-1 py-1 text-center font-normal">唯一</th>
                        <th className="w-8 px-1 py-1 font-normal" />
                      </tr>
                    </thead>
                    <tbody>
                      {idx.map((i) => {
                        const locked = !!i.orig;
                        const primary = !!i.orig && isPrimaryIndex(i.orig);
                        return (
                          <tr key={i.key} className={`border-t border-line ${i.deleted ? "bg-red-500/10 line-through opacity-70" : !i.orig ? "bg-green-500/10" : ""}`}>
                            <td className="px-1 py-0.5">
                              <input aria-label="索引名" className={inputCls} value={i.name} disabled={locked} spellCheck={false} onChange={(e) => setIx(i.key, { name: e.target.value })} />
                            </td>
                            <td className="px-1 py-0.5">
                              <input aria-label="索引字段" className={inputCls} value={i.columns} disabled={locked} spellCheck={false} placeholder="如 name, created_at" onChange={(e) => setIx(i.key, { columns: e.target.value })} />
                            </td>
                            <td className="px-1 text-center">
                              <input type="checkbox" aria-label="唯一" checked={i.unique} disabled={locked} onChange={(e) => setIx(i.key, { unique: e.target.checked })} />
                            </td>
                            <td className="px-1 text-center">
                              {primary ? null : i.deleted ? (
                                <button className="rounded p-0.5 text-muted hover:bg-hover" title="恢复这个索引" onClick={() => setIx(i.key, { deleted: false })}>
                                  <Undo2 size={12} />
                                </button>
                              ) : (
                                <button
                                  className="rounded p-0.5 text-muted hover:bg-hover hover:text-danger"
                                  title={i.orig ? "删除这个索引" : "去掉这个索引"}
                                  onClick={() => (i.orig ? setIx(i.key, { deleted: true }) : setIdx((is) => is.filter((x) => x.key !== i.key)))}
                                >
                                  <Trash2 size={12} />
                                </button>
                              )}
                            </td>
                          </tr>
                        );
                      })}
                      {idx.length === 0 && (
                        <tr>
                          <td colSpan={4} className="px-2 py-2 text-muted">
                            无
                          </td>
                        </tr>
                      )}
                    </tbody>
                  </table>
                </div>
                {!creating && <div className="mt-1 text-[11px] text-muted">已有的索引不能直接改：删掉再加一个新的。主键、外键和列的顺序这一版还不能在这里改。</div>}
              </>
            )}
          </>
        )}
      </div>
    </Modal>
  );
}
