// 各种数据库的写法差别。只用在「复制到剪贴板」的 SQL 上——真正执行的 SQL 都在后端生成。
import type { ConnectionKind } from "../../lib/ipc";

/** 给标识符加引号 */
export function quoteIdent(kind: ConnectionKind, name: string): string {
  switch (kind) {
    case "postgres":
    case "kingbase":
    case "sqlite":
      return `"${name.replace(/"/g, '""')}"`;
    case "sql_server":
      return `[${name.replace(/]/g, "]]")}]`;
    default:
      return "`" + name.replace(/`/g, "``") + "`";
  }
}

/** 带库 / 模式名的表名（SQLite 只有一个 main，不用带） */
export function qualified(kind: ConnectionKind, schema: string, table: string): string {
  return kind === "sqlite" ? quoteIdent(kind, table) : `${quoteIdent(kind, schema)}.${quoteIdent(kind, table)}`;
}

/** 「看一眼这张表」的 SELECT */
export function selectSample(kind: ConnectionKind, schema: string, table: string, n = 100): string {
  const t = qualified(kind, schema, table);
  return kind === "sql_server" ? `SELECT TOP ${n} * FROM ${t};` : `SELECT * FROM ${t} LIMIT ${n};`;
}

/** 字符串字面量：MySQL / ClickHouse 认反斜杠转义，其余按标准写法（单引号写两遍） */
export function quoteString(kind: ConnectionKind | undefined, s: string): string {
  if (!kind || kind === "mysql" || kind === "click_house") return "'" + s.replace(/\\/g, "\\\\").replace(/'/g, "\\'") + "'";
  const q = "'" + s.replace(/'/g, "''") + "'";
  // SQL Server：不带 N 的话 varchar 列里的中文会变成问号
  return kind === "sql_server" ? "N" + q : q;
}

/** 二进制字面量 */
export function hexLiteral(kind: ConnectionKind | undefined, hex: string): string {
  switch (kind) {
    case "postgres":
    case "kingbase":
      return `'\\x${hex}'`;
    case "sqlite":
      return `X'${hex}'`;
    case "click_house":
      return `unhex('${hex}')`;
    default:
      return `0x${hex}`;
  }
}

/** 布尔字面量 */
export function boolLiteral(kind: ConnectionKind | undefined, v: boolean): string {
  if (kind === "postgres" || kind === "kingbase") return v ? "TRUE" : "FALSE";
  return v ? "1" : "0";
}

/** 这种数据库的查询页能不能选「在哪个库 / 模式里执行」（SQL Server 的默认模式跟着账号走；SQLite 只有 main） */
export function canPickSchema(kind: ConnectionKind): boolean {
  return kind === "mysql" || kind === "click_house" || kind === "postgres" || kind === "kingbase";
}

/** `USE 库名`：切到了哪个库（只有 MySQL / ClickHouse 有这个写法） */
export function databaseOfUse(kind: ConnectionKind, statement: string): string | null {
  if (kind !== "mysql" && kind !== "click_house") return null;
  const m = /^\s*use\s+(.+?)\s*;?\s*$/is.exec(statement);
  if (!m) return null;
  const raw = m[1].trim();
  const name = raw.startsWith("`") && raw.endsWith("`") && raw.length >= 2 ? raw.slice(1, -1).replace(/``/g, "`") : raw.replace(/^"|"$/g, "");
  return name || null;
}
