// 设置页「备份与恢复」里的「定时自动备份」，以及在后台按时去做的那个定时器。
// 真正的活在后端（src-tauri/src/autobackup.rs）：口令只存在那边（主密钥加密），这里只知道「设没设」。
import { useEffect, useRef, useState } from "react";

import { Button, Checkbox, Field, FormError, Select, TextInput } from "../../components/ui";
import { backupApi, errorMessage, type AutoBackupFile, type AutoBackupStatus, type BackupLockMode } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { flashSnapshot } from "../flash/backup";

/** 做完一份（不管是定时的还是点的）发这个事件，设置页跟着刷新 */
export const AUTO_BACKUP_DONE = "qimen:auto-backup";

const FIRST_CHECK_MS = 20_000;
const CHECK_EVERY_MS = 10 * 60_000;

/** 挂在 App 里：启动 20 秒后看一次，之后每 10 分钟看一次。没开、没到时间后端直接返回 */
export function useAutoBackupTimer() {
  useEffect(() => {
    let gone = false;
    const tick = () => {
      backupApi
        .autoRun(flashSnapshot(), false)
        .then((o) => {
          if (!gone && o.kind !== "disabled" && o.kind !== "notDue") window.dispatchEvent(new Event(AUTO_BACKUP_DONE));
        })
        .catch((e) => {
          if (gone) return;
          useConnections.getState().setToast(`自动备份没做成：${errorMessage(e)}（一小时后再试；详情在「设置 → 备份与恢复」）`);
          window.dispatchEvent(new Event(AUTO_BACKUP_DONE));
        });
    };
    const first = setTimeout(tick, FIRST_CHECK_MS);
    const every = setInterval(tick, CHECK_EVERY_MS);
    return () => {
      gone = true;
      clearTimeout(first);
      clearInterval(every);
    };
  }, []);
}

const INTERVALS = [
  { value: "1", label: "每小时" },
  { value: "6", label: "每 6 小时" },
  { value: "24", label: "每天" },
  { value: "168", label: "每周" },
] as const;

