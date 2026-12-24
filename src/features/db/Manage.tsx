// 库 / 模式和表的日常管理：新建数据库、删除数据库（要把名字再输一遍）、删除 / 清空 / 重命名表。
// SQL 都由后端生成：这里先把要执行的语句要过来给用户看，确认了才执行。
import { CircleAlert, ShieldAlert } from "lucide-react";
import { useEffect, useState } from "react";

import { Button, Field, FormError, Modal, Select, TextInput } from "../../components/ui";
import { dbApi, errorMessage, type ConnectionKind, type DbDatabaseOptions, type DbNamespaceKind, type DbTableOp } from "../../lib/ipc";

/** 对象树上那一层叫什么：MySQL / ClickHouse 是「数据库」，PostgreSQL / SQL Server 是「模式」 */
export function namespaceLabel(kind: ConnectionKind): string {
  return kind === "postgres" || kind === "kingbase" || kind === "sql_server" ? "模式" : "数据库";
}

const KIND_LABEL: Record<DbNamespaceKind, string> = { database: "数据库", schema: "模式" };

function SqlPreview({ sql }: { sql: string[] }) {
  return (
    <pre className="selectable mt-2 max-h-28 overflow-auto rounded border border-line bg-panel px-2 py-1.5 font-mono text-[11px] whitespace-pre-wrap" data-sql-preview>
      {sql.map((s) => `${s};`).join("\n")}
    </pre>
  );
}

function ProdBanner() {
  return (
    <div className="mb-2 flex items-center gap-1.5 rounded bg-danger/10 px-2 py-1.5 text-danger">
      <ShieldAlert size={13} className="shrink-0" /> 这是生产环境的连接，请确认没有选错
    </div>
  );
}

/** 「新建数据库 / 新建模式」 */
/**
 * 这几个对话框底栏左边的按钮。没在执行时是「取消」；执行中换成「停止」——请服务器中断正在执行的这条语句。
 * 原来执行中「取消」照样能点，可它只是把对话框关掉：表上有别人没结束的事务时，TRUNCATE / DROP 还在服务器上排队，
 * 前面的事务一结束表就被清空了，而界面上早就看不出还有这回事
 */
function LeftButton({ connId, busy, onClose }: { connId: string; busy: boolean; onClose: () => void }) {
  return busy ? (
    <Button onClick={() => void dbApi.cancel(connId).catch(() => {})} title="请数据库中断正在执行的这条语句">
      停止
    </Button>
  ) : (
    <Button onClick={onClose}>取消</Button>
  );
}

