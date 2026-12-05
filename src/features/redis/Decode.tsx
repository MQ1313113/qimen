// 值解码查看：把 gzip / MsgPack / Java 序列化 / 二进制这类不能直接读的值变成能读的文本。
// 解码在后端做（纯计算，不访问服务器，也不改数据），这里只负责选格式和展示。
import { Copy } from "lucide-react";
import { useEffect, useState } from "react";

import { Button, Modal, Select } from "../../components/ui";
import { errorMessage, redisApi, type RedisDecoded, type RedisRawValue } from "../../lib/ipc";

const FORMATS = [
  { value: "auto", label: "自动识别" },
  { value: "json", label: "JSON" },
  { value: "msgpack", label: "MsgPack" },
  { value: "gzip", label: "gzip / zlib 解压" },
  { value: "java", label: "Java 序列化" },
  { value: "text", label: "按文本看" },
  { value: "hex", label: "十六进制" },
];

/** 界面上的单元格文本 → 原始值：`{"$binaryHex":"…"}` 这种文本还原成二进制，其余就是普通字符串 */
export function toRawValue(text: string): RedisRawValue {
  if (text.startsWith('{"$binaryHex"')) {
    try {
      const o = JSON.parse(text) as Record<string, unknown>;
      if (Object.keys(o).length === 1 && typeof o.$binaryHex === "string") return { $binaryHex: o.$binaryHex };
    } catch {
      // 不是我们生成的那种文本：当普通字符串
    }
  }
  return text;
}

export const isBinaryValue = (v: unknown): v is { $binaryHex: string } =>
  typeof v === "object" && v !== null && !Array.isArray(v) && typeof (v as { $binaryHex?: unknown }).$binaryHex === "string";

async function copyText(t: string) {
  const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
  await writeText(t).catch(() => {});
}

export function DecodeDialog({ raw, title, onClose }: { raw: RedisRawValue; title: string; onClose: () => void }) {
  const [format, setFormat] = useState("auto");
  // 结果带着它对应的格式回来；对不上就是「解码中」
  const [res, setRes] = useState<{ format: string; ok?: RedisDecoded; error?: string } | null>(null);

  useEffect(() => {
    let alive = true;
    redisApi
      .decode(raw, format)
      .then((ok) => alive && setRes({ format, ok }))
      .catch((e) => alive && setRes({ format, error: errorMessage(e) }));
    return () => {
      alive = false;
    };
  }, [raw, format]);

  const cur = res?.format === format ? res : null;
  const d = cur?.ok;
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={`解码查看 · ${title}`}
      width={760}
      footer={
        <>
          <Button disabled={!d} onClick={() => d && void copyText(d.text)}>
            <Copy size={13} /> 复制解码结果
          </Button>
          <Button variant="primary" onClick={onClose}>
            关闭
          </Button>
        </>
      }
    >
      <div className="text-[12px]" data-decode>
        <div className="mb-2 flex items-center gap-2">
          <span className="text-muted">解码方式</span>
          <span className="w-44">
            <Select value={format} onChange={setFormat} options={FORMATS} />
          </span>
          {d && (
            <span className="text-muted" data-decode-steps>
              {d.bytes.toLocaleString()} 字节
              {d.steps.length > 0 ? ` · ${d.steps.join(" → ")}` : d.kind === "hex" ? " · 认不出格式，按十六进制显示" : " · 普通文本"}
            </span>
          )}
        </div>
        {!cur && <div className="text-muted">解码中…</div>}
        {cur?.error && (
          <div className="rounded bg-red-500/10 px-2 py-1 text-danger" data-decode-error>
            {cur.error}
          </div>
        )}
        {d?.note && <div className="mb-2 rounded bg-amber-400/20 px-2 py-1 text-amber-800">{d.note}</div>}
        {d && <pre className={`selectable max-h-[56vh] overflow-auto rounded border border-line bg-panel p-2 font-mono text-[12px] ${d.kind === "hex" ? "whitespace-pre" : "whitespace-pre-wrap break-all"}`}>{d.text}</pre>}
        <div className="mt-2 text-[11px] text-muted">只是查看，不会改动服务器上的值。</div>
      </div>
    </Modal>
  );
}
