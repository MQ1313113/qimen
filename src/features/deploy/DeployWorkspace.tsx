// 部署工作区：左边是部署列表，右边是选中的部署（命令按钮、密码、执行进度和日志）。
import { AlertTriangle, Check, CircleSlash, Copy, FolderOpen, History, ListChecks, Loader2, Minus, Pencil, Plus, RefreshCw, Rocket, Trash2, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { Button, Checkbox, ConfirmDialog, Field, Modal, Select, TextInput } from "../../components/ui";
import { deployApi, errorMessage, type DeployCommand, type DeployPackEntry, type DeployParam, type DeployParamOption, type DeployPlan, type DeployRunStatus, type DeployRunSummary, type Deployment } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy, type DeployRun, type PlanItem, type PlanRun, type RunNode, type RunStep } from "../../stores/deploy";
import { PromptHost } from "../ssh/PromptDialogs";
import { DeployEditor, ParamInput } from "./DeployEditor";

export function DeployWorkspace({ sidebarWidth, switcher }: { sidebarWidth: number; switcher: React.ReactNode }) {
  const { packs, deployments, loaded, error, load } = useDeploy();
  const runs = useDeploy((s) => s.runs);
  const [selected, setSelected] = useState<string | null>(null);
  const [editor, setEditor] = useState<{ editing: Deployment | null } | null>(null);

  useEffect(() => {
    void load();
  }, [load]);

  const current = deployments.find((d) => d.id === selected) ?? deployments[0] ?? null;
  const broken = packs.filter((e) => e.error);
  const canCreate = packs.some((e) => e.pack);

  return (
    <div className="flex h-full bg-bg text-[12px]" data-deploy-workspace>
      {/* 和连接那一侧的侧栏一样宽，切换时最上面的开关不会跳 */}
      <aside className="flex shrink-0 flex-col border-r border-line bg-panel" style={{ width: sidebarWidth }}>
        {switcher}
        <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-2">
          <span className="text-muted">{deployments.length} 个部署</span>
          <span className="ml-auto">
            <Button variant="primary" disabled={!canCreate} onClick={() => setEditor({ editing: null })}>
              <Plus size={13} /> 新建部署
            </Button>
          </span>
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-1" role="listbox" aria-label="部署列表">
          {loaded && deployments.length === 0 && <div className="px-2 py-6 text-center text-muted">还没有部署。点上面的「新建部署」开始</div>}
          {deployments.map((d) => {
            const pack = packs.find((e) => e.id === d.packId)?.pack;
            const run = runs[d.id];
            return (
              <button
                key={d.id}
                role="option"
                aria-selected={d.id === current?.id}
                className={`flex w-full items-center gap-2 rounded px-2 py-1.5 text-left ${d.id === current?.id ? "bg-selected" : "hover:bg-hover"}`}
                onClick={() => setSelected(d.id)}
              >
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-medium">{d.name}</span>
                  <span className="block truncate text-[11px] text-muted">
                    {pack?.meta.name ?? `包「${d.packId}」不可用`} · {d.nodes.length} 台
                  </span>
                </span>
                {run?.status === "running" && <Loader2 size={13} className="shrink-0 animate-spin text-accent" aria-label="正在执行" />}
                {d.prod && <span className="shrink-0 rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
              </button>
            );
          })}
        </div>
        {broken.length > 0 && (
          <div className="shrink-0 border-t border-line p-2 text-[11px] text-muted" data-broken-packs>
            <div className="mb-1 flex items-center gap-1 text-danger">
              <AlertTriangle size={12} /> {broken.length} 个部署包没有加载
            </div>
            {broken.map((e) => (
              <div key={e.id} className="truncate" title={e.error ?? ""}>
                {e.id}：{e.error}
              </div>
            ))}
          </div>
        )}
      </aside>

      {/* 补上侧栏拖动条的那 4 像素，右边的内容和连接那一侧对齐 */}
      <main className="ml-1 min-w-0 flex-1">
        {error && <div className="m-3 rounded bg-red-500/10 px-2 py-1.5 text-danger">{error}</div>}
        {current ? (
          <DeploymentDetail key={current.id} deployment={current} entry={packs.find((e) => e.id === current.packId)} onEdit={() => setEditor({ editing: current })} />
        ) : (
          loaded && (
            <div className="flex h-full flex-col items-center justify-center gap-3 text-muted">
              <Rocket size={28} />
              <div>把集群部署到连接树里的服务器上：选一个部署包、填参数、挑服务器、点「安装」</div>
              {!canCreate && <div className="text-danger">没有可用的部署包，暂时不能新建</div>}
            </div>
          )
        )}
      </main>

      {editor && (
        <DeployEditor
          editing={editor.editing}
          packs={packs}
          onClose={() => setEditor(null)}
          onSaved={(d) => {
            setEditor(null);
            setSelected(d.id);
          }}
        />
      )}
    </div>
  );
}

function DeploymentDetail({ deployment: d, entry, onEdit }: { deployment: Deployment; entry: DeployPackEntry | undefined; onEdit: () => void }) {
  const pack = entry?.pack ?? null;
  const run = useDeploy((s) => s.runs[d.id]);
  const start = useDeploy((s) => s.start);
  const remove = useDeploy((s) => s.remove);
  const showHistory = useDeploy((s) => s.showHistory);
  const plan = useDeploy((s) => s.plans[d.id]);
  const runPlan = useDeploy((s) => s.runPlan);
  // 正在执行一条命令，或者「按顺序做」正做到两条之间：都不能再点别的
  const running = run?.status === "running" || !!plan?.running;
  const [history, setHistory] = useState(false);
  const [planning, setPlanning] = useState<DeployPlan | null>(null);

  // 刚打开 Qimen 时这里是空的：把最近一次执行的记录找出来放上（没有记录、读不了都不算事）
  const hasRun = !!run;
  useEffect(() => {
    if (!hasRun) void showHistory(d.id).catch(() => {});
  }, [d.id, hasRun, showHistory]);

  // 能不能执行：保存后（updatedAt 变了）重新查一次
  const stamp = `${d.id}:${d.updatedAt}`;
  const [checked, setChecked] = useState<{ stamp: string; problems: string[] } | null>(null);
  useEffect(() => {
    let gone = false;
    deployApi
      .check(d.id)
      .then((problems) => !gone && setChecked({ stamp, problems }))
      .catch((e) => !gone && setChecked({ stamp, problems: [errorMessage(e)] }));
    return () => {
      gone = true;
    };
  }, [d.id, stamp]);
  const problems = checked?.stamp === stamp ? checked.problems : null;

  // 和同一台服务器上别的部署撞不撞：别的部署改了也会变，所以按「全部部署的最后修改时间」重新查
  const others = useDeploy((s) => s.deployments);
  const clashStamp = `${d.id}:${others.map((x) => `${x.id}@${x.updatedAt}`).join(",")}`;
  const [clash, setClash] = useState<{ stamp: string; list: string[] } | null>(null);
  useEffect(() => {
    let gone = false;
    deployApi
      .conflicts(d.id)
      .then((list) => !gone && setClash({ stamp: clashStamp, list }))
      .catch(() => !gone && setClash({ stamp: clashStamp, list: [] }));
    return () => {
      gone = true;
    };
  }, [d.id, clashStamp]);
  const conflicts = clash?.stamp === clashStamp ? clash.list : [];

  const [asking, setAsking] = useState<DeployCommand | null>(null);
  const [confirm, setConfirm] = useState<{ cmd: DeployCommand; params: Record<string, string>; message: string } | null>(null);
  const [force, setForce] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [copied, setCopied] = useState<{ key: string; error?: string } | null>(null);

  const launch = async (cmd: DeployCommand, params: Record<string, string>, opts: { force: boolean; confirmed: boolean }) => {
    const message = await start(d.id, cmd.id, cmd.label, params, opts);
    if (message) {
      setForce(false);
      setConfirm({ cmd, params, message });
    }
  };
  const click = (cmd: DeployCommand) => (cmd.params.length > 0 ? setAsking(cmd) : void launch(cmd, {}, { force: false, confirmed: false }));
  // 这条命令里有没有「开始前先整体检查」的滚动步骤（有才给「跳过检查」的选项）
  const canForce = (cmd: DeployCommand) => cmd.steps.some((id) => pack?.steps.some((s) => s.id === id && s.mode === "rolling" && s.precheck));

  const copy = async (key: string) => {
    try {
      await deployApi.copySecret(d.id, key);
      setCopied({ key });
    } catch (e) {
      setCopied({ key, error: errorMessage(e) });
    }
  };
  const secretParams = pack?.params.filter((p) => p.type === "password") ?? [];

  return (
    <div className="flex h-full flex-col" data-deployment={d.name}>
      <header className="flex shrink-0 items-center gap-2 border-b border-line px-3 py-2">
        <span className="text-[14px] font-semibold">{d.name}</span>
        {d.prod && <span className="rounded bg-env-prod px-1 text-[10px] text-white">生产</span>}
        <span className="text-muted">
          {pack ? `${pack.meta.name} ${pack.meta.version}` : `部署包「${d.packId}」不可用`}
          {pack?.layouts.find((l) => l.id === d.layout) && ` · ${pack.layouts.find((l) => l.id === d.layout)!.label}`} · {d.nodes.length} 台服务器
        </span>
        {pack && pack.meta.verified.length === 0 && (
          <span className="rounded border border-amber-500/50 px-1 text-[10px] text-amber-600" title="这个部署包还没有在真实服务器上端到端验证过。第一次使用请先在测试环境里跑一遍">
            未经真机验证
          </span>
        )}
        <span className="ml-auto flex gap-1">
          <button className="rounded p-1 text-muted hover:bg-hover" title="执行记录" aria-label="执行记录" onClick={() => setHistory(true)}>
            <History size={14} />
          </button>
          <button className="rounded p-1 text-muted hover:bg-hover disabled:opacity-40" title="编辑部署" aria-label="编辑部署" disabled={running} onClick={onEdit}>
            <Pencil size={14} />
          </button>
          <button className="rounded p-1 text-muted hover:bg-hover hover:text-danger disabled:opacity-40" title="删除部署" aria-label="删除部署" disabled={running} onClick={() => setDeleting(true)}>
            <Trash2 size={14} />
          </button>
        </span>
      </header>

      <div className="shrink-0 border-b border-line px-3 py-2">
        {!pack && <div className="text-danger">{entry?.error ?? "这个部署用的包没有安装，命令无法执行"}</div>}
        {problems && problems.length > 0 && (
          <div className="mb-2 rounded bg-amber-500/10 px-2 py-1.5" role="alert" data-deploy-problems>
            <div className="mb-0.5 flex items-center gap-1 font-medium text-amber-700">
              <AlertTriangle size={13} /> 还不能执行命令，先编辑部署把这些补齐：
            </div>
            {problems.map((p) => (
              <div key={p}>· {p}</div>
            ))}
          </div>
        )}
        {conflicts.length > 0 && (
          <div className="mb-2 rounded bg-amber-500/10 px-2 py-1.5" role="alert" data-deploy-conflicts>
            <div className="mb-0.5 flex items-center gap-1 font-medium text-amber-700">
              <AlertTriangle size={13} /> 和别的部署撞了（装上去多半会互相打架，建议编辑部署把端口 / 目录错开）：
            </div>
            {conflicts.map((c) => (
              <div key={c}>· {c}</div>
            ))}
          </div>
        )}
        {pack && (
          <div className="flex flex-col gap-1.5" data-deploy-commands>
            {(pack.plans ?? []).length > 0 && (
              <div className="flex flex-wrap items-center gap-2">
                {(pack.plans ?? []).map((p) => (
                  <span key={p.id} title={p.hint ?? undefined}>
                    <Button variant="primary" disabled={running || !problems || problems.length > 0} onClick={() => setPlanning(p)}>
                      <ListChecks size={13} /> {p.label}…
                    </Button>
                  </span>
                ))}
                <span className="text-[11px] text-muted">排好了先后，勾上要做的一口气做完；下面的按钮是单独做某一件</span>
              </div>
            )}
            {commandGroups(pack.commands).map((g) => (
              <div key={g.group ?? ""} className="flex flex-wrap items-center gap-2" data-command-group={g.group ?? undefined}>
                {g.group && <span className="w-[76px] shrink-0 text-[11px] text-muted">{g.group}</span>}
                {g.items.map((c) => (
                  <span key={c.id} title={c.hint ?? c.confirm ?? undefined}>
                    <Button
                      variant={c.danger ? "danger" : c.id === pack.commands[0].id && (pack.plans ?? []).length === 0 ? "primary" : "default"}
                      disabled={running || !problems || problems.length > 0}
                      onClick={() => click(c)}
                    >
                      {c.label}
                    </Button>
                  </span>
                ))}
              </div>
            ))}
          </div>
        )}
        {secretParams.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px]" data-deploy-secrets>
            <span className="text-muted">密码（点一下复制，不会显示出来）：</span>
            {secretParams.map((p) =>
              d.secretKeys.includes(p.key) ? (
                <button key={p.key} className="flex items-center gap-1 rounded border border-line px-1.5 py-0.5 hover:bg-hover" title={`复制「${p.label}」到剪贴板`} onClick={() => void copy(p.key)}>
                  <Copy size={11} /> {p.label}
                </button>
              ) : (
                <span key={p.key} className="text-muted" title="还没有保存这个密码">
                  {p.label}（未设置）
                </span>
              ),
            )}
            {copied && (
              <span className={copied.error ? "text-danger" : "text-green-600"} role="status">
                {copied.error ?? `已复制「${secretParams.find((p) => p.key === copied.key)?.label}」，30 秒后自动清空剪贴板`}
              </span>
            )}
          </div>
        )}
      </div>

      {plan && <PlanStrip plan={plan} deployId={d.id} />}
      <div className="min-h-0 flex-1">{run ? <RunPanel run={run} deployment={d} /> : <div className="flex h-full items-center justify-center text-muted">点上面的命令开始。执行过程和每台服务器的输出会显示在这里</div>}</div>

      {planning && pack && (
        <PlanDialog
          plan={planning}
          commands={pack.commands}
          prod={d.prod}
          servers={d.nodes.length}
          onClose={() => setPlanning(null)}
          onRun={(ids) => {
            const p = planning;
            setPlanning(null);
            void runPlan(
              d.id,
              p.label,
              ids.map((id) => ({ id, label: pack.commands.find((c) => c.id === id)?.label ?? id })),
            );
          }}
        />
      )}
      {asking && (
        <CommandDialog
          deployId={d.id}
          command={asking}
          onClose={() => setAsking(null)}
          onRun={(params) => {
            const cmd = asking;
            setAsking(null);
            void launch(cmd, params, { force: false, confirmed: false });
          }}
        />
      )}
      {confirm && (
        <ConfirmDialog
          open
          title={`${confirm.cmd.label}`}
          confirmText="继续"
          message={
            <span className="block">
              <span className="block whitespace-pre-wrap">{confirm.message}</span>
              {canForce(confirm.cmd) && (
                <span className="mt-2 block border-t border-line pt-1">
                  <Checkbox label="跳过开始前的检查（有节点不健康也继续，风险自负）" checked={force} onChange={setForce} />
                </span>
              )}
            </span>
          }
          onClose={() => setConfirm(null)}
          onConfirm={async () => {
            // 不等它跑完：确认框关掉，进度在下面看
            void launch(confirm.cmd, confirm.params, { force, confirmed: true });
          }}
        />
      )}
      {deleting && (
        <ConfirmDialog
          open
          title="删除部署"
          confirmText="删除"
          message={
            <span>
              删除「{d.name}」？<span className="mt-1 block text-muted">只会删掉 Qimen 里的这条记录和保存的密码；服务器上已经部署的东西不会动（要停掉集群请先执行「停止」）。密码删了就找不回来，需要的话先复制出来。</span>
            </span>
          }
          onClose={() => setDeleting(false)}
          onConfirm={() => remove(d.id)}
        />
      )}
      {history && <HistoryDialog deployment={d} running={running} onClose={() => setHistory(false)} />}
      {run && <PromptHost sessionPrefix={`deploy-${run.runId}`} visible={running} />}
    </div>
  );
}