export function CreateDatabaseDialog({ connId, onClose, onDone }: { connId: string; onClose: () => void; onDone: (name: string, kind: DbNamespaceKind) => void }) {
  const [opts, setOpts] = useState<DbDatabaseOptions | null>(null);
  const [kind, setKind] = useState<DbNamespaceKind | null>(null);
  const [name, setName] = useState("");
  const [charset, setCharset] = useState("");
  const [collation, setCollation] = useState("");
  // 预览：带着它是按哪一份输入算出来的，输入变了就不显示旧的
  const [preview, setPreview] = useState<{ key: string; sql: string[] } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let gone = false;
    dbApi
      .databaseOptions(connId)
      .then((o) => {
        if (gone) return;
        setOpts(o);
        setKind(o.kinds[0] ?? null);
        // 有 utf8mb4 就默认用它（中文、表情都存得下），没有就跟服务器的默认
        if (o.charsets.some((c) => c.name === "utf8mb4")) setCharset("utf8mb4");
      })
      .catch((e) => !gone && setError(errorMessage(e)));
    return () => {
      gone = true;
    };
  }, [connId]);

  const withCharset = kind === "database" && (opts?.charsets.length ?? 0) > 0;
  const key = JSON.stringify([kind, name.trim(), withCharset ? charset : "", withCharset ? collation : ""]);
  useEffect(() => {
    if (!kind || !name.trim()) return;
    let gone = false;
    const t = setTimeout(() => {
      const [k, n, cs, co] = JSON.parse(key) as [DbNamespaceKind, string, string, string];
      dbApi
        .databaseCreatePreview(connId, { name: n, kind: k, charset: cs || null, collation: co || null })
        .then((sql) => !gone && setPreview({ key, sql }))
        .catch(() => !gone && setPreview(null));
    }, 150);
    return () => {
      gone = true;
      clearTimeout(t);
    };
  }, [connId, key, kind, name]);

  const label = kind ? KIND_LABEL[kind] : "数据库";
  const collations = opts?.collations.filter((c) => c.charset === charset) ?? [];
  const defaultCollation = opts?.charsets.find((c) => c.name === charset)?.defaultCollation;
  // 这个连接只连着一个数据库（PostgreSQL / SQL Server）：新建的数据库在左边看不到
  const elsewhere = kind === "database" && opts?.kinds[0] === "schema";

  const submit = async () => {
    // 和按钮灰不灰是同一个条件：回车提交表单时也要过一遍
    if (busy || !kind || !name.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await dbApi.databaseCreate(connId, { name: name.trim(), kind, charset: withCharset ? charset || null : null, collation: withCharset ? collation || null : null });
      onDone(name.trim(), kind);
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && !busy && onClose()}
      title={`新建${label}`}
      width={460}
      footer={
        <>
          <LeftButton connId={connId} busy={busy} onClose={onClose} />
          <Button variant="primary" type="submit" form="db-create-form" disabled={!kind || !name.trim()} loading={busy}>
            {busy ? "正在创建…" : "创建"}
          </Button>
        </>
      }
    >
      <form
        id="db-create-form"
        className="text-[12px]"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        {error && <FormError>{error}</FormError>}
        {opts && opts.kinds.length === 0 && <div className="py-2 text-muted">SQLite 一个文件就是一个数据库：要新的库，新建一个连接、填一个新的文件路径即可。</div>}
        {opts && opts.kinds.length > 1 && (
          <div className="mb-2.5 grid grid-cols-[96px_1fr] items-center gap-2">
            <span className="text-right text-muted">新建什么</span>
            <div role="radiogroup" aria-label="新建什么" className="flex gap-1">
              {opts.kinds.map((k) => (
                <button
                  key={k}
                  type="button"
                  role="radio"
                  aria-checked={kind === k}
                  className={`rounded border px-2.5 py-1 ${kind === k ? "border-accent bg-accent/10 text-accent" : "border-line text-muted hover:bg-hover"}`}
                  onClick={() => setKind(k)}
                >
                  {KIND_LABEL[k]}
                </button>
              ))}
            </div>
          </div>
        )}
        {kind && (
          <Field label={`${label}名称`}>
            <TextInput autoFocus value={name} onChange={(e) => setName(e.target.value)} maxLength={64} />
          </Field>
        )}
        {withCharset && (
          <>
            <Field label="字符集" hint={charset === "utf8mb4" ? "utf8mb4：中文、表情符号都存得下（推荐）" : undefined}>
              <Select
                value={charset}
                onChange={(v) => {
                  setCharset(v);
                  setCollation("");
                }}
                options={[{ value: "", label: `服务器默认${opts?.defaultCharset ? `（${opts.defaultCharset}）` : ""}` }, ...(opts?.charsets ?? []).map((c) => ({ value: c.name, label: c.description ? `${c.name} — ${c.description}` : c.name }))]}
              />
            </Field>
            <Field label="排序规则">
              <Select
                value={collation}
                onChange={setCollation}
                disabled={!charset}
                options={[{ value: "", label: charset ? `字符集的默认${defaultCollation ? `（${defaultCollation}）` : ""}` : `服务器默认${opts?.defaultCollation ? `（${opts.defaultCollation}）` : ""}` }, ...collations.map((c) => ({ value: c.name, label: c.name }))]}
              />
            </Field>
          </>
        )}
        {elsewhere && (
          <div className="mb-2 rounded bg-amber-400/15 px-2 py-1.5 text-amber-800" data-create-elsewhere>
            这个连接只连着一个数据库：新建的数据库不会出现在左边。要用它，另建一个连接，把「数据库」填成它的名字。
          </div>
        )}
        {preview?.key === key && name.trim() && <SqlPreview sql={preview.sql} />}
      </form>
    </Modal>
  );
}

/** 删除数据库 / 模式：要把名字原样再输一遍 */
export function DropDatabaseDialog({ connId, name, label, protectedConn, onClose, onDone }: { connId: string; name: string; label: string; protectedConn: boolean; onClose: () => void; onDone: () => void }) {
  const [sql, setSql] = useState<string[] | null>(null);
  const [refused, setRefused] = useState<string | null>(null);
  const [typed, setTyped] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let gone = false;
    dbApi
      .databaseDropPreview(connId, name)
      .then((s) => !gone && setSql(s))
      .catch((e) => !gone && setRefused(errorMessage(e)));
    return () => {
      gone = true;
    };
  }, [connId, name]);

  const submit = async () => {
    if (busy || !sql || typed !== name) return;
    setBusy(true);
    setError(null);
    try {
      await dbApi.databaseDrop(connId, name, typed);
      onDone();
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && !busy && onClose()}
      title={`删除${label}`}
      width={440}
      footer={
        <>
          <LeftButton connId={connId} busy={busy} onClose={onClose} />
          <Button variant="danger" type="submit" form="db-drop-form" disabled={busy || !sql || typed !== name}>
            {busy ? "正在删除…" : `删除${label}`}
          </Button>
        </>
      }
    >
      <form
        id="db-drop-form"
        className="text-[12px] leading-relaxed"
        onSubmit={(e) => {
          e.preventDefault();
          if (typed === name) void submit();
        }}
      >
        {error && <FormError>{error}</FormError>}
        {refused ? (
          <div className="flex items-start gap-1.5 py-1 text-danger">
            <CircleAlert size={14} className="mt-0.5 shrink-0" /> <span>{refused}</span>
          </div>
        ) : (
          <>
            {protectedConn && <ProdBanner />}
            <div>
              会删除{label}「<span className="font-mono font-semibold">{name}</span>」，连同里面全部的表和数据。<span className="font-semibold text-danger">删了就找不回来。</span>
            </div>
            {sql && <SqlPreview sql={sql} />}
            <div className="mt-3 mb-1 text-muted">确认要删的话，把{label}的名称输一遍：</div>
            <TextInput autoFocus aria-label={`输入${label}名称确认`} value={typed} onChange={(e) => setTyped(e.target.value)} placeholder={name} />
          </>
        )}
      </form>
    </Modal>
  );
}

