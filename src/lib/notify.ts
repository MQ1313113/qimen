// 系统通知 + 提示音：有会话在等你输入、后台的部署 / 压测做完了，而窗口不在前台时提醒一下。
// 窗口在前台时不用（界面里本来就看得到），不发通知也不响。
import { getSettings } from "../stores/settings";

/** 响一声（WebView 里没有系统蜂鸣，用 WebAudio 放一个短音） */
export function beep() {
  try {
    const Ctx = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctx) return;
    const ctx = new Ctx();
    const o = ctx.createOscillator();
    const g = ctx.createGain();
    o.frequency.value = 880;
    g.gain.value = 0.12;
    o.connect(g);
    g.connect(ctx.destination);
    o.start();
    o.stop(ctx.currentTime + 0.22);
    o.onended = () => void ctx.close();
  } catch {
    // 放不出声音不要紧
  }
}

/** 窗口现在在前台吗（用户正看着 Qimen） */
function inFront(): boolean {
  try {
    return document.hasFocus();
  } catch {
    return true;
  }
}

/** 要通知权限（用户在设置里把开关勾上时调一次，趁着手势） */
export async function requestNotifyPermission(): Promise<void> {
  try {
    if (typeof window.Notification === "undefined") return;
    const n = await import("@tauri-apps/plugin-notification");
    if (await n.isPermissionGranted()) return;
    await n.requestPermission();
  } catch {
    // 没插件 / 系统不让：只是没有系统通知，界面里照常
  }
}

/**
 * 窗口不在前台时：响一声 + 发一条系统通知。返回有没有提醒（窗口在前台、或者设置里关了 = false）
 * 系统通知没权限时照样响一声（声音不依赖通知权限）
 */
export async function notify(title: string, body?: string): Promise<boolean> {
  if (!getSettings().notify || inFront()) return false;
  beep();
  try {
    if (typeof window.Notification === "undefined") return true;
    const n = await import("@tauri-apps/plugin-notification");
    let ok = await n.isPermissionGranted();
    if (!ok) ok = (await n.requestPermission()) === "granted";
    if (ok) n.sendNotification({ title, body });
  } catch {
    // 发不出通知就只响一声
  }
  return true;
}
