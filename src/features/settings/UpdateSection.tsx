// 设置页「版本与更新」一节：当前版本号、检查更新、下载安装、重启生效。
// 更新源是 GitHub Releases 的 latest.json（见 docs/release.md）。
import { useEffect } from "react";

import { Button, Checkbox, FormError } from "../../components/ui";
import { updateApi } from "../../lib/ipc";
import { useUpdate } from "../../stores/update";

const size = (n: number) => (n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`);

export function UpdateSection() {
  const { version, phase, autoCheck, loadVersion, setAutoCheck, check, install } = useUpdate();
  useEffect(() => {
    loadVersion();
  }, [loadVersion]);

  const busy = phase.kind === "checking" || phase.kind === "downloading" || phase.kind === "installing";
  const restart = () => {
    updateApi.restart().catch(() => {});
  };

  return (
    <div className="ml-[104px] flex flex-col gap-2 text-[12px]" data-update-section>
      <div className="flex items-center gap-2">
        <span className="selectable" data-app-version>
          Qimen {version ? `v${version}` : "…"}
        </span>
        <span className="flex-1" />
        <Button onClick={() => check()} disabled={busy} title={busy ? "正在处理…" : "到 GitHub Releases 上看有没有新版本"}>
          {phase.kind === "checking" ? "检查中…" : "检查更新"}
        </Button>
      </div>
      <Checkbox
        label="启动时自动检查更新"
        hint="每天最多查一次；查到新版本会在窗口右下角提示，不会自己安装"
        checked={autoCheck}
        onChange={setAutoCheck}
      />

      {phase.kind === "latest" && (
        <div className="text-muted" data-update-status="latest">
          已经是最新版本。
        </div>
      )}

      {(phase.kind === "found" || phase.kind === "downloading" || phase.kind === "installing" || phase.kind === "installed") && (
        <div className="rounded border border-line p-2" data-update-status={phase.kind}>
          <div className="font-semibold">发现新版本 v{phase.info.version}</div>
          {phase.info.date != null && (
            <div className="mt-0.5 text-[11px] text-muted">发布于 {new Date(phase.info.date * 1000).toLocaleDateString("zh-CN")}</div>
          )}
          {phase.info.notes && (
            <div className="selectable mt-1 max-h-40 overflow-auto whitespace-pre-wrap text-[11px] text-muted" data-update-notes>
              {phase.info.notes}
            </div>
          )}
          <div className="mt-2 flex items-center gap-2">
            {phase.kind === "found" && (
              <Button variant="primary" onClick={() => install()}>
                下载并安装
              </Button>
            )}
            {phase.kind === "downloading" && (
              <>
                <progress
                  className="w-48"
                  value={phase.total ? phase.downloaded : undefined}
                  max={phase.total ?? undefined}
                  data-update-progress
                />
                <span className="text-muted">
                  正在下载 {size(phase.downloaded)}
                  {phase.total ? ` / ${size(phase.total)}` : ""}
                </span>
              </>
            )}
            {phase.kind === "installing" && <span className="text-muted">正在校验并安装…</span>}
            {phase.kind === "installed" && (
              <>
                <Button variant="primary" onClick={restart}>
                  立即重启
                </Button>
                <span className="text-muted">安装好了，重启 Qimen 之后生效。</span>
              </>
            )}
          </div>
        </div>
      )}

      {phase.kind === "error" && (
        <div className="flex flex-col gap-1" data-update-status="error">
          <FormError>{phase.message}</FormError>
          {phase.info && (
            <Button onClick={() => install()} title={`重新下载并安装 v${phase.info.version}`}>
              重试安装 v{phase.info.version}
            </Button>
          )}
        </div>
      )}

      <div className="text-[11px] text-muted">更新包由开发者签名，校验不过不会安装；下载安装前会先问你。</div>
    </div>
  );
}