const STATUS_TEXT: Record<DeployRunStatus, string> = { ok: "完成", failed: "失败", cancelled: "已取消", interrupted: "中断（结果未知）" };
const when = (ms: number) => new Date(ms).toLocaleString();
function took(from: number, to: number | null): string {
  if (to === null) return "";
  const s = Math.max(0, Math.round((to - from) / 1000));
  return s < 60 ? `${s} 秒` : `${Math.floor(s / 60)} 分 ${s % 60} 秒`;
}

/** 这个部署以前执行过什么：点一条，把当时的步骤和输出放回右边 */
function HistoryDialog({ deployment: d, running, onClose }: { deployment: Deployment; running: boolean; onClose: () => void }) {
  const showHistory = useDeploy((s) => s.showHistory);
  const [list, setList] = useState<DeployRunSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let gone = false;
    deployApi
      .runs(d.id)
      .then((l) => !gone && setList(l))
      .catch((e) => !gone && setError(errorMessage(e)));
    return () => {
      gone = true;
    };
  }, [d.id]);
  const open = async (runId: string) => {
    try {
      await showHistory(d.id, runId);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title={`执行记录「${d.name}」`} width={560} footer={<Button onClick={onClose}>关闭</Button>}>
      <div className="text-[12px]" data-run-history>
        <p className="mb-2 text-[11px] text-muted">每次执行的步骤和输出都记在这台电脑上（已去掉密码），每个部署保留最近 50 次。记录不进备份文件；删除部署时一起删。</p>
        {error && (
          <div className="mb-2 rounded bg-red-500/10 px-2 py-1.5 text-danger" role="alert">
            {error}
          </div>
        )}
        {running && <div className="mb-2 text-muted">正在执行命令，等它结束才能切换到以前的记录。</div>}
        {list && list.length === 0 && <div className="py-6 text-center text-muted">还没有执行记录</div>}
        <div className="max-h-[50vh] overflow-auto">
          {list?.map((r) => (
            <button key={r.runId} className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-hover disabled:opacity-50" disabled={running} data-run-record={r.status} onClick={() => void open(r.runId)}>
              <span className="w-[150px] shrink-0 text-muted">{when(r.startedAt)}</span>
              <span className="w-[110px] shrink-0 truncate font-medium">{r.label}</span>
              <span className={`shrink-0 ${r.status === "failed" ? "text-danger" : r.status === "ok" ? "text-green-600" : "text-muted"}`}>{STATUS_TEXT[r.status]}</span>
              <span className="shrink-0 text-muted">{took(r.startedAt, r.endedAt)}</span>
              <span className="min-w-0 flex-1 truncate text-[11px] text-muted" title={r.error ?? undefined}>
                {r.error ?? `${r.nodes.length} 台`}
              </span>
            </button>
          ))}
        </div>
      </div>
    </Modal>
  );
}

