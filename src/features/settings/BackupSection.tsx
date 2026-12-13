import { useState } from "react";

import { Button, Field, Modal, Select, TextInput } from "../../components/ui";
import { backupApi, errorMessage, type BackupSummary, type RestoreResult } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy } from "../../stores/deploy";

function stamp() {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}`;
}

/** 设置页里的「备份与恢复」 */
export function BackupSection() {
  const [mode, setMode] = useState<"export" | "import" | null>(null);
  return (
    <>
      <div className="ml-[104px] flex flex-col gap-1 text-[12px]">
        <div className="flex items-center gap-2">
          <Button onClick={() => setMode("export")}>导出备份…</Button>
          <Button onClick={() => setMode("import")}>从备份恢复…</Button>
        </div>
        <div className="text-[11px] text-muted">
          备份包含全部分组、连接、已保存的密码 / 私钥口令、部署（连同它们的密码）、查询收藏和命令片段，用你设置的口令加密；口令忘了没法找回。换电脑时在新电脑上恢复即可。
          <br />
          <span data-backup-excluded>
            不在备份里的：<b>私钥文件本身</b>（连接里只记了它的路径——要自己拷到新电脑的同一个位置，或者恢复后在连接设置里重新选）、部署里选的本机文件（离线镜像包、安装包，同样只记了路径）、查询历史。
          </span>
        </div>
      </div>
      {mode === "export" && <ExportDialog onClose={() => setMode(null)} />}
      {mode === "import" && <ImportBackupDialog onClose={() => setMode(null)} />}
    </>
  );
}

function ExportDialog({ onClose }: { onClose: () => void }) {
  const [pw, setPw] = useState("");
  const [pw2, setPw2] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<{ path: string; summary: BackupSummary } | null>(null);

  const run = async () => {
    setError(null);
    if (pw.length < 6) return setError("口令至少 6 个字符");
    if (pw !== pw2) return setError("两次输入的口令不一致");
    const { save } = await import("@tauri-apps/plugin-dialog");
    const { downloadDir, join } = await import("@tauri-apps/api/path");
    const dir = await downloadDir().catch(() => undefined);
    const name = `qimen-backup-${stamp()}.qimen-backup`;
    const path = await save({
      title: "保存备份",
      defaultPath: dir ? await join(dir, name) : name,
      filters: [{ name: "Qimen 备份", extensions: ["qimen-backup"] }],
    }).catch(() => null);
    if (!path) return;
    setBusy(true);
    try {
      const summary = await backupApi.export(path, pw);
      setDone({ path, summary });
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="导出备份"
      width={440}
      footer={
        <>
          {error && <span className="mr-auto self-center text-[12px] text-danger">{error}</span>}
          <Button onClick={onClose}>{done ? "完成" : "取消"}</Button>
          {!done && (
            <Button variant="primary" type="submit" form="backup-export-form" disabled={busy}>
              选择位置并导出
            </Button>
          )}
        </>
      }
    >
      {done ? (
        <div className="selectable text-[12px] leading-relaxed">
          已导出 {done.summary.connections} 个连接、{done.summary.groups} 个分组、{done.summary.deployments} 个部署、{done.summary.favorites} 条查询收藏、{done.summary.snippets} 个命令片段、{done.summary.secrets} 项凭据到
          <br />
          <span className="font-mono break-all">{done.path}</span>
          <p className="mt-2 text-muted">请妥善保管口令；没有口令这个文件无法打开。</p>
        </div>
      ) : (
        <form
          id="backup-export-form"
          onSubmit={(e) => {
            e.preventDefault();
            run();
          }}
        >
          <Field label="备份口令" hint="至少 6 个字符；建议与登录密码不同">
            <TextInput type="password" autoFocus autoComplete="new-password" value={pw} onChange={(e) => setPw(e.target.value)} />
          </Field>
          <Field label="再输一次">
            <TextInput type="password" autoComplete="new-password" value={pw2} onChange={(e) => setPw2(e.target.value)} />
          </Field>
        </form>
      )}
    </Modal>
  );
}

function ImportBackupDialog({ onClose }: { onClose: () => void }) {
  const load = useConnections((s) => s.load);
  const [path, setPath] = useState("");
  const [pw, setPw] = useState("");
  const [conflict, setConflict] = useState<"skip" | "overwrite">("skip");
  const [summary, setSummary] = useState<BackupSummary | null>(null);
  const [result, setResult] = useState<RestoreResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const pick = async () => {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const r = await open({ multiple: false, directory: false, title: "选择备份文件", filters: [{ name: "Qimen 备份", extensions: ["qimen-backup"] }] }).catch(() => null);
    if (typeof r === "string") {
      setPath(r);
      setSummary(null);
    }
  };

  const inspect = async () => {
    setError(null);
    setBusy(true);
    try {
      setSummary(await backupApi.inspect(path, pw));
    } catch (e) {
      setSummary(null);
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const restore = async () => {
    setError(null);
    setBusy(true);
    try {
      setResult(await backupApi.restore(path, pw, conflict));
      await Promise.all([load(), useDeploy.getState().load()]);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="从备份恢复"
      width={460}
      footer={
        <>
          {error && <span className="mr-auto self-center text-[12px] text-danger">{error}</span>}
          <Button onClick={onClose}>{result ? "完成" : "取消"}</Button>
          {!result && !summary && (
            <Button variant="primary" disabled={busy || !path || !pw} onClick={inspect}>
              校验
            </Button>
          )}
          {!result && summary && (
            <Button variant="primary" disabled={busy} onClick={restore}>
              恢复
            </Button>
          )}
        </>
      }
    >
      {result ? (
        <div className="text-[12px] leading-relaxed">
          新增 {result.connectionsCreated} 个连接、{result.groupsCreated} 个分组、{result.deploymentsCreated} 个部署
          {result.connectionsUpdated + result.deploymentsUpdated > 0 && (
            <>
              ，覆盖 {result.connectionsUpdated} 个连接、{result.deploymentsUpdated} 个部署
            </>
          )}
          {result.skipped > 0 && <>，跳过 {result.skipped} 个已存在的</>}
          ，恢复 {result.secretsRestored} 项凭据、{result.favoritesRestored} 条查询收藏、{result.snippetsRestored} 个命令片段。
          {result.deploymentsRenamed.length > 0 && (
            <p className="mt-2" data-renamed>
              本机已有同名的部署，备份里的改名为：{result.deploymentsRenamed.map((n) => `「${n}」`).join("、")}
            </p>
          )}
        </div>
      ) : (
        <>
          <Field label="备份文件">
            <span className="flex gap-2">
              <TextInput value={path} onChange={(e) => setPath(e.target.value)} placeholder="选择 .qimen-backup 文件" />
              <Button onClick={pick}>浏览…</Button>
            </span>
          </Field>
          <Field label="口令">
            <TextInput type="password" value={pw} onChange={(e) => setPw(e.target.value)} onKeyDown={(e) => e.key === "Enter" && path && pw && inspect()} />
          </Field>
          {summary && (
            <>
              <div className="mb-3 ml-[104px] rounded bg-panel px-3 py-2 text-[12px]">
                备份于 {new Date(summary.createdAt).toLocaleString()}：{summary.connections} 个连接、{summary.groups} 个分组、{summary.deployments} 个部署、{summary.favorites} 条查询收藏、{summary.snippets} 个命令片段、{summary.secrets} 项凭据
              </div>
              <Field label="已存在时" hint="连接 / 分组 / 部署按内部 ID、查询收藏和命令片段按名字判断是否相同（同一份备份恢复多次不会重复）">
                <Select
                  value={conflict}
                  onChange={setConflict}
                  options={[
                    { value: "skip", label: "保留本机的，跳过" },
                    { value: "overwrite", label: "用备份覆盖本机的" },
                  ]}
                />
              </Field>
            </>
          )}
        </>
      )}
    </Modal>
  );
}
