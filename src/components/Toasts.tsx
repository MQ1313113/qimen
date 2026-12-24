// 全局提示的渲染：右下角（底栏上面）叠一列，点叉关掉，到时间自己消失。
// 挂在 body 上的 portal 里：提示要能盖过对话框和部署 / 烧录 / 压测这些盖在上面的工作区。
import { AlertCircle, CheckCircle2, Info, X } from "lucide-react";
import { useEffect } from "react";
import { createPortal } from "react-dom";

import { useToast, type ToastItem } from "../stores/toast";

function Toast({ t, dismiss }: { t: ToastItem; dismiss: (id: number) => void }) {
  useEffect(() => {
    if (!t.ttl) return;
    const timer = setTimeout(() => dismiss(t.id), t.ttl);
    return () => clearTimeout(timer);
  }, [t.id, t.ttl, dismiss]);
  const icon =
    t.kind === "success" ? (
      <CheckCircle2 size={15} className="mt-px shrink-0 text-emerald-600" />
    ) : t.kind === "error" ? (
      <AlertCircle size={15} className="mt-px shrink-0 text-danger" />
    ) : (
      <Info size={15} className="mt-px shrink-0 text-accent" />
    );
  return (
    <div
      role={t.kind === "error" ? "alert" : "status"}
      data-toast={t.kind}
      className={`pointer-events-auto flex max-w-[440px] items-start gap-2 rounded-lg border bg-bg px-3 py-2 text-[12px] leading-relaxed shadow-lg ${
        t.kind === "error" ? "border-danger/40" : "border-line"
      }`}
    >
      {icon}
      <span className="selectable min-w-0 flex-1 break-words">{t.text}</span>
      {t.action && (
        <button
          className="shrink-0 rounded px-1.5 text-accent hover:bg-hover"
          data-toast-action
          onClick={() => {
            t.action?.run();
            dismiss(t.id);
          }}
        >
          {t.action.label}
        </button>
      )}
      <button className="-mr-1 shrink-0 rounded p-1 text-muted hover:bg-hover hover:text-fg" aria-label="关闭提示" onClick={() => dismiss(t.id)}>
        <X size={12} />
      </button>
    </div>
  );
}

// 固定在 body 里的一个容器，在 #root 后面、对话框的 portal 前面：
// 不写 z-index——这样它盖得住下面的工作区（部署 / 烧录 / 压测），但对话框弹出时对话框在它上面
// （对话框是后来才挂到 body 末尾的，DOM 顺序在后面；写了大 z-index 反而会压住对话框底部的按钮）
function host(): HTMLElement {
  let el = document.getElementById("qimen-toasts");
  if (!el) {
    el = document.createElement("div");
    el.id = "qimen-toasts";
    document.body.appendChild(el);
  }
  return el;
}

export function Toasts() {
  const items = useToast((s) => s.items);
  const dismiss = useToast((s) => s.dismiss);
  return createPortal(
    <div className="pointer-events-none fixed right-3 bottom-8 flex flex-col items-end gap-2" data-toasts>
      {items.map((t) => (
        <Toast key={t.id} t={t} dismiss={dismiss} />
      ))}
    </div>,
    host(),
  );
}