/** 命令按「组」排好：组按第一次出现的先后；一条都没写组的包就是一整排 */
function commandGroups(commands: DeployCommand[]): { group: string | null; items: DeployCommand[] }[] {
  const out: { group: string | null; items: DeployCommand[] }[] = [];
  for (const c of commands) {
    const g = c.group ?? null;
    const slot = out.find((x) => x.group === g);
    if (slot) slot.items.push(c);
    else out.push({ group: g, items: [c] });
  }
  return out;
}

const PLAN_STATE: Record<PlanItem["state"], string> = { waiting: "还没轮到", running: "正在做", ok: "完成", failed: "失败", cancelled: "已取消", skipped: "没有做" };

/** 「按顺序做一遍」的进度：每一条做得怎么样；做完的可以点开看它的输出 */
function PlanStrip({ plan, deployId }: { plan: PlanRun; deployId: string }) {
  const showHistory = useDeploy((s) => s.showHistory);
  const dismiss = useDeploy((s) => s.dismissPlan);
  const count = (st: PlanItem["state"]) => plan.items.filter((i) => i.state === st).length;
  const done = plan.items.filter((i) => i.state !== "waiting" && i.state !== "running").length;
  const failed = plan.items.filter((i) => i.state === "failed");
  const summary = plan.running
    ? `第 ${Math.min(done + 1, plan.items.length)} / ${plan.items.length} 条`
    : `做完了：${count("ok")} 条成功${count("failed") ? `，${count("failed")} 条失败` : ""}${count("cancelled") ? `，${count("cancelled")} 条取消` : ""}${count("skipped") ? `，${count("skipped")} 条没有做` : ""}`;
  return (
    <div className="shrink-0 border-b border-line px-3 py-1.5" data-deploy-plan={plan.running ? "running" : "done"}>
      <div className="flex items-center gap-2">
        <ListChecks size={13} className="shrink-0 text-muted" />
        <span className="font-medium">{plan.label}</span>
        <span className="text-muted" role="status">
          {summary}
        </span>
        {!plan.running && (
          <button className="ml-auto rounded p-0.5 text-muted hover:bg-hover" title="收起这次的结果" aria-label="收起这次的结果" onClick={() => dismiss(deployId)}>
            <X size={12} />
          </button>
        )}
      </div>
      <ol className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5">
        {plan.items.map((it, i) => (
          <li key={it.id} data-plan-item={it.id} data-plan-state={it.state}>
            <button
              className={`flex items-center gap-1 rounded px-0.5 ${it.runId && !plan.running ? "hover:bg-hover" : "cursor-default"} ${it.state === "failed" ? "text-danger" : it.state === "waiting" || it.state === "skipped" ? "text-muted" : ""}`}
              title={it.runId && !plan.running ? `${PLAN_STATE[it.state]}。点一下看这一条的输出` : PLAN_STATE[it.state]}
              disabled={!it.runId || plan.running}
              onClick={() => it.runId && void showHistory(deployId, it.runId).catch(() => {})}
            >
              {it.state === "running" ? (
                <Loader2 size={12} className="shrink-0 animate-spin text-accent" />
              ) : it.state === "ok" ? (
                <Check size={12} className="shrink-0 text-green-600" />
              ) : it.state === "failed" ? (
                <X size={12} className="shrink-0" />
              ) : it.state === "cancelled" ? (
                <CircleSlash size={12} className="shrink-0 text-muted" />
              ) : (
                <Minus size={12} className="shrink-0" />
              )}
              {i + 1}. {it.label}
            </button>
          </li>
        ))}
      </ol>
      {failed.map((it) => (
        <div key={it.id} className="mt-0.5 text-danger" data-plan-error={it.id}>
          · {it.label}：{it.error ?? "失败"}
        </div>
      ))}
    </div>
  );
}

