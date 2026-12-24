import { useState } from "react";


import { Button, Checkbox, Field, Modal, Select, TextInput } from "../../components/ui";
import { backupApi, errorMessage, type BackupLockMode, type BackupScope, type BackupSummary, type RestoreResult } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy } from "../../stores/deploy";
import { applyFlashSnapshot, flashSnapshot } from "../flash/backup";
import { AutoBackupSection } from "./AutoBackup";

function stamp() {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}`;
}

/** 设置页里的「备份与恢复」 */
export function BackupSection() {
  const [mode, setMode] = useState<"export" | "import" | null>(null);
  /** 从自动备份的列表里点「恢复…」：直接带上那个文件 */
  const [restorePath, setRestorePath] = useState("");
  return (
    <>
      <div className="ml-[104px] flex flex-col gap-1 text-[12px]">
        <div className="flex items-center gap-2">
          <Button onClick={() => setMode("export")}>导出备份…</Button>
          <Button
            onClick={() => {
              setRestorePath("");
              setMode("import");
            }}
          >
            从备份恢复…
          </Button>
        </div>
        <div className="text-[11px] text-muted">
          备份包含全部分组、连接、已保存的密码 / 私钥口令、部署（连同它们的密码）、查询收藏和命令片段、烧录的设置和记录。加密有三种选法：用口令（换电脑也能恢复，口令忘了没法找回）、不设口令（只能在这台电脑上恢复）、不加密（哪台电脑都能直接恢复，但文件里的密码是明文）。
          <br />
          <span data-backup-excluded>
            不在备份里的：<b>私钥文件本身</b>（连接里只记了它的路径——要自己拷到新电脑的同一个位置，或者恢复后在连接设置里重新选）、部署和烧录里选的本机文件（离线镜像包、安装包、固件、FLM，同样只记了路径）、查询历史。
          </span>
        </div>
      </div>
      <AutoBackupSection
        onRestore={(f) => {
          setRestorePath(f.path);
          setMode("import");
        }}
      />
      {mode === "export" && <ExportDialog onClose={() => setMode(null)} />}
      {mode === "import" && <ImportBackupDialog initialPath={restorePath} onClose={() => setMode(null)} />}
    </>
  );
}

/** 只导出一部分时：导出什么（分组 / 项目）、叫什么 */
export interface ExportTarget {
  scope: BackupScope;
  /** 「分组「生产」」这种，标题和文件名用 */
  label: string;
  /** 文件名里用的名字 */
  name: string;
  /** 分组下面有没有子分组（有才给「连同子分组」的勾） */
  hasChildren?: boolean;
}

const safeFileName = (s: string) => s.replace(/[\\/:*?"<>|\s]+/g, "_").slice(0, 40) || "export";

export function ExportDialog({ onClose, target }: { onClose: () => void; target?: ExportTarget }) {
  const [recursive, setRecursive] = useState(true);
  const [lock, setLock] = useState<BackupLockMode>("keychain");
  const [pw, setPw] = useState("");
  const [pw2, setPw2] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<{ path: string; summary: BackupSummary } | null>(null);

  const run = async () => {
    setError(null);
    if (lock === "password") {
      if (pw.length < 6) return setError("口令至少 6 个字符");
      if (pw !== pw2) return setError("两次输入的口令不一致");
    }
    const { save } = await import("@tauri-apps/plugin-dialog");
    const { downloadDir, join } = await import("@tauri-apps/api/path");
    const dir = await downloadDir().catch(() => undefined);
    const name = target ? `qimen-${safeFileName(target.name)}-${stamp()}.qimen-backup` : `qimen-backup-${stamp()}.qimen-backup`;
    const path = await save({
      title: "保存备份",
      defaultPath: dir ? await join(dir, name) : name,
      filters: [{ name: "Qimen 备份", extensions: ["qimen-backup"] }],
    }).catch(() => null);
    if (!path) return;
    setBusy(true);
    try {
      const scope = target ? (target.scope.kind === "group" ? { ...target.scope, recursive: !!target.hasChildren && recursive } : target.scope) : null;
      const password = lock === "password" ? pw : "";
      const summary = target ? await backupApi.export(path, password, null, scope, lock) : await backupApi.export(path, password, flashSnapshot(), null, lock);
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
      title={target ? `导出${target.label}` : "导出备份"}
      width={440}
      footer={
        <>
          {error && <span className="mr-auto self-center text-[12px] text-danger">{error}</span>}
          <Button onClick={onClose}>{done ? "完成" : "取消"}</Button>
          {!done && (
            <Button variant="primary" type="submit" form="backup-export-form" loading={busy}>
              选择位置并导出
            </Button>
          )}
        </>
      }
    >
      {done ? (
        <div className="selectable text-[12px] leading-relaxed">
          已导出 {done.summary.connections} 个连接、{done.summary.groups} 个分组、{done.summary.deployments} 个部署、{done.summary.favorites} 条查询收藏、{done.summary.snippets} 个命令片段、{done.summary.secrets} 项凭据{done.summary.flash ? "，以及烧录的设置和记录" : ""}到
          <br />
          <span className="font-mono break-all">{done.path}</span>
          <p className="mt-2 text-muted" data-export-done-lock={lock}>
            {lock === "password"
              ? "请妥善保管口令；没有口令这个文件无法打开。"
              : lock === "plain"
                ? "这份备份没有加密：任何电脑都能直接恢复，里面的密码也是明文——别把它发给别人、别放到公开的地方。"
                : "没有设口令：只能在这台电脑上恢复（系统钥匙串里的 Qimen 主密钥还在时）。"}
          </p>
        </div>
      ) : (
        <form
          id="backup-export-form"
          onSubmit={(e) => {
            e.preventDefault();
            run();
          }}
        >
          {target && (
            <div className="mb-3 rounded bg-panel px-3 py-2 text-[12px] leading-relaxed text-muted" data-export-scope={target.scope.kind}>
              {target.scope.kind === "group"
                ? "导出这个分组里的连接（连同保存的密码、查询收藏），它们经过的跳板机，以及用到这些连接的部署。"
                : "导出这个项目（连同子项目）里的部署和它们的密码，以及部署用到的服务器连接（连同跳板机）。"}
              文件和完整备份是同一种格式：在另一台电脑上用「设置 → 从备份恢复…」导入，已有的按设置跳过或覆盖。
              {target.scope.kind === "group" && target.hasChildren && (
                <div className="mt-2 text-fg">
                  <Checkbox checked={recursive} onChange={setRecursive} label="连同子分组" />
                </div>
              )}
            </div>
          )}
          <Field label="加密" group>
            <span className="flex flex-col gap-0.5 text-[12px]" data-export-lock>
              {(
                [
                  ["keychain", "不设口令", "用这台电脑钥匙串里的 Qimen 主密钥加密，恢复时不用口令；但只能在这台电脑上恢复"],
                  ["password", "用口令加密", "换电脑、重装系统后也能恢复；口令忘了没法找回"],
                  ["plain", "不加密", "哪台电脑都能直接恢复，不用口令、不用钥匙串"],
                ] as const
              ).map(([v, label, hint]) => (
                <label key={v} className="flex items-start gap-1.5 py-0.5">
                  <input type="radio" name="export-lock" className="mt-0.5" checked={lock === v} onChange={() => setLock(v)} />
                  <span>
                    {label}
                    <span className="block text-[11px] text-muted">{hint}</span>
                  </span>
                </label>
              ))}
            </span>
          </Field>
          {lock === "plain" && (
            <div className="mb-2 ml-[104px] rounded border border-danger/50 bg-danger/10 px-2 py-1.5 text-[11px] leading-relaxed text-danger" data-export-plain-warn>
              注意：文件不加密，里面所有服务器 / 数据库的密码都是明文，谁拿到这个文件都能看到。
            </div>
          )}
          {lock === "password" && (
            <>
              <Field label="备份口令" hint="至少 6 个字符">
                <TextInput type="password" autoFocus autoComplete="new-password" value={pw} onChange={(e) => setPw(e.target.value)} />
              </Field>
              <Field label="再输一次">
                <TextInput type="password" autoComplete="new-password" value={pw2} onChange={(e) => setPw2(e.target.value)} />
              </Field>
            </>
          )}
        </form>
      )}
    </Modal>
  );
}

function ImportBackupDialog({ onClose, initialPath = "" }: { onClose: () => void; initialPath?: string }) {
  const load = useConnections((s) => s.load);
  const [path, setPath] = useState(initialPath);
  const [pw, setPw] = useState("");
  const [conflict, setConflict] = useState<"skip" | "overwrite">("skip");
  const [summary, setSummary] = useState<BackupSummary | null>(null);
  const [result, setResult] = useState<RestoreResult | null>(null);
  const [flashDone, setFlashDone] = useState<{ settings: number; records: number } | null>(null);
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
      const r = await backupApi.restore(path, pw, conflict);
      setFlashDone(r.flash ? applyFlashSnapshot(r.flash, conflict) : null);
      setResult(r);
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
            <Button variant="primary" disabled={!path} loading={busy} onClick={inspect}>
              校验
            </Button>
          )}
          {!result && summary && (
            <Button variant="primary" loading={busy} onClick={restore}>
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
          {!!result.deployProjectsCreated && <>，新建 {result.deployProjectsCreated} 个部署项目</>}
          {result.skipped > 0 && <>，跳过 {result.skipped} 个已存在的</>}
          ，恢复 {result.secretsRestored} 项凭据、{result.favoritesRestored} 条查询收藏、{result.snippetsRestored} 个命令片段。
          {flashDone && (
            <p className="mt-2" data-restored-flash>
              烧录：{flashDone.settings > 0 ? `换上了 ${flashDone.settings} 页设置（MCU / WIFI 模组）` : "设置没动（本机已有，或和备份一样）"}，
              {flashDone.records > 0 ? `补进 ${flashDone.records} 条烧录记录` : "烧录记录没有要补的"}。选过的固件文件只记了路径，换了电脑要重新选。
            </p>
          )}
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
            <TextInput type="password" value={pw} placeholder="备份时没设口令 / 没加密的留空" onChange={(e) => setPw(e.target.value)} onKeyDown={(e) => e.key === "Enter" && path && inspect()} />
          </Field>
          {summary && (
            <>
              <div className="mb-3 ml-[104px] rounded bg-panel px-3 py-2 text-[12px]">
                备份于 {new Date(summary.createdAt).toLocaleString()}：{summary.connections} 个连接、{summary.groups} 个分组、{summary.deployments} 个部署、{summary.favorites} 条查询收藏、{summary.snippets} 个命令片段、{summary.secrets} 项凭据{summary.flash ? "，以及烧录的设置和记录" : ""}
              </div>
              <Field label="已存在时" hint="连接 / 分组 / 部署按内部 ID、查询收藏和命令片段按名字判断是否相同（同一份备份恢复多次不会重复）；烧录记录两边合在一起，不会少">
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
