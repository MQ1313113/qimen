// 部署命令执行过程中的提问（sudo 密码、第一次连接的主机指纹、登录密码、私钥口令）。
//
// 挂在应用最外层：不管这时候在看「连接」还是别的部署，提问都弹得出来，并写明是哪套部署在问。
// 原来挂在部署详情里，只有正看着那一套部署时才显示——点了命令之后切到别处，提问没地方出来，
// 等满 3 分钟按取消处理，命令失败；「按顺序做」的每一条都重新连接、重新问，于是一条接一条地失败。
import { useDeploy } from "../../stores/deploy";
import { PromptHost } from "../ssh/PromptDialogs";

export function DeployPrompts() {
  const runs = useDeploy((s) => s.runs);
  const deployments = useDeploy((s) => s.deployments);
  return (
    <>
      {Object.values(runs)
        .filter((r) => r.status === "running")
        .map((r) => {
          const name = deployments.find((d) => d.id === r.deployId)?.name;
          return <PromptHost key={r.runId} sessionPrefix={`deploy-${r.runId}`} visible context={`部署${name ? `「${name}」` : ""}正在执行「${r.label}」，需要你确认一下才能继续`} />;
        })}
    </>
  );
}
