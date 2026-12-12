// 远程转发（服务器上监听 → 本机）和动态转发（本地 SOCKS5）的设置。
// 学 Xshell 的「转移规则」：打开终端时建立，关闭终端时停止。
import { Plus, Trash2 } from "lucide-react";

import type { RemoteForwardSpec, SocksSpec } from "../../lib/ipc";

const cell = "h-7 w-full rounded border border-line bg-bg px-2 text-[12px] outline-none focus:border-accent";

const portValue = (v: string) => {
  // 只留数字。原来这里的正则多写了一个反斜杠（/\\D/ 找的是「反斜杠 + D」），什么都去不掉：
  // 多打一个字母、或者粘贴进来带着冒号，整个端口就被清空了
  const n = Number(v.replace(/\D/g, "").slice(0, 5));
  return Number.isFinite(n) ? Math.min(n, 65535) : 0;
};

/** 远程转发列表：在服务器上监听一个端口，把连到它的连接转到本机 */
export function RemoteForwardsEditor({ value, onChange }: { value: RemoteForwardSpec[]; onChange: (v: RemoteForwardSpec[]) => void }) {
  const update = (i: number, patch: Partial<RemoteForwardSpec>) => onChange(value.map((f, j) => (j === i ? { ...f, ...patch } : f)));
  return (
    <div className="flex flex-col gap-1.5">
      {value.length > 0 && (
        <div className="grid grid-cols-[92px_64px_12px_1fr_64px_24px] items-center gap-1 text-[11px] text-muted">
          <span title="在服务器上监听。127.0.0.1 = 只有服务器自己能连；0.0.0.0 = 别的机器也能连（需要服务器开 GatewayPorts）">服务器地址</span>
          <span>服务器端口</span>
          <span />
          <span title="从本机看到的地址，通常是本机上的服务">本机主机</span>
          <span>本机端口</span>
          <span />
        </div>
      )}
      {value.map((f, i) => (
        <div key={i} className="grid grid-cols-[92px_64px_12px_1fr_64px_24px] items-center gap-1">
          <select className={cell} value={f.bindHost} onChange={(e) => update(i, { bindHost: e.target.value })} title="在服务器上监听哪个地址">
            <option value="127.0.0.1">服务器自己</option>
            <option value="0.0.0.0">所有网卡</option>
          </select>
          <input className={cell} inputMode="numeric" placeholder="自动" value={f.bindPort || ""} onChange={(e) => update(i, { bindPort: portValue(e.target.value) })} />
          <span className="text-center text-muted">→</span>
          <input className={cell} spellCheck={false} placeholder="127.0.0.1" value={f.localHost} onChange={(e) => update(i, { localHost: e.target.value.trim() })} />
          <input className={cell} inputMode="numeric" placeholder="80" value={f.localPort || ""} onChange={(e) => update(i, { localPort: portValue(e.target.value) })} />
          <button type="button" className="rounded p-1 text-muted hover:bg-hover hover:text-danger" onClick={() => onChange(value.filter((_, j) => j !== i))} aria-label="删除远程转发">
            <Trash2 size={13} />
          </button>
        </div>
      ))}
      <button
        type="button"
        className="flex h-7 w-fit items-center gap-1 rounded border border-dashed border-line px-2 text-[12px] text-muted hover:bg-hover"
        onClick={() => onChange([...value, { bindHost: "127.0.0.1", bindPort: 0, localHost: "127.0.0.1", localPort: 0 }])}
      >
        <Plus size={13} /> 添加远程转发
      </button>
    </div>
  );
}

/** 动态转发：在本机开一个 SOCKS5 代理，所有走它的连接都经 SSH 从服务器出去 */
export function SocksEditor({ value, onChange }: { value: SocksSpec | null; onChange: (v: SocksSpec | null) => void }) {
  return (
    <div className="flex flex-col gap-1">
      <label className="flex items-center gap-1.5 text-[12px]">
        <input type="checkbox" checked={!!value} onChange={(e) => onChange(e.target.checked ? { bindHost: "127.0.0.1", bindPort: 1080 } : null)} />
        启用 SOCKS5 代理（浏览器、数据库工具等填这个地址就能经服务器访问它那边的网络）
      </label>
      {value && (
        <div className="grid grid-cols-[92px_64px_1fr] items-center gap-1">
          <select className={cell} value={value.bindHost} onChange={(e) => onChange({ ...value, bindHost: e.target.value })}>
            <option value="127.0.0.1">仅本机</option>
            <option value="0.0.0.0">所有网卡</option>
          </select>
          <input className={cell} inputMode="numeric" placeholder="1080" value={value.bindPort || ""} onChange={(e) => onChange({ ...value, bindPort: portValue(e.target.value) })} />
          <span className="text-[11px] text-muted">{value.bindPort === 0 ? "端口留空则由系统分配" : `代理地址 socks5://${value.bindHost}:${value.bindPort}`}</span>
        </div>
      )}
    </div>
  );
}
