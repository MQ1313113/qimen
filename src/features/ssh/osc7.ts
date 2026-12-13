/**
 * OSC 7 里的路径（file://主机/路径 的「/路径」那一段）→ 目录。
 * 规矩是路径要按 %XX 转过，但很多人的提示符脚本是直接把 $PWD 打出来的：目录名里有个 %（`/data/100%_done`）、
 * 或者是按 GBK 转的（%D6%D0），decodeURIComponent 就抛错——这个错是在终端解析输出的半路上抛的，
 * 之后这个终端一个字都不再显示（xterm 的写入队列卡在这一块上）。
 * 解不出来时：里面根本没有 %XX 这种写法的，就是没转过的原样路径；有的话认不出是什么编码，这一次不跟
 */
export function osc7Path(raw: string): string | null {
  try {
    return decodeURIComponent(raw);
  } catch {
    return /%[0-9a-f]{2}/i.test(raw) ? null : raw;
  }
}
