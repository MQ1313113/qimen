import { useEffect, useLayoutEffect, useRef, useState } from "react";

/**
 * 全局提示层：鼠标停在带 title / aria-label 的按钮上 250ms 后，在下方显示一条描述。
 * 展示期间临时移除 title 属性，避免系统原生的慢提示重复出现；移开后恢复。
 *
 * 不是按钮的元素要这种提示时，加上 `data-tip`（连同 `title`）——比如包在按钮外面的一层：
 * 按钮灰掉时自己收不到鼠标事件，「为什么点不了」的说明得挂在外面那层上。
 */
export function TooltipLayer() {
  const [tip, setTip] = useState<{ text: string; rect: DOMRect } | null>(null);
  const [shown, setShown] = useState(false);
  const current = useRef<{ el: HTMLElement; title: string | null } | null>(null);
  const timer = useRef<number | null>(null);

  useEffect(() => {
    const clear = () => {
      if (timer.current) window.clearTimeout(timer.current);
      timer.current = null;
      const c = current.current;
      if (c && c.title !== null) c.el.setAttribute("title", c.title);
      current.current = null;
      setTip(null);
      setShown(false);
    };
    const over = (e: Event) => {
      const target = (e.target as HTMLElement | null)?.closest<HTMLElement>("button[title], button[aria-label], a[title], [data-tip][title]");
      if (!target || target.hasAttribute("disabled")) return;
      if (current.current?.el === target) return;
      clear();
      const title = target.getAttribute("title");
      const text = (title ?? target.getAttribute("aria-label") ?? "").trim();
      if (!text) return;
      current.current = { el: target, title };
      timer.current = window.setTimeout(() => {
        // 元素可能已经被移除（比如弹框关闭）
        if (!target.isConnected) return;
        if (title !== null) target.removeAttribute("title");
        setTip({ text, rect: target.getBoundingClientRect() });
        setShown(true);
      }, 250);
    };
    // 提示显示期间 title 已经被移除，pointerout 时不能再按选择器找目标：
    // 直接看事件是否从当前提示所属的元素里离开
    const out = (e: Event) => {
      const c = current.current;
      if (!c) return;
      const t = e.target as Node | null;
      if (t === c.el || c.el.contains(t)) clear();
    };
    // 按下或滚动时立刻收起
    document.addEventListener("pointerover", over, true);
    document.addEventListener("pointerout", out, true);
    document.addEventListener("pointerdown", clear, true);
    window.addEventListener("scroll", clear, true);
    window.addEventListener("blur", clear);
    return () => {
      clear();
      document.removeEventListener("pointerover", over, true);
      document.removeEventListener("pointerout", out, true);
      document.removeEventListener("pointerdown", clear, true);
      window.removeEventListener("scroll", clear, true);
      window.removeEventListener("blur", clear);
    };
  }, []);

  // 画出来之后量一下自己有多宽、多高，再定位置：整条都要落在窗口里。
  // 原来只是「以按钮为中心」，按钮靠窗口右边（连接树工具条、标签栏右侧那几个）时提示有一半伸到窗口外面、被切掉
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el || !tip) return;
    const gap = 6;
    const { offsetWidth: w, offsetHeight: h } = el;
    const center = tip.rect.left + tip.rect.width / 2;
    el.style.left = `${Math.max(gap, Math.min(window.innerWidth - w - gap, center - w / 2))}px`;
    // 下面放不下就放到按钮上面
    const below = tip.rect.bottom + gap;
    el.style.top = `${below + h > window.innerHeight - gap ? Math.max(gap, tip.rect.top - gap - h) : below}px`;
    el.style.visibility = "visible";
  }, [tip, shown]);

  if (!tip || !shown) return null;
  return (
    <div
      ref={box}
      role="tooltip"
      className="pointer-events-none fixed z-[200] max-w-[320px] rounded-md bg-fg px-2 py-1 text-[11px] leading-snug text-bg shadow-lg"
      // 位置由上面量过之后填；量之前先不显示，免得在左上角闪一下
      style={{ left: 0, top: 0, visibility: "hidden", whiteSpace: "pre-line" }}
    >
      {tip.text}
    </div>
  );
}
