// 通用界面组件：对话框、表单控件、按钮、类型图标。
import * as Dialog from "@radix-ui/react-dialog";
import { Loader2, X } from "lucide-react";
import { useEffect, useRef, useState, type ComponentProps, type ReactNode } from "react";

import { errorMessage, type ConnectionKind } from "../lib/ipc";
import { KINDS } from "../lib/kinds";

/**
 * 对话框打开前焦点在哪儿：关掉之后还回去（键盘用户不会一下子掉到页面开头）。
 * 从右键菜单 / 下拉菜单里点开的：菜单里的那一项已经没了，换成找打开菜单的那个按钮（菜单的 id 在触发按钮的 aria-controls 上）。
 * 找不到就返回 null（关掉之后焦点不动，和原来一样）
 */
// Safari / WKWebView 里用鼠标点按钮不会让它拿到焦点（activeElement 还是 body）——记下最后按下的可交互元素，
// 打开对话框时焦点不在任何元素上就拿它当「打开它的那个」
let lastPointerTarget: HTMLElement | null = null;
if (typeof document !== "undefined") {
  document.addEventListener(
    "pointerdown",
    (e) => {
      const t = e.target as HTMLElement | null;
      lastPointerTarget = t?.closest<HTMLElement>("button, a, [role='tab'], [role='treeitem'], [role='button'], [role='menuitem']") ?? null;
    },
    true,
  );
}

export function openerOfActive(): HTMLElement | null {
  let el = document.activeElement as HTMLElement | null;
  if ((!el || el === document.body) && lastPointerTarget?.isConnected) el = lastPointerTarget;
  if (!el || el === document.body) return null;
  const menu = el.closest<HTMLElement>('[role="menu"], [role="listbox"]');
  if (menu?.id) {
    const trigger = document.querySelector<HTMLElement>(`[aria-controls="${CSS.escape(menu.id)}"]`);
    if (trigger) el = trigger;
  }
  return el;
}

