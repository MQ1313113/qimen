// 撰写栏：在终端下方写一条命令，发到当前窗格 / 当前标签的所有窗格 / 所有终端（学 Xshell 的撰写栏）；
// 也可以打开「同步键盘输入」（学 MobaXterm 的 MultiExec）。命令片段从这里取用和管理。
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { BookMarked, Pencil, Plus, Send, Trash2, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button, ConfirmDialog, Field, Modal, Select, TextInput } from "../../components/ui";
import { errorMessage, snippetApi, type Snippet } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useTabs } from "../../stores/tabs";
import { focusedPaneId, isConnected, panesInScope, sendToPanes, toWire, useBroadcast, type Scope } from "./broadcast";
import { FOCUS_TERMINAL } from "./TerminalView";


const SCOPES: { value: Scope; label: string }[] = [
  { value: "pane", label: "当前窗格" },
  { value: "tab", label: "当前标签的所有窗格" },
  { value: "all", label: "所有终端" },
];

/** 这些窗格里有几个连的是生产环境 */
function useProdCounter() {
  const connections = useConnections((s) => s.connections);
  const tabs = useTabs((s) => s.tabs);
  return (paneIds: string[]) => {
    const connOf = new Map<string, string | null>();
    for (const t of tabs) for (const p of Object.values(t.panes)) connOf.set(p.id, p.connId);
    return paneIds.filter((id) => connections.find((c) => c.id === connOf.get(id))?.env === "prod").length;
  };
}

