// 「转储 SQL 文件」和「运行 SQL 文件」两个对话框。文件读写、拆语句、执行都在后端，这里只管选项、进度和结果。
import { listen } from "@tauri-apps/api/event";
import { CircleAlert, CircleCheck, FolderOpen, Loader2, ShieldAlert, TriangleAlert } from "lucide-react";
import { useEffect, useState } from "react";

import { Button, Checkbox, FileInput, Modal } from "../../components/ui";
import { dbApi, errorMessage, type ConnectionKind, type DbDumpOptions, type DbDumpSummary, type DbJobProgress, type DbRunFileSummary, type DbSchema, type DbTable } from "../../lib/ipc";
import { useActivity, useBackground } from "./activity";
import { canPickSchema } from "./dialect";
import { BackgroundButton, JobChip } from "./JobChip";
import { namespaceLabel } from "./Manage";

let jobSeq = 0;
const newJobId = () => `sqlfile-${Date.now().toString(36)}-${++jobSeq}`;

function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function fmtSecs(ms: number): string {
  return ms < 60_000 ? `${(ms / 1000).toFixed(1)} 秒` : `${Math.floor(ms / 60_000)} 分 ${Math.round((ms % 60_000) / 1000)} 秒`;
}

/** 订阅某个任务的进度 */
function useJob(jobId: string | null): DbJobProgress | null {
  const [p, setP] = useState<DbJobProgress | null>(null);
  useEffect(() => {
    if (!jobId) return;
    let off: (() => void) | undefined;
    let gone = false;
    listen<DbJobProgress>("db://transfer", (e) => {
      if (e.payload.jobId === jobId) setP(e.payload);
    })
      .then((un) => {
        if (gone) un();
        else off = un;
      })
      .catch(() => {});
    return () => {
      gone = true;
      off?.();
    };
  }, [jobId]);
  return p && p.jobId === jobId ? p : null;
}

async function reveal(path: string) {
  const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
  await revealItemInDir(path).catch(() => {});
}

function Notes({ notes }: { notes: string[] }) {
  if (notes.length === 0) return null;
  return (
    <ul className="mt-2 space-y-1 rounded bg-amber-400/15 px-2 py-1.5 text-amber-800" data-job-notes>
      {notes.map((n) => (
        <li key={n} className="flex items-start gap-1.5">
          <TriangleAlert size={12} className="mt-0.5 shrink-0" /> <span className="selectable">{n}</span>
        </li>
      ))}
    </ul>
  );
}