/** 「按顺序做一遍」：从上到下列出来，勾上要做的。危险的那几条把后果写在下面，点「开始」就算确认过了 */
function PlanDialog(props: { plan: DeployPlan; commands: DeployCommand[]; prod: boolean; servers: number; onClose: () => void; onRun: (ids: string[]) => void }) {
  const { plan, commands } = props;
  const items = plan.commands.map((id) => commands.find((c) => c.id === id)).filter((c): c is DeployCommand => !!c);
  const [picked, setPicked] = useState<Set<string>>(() => new Set(plan.default));
  const toggle = (id: string, on: boolean) =>
    setPicked((s) => {
      const next = new Set(s);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
  const chosen = items.filter((c) => picked.has(c.id));
  return (
    <Modal
      open
      onOpenChange={(o) => !o && props.onClose()}
      title={plan.label}
      width={560}
      footer={
        <>
          <Button onClick={() => setPicked(new Set(items.map((c) => c.id)))}>全选</Button>
          <Button onClick={() => setPicked(new Set())}>全不选</Button>
          <span className="flex-1" />
          <Button onClick={props.onClose}>取消</Button>
          <Button variant="primary" disabled={chosen.length === 0} onClick={() => props.onRun(chosen.map((c) => c.id))}>
            开始（{chosen.length} 条）
          </Button>
        </>
      }
    >
      <div className="text-[12px]">
        {plan.hint && <div className="mb-2 text-muted">{plan.hint}</div>}
        {props.prod && <div className="mb-2 rounded bg-env-prod/10 px-2 py-1 text-danger">【生产环境】会在 {props.servers} 台服务器上执行，请确认勾选的每一条都是你要做的。</div>}
        <ol className="max-h-[52vh] overflow-auto" data-plan-list>
          {items.map((c, i) => (
            <li key={c.id} className="border-b border-line/60 py-0.5 last:border-b-0" data-plan-option={c.id}>
              <div className="flex items-center gap-1.5">
                <span className="w-5 shrink-0 text-right text-muted">{i + 1}.</span>
                <Checkbox label={c.label} checked={picked.has(c.id)} onChange={(v) => toggle(c.id, v)} />
                {c.danger && <span className="rounded border border-danger/50 px-1 text-[10px] text-danger">会改系统设置</span>}
              </div>
              {(picked.has(c.id) && c.danger && c.confirm ? c.confirm : c.hint) && (
                <div className={`mb-1 ml-[26px] text-[11px] ${picked.has(c.id) && c.danger ? "text-amber-700" : "text-muted"}`}>{picked.has(c.id) && c.danger && c.confirm ? c.confirm.replace(/确认继续？$/, "").trim() : c.hint}</div>
              )}
            </li>
          ))}
        </ol>
        <div className="mt-2 text-muted">一条做完再做下一条。某一条失败了会记下来，接着做后面的；中途点「取消」就停在那里，后面的不做。</div>
      </div>
    </Modal>
  );
}

/** 一个参数的输入框：可选的值要到服务器上去问的，先去问、给一个下拉框；问不出来就让用户自己填 */
function RemoteParamInput({ deployId, command, param, value, onChange }: { deployId: string; command: string; param: DeployParam; value: string; onChange: (v: string) => void }) {
  const [attempt, setAttempt] = useState(0);
  const [session] = useState(() => `deploy-opts-${crypto.randomUUID()}`);
  // 结果带着「是第几次问的」：重新读取时旧结果自然作废，显示成「正在读取」
  const [result, setResult] = useState<{ attempt: number; options?: DeployParamOption[]; error?: string } | null>(null);
  const [manual, setManual] = useState(false);
  useEffect(() => {
    let gone = false;
    deployApi
      .paramOptions(deployId, command, param.key, session)
      .then((options) => !gone && setResult({ attempt, options }))
      .catch((e) => !gone && setResult({ attempt, error: errorMessage(e) }));
    return () => {
      gone = true;
    };
  }, [deployId, command, param.key, session, attempt]);
  const current = result?.attempt === attempt ? result : null;
  const options = current?.options ?? [];
  const reload = (
    <button type="button" className="shrink-0 rounded p-1 text-muted hover:bg-hover disabled:opacity-40" title="重新读取" aria-label={`重新读取${param.label}`} disabled={!current} onClick={() => setAttempt((n) => n + 1)}>
      <RefreshCw size={13} />
    </button>
  );
  return (
    <span className="flex flex-col gap-1" data-remote-param={param.key}>
      <span className="flex items-center gap-1">
        {!current ? (
          <span className="flex h-7 flex-1 items-center gap-1.5 text-muted" role="status">
            <Loader2 size={13} className="animate-spin" /> 正在从服务器上读取…
          </span>
        ) : manual || options.length === 0 ? (
          <TextInput aria-label={param.label} value={value} onChange={(e) => onChange(e.target.value)} />
        ) : (
          <span className="flex-1" aria-label={param.label}>
            <Select value={value} onChange={onChange} options={[{ value: "", label: "请选择…" }, ...options.map((o) => ({ value: o.value, label: o.label }))]} />
          </span>
        )}
        {reload}
      </span>
      {current?.error && <span className="text-[11px] text-danger">没能从服务器上读出来：{current.error}。可以点右边重新读取，或者直接手填</span>}
      {current && !current.error && options.length === 0 && <span className="text-[11px] text-amber-700">服务器上没有找到可以选的。确认之后可以手填</span>}
      {current && options.length > 0 && (
        <button type="button" className="self-start text-[11px] text-accent hover:underline" onClick={() => setManual((m) => !m)}>
          {manual ? "从列表里选" : "列表里没有？手动填写"}
        </button>
      )}
      <PromptHost sessionPrefix={session} visible />
    </span>
  );
}

/** 命令自己的参数（如升级的镜像） */
function CommandDialog({ deployId, command, onClose, onRun }: { deployId: string; command: DeployCommand; onClose: () => void; onRun: (params: Record<string, string>) => void }) {
  const [values, setValues] = useState<Record<string, string>>(() => Object.fromEntries(command.params.map((p) => [p.key, p.default ?? (p.type === "bool" ? "false" : "")])));
  const missing = command.params.some((p) => p.required && !values[p.key]?.trim());
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={command.label}
      width={460}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" type="submit" form="deploy-command-form" disabled={missing}>
            执行
          </Button>
        </>
      }
    >
      <form
        id="deploy-command-form"
        className="text-[12px]"
        onSubmit={(e) => {
          e.preventDefault();
          onRun(values);
        }}
      >
        {command.hint && <div className="mb-3 text-muted">{command.hint}</div>}
        {command.params.map((p) => (
          <Field key={p.key} label={p.label} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
            {p.optionsFrom ? (
              <RemoteParamInput deployId={deployId} command={command.id} param={p} value={values[p.key] ?? ""} onChange={(v) => setValues((s) => ({ ...s, [p.key]: v }))} />
            ) : (
              <ParamInput param={p} value={values[p.key] ?? ""} onChange={(v) => setValues((s) => ({ ...s, [p.key]: v }))} />
            )}
          </Field>
        ))}
      </form>
    </Modal>
  );
}