const when = (t: number) => new Date(t).toLocaleString("zh-CN", { hour12: false });
const size = (n: number) => (n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`);

export function AutoBackupSection({ onRestore }: { onRestore: (file: AutoBackupFile) => void }) {
  const [st, setSt] = useState<AutoBackupStatus | null>(null);
  /** 备份文件夹里的文件：null = 还没去读过。**打开设置时不读**（默认文件夹在「文稿」里，一读就弹 macOS 权限框） */
  const [files, setFiles] = useState<AutoBackupFile[] | null>(null);
  const [form, setForm] = useState<{ enabled: boolean; mode: BackupLockMode; dir: string; interval: string; keep: string } | null>(null);
  const [pw, setPw] = useState("");
  const [pw2, setPw2] = useState("");
  const [busy, setBusy] = useState<"save" | "run" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  /** 上一次看到的状态里「上次写出备份」的时间：变了 = 后台真的写了一份新文件，可以顺带刷新清单 */
  const lastAtRef = useRef<number | null>(null);

  const take = (s: AutoBackupStatus, resetForm: boolean) => {
    lastAtRef.current = s.lastAt;
    setSt(s);
    if (resetForm) setForm({ enabled: s.enabled, mode: s.mode, dir: s.dir, interval: String(s.intervalHours), keep: String(s.keep) });
  };
  const loadFiles = () => {
    backupApi
      .autoFiles()
      .then(setFiles)
      .catch((e) => setError(errorMessage(e)));
  };
  useEffect(() => {
    let gone = false;
    backupApi
      .autoStatus()
      .then((s) => !gone && take(s, true))
      .catch((e) => !gone && setError(errorMessage(e)));
    // 后台定时做完一份：刷新状态，不冲掉正在改的表单。只有真的写出了一份（lastAt 变了）才去读文件夹——
    // 光是看设置不碰备份文件夹
    const on = () =>
      void backupApi
        .autoStatus()
        .then((s) => {
          if (gone) return;
          const wrote = s.lastAt !== lastAtRef.current;
          take(s, false);
          if (wrote) backupApi.autoFiles().then((f) => !gone && setFiles(f)).catch(() => {});
        })
        .catch(() => {});
    window.addEventListener(AUTO_BACKUP_DONE, on);
    return () => {
      gone = true;
      window.removeEventListener(AUTO_BACKUP_DONE, on);
    };
  }, []);

  if (!st || !form) return <div className="ml-[104px] text-[11px] text-muted">{error ?? "读取中…"}</div>;

  const dirty = form.enabled !== st.enabled || form.mode !== st.mode || form.dir !== st.dir || form.interval !== String(st.intervalHours) || form.keep !== String(st.keep) || pw !== "";
  const folder = form.dir.trim() || st.defaultDir;
  const next = st.enabled && st.lastCheckedAt ? st.lastCheckedAt + st.intervalHours * 3600_000 : null;

  const save = async () => {
    setError(null);
    setNote(null);
    if (form.mode === "password") {
      if (pw && pw.length < 6) return setError("备份口令至少 6 个字符");
      if (pw !== pw2) return setError("两次输入的口令不一致");
      if (!(st.mode === "password" && st.hasPassword) && !pw) return setError("选了「用口令加密」就要填一个口令；不想记口令可以选「不设口令」或「不加密」");
    }
    const keep = Number(form.keep);
    if (!Number.isInteger(keep) || keep < 1 || keep > 365) return setError("保留份数要在 1 到 365 之间");
    setBusy("save");
    try {
      take(await backupApi.autoSave({ enabled: form.enabled, usePassword: form.mode === "password", mode: form.mode, dir: form.dir.trim(), intervalHours: Number(form.interval), keep }, (form.mode === "password" && pw) || null), true);
      setPw("");
      setPw2("");
      setNote("已保存");
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(null);
    }
  };

  const runNow = async () => {
    setError(null);
    setNote(null);
    setBusy("run");
    try {
      const o = await backupApi.autoRun(flashSnapshot(), true);
      setNote(o.message);
      // 写出来了 / 内容没变（都读过备份文件夹了）才把清单刷新一下；空配置、没到时间这些没碰文件夹，不去读
      if (o.kind === "written" || o.kind === "unchanged") backupApi.autoFiles().then(setFiles).catch(() => {});
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(null);
      backupApi
        .autoStatus()
        .then((s) => take(s, false))
        .catch(() => {});
    }
  };

  const pickDir = async () => {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const r = await open({ directory: true, multiple: false, title: "自动备份存到哪个文件夹", defaultPath: folder }).catch(() => null);
    if (typeof r === "string") setForm({ ...form, dir: r });
  };
  const reveal = async () => {
    const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
    await revealItemInDir(files?.[0]?.path ?? folder).catch(() => setError(`打不开文件夹 ${folder}（还没有备份过的话它可能还不存在）`));
  };

  return (
    <div className="mt-3 rounded-md border border-line px-3 pt-2 pb-3" data-auto-backup>
      <div className="mb-1 ml-[104px]">
        <Checkbox
          label="定时自动备份"
          hint="每份都是 .qimen-backup（和「导出备份」同一种文件，按下面选的加密方式），在「从备份恢复」里直接能用。配置没变时不重复写；配置是空的时候不备份，不会把以前的备份挤掉"
          checked={form.enabled}
          onChange={(v) => setForm({ ...form, enabled: v })}
        />
      </div>
      <Field label="多久一次">
        <span className="flex items-center gap-2">
          <span className="w-32">
            <Select value={form.interval} onChange={(v) => setForm({ ...form, interval: v })} options={INTERVALS} />
          </span>
          <span className="shrink-0 text-[12px] text-muted">保留最近</span>
          <span className="w-16">
            <TextInput aria-label="保留份数" inputMode="numeric" value={form.keep} onChange={(e) => setForm({ ...form, keep: e.target.value.replace(/\D/g, "") })} />
          </span>
          <span className="shrink-0 text-[12px] text-muted">份</span>
        </span>
      </Field>
      <Field label="存到" hint="不要放在 Qimen 自己的数据目录里。放在网盘同步的文件夹或另一块盘上最稳">
        <span className="flex gap-2">
          <TextInput aria-label="自动备份文件夹" value={form.dir} placeholder={`默认：${st.defaultDir}`} onChange={(e) => setForm({ ...form, dir: e.target.value })} />
          <Button onClick={pickDir}>浏览…</Button>
          <Button onClick={reveal} title="在访达 / 资源管理器里打开">
            打开
          </Button>
        </span>
      </Field>
      <Field label="加密" group>
        <span className="flex flex-col gap-0.5 text-[12px]" data-auto-backup-lock>
          <label className="flex items-start gap-1.5 py-0.5">
            <input type="radio" name="auto-backup-lock" className="mt-0.5" checked={form.mode === "keychain"} onChange={() => setForm({ ...form, mode: "keychain" })} />
            <span>
              不设口令
              <span className="block text-[11px] text-muted">用这台电脑钥匙串里的 Qimen 主密钥加密，恢复时不用输口令；但只能在这台电脑上恢复</span>
            </span>
          </label>
          <label className="flex items-start gap-1.5 py-0.5">
            <input type="radio" name="auto-backup-lock" className="mt-0.5" checked={form.mode === "password"} onChange={() => setForm({ ...form, mode: "password" })} />
            <span>
              用口令加密
              <span className="block text-[11px] text-muted">换电脑、重装系统后也能恢复；口令忘了没法找回</span>
            </span>
          </label>
          <label className="flex items-start gap-1.5 py-0.5">
            <input type="radio" name="auto-backup-lock" className="mt-0.5" checked={form.mode === "plain"} onChange={() => setForm({ ...form, mode: "plain" })} />
            <span>
              不加密
              <span className="block text-[11px] text-muted">换电脑、重装系统后也能直接恢复，不用口令、不用钥匙串</span>
            </span>
          </label>
        </span>
      </Field>
      {form.mode === "plain" && (
        <div className="mb-2 ml-[104px] rounded border border-danger/50 bg-danger/10 px-2 py-1.5 text-[11px] leading-relaxed text-danger" data-auto-backup-plain-warn>
          注意：备份文件里不加密，所有服务器 / 数据库的密码都是明文，谁拿到这个文件都能看到。只有确定备份存在安全的地方（不会随手发给别人、不会传到公网）才选它。
        </div>
      )}
      {form.mode === "password" && (
        <Field label="备份口令" hint={st.mode === "password" && st.hasPassword ? "已经设过了；留空 = 不改。换口令之后，旧的备份仍然要用旧口令打开" : "至少 6 个字符。Qimen 会记住它（用系统钥匙串里的主密钥加密）"}>
          <span className="flex gap-2">
            <TextInput type="password" aria-label="自动备份口令" autoComplete="new-password" placeholder={st.mode === "password" && st.hasPassword ? "已设置（留空不改）" : "设一个口令"} value={pw} onChange={(e) => setPw(e.target.value)} />
            <TextInput type="password" aria-label="再输一次自动备份口令" autoComplete="new-password" placeholder="再输一次" value={pw2} onChange={(e) => setPw2(e.target.value)} />
          </span>
        </Field>
      )}
      <div className="ml-[104px] flex flex-col gap-1.5 text-[12px]">
        <div className="flex items-center gap-2">
          <Button variant="primary" disabled={!dirty || busy !== null} onClick={save}>
            保存设置
          </Button>
          <Button disabled={busy !== null || dirty} onClick={runNow} title={dirty ? "先保存设置" : "不等定时，马上备份一份"}>
            {busy === "run" ? "备份中…" : "立即备份"}
          </Button>
          {note && (
            <span className="text-[11px] text-muted" data-auto-backup-note>
              {note}
            </span>
          )}
        </div>
        {error && <FormError>{error}</FormError>}
        <div className="text-[11px] leading-relaxed text-muted" data-auto-backup-state>
          {st.lastError ? (
            <span className="text-danger" data-auto-backup-error>
              上次没做成：{st.lastError}
            </span>
          ) : st.lastAt ? (
            <>上次写出备份：{when(st.lastAt)}</>
          ) : (
            <>还没有自动备份过</>
          )}
          {st.lastNote && !st.lastError && <>（最近一次检查：{st.lastNote}）</>}
          {next && <> · 下次大约 {when(next)}</>}
          {!st.enabled && <> · 自动备份没有打开</>}
        </div>
        {files === null ? (
          <div className="mt-1" data-auto-backup-list>
            <Button onClick={loadFiles} title="列出这个文件夹里 Qimen 自动写的备份（会读取这个文件夹）">
              查看文件夹里的备份
            </Button>
          </div>
        ) : (
          <div className="mt-1" data-auto-backup-files>
            <div className="mb-1 flex items-center gap-2 text-[11px] text-muted">
              <span>{files.length > 0 ? `文件夹里的自动备份（共 ${files.length} 份，新的在前）：` : "文件夹里还没有自动备份。"}</span>
              <button className="shrink-0 rounded px-1.5 py-0.5 text-[11px] text-accent hover:bg-hover" onClick={loadFiles}>
                刷新
              </button>
            </div>
            {files.length > 0 && (
              <ul className="overflow-hidden rounded border border-line">
                {files.slice(0, 5).map((f) => (
                  <li key={f.path} className="flex items-center gap-2 border-b border-line px-2 py-1 last:border-b-0" data-auto-backup-file={f.name}>
                    <span className="selectable min-w-0 flex-1 truncate font-mono text-[11px]" title={f.path}>
                      {f.name}
                    </span>
                    <span className="shrink-0 text-[11px] text-muted">{size(f.size)}</span>
                    <button className="shrink-0 rounded px-1.5 py-0.5 text-[11px] text-accent hover:bg-hover" onClick={() => onRestore(f)}>
                      恢复…
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
