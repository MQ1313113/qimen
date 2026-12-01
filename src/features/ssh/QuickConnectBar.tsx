import { TerminalSquare } from "lucide-react";
import { useState } from "react";

import { useTabs } from "../../stores/tabs";

/** 解析 `user@host:port`、`host`、`host:port`、`[ipv6]:port`；默认用户 root */
export function parseQuickTarget(input: string): { username: string; host: string; port: number | null } | null {
  let s = input.trim();
  if (!s) return null;
  s = s.replace(/^ssh\s+/, "");
  let username = "";
  const at = s.lastIndexOf("@");
  if (at > 0) {
    username = s.slice(0, at);
    s = s.slice(at + 1);
  }
  let host = s;
  let port: number | null = null;
  const v6 = s.match(/^\[([^\]]+)\](?::(\d+))?$/);
  if (v6) {
    host = v6[1];
    port = v6[2] ? Number(v6[2]) : null;
  } else if ((s.match(/:/g) ?? []).length === 1) {
    const [h, p] = s.split(":");
    host = h;
    port = p ? Number(p) : null;
  }
  if (!host || /\s/.test(host)) return null;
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
      className="flex items-center gap-1 border-b border-line px-2 py-1.5"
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
    </form>
  );
}
