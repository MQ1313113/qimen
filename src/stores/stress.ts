// 压测的运行状态：并发测试 / 整机模拟各一份。放在 store 里而不是组件里——
// 切到「连接」「部署」时压测页面会卸载，后台的测试照跑；回来时日志、曲线、统计都还在。
import { Channel } from "@tauri-apps/api/core";
import { create } from "zustand";

import { toastSuccess } from "./toast";

import { notify } from "../lib/notify";
import { errorMessage, stressApi, type StressDeviceConfig, type StressDeviceStatus, type StressEvent, type StressLoadConfig, type StressSensor, type StressStats } from "../lib/ipc";

export interface StressLog {
  id: number;
  at: string;
  text: string;
  level: "info" | "ok" | "error";
}
/** 曲线上的一个点：在线数，和这一段时间里每秒发 / 收了多少条 */
export interface StressPoint {
  t: number;
  online: number;
  sendRate: number;
  recvRate: number;
}

const LOG_MAX = 2000;
const POINTS_MAX = 600;
let logSeq = 0;

const hms = () => new Date().toLocaleTimeString("zh-CN", { hour12: false });
const addLog = (logs: StressLog[], at: string, text: string, level: StressLog["level"]) => [...logs.slice(-(LOG_MAX - 1)), { id: ++logSeq, at, text, level }];

interface StressState {
  loadRunning: boolean;
  loadStopping: boolean;
  stats: StressStats | null;
  points: StressPoint[];
  loadLogs: StressLog[];
  deviceRunning: boolean;
  deviceStopping: boolean;
  device: StressDeviceStatus | null;
  deviceLogs: StressLog[];
  startLoad: (cfg: StressLoadConfig) => Promise<void>;
  stopLoad: () => Promise<void>;
  clearLoad: () => void;
  startDevice: (cfg: StressDeviceConfig) => Promise<void>;
  stopDevice: () => Promise<void>;
  clearDeviceLogs: () => void;
  pushSensor: (s: StressSensor) => void;
}

export const useStress = create<StressState>((set, get) => ({
  loadRunning: false,
  loadStopping: false,
  stats: null,
  points: [],
  loadLogs: [],
  deviceRunning: false,
  deviceStopping: false,
  device: null,
  deviceLogs: [],

  startLoad: async (cfg) => {
    if (get().loadRunning) return;
    set({ loadRunning: true, loadStopping: false, stats: null, points: [] });
    const ch = new Channel<StressEvent>();
    let prev: StressStats | null = null;
    ch.onmessage = (e) => {
      if (e.type === "log") set((s) => ({ loadLogs: addLog(s.loadLogs, e.at, e.text, e.level) }));
      else if (e.type === "stats") {
        const st: StressStats = { ...e };
        const dt = prev ? (st.elapsedMs - prev.elapsedMs) / 1000 : 0;
        const point: StressPoint | null =
          prev && dt > 0 ? { t: st.elapsedMs / 1000, online: st.online, sendRate: Math.max(0, (st.sent - prev.sent) / dt), recvRate: Math.max(0, (st.received - prev.received) / dt) } : null;
        prev = st;
        set((s) => ({ stats: st, points: point ? [...s.points.slice(-(POINTS_MAX - 1)), point] : s.points }));
      }
    };
    try {
      const fin = await stressApi.loadStart(cfg, ch);
      // 到点自己停的才说一声；用户自己点的「停止」不用再提醒
      const stoppedByUser = get().loadStopping;
      set({ stats: fin });
      if (!stoppedByUser) {
        const view = () => window.dispatchEvent(new CustomEvent("qimen:show-workspace", { detail: "stress" }));
        toastSuccess("并发测试跑完了", { action: { label: "查看", run: view } });
        void notify("压测完成", "并发测试跑完了，回来看看统计和曲线");
      }
    } catch (e) {
      set((s) => ({ loadLogs: addLog(s.loadLogs, hms(), `没有开始：${errorMessage(e)}`, "error") }));
    } finally {
      set({ loadRunning: false, loadStopping: false });
    }
  },
  stopLoad: async () => {
    set({ loadStopping: true });
    try {
      await stressApi.loadStop();
    } catch {
      // 已经停了
    }
  },
  clearLoad: () => set((s) => ({ loadLogs: [], points: s.loadRunning ? s.points : [], stats: s.loadRunning ? s.stats : null })),

  startDevice: async (cfg) => {
    if (get().deviceRunning) return;
    set({ deviceRunning: true, deviceStopping: false, device: null });
    const ch = new Channel<StressEvent>();
    ch.onmessage = (e) => {
      if (e.type === "log") set((s) => ({ deviceLogs: addLog(s.deviceLogs, e.at, e.text, e.level) }));
      else if (e.type === "device") {
        const d: StressDeviceStatus = { ...e };
        set({ device: d });
      }
    };
    try {
      await stressApi.deviceStart(cfg, ch);
    } catch (e) {
      set((s) => ({ deviceLogs: addLog(s.deviceLogs, hms(), `没有开始：${errorMessage(e)}`, "error") }));
    } finally {
      set((s) => ({ deviceRunning: false, deviceStopping: false, device: s.device ? { ...s.device, running: false, phase: "stopped" } : null }));
    }
  },
  stopDevice: async () => {
    set({ deviceStopping: true });
    try {
      await stressApi.deviceStop();
    } catch {
      // 已经停了
    }
  },
  clearDeviceLogs: () => set({ deviceLogs: [] }),
  pushSensor: (s) => {
    if (get().deviceRunning) void stressApi.deviceSensor(s).catch(() => {});
  },
}));
