import { useState } from "react";

import { Button, Field, KindIcon, Modal, Select, TextInput } from "../../components/ui";
import { errorMessage, importApi, type ImportItem, type ImportPreview, type ImportResult, type ImportSource } from "../../lib/ipc";
import { KINDS } from "../../lib/kinds";
import { isMac } from "../../lib/shortcuts";
import { useConnections } from "../../stores/connections";
import { groupOptions } from "./ConnectionDialog";

/** pick：none = 不需要文件；file-optional = 可留空用默认位置 */
const SOURCES: { value: ImportSource; label: string; hint: string; pick: "file" | "dir-or-file" | "none" | "file-optional"; group: string }[] = [
  { group: "SSH", value: "ssh_config", label: "~/.ssh/config（OpenSSH）", hint: "读取 Host 条目，含 ProxyJump 跳板关系", pick: "none" },
  {
    group: "SSH",
    value: "xshell",
    label: "Xshell 会话（.xsh）",
    hint: isMac
      ? "把 Windows 上的 Sessions 文件夹拷到本机后选择；子文件夹会成为分组"
      : "默认在「文档\\NetSarang Computer\\<版本>\\Xshell\\Sessions」，可选整个文件夹或单个 .xsh",
    pick: "dir-or-file",
  },
  { group: "SSH", value: "moba_xterm", label: "MobaXterm 会话（.mxtsessions）", hint: "MobaXterm → Sessions → 右键 → Export，导出的文件", pick: "file" },
  {
    group: "数据库 / Redis",
    value: "navicat",
    label: "Navicat 连接（.ncx）",
    hint: "Navicat → 文件 → 导出连接。支持 MySQL / PostgreSQL / Oracle / SQL Server / SQLite / MongoDB / Redis，分组和 SSH 隧道设置一并导入",
    pick: "file",
  },
  {
    group: "数据库 / Redis",
    value: "dbeaver",
    label: "DBeaver（.dbp 导出包 / data-sources.json）",
    hint: isMac
      ? "推荐选「导出项目」生成的 .dbp；也可以留空读取 ~/Library/DBeaverData/workspace6/General/.dbeaver/data-sources.json。分组、环境、SSH 隧道一并导入"
      : "推荐选「导出项目」生成的 .dbp；也可以留空读取 %APPDATA%\\DBeaverData\\workspace6\\General\\.dbeaver\\data-sources.json。分组、环境、SSH 隧道一并导入",
    pick: "file-optional",
  },
  {
    group: "数据库 / Redis",
    value: "data_grip",
    label: "DataGrip / IntelliJ（dataSources.xml）",
    hint: "项目目录下 .idea/dataSources.xml，或「导出设置」解压后的 settings/options/dataSources.xml；同目录的 dataSources.local.xml 会一并读取用户名",
    pick: "file",
  },
];

const ENV_BADGE: Record<string, string> = { prod: "生产" };

/** 每一条都有的那句提醒（底下统一说了一遍）；别的提醒才值得单独摆出来 */
const GENERIC_NOTE = "密码未导入，首次连接时输入并勾选记住";
/** 这一条自己的注意事项（「只导入了第一个主机」「TNS 解析不了」这类）。原来只有鼠标停在那一行上才看得到，导入之后哪儿都没有 */
const noteOf = (it: ImportItem) =>
  (it.note ?? "")
    .split("；")
    .filter((s) => s && s !== GENERIC_NOTE)
    .join("；");

const AUTH_LABEL: Record<ImportItem["auth"], string> = {
  password: "密码",
  key: "私钥",
  agent: "Agent",
  interactive: "键盘交互",
  unknown: "未指定",
};

