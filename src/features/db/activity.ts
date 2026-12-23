// 这条数据库连接上正在进行的事（查询在执行、在转储、在导入…）。DbView 记着，里面的各个部分登记、查问：
// - 一条连接同时只能执行一条语句：别的地方在等的时候说清在等谁（原来只有一个转圈，不知道为什么半天不出来）
// - 关掉标签会中断的后台任务：关之前问一句
import { createContext, useContext, useEffect, useId, useRef, useState } from "react";

import { dbApi } from "../../lib/ipc";

export interface Activity {
  /** 属于哪个小标签（它的 id）；整个连接的是 "conn" */
  scope: string;
  /** 给人看的名字：查询 2、转储 shop */
  label: string;
  /** 占着这条连接：它做完之前别的语句要等 */
  blocks: boolean;
  /** 后台任务：关掉它所在的标签（或者整个连接）就会中断 */
  job: boolean;
  /** 先后（先开始的小） */
  seq: number;
}

export interface ActivityHub {
  scope: string;
  all: Record<string, Activity>;
  set: (key: string, a: Omit<Activity, "seq"> | null) => void;
}

export const ActivityContext = createContext<ActivityHub | null>(null);

/** 占着这条连接、比 key 这件事先开始的那一件叫什么（key 没登记过 = 所有占着连接的里面最早的那件） */
export function blockedBy(all: Record<string, Activity>, key: string): string | null {
  const me = all[key];
  let first: Activity | null = null;
  for (const [k, a] of Object.entries(all)) {
    if (k === key || !a.blocks) continue;
    if (me && a.seq > me.seq) continue;
    if (!first || a.seq < first.seq) first = a;
  }
  return first ? first.label : null;
}

/**
 * 登记「这里有件事正在进行」，顺带得到「这条连接上挡在它前面的是谁」（没有就是 null）。
 * active 为 false 时不登记，只查问
 */
export function useActivity(active: boolean, label: string, opts: { blocks?: boolean; job?: boolean } = {}): string | null {
  const hub = useContext(ActivityContext);
  const key = useId();
  const { blocks = false, job = false } = opts;
  const set = hub?.set;
  const scope = hub?.scope;
  useEffect(() => {
    if (!active || !set || scope === undefined) return;
    set(key, { scope, label, blocks, job });
    return () => set(key, null);
  }, [active, set, scope, key, label, blocks, job]);
  return hub ? blockedBy(hub.all, key) : null;
}

/**
 * 对话框「放到后台」的那点状态。另外：任务还在进行的时候这个部件没了（它所在的标签关了、连接关了），
 * 就请后端取消这个任务——不然它在后台接着跑，界面上却再也看不到、也停不了
 */
export function useBackground(jobId: string | null) {
  const [hidden, setHidden] = useState(false);
  const running = useRef(jobId);
  useEffect(() => {
    running.current = jobId;
  });
  useEffect(
    () => () => {
      if (running.current) void dbApi.transferCancel(running.current).catch(() => {});
    },
    [],
  );
  return { hidden, hide: () => setHidden(true), show: () => setHidden(false) };
}
