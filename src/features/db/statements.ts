// 编辑器里「光标所在的那条语句」——⌘Enter / 「执行」跑的就是它。
//
// 一条语句到哪里结束，各库的规矩不一样。这里和后端拆语句用的是同一套规矩
// （src-tauri/src/db/sqlfile.rs 的 Rules / Splitter，改一边要改另一边）。
// 原来这里是一份按 MySQL 写的（反斜杠是转义、# 是注释）：PostgreSQL 里 `SELECT doc #>> '{a}' FROM t;`
// 后面的分号被当成在注释里，SQL Server 里 `'C:\dir\'` 后面的被当成还在字符串里——
// 光标停在这一条上按执行，后面那条（可能是 DELETE）也跟着一起执行了
import type { ConnectionKind } from "../../lib/ipc";

interface Rules {
  /** '…' "…" 里反斜杠是转义（MySQL / ClickHouse） */
  backslash: boolean;
  /** # 到行尾是注释（MySQL / ClickHouse） */
  hash: boolean;
  /** -- 后面要跟空白才算注释（MySQL：1--1 是算式） */
  dashSpace: boolean;
  /** $tag$ … $tag$（PostgreSQL 的美元引号、ClickHouse 的 heredoc） */
  dollar: boolean;
  /** PostgreSQL：E'…' 里反斜杠是转义；括号里、函数的 BEGIN … END 里的分号不结束语句 */
  pg: boolean;
  /** `…` 是名字 */
  backtick: boolean;
  /** […] 是名字（SQL Server / SQLite） */
  bracket: boolean;
  /** 块注释可以嵌套（PostgreSQL / SQL Server） */
  nested: boolean;
  /** DELIMITER 换结束符（MySQL 客户端的命令） */
  delimiterCmd: boolean;
  /** SQL Server：独占一行的 GO 也结束语句；CREATE PROCEDURE 之类的正文一直到 GO */
  go: boolean;
  /** SQLite：CREATE TRIGGER 要到 ; END ; 才结束 */
  trigger: boolean;
}

/** noBackslash：MySQL 的会话开着 NO_BACKSLASH_ESCAPES（引号里的反斜杠不是转义）。后端拆语句时也看这个 */
function rulesOf(kind: ConnectionKind, noBackslash = false): Rules {
  const mysql = kind === "mysql";
  const ch = kind === "click_house";
  const pg = kind === "postgres" || kind === "kingbase";
  const sqlite = kind === "sqlite";
  const mssql = kind === "sql_server";
  return {
    backslash: (mysql && !noBackslash) || ch,
    hash: mysql || ch,
    dashSpace: mysql,
    dollar: pg || ch,
    pg,
    backtick: mysql || ch || sqlite,
    bracket: sqlite || mssql,
    nested: pg || mssql,
    delimiterCmd: mysql,
    go: mssql,
    trigger: sqlite,
  };
}

/** 一条语句在文本里的位置 */
interface Span {
  from: number;
  /** 结束符开头的位置（没有结束符的最后一条是文本的末尾） */
  to: number;
  /** 这一条用的结束符 */
  delim: string;
  /** 里面有没有代码（只有空白和注释的不算一条语句） */
  code: boolean;
  /** 正文里还有不结束语句的分号（触发器、存储过程、括号里的几条语句） */
  inner: boolean;
}

/** 从引号开头的位置起，跳到配对的引号后面。写两遍的引号算内容 */
function skipQuoted(text: string, i: number, close: string, backslash: boolean): number {
  let j = i + 1;
  while (j < text.length) {
    const c = text[j];
    if (backslash && c === "\\") {
      j += 2;
    } else if (c === close) {
      if (text[j + 1] !== close) return j + 1;
      j += 2;
    } else {
      j += 1;
    }
  }
  return text.length;
}