const STATE_TEXT: Record<RunNode["state"], string> = { running: "进行中", ok: "完成", failed: "失败", skipped: "没有动" };

function StepIcon({ step }: { step: RunStep }) {
  if (step.ok === null) return <Loader2 size={13} className="shrink-0 animate-spin text-accent" aria-label="进行中" />;
  if (step.ok) return <Check size={13} className="shrink-0 text-green-600" aria-label="完成" />;
  return <X size={13} className="shrink-0 text-danger" aria-label="失败" />;
}

function RunPanel({ run, deployment }: { run: DeployRun; deployment: Deployment }) {
  const connections = useConnections((s) => s.connections);
  const cancel = useDeploy((s) => s.cancel);
  const past = run.history;
  const nameOf = useMemo(() => {
    const m = new Map(connections.map((c) => [c.id, c.name]));
    // 以前的记录：连接可能已经改名或删掉了，退回到当时记下的名字。
    // 一台服务器上起了多个节点时，节点 ID 是「连接 ID#序号」：显示成「连接名 #序号」
    return (id: string) => {
      const [conn, k] = id.split("#");
      const name = m.get(conn);
      return name ? (k ? `${name} #${k}` : name) : (past?.nodeNames[id] ?? id);
    };
  }, [connections, past]);
  const reveal = async () => {
    if (!past) return;
    const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
    await revealItemInDir(past.path).catch(() => {});
  };
  // 可以按哪些节点筛输出：以这次执行里实际出现的节点为准（单机集群时一台服务器上有好几个节点）
  const seen = [...new Set(run.steps.flatMap((st) => st.nodes))];
  const nodeIds = past ? Object.keys(past.nodeNames) : seen.length > 0 ? seen : deployment.nodes.map((n) => n.connId);
  const [only, setOnly] = useState("");
  const lines = only ? run.lines.filter((l) => l.node === only) : run.lines;

  // 停在底部时跟着新输出往下滚；用户往上翻了就不打扰
  const box = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  useEffect(() => {
    const el = box.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  }, [lines.length, only]);

  const elapsed = Math.max(0, Math.round(((run.endedAt ?? run.startedAt) - run.startedAt) / 1000));
  const summary =
    run.status === "running"
      ? run.cancelling
        ? "正在取消…"
        : "执行中…"
      : run.status === "ok"
        ? `已完成（${elapsed} 秒）`
        : run.status === "cancelled"
          ? "已取消（已经做完的步骤不会撤销）"
          : run.status === "interrupted"
            ? "中断：执行到一半 Qimen 退出了，结果未知"
            : "失败";

  return (
    <div className="flex h-full" data-deploy-run={run.status}>
      <div className="flex w-[340px] shrink-0 flex-col border-r border-line">
        <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-3">
          <span className="font-medium">{run.label}</span>
          <span className={run.status === "failed" ? "text-danger" : run.status === "ok" ? "text-green-600" : "text-muted"} role="status">
            {summary}
          </span>
          {run.status === "running" && (
            <span className="ml-auto">
              <Button disabled={run.cancelling} onClick={() => void cancel(deployment.id)}>
                <CircleSlash size={12} /> 取消
              </Button>
            </span>
          )}
        </div>
        {past && (
          <div className="flex shrink-0 items-center gap-2 border-b border-line bg-panel px-3 py-1 text-[11px] text-muted" data-run-past>
            <History size={12} className="shrink-0" />
            <span className="min-w-0 flex-1 truncate">以前的记录 · {when(run.startedAt)}</span>
            <button className="flex shrink-0 items-center gap-1 rounded px-1 hover:bg-hover" title="在文件夹中显示完整的记录文件" onClick={() => void reveal()}>
              <FolderOpen size={12} /> 记录文件
            </button>
          </div>
        )}
        {run.error && (
          <div className="shrink-0 border-b border-line bg-red-500/10 px-3 py-1.5 whitespace-pre-wrap text-danger" role="alert" data-run-error>
            {run.error}
          </div>
        )}
        <div className="min-h-0 flex-1 overflow-auto p-2" data-run-steps>
          {run.steps.map((s) => (
            <div key={s.id} className="mb-2" data-step={s.id} data-step-ok={s.ok === null ? "running" : String(s.ok)}>
              <div className="flex items-center gap-1.5">
                <StepIcon step={s} />
                <span className={s.ok === false ? "text-danger" : ""}>{s.label}</span>
                {s.nodes.length === 0 && s.ok !== null && <span className="text-[11px] text-muted">{s.message ?? "没有需要做的节点"}</span>}
              </div>
              <div className="mt-1 ml-5 flex flex-wrap gap-1">
                {s.nodes.map((id) => {
                  const st = s.states[id];
                  const why = st?.message ?? (st?.health && st.health.state !== "healthy" ? `${st.health.state === "unhealthy" ? "不健康" : "查不出来"}：${st.health.reason}` : null);
                  const tone = !st ? "border-line text-muted" : st.state === "failed" ? "border-danger text-danger" : st.state === "ok" ? "border-green-600/50 text-green-700" : st.state === "skipped" ? "border-line text-muted line-through" : "border-accent text-accent";
                  return (
                    <button
                      key={id}
                      className={`rounded border px-1.5 text-[11px] ${tone} ${only === id ? "bg-selected" : ""}`}
                      title={`${nameOf(id)}：${st ? STATE_TEXT[st.state] : "等待"}${why ? `——${why}` : ""}（点一下只看它的输出）`}
                      data-node-state={st?.state ?? "waiting"}
                      onClick={() => setOnly(only === id ? "" : id)}
                    >
                      {nameOf(id)}
                    </button>
                  );
                })}
              </div>
              {s.nodes.map((id) => {
                const st = s.states[id];
                const why = st?.state === "failed" ? st.message : st?.state === "running" && st.health && st.health.state !== "healthy" ? `${st.health.state === "unhealthy" ? "还不健康" : "查不出来"}：${st.health.reason}` : null;
                return why ? (
                  <div key={id} className={`mt-0.5 ml-5 text-[11px] ${st?.state === "failed" ? "text-danger" : "text-muted"}`}>
                    {nameOf(id)}：{why}
                  </div>
                ) : null;
              })}
            </div>
          ))}
        </div>
      </div>

      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-3 text-muted">
          <span>输出</span>
          <span className="w-44">
            <Select value={only} onChange={setOnly} options={[{ value: "", label: "全部服务器" }, ...nodeIds.map((id) => ({ value: id, label: nameOf(id) }))]} />
          </span>
          <span className="ml-auto text-[11px]">
            {lines.length} 行{run.dropped > 0 && `（更早的 ${run.dropped} 行已省略）`}
            {past?.capped && "（输出太多，后面的当时没有记）"}
          </span>
        </div>
        <div
          ref={box}
          role="log"
          aria-label="命令输出"
          className="min-h-0 flex-1 overflow-auto bg-panel px-3 py-2 font-mono text-[11px] leading-[17px] select-text"
          onScroll={(e) => {
            const el = e.currentTarget;
            pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
          }}
        >
          {lines.length === 0 && <div className="text-muted">{run.status === "running" ? "还没有输出" : "没有输出"}</div>}
          {lines.map((l) => (
            <div key={l.seq} className={`break-all whitespace-pre-wrap ${l.stream === "err" ? "text-danger" : ""}`}>
              <span className="text-muted">[{nameOf(l.node)}] </span>
              {l.text}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
