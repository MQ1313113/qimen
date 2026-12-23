// 「工具」分组里的「全部」：每个工具一张卡片，最后一张是待集成的占位。
import { ArrowRight, Plus } from "lucide-react";

import { TOOLS, type Workspace } from "./WorkspaceNav";

export function ToolsHome({ sidebarWidth, switcher, onOpen }: { sidebarWidth: number; switcher: React.ReactNode; onOpen: (w: Workspace) => void }) {
  return (
    <div className="flex h-full bg-bg text-[12px]" data-tools-home>
      <aside className="flex shrink-0 flex-col border-r border-line bg-panel" style={{ width: sidebarWidth }}>
        {switcher}
        <div className="flex flex-col gap-0.5 p-1.5">
          {TOOLS.map((t) => (
            <button key={t.id} className="flex w-full items-start gap-2 rounded px-2 py-2 text-left text-muted hover:bg-hover hover:text-fg" onClick={() => onOpen(t.id)}>
              <t.icon size={15} className="mt-px shrink-0" />
              <span className="min-w-0">
                <span className="block text-[12px] font-medium text-fg">{t.label}</span>
                <span className="block text-[11px] leading-snug">{t.hint}</span>
              </span>
            </button>
          ))}
        </div>
        <div className="mt-auto p-2 text-[11px] leading-snug text-muted">工具在后台跑的时候（烧录、压测）切到别处也不会停</div>
      </aside>
      <div className="min-w-0 flex-1 overflow-auto">
        <div className="mx-auto max-w-[880px] px-8 py-8">
          <h1 className="text-[18px] font-semibold">工具箱</h1>
          <p className="mt-1 text-muted">和服务器无关的日常工具。点卡片打开，也可以直接用上面的页签切换。</p>
          <div className="mt-6 grid grid-cols-[repeat(auto-fill,minmax(240px,1fr))] gap-3">
            {TOOLS.map((t) => (
              <button
                key={t.id}
                className="group flex flex-col rounded-lg border border-line bg-panel p-4 text-left transition-colors hover:border-accent/60 hover:bg-hover"
                data-tool-card={t.id}
                onClick={() => onOpen(t.id)}
              >
                <span className="flex items-center gap-2">
                  <span className="flex h-8 w-8 items-center justify-center rounded-md bg-accent/10 text-accent">
                    <t.icon size={17} />
                  </span>
                  <span className="text-[14px] font-medium">{t.label}</span>
                  <ArrowRight size={14} className="ml-auto text-muted opacity-0 transition-opacity group-hover:opacity-100" />
                </span>
                <span className="mt-2 text-muted">{t.hint}</span>
                <ul className="mt-3 space-y-1 text-[11px] text-muted">
                  {t.detail.map((d) => (
                    <li key={d} className="flex gap-1.5">
                      <span className="mt-[5px] h-1 w-1 shrink-0 rounded-full bg-muted/60" />
                      {d}
                    </li>
                  ))}
                </ul>
              </button>
            ))}
            <div className="flex flex-col items-center justify-center rounded-lg border border-dashed border-line p-4 text-center text-muted" data-tool-card="pending">
              <Plus size={18} />
              <span className="mt-2 text-[13px]">更多工具</span>
              <span className="mt-1 text-[11px]">待集成</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
