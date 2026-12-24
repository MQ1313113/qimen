// 复制到剪贴板 + 说一声「已复制」。
// 原来各处各写一份：有的复制完什么都不说（用户不知道成没成），有的自己弹一行提示。
// 现在统一走这里：成功右下角出一条「已复制」；失败（比如剪贴板被别的程序占着）说清没复制上。
// 选中文字自动复制（终端里）不走这里——那种不该弹提示。
import { toastError, toastSuccess } from "../stores/toast";

/** 只写剪贴板，不出提示。返回成没成 */
export async function writeClipboard(text: string): Promise<boolean> {
  try {
    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
    await writeText(text);
    return true;
  } catch {
    try {
      if (navigator.clipboard) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch {
      // 两种办法都不行
    }
    return false;
  }
}

/** 复制并出提示（同样的字短时间重复复制，只留一条） */
export async function copyText(text: string, what = "已复制"): Promise<boolean> {
  const ok = await writeClipboard(text);
  if (ok) toastSuccess(what);
  else toastError("没能复制到剪贴板");
  return ok;
}
