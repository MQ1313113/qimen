// 后台任务的小条。转储、运行 SQL 文件、导入、导出这几个对话框在任务进行中可以「放到后台」：对话框收起来，
// 任务照常进行，窗口右下角留一个小条（切到别的标签、别的连接也看得到），点它回到对话框。
// 原来这些对话框开着的时候整个应用都点不了：一个要跑十几分钟的转储，只能干等着
import { CircleAlert, CircleCheck, Loader2 } from "lucide-react";
import { useState } from "react";
import { createPortal } from "react-dom";

import { Button } from "../../components/ui";

const HOST_ID = "qimen-job-chips";

/** 放小条的地方：窗口右下角（状态栏上面），几个任务就从下往上摞着 */
function host(): HTMLElement {
  let el = document.getElementById(HOST_ID);
  if (!el) {
    el = document.createElement("div");
    el.id = HOST_ID;
    el.className = "fixed right-3 bottom-8 z-40 flex flex-col-reverse items-end gap-1.5";
    document.body.appendChild(el);
  }
  return el;
}

export function JobChip({ title, detail, state, onOpen }: { title: string; detail: string; state: "running" | "done" | "error"; onOpen: () => void }) {
  const [el] = useState(host);
  return createPortal(
    <button
      type="button"
      data-job-chip={state}
      onClick={onOpen}
      title="点一下回到这个任务的对话框"
      className="flex max-w-[360px] items-center gap-1.5 rounded-md border border-line bg-bg px-2.5 py-1.5 text-[12px] shadow-lg hover:bg-hover"
    >
      {state === "running" ? (
        <Loader2 size={13} className="shrink-0 animate-spin text-muted" />
      ) : state === "done" ? (
        <CircleCheck size={13} className="shrink-0 text-green-600" />
      ) : (
        <CircleAlert size={13} className="shrink-0 text-danger" />
      )}
      <span className="shrink-0 font-medium">{title}</span>
      <span className="min-w-0 truncate text-muted">{detail}</span>
    </button>,
    el,
  );
}

export function BackgroundButton({ onClick }: { onClick: () => void }) {
  return (
    <Button onClick={onClick} title="把这个对话框收起来，任务照常进行。窗口右下角会留一个小条，点它回到这里">
      放到后台
    </Button>
  );
}
