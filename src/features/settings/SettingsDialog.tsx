import { useEffect, useRef, useState } from "react";

import { Button, Checkbox, ConfirmDialog, Field, Modal, Select, TextInput } from "../../components/ui";
import { api } from "../../lib/ipc";
import { requestNotifyPermission } from "../../lib/notify";
import { isMac } from "../../lib/shortcuts";
import { useSettings } from "../../stores/settings";
import { BackupSection } from "./BackupSection";
import { UpdateSection } from "./UpdateSection";
import { DEFAULT_SETTINGS, FONT_PRESETS, FONT_SIZE_MAX, FONT_SIZE_MIN, PALETTES, resolveTheme, type PaletteId, type ThemeMode } from "../ssh/terminalSettings";

const PREVIEW_LINES = [
  "$ ls -la /var/log",
  "\x1b[34mdrwxr-xr-x\x1b[0m  root  \x1b[32msyslog\x1b[0m  \x1b[33mauth.log\x1b[0m  \x1b[31merror.log\x1b[0m",
  "中文显示测试 · 字体对齐 ⌘ ⚡",
];

export function SettingsDialog({ open, section, onClose }: { open: boolean; /** 打开时直接滚到这一节 */ section?: "backup" | "update"; onClose: () => void }) {
  const { terminal: s, update, reset } = useSettings();
  /** 正在问「恢复默认？」 */
  const [asking, setAsking] = useState(false);
  const changed = JSON.stringify(s) !== JSON.stringify(DEFAULT_SETTINGS);
  const backupRef = useRef<HTMLHeadingElement>(null);
  const updateRef = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (!open || !section) return;
    // 对话框的内容要晚一拍才挂上去（Radix 的 Portal 先空渲染一遍），所以等下一帧再滚
    const t = requestAnimationFrame(() => (section === "backup" ? backupRef : updateRef).current?.scrollIntoView({ block: "start" }));
    return () => cancelAnimationFrame(t);
  }, [open, section]);
  const [fontText, setFontText] = useState(s.fontFamily);
  const [prevFont, setPrevFont] = useState(s.fontFamily);
  // 设置被外部改动（如恢复默认）时同步输入框
  if (prevFont !== s.fontFamily) {
    setPrevFont(s.fontFamily);
    setFontText(s.fontFamily);
  }
  const [paths, setPaths] = useState<{ logDir: string; dataDir: string } | null>(null);

  useEffect(() => {
    if (open) api.appPaths().then(setPaths).catch(() => setPaths(null));
  }, [open]);

  const theme = resolveTheme(s);
  const revealLogs = async () => {
    if (!paths) return;
    const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
    await revealItemInDir(paths.logDir).catch(() => {});
  };

  return (
    <Modal
      open={open}
      onOpenChange={(o) => !o && onClose()}
      title="设置"
      width={560}
      footer={
        <>
          {/* 一点就全改回去、不能撤销：先问一句。本来就是默认值的时候不用点 */}
          <Button onClick={() => setAsking(true)} disabled={!changed} title={changed ? "把这一页上的设置都改回默认值" : "现在就是默认设置"}>
            恢复默认
          </Button>
          <span className="flex-1" />
          <Button variant="primary" onClick={onClose}>
            完成
          </Button>
        </>
      }
    >
      <h3 className="mb-2 text-[12px] font-semibold text-muted">终端外观</h3>
      <Field label="字体" hint="可直接输入字体名，多个用逗号分隔；修改后所有终端立即生效">
        <span className="grid grid-cols-[1fr_auto] gap-2">
          <TextInput
            value={fontText}
            onChange={(e) => setFontText(e.target.value)}
            onBlur={() => fontText.trim() && update({ fontFamily: fontText.trim() })}
            onKeyDown={(e) => e.key === "Enter" && fontText.trim() && update({ fontFamily: fontText.trim() })}
          />
          <select
            className="h-7 rounded border border-line bg-bg px-2 text-[12px] outline-none"
            value={FONT_PRESETS.includes(s.fontFamily) ? s.fontFamily : ""}
            onChange={(e) => e.target.value && update({ fontFamily: e.target.value })}
            aria-label="字体预设"
          >
            <option value="">预设…</option>
            {FONT_PRESETS.map((f) => (
              <option key={f} value={f}>
                {f.split(",")[0].replace(/"/g, "")}
              </option>
            ))}
          </select>
        </span>
      </Field>
      <Field label="字号">
        <span className="flex items-center gap-2">
          <input
            type="range"
            min={FONT_SIZE_MIN}
            max={FONT_SIZE_MAX}
            value={s.fontSize}
            onChange={(e) => update({ fontSize: Number(e.target.value) })}
            className="flex-1"
            aria-label="字号"
          />
          <span className="w-8 text-right font-mono text-[12px]">{s.fontSize}</span>
        </span>
      </Field>
      <Field label="行高">
        <Select
          value={String(s.lineHeight)}
          onChange={(v) => update({ lineHeight: Number(v) })}
          options={[
            { value: "1", label: "紧凑（1.0）" },
            { value: "1.1", label: "1.1" },
            { value: "1.2", label: "1.2" },
            { value: "1.4", label: "宽松（1.4）" },
          ]}
        />
      </Field>
      <Field label="配色">
        <span className="grid grid-cols-2 gap-2">
          <Select
            value={s.themeMode}
            onChange={(v) => update({ themeMode: v as ThemeMode })}
            options={[
              { value: "system", label: "跟随系统" },
              { value: "light", label: "浅色" },
              { value: "dark", label: "深色" },
            ]}
          />
          <Select
            value={s.palette}
            onChange={(v) => update({ palette: v as PaletteId })}
            options={(Object.keys(PALETTES) as PaletteId[]).map((k) => ({ value: k, label: PALETTES[k].label }))}
          />
        </span>
      </Field>
      <div
        className="mb-3 ml-[104px] rounded border border-line p-2"
        style={{ background: theme.background, color: theme.foreground, fontFamily: s.fontFamily, fontSize: s.fontSize, lineHeight: s.lineHeight * 1.2 }}
        aria-label="预览"
      >
        {PREVIEW_LINES.map((l, i) => (
          <div key={i} className="whitespace-pre" dangerouslySetInnerHTML={{ __html: ansiToHtml(l, theme) }} />
        ))}
      </div>
      <Field label="光标">
        <span className="grid grid-cols-[1fr_auto] gap-2">
          <Select
            value={s.cursorStyle}
            onChange={(v) => update({ cursorStyle: v as "block" | "underline" | "bar" })}
            options={[
              { value: "block", label: "方块" },
              { value: "underline", label: "下划线" },
              { value: "bar", label: "竖线" },
            ]}
          />
          <Checkbox label="闪烁" checked={s.cursorBlink} onChange={(v) => update({ cursorBlink: v })} />
        </span>
      </Field>
      <Field label="历史行数" hint="每个终端保留多少行历史输出（往上翻能看到的）；越大越占内存">
        <Select
          value={String(s.scrollback)}
          onChange={(v) => update({ scrollback: Number(v) })}
          options={[
            { value: "2000", label: "2,000" },
            { value: "10000", label: "10,000（默认）" },
            { value: "50000", label: "50,000" },
            { value: "200000", label: "200,000" },
          ]}
        />
      </Field>

      <h3 className="mt-4 mb-2 text-[12px] font-semibold text-muted">终端行为</h3>
      <div className="ml-[104px] flex flex-col gap-1">
        {/* 标题一行、说明另起一行（原来说明都在括号里，一项折成两行，几项上下贴在一起） */}
        <Checkbox label="选中文字后自动复制到剪贴板" hint="Xshell / MobaXterm 的习惯" checked={s.copyOnSelect} onChange={(v) => update({ copyOnSelect: v })} />
        <Checkbox label="右键直接粘贴" hint="不勾的话，右键是选中光标下的那个词" checked={s.rightClickPaste} onChange={(v) => update({ rightClickPaste: v })} />
        <Checkbox
          label="粘贴带换行的文字前先确认"
          hint="只在终端里的程序会把每一行当成命令立刻执行时才问"
          checked={s.confirmMultilinePaste}
          onChange={(v) => update({ confirmMultilinePaste: v })}
        />
        <Checkbox label="关闭已连接的标签 / 分屏窗格前先确认" checked={s.confirmClose} onChange={(v) => update({ confirmClose: v })} />
        <Checkbox label="重启后恢复上次打开的标签" hint="只恢复标签和连接，不恢复终端里的历史输出" checked={s.restoreSessions} onChange={(v) => update({ restoreSessions: v })} />
        <Checkbox label="终端底部显示服务器状态" hint="系统、CPU、内存、硬盘、网络。另开一个通道读取，不往终端里输入任何东西" checked={s.monitorBar} onChange={(v) => update({ monitorBar: v })} />
        <Checkbox
          label="窗口不在前台时发系统通知并响一声"
          hint="有会话在等你输密码 / 确认指纹，或者后台的部署、压测做完了"
          checked={s.notify}
          onChange={(v) => {
            update({ notify: v });
            if (v) void requestNotifyPermission();
          }}
        />
        <div className="mt-1 text-[11px] text-muted">
          复制 / 粘贴：{isMac ? "⌘C / ⌘V" : "Ctrl+Shift+C / Ctrl+Shift+V，或 Ctrl+Insert / Shift+Insert"}；{isMac ? "⌃C" : "Ctrl+C"} 始终发送给服务器用于中断程序。
        </div>
      </div>

      <h3 ref={backupRef} className="mt-4 mb-2 text-[12px] font-semibold text-muted">
        备份与恢复
      </h3>
      <BackupSection />

      <h3 ref={updateRef} className="mt-4 mb-2 text-[12px] font-semibold text-muted">
        版本与更新
      </h3>
      <UpdateSection />

      <h3 className="mt-4 mb-2 text-[12px] font-semibold text-muted">诊断</h3>
      <div className="ml-[104px] flex flex-col gap-1 text-[12px]">
        <div className="flex items-center gap-2">
          <Button onClick={revealLogs} disabled={!paths}>
            打开日志文件夹
          </Button>
          <span className="selectable truncate text-[11px] text-muted" title={paths?.logDir}>
            {paths?.logDir}
          </span>
        </div>
        <div className="text-[11px] text-muted">反馈问题时把最近一天的日志发给开发者即可；日志里不包含密码。</div>
        {paths && (
          <div className="selectable text-[11px] text-muted" title={paths.dataDir}>
            连接配置：{paths.dataDir}
          </div>
        )}
      </div>
      {changed && <div className="mt-3 text-[11px] text-muted">设置已自动保存。</div>}
      {asking && (
        <ConfirmDialog
          open
          title="恢复默认设置"
          message="把这一页上的终端外观和行为设置都改回默认值？改回去之后不能撤销。连接、密码、备份都不受影响。"
          confirmText="恢复默认"
          tone="normal"
          onClose={() => setAsking(false)}
          onConfirm={async () => reset()}
        />
      )}
    </Modal>
  );
}

/** 预览用的极简 ANSI 颜色渲染（只处理 30–37 前景色和重置） */
function ansiToHtml(line: string, theme: ReturnType<typeof resolveTheme>): string {
  const colors = [theme.black, theme.red, theme.green, theme.yellow, theme.blue, theme.magenta, theme.cyan, theme.white];
  const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;");
  let out = "";
  let open = false;
  // eslint-disable-next-line no-control-regex -- 需要匹配 ESC
  for (const part of line.split(/(\x1b\[[0-9;]*m)/)) {
    // eslint-disable-next-line no-control-regex
    const m = /^\x1b\[([0-9;]*)m$/.exec(part);
    if (!m) {
      out += esc(part);
      continue;
    }
    if (open) {
      out += "</span>";
      open = false;
    }
    const code = Number(m[1]);
    if (code >= 30 && code <= 37) {
      out += `<span style="color:${colors[code - 30]}">`;
      open = true;
    }
  }
  return out + (open ? "</span>" : "");
}
