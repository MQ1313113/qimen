// 部署编排：部署包、部署列表，以及每个部署最近一次执行的进度和日志。
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";

import { notify } from "../lib/notify";
import { toastError, toastSuccess } from "./toast";

import {
  deployApi,
  errorMessage,
  type AppError,
  type DeployEvent,
  type DeployHealth,
  type DeployNodeState,
  type DeployPackEntry,
  type DeployProject,
  type DeployRunEvent,
  type DeployRunLog,
  type DeployRunStatus,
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
  status: "running" | DeployRunStatus;
  error: string | null;
  steps: RunStep[];
  lines: RunLine[];
  /** 日志太长时丢掉的最早的行数 */
  dropped: number;
  cancelling: boolean;
  startedAt: number;
  endedAt: number | null;
  /** 这是从执行记录里读回来的（不是这次打开 Qimen 之后执行的） */
  history?: {
    /** 记录文件在这台电脑上的位置 */
    path: string;
    /** 当时各节点的名字（连接可能已经改名或删除） */
    nodeNames: Record<string, string>;
    /** 记录文件到了大小上限，后面的输出当时就没有记 */
    capped: boolean;
  };
}

/** 把读回来的执行记录还原成界面上的一次执行 */
export function runFromLog(deployId: string, log: DeployRunLog): DeployRun {
  const s = log.summary;
  let run: DeployRun = { runId: s.runId, deployId, command: s.command, label: s.label, status: s.status, error: s.error, steps: [], lines: [], dropped: log.dropped, cancelling: false, startedAt: s.startedAt, endedAt: s.endedAt };
  for (const e of log.events) run = applyEvent(run, e);
  // 中断的执行：停在「进行中」的步骤和节点其实没有下文了，不能一直转圈
  if (s.status !== "ok") {
    run.steps = run.steps.map((st) => (st.ok === null ? { ...st, ok: false, message: st.message ?? (s.status === "interrupted" ? "没有做完（Qimen 退出了）" : null) } : st));
  }
  run.history = { path: s.path, nodeNames: Object.fromEntries(s.nodes.map((n) => [n.id, n.name])), capped: log.capped };
  return run;
}

/** 日志最多留这么多行（再多界面会卡；完整输出在节点上） */
const KEEP_LINES = 5000;

/**
 * 点一条命令之后的三种下文：
 * - started：真的开始了（已经在连节点）。什么时候做完看 `done`，结果在 `runs` 里
 * - confirm：危险命令 / 和别的部署撞了，要用户先确认。什么都没做
 * - refused：还没开始就被拒绝了（参数不对、文件找不到、正在执行别的命令）。什么都没做，上一次执行的记录原样留着
 */
export type StartResult = { kind: "started"; done: Promise<void> } | { kind: "confirm"; message: string } | { kind: "refused"; message: string };

/** 「按顺序做一遍」里的一条 */
export interface PlanItem {
  id: string;
  label: string;
  /** waiting 还没轮到 / skipped 没做（前面取消了，后面的就不做了） */
  state: "waiting" | "running" | "ok" | "failed" | "cancelled" | "skipped";
  error: string | null;
  /** 这一条那次执行的 ID（做完后可以点开看它的输出） */
  runId: string | null;
}

export interface PlanRun {
  label: string;
  items: PlanItem[];
  running: boolean;
}

/** 「还有一步没做」的提醒：哪条命令留下的、什么时候做完的 */
export interface FollowUpReminder {
  /** 留下提醒的那条命令 */
  from: string;
  /** 接下来要做的命令（没有 = 只是一条提醒，用户自己收起） */
  command: string | null;
  /** 那条命令做完的时刻（毫秒） */
  at: number;
}

// 提醒要撑得过重启 Qimen：换完 IP、加完 SSH 端口之后，用户多半要先去改连接设置
const REMIND_KEY = "qimen.deploy.followUps";
function loadReminders(): Record<string, FollowUpReminder> {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(REMIND_KEY) ?? "{}");
    return v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, FollowUpReminder>) : {};
  } catch {
    return {};
  }
}
function saveReminders(r: Record<string, FollowUpReminder>) {
  try {
    if (Object.keys(r).length === 0) localStorage.removeItem(REMIND_KEY);
    else localStorage.setItem(REMIND_KEY, JSON.stringify(r));
  } catch {
    // 存不了只是重启后不再提醒
  }
}

