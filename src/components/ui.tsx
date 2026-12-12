// 通用界面组件：对话框、表单控件、按钮、类型图标。
import * as Dialog from "@radix-ui/react-dialog";
import { X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";

import { errorMessage, type ConnectionKind } from "../lib/ipc";
import { KINDS } from "../lib/kinds";

export function Modal(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  width?: number;
  children: ReactNode;
  footer?: ReactNode;
}) {
  return (
    <Dialog.Root open={props.open} onOpenChange={props.onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 bg-black/30" />
        <Dialog.Content
          className="fixed top-1/2 left-1/2 flex max-h-[85vh] -translate-x-1/2 -translate-y-1/2 flex-col rounded-lg border border-line bg-bg shadow-2xl outline-none"
          style={{ width: props.width ?? 440 }}
          aria-describedby={undefined}
          // 点对话框外面不关：手滑点到旁边的灰色区域，填了半天的表单就没了。要关用右上角的叉、「取消」或者 Esc
          onInteractOutside={(e) => e.preventDefault()}
        >
          <div className="flex items-center justify-between border-b border-line px-4 py-2.5">
            <Dialog.Title className="text-[13px] font-semibold">{props.title}</Dialog.Title>
            <Dialog.Close className="rounded p-1 text-muted hover:bg-hover" aria-label="关闭">
              <X size={14} />
            </Dialog.Close>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3">{props.children}</div>
          {props.footer && <div className="flex justify-end gap-2 border-t border-line px-4 py-2.5">{props.footer}</div>}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export function Button(props: {
  children: ReactNode;
  onClick?: () => void;
  variant?: "primary" | "default" | "danger";
  type?: "button" | "submit";
  disabled?: boolean;
  form?: string;
}) {
  const v = props.variant ?? "default";
  const cls =
    v === "primary"
      ? "bg-accent text-white hover:opacity-90"
      : v === "danger"
        ? "bg-danger text-white hover:opacity-90"
        : "border border-line bg-panel hover:bg-hover";
  return (
    <button
      type={props.type ?? "button"}
      form={props.form}
      disabled={props.disabled}
      onClick={props.onClick}
      className={`inline-flex h-7 shrink-0 items-center justify-center gap-1 rounded px-3 text-[12px] whitespace-nowrap disabled:opacity-50 ${cls}`}
    >
      {props.children}
    </button>
  );
}

/** 表单行：左侧标签、右侧控件 */
export function Field(props: { label: string; children: ReactNode; hint?: string }) {
  return (
    <label className="mb-2.5 grid grid-cols-[96px_1fr] items-start gap-2">
      <span className="pt-1.5 text-right text-[12px] text-muted">{props.label}</span>
      <span className="flex flex-col gap-1">
        {props.children}
        {props.hint && <span className="text-[11px] text-muted">{props.hint}</span>}
      </span>
    </label>
  );
}

const inputCls =
  "h-7 w-full rounded border border-line bg-bg px-2 text-[12px] outline-none focus:border-accent disabled:opacity-60";

export function TextInput(props: React.InputHTMLAttributes<HTMLInputElement>) {
  return <input spellCheck={false} autoCorrect="off" autoCapitalize="off" {...props} className={inputCls} />;
}

/** 路径输入框 + 「浏览…」按钮（系统文件选择框）。也可以直接粘贴路径。 */
export function FileInput(props: {
  value: string;
  onChange: (path: string) => void;
  placeholder?: string;
  /** 打开对话框时的初始目录，支持 ~ 开头 */
  defaultDir?: string;
  filters?: { name: string; extensions: string[] }[];
  title?: string;
  /** 输入框的无障碍名称（表单里用 label 包着时可以不给） */
  label?: string;
}) {
  const browse = async () => {
    const [{ open }, { homeDir, join }] = await Promise.all([
      import("@tauri-apps/plugin-dialog"),
      import("@tauri-apps/api/path"),
    ]);
    // 已有路径时从其所在目录打开，否则用默认目录
    let defaultPath: string | undefined = props.value || props.defaultDir;
    if (defaultPath?.startsWith("~")) defaultPath = await join(await homeDir(), defaultPath.slice(1));
    const picked = await open({
      title: props.title,
      multiple: false,
      directory: false,
      defaultPath,
      filters: props.filters,
    }).catch(() => null);
    if (typeof picked === "string") props.onChange(picked);
  };
  return (
    <span className="flex gap-2">
      <TextInput aria-label={props.label} value={props.value} onChange={(e) => props.onChange(e.target.value)} placeholder={props.placeholder} />
      <Button onClick={browse}>浏览…</Button>
    </span>
  );
}

export function Select<T extends string>(props: {
  value: T;
  onChange: (v: T) => void;
  options: readonly { value: T; label: string; disabled?: boolean }[];
  disabled?: boolean;
}) {
  return (
    <select
      className={inputCls}
      value={props.value}
      disabled={props.disabled}
      onChange={(e) => props.onChange(e.target.value as T)}
    >
      {props.options.map((o) => (
        <option key={o.value} value={o.value} disabled={o.disabled}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

export function Checkbox(props: { checked: boolean; onChange: (v: boolean) => void; label: string }) {
  // label 元素：点文字也能切换，且辅助技术 / 测试能按文字找到它
  return (
    <label className="flex h-7 items-center gap-1.5 text-[12px]">
      <input type="checkbox" checked={props.checked} onChange={(e) => props.onChange(e.target.checked)} />
      {props.label}
    </label>
  );
}

export function KindIcon({ kind, size = 16 }: { kind: ConnectionKind; size?: number }) {
  const m = KINDS[kind];
  return (
    <span
      className="inline-flex shrink-0 items-center justify-center rounded-[3px] font-mono font-bold text-white"
      style={{ width: size, height: size, background: m.color, fontSize: size * 0.48, lineHeight: 1 }}
      title={m.label}
    >
      {m.badge}
    </span>
  );
}

/** 表单顶部的报错。一出现就把自己滚进视野：表单很长时用户多半在下面点的「保存」，不滚回来看不到 */
export function FormError({ children, className }: { children: ReactNode; className?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    ref.current?.scrollIntoView({ block: "start", behavior: "auto" });
  }, [children]);
  return (
    <div ref={ref} className={`rounded bg-red-500/10 px-2 py-1.5 whitespace-pre-wrap text-danger ${className ?? "mb-3"}`} role="alert">
      {children}
    </div>
  );
}

/** 单行输入对话框（新建/重命名分组） */
export function PromptDialog(props: {
  open: boolean;
  title: string;
  label: string;
  initial?: string;
  onClose: () => void;
  onSubmit: (value: string) => Promise<void>;
}) {
  const [value, setValue] = useState(props.initial ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!value.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await props.onSubmit(value.trim());
      props.onClose();
    } catch (err) {
      // 没做成：对话框留着，原因就显示在这里（原来只有状态栏里一行字，还被对话框的遮罩盖着）
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal
      open={props.open}
      onOpenChange={(o) => !o && props.onClose()}
      title={props.title}
      width={360}
      footer={
        <>
          <Button onClick={props.onClose}>取消</Button>
          <Button variant="primary" type="submit" form="prompt-form" disabled={busy || !value.trim()}>
            确定
          </Button>
        </>
      }
    >
      <form id="prompt-form" onSubmit={submit}>
        {error && <FormError className="mb-3 text-[12px]">{error}</FormError>}
        <Field label={props.label}>
          <TextInput autoFocus value={value} onChange={(e) => setValue(e.target.value)} />
        </Field>
      </form>
    </Modal>
  );
}

export function ConfirmDialog(props: {
  open: boolean;
  title: string;
  message: ReactNode;
  confirmText?: string;
  onClose: () => void;
  onConfirm: () => Promise<void>;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <Modal
      open={props.open}
      onOpenChange={(o) => !o && props.onClose()}
      title={props.title}
      width={380}
      footer={
        <>
          <Button onClick={props.onClose}>取消</Button>
          <Button
            variant="danger"
            disabled={busy}
            onClick={async () => {
              setBusy(true);
              setError(null);
              try {
                await props.onConfirm();
                props.onClose();
              } catch (err) {
                // 没做成：对话框留着，原因就显示在这里
                setError(errorMessage(err));
              } finally {
                setBusy(false);
              }
            }}
          >
            {props.confirmText ?? "删除"}
          </Button>
        </>
      }
    >
      <div className="py-1 text-[12px] leading-relaxed">{props.message}</div>
      {error && <FormError className="mt-2 text-[12px]">{error}</FormError>}
    </Modal>
  );
}