export function Modal(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  width?: number;
  children: ReactNode;
  footer?: ReactNode;
  /**
   * 要填不少东西的表单用：里面的东西动过之后，按 Esc 不直接关，先提示一句，再按一次才关
   * （点「取消」、右上角的叉是明摆着要关，不拦）。没动过的照旧一按就关
   */
  confirmDiscard?: boolean;
  /**
   * 给了这句话：按 Esc 不直接关，先把这句话显示出来，再按一次才关。给「关掉就会停掉什么」的窗口用
   * （发布 / 订阅：关掉 = 停止订阅、收到的消息也没了）。不用的时候传 null
   */
  escGuard?: string | null;
  /**
   * 关掉之后把焦点还给打开它之前的那个元素（默认还）。
   * 连接提示（密码 / 指纹 / 键盘交互）传 false：关掉之后是终端自己把焦点接回去（TerminalView 的 hadPrompt），
   * 还回去反而会落到「快速连接」的输入框上——踩过的坑，别再改回默认的
   */
  restoreFocus?: boolean;
}) {
  const opener = useRef<HTMLElement | null>(null);
  // 里面的输入框、下拉框、勾选框有没有动过
  const [touched, setTouched] = useState(false);
  // 已经提示过一次「再按一次 Esc 才关」：提示的那句话
  const [armed, setArmed] = useState<string | null>(null);
  useEffect(() => {
    if (!armed) return;
    const t = setTimeout(() => setArmed(null), 4000);
    return () => clearTimeout(t);
  }, [armed]);
  return (
    <Dialog.Root open={props.open} onOpenChange={props.onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 bg-black/30" />
        <Dialog.Content
          className="fixed top-1/2 left-1/2 flex max-h-[85vh] -translate-x-1/2 -translate-y-1/2 flex-col rounded-lg border border-line bg-bg shadow-2xl outline-none"
          style={{ width: props.width ?? 440 }}
          aria-describedby={undefined}
          // 趁焦点还没被移进对话框，记下打开前的焦点
          onOpenAutoFocus={() => {
            opener.current = openerOfActive();
          }}
          onCloseAutoFocus={(e) => {
            if (props.restoreFocus === false) return;
            e.preventDefault();
            const el = opener.current;
            opener.current = null;
            if (el && el.isConnected && !(el as HTMLButtonElement).disabled) el.focus({ preventScroll: true });
          }}
          // 点对话框外面不关：手滑点到旁边的灰色区域，填了半天的表单就没了。要关用右上角的叉、「取消」或者 Esc
          onInteractOutside={(e) => e.preventDefault()}
          onEscapeKeyDown={(e) => {
            // 输入法正在选字：这一下 Esc 是不要候选词，不是要关对话框
            if (e.isComposing || e.keyCode === 229) {
              e.preventDefault();
              return;
            }
            const guard = props.escGuard || (props.confirmDiscard && touched ? "填的内容还没保存。再按一次 Esc 就放弃并关闭；接着填的话不用管这句话" : null);
            if (guard && !armed) {
              e.preventDefault();
              setArmed(guard);
            }
          }}
        >
          <div className="flex items-center justify-between border-b border-line px-4 py-2.5">
            <Dialog.Title className="text-[13px] font-semibold">{props.title}</Dialog.Title>
            <Dialog.Close className="rounded p-1 text-muted hover:bg-hover" aria-label="关闭">
              <X size={14} />
            </Dialog.Close>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3" onChange={props.confirmDiscard ? () => setTouched(true) : undefined}>
            {props.children}
          </div>
          {armed && (
            <div className="border-t border-line bg-amber-500/15 px-4 py-1.5 text-[12px] text-amber-700" role="status" data-close-armed>
              {armed}
            </div>
          )}
          {props.footer && <div className="flex justify-end gap-2 border-t border-line px-4 py-2.5">{props.footer}</div>}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export function Button(props: {
  children: ReactNode;
  onClick?: () => void;
  /** danger-outline：红字红边框——「这个要小心」，但不像实心红那样抢眼（一排按钮里有好几个时用它） */
  variant?: "primary" | "default" | "danger" | "danger-outline";
  type?: "button" | "submit";
  disabled?: boolean;
  form?: string;
  /** 悬停说明（全局的 TooltipLayer 显示） */
  title?: string;
  /** 正在做（提交中）：显示转圈、不能重复点，按钮上的字照旧（测试按字找得到） */
  loading?: boolean;
  /** 给测试定位用的 data-* 属性（会原样放到 <button> 上） */
  [key: `data-${string}`]: string | undefined;
}) {
  const v = props.variant ?? "default";
  const cls =
    v === "primary"
      ? "bg-accent text-white hover:opacity-90"
      : v === "danger"
        ? "bg-danger text-white hover:opacity-90"
        : v === "danger-outline"
          ? "border border-danger/50 bg-panel text-danger hover:bg-danger/10"
          : "border border-line bg-panel hover:bg-hover";
  return (
    <button
      type={props.type ?? "button"}
      form={props.form}
      disabled={props.disabled || props.loading}
      aria-busy={props.loading || undefined}
      onClick={props.onClick}
      title={props.title}
      {...Object.fromEntries(Object.entries(props).filter(([k]) => k.startsWith("data-")))}
      className={`inline-flex h-7 shrink-0 items-center justify-center gap-1 rounded px-3 text-[12px] whitespace-nowrap disabled:opacity-50 ${cls}`}
    >
      {props.loading && <Loader2 size={12} className="animate-spin" aria-hidden />}
      {props.children}
    </button>
  );
}

/** 表单行：左侧标签、右侧控件 */
/**
 * 说明文字：默认最多两行，再长就折叠起来，底下给「展开全部」——说明里常有关键的话，藏起来不合适，但一条条全铺开会把表单撑得很长。
 * 两行放得下就没有按钮。
 */
export function Hint(props: { text: string; className?: string }) {
  const [open, setOpen] = useState(false);
  const [long, setLong] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const check = () => {
      // 折行不用 line-clamp：WebKit 里它把 scrollHeight 也一起截成两行高，量不出全文；Tailwind 的 .block 还会把它的 display 顶掉。
      // 改成 max-height + overflow-hidden（两行 = 2 × leading-relaxed 1.625 = 3.25em），scrollHeight 始终是全文的高度。
      const cs = getComputedStyle(el);
      const lh = parseFloat(cs.lineHeight) || parseFloat(cs.fontSize) * 1.5 || 16;
      setLong(el.scrollHeight > lh * 2 + 1);
    };
    check();
    const ro = new ResizeObserver(check);
    ro.observe(el);
    return () => ro.disconnect();
  }, [props.text, open]);
  return (
    <div className={props.className} data-hint>
      <span
        ref={ref}
        className="selectable block overflow-hidden text-[11px] leading-relaxed whitespace-pre-wrap text-muted"
        style={long && !open ? { maxHeight: "3.25em" } : undefined}
      >
        {props.text}
      </span>
      {long && (
        <button
          type="button"
          className="mt-0.5 text-[11px] text-accent hover:underline"
          data-hint-toggle
          onClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            setOpen((v) => !v);
          }}
        >
          {open ? "收起" : "展开全部"}
        </button>
      )}
    </div>
  );
}