export type TableOpKind = "drop" | "truncate" | "rename";

/** 删除 / 清空 / 重命名一张表（或视图）：先给用户看要执行的语句 */
export function TableOpDialog({
  connId,
  schema,
  table,
  kind,
  op,
  protectedConn,
  onClose,
  onDone,
}: {
  connId: string;
  schema: string;
  table: string;
  kind: "table" | "view";
  op: TableOpKind;
  protectedConn: boolean;
  onClose: () => void;
  onDone: (renamedTo?: string) => void;
}) {
  const what = kind === "view" ? "视图" : "表";
  const [to, setTo] = useState(table);
  const [preview, setPreview] = useState<{ key: string; sql: string[] } | { key: string; error: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const newName = to.trim();
  const ready = op !== "rename" || (newName !== "" && newName !== table);
  const key = op === "rename" ? `rename:${newName}` : op;
  useEffect(() => {
    if (op === "rename" && (!newName || newName === table)) return;
    let gone = false;
    const body: DbTableOp = op === "rename" ? { type: "rename", to: newName } : { type: op };
    const t = setTimeout(
      () => {
        dbApi
          .tableOpPreview(connId, schema, table, body)
          .then((sql) => !gone && setPreview({ key, sql }))
          .catch((e) => !gone && setPreview({ key, error: errorMessage(e) }));
      },
      op === "rename" ? 150 : 0,
    );
    return () => {
      gone = true;
      clearTimeout(t);
    };
  }, [connId, schema, table, op, newName, key]);
  const shown = preview?.key === key && ready ? preview : null;

  const submit = async () => {
    if (busy || !ready || !shown || "error" in shown) return;
    setBusy(true);
    setError(null);
    try {
      // 这个对话框本身就是确认（生产连接上面有醒目的提示）
      await dbApi.tableOp(connId, schema, table, op === "rename" ? { type: "rename", to: newName } : { type: op }, true);
      onDone(op === "rename" ? newName : undefined);
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  const title = op === "drop" ? `删除${what}` : op === "truncate" ? "清空表" : `重命名${what}`;
  return (
    <Modal
      open
      onOpenChange={(o) => !o && !busy && onClose()}
      title={title}
      width={440}
      footer={
        <>
          <LeftButton connId={connId} busy={busy} onClose={onClose} />
          <Button variant={op === "rename" ? "primary" : "danger"} type="submit" form="db-table-op-form" disabled={busy || !ready || !shown || "error" in shown}>
            {busy ? "正在执行…" : op === "drop" ? `删除${what}` : op === "truncate" ? "清空" : "重命名"}
          </Button>
        </>
      }
    >
      <form
        id="db-table-op-form"
        className="text-[12px] leading-relaxed"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        {error && <FormError>{error}</FormError>}
        {protectedConn && <ProdBanner />}
        {op === "drop" && (
          <div>
            会删除{what}「<span className="font-mono font-semibold">{schema}.{table}</span>」{kind === "table" && "，连同里面全部的数据"}。<span className="font-semibold text-danger">删了就找不回来。</span>
          </div>
        )}
        {op === "truncate" && (
          <div>
            会删掉表「<span className="font-mono font-semibold">{schema}.{table}</span>」里<span className="font-semibold text-danger">全部的行</span>（表结构留着）。清空之后找不回来。
          </div>
        )}
        {op === "rename" && (
          <>
            <Field label="新名称" hint="用到这张表的程序、视图、存储过程里的名字不会跟着改">
              <TextInput autoFocus value={to} onChange={(e) => setTo(e.target.value)} maxLength={64} />
            </Field>
          </>
        )}
        {shown && "sql" in shown && <SqlPreview sql={shown.sql} />}
        {shown && "error" in shown && (
          <div className="mt-2 flex items-start gap-1.5 text-danger">
            <CircleAlert size={14} className="mt-0.5 shrink-0" /> <span>{shown.error}</span>
          </div>
        )}
      </form>
    </Modal>
  );
}