interface DeployState {
  packs: DeployPackEntry[];
  deployments: Deployment[];
  /** 项目（左侧列表按它分组，顺序就是这里的顺序） */
  projects: DeployProject[];
  loaded: boolean;
  error: string | null;
  /** 每个部署最近一次执行（部署 ID → 执行） */
  runs: Record<string, DeployRun>;
  /** 每个部署最近一次「按顺序做一遍」（部署 ID → 进度） */
  plans: Record<string, PlanRun>;
  /** 每个部署「还有一步没做」的提醒（部署 ID → 提醒） */
  reminders: Record<string, FollowUpReminder>;
  dismissReminder: (deployId: string) => void;

  load: () => Promise<void>;
  save: (id: string | null, input: DeploymentInput, secrets: Record<string, string>) => Promise<Deployment>;
  /** parentId 给了就是新建子项目 */
  createProject: (name: string, parentId?: string | null) => Promise<void>;
  /** 改名：里面的部署跟着改 */
  renameProject: (id: string, name: string) => Promise<void>;
  /** 删除：里面的部署挪到「默认」 */
  deleteProject: (id: string) => Promise<void>;
  moveProject: (id: string, up: boolean) => Promise<void>;
  /** 拖到同一级的 `before` 前面（null = 放到最后） */
  moveProjectTo: (id: string, before: string | null) => Promise<void>;
  /** 把部署拖到某个项目里、放在 `before` 前面（null = 放到那个项目的最后） */
  moveDeployment: (id: string, project: string, before: string | null) => Promise<void>;
  remove: (id: string) => Promise<void>;
  /**
   * 执行一条命令。一知道下文就返回（见 `StartResult`）：开始了 / 要先确认 / 没有执行。
   * 开始了的，成功、失败、取消都记在 `runs` 里
   */
  start: (deployId: string, command: string, label: string, params: Record<string, string>, opts: { force: boolean; confirmed: boolean }) => Promise<StartResult>;
  cancel: (deployId: string) => Promise<void>;
  /**
   * 按顺序把几条命令各执行一遍：一条做完（不管成没成）再做下一条，失败的记下来、不耽误后面的；
   * 用户取消了正在做的那一条，后面的就都不做了。调用方已经让用户确认过，所以每一条都按「已确认」执行
   */
  runPlan: (deployId: string, label: string, commands: { id: string; label: string }[]) => Promise<void>;
  dismissPlan: (deployId: string) => void;
  /** 把以前的一次执行显示出来（正在执行时不换）。`runId` 不给 = 最近一次；没有记录时什么都不做 */
  showHistory: (deployId: string, runId?: string) => Promise<void>;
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

// 等着知道「开始了没有」的执行（执行 ID → 通知）：这次执行的第一个事件到了，就是真的开始了
const awaitingStart = new Map<string, () => void>();

let listening = false;
function ensureListener() {
  if (listening) return;
  listening = true;
  void listen<DeployRunEvent>("deploy://run", (e) => {
    const begun = awaitingStart.get(e.payload.runId);
    if (begun) {
      awaitingStart.delete(e.payload.runId);
      begun();
    }
    pending.push(e.payload);
    timer ??= setTimeout(flush, 50);
  });
}

export const useDeploy = create<DeployState>((set, get) => ({
  packs: [],
  deployments: [],
  projects: [],
  loaded: false,
  error: null,
  runs: {},
  plans: {},
  reminders: loadReminders(),

  dismissReminder: (deployId) =>
    set((s) => {
      if (!s.reminders[deployId]) return s;
      const reminders = { ...s.reminders };
      delete reminders[deployId];
      saveReminders(reminders);
      return { reminders };
    }),

  load: async () => {
    ensureListener();
    try {
      const [packs, deployments, projects] = await Promise.all([deployApi.packs(), deployApi.list(), deployApi.projects()]);
      set({ packs, deployments, projects, loaded: true, error: null });
    } catch (e) {
      set({ loaded: true, error: errorMessage(e) });
    }
  },

  save: async (id, input, secrets) => {
    const d = await deployApi.save(id, input, secrets);
    await get().load();
    return d;
  },

  createProject: async (name, parentId = null) => {
    await deployApi.projectCreate(name, parentId);
    await get().load();
  },

  renameProject: async (id, name) => {
    await deployApi.projectRename(id, name);
    await get().load();
  },

  deleteProject: async (id) => {
    await deployApi.projectDelete(id);
    await get().load();
  },

  moveProject: async (id, up) => {
    await deployApi.projectMove(id, up);
    await get().load();
  },

  moveProjectTo: async (id, before) => {
    await deployApi.projectMoveTo(id, before);
    await get().load();
  },

  moveDeployment: async (id, project, before) => {
    await deployApi.move(id, project, before);
    await get().load();
  },

  remove: async (id) => {
    await deployApi.remove(id);
    set((s) => {
      const runs = { ...s.runs };
      delete runs[id];
      const plans = { ...s.plans };
      delete plans[id];
      const reminders = { ...s.reminders };
      delete reminders[id];
      saveReminders(reminders);
      return { runs, plans, reminders };
    });
    await get().load();
  },

  start: (deployId, command, label, params, opts) => {
    ensureListener();
    const previous = get().runs[deployId];
    if (previous?.status === "running") return Promise.resolve({ kind: "refused", message: "这个部署正在执行另一条命令，等它结束（或先取消）再试" });
    const runId = crypto.randomUUID();
    const run: DeployRun = { runId, deployId, command, label, status: "running", error: null, steps: [], lines: [], dropped: 0, cancelling: false, startedAt: Date.now(), endedAt: null };
    set((s) => ({ runs: { ...s.runs, [deployId]: run } }));
    const finish = (patch: Partial<DeployRun>) => {
      flush();
      // 连接过程中没回答完的提问（主机指纹、密码）不该留在屏幕上
      usePrompts.getState().dropSession(`deploy-${runId}`);
      set((s) => (s.runs[deployId]?.runId === runId ? { runs: { ...s.runs, [deployId]: { ...s.runs[deployId], ...patch, cancelling: false, endedAt: Date.now() } } } : s));
      // 后台做完 / 失败时说一声（右下角一条提示，窗口不在前台再发系统通知 + 响一声）
      const status = patch.status;
      if (status === "ok" || status === "failed") {
        const name = get().deployments.find((d) => d.id === deployId)?.name ?? "部署";
        const view = () => window.dispatchEvent(new CustomEvent("qimen:show-workspace", { detail: "deploy" }));
        if (status === "ok") {
          toastSuccess(`部署「${name}」的「${label}」做完了`, { action: { label: "查看", run: view } });
          void notify(`部署「${name}」做完了`, `命令「${label}」已经执行完成`);
        } else {
          toastError(`部署「${name}」的「${label}」失败了`, { action: { label: "查看", run: view } });
          void notify(`部署「${name}」执行失败`, `命令「${label}」没有做成，回来看看原因`);
        }
      }
    };
    // 会把新密码存进部署的命令（修改账号密码）：做完重新读一遍部署，「已保存的密码」才是新的
    const reloadIfSaves = async () => {
      const st = get();
      const packId = st.deployments.find((x) => x.id === deployId)?.packId;
      const pack = st.packs.find((e) => e.id === packId)?.pack;
      const dep = st.deployments.find((x) => x.id === deployId);
      // 还有：包后来才加的自动生成的密码，后端在第一次执行时补上了
      const filled = pack?.params.some((p) => p.type === "password" && p.generate && !dep?.secretKeys.includes(p.key));
      if (pack?.commands.find((c) => c.id === command)?.saves || filled) await st.load().catch(() => {});
    };
    return new Promise<StartResult>((resolve) => {
      const done = (async () => {
        try {
          await deployApi.run({ deployId, runId, command, params, force: opts.force, confirmed: opts.confirmed });
          finish({ status: "ok" });
          await reloadIfSaves();
          // 做成了：这条命令后面还有一步的话留一条提醒；做的正是别人等着的那一步，提醒收掉
          const s = get();
          const packId = s.deployments.find((x) => x.id === deployId)?.packId;
          const follow = s.packs.find((e) => e.id === packId)?.pack?.commands.find((c) => c.id === command)?.followUp;
          const reminders = { ...s.reminders };
          // 同一条命令有时要下一步、有时不要（地址没变的固定 IP 自己就确认了）：看这次的输出里有没有约定的那句话
          const wanted = follow && (!follow.ifOutput || get().runs[deployId]?.lines.some((l) => l.text.includes(follow.ifOutput!)));
          if (follow && wanted) reminders[deployId] = { from: command, command: follow.command ?? null, at: Date.now() };
          else if (reminders[deployId]?.command === command) delete reminders[deployId];
          else return;
          saveReminders(reminders);
          set({ reminders });
        } catch (e) {
          const code = (e as AppError | null)?.code;
          if (code === "needs_confirm" || code === "not_started") {
            // 什么都还没做：上一次执行的记录原样留着（不顶掉它的输出，也不算一次失败的执行）
            awaitingStart.delete(runId);
            usePrompts.getState().dropSession(`deploy-${runId}`);
            set((s) => {
              if (s.runs[deployId]?.runId !== runId) return s;
              const runs = { ...s.runs };
              if (previous) runs[deployId] = previous;
              else delete runs[deployId];
              return { runs };
            });
            resolve({ kind: code === "needs_confirm" ? "confirm" : "refused", message: errorMessage(e) });
            return;
          }
          finish(code === "cancelled" ? { status: "cancelled" } : { status: "failed", error: errorMessage(e) });
          // 改密码的命令：改成了、后面的步骤才失败的，密码也已经存了
          await reloadIfSaves();
        } finally {
          awaitingStart.delete(runId);
        }
      })();
      // 这次执行的第一个事件到了 = 真的开始了。事件万一比结果晚到，做完时也算开始过（上面已经定了下文的话，这一下不起作用）
      const begun = () => resolve({ kind: "started", done });
      awaitingStart.set(runId, begun);
      void done.then(begun);
    });
  },

  showHistory: async (deployId, runId) => {
    const id = runId ?? (await deployApi.runs(deployId))[0]?.runId;
    if (!id) return;
    const log = await deployApi.runLog(deployId, id);
    set((s) => {
      const now = s.runs[deployId];
      // 等记录读回来的工夫里用户可能已经点了命令：正在执行的、以及（自动载入时）已经有内容的，都不换
      if (now?.status === "running" || (!runId && now)) return s;
      return { runs: { ...s.runs, [deployId]: runFromLog(deployId, log) } };
    });
  },

  runPlan: async (deployId, label, commands) => {
    if (commands.length === 0 || get().plans[deployId]?.running || get().runs[deployId]?.status === "running") return;
    const items: PlanItem[] = commands.map((c) => ({ id: c.id, label: c.label, state: "waiting", error: null, runId: null }));
    const patch = (i: number, p: Partial<PlanItem>) =>
      set((s) => {
        const plan = s.plans[deployId];
        if (!plan) return s;
        return { plans: { ...s.plans, [deployId]: { ...plan, items: plan.items.map((it, k) => (k === i ? { ...it, ...p } : it)) } } };
      });
    set((s) => ({ plans: { ...s.plans, [deployId]: { label, items, running: true } } }));
    for (let i = 0; i < commands.length; i++) {
      const c = commands[i];
      patch(i, { state: "running" });
      const begun = await get().start(deployId, c.id, c.label, {}, { force: false, confirmed: true });
      if (begun.kind !== "started") {
        // 没有执行（这一条的设置没填、正在执行别的命令…）：记下原因，接着做后面的
        patch(i, { state: "failed", error: begun.message });
        continue;
      }
      await begun.done;
      const run = get().runs[deployId];
      if (!run || run.command !== c.id || run.status === "running") patch(i, { state: "failed", error: "没有执行（有别的命令正在运行）" });
      else patch(i, { state: run.status === "ok" ? "ok" : run.status === "cancelled" ? "cancelled" : "failed", error: run.error, runId: run.runId });
      // 用户取消了：后面的不再做（取消的意思是「停下来」，不是「跳过这一条」）
      if (run?.command === c.id && run.status === "cancelled") {
        for (let k = i + 1; k < commands.length; k++) patch(k, { state: "skipped" });
        break;
      }
    }
    set((s) => (s.plans[deployId] ? { plans: { ...s.plans, [deployId]: { ...s.plans[deployId], running: false } } } : s));
  },

  dismissPlan: (deployId) =>
    set((s) => {
      if (!s.plans[deployId] || s.plans[deployId].running) return s;
      const plans = { ...s.plans };
      delete plans[deployId];
      return { plans };
    }),

  cancel: async (deployId) => {
    const run = get().runs[deployId];
    if (!run || run.status !== "running") return;
    set((s) => ({ runs: { ...s.runs, [deployId]: { ...run, ...s.runs[deployId], cancelling: true } } }));
    await deployApi.cancel(run.runId).catch(() => false);
  },
}));
