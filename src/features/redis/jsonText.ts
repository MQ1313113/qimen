// JSON 文本的排版：只动记号之间的空白，不重新编码任何值。
//
// 不能用 JSON.parse 再 JSON.stringify：那样会改写内容——超过 2^53 的整数被取整
// （雪花 ID 1234567890123456789 变成 1234567890123456800）、0.10 变成 0.1、1e3 变成 1000。
// 用户只是打开看一眼、改了别的字段再保存，这些值就被悄悄写坏了。
// 这里按字符走：字符串、数字、true / false / null 都原样照抄。

/** 一种排版：indent 为 null = 写成一行（comma / colon 是分隔符的写法）；否则每层缩进 indent、冒号后一个空格 */
export interface JsonStyle {
  indent: string | null;
  comma: string;
  colon: string;
  /** 原文首尾的空白（照原样留着） */
  lead: string;
  trail: string;
}

const WS = " \n\r\t";

function isJson(text: string): boolean {
  const t = text.trim();
  if (!(t.startsWith("{") || t.startsWith("["))) return false;
  try {
    JSON.parse(t);
    return true;
  } catch {
    return false;
  }
}

/** 拆成记号（只对合法的 JSON 调用）：结构字符、字符串原文、数字 / 字面量原文 */
function tokens(text: string): string[] {
  const out: string[] = [];
  const n = text.length;
  let i = 0;
  while (i < n) {
    const ch = text[i];
    if (WS.includes(ch)) {
      i++;
    } else if (ch === '"') {
      let j = i + 1;
      while (j < n && text[j] !== '"') j += text[j] === "\\" ? 2 : 1;
      out.push(text.slice(i, j + 1));
      i = j + 1;
    } else if ("{}[],:".includes(ch)) {
      out.push(ch);
      i++;
    } else {
      let j = i;
      while (j < n && !WS.includes(text[j]) && !'{}[],:"'.includes(text[j])) j++;
      out.push(text.slice(i, j));
      i = j;
    }
  }
  return out;
}

function emit(toks: string[], indent: string | null, comma: string, colon: string): string {
  let out = "";
  let depth = 0;
  const nl = () => (indent === null ? "" : "\n" + indent.repeat(depth));
  for (let k = 0; k < toks.length; k++) {
    const t = toks[k];
    if (t === "{" || t === "[") {
      // 空的对象 / 数组不换行
      if (toks[k + 1] === (t === "{" ? "}" : "]")) {
        out += t + toks[k + 1];
        k++;
      } else {
        depth++;
        out += t + nl();
      }
    } else if (t === "}" || t === "]") {
      depth--;
      out += nl() + t;
    } else if (t === ",") {
      out += indent === null ? comma : "," + nl();
    } else if (t === ":") {
      out += indent === null ? colon : ": ";
    } else {
      out += t;
    }
  }
  return out;
}

/** 排成多行、两个空格缩进（和 JSON.stringify(v, null, 2) 的样子一样）。不是 JSON 对象 / 数组时返回 null */
export function formatJson(text: string): string | null {
  return isJson(text) ? emit(tokens(text), "  ", ",", ":") : null;
}

/** 压成一行、不带多余的空白。不是 JSON 对象 / 数组时返回 null */
export function minifyJson(text: string): string | null {
  return isJson(text) ? emit(tokens(text), null, ",", ":") : null;
}

const STYLES: Pick<JsonStyle, "indent" | "comma" | "colon">[] = [
  { indent: null, comma: ",", colon: ":" },
  { indent: null, comma: ", ", colon: ": " },
  { indent: null, comma: ",", colon: ": " },
  { indent: null, comma: ", ", colon: ":" },
  { indent: "  ", comma: ",", colon: ": " },
  { indent: "    ", comma: ",", colon: ": " },
  { indent: "\t", comma: ",", colon: ": " },
];

/** 这段 JSON 原来是按哪种样子写的（认得出的几种）；认不出来或不是 JSON 返回 null */
export function detectJsonStyle(text: string): JsonStyle | null {
  if (!isJson(text)) return null;
  const m = /^(\s*)([\s\S]*?)(\s*)$/.exec(text);
  if (!m) return null;
  const toks = tokens(m[2]);
  for (const s of STYLES) if (emit(toks, s.indent, s.comma, s.colon) === m[2]) return { ...s, lead: m[1], trail: m[3] };
  return null;
}

/** 按给定的样子重写；不是 JSON 对象 / 数组时返回 null */
export function restyleJson(text: string, style: JsonStyle): string | null {
  return isJson(text) ? style.lead + emit(tokens(text), style.indent, style.comma, style.colon) + style.trail : null;
}