/** 从 /* 的位置起，跳到这段块注释后面 */
function skipBlock(text: string, i: number, nested: boolean): number {
  let depth = 0;
  let j = i;
  while (j < text.length) {
    if (text[j] === "/" && text[j + 1] === "*" && (depth === 0 || nested)) {
      depth += 1;
      j += 2;
    } else if (text[j] === "*" && text[j + 1] === "/") {
      depth -= 1;
      j += 2;
      if (depth <= 0) return j;
    } else {
      j += 1;
    }
  }
  return text.length;
}

const LETTER = /[\p{L}_]/u;

function spans(text: string, r: Rules): Span[] {
  const out: Span[] = [];
  const n = text.length;
  const wordChar = r.go ? /[\p{L}\p{N}_@#]/u : r.dollar ? /[\p{L}\p{N}_$]/u : /[\p{L}\p{N}_]/u;
  let delim = ";";
  let i = 0;
  while (i < n) {
    let from = i;
    let to = n;
    let next = n;
    let code = false;
    let inner = false;
    const words: string[] = [];
    // SQLite 的触发器 / SQL Server 的存储过程 / PostgreSQL 的函数：正文里的分号不结束语句
    let trigger = false;
    let tsqlRoutine = false;
    let pgRoutine = false;
    let begin = 0;
    let paren = 0;
    // 前两个记号（";"、"END"、别的）：SQLite 的触发器到 `; END ;` 才结束
    let hist: [string, string] = ["", ""];
    // 这一行到现在只有空白（GO 要独占一行）
    let lineBlank = i === 0 || text[i - 1] === "\n";
    while (i < n) {
      const c = text[i];
      if (text.startsWith(delim, i)) {
        const closes = delim !== ";" ? true : trigger ? hist[0] === ";" && hist[1] === "END" : paren === 0 && begin === 0 && !tsqlRoutine;
        if (closes) {
          to = i;
          next = i + delim.length;
          break;
        }
        hist = [hist[1], ";"];
        code = true;
        inner = true;
        lineBlank = false;
        i += 1;
        continue;
      }
      if (!code && r.delimiterCmd && (i === 0 || /\s/.test(text[i - 1]))) {
        // DELIMITER xx：换结束符。这一行不属于哪条语句，下一条从它后面算起
        const m = /^delimiter[ \t]+(\S+)[^\n]*\n?/i.exec(text.slice(i, i + 256));
        if (m) {
          delim = m[1];
          i += m[0].length;
          from = i;
          lineBlank = true;
          continue;
        }
      }
      if (c === "'") {
        const e = r.pg && /[eE]/.test(text[i - 1] ?? "") && !/[\p{L}\p{N}_]/u.test(text[i - 2] ?? "");
        i = skipQuoted(text, i, "'", r.backslash || e);
      } else if (c === '"') {
        i = skipQuoted(text, i, '"', r.backslash);
      } else if (c === "`" && r.backtick) {
        i = skipQuoted(text, i, "`", false);
      } else if (c === "[" && r.bracket) {
        i = skipQuoted(text, i, "]", false);
      } else if (c === "$" && r.dollar && !/[\p{L}\p{N}_]/u.test(text[i - 1] ?? "")) {
        const m = /^\$(?:[\p{L}_][\p{L}\p{N}_]*)?\$/u.exec(text.slice(i, i + 70));
        if (m) {
          const end = text.indexOf(m[0], i + m[0].length);
          i = end < 0 ? n : end + m[0].length;
        } else {
          i += 1;
        }
      } else if ((c === "#" && r.hash) || (c === "-" && text[i + 1] === "-" && (!r.dashSpace || i + 2 >= n || /\s/.test(text[i + 2])))) {
        // 到行尾的注释（换行留给下面）
        const nl = text.indexOf("\n", i);
        i = nl < 0 ? n : nl;
        continue;
      } else if (c === "/" && text[i + 1] === "*") {
        i = skipBlock(text, i, r.nested);
        lineBlank = false;
        continue;
      } else if (c === "\n") {
        i += 1;
        lineBlank = true;
        continue;
      } else if (/\s/.test(c)) {
        i += 1;
        continue;
      } else if (LETTER.test(c) || (r.go && (c === "@" || c === "#"))) {
        let j = i + 1;
        while (j < n && wordChar.test(text[j])) j += 1;
        const w = text.slice(i, j).toUpperCase();
        if (r.go && lineBlank && w === "GO" && /^[ \t\r\d]*(--[^\n]*)?(\n|$)/.test(text.slice(j, j + 256))) {
          // 独占一行的 GO：这一条到它前面为止
          const nl = text.indexOf("\n", j);
          to = i;
          next = nl < 0 ? n : nl + 1;
          break;
        }
        if (words.length < 4) {
          words.push(w);
          const head = words.join(" ");
          if (r.trigger) trigger = trigger || /^CREATE (TEMP |TEMPORARY )?TRIGGER$/.test(head);
          if (r.go) tsqlRoutine = tsqlRoutine || /^(CREATE|ALTER|CREATE OR ALTER) (PROC|PROCEDURE|FUNCTION|TRIGGER)$/.test(head);
          if (r.pg) pgRoutine = pgRoutine || /^CREATE (OR REPLACE )?(FUNCTION|PROCEDURE)$/.test(head);
        }
        if (pgRoutine && paren === 0) {
          if (w === "BEGIN" || (w === "CASE" && begin >= 1)) begin += 1;
          else if (w === "END") begin = Math.max(0, begin - 1);
        }
        hist = [hist[1], w === "END" ? "END" : ""];
        code = true;
        lineBlank = false;
        i = j;
        continue;
      } else {
        if (r.pg && c === "(") paren += 1;
        else if (r.pg && c === ")") paren = Math.max(0, paren - 1);
        i += 1;
      }
      hist = [hist[1], ""];
      code = true;
      lineBlank = false;
    }
    out.push({ from, to, delim, code, inner });
    i = next;
  }
  return out;
}

/**
 * 这段文字里的每一条语句。plain = 普通的一条：没用自己的结束符、正文里也没有分号
 * （存储过程、触发器这类不是：给它前面加上别的词之后，后端就认不出正文到哪里结束了）
 */
export function statementsIn(text: string, kind: ConnectionKind, noBackslash = false): { text: string; plain: boolean }[] {
  return spans(text, rulesOf(kind, noBackslash))
    .filter((s) => s.code)
    .map((s) => ({ text: text.slice(s.from, s.to).trim(), plain: s.delim === ";" && !s.inner }));
}

/**
 * 往这段文字后面接一条新语句之前要不要先补一个结束符：最后一条语句后面没有结束符时，给出该补的那个（通常是 ;），否则 null。
 * 不补的话，接上去的那条会和前面那条连成一条语句
 */
export function missingTerminator(text: string, kind: ConnectionKind, noBackslash = false): string | null {
  const all = spans(text, rulesOf(kind, noBackslash));
  const last = all[all.length - 1];
  return last && last.code && last.to === text.length ? last.delim : null;
}

/**
 * 光标所在的那条语句。光标在两条语句之间时算后面那条；在最后一个结束符后面（后面只有空白 / 注释）时算前面那条——
 * 原来这时候按执行什么都不发生
 */
export function statementAt(text: string, pos: number, kind: ConnectionKind, noBackslash = false): string {
  const all = spans(text, rulesOf(kind, noBackslash));
  let at = all.findIndex((s) => pos <= s.to);
  if (at < 0) at = all.length - 1;
  while (at > 0 && !all[at].code) at -= 1;
  const s = all[at];
  if (!s || !s.code) return "";
  const body = text.slice(s.from, s.to).trim();
  // 用了自己的结束符的（MySQL 的存储过程、触发器）：连 DELIMITER 一起给——后端靠它才知道正文里的分号不是结束
  return s.delim === ";" ? body : `DELIMITER ${s.delim}\n${body}\n${s.delim}\nDELIMITER ;`;
}