export function ComposeBar() {
  // text：写了一半没发的命令放在 store 里——撰写栏关掉再打开还在（原来按一下 Esc、切一下标签就没了）
  const { scope, live, setScope, setLive, setOpen, draft: text, setDraft: setText, sent, noteSent } = useBroadcast();
  /** 正看着发过的第几条（↑ ↓ 翻）；null = 没在翻，框里是自己正在写的 */
  const [at, setAt] = useState<number | null>(null);
  /** 开始翻之前框里写了一半的那一条：翻回最下面时还回来 */
  const stash = useRef("");
  // 标签 / 窗格变化时重算「会发到几个终端」
  useTabs((s) => s.tabs);
  useTabs((s) => s.activeId);
  const prodCount = useProdCounter();
  const [note, setNote] = useState<{ text: string; bad?: boolean } | null>(null);
  const [confirm, setConfirm] = useState<{ title: string; message: string; run: () => void } | null>(null);
  const [snippets, setSnippets] = useState<Snippet[]>([]);
  const [manage, setManage] = useState<{ draft?: { id: number | null; name: string; content: string } } | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    input.current?.focus();
    // 撰写栏关掉（Esc、叉、快捷键）之后键盘回到终端：原来要再点一下终端才能接着打字
    return () => {
      window.dispatchEvent(new Event(FOCUS_TERMINAL));
    };
  }, []);

  const loadSnippets = () =>
    snippetApi
      .list()
      .then(setSnippets)
      .catch(() => setSnippets([]));

  const focused = focusedPaneId();
  const targets = focused ? panesInScope(scope, focused).filter(isConnected) : [];

  /** 发一段文字到当前范围；多个终端里有生产环境时先确认 */
  const send = (content: string, done?: () => void) => {
    if (!content.trim()) return;
    const pane = focusedPaneId();
    const ids = pane ? panesInScope(scope, pane).filter(isConnected) : [];
    if (ids.length === 0) return setNote({ text: "没有已连接的终端可以发送", bad: true });
    const run = () => {
      const n = sendToPanes(ids, toWire(content));
      setNote({ text: n === 1 ? "已发送到 1 个终端" : `已发送到 ${n} 个终端` });
      noteSent(content.trim());
      setAt(null);
      done?.();
    };
    const prod = prodCount(ids);
    if (ids.length > 1 && prod > 0) {
      setConfirm({ title: "发送到多个终端（含生产环境）", message: `这条命令会同时发到 ${ids.length} 个终端，其中 ${prod} 个是生产环境：\n\n${content.trim()}`, run });
    } else run();
  };

  const toggleLive = (on: boolean) => {
    if (!on) return setLive(false);
    const pane = focusedPaneId();
    const ids = pane ? panesInScope(scope, pane) : [];
    const prod = prodCount(ids);
    if (prod > 0) {
      setConfirm({ title: "同步键盘输入（含生产环境）", message: `打开后，你在任何一个终端里敲的每一个键都会同时发到范围内的 ${ids.length} 个终端，其中 ${prod} 个是生产环境。`, run: () => setLive(true) });
    } else setLive(true);
  };

  return (
    <div className={`flex shrink-0 items-start gap-2 border-t px-2 py-1.5 text-[12px] ${live ? "border-danger bg-danger/10" : "border-line bg-panel"}`} data-compose-bar>
      <span className="w-40 shrink-0">
        <Select
          value={scope}
          onChange={(v) => {
            setScope(v);
            // 上一次「已发送到 N 个终端」说的是旧范围，换了范围就不该再留着
            setNote(null);
          }}
          options={SCOPES}
        />
      </span>
      <DropdownMenu.Root onOpenChange={(o) => o && void loadSnippets()}>
        <DropdownMenu.Trigger asChild>
          <button className="flex h-7 shrink-0 items-center gap-1 rounded border border-line bg-bg px-2 hover:bg-hover" title="命令片段">
            <BookMarked size={13} /> 片段
          </button>
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content
            side="top"
            align="start"
            className="max-h-[360px] w-[420px] overflow-auto rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg"
            data-snippets
            // 菜单关掉后焦点默认回到「片段」按钮；这里改成回到输入框，选完片段可以直接回车发送
            onCloseAutoFocus={(e) => {
              e.preventDefault();
              input.current?.focus();
            }}
          >
            {snippets.length === 0 && <div className="px-2 py-1 text-muted">还没有片段。把常用的命令存成片段，以后点一下就能填进来。</div>}
            {snippets.map((s) => (
              <DropdownMenu.Item
                key={s.id}
                className="flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white"
                // 点一下只是填进输入框（看清楚再发）；右边的按钮才是直接发送
                onSelect={() => {
                  setText(s.content);
                  setNote(null);
                }}
              >
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-medium">{s.name}</span>
                  <span className="block truncate font-mono text-[11px] opacity-70">{s.content.replace(/\s+/g, " ")}</span>
                </span>
                <button
                  className="shrink-0 rounded p-1 opacity-70 hover:bg-black/10 hover:opacity-100"
                  title={`直接发送「${s.name}」`}
                  aria-label={`直接发送「${s.name}」`}
                  onPointerDown={(e) => e.stopPropagation()}
                  onPointerUp={(e) => e.stopPropagation()}
                  onClick={(e) => {
                    e.stopPropagation();
                    send(s.content);
                  }}
                >
                  <Send size={12} />
                </button>
              </DropdownMenu.Item>
            ))}
            <DropdownMenu.Separator className="my-1 h-px bg-line" />
            {text.trim() && (
              <DropdownMenu.Item className="cursor-default rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white" onSelect={() => setManage({ draft: { id: null, name: "", content: text } })}>
                把输入框里的内容存为片段…
              </DropdownMenu.Item>
            )}
            <DropdownMenu.Item className="cursor-default rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white" onSelect={() => setManage({})}>
              管理片段…
            </DropdownMenu.Item>
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>

      <div className="min-w-0 flex-1">
        <textarea
          ref={input}
          aria-label="要发送的命令"
          value={text}
          rows={Math.min(5, Math.max(1, text.split("\n").length))}
          spellCheck={false}
          placeholder="写一条命令，回车发送（Shift+回车换行，↑ 翻以前发过的）"
          className="block w-full resize-none rounded border border-line bg-bg px-2 py-1 font-mono text-[12px] leading-[18px] outline-none focus:border-accent"
          onChange={(e) => {
            setText(e.target.value);
            setNote(null);
            // 自己动手改了：不算在翻历史了
            setAt(null);
          }}
          onKeyDown={(e) => {
            const el = e.currentTarget;
            // 输入法正在组字时的回车是确认候选词，不是发送
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              send(text, () => setText(""));
            } else if (e.key === "Escape") {
              e.preventDefault();
              setOpen(false);
            } else if (e.key === "ArrowUp" && !e.nativeEvent.isComposing && !el.value.slice(0, el.selectionStart).includes("\n")) {
              // ↑：上一条发过的命令。光标在第一行时才翻（多行的命令里 ↑ 先是在行与行之间走）
              const cur = at ?? sent.length;
              if (cur === 0) return;
              e.preventDefault();
              if (at === null) stash.current = text;
              setAt(cur - 1);
              setText(sent[cur - 1]);
            } else if (e.key === "ArrowDown" && at !== null && !e.nativeEvent.isComposing && !el.value.slice(el.selectionEnd).includes("\n")) {
              // ↓：往回翻；翻过最后一条，回到刚才写了一半的那一条
              e.preventDefault();
              const next = at + 1 < sent.length ? at + 1 : null;
              setAt(next);
              setText(next === null ? stash.current : sent[next]);
            }
          }}
        />
        <div className={`mt-0.5 text-[11px] ${note?.bad ? "text-danger" : "text-muted"}`} data-compose-note>
          {note?.text ??
            (live
              ? `正在同步键盘输入：你在终端里敲的键会同时发到范围内的 ${focused ? panesInScope(scope, focused).filter(isConnected).length : 0} 个终端`
              : targets.length === 0
                ? "范围内没有已连接的终端"
                : `会发到 ${targets.length} 个终端`)}
        </div>
      </div>

      <Button variant="primary" disabled={!text.trim()} onClick={() => send(text, () => setText(""))}>
        <Send size={12} /> 发送
      </Button>
      <label className={`flex h-7 shrink-0 items-center gap-1 ${scope === "pane" ? "text-muted/60" : live ? "font-medium text-danger" : ""}`} title={scope === "pane" ? "范围是「当前窗格」时没有别的终端可以同步" : "打开后，在任何一个终端里敲的键都会同时发到范围内的其他终端"}>
        <input type="checkbox" checked={live} disabled={scope === "pane"} onChange={(e) => toggleLive(e.target.checked)} />
        同步键盘输入
      </label>
      <button className="h-7 shrink-0 rounded p-1 text-muted hover:bg-hover" title="关闭撰写栏（同步键盘输入会一起停止）" aria-label="关闭撰写栏" onClick={() => setOpen(false)}>
        <X size={14} />
      </button>

      {confirm && (
        <ConfirmDialog
          open
          title={confirm.title}
          message={<span className="whitespace-pre-wrap">{confirm.message}</span>}
          confirmText="继续"
          onClose={() => setConfirm(null)}
          onConfirm={async () => confirm.run()}
        />
      )}
      {manage && <SnippetManager initial={manage.draft} onClose={() => setManage(null)} />}
    </div>
  );
}