export function ImportDialog({ onClose }: { onClose: () => void }) {
  const { groups, connections, load, setToast } = useConnections();
  const [source, setSource] = useState<ImportSource>("ssh_config");
  const [path, setPath] = useState("");
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [checked, setChecked] = useState<Set<number>>(new Set());
  const [groupId, setGroupId] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<ImportResult | null>(null);

  const meta = SOURCES.find((s) => s.value === source)!;
  /**
   * 本机已经有的：类型、地址、端口、用户都一样的连接（SQLite 比文件路径）。
   * 同一份文件过几天再导一次时，这些默认不勾——原来全部默认勾着，一导就是每个连接多出一份
   */
  const existing = (it: ImportItem) =>
    connections.find(
      (c) =>
        c.kind === it.kind &&
        (it.kind === "sqlite"
          ? String(c.options.filePath ?? "") === String(it.options.filePath ?? "")
          : c.host === it.host && (c.port ?? KINDS[c.kind].defaultPort ?? 0) === it.port && c.username === it.username),
    );

  const pick = async () => {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const r = await open({
      multiple: false,
      directory: false,
      title: "选择要导入的文件",
      filters:
        source === "xshell"
          ? [{ name: "Xshell 会话", extensions: ["xsh"] }]
          : source === "moba_xterm"
            ? [{ name: "MobaXterm 会话", extensions: ["mxtsessions"] }]
            : source === "navicat"
              ? [{ name: "Navicat 连接", extensions: ["ncx"] }]
              : source === "dbeaver"
                ? [{ name: "DBeaver 项目 / 数据源", extensions: ["dbp", "json", "zip"] }]
                : source === "data_grip"
                  ? [{ name: "DataGrip 数据源", extensions: ["xml"] }]
                  : undefined,
    }).catch(() => null);
    // 选好了就直接读出来（原来选完还要再点一下「读取」）
    if (typeof r === "string") {
      setPath(r);
      void scan(r);
    }
  };
  const pickDir = async () => {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const r = await open({ multiple: false, directory: true, title: "选择 Sessions 文件夹" }).catch(() => null);
    if (typeof r === "string") {
      setPath(r);
      void scan(r);
    }
  };

  const needsPath = meta.pick === "file" || meta.pick === "dir-or-file";
  const scan = async (from: string = path) => {
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      const p = await importApi.scan(source, from.trim() || null);
      setPreview(p);
      // 默认勾上能导入的；本机已经有的不勾
      setChecked(new Set(p.items.flatMap((it, i) => (existing(it) ? [] : [i]))));
    } catch (e) {
      setPreview(null);
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const apply = async () => {
    if (!preview) return;
    const items = preview.items.filter((_, i) => checked.has(i));
    if (items.length === 0) return setError("没有选中任何条目");
    setBusy(true);
    setError(null);
    try {
      const r = await importApi.apply(items, groupId || null);
      setResult(r);
      await load();
      setToast(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const toggleAll = (on: boolean) => setChecked(on ? new Set(preview!.items.map((_, i) => i)) : new Set());

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="导入连接"
      width={640}
      footer={
        <>
          {error && <span className="mr-auto self-center text-[12px] text-danger">{error}</span>}
          <Button onClick={onClose}>{result ? "完成" : "取消"}</Button>
          {!result && preview && (
            <Button variant="primary" disabled={checked.size === 0} loading={busy} onClick={apply}>
              导入 {checked.size} 项
            </Button>
          )}
        </>
      }
    >
      {result ? (
        <div className="text-[12px] leading-relaxed">
          <p>
            已导入 <b>{result.created}</b> 个连接{result.groupsCreated > 0 && <>，新建 {result.groupsCreated} 个分组</>}
            {result.tunnelsCreated > 0 && <>，为 SSH 隧道自动创建了 {result.tunnelsCreated} 个跳板连接</>}。
          </p>
          <p className="mt-2 text-muted">密码没有导入（其他工具的密码是各自加密的）。首次连接时输入一次并勾选「记住」即可。</p>
          {result.unresolvedJumps.length > 0 && (
            <p className="mt-2 text-amber-600">
              以下连接的跳板机不在本次导入范围内，已改为直连，请手动设置：{result.unresolvedJumps.join("；")}
            </p>
          )}
        </div>
      ) : (
        <>
          <Field label="来源">
            <Select
              value={source}
              onChange={(v) => {
                setSource(v);
                setPreview(null);
                setPath("");
                setError(null);
              }}
              options={SOURCES.map((s) => ({ value: s.value, label: `${s.group} · ${s.label}` }))}
            />
            <span className="text-[11px] text-muted">{meta.hint}</span>
          </Field>
          <Field label={meta.pick === "none" ? "文件" : "位置"}>
            <span className="flex gap-2">
              <TextInput
                value={path}
                onChange={(e) => setPath(e.target.value)}
                // 粘贴了路径之后按回车就读取
                onKeyDown={(e) => {
                  if (e.key !== "Enter" || e.nativeEvent.isComposing || e.keyCode === 229) return;
                  e.preventDefault();
                  if (!busy && !(needsPath && !path.trim())) void scan();
                }}
                placeholder={meta.pick === "none" ? "留空使用 ~/.ssh/config" : meta.pick === "file-optional" ? "留空使用默认位置，或选择文件" : "选择或粘贴路径"}
              />
              {meta.pick !== "none" && <Button onClick={pick}>选文件…</Button>}
              {meta.pick === "dir-or-file" && <Button onClick={pickDir}>选文件夹…</Button>}
              <Button variant="primary" disabled={needsPath && !path.trim()} loading={busy} onClick={() => void scan()}>
                读取
              </Button>
            </span>
          </Field>
          {preview && (
            <>
              <Field label="导入到分组">
                <Select value={groupId} onChange={setGroupId} options={groupOptions(groups)} />
              </Field>
              <div className="mb-1 flex items-center text-[12px] text-muted">
                <span>
                  找到 {preview.items.length} 条，已选 {checked.size} 条
                  {preview.items.some(existing) && (
                    <span data-import-dup>（有 {preview.items.filter(existing).length} 条本机已经有了，默认没勾）</span>
                  )}
                </span>
                <span className="flex-1" />
                <button className="hover:text-fg" onClick={() => toggleAll(true)}>
                  全选
                </button>
                <span className="mx-1">/</span>
                <button className="hover:text-fg" onClick={() => toggleAll(false)}>
                  全不选
                </button>
              </div>
              <div className="max-h-[300px] overflow-auto rounded border border-line">
                <table className="w-full text-[12px]">
                  <thead className="sticky top-0 bg-panel text-left text-muted">
                    <tr>
                      <th className="w-6 px-2 py-1" />
                      <th className="px-2 py-1">类型</th>
                      <th className="px-2 py-1">名称</th>
                      <th className="px-2 py-1">地址</th>
                      <th className="px-2 py-1">用户</th>
                      <th className="px-2 py-1">认证</th>
                      <th className="px-2 py-1">分组</th>
                    </tr>
                  </thead>
                  <tbody>
                    {preview.items.map((it, i) => (
                      <tr key={i} className={`border-t border-line ${checked.has(i) ? "" : "text-muted"}`} title={it.note ?? undefined}>
                        <td className="px-2 py-1">
                          <input
                            type="checkbox"
                            aria-label={`导入 ${it.name}`}
                            checked={checked.has(i)}
                            onChange={(e) =>
                              setChecked((s) => {
                                const n = new Set(s);
                                if (e.target.checked) n.add(i);
                                else n.delete(i);
                                return n;
                              })
                            }
                          />
                        </td>
                        <td className="px-2 py-1">
                          <span className="flex items-center gap-1.5 whitespace-nowrap">
                            <KindIcon kind={it.kind} size={14} />
                            {KINDS[it.kind]?.label ?? it.kind}
                          </span>
                        </td>
                        <td className="selectable px-2 py-1">
                          {it.name}
                          {it.env && ENV_BADGE[it.env] && <span className="ml-1 rounded bg-danger/15 px-1 text-[10px] text-danger">{ENV_BADGE[it.env]}</span>}
                          {existing(it) && (
                            <span className="ml-1 rounded border border-line px-1 text-[10px] text-muted" title={`本机已经有一个类型、地址、端口、用户都一样的连接：「${existing(it)!.name}」。再导入就多出一份`} data-import-exists>
                              已有
                            </span>
                          )}
                          {noteOf(it) && (
                            <div className="text-[11px] leading-snug text-amber-700" data-import-note>
                              {noteOf(it)}
                            </div>
                          )}
                        </td>
                        <td className="selectable px-2 py-1 font-mono">
                          {it.kind === "sqlite" ? (
                            String(it.options.filePath ?? "")
                          ) : (
                            <>
                              {it.host}
                              {it.port && it.port !== (KINDS[it.kind]?.defaultPort ?? 22) ? `:${it.port}` : ""}
                              {typeof it.options.database === "string" && it.options.database && <span className="text-muted">/{it.options.database}</span>}
                            </>
                          )}
                          {it.jump && <span className="ml-1 text-muted">经 {it.jump}</span>}
                          {it.ssh && (
                            <span className="ml-1 text-muted" title={`SSH 隧道：${it.ssh.username ? it.ssh.username + "@" : ""}${it.ssh.host}:${it.ssh.port}`}>
                              经 SSH {it.ssh.host}
                            </span>
                          )}
                        </td>
                        <td className="selectable px-2 py-1">{it.username || <span className="text-muted">—</span>}</td>
                        <td className="px-2 py-1">
                          {it.kind === "ssh" ? AUTH_LABEL[it.auth] : "密码"}
                          {it.keyPath && <span className="ml-1 font-mono text-[11px] text-muted" title={it.keyPath}>🔑</span>}
                        </td>
                        <td className="px-2 py-1 text-muted">{it.folder.join(" / ")}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {preview.skipped.length > 0 && (
                <details className="mt-2 text-[11px] text-muted">
                  <summary>已跳过 {preview.skipped.length} 条</summary>
                  <ul className="selectable mt-1 list-disc pl-5">
                    {preview.skipped.map((s, i) => (
                      <li key={i}>{s}</li>
                    ))}
                  </ul>
                </details>
              )}
              <p className="mt-2 text-[11px] text-muted">不会读取其他工具保存的密码（包括 SSH 隧道的密码）；私钥路径原样带过来，Windows 路径需在本机重新选择文件。</p>
            </>
          )}
        </>
      )}
    </Modal>
  );
}
