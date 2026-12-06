// 部署编排：部署包、部署列表，以及每个部署最近一次执行的进度和日志。
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";

import {
  deployApi,
  errorMessage,
  type AppError,
  type DeployEvent,
  type DeployHealth,
  type DeployNodeState,
  type DeployPackEntry,
  type DeployRunEvent,
  type Deployment,
  type DeploymentInput,
} from "../lib/ipc";
import { usePrompts } from "./prompts";

export interface RunNode {
  state: DeployNodeState;
  message: string | null;
  /** 最近一次探测的结果 */
  health?: DeployHealth;
}

export interface RunStep {
  id: string;
  label: string;
  nodes: string[];
  states: Record<string, RunNode>;
  /** null = 还在做 */
  ok: boolean | null;
  message: string | null;
}

export interface RunLine {
  seq: number;
  step: string;
  node: string;
  stream: "out" | "err";
  text: string;
}

export interface DeployRun {
  runId: string;
  deployId: string;
  command: string;
  label: string;
  status: "running" | "ok" | "failed" | "cancelled";
  error: string | null;
  steps: RunStep[];
  lines: RunLine[];
  /** 日志太长时丢掉的最早的行数 */
  dropped: number;
  cancelling: boolean;
  startedAt: number;
  endedAt: number | null;
}

/** 日志最多留这么多行（再多界面会卡；完整输出在节点上） */
const KEEP_LINES = 5000;

interface DeployState {
  packs: DeployPackEntry[];
  deployments: Deployment[];
  loaded: boolean;
  error: string | null;
  /** 每个部署最近一次执行（部署 ID → 执行） */
  runs: Record<string, DeployRun>;

  load: () => Promise<void>;
  save: (id: string | null, input: DeploymentInput, secrets: Record<string, string>) => Promise<Deployment>;
  remove: (id: string) => Promise<void>;
  /**
   * 执行一条命令。危险命令还没确认时不执行，返回要给用户看的确认文字；
   * 其余情况（成功、失败、取消）都记在 `runs` 里，返回 null
   */
  start: (deployId: string, command: string, label: string, params: Record<string, string>, opts: { force: boolean; confirmed: boolean }) => Promise<string | null>;
  cancel: (deployId: string) => Promise<void>;
}

let seq = 0;

function applyEvent(run: DeployRun, e: DeployEvent): DeployRun {
  if (e.type === "line") {
    const lines = [...run.lines, { seq: ++seq, step: e.step, node: e.node, stream: e.stream, text: e.text }];
    const over = lines.length - KEEP_LINES;
    return over > 0 ? { ...run, lines: lines.slice(over), dropped: run.dropped + over } : { ...run, lines };
  }
  if (e.type === "stepStart") {
    // 同一个步骤再次开始（不会发生，但重复的事件不该多出一行）
    const rest = run.steps.filter((s) => s.id !== e.step);
    return { ...run, steps: [...rest, { id: e.step, label: e.label, nodes: e.nodes, states: {}, ok: null, message: null }] };
  }
  const steps = run.steps.map((s) => {
    if (s.id !== e.step) return s;
    if (e.type === "stepEnd") return { ...s, ok: e.ok, message: e.message };
    const old = s.states[e.node] ?? { state: "running" as const, message: null };
    const next: RunNode = e.type === "node" ? { ...old, state: e.state, message: e.message } : { ...old, health: e.health };
    return { ...s, states: { ...s.states, [e.node]: next } };
  });
  return { ...run, steps };
}

// 事件来得很密（脚本一行输出一个事件），攒一小会儿一起更新，界面不会跟着每一行重画
let pending: DeployRunEvent[] = [];
let timer: ReturnType<typeof setTimeout> | undefined;

function flush() {
  clearTimeout(timer);
  timer = undefined;
  if (pending.length === 0) return;
  const batch = pending;
  pending = [];
  useDeploy.setState((s) => {
    const runs = { ...s.runs };
    for (const { runId, event } of batch) {
      const id = Object.keys(runs).find((k) => runs[k].runId === runId);
      if (id) runs[id] = applyEvent(runs[id], event);
    }
    return { runs };
  });
}

let listening = false;
function ensureListener() {
  if (listening) return;
  listening = true;
  void listen<DeployRunEvent>("deploy://run", (e) => {
    pending.push(e.payload);
    timer ??= setTimeout(flush, 50);
  });
}

export const useDeploy = create<DeployState>((set, get) => ({
  packs: [],
  deployments: [],
  loaded: false,
  error: null,
  runs: {},

  load: async () => {
    ensureListener();
    try {
      const [packs, deployments] = await Promise.all([deployApi.packs(), deployApi.list()]);
      set({ packs, deployments, loaded: true, error: null });
    } catch (e) {
      set({ loaded: true, error: errorMessage(e) });
    }
  },

  save: async (id, input, secrets) => {
    const d = await deployApi.save(id, input, secrets);
    await get().load();
    return d;
  },

  remove: async (id) => {
    await deployApi.remove(id);
    set((s) => {
      const runs = { ...s.runs };
      delete runs[id];
      return { runs };
    });
    await get().load();
  },

  start: async (deployId, command, label, params, opts) => {
    ensureListener();
    const previous = get().runs[deployId];
    if (previous?.status === "running") return null;
    const runId = crypto.randomUUID();
    const run: DeployRun = { runId, deployId, command, label, status: "running", error: null, steps: [], lines: [], dropped: 0, cancelling: false, startedAt: Date.now(), endedAt: null };
    set((s) => ({ runs: { ...s.runs, [deployId]: run } }));
    const finish = (patch: Partial<DeployRun>) => {
      flush();
      // 连接过程中没回答完的提问（主机指纹、密码）不该留在屏幕上
      usePrompts.getState().dropSession(`deploy-${runId}`);
      set((s) => (s.runs[deployId]?.runId === runId ? { runs: { ...s.runs, [deployId]: { ...s.runs[deployId], ...patch, cancelling: false, endedAt: Date.now() } } } : s));
    };
    try {
      await deployApi.run({ deployId, runId, command, params, force: opts.force, confirmed: opts.confirmed });
      finish({ status: "ok" });
    } catch (e) {
      const code = (e as AppError | null)?.code;
      if (code === "needs_confirm") {
        // 什么都还没做：上一次执行的记录原样留着
        set((s) => {
          const runs = { ...s.runs };
          if (previous) runs[deployId] = previous;
          else delete runs[deployId];
          return { runs };
        });
        return errorMessage(e);
      }
      finish(code === "cancelled" ? { status: "cancelled" } : { status: "failed", error: errorMessage(e) });
    }
    return null;
  },

  cancel: async (deployId) => {
    const run = get().runs[deployId];
    if (!run || run.status !== "running") return;
    set((s) => ({ runs: { ...s.runs, [deployId]: { ...run, ...s.runs[deployId], cancelling: true } } }));
    await deployApi.cancel(run.runId).catch(() => false);
  },
}));
