import { Copy, KeyRound, PencilRuler } from "lucide-react";
import { useEffect, useState } from "react";

import { Button } from "../../components/ui";
import { dbApi, errorMessage, type DbColumnInfo, type DbIndex } from "../../lib/ipc";
import { copyText } from "./DataGrid";

/** 表结构：字段、索引、DDL（只读） */
export function StructureView({ connId, schema, table, onDesign }: { connId: string; schema: string; table: string; /** 传了就显示「设计表」按钮 */ onDesign?: () => void }) {
  type Loaded = { columns: DbColumnInfo[]; indexes: DbIndex[]; ddl: string };
  const [res, setRes] = useState<{ ok: Loaded } | { error: string } | null>(null);

  useEffect(() => {
    let alive = true;
    Promise.all([dbApi.columns(connId, schema, table), dbApi.indexes(connId, schema, table), dbApi.ddl(connId, schema, table).catch(() => "")])
      .then(([columns, indexes, ddl]) => alive && setRes({ ok: { columns, indexes, ddl } }))
      .catch((e) => alive && setRes({ error: errorMessage(e) }));
    return () => {
      alive = false;
    };
  }, [connId, schema, table]);

  if (res && "error" in res) return <div className="p-3 text-[12px] text-danger">{res.error}</div>;
  if (!res) return <div className="p-3 text-[12px] text-muted">读取结构…</div>;
  const { columns, indexes, ddl } = res.ok;

  return (
    <div className="flex h-full min-h-0 flex-col gap-3 overflow-auto p-3 text-[12px]" data-structure>
      <section>
        <div className="mb-1 flex items-center text-[11px] font-medium text-muted">
          字段（{columns.length}）
          <span className="flex-1" />
          {onDesign && (
            <Button onClick={onDesign}>
              <PencilRuler size={12} /> 设计表
            </Button>
          )}
        </div>
        <div className="overflow-x-auto rounded border border-line">
          <table className="w-full">
            <thead className="bg-panel text-left text-[11px] text-muted">
              <tr>
                <th className="w-8 px-2 py-1 font-normal">#</th>
                <th className="px-2 py-1 font-normal">名称</th>
                <th className="px-2 py-1 font-normal">类型</th>
                <th className="px-2 py-1 font-normal">可空</th>
                <th className="px-2 py-1 font-normal">键</th>
                <th className="px-2 py-1 font-normal">默认值</th>
                <th className="px-2 py-1 font-normal">其他</th>
                <th className="px-2 py-1 font-normal">注释</th>
              </tr>
            </thead>
            <tbody>
              {columns.map((c, i) => (
                <tr key={c.name} className="border-t border-line">
                  <td className="px-2 py-1 text-muted">{i + 1}</td>
                  <td className="selectable px-2 py-1 font-mono">
                    <span className="flex items-center gap-1">
                      {c.key === "PRI" || c.key === "PK" ? <KeyRound size={11} className="text-amber-500" /> : null}
                      {c.name}
                    </span>
                  </td>
                  <td className="selectable px-2 py-1 font-mono text-muted">{c.typeName}</td>
                  <td className="px-2 py-1">{c.nullable ? "是" : "否"}</td>
                  <td className="px-2 py-1">{c.key ?? ""}</td>
                  <td className="selectable px-2 py-1 font-mono">{c.default === null ? <span className="text-muted/70 italic">NULL</span> : c.default}</td>
                  <td className="px-2 py-1 text-muted">{c.extra ?? ""}</td>
                  <td className="selectable px-2 py-1">{c.comment ?? ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>

      <section>
        <div className="mb-1 text-[11px] font-medium text-muted">索引（{indexes.length}）</div>
        <div className="overflow-x-auto rounded border border-line">
          <table className="w-full">
            <thead className="bg-panel text-left text-[11px] text-muted">
              <tr>
                <th className="px-2 py-1 font-normal">名称</th>
                <th className="px-2 py-1 font-normal">字段</th>
                <th className="px-2 py-1 font-normal">唯一</th>
                <th className="px-2 py-1 font-normal">类型</th>
              </tr>
            </thead>
            <tbody>
              {indexes.map((ix) => (
                <tr key={ix.name} className="border-t border-line">
                  <td className="selectable px-2 py-1 font-mono">{ix.name}</td>
                  <td className="selectable px-2 py-1 font-mono">{ix.columns.join(", ")}</td>
                  <td className="px-2 py-1">{ix.unique ? "是" : ""}</td>
                  <td className="px-2 py-1 text-muted">{ix.kind}</td>
                </tr>
              ))}
              {indexes.length === 0 && (
                <tr>
                  <td colSpan={4} className="px-2 py-2 text-muted">
                    无
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </section>

      {ddl && (
        <section className="flex min-h-0 flex-col">
          <div className="mb-1 flex items-center text-[11px] font-medium text-muted">
            DDL
            <span className="flex-1" />
            <Button onClick={() => copyText(ddl)}>
              <Copy size={12} /> 复制
            </Button>
          </div>
          <pre className="selectable overflow-auto rounded border border-line bg-panel p-2 font-mono text-[11.5px] whitespace-pre">{ddl}</pre>
        </section>
      )}
    </div>
  );
}