function Radios<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: readonly { value: T; label: string }[]; onChange: (v: T) => void }) {
  return (
    <div role="radiogroup" aria-label={label} className="flex flex-wrap gap-1">
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          className={`rounded border px-2.5 py-1 ${value === o.value ? "border-accent bg-accent/10 text-accent" : "border-line text-muted hover:bg-hover"}`}
          onClick={() => onChange(o.value)}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

// ---------------- 转储 SQL 文件 ----------------

const CONTENTS = [
  { value: "all", label: "结构和数据" },
  { value: "structure", label: "仅结构" },
  { value: "data", label: "仅数据" },
] as const;

type DumpState = { phase: "options" } | { phase: "running"; jobId: string; path: string } | { phase: "done"; summary: DbDumpSummary } | { phase: "error"; message: string };

/**
 * 转储 SQL 文件。`only` 给了就是只转储这几张表（从表的右键菜单进来）；
 * 没给就是整个库，对话框里可以改成只挑其中几张
 */
export function DumpDialog({ connId, kind, schema, only, tables, onClose }: { connId: string; kind: ConnectionKind; schema: string; only?: string[]; tables: DbTable[] | undefined; onClose: () => void }) {
  const [state, setState] = useState<DumpState>({ phase: "options" });
  const [content, setContent] = useState<DbDumpOptions["content"]>("all");
  const [dropFirst, setDropFirst] = useState(true);
  const [stripDefiner, setStripDefiner] = useState(true);
  // 整库时可以改成「只要其中几张」：null = 整个库
  const [picked, setPicked] = useState<Set<string> | null>(null);
  const job = useJob(state.phase === "running" ? state.jobId : null);
  // 进行中可以放到后台；这条连接上别的语句要等它
  const bg = useBackground(state.phase === "running" ? state.jobId : null);
  useActivity(state.phase === "running", `转储 ${schema}`, { job: true, blocks: true });
  const hidden = bg.hidden && state.phase !== "options";
  const ns = namespaceLabel(kind);
  const chosen = only ?? (picked ? [...picked] : null);
  const sameName = kind === "postgres" || kind === "kingbase" || kind === "click_house" || kind === "sql_server";

  const start = async () => {
    const { save } = await import("@tauri-apps/plugin-dialog");
    const { downloadDir, join } = await import("@tauri-apps/api/path");
    const dir = await downloadDir().catch(() => undefined);
    const base = chosen?.length === 1 ? chosen[0] : schema;
    const name = `${base.replace(/[\\/:*?"<>|]/g, "_")}.sql`;
    const path = await save({ title: "转储到", defaultPath: dir ? await join(dir, name) : name, filters: [{ name: "SQL 文件", extensions: ["sql"] }] }).catch(() => null);
    if (!path) return;
    const jobId = newJobId();
    setState({ phase: "running", jobId, path });
    try {
      const summary = await dbApi.dump(jobId, connId, schema, path, { content, tables: chosen, dropFirst, stripDefiner });
      setState({ phase: "done", summary });
    } catch (e) {
      const cancelled = (e as { code?: string })?.code === "cancelled";
      setState(cancelled ? { phase: "options" } : { phase: "error", message: errorMessage(e) });
    }
  };

  return (
    <>
    <Modal
      open={!hidden}
      onOpenChange={(o) => !o && state.phase !== "running" && onClose()}
      title="转储 SQL 文件"
      width={500}
      footer={
        state.phase === "options" ? (
          <>
            <Button onClick={onClose}>取消</Button>
            <Button variant="primary" disabled={chosen?.length === 0} onClick={() => void start()}>
              选择保存位置并开始
            </Button>
          </>
        ) : state.phase === "running" ? (
          <>
            <BackgroundButton onClick={bg.hide} />
            <Button onClick={() => void dbApi.transferCancel(state.jobId)}>取消转储</Button>
          </>
        ) : (
          <>
            {state.phase === "done" && (
              <Button onClick={() => void reveal(state.summary.path)}>
                <FolderOpen size={13} /> 在文件夹中显示
              </Button>
            )}
            {state.phase === "error" && <Button onClick={() => setState({ phase: "options" })}>返回</Button>}
            <Button variant="primary" onClick={onClose}>
              关闭
            </Button>
          </>
        )
      }
    >
      <div className="py-1 text-[12px] leading-relaxed" data-dump={state.phase}>
        {state.phase === "options" && (
          <>
            <div className="mb-3">
              {only ? (
                <>
                  只转储{ns}「<span className="font-mono">{schema}</span>」里的 <span className="font-mono font-semibold">{only.join("、")}</span>
                  <span className="text-muted">（表上的索引、触发器跟着一起）</span>
                </>
              ) : (
                <>
                  转储{picked ? "" : "整个"}
                  {ns}「<span className="font-mono font-semibold">{schema}</span>」
                  <span className="text-muted">{picked ? `里选中的 ${picked.size} 张表 / 视图` : "：表、视图、存储过程、函数、触发器"}</span>
                </>
              )}
            </div>
            <div className="mb-2.5 flex items-center gap-2">
              <span className="text-muted">内容</span>
              <Radios label="内容" value={content} options={CONTENTS} onChange={setContent} />
            </div>
            {content !== "data" && <Checkbox checked={dropFirst} onChange={setDropFirst} label="建之前先删掉同名的表（导回去时覆盖旧的）" />}
            {kind === "mysql" && content !== "data" && <Checkbox checked={stripDefiner} onChange={setStripDefiner} label="去掉视图、存储过程里的 DEFINER（换一台服务器 / 换账号导入不会报账号不存在）" />}
            {!only && tables && tables.length > 0 && (
              <div className="mt-1">
                <Checkbox
                  checked={picked !== null}
                  onChange={(on) => setPicked(on ? new Set(tables.map((t) => t.name)) : null)}
                  label="只转储其中几张表（不勾 = 整个库，存储过程、函数也带上）"
                />
                {picked && (
                  <div className="mt-1 max-h-40 overflow-auto rounded border border-line px-2 py-1" data-dump-pick>
                    <div className="mb-1 flex gap-2 text-[11px] text-accent">
                      <button type="button" className="hover:underline" onClick={() => setPicked(new Set(tables.map((t) => t.name)))}>
                        全选
                      </button>
                      <button type="button" className="hover:underline" onClick={() => setPicked(new Set())}>
                        全不选
                      </button>
                      <span className="text-muted">已选 {picked.size} / {tables.length}</span>
                    </div>
                    {tables.map((t) => (
                      <label key={t.name} className="flex h-6 items-center gap-1.5">
                        <input
                          type="checkbox"
                          checked={picked.has(t.name)}
                          onChange={(e) =>
                            setPicked((p) => {
                              const n = new Set(p ?? []);
                              if (e.target.checked) n.add(t.name);
                              else n.delete(t.name);
                              return n;
                            })
                          }
                        />
                        <span className="truncate font-mono">{t.name}</span>
                        {t.kind === "view" && <span className="text-[11px] text-muted">视图</span>}
                      </label>
                    ))}
                  </div>
                )}
              </div>
            )}
            {sameName && (
              <div className="mt-2 text-[11px] text-muted">
                这种数据库的转储文件里对象都带着{ns}名：导回去时会建在同名的{ns}「{schema}」里（没有会自动建）。
              </div>
            )}
            {kind === "sql_server" && (
              <div className="mt-2 flex items-start gap-1.5 rounded bg-amber-400/15 px-2 py-1.5 text-amber-800">
                <TriangleAlert size={12} className="mt-0.5 shrink-0" />
                <span>SQL Server 的转储还没有在真实的服务器上验证过，外键和 CHECK 约束不会带上。重要的数据请同时用 SSMS 备份一份。</span>
              </div>
            )}
          </>
        )}
        {state.phase === "running" && (
          <div>
            <div className="flex items-center gap-2">
              <Loader2 size={14} className="animate-spin text-muted" />
              <span>
                正在转储…{job?.total ? ` 第 ${Math.min((job.done ?? 0) + 1, job.total)} / ${job.total} 张` : ""}
                {job?.label ? `：${job.label}` : ""}
              </span>
            </div>
            <div className="mt-1 pl-6 text-muted">已写出 {(job?.rows ?? 0).toLocaleString()} 行数据</div>
          </div>
        )}
        {state.phase === "done" && (
          <>
            <div className="flex items-center gap-1.5 text-green-700">
              <CircleCheck size={14} /> 转储完成：{state.summary.tables} 张表
              {state.summary.views > 0 && `、${state.summary.views} 个视图`}
              {state.summary.routines > 0 && `、${state.summary.routines} 个其他对象`}，{state.summary.rows.toLocaleString()} 行数据
            </div>
            <div className="mt-1 text-muted">
              {fmtBytes(state.summary.bytes)}，用时 {fmtSecs(state.summary.elapsedMs)}
            </div>
            <div className="selectable mt-1 font-mono text-[11px] break-all text-muted">{state.summary.path}</div>
            <Notes notes={state.summary.notes} />
          </>
        )}
        {state.phase === "error" && (
          <div className="flex items-start gap-1.5 text-danger">
            <CircleAlert size={14} className="mt-0.5 shrink-0" />
            <span className="selectable whitespace-pre-wrap">转储失败，没有生成文件：{state.message}</span>
          </div>
        )}
      </div>
    </Modal>
      {hidden && (
        <JobChip
          title={`转储 ${schema}`}
          state={state.phase === "running" ? "running" : state.phase === "done" ? "done" : "error"}
          detail={
            state.phase === "running"
              ? job?.total
                ? `第 ${Math.min((job.done ?? 0) + 1, job.total)} / ${job.total} 张表`
                : "进行中"
              : state.phase === "done"
                ? "做完了，点开查看"
                : "没做成，点开看原因"
          }
          onOpen={bg.show}
        />
      )}
    </>
  );
}

// ---------------- 运行 SQL 文件 ----------------

type RunState = { phase: "options" } | { phase: "running"; jobId: string } | { phase: "done"; summary: DbRunFileSummary } | { phase: "error"; message: string };

/** 运行 SQL 文件。`schema`：在哪个库 / 模式里执行（从库的右键菜单进来时有） */
export function RunSqlFileDialog({
  connId,
  kind,
  schema,
  schemas,
  protectedConn,
  onClose,
  onDone,
}: {
  connId: string;
  kind: ConnectionKind;
  schema: string | null;
  /** 这个连接上有哪些库 / 模式：给了就能在对话框里改「在哪个里面执行」 */
  schemas?: DbSchema[];
  protectedConn: boolean;
  onClose: () => void;
  onDone: () => void;
}) {
  const [state, setState] = useState<RunState>({ phase: "options" });
  const [path, setPath] = useState("");
  const [keepGoing, setKeepGoing] = useState(false);
  const [sure, setSure] = useState(false);
  const job = useJob(state.phase === "running" ? state.jobId : null);
  // 进行中可以放到后台。MySQL / PostgreSQL / SQL Server 是另开一条连接跑的，不挡着这条连接；ClickHouse / SQLite 是在这条连接上跑
  const bg = useBackground(state.phase === "running" ? state.jobId : null);
  useActivity(state.phase === "running", "运行 SQL 文件", { job: true, blocks: kind === "sqlite" || kind === "click_house" });
  const hidden = bg.hidden && state.phase !== "options";
  const ns = namespaceLabel(kind);
  const fileName = path.split(/[\\/]/).pop() ?? "";
  // 在哪个库 / 模式里执行：从哪里进来的就默认是哪个，这里可以改
  const [picked, setPicked] = useState(schema);
  const choices = canPickSchema(kind) ? (schemas ?? []).filter((x) => !x.isSystem || x.name === picked) : [];
  // SQL Server 没有「切到某个模式」这回事（默认模式跟着账号走）：不带模式名的对象建在账号默认的模式里
  const target = kind === "sql_server" ? null : picked;
  const unpicked =
    kind === "mysql"
      ? "文件里要自己带着数据库名或者有 USE，否则会报「没有选择数据库」"
      : kind === "click_house"
        ? "不带数据库名的表会建在 default 库里"
        : "不带模式名的对象会建在默认的模式里（一般是 public）";

  const start = async () => {
    const jobId = newJobId();
    setState({ phase: "running", jobId });
    try {
      // 生产连接：上面那个勾就是确认
      const summary = await dbApi.runSqlFile(jobId, connId, path.trim(), { schema: target, continueOnError: keepGoing }, protectedConn && sure);
      setState({ phase: "done", summary });
    } catch (e) {
      setState({ phase: "error", message: errorMessage(e) });
    }
  };
  // 跑过了（哪怕只跑了一半）：关掉时让外面刷新对象树
  const close = () => {
    if (state.phase === "done" || state.phase === "error") onDone();
    onClose();
  };
  const pct = job?.total ? Math.min(100, Math.round(((job.done ?? 0) / job.total) * 100)) : 0;
  const s = state.phase === "done" ? state.summary : null;
  const clean = s && s.failed === 0 && !s.cancelled && !s.stopped && !s.rolledBack;

  return (
    <>
    <Modal
      open={!hidden}
      onOpenChange={(o) => !o && state.phase !== "running" && close()}
      title="运行 SQL 文件"
      width={540}
      footer={
        state.phase === "options" ? (
          <>
            <Button onClick={onClose}>取消</Button>
            <Button variant={protectedConn ? "danger" : "primary"} disabled={!path.trim() || (protectedConn && !sure)} onClick={() => void start()}>
              开始
            </Button>
          </>
        ) : state.phase === "running" ? (
          <>
            <BackgroundButton onClick={bg.hide} />
            <Button onClick={() => void dbApi.transferCancel(state.jobId)}>停止</Button>
          </>
        ) : (
          <>
            {state.phase === "error" && <Button onClick={() => setState({ phase: "options" })}>返回</Button>}
            <Button variant="primary" onClick={close}>
              关闭
            </Button>
          </>
        )
      }
    >
      <div className="py-1 text-[12px] leading-relaxed" data-run-file={state.phase}>
        {state.phase === "options" && (
          <>
            {protectedConn && (
              <div className="mb-2 flex items-center gap-1.5 rounded bg-danger/10 px-2 py-1.5 text-danger">
                <ShieldAlert size={13} className="shrink-0" /> 这是生产环境的连接：文件里的语句会直接执行，不会逐条确认
              </div>
            )}
            <div className="mb-1 text-muted">要运行的文件（.sql；Navicat、mysqldump、pg_dump 导出的都可以）</div>
            <FileInput label="SQL 文件" title="选择要运行的 SQL 文件" value={path} onChange={setPath} placeholder="选择或粘贴文件路径" filters={[{ name: "SQL 文件", extensions: ["sql", "txt"] }, { name: "所有文件", extensions: ["*"] }]} />
            <div className="mt-3">
              {choices.length > 0 ? (
                <>
                  <span className="flex flex-wrap items-center gap-1.5">
                    在{ns}
                    <select
                      aria-label={`在哪个${ns}里执行`}
                      value={picked ?? ""}
                      onChange={(e) => setPicked(e.target.value || null)}
                      className="h-6 max-w-[220px] rounded border border-line bg-bg px-1 font-mono text-[12px] outline-none focus:border-accent"
                    >
                      <option value="">（不指定）</option>
                      {picked && !choices.some((x) => x.name === picked) && <option value={picked}>{picked}</option>}
                      {choices.map((x) => (
                        <option key={x.name} value={x.name}>
                          {x.name}
                        </option>
                      ))}
                    </select>
                    里执行
                    <span className="text-muted">（文件里自己指定了{ns}的语句按文件里的来）</span>
                  </span>
                  {!target && (
                    <div className="mt-1 text-[11px] text-amber-800" data-run-unpicked>
                      没有指定{ns}：{unpicked}。
                    </div>
                  )}
                </>
              ) : target ? (
                <>
                  在{ns}「<span className="font-mono font-semibold">{target}</span>」里执行
                  <span className="text-muted">（文件里自己指定了{ns}的语句按文件里的来）</span>
                </>
              ) : kind === "sql_server" ? (
                <span className="text-muted">文件里带着模式名的对象按文件里的来；没带的建在这个账号默认的模式里（一般是 dbo）</span>
              ) : (
                <span className="text-muted">没有指定{ns}：文件里的语句要自己带上{ns}名，或者先 USE</span>
              )}
            </div>
            <div className="mt-1">
              <Checkbox checked={keepGoing} onChange={setKeepGoing} label="遇到错误继续执行后面的语句（不勾 = 出错就停下）" />
              {protectedConn && <Checkbox checked={sure} onChange={setSure} label="我确认要在这个生产环境的连接上运行这个文件" />}
            </div>
            <div className="mt-1 text-[11px] text-muted">
              文件在另开的一条连接上运行，不影响你正在用的查询页。执行过的语句不会因为后面出错而撤销（文件里自己用事务包起来的那一段除外）。大文件可以随时点「停止」。
            </div>
          </>
        )}
        {state.phase === "running" && (
          <div>
            <div className="flex items-center gap-2">
              <Loader2 size={14} className="animate-spin text-muted" />
              <span>
                正在运行 <span className="font-mono">{fileName}</span>… 已执行 {(job?.rows ?? 0).toLocaleString()} 条语句
              </span>
            </div>
            <div className="mt-2 h-1.5 overflow-hidden rounded bg-hover" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100}>
              <div className="h-full bg-accent transition-[width]" style={{ width: `${pct}%` }} />
            </div>
            <div className="mt-1 text-[11px] text-muted">
              {job?.total ? `${fmtBytes(job.done ?? 0)} / ${fmtBytes(job.total)}（${pct}%）` : "正在读取文件…"}
            </div>
          </div>
        )}
        {s && (
          <>
            <div className={`flex items-center gap-1.5 ${clean ? "text-green-700" : "text-danger"}`}>
              {clean ? <CircleCheck size={14} /> : <CircleAlert size={14} />}
              <span data-run-result>
                {s.cancelled ? "已停止：" : s.stopped ? "出错后停下了：" : clean ? "运行完成：" : s.failed > 0 ? "运行完了，但有语句失败：" : "运行完了，但文件里的事务没有提交："}
                成功 {s.statements.toLocaleString()} 条{s.failed > 0 && `，失败 ${s.failed.toLocaleString()} 条`}
              </span>
            </div>
            <div className="mt-1 text-muted">
              用时 {fmtSecs(s.elapsedMs)}，文件 {fmtBytes(s.bytes)}（按 {s.encoding} 读取）
              {(s.cancelled || s.stopped) && (s.rolledBack ? "。后面的语句没有执行" : "。前面执行成功的语句已经生效，后面的没有执行")}
            </div>
            {s.errors.length > 0 && (
              <div className="mt-2 max-h-52 overflow-auto rounded border border-line" data-run-errors>
                {s.errors.map((e, i) => (
                  <div key={i} className="border-b border-line/60 px-2 py-1.5 last:border-b-0">
                    <div className="selectable text-danger">
                      第 {e.line} 行：{e.message}
                    </div>
                    <div className="selectable mt-0.5 font-mono text-[11px] break-all text-muted">{e.statement}</div>
                  </div>
                ))}
                {s.failed > s.errors.length && <div className="px-2 py-1 text-[11px] text-muted">还有 {s.failed - s.errors.length} 条错误没有列出</div>}
              </div>
            )}
            <Notes notes={s.notes} />
          </>
        )}
        {state.phase === "error" && (
          <div className="flex items-start gap-1.5 text-danger">
            <CircleAlert size={14} className="mt-0.5 shrink-0" />
            <span className="selectable whitespace-pre-wrap">没有运行：{state.message}</span>
          </div>
        )}
      </div>
    </Modal>
      {hidden && (
        <JobChip
          title="运行 SQL 文件"
          state={state.phase === "running" ? "running" : state.phase === "done" && clean ? "done" : "error"}
          detail={state.phase === "running" ? `${fileName}：已执行 ${(job?.rows ?? 0).toLocaleString()} 条` : state.phase === "done" && clean ? "做完了，点开查看" : "没全做成，点开看结果"}
          onOpen={bg.show}
        />
      )}
    </>
  );
}
