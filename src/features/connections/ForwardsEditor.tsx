import { Plus, Trash2 } from "lucide-react";

import type { ForwardSpec } from "../../lib/ipc";

const cell = "h-7 w-full rounded border border-line bg-bg px-2 text-[12px] outline-none focus:border-accent";

function portValue(v: string): number {
  const n = Number(v.replace(/\D/g, "").slice(0, 5));
  return Number.isFinite(n) ? Math.min(n, 65535) : 0;
}

/** 本地端口转发列表：打开终端时自动建立，关闭终端时停止 */
export function ForwardsEditor({ value, onChange }: { value: ForwardSpec[]; onChange: (v: ForwardSpec[]) => void }) {
  const update = (i: number, patch: Partial<ForwardSpec>) =>
    onChange(value.map((f, j) => (j === i ? { ...f, ...patch } : f)));
  return (
    <div className="flex flex-col gap-1.5">
      {value.length > 0 && (
        <div className="grid grid-cols-[92px_64px_12px_1fr_64px_24px] items-center gap-1 text-[11px] text-muted">
          <span>监听地址</span>
          <span>本地端口</span>
          <span />
          <span title="从 SSH 服务器上看到的地址；127.0.0.1 指服务器本机">远程主机</span>
          <span>远程端口</span>
          <span />
        </div>
      )}
      {value.map((f, i) => (
        <div key={i} className="grid grid-cols-[92px_64px_12px_1fr_64px_24px] items-center gap-1">
          <select
            className={cell}
            value={f.bindHost}
            onChange={(e) => update(i, { bindHost: e.target.value })}
            title="0.0.0.0 会让局域网内其他电脑也能使用这个转发"
          >
            <option value="127.0.0.1">仅本机</option>
            <option value="0.0.0.0">所有网卡</option>
          </select>
          <input
            className={cell}
            inputMode="numeric"
            placeholder="自动"
            value={f.bindPort || ""}
            onChange={(e) => update(i, { bindPort: portValue(e.target.value) })}
          />
          <span className="text-center text-muted">→</span>
          <input
            className={cell}
            spellCheck={false}
            placeholder="127.0.0.1"
            value={f.remoteHost}
            onChange={(e) => update(i, { remoteHost: e.target.value.trim() })}
          />
          <input
            className={cell}
            inputMode="numeric"
            placeholder="3306"
            value={f.remotePort || ""}
            onChange={(e) => update(i, { remotePort: portValue(e.target.value) })}
          />
          <button
            type="button"
            className="rounded p-1 text-muted hover:bg-hover hover:text-danger"
            onClick={() => onChange(value.filter((_, j) => j !== i))}
            aria-label="删除转发"
          >
            <Trash2 size={13} />
          </button>
        </div>
      ))}
      <button
        type="button"
        className="flex h-7 w-fit items-center gap-1 rounded border border-dashed border-line px-2 text-[12px] text-muted hover:bg-hover"
        onClick={() => onChange([...value, { bindHost: "127.0.0.1", bindPort: 0, remoteHost: "127.0.0.1", remotePort: 0 }])}
      >
        <Plus size={13} /> 添加端口转发
      </button>
    </div>
  );
}