function SnippetManager({ initial, onClose }: { initial?: { id: number | null; name: string; content: string }; onClose: () => void }) {
  const [list, setList] = useState<Snippet[] | null>(null);
  const [draft, setDraft] = useState<{ id: number | null; name: string; content: string } | null>(initial ?? null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [removing, setRemoving] = useState<Snippet | null>(null);

  const load = () =>
    snippetApi
      .list()
      .then(setList)
      .catch((e) => setError(errorMessage(e)));
  useEffect(() => {
    void load();
  }, []);

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!draft) return;
    setBusy(true);
    setError(null);
    try {
      await snippetApi.save(draft.id, draft.name, draft.content);
      setDraft(null);
      await load();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="命令片段"
      width={620}
      footer={
        draft ? (
          <>
            <Button onClick={() => setDraft(null)}>取消</Button>
            <Button variant="primary" type="submit" form="snippet-form" disabled={busy || !draft.name.trim() || !draft.content.trim()}>
              保存
            </Button>
          </>
        ) : (
          <>
            <Button onClick={() => setDraft({ id: null, name: "", content: "" })}>
              <Plus size={13} /> 新建片段
            </Button>
            <Button variant="primary" onClick={onClose}>
              完成
            </Button>
          </>
        )
      }
    >
      <div className="text-[12px]" data-snippet-manager>
        {error && <div className="mb-2 rounded bg-red-500/10 px-2 py-1 text-danger">{error}</div>}
        {draft ? (
          <form id="snippet-form" onSubmit={save}>
            <Field label="名称">
              <TextInput autoFocus value={draft.name} placeholder="例如：看磁盘占用" onChange={(e) => setDraft({ ...draft, name: e.target.value })} />
            </Field>
            <Field label="内容" hint="可以写多行；发送时每行后面跟一个回车，逐行执行">
              <textarea
                aria-label="片段内容"
                value={draft.content}
                rows={8}
                spellCheck={false}
                className="w-full resize-none rounded border border-line bg-bg px-2 py-1 font-mono text-[12px] outline-none focus:border-accent"
                onChange={(e) => setDraft({ ...draft, content: e.target.value })}
              />
            </Field>
          </form>
        ) : (
          <>
            {!list && <div className="text-muted">读取中…</div>}
            {list?.length === 0 && <div className="py-4 text-center text-muted">还没有片段</div>}
            <div className="flex max-h-[50vh] flex-col overflow-auto">
              {list?.map((s) => (
                <div key={s.id} className="flex items-center gap-2 border-b border-line/60 py-1.5" data-snippet={s.name}>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate font-medium">{s.name}</span>
                    <span className="block truncate font-mono text-[11px] text-muted">{s.content.replace(/\s+/g, " ")}</span>
                  </span>
                  <button className="rounded p-1 text-muted hover:bg-hover" title={`编辑「${s.name}」`} aria-label={`编辑「${s.name}」`} onClick={() => setDraft({ id: s.id, name: s.name, content: s.content })}>
                    <Pencil size={13} />
                  </button>
                  <button
                    className="rounded p-1 text-muted hover:bg-hover hover:text-danger"
                    title={`删除「${s.name}」`}
                    aria-label={`删除「${s.name}」`}
                    // 删了找不回来：先问一句（原来点一下就没了）
                    onClick={() => setRemoving(s)}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
              ))}
            </div>
          </>
        )}
      </div>
      {removing && (
        <ConfirmDialog
          open
          title="删除片段"
          message={
            <>
              删除片段「{removing.name}」？删了找不回来。
              <pre className="selectable mt-2 max-h-32 overflow-auto rounded bg-panel p-2 font-mono text-[11px] break-all whitespace-pre-wrap">{removing.content}</pre>
            </>
          }
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            await snippetApi.remove(removing.id);
            await load();
          }}
        />
      )}
    </Modal>
  );
}
