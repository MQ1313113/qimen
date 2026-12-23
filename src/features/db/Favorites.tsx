// 查询收藏：把编辑器里的 SQL 起个名字存下来（按连接保存在本机配置库），以后从收藏夹一点就取回。
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { Star, Trash2 } from "lucide-react";
import { useState } from "react";

import { Button, ConfirmDialog, Field, Modal, TextInput } from "../../components/ui";
import { dbApi, errorMessage, type DbFavorite } from "../../lib/ipc";

export function Favorites({
  connId,
  getSql,
  onLoad,
  onSaved,
  onCloseFocus,
}: {
  connId: string;
  /** 取编辑器当前的全部内容 */
  getSql: () => string;
  onLoad: (sql: string) => void;
  /** 收藏成了：这段 SQL 已经存下来了 */
  onSaved?: (sql: string) => void;
  /** 收藏夹的菜单关掉之后把键盘交给谁（编辑器）；不给就照默认回到按钮上 */
  onCloseFocus?: () => void;
}) {
  const [list, setList] = useState<DbFavorite[]>([]);
  const [open, setOpen] = useState(false);
  /** 要删的那一条：先问一句（删掉就找不回来了，原来一点就删） */
  const [deleting, setDeleting] = useState<DbFavorite | null>(null);
  const [saving, setSaving] = useState<{ sql: string; name: string; busy?: boolean; error?: string } | null>(null);

  const load = () =>
    dbApi
      .favorites(connId)
      .then(setList)
      .catch(() => setList([]));

  const startSave = async () => {
    const sql = getSql();
    // 先拿到现有的收藏，才能提示「同名会覆盖」
    await load();
    setSaving({ sql, name: "", error: sql.trim() ? undefined : "编辑器是空的，没有可收藏的 SQL" });
  };

  const existing = saving ? list.find((f) => f.name === saving.name.trim()) : undefined;
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!saving || !saving.name.trim() || !saving.sql.trim()) return;
    setSaving({ ...saving, busy: true, error: undefined });
    try {
      await dbApi.favoriteSave(connId, saving.name.trim(), saving.sql, !!existing);
      onSaved?.(saving.sql);
      setSaving(null);
    } catch (err) {
      setSaving((s) => (s ? { ...s, busy: false, error: errorMessage(err) } : s));
    }
  };

  return (
    <>
      <button className="rounded p-1 text-muted hover:bg-hover" title="收藏当前 SQL" aria-label="收藏当前 SQL" onClick={() => void startSave()}>
        <Star size={14} />
      </button>
      <DropdownMenu.Root
        open={open}
        onOpenChange={(o) => {
          setOpen(o);
          if (o) void load();
        }}
      >
        <DropdownMenu.Trigger asChild>
          <button className="rounded px-1.5 py-0.5 text-[11px] text-muted hover:bg-hover">收藏夹</button>
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content
            align="end"
            className="max-h-[360px] w-[420px] overflow-auto rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg"
            data-favorites
            onCloseAutoFocus={(e) => {
              if (!onCloseFocus) return;
              e.preventDefault();
              onCloseFocus();
            }}
          >
            {list.length === 0 && <div className="px-2 py-1 text-muted">还没有收藏。写好 SQL 后点旁边的星标保存。</div>}
            {list.map((f) => (
              <DropdownMenu.Item
                key={f.id}
                className="group flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white"
                onSelect={() => onLoad(f.sql)}
              >
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-medium">{f.name}</span>
                  <span className="block truncate font-mono text-[11px] opacity-70">{f.sql.replace(/\s+/g, " ")}</span>
                </span>
                <button
                  className="shrink-0 rounded p-1 opacity-60 hover:bg-black/10 hover:opacity-100"
                  title={`删除收藏「${f.name}」`}
                  aria-label={`删除收藏「${f.name}」`}
                  // 点删除不触发「载入」，菜单也保持打开
                  onPointerDown={(e) => e.stopPropagation()}
                  onPointerUp={(e) => e.stopPropagation()}
                  onClick={(e) => {
                    e.stopPropagation();
                    e.preventDefault();
                    setOpen(false);
                    setDeleting(f);
                  }}
                >
                  <Trash2 size={12} />
                </button>
              </DropdownMenu.Item>
            ))}
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>

      {deleting && (
        <ConfirmDialog
          open
          title="删除收藏"
          message={
            <>
              删除收藏「{deleting.name}」？删掉就找不回来了。
              <pre className="mt-2 max-h-32 overflow-auto rounded bg-panel p-2 font-mono text-[11.5px] whitespace-pre-wrap break-all">{deleting.sql.trim()}</pre>
            </>
          }
          confirmText="删除"
          onClose={() => setDeleting(null)}
          onConfirm={async () => {
            await dbApi.favoriteDelete(connId, deleting.id);
          }}
        />
      )}
      {saving && (
        <Modal
          open
          onOpenChange={(o) => !o && !saving.busy && setSaving(null)}
          title="收藏查询"
          width={460}
          footer={
            <>
              <Button onClick={() => setSaving(null)}>取消</Button>
              <Button variant="primary" type="submit" form="favorite-form" disabled={saving.busy || !saving.name.trim() || !saving.sql.trim()}>
                {existing ? "覆盖" : "保存"}
              </Button>
            </>
          }
        >
          <form id="favorite-form" onSubmit={submit} className="text-[12px]">
            <Field label="名称" hint={existing ? "已经有同名的收藏，保存会覆盖它的内容" : undefined}>
              <TextInput autoFocus value={saving.name} placeholder="例如：每日订单统计" onChange={(e) => setSaving({ ...saving, name: e.target.value, error: saving.sql.trim() ? undefined : saving.error })} />
            </Field>
            <pre className="selectable max-h-40 overflow-auto rounded border border-line bg-panel p-2 font-mono text-[11.5px] whitespace-pre-wrap break-all">{saving.sql.trim() || "（空）"}</pre>
            {saving.error && <div className="mt-2 text-danger">{saving.error}</div>}
          </form>
        </Modal>
      )}
    </>
  );
}
