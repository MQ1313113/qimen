import * as Dialog from "@radix-ui/react-dialog";
import { useMemo, useState } from "react";

import { KindIcon } from "../../components/ui";
import { ENV_CLASS, ENV_LABEL, KINDS } from "../../lib/kinds";
import { useConnections } from "../../stores/connections";
import { useTabs } from "../../stores/tabs";

/** ⌘K / Ctrl+K 快速打开：模糊匹配名称、主机、用户、类型、分组 */
export function QuickOpen({ open, onClose, onOpened }: { open: boolean; onClose: () => void; onOpened?: () => void }) {
  const { connections, groups } = useConnections();
  const openTab = useTabs((s) => s.open);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);

  const groupName = useMemo(() => new Map(groups.map((g) => [g.id, g.name])), [groups]);
  const results = useMemo(() => {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    return connections
      .filter((c) => {
        const hay = [c.name, c.host, c.username, KINDS[c.kind].label, c.groupId ? groupName.get(c.groupId) : ""]
          .join(" ")
          .toLowerCase();
        return terms.every((t) => hay.includes(t));
      })
      .slice(0, 50);
  }, [connections, groupName, query]);

  const choose = (i: number) => {
    const c = results[i];
    if (!c) return;
    openTab(c.id);
    onOpened?.();
    close();
  };
  const close = () => {
    setQuery("");
    setIndex(0);
    onClose();
  };

  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && close()}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 bg-black/20" />
        <Dialog.Content
          className="fixed top-[15%] left-1/2 w-[560px] -translate-x-1/2 overflow-hidden rounded-lg border border-line bg-bg shadow-2xl outline-none"
          aria-describedby={undefined}
        >
          <Dialog.Title className="sr-only">快速打开连接</Dialog.Title>
          <input
            autoFocus
            value={query}
            spellCheck={false}
            placeholder="输入连接名称、主机、类型或分组…"
            onChange={(e) => {
              setQuery(e.target.value);
              setIndex(0);
            }}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown") {
                e.preventDefault();
                setIndex((i) => Math.min(i + 1, results.length - 1));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setIndex((i) => Math.max(i - 1, 0));
              } else if (e.key === "Enter") {
                e.preventDefault();
                choose(index);
              }
            }}
            className="h-11 w-full border-b border-line bg-bg px-4 text-[14px] outline-none"
          />
          <div className="max-h-[360px] overflow-y-auto py-1">
            {results.length === 0 && <div className="px-4 py-3 text-[12px] text-muted">没有匹配的连接</div>}
            {results.map((c, i) => (
              <div
                key={c.id}
                onMouseMove={() => setIndex(i)}
                onClick={() => choose(i)}
                className={`flex h-8 items-center gap-2 px-4 text-[13px] ${i === index ? "bg-selected" : ""}`}
              >
                <KindIcon kind={c.kind} />
                <span className="truncate">{c.name}</span>
                <span className="truncate text-[12px] text-muted">
                  {c.username ? `${c.username}@` : ""}
                  {c.host}
                </span>
                {c.env === "prod" && (
                  <span className={`ml-auto shrink-0 rounded px-1 text-[10px] text-white ${ENV_CLASS[c.env]}`}>{ENV_LABEL[c.env]}</span>
                )}
              </div>
            ))}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
