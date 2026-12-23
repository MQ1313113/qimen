// 导出（CSV / Excel / SQL）与导入 CSV 的界面。文件读写都在后端，这里只管选文件、选项、进度和结果。
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { listen } from "@tauri-apps/api/event";
import { CircleAlert, CircleCheck, Download, FolderOpen, Loader2, ShieldAlert, Upload } from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import { Button, Checkbox, Modal, Select } from "../../components/ui";
import { useActivity, useBackground } from "./activity";
import { BackgroundButton, JobChip } from "./JobChip";
import {
  dbApi,
  errorMessage,
  type DbCell,
  type DbColumn,
  type DbColumnInfo,
  type DbCsvPreview,
  type DbExportFormat,
  type DbExportSummary,
  type DbFilter,
  type DbSort,
} from "../../lib/ipc";

let jobSeq = 0;
const newJobId = () => `job-${Date.now().toString(36)}-${++jobSeq}`;

function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/**
 * 订阅某个任务的进度：已处理的行数；holds = 这个任务读完之前，这条连接上别的语句都要等它
 * （整表导出遇到没有键的表、或者指定了排序时，是一条 SELECT 从头读到尾的）
 */
function useJobProgress(jobId: string | null): { rows: number; holds: boolean } {
  const [p, setP] = useState<{ jobId: string; rows: number; holds: boolean } | null>(null);
  useEffect(() => {
    if (!jobId) return;
    let off: (() => void) | undefined;
    let gone = false;
    listen<{ jobId: string; rows: number; holds?: boolean }>("db://transfer", (e) => {
      const { jobId: id, rows, holds } = e.payload;
      if (id !== jobId) return;
      // 「占着连接」开始读的时候说一次，之后每次进度里都带着（这里的监听可能晚一拍才挂上）
      setP((prev) => ({ jobId: id, rows: Math.max(rows, prev?.jobId === id ? prev.rows : 0), holds: !!holds || (prev?.jobId === id && prev.holds) }));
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
  return p && p.jobId === jobId ? { rows: p.rows, holds: p.holds } : { rows: 0, holds: false };
}

async function reveal(path: string) {
  const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
  await revealItemInDir(path).catch(() => {});
}

// ---------------- 导出 ----------------

export type ExportSource =
  | { type: "table"; schema: string; table: string; sort: DbSort | null; filters: DbFilter[] }
  | { type: "rows"; name: string; columns: DbColumn[]; rows: DbCell[][]; truncated: boolean };

const FORMATS: { value: DbExportFormat; label: string; ext: string; hint: string }[] = [
  { value: "csv", label: "CSV", ext: "csv", hint: "通用；Excel 可直接打开" },
  { value: "xlsx", label: "Excel（.xlsx）", ext: "xlsx", hint: "最多约 104 万行" },
  { value: "sql", label: "SQL（INSERT 语句）", ext: "sql", hint: "可在别的库里重放" },
];

type ExportState =
  | { phase: "running"; jobId: string; path: string }
  | { phase: "done"; summary: DbExportSummary }
  | { phase: "error"; message: string };

/** 「导出」下拉按钮：选格式 → 选保存位置 → 导出（带进度、可取消） */
export function ExportButton({ connId, source, disabled }: { connId: string; source: ExportSource; disabled?: boolean }) {
  const [state, setState] = useState<ExportState | null>(null);
  const { rows, holds } = useJobProgress(state?.phase === "running" ? state.jobId : null);
  // 进行中可以放到后台（整表导出可能要好几分钟）
  const bg = useBackground(state?.phase === "running" ? state.jobId : null);
  const what = source.type === "table" ? source.table : "查询结果";
  // 按键一页一页读的导出不占着连接（页与页之间别的语句插得进来）；一条 SELECT 读到底的那种占着
  useActivity(state?.phase === "running", `导出 ${what}`, { job: true, blocks: holds });
  const scoped = source.type === "table" && source.filters.length > 0;

  const start = async (f: (typeof FORMATS)[number]) => {
    const base = source.type === "table" ? source.table : source.name || "result";
    const { save } = await import("@tauri-apps/plugin-dialog");
    const { downloadDir, join } = await import("@tauri-apps/api/path");
    const dir = await downloadDir().catch(() => undefined);
    const name = `${base}.${f.ext}`;
    const path = await save({ title: "导出到", defaultPath: dir ? await join(dir, name) : name, filters: [{ name: f.label, extensions: [f.ext] }] }).catch(() => null);
    if (!path) return;
    const jobId = newJobId();
    bg.show();
    setState({ phase: "running", jobId, path });
    // CSV 带 BOM：Excel 双击打开时中文不乱码；SQL 带建表语句
    const options = { format: f.value, bom: true, includeDdl: true };
    try {
      const summary =
        source.type === "table"
          ? await dbApi.exportTable(jobId, connId, source.schema, source.table, { sort: source.sort, filters: source.filters }, path, options)
          : await dbApi.exportRows(connId, source.name, source.columns, source.rows, path, options);
      setState({ phase: "done", summary });
    } catch (e) {
      const cancelled = (e as { code?: string })?.code === "cancelled";
      setState(cancelled ? null : { phase: "error", message: errorMessage(e) });
    }
  };

  return (
    <>
      <DropdownMenu.Root>
        <DropdownMenu.Trigger asChild>
          <button className="flex items-center gap-1 rounded px-2 py-0.5 text-[11px] text-muted hover:bg-hover disabled:opacity-50" disabled={disabled}>
            <Download size={12} /> 导出
          </button>
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content align="end" className="min-w-[230px] rounded-md border border-line bg-bg p-1 text-[12px] shadow-lg">
            <div className="px-2 py-1 text-[11px] text-muted">
              {source.type === "table"
                ? scoped
                  ? "导出符合当前筛选的全部行（不只是这一页）"
                  : "导出整张表（不只是这一页）"
                : source.truncated
                  ? `只导出已取回的 ${source.rows.length} 行（结果被截断了）`
                  : `导出这 ${source.rows.length} 行结果`}
            </div>
            {FORMATS.map((f) => (
              <DropdownMenu.Item
                key={f.value}
                className="flex cursor-default items-center gap-2 rounded px-2 py-1 outline-none data-[highlighted]:bg-accent data-[highlighted]:text-white"
                onSelect={() => void start(f)}
              >
                <span>{f.label}</span>
                <span className="ml-auto text-[11px] opacity-70">{f.hint}</span>
              </DropdownMenu.Item>
            ))}
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>

      {state && (
        <Modal
          open={!bg.hidden}
          onOpenChange={(o) => !o && state.phase !== "running" && setState(null)}
          title="导出"
          width={460}
          footer={
            state.phase === "running" ? (
              <>
                <BackgroundButton onClick={bg.hide} />
                <Button onClick={() => void dbApi.transferCancel(state.jobId)}>取消导出</Button>
              </>
            ) : (
              <>
                {state.phase === "done" && (
                  <Button onClick={() => void reveal(state.summary.path)}>
                    <FolderOpen size={13} /> 在文件夹中显示
                  </Button>
                )}
                <Button variant="primary" onClick={() => setState(null)}>
                  关闭
                </Button>
              </>
            )
          }
        >
          <div className="py-1 text-[12px] leading-relaxed" data-export={state.phase}>
            {state.phase === "running" && (
              <div className="flex items-center gap-2">
                <Loader2 size={14} className="animate-spin text-muted" />
                <span>正在导出… 已写入 {rows.toLocaleString()} 行</span>
              </div>
            )}
            {state.phase === "done" && (
              <>
                <div className="flex items-center gap-1.5 text-green-700">
                  <CircleCheck size={14} /> 导出完成：{state.summary.rows.toLocaleString()} 行，{fmtBytes(state.summary.bytes)}，用时 {(state.summary.elapsedMs / 1000).toFixed(1)} 秒
                </div>
                <div className="selectable mt-1 font-mono text-[11px] break-all text-muted">{state.summary.path}</div>
                {state.summary.note && <div className="mt-2 rounded bg-amber-400/20 px-2 py-1 text-amber-800">{state.summary.note}</div>}
              </>
            )}
            {state.phase === "error" && (
              <div className="flex items-start gap-1.5 text-danger">
                <CircleAlert size={14} className="mt-0.5 shrink-0" />
                <span className="selectable whitespace-pre-wrap">导出失败，没有生成文件：{state.message}</span>
              </div>
            )}
          </div>
        </Modal>
      )}
      {state && bg.hidden && (
        <JobChip
          title={`导出 ${what}`}
          state={state.phase === "running" ? "running" : state.phase === "done" ? "done" : "error"}
          detail={state.phase === "running" ? `已写入 ${rows.toLocaleString()} 行` : state.phase === "done" ? "做完了，点开查看" : "没做成，点开看原因"}
          onOpen={bg.show}
        />
      )}
    </>
  );
}

// ---------------- 导入 CSV ----------------

/** 「导入」按钮：选文件后打开导入对话框 */
export function ImportButton(props: { connId: string; schema: string; table: string; protectedConn: boolean; transactional: boolean; disabled?: boolean; title?: string; onDone: () => void }) {
  const [path, setPath] = useState<string | null>(null);
  const pick = async () => {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const p = await open({ title: "选择要导入的 CSV 文件", multiple: false, filters: [{ name: "CSV / 文本", extensions: ["csv", "tsv", "txt"] }, { name: "所有文件", extensions: ["*"] }] }).catch(() => null);
    if (typeof p === "string") setPath(p);
  };
  return (
    <>
      <button className="flex items-center gap-1 rounded px-2 py-0.5 text-[11px] text-muted hover:bg-hover disabled:opacity-50" disabled={props.disabled} title={props.title} onClick={() => void pick()}>
        <Upload size={12} /> 导入
      </button>
      {path && <ImportDialog {...props} path={path} onClose={() => setPath(null)} />}
    </>
  );
}

const SKIP = "";
const DELIMITERS = [
  { value: "", label: "自动识别" },
  { value: ",", label: "逗号 ," },
  { value: "\\t", label: "制表符 Tab" },
  { value: ";", label: "分号 ;" },
  { value: "|", label: "竖线 |" },
];
const ENCODINGS = [
  { value: "", label: "自动识别" },
  { value: "UTF-8", label: "UTF-8" },
  { value: "GBK", label: "GBK / GB18030" },
  { value: "UTF-16LE", label: "UTF-16 LE" },
  { value: "Big5", label: "Big5" },
];

type ImportRun = { phase: "running"; jobId: string } | { phase: "done"; rows: number; elapsedMs: number } | { phase: "error"; message: string };

function ImportDialog({
  connId,
  schema,
  table,
  protectedConn,
  transactional,
  path,
  onClose,
  onDone,
}: {
  connId: string;
  schema: string;
  table: string;
  protectedConn: boolean;
  transactional: boolean;
  path: string;
  onClose: () => void;
  onDone: () => void;
}) {
  const [delimiter, setDelimiter] = useState("");
  const [encoding, setEncoding] = useState("");
  const [header, setHeader] = useState(true);
  const [emptyAsNull, setEmptyAsNull] = useState(true);
  // 预览：请求带指纹，结果对不上指纹就是「读取中」
  const reqKey = JSON.stringify([path, delimiter, encoding, header]);
  const [loaded, setLoaded] = useState<{ key: string; preview?: DbCsvPreview; error?: string } | null>(null);
  const [columns, setColumns] = useState<DbColumnInfo[] | null>(null);
  const [mapOverride, setMapOverride] = useState<{ key: string; mapping: string[] } | null>(null);
  const [run, setRun] = useState<ImportRun | null>(null);
  const { rows: done } = useJobProgress(run?.phase === "running" ? run.jobId : null);

  useEffect(() => {
    let alive = true;
    dbApi
      .importPreview(path, { delimiter: delimiter || null, encoding: encoding || null, header })
      .then((preview) => alive && setLoaded({ key: reqKey, preview }))
      .catch((e) => alive && setLoaded({ key: reqKey, error: errorMessage(e) }));
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reqKey]);
  useEffect(() => {
    let alive = true;
    dbApi
      .columns(connId, schema, table)
      .then((c) => alive && setColumns(c))
      .catch(() => alive && setColumns([]));
    return () => {
      alive = false;
    };
  }, [connId, schema, table]);

  const preview = loaded?.key === reqKey ? loaded.preview : undefined;
  const loadError = loaded?.key === reqKey ? loaded.error : undefined;
  // 默认对应关系：有表头按列名找（不分大小写），没有表头按位置
  const mapKey = `${reqKey}|${(columns ?? []).map((c) => c.name).join(",")}`;
  const defaultMapping = useMemo(() => {
    if (!preview || !columns) return [];
    return preview.headers.map((h, i) => (header ? (columns.find((c) => c.name.toLowerCase() === h.toLowerCase())?.name ?? SKIP) : (columns[i]?.name ?? SKIP)));
  }, [preview, columns, header]);
  const mapping = mapOverride?.key === mapKey ? mapOverride.mapping : defaultMapping;
  const setMapping = (i: number, v: string) => setMapOverride({ key: mapKey, mapping: mapping.map((x, j) => (j === i ? v : x)) });

  const chosen = mapping.filter((m) => m !== SKIP);
  const dup = chosen.find((m, i) => chosen.indexOf(m) !== i);
  const problem = !preview
    ? null
    : preview.garbled
      ? `按 ${preview.encoding} 读不通这个文件，换一个编码再试`
      : preview.totalRows === 0
        ? "文件里没有数据行"
        : chosen.length === 0
          ? "还没有选要导入的列"
          : dup
            ? `表的列「${dup}」被对应了两次`
            : null;
  const running = run?.phase === "running";
  // 进行中可以放到后台；导入是在这条连接上一口气做完的，别的语句要等它
  const bg = useBackground(run?.phase === "running" ? run.jobId : null);
  useActivity(running, `导入 ${table}`, { job: true, blocks: true });
  const hidden = bg.hidden && !!run;

  const start = async () => {
    if (!preview || problem) return;
    const jobId = newJobId();
    setRun({ phase: "running", jobId });
    try {
      const r = await dbApi.importCsv(
        jobId,
        connId,
        schema,
        table,
        path,
        { delimiter: preview.delimiter, encoding: preview.encoding, header, mapping: mapping.map((m) => (m === SKIP ? null : m)), emptyAsNull },
        // 生产连接：用户已经在这个对话框里看到红色提示并点了导入
        true,
      );
      setRun({ phase: "done", rows: r.rows, elapsedMs: r.elapsedMs });
      onDone();
    } catch (e) {
      const cancelled = (e as { code?: string })?.code === "cancelled";
      setRun({ phase: "error", message: cancelled ? (transactional ? "已取消，没有导入任何数据。" : "已取消。") : errorMessage(e) });
    }
  };

  const fileName = path.split(/[\\/]/).pop() ?? path;
  return (
    <>
    <Modal
      open={!hidden}
      onOpenChange={(o) => !o && !running && onClose()}
      title={`导入 CSV → ${schema}.${table}`}
      width={720}
      footer={
        run?.phase === "done" ? (
          <Button variant="primary" onClick={onClose}>
            完成
          </Button>
        ) : running ? (
          <>
            <BackgroundButton onClick={bg.hide} />
            <Button onClick={() => void dbApi.transferCancel(run.jobId)}>取消导入</Button>
          </>
        ) : (
          <>
            {problem && <span className="mr-auto self-center text-[12px] text-danger">{problem}</span>}
            <Button onClick={onClose}>取消</Button>
            <Button variant={protectedConn ? "danger" : "primary"} disabled={!preview || !!problem} onClick={() => void start()}>
              导入{preview ? ` ${preview.totalRows.toLocaleString()} 行` : ""}
            </Button>
          </>
        )
      }
    >
      <div className="text-[12px] leading-relaxed" data-import={run?.phase ?? "setup"}>
        <div className="selectable mb-2 truncate font-mono text-[11px] text-muted" title={path}>
          {fileName}
        </div>
        {protectedConn && (
          <div className="mb-2 flex items-center gap-1 rounded bg-danger/15 px-2 py-1 text-danger">
            <ShieldAlert size={13} /> 这是生产环境的连接，数据会直接写进 {schema}.{table}。
          </div>
        )}
        <div className="mb-2 grid grid-cols-[auto_150px_auto_150px] items-center gap-x-2 gap-y-1">
          <span className="text-muted">分隔符</span>
          <Select value={delimiter} onChange={setDelimiter} options={DELIMITERS} disabled={running} />
          <span className="pl-3 text-muted">编码</span>
          <Select value={encoding} onChange={setEncoding} options={ENCODINGS} disabled={running} />
        </div>
        <div className="mb-2 flex gap-4">
          <Checkbox label="第一行是列名" checked={header} onChange={setHeader} />
          <Checkbox label="空单元格当作 NULL" checked={emptyAsNull} onChange={setEmptyAsNull} />
        </div>

        {loadError && <div className="rounded bg-red-500/10 px-2 py-1 text-danger">{loadError}</div>}
        {!preview && !loadError && <div className="text-muted">正在读取文件…</div>}
        {preview?.garbled && (
          // 原来：解不出来的字节悄悄换成 �，照样导进去，表里就是乱码
          <div className="mb-1 rounded bg-red-500/10 px-2 py-1 text-danger" data-import-garbled>
            文件里有按 {preview.encoding} 解不出来的字节（下面显示成 � 的地方），照这样导进去就是乱码。在上面的「编码」里换一个再看；换了都不对的话是文件本身坏了。
          </div>
        )}
        {preview && columns && (
          <>
            <div className="mb-1 text-muted">
              识别为 {preview.encoding}、分隔符「{preview.delimiter === "\\t" ? "Tab" : preview.delimiter}」，共 {preview.totalRows.toLocaleString()} 行数据。
              {transactional ? "导入在一个事务里进行：任何一行失败，全部回滚。" : "这个库没有事务：中途失败时，已导入的行不会撤销。"}
            </div>
            <div className="max-h-[42vh] overflow-auto rounded border border-line">
              <table className="w-full border-collapse text-[12px]" data-import-map>
                <thead className="sticky top-0 bg-panel text-left text-[11px] text-muted">
                  <tr>
                    <th className="border-b border-line px-2 py-1 font-medium">文件里的列</th>
                    <th className="border-b border-line px-2 py-1 font-medium">示例</th>
                    <th className="w-[200px] border-b border-line px-2 py-1 font-medium">写进表的列</th>
                  </tr>
                </thead>
                <tbody>
                  {preview.headers.map((h, i) => (
                    <tr key={i} className="border-b border-line/60">
                      <td className="px-2 py-1 font-mono">{h}</td>
                      <td className="max-w-[240px] truncate px-2 py-1 text-muted" title={preview.rows[0]?.[i] ?? ""}>
                        {preview.rows
                          .slice(0, 3)
                          .map((r) => r[i] ?? "")
                          .join("  ·  ")}
                      </td>
                      <td className="px-2 py-0.5">
                        <Select
                          value={mapping[i] ?? SKIP}
                          onChange={(v) => setMapping(i, v)}
                          disabled={running}
                          options={[{ value: SKIP, label: "（不导入）" }, ...columns.map((c) => ({ value: c.name, label: `${c.name}  ${c.typeName}` }))]}
                        />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        )}

        {run && (
          <div
            className={`mt-2 flex items-start gap-1.5 rounded px-2 py-1.5 ${run.phase === "done" ? "bg-green-500/10 text-green-700" : run.phase === "error" ? "bg-red-500/10 text-danger" : "bg-panel text-muted"}`}
            data-import-status
          >
            {run.phase === "running" ? <Loader2 size={14} className="mt-0.5 shrink-0 animate-spin" /> : run.phase === "done" ? <CircleCheck size={14} className="mt-0.5 shrink-0" /> : <CircleAlert size={14} className="mt-0.5 shrink-0" />}
            <span className="selectable min-w-0 break-words whitespace-pre-wrap">
              {run.phase === "running"
                ? `正在导入… ${done.toLocaleString()} / ${preview?.totalRows.toLocaleString() ?? "?"} 行`
                : run.phase === "done"
                  ? `导入完成：${run.rows.toLocaleString()} 行，用时 ${(run.elapsedMs / 1000).toFixed(1)} 秒`
                  : run.message}
            </span>
          </div>
        )}
      </div>
    </Modal>
      {hidden && run && (
        <JobChip
          title={`导入 ${table}`}
          state={run.phase === "running" ? "running" : run.phase === "done" ? "done" : "error"}
          detail={run.phase === "running" ? `${done.toLocaleString()} / ${preview?.totalRows.toLocaleString() ?? "?"} 行` : run.phase === "done" ? "做完了，点开查看" : "没做成，点开看原因"}
          onOpen={bg.show}
        />
      )}
    </>
  );
}
