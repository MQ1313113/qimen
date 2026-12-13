// Redis 发布 / 订阅：订阅频道（或带 * ? [ 的模式）实时看消息，也可以发一条消息试试。
// 订阅在后端占用一条专门的连接；消息一批一批经事件 `redis://pubsub` 送来。关掉这个面板就停止订阅。
import { listen } from "@tauri-apps/api/event";
import { Pause, Play, Send, Square, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, Modal, TextInput } from "../../components/ui";
import { errorMessage, redisApi, type RedisPubSubBatch, type RedisRawValue } from "../../lib/ipc";
import { DecodeDialog, isBinaryValue } from "./Decode";

/** 界面上最多留多少条（更早的丢掉，计数不受影响） */
const KEEP = 1000;

interface Row {
  key: number;
  timeMs: number;
  channel: string;
  pattern: string | null;
  payload: RedisRawValue;
}

let subSeq = 0;
let rowSeq = 0;

function fmtTime(ms: number): string {
  const d = new Date(ms);
  const p = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`;
}

const payloadText = (p: RedisRawValue) => (typeof p === "string" ? p : `0x${p.$binaryHex}`);

export function RedisPubSub({ connId, cluster, onClose }: { connId: string; cluster?: boolean; onClose: () => void }) {
  const [input, setInput] = useState("");
  const [sub, setSub] = useState<{ id: string; targets: string[] } | null>(null);
  const [busy, setBusy] = useState(false);
  const [rows, setRows] = useState<Row[]>([]);
  const [received, setReceived] = useState(0);
  const [dropped, setDropped] = useState(0);
  const [closed, setClosed] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [pubChannel, setPubChannel] = useState("");
  const [pubMessage, setPubMessage] = useState("");
  const [pubResult, setPubResult] = useState<string | null>(null);
  const [decode, setDecode] = useState<Row | null>(null);
  /**
   * 暂停：新来的消息照常接收，但先攒着、不往列表里放。
   * 消息来得快的时候，行一直被新的往下挤，想点开某一条看都点不准；停下来才好看
   */
  const [paused, setPaused] = useState(false);
  const pausedRef = useRef(false);
  /** 暂停期间攒下的消息（新的在前，最多留 KEEP 条）和一共来了多少条 */
  const held = useRef<Row[]>([]);
  const [heldCount, setHeldCount] = useState(0);
  // 当前订阅的 ID：事件回调里用它过滤（别的订阅、已经停掉的订阅发来的都不要）
  const current = useRef<string | null>(null);

  useEffect(() => {
    let off: (() => void) | undefined;
    let gone = false;
    listen<RedisPubSubBatch>("redis://pubsub", (e) => {
      const b = e.payload;
      if (b.subId !== current.current) return;
      if (b.messages.length) {
        const fresh: Row[] = b.messages.map((m) => ({ key: ++rowSeq, timeMs: m.timeMs, channel: m.channel, pattern: m.pattern, payload: isBinaryValue(m.payload) ? m.payload : String(m.payload) }));
        // 新的在上面
        fresh.reverse();
        if (pausedRef.current) {
          held.current = [...fresh, ...held.current].slice(0, KEEP);
          setHeldCount((n) => n + fresh.length);
        } else {
          setRows((prev) => [...fresh, ...prev].slice(0, KEEP));
        }
        setReceived((n) => n + b.messages.length);
      }
      if (b.dropped) setDropped((n) => n + b.dropped);
      if (b.closed) {
        current.current = null;
        setSub(null);
        setClosed(b.closed);
      }
    })
      .then((un) => {
        if (gone) un();
        else off = un;
      })
      .catch(() => {});
    return () => {
      gone = true;
      off?.();
      // 面板关了：停掉还在进行的订阅
      if (current.current) void redisApi.unsubscribe(current.current).catch(() => {});
      current.current = null;
    };
  }, []);

  const pause = () => {
    pausedRef.current = true;
    setPaused(true);
  };
  /** 继续：暂停期间攒下的一起放进列表 */
  const resume = () => {
    pausedRef.current = false;
    setPaused(false);
    const add = held.current;
    held.current = [];
    setHeldCount(0);
    if (add.length) setRows((prev) => [...add, ...prev].slice(0, KEEP));
  };

  const start = async () => {
    const targets = [...new Set(input.split(/[\s,，]+/).filter(Boolean))];
    if (targets.length === 0) return setError("请填写要订阅的频道");
    // 重新订阅：不留在暂停上（不然订阅上了却一条都不显示，像是没收到）
    if (pausedRef.current) resume();
    const id = `ps-${connId}-${Date.now().toString(36)}-${++subSeq}`;
    const isPattern = (t: string) => /[*?[]/.test(t);
    setBusy(true);
    setError(null);
    setClosed(null);
    // 先记下 ID 再发请求：订阅一建立消息就可能到
    current.current = id;
    try {
      await redisApi.subscribe(connId, id, targets.filter((t) => !isPattern(t)), targets.filter(isPattern));
      setSub({ id, targets });
      if (!pubChannel) setPubChannel(targets.find((t) => !isPattern(t)) ?? "");
    } catch (e) {
      current.current = null;
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const stop = async () => {
    const id = current.current;
    current.current = null;
    setSub(null);
    if (id) await redisApi.unsubscribe(id).catch(() => {});
  };

  const publish = async () => {
    if (!pubChannel.trim()) return setError("请填写要发布到哪个频道");
    setError(null);
    try {
      const n = await redisApi.publish(connId, pubChannel.trim(), pubMessage);
      // 集群里这个数只算接收这条命令的那个节点上的订阅者：是 0 不等于没人订阅
      setPubResult(n > 0 ? `已送达 ${n} 个订阅者${cluster ? "（只算这个节点上的）" : ""}` : cluster ? "这个节点上没有订阅者收到（集群里别的节点上的订阅者不算在内，消息仍然会送到他们那里）" : "没有订阅者收到（这个频道现在没人订阅）");
    } catch (e) {
      setPubResult(null);
      setError(errorMessage(e));
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="发布 / 订阅"
      width={880}
      // 订阅着的时候按 Esc 不直接关：关掉 = 停止订阅，已经收到的消息也没了
      escGuard={sub ? "还订阅着。再按一次 Esc 就停止订阅并关闭（收到的消息不保留）" : null}
    >
      <div className="text-[12px]" data-redis-pubsub>
        <div className="flex items-center gap-2">
          <span className="shrink-0 text-muted">订阅</span>
          <span className="flex-1">
            <TextInput
              autoFocus
              value={input}
              disabled={!!sub || busy}
              placeholder="频道，多个用空格或逗号分开；带 * ? [ 的按模式订阅，如 news order:*"
              onChange={(e) => setInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !sub && !busy) {
                  e.preventDefault();
                  void start();
                }
              }}
            />
          </span>
          {sub ? (
            <Button onClick={() => void stop()}>
              <Square size={11} /> 停止订阅
            </Button>
          ) : (
            <Button variant="primary" disabled={busy} onClick={() => void start()}>
              {busy ? "订阅中…" : "订阅"}
            </Button>
          )}
        </div>

        <div className="mt-2 flex items-center gap-2 text-[11px] text-muted" data-pubsub-status>
          {sub ? (
            <span className="flex items-center gap-1 text-green-700">
              <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-green-500" /> 正在订阅：{sub.targets.join("、")}
            </span>
          ) : (
            <span>没有在订阅</span>
          )}
          <span>已收到 {received.toLocaleString()} 条</span>
          {dropped > 0 && (
            <span className="text-danger" title="消息来得比界面能显示的快，多出来的没有显示。这只影响这里的查看，不影响其他订阅者">
              因来得太快丢弃了 {dropped.toLocaleString()} 条
            </span>
          )}
          {received > KEEP && <span>只保留最近 {KEEP} 条</span>}
          {paused && (
            <span className="text-amber-700" data-pubsub-paused>
              已暂停{heldCount > 0 ? `：新来的 ${heldCount.toLocaleString()} 条先攒着，没放进下面的列表` : "：新来的消息先攒着，不往下面的列表里放"}
            </span>
          )}
          <span className="flex-1" />
          <button
            className={`flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-hover ${paused ? "text-accent" : ""}`}
            title={paused ? "接着显示新消息（暂停期间收到的一起放进列表）" : "先不往列表里放新消息（照常接收，攒着）。消息来得快的时候，停下来才好点开某一条看"}
            data-pubsub-pause
            onClick={paused ? resume : pause}
          >
            {paused ? <Play size={11} /> : <Pause size={11} />}
            {paused ? (heldCount > 0 ? `继续（${heldCount.toLocaleString()} 条新的）` : "继续") : "暂停"}
          </button>
          <button
            className="rounded p-1 hover:bg-hover disabled:opacity-50"
            title="清空列表"
            aria-label="清空列表"
            disabled={rows.length === 0 && heldCount === 0}
            onClick={() => {
              setRows([]);
              held.current = [];
              setHeldCount(0);
              setReceived(0);
              setDropped(0);
            }}
          >
            <Trash2 size={12} />
          </button>
        </div>
        {closed && (
          <div className="mt-1 rounded bg-red-500/10 px-2 py-1 text-danger" data-pubsub-closed>
            {closed}
          </div>
        )}
        {error && <div className="mt-1 rounded bg-red-500/10 px-2 py-1 text-danger">{error}</div>}

        <div className="mt-2 h-[44vh] overflow-auto rounded border border-line">
          <table className="w-full border-collapse" data-pubsub-messages>
            <thead className="sticky top-0 bg-panel text-left text-[11px] text-muted">
              <tr>
                <th className="w-[92px] border-b border-line px-2 py-1 font-medium">时间</th>
                <th className="w-[200px] border-b border-line px-2 py-1 font-medium">频道</th>
                <th className="border-b border-line px-2 py-1 font-medium">内容（点一行看完整内容 / 解码）</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.key} className="cursor-default border-t border-line align-top hover:bg-hover" onClick={() => setDecode(r)}>
                  <td className="px-2 py-1 font-mono whitespace-nowrap text-muted">{fmtTime(r.timeMs)}</td>
                  <td className="px-2 py-1 font-mono break-all">
                    {r.channel}
                    {r.pattern && <span className="ml-1 rounded bg-accent/15 px-1 text-[10px] text-accent">{r.pattern}</span>}
                  </td>
                  <td className={`max-w-0 truncate px-2 py-1 font-mono ${typeof r.payload === "string" ? "" : "text-muted"}`}>{payloadText(r.payload)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {rows.length === 0 && (
            <div className="px-2 py-8 text-center text-muted">
              {paused && heldCount > 0 ? "已暂停。点右上的「继续」，攒着的消息就显示出来" : sub ? "等待消息…" : "订阅后，收到的消息会显示在这里（新的在上面）"}
            </div>
          )}
        </div>

        <div className="mt-3 flex items-center gap-2">
          <span className="shrink-0 text-muted">发布</span>
          <span className="w-44">
            <TextInput value={pubChannel} placeholder="频道" onChange={(e) => setPubChannel(e.target.value)} />
          </span>
          <span className="flex-1">
            <TextInput
              value={pubMessage}
              placeholder="消息内容"
              onChange={(e) => setPubMessage(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  void publish();
                }
              }}
            />
          </span>
          <Button onClick={() => void publish()}>
            <Send size={12} /> 发送
          </Button>
        </div>
        {pubResult && (
          <div className="mt-1 text-[11px] text-muted" data-pubsub-result>
            {pubResult}
          </div>
        )}
      </div>
      {decode && <DecodeDialog raw={decode.payload} title={`${decode.channel} · ${fmtTime(decode.timeMs)}`} onClose={() => setDecode(null)} />}
    </Modal>
  );
}
