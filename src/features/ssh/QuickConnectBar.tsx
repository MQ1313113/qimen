import { TerminalSquare } from "lucide-react";
import { useState } from "react";

import { useTabs } from "../../stores/tabs";

/**
 * 解析 `user@host:port`、`host`、`host:port`、`[ipv6]:port`；默认用户 root。
 * 也认从别处抄来的 ssh 命令：`ssh -p 2222 root@host`、`ssh root@host -p 2222`、`ssh -l root host`
 * （原来只去掉开头的 ssh，把 `-p 2222 root` 整个当成了用户名，连上去是一句看不懂的认证失败）。
 * 别的选项（-i 私钥、-J 跳板…）快速连接做不了：返回 null，让用户去新建连接
 */
export function parseQuickTarget(input: string): { username: string; host: string; port: number | null } | null {
  const words = input.trim().split(/\s+/).filter(Boolean);
  if (words[0] === "ssh") words.shift();
  let username = "";
  let port: number | null = null;
  let target: string | null = null;
  const portOf = (v: string) => (/^\d{1,5}$/.test(v) ? Number(v) : NaN);
  for (let i = 0; i < words.length; i++) {
    const w = words[i];
    if (w === "-p" || w === "-l") {
      const v = words[++i];
      if (v === undefined) return null;
      if (w === "-p") port = portOf(v);
      else username = v;
    } else if (/^-p\d+$/.test(w)) port = portOf(w.slice(2));
    else if (/^-l.+$/.test(w)) username = w.slice(2);
    else if (w.startsWith("-")) return null;
    else if (target === null) target = w;
    else return null;
  }
  if (!target) return null;
  let s = target;
  const at = s.lastIndexOf("@");
  if (at > 0) {
    username = s.slice(0, at);
    s = s.slice(at + 1);
  }
  let host = s;
  const v6 = s.match(/^\[([^\]]+)\](?::(\d+))?$/);
  if (v6) {
    host = v6[1];
    if (v6[2]) port = Number(v6[2]);
  } else if ((s.match(/:/g) ?? []).length === 1) {
    const [h, p] = s.split(":");
    host = h;
    if (p) port = portOf(p);
  }
  if (!host || /\s/.test(host)) return null;
  if (/[\s@:]/.test(username)) return null;
  if (port !== null && !(Number.isInteger(port) && port >= 1 && port <= 65535)) return null;
  return { username, host, port };
}

/** Xshell 式快速连接：输入 user@host:port 回车即连（临时连接，不保存） */
export function QuickConnectBar() {
  const openAdhoc = useTabs((s) => s.openAdhoc);
  const [value, setValue] = useState("");
  const [invalid, setInvalid] = useState(false);
  return (
    <form
      className="border-b border-line px-2 py-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        const t = parseQuickTarget(value);
        if (!t) {
          setInvalid(true);
          return;
        }
        openAdhoc({ type: "adhoc", ...t });
        setValue("");
      }}
    >
      <div className="relative flex-1">
        <TerminalSquare size={13} className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted" />
        <input
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
            setInvalid(false);
          }}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          placeholder="快速连接：user@host:port"
          title="回车连接（临时连接，不保存）"
          className={`h-6 w-full rounded border bg-bg pr-2 pl-7 text-[12px] outline-none focus:border-accent ${
            invalid ? "border-danger" : "border-line"
          }`}
        />
      </div>
      {/* 看不懂的时候说该怎么写（原来只是框变红） */}
      {invalid && (
        <div className="mt-1 text-[11px] leading-snug text-danger" role="alert" data-quick-hint>
          看不懂这个地址。写成 user@host:port，或者 ssh -p 端口 user@host（只认 -p 和 -l；要用私钥、跳板机的请新建连接）
        </div>
      )}
    </form>
  );
}
