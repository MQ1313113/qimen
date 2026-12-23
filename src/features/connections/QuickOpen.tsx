import * as Dialog from "@radix-ui/react-dialog";
import { useMemo, useRef, useState } from "react";

import { KindIcon } from "../../components/ui";
import { ENV_CLASS, ENV_LABEL, KINDS } from "../../lib/kinds";
import { recentConnections } from "../../lib/recent";
import { useConnections } from "../../stores/connections";
import { useTabs } from "../../stores/tabs";
import { groupPath } from "./ConnectionDialog";

/** 一次最多列这么多；再多的说一声，让用户接着输入缩小范围 */
const MAX = 50;

/** ⌘K / Ctrl+K 快速打开：模糊匹配名称、主机、用户、类型、分组 */
export function QuickOpen({ open, onClose, onOpened }: { open: boolean; onClose: () => void; onOpened?: () => void }) {
  const { connections, groups } = useConnections();
  const openTab = useTabs((s) => s.open);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);

  /** 分组连同上级的名字（「生产 / 订单」）：搜得到，也显示在每一行的末尾——两个分组里各有一个 web-01 时才分得清 */
  const paths = useMemo(() => new Map(groups.map((g) => [g.id, groupPath(groups, g.id)])), [groups]);
  const { results, more } = useMemo(() => {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    // 最近打开过的排在前面（新的在前），别的照原来的顺序。
    // 原来不输入时列的是库里的顺序（各分组的第 1 条、各分组的第 2 条…），常用的那几个不一定在里面
    const rank = new Map((open ? recentConnections() : []).map((id, i) => [id, i]));
    const order = (id: string) => rank.get(id) ?? MAX * 1000;
    const all = connections
      .filter((c) => {
        // 部署服务器不在快速打开里出现（只在部署页面按项目配置、选用）
        if (c.deployProject != null) return false;
        const hay = [c.name, c.host, c.username, KINDS[c.kind].label, c.groupId ? paths.get(c.groupId) : ""].join(" ").toLowerCase();
        return terms.every((t) => hay.includes(t));
      })
      .sort((a, b) => order(a.id) - order(b.id));
    return { results: all.slice(0, MAX), more: Math.max(0, all.length - MAX) };
  }, [connections, paths, query, open]);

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
  /** 用键盘换了一行：让它滚到看得见的地方（原来结果多于一屏时，高亮的那一行会跑到看不见的地方去） */
  const move = (to: number) => {
    setIndex(to);
    requestAnimationFrame(() => listRef.current?.querySelector('[data-active="true"]')?.scrollIntoView({ block: "nearest" }));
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
              // 输入法正在选字：这一下回车 / 方向键是给输入法的，不是打开连接
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === "ArrowDown") {
                e.preventDefault();
                move(Math.min(index + 1, results.length - 1));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                move(Math.max(index - 1, 0));
              } else if (e.key === "Enter") {
                e.preventDefault();
                choose(index);
              }
            }}
            className="h-11 w-full border-b border-line bg-bg px-4 text-[14px] outline-none"
          />
          <div ref={listRef} className="max-h-[360px] overflow-y-auto py-1" data-quick-list>
            {results.length === 0 && <div className="px-4 py-3 text-[12px] text-muted">没有匹配的连接</div>}
            {results.map((c, i) => (
              <div
                key={c.id}
                data-active={i === index}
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
                <span className="ml-auto max-w-[40%] shrink-0 truncate text-[11px] text-muted" data-quick-group>
                  {c.groupId ? paths.get(c.groupId) : ""}
                </span>
                {c.env === "prod" && <span className={`shrink-0 rounded px-1 text-[10px] text-white ${ENV_CLASS[c.env]}`}>{ENV_LABEL[c.env]}</span>}
              </div>
            ))}
            {more > 0 && (
              <div className="px-4 py-1.5 text-[11px] text-muted" data-quick-more>
                还有 {more} 个没列出来，接着输入缩小范围
              </div>
            )}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
