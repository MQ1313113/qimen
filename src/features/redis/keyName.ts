// Redis 键名的编号和显示。
//
// 键名是一串字节，不一定是文本（Java 的序列化器、带二进制前缀的键…）。后端把「是 UTF-8 文本的键名」原样交过来——
// 绝大多数键都是这种，和原来一样；不是文本的（以及极少见的、正好以标记开头的）交过来的是「标记 + 十六进制」
// （src-tauri/src/redis/mod.rs 的 key_out / key_in）。
// 界面把这个字符串当成键的编号：读、写、删都原样拿它去问后端；给人看的时候用 displayKey 换成 redis-cli 的写法。
// 原来键名里读不出来的字节变成 �，名字回不到服务器上去，这种键打不开也删不掉

const HEX = "\u0001hex:";

/** 这个编号是不是「名字不是文本」的键 */
export const isBinaryKey = (id: string): boolean => id.startsWith(HEX);

/** 编号里的那串字节 */
function bytesOf(id: string): number[] {
  const hex = id.slice(HEX.length);
  const out: number[] = [];
  for (let i = 0; i + 1 < hex.length; i += 2) out.push(parseInt(hex.slice(i, i + 2), 16));
  return out;
}

const hex2 = (n: number) => n.toString(16).padStart(2, "0");

/** 从第 i 个字节起能不能读出一个 UTF-8 的字：能就给出码点和它占几个字节 */
function utf8At(b: number[], i: number): { cp: number; len: number } | null {
  const b0 = b[i];
  if (b0 < 0x80) return { cp: b0, len: 1 };
  let len: number;
  let cp: number;
  let min: number;
  if (b0 >= 0xc2 && b0 <= 0xdf) [len, cp, min] = [2, b0 & 0x1f, 0x80];
  else if (b0 >= 0xe0 && b0 <= 0xef) [len, cp, min] = [3, b0 & 0x0f, 0x800];
  else if (b0 >= 0xf0 && b0 <= 0xf4) [len, cp, min] = [4, b0 & 0x07, 0x10000];
  else return null;
  if (i + len > b.length) return null;
  for (let k = 1; k < len; k++) {
    const c = b[i + k];
    if ((c & 0xc0) !== 0x80) return null;
    cp = (cp << 6) | (c & 0x3f);
  }
  // 绕远路的写法、代理区、超出范围的都不算字
  if (cp < min || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff)) return null;
  return { cp, len };
}

/**
 * 一串字节 → 给人看的写法：读得出来的字照常；读不出来的字节、控制字符写成 \xHH；反斜杠写成两个
 * （才分得清哪个 \x 是原来就有的字）。和 redis-cli、后端报错里的写法（key_show）是同一套规则
 */
function escapeBytes(b: number[]): string {
  let out = "";
  for (let i = 0; i < b.length; ) {
    const u = utf8At(b, i);
    if (!u) {
      out += `\\x${hex2(b[i])}`;
      i += 1;
      continue;
    }
    if (u.cp === 0x5c) out += "\\\\";
    else if (u.cp < 0x20 || (u.cp >= 0x7f && u.cp <= 0x9f)) for (let k = 0; k < u.len; k++) out += `\\x${hex2(b[i + k])}`;
    else out += String.fromCodePoint(u.cp);
    i += u.len;
  }
  return out;
}

/** 给人看的键名：文本的就是它自己；不是文本的，读不出来的字节写成 \xHH */
export function displayKey(id: string): string {
  return isBinaryKey(id) ? escapeBytes(bytesOf(id)) : id;
}

/**
 * 复制出来的键名：文本的就是它自己；不是文本的给带双引号的写法（"\xff\xfecache:1"）——
 * redis-cli 和这里的命令行都认，可以直接贴进去用
 */
export function copyableKey(id: string): string {
  return isBinaryKey(id) ? `"${escapeBytes(bytesOf(id)).replace(/"/g, '\\"')}"` : id;
}

/**
 * 后端给的一个名字（Hash 的字段名、Set / ZSet 的成员）→ 编号。和键名是同一套写法：
 * 文本的就是它自己；不是文本的（后端给的是 {"$binaryHex": …}）是标记 + 十六进制。
 * 拿编号去改、去删，后端能还原出原来那串字节——原来不是文本的名字送不回去，界面上只能不给删
 */
export function idOfName(x: unknown): string {
  if (typeof x === "string") {
    // 正好以标记开头的文本（极少见）：也换成十六进制，后端才不会把它当成别的字节
    return x.startsWith(HEX) ? HEX + Array.from(new TextEncoder().encode(x), hex2).join("") : x;
  }
  const hex = (x as { $binaryHex?: unknown } | null)?.$binaryHex;
  return typeof hex === "string" ? HEX + hex : JSON.stringify(x);
}

/** 编号 → 「解码查看」要的原样的值 */
export function rawOfId(id: string): string | { $binaryHex: string } {
  return isBinaryKey(id) ? { $binaryHex: id.slice(HEX.length) } : id;
}

/** 键名按 ":" 分出来的一段 */
export interface KeyPart {
  /** 显示的名字 */
  name: string;
  /** 这一段的身份：同一层里靠它区分节点。普通文字的就是文字本身；换过写法的是另一种写法，不会和普通文字撞上 */
  ident: string;
  /** 是不是普通文字：显示的就是真实的内容，没有换过写法（按前缀新建 / 批量删除要求前缀的每一段都是这样） */
  plain: boolean;
}

/** 把键名按 ":" 分段。不是文本的键名按字节分（":" 这个字节不会出现在别的字中间） */
export function keyParts(id: string): KeyPart[] {
  if (!isBinaryKey(id)) return id.split(":").map((p) => ({ name: p, ident: p, plain: true }));
  const bytes = bytesOf(id);
  const parts: KeyPart[] = [];
  let from = 0;
  for (let i = 0; i <= bytes.length; i++) {
    if (i < bytes.length && bytes[i] !== 0x3a) continue;
    const seg = bytes.slice(from, i);
    const name = escapeBytes(seg);
    let plain = false;
    try {
      plain = new TextDecoder("utf-8", { fatal: true }).decode(Uint8Array.from(seg)) === name;
    } catch {
      // 不是 UTF-8：不是普通文字
    }
    parts.push({ name, ident: plain ? name : `\u0001x${seg.map(hex2).join("")}`, plain });
    from = i + 1;
  }
  return parts;
}