export function Field(props: {
  label: string;
  children: ReactNode;
  hint?: string;
  /**
   * 里面是一组控件（几个勾选框）：不用 label 元素包——包了的话，第一个勾选框的名字会被整段文字顶掉，
   * 点左边的标题还会把它勾上 / 去掉。换成一个带名字的分组
   */
  group?: boolean;
}) {
  const body = (
    <>
      <span className="pt-1.5 text-right text-[12px] text-muted">{props.label}</span>
      <span className="flex flex-col gap-1">
        {props.children}
        {props.hint && <Hint text={props.hint} />}
      </span>
    </>
  );
  const cls = "mb-2.5 grid grid-cols-[96px_1fr] items-start gap-2";
  return props.group ? (
    <div className={cls} role="group" aria-label={props.label}>
      {body}
    </div>
  ) : (
    <label className={cls}>{body}</label>
  );
}

const inputCls =
  "h-7 w-full rounded border border-line bg-bg px-2 text-[12px] outline-none focus:border-accent disabled:opacity-60";

export function TextInput(props: React.ComponentProps<"input">) {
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

export function Checkbox(props: { checked: boolean; onChange: (v: boolean) => void; label: string; /** 补充说明：另起一行、小一号的灰字（原来都塞在括号里，和标题挤成一长串） */ hint?: string; disabled?: boolean }) {
  // label 元素：点文字也能切换，且辅助技术 / 测试能按文字找到它
  return (
    <label className={`flex min-h-7 items-start gap-1.5 py-1.5 text-[12px] leading-4 ${props.disabled ? "opacity-50" : ""}`}>
      <input type="checkbox" className="mt-px shrink-0" checked={props.checked} disabled={props.disabled} onChange={(e) => props.onChange(e.target.checked)} />
      <span className="min-w-0">
        {props.label}
        {props.hint && (
          <span className="mt-0.5 block text-[11px] leading-snug text-muted" data-checkbox-hint>
            {props.hint}
          </span>
        )}
      </span>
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
    <div ref={ref} className={`selectable rounded bg-red-500/10 px-2 py-1.5 whitespace-pre-wrap text-danger ${className ?? "mb-3"}`} role="alert">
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
  /** 输入框下面的一句说明 */
  hint?: string;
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
          <Button variant="primary" type="submit" form="prompt-form" disabled={!value.trim()} loading={busy}>
            确定
          </Button>
        </>
      }
    >
      <form id="prompt-form" onSubmit={submit}>
        {error && <FormError className="mb-3 text-[12px]">{error}</FormError>}
        <Field label={props.label} hint={props.hint}>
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
  /** 默认 380；说明长的时候给宽一点 */
  width?: number;
  /**
   * danger（默认）= 会丢东西 / 停掉东西 / 动生产：实心红按钮。
   * normal = 普通的「要不要这么做」（关闭窗口、恢复默认这类不丢数据的）：主色按钮，不用红。
   * 拿不准是不是会丢东西时就保留默认的 danger
   */
  tone?: "danger" | "normal";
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
      width={props.width ?? 380}
      footer={
        <>
          <Button onClick={props.onClose}>取消</Button>
          <Button
            variant={props.tone === "normal" ? "primary" : "danger"}
            loading={busy}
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


/** 加载中：转圈 + 一句话（各处原来各写各的，字号和样式不统一） */
export function Loading({ text = "读取中…", className = "", ...rest }: Omit<ComponentProps<"div">, "children"> & { text?: string }) {
  return (
    <div className={`flex items-center gap-2 text-[12px] text-muted ${className}`} role="status" data-loading {...rest}>
      <Loader2 size={13} className="shrink-0 animate-spin" aria-hidden />
      <span>{text}</span>
    </div>
  );
}

/** 空的时候（列表里还没有东西 / 搜不到）：图标 + 一句话 + 可选的说明和按钮 */
export function Empty({
  icon,
  title,
  hint,
  action,
  className = "",
  ...rest
}: Omit<ComponentProps<"div">, "children"> & { icon?: ReactNode; title: ReactNode; hint?: ReactNode; action?: ReactNode }) {
  return (
    <div className={`flex flex-col items-center justify-center gap-1.5 px-3 py-8 text-center text-muted ${className}`} data-empty {...rest}>
      {icon && (
        <div className="opacity-60" aria-hidden>
          {icon}
        </div>
      )}
      <div className="text-[13px]">{title}</div>
      {hint && <div className="max-w-[360px] text-[11px] leading-relaxed">{hint}</div>}
      {action && <div className="mt-1">{action}</div>}
    </div>
  );
}

/** 出错了：原因 + 重试按钮（原因可以选中复制） */
export function ErrorState({
  message,
  onRetry,
  retryText = "重试",
  className = "",
  ...rest
}: Omit<ComponentProps<"div">, "children"> & { message: ReactNode; onRetry?: () => void; retryText?: string }) {
  return (
    <div className={`flex flex-col items-start gap-2 p-3 ${className}`} data-error-state {...rest}>
      <div className="selectable text-[12px] break-words whitespace-pre-wrap text-danger">{message}</div>
      {onRetry && <Button onClick={onRetry}>{retryText}</Button>}
    </div>
  );
}
