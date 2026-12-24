// 一个项目的「部署服务器」：在部署页面里按项目配置、绑定项目。
// 只有这个项目的部署能选到它们；它们不进连接树（见 ConnectionTree / QuickOpen 的过滤）。
import { Pencil, Plus, Server, Trash2 } from "lucide-react";
import { useState } from "react";

import { Button, ConfirmDialog, Modal } from "../../components/ui";
import { errorMessage, type Connection } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy } from "../../stores/deploy";
import { toastError, toastSuccess, UNDO_TTL } from "../../stores/toast";
import { ConnectionDialog } from "../connections/ConnectionDialog";

/** 这个项目的部署服务器（按名字排） */
export function deployServersOf(connections: Connection[], project: string): Connection[] {
  return connections
    .filter((c) => c.deployProject === project)
    .sort((a, b) => a.name.localeCompare(b.name, "zh", { numeric: true }));
}

export function DeployServersDialog({
  project,
  onClose,
  onPicked,
}: {
  project: string;
  onClose: () => void;
  /** 新建完一台之后顺手选进正在编辑的部署（从部署编辑框里打开的） */
  onPicked?: (conn: Connection) => void;
}) {
  const connections = useConnections((s) => s.connections);
  const deleteConnection = useConnections((s) => s.deleteConnection);
  const undoDeleteConnection = useConnections((s) => s.undoDeleteConnection);
  const deployments = useDeploy((s) => s.deployments);
  const servers = deployServersOf(connections, project);
  // 正在新建 / 编辑哪台（null = 没开连接对话框）
  const [editing, setEditing] = useState<{ conn: Connection | null } | null>(null);
  const [removing, setRemoving] = useState<Connection | null>(null);
  const [error, setError] = useState<string | null>(null);

  /** 用到这台服务器的部署（「服务器准备」这类多项目共用的老部署也查） */
  const usedBy = (c: Connection) => deployments.filter((d) => d.nodes.some((n) => n.connId === c.id));

  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title={`部署服务器 · ${project}`} width={620} footer={<Button onClick={onClose}>关闭</Button>}>
      <div className="text-[12px]" data-deploy-servers={project}>
        <div className="mb-2 text-[11px] leading-relaxed text-muted">
          这里配的服务器只属于项目「{project}」，只有这个项目里的部署能选；不会出现在左边的连接树里。勾了「生产环境」的服务器，用它跑的部署命令按生产环境对待。
        </div>
        {error && (
          <div className="mb-2 selectable rounded bg-red-500/10 px-2 py-1.5 text-danger" role="alert" data-deploy-servers-error>
            {error}
          </div>
        )}
        {servers.length === 0 ? (
          <div className="rounded border border-dashed border-line px-3 py-5 text-center text-muted" data-deploy-servers-empty>
            这个项目还没有配置服务器。先添加一台，才能新建并执行部署。
          </div>
        ) : (
          <div className="overflow-hidden rounded border border-line">
            <table className="w-full border-collapse">
              <thead className="bg-panel text-left text-muted">
                <tr>
                  <th className="px-2 py-1 font-normal">名称</th>
                  <th className="px-2 py-1 font-normal">地址</th>
                  <th className="px-2 py-1 font-normal">账号</th>
                  <th className="px-2 py-1 font-normal">环境</th>
                  <th className="w-16 px-2 py-1" />
                </tr>
              </thead>
              <tbody>
                {servers.map((c) => (
                  <tr key={c.id} className="border-t border-line/60" data-deploy-server={c.name}>
                    <td className="px-2 py-1">
                      <span className="inline-flex items-center gap-1">
                        <Server size={12} className="text-muted" aria-hidden />
                        {c.name}
                      </span>
                    </td>
                    <td className="px-2 py-1 font-mono text-[11px]">
                      {c.host}
                      {c.port && c.port !== 22 ? `:${c.port}` : ""}
                    </td>
                    <td className="px-2 py-1">{c.username || "（空）"}</td>
                    <td className="px-2 py-1">
                      {c.env === "prod" ? <span className="rounded bg-danger/10 px-1.5 text-danger">生产环境</span> : <span className="text-muted">普通</span>}
                    </td>
                    <td className="px-2 py-1 text-right whitespace-nowrap">
                      <button type="button" className="rounded p-1 text-muted hover:bg-hover" title={`编辑 ${c.name}`} aria-label={`编辑 ${c.name}`} onClick={() => setEditing({ conn: c })}>
                        <Pencil size={13} />
                      </button>
                      <button
                        type="button"
                        className="rounded p-1 text-muted hover:bg-hover hover:text-danger"
                        title={`删除 ${c.name}`}
                        aria-label={`删除 ${c.name}`}
                        onClick={() => {
                          setError(null);
                          setRemoving(c);
                        }}
                      >
                        <Trash2 size={13} />
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        <div className="mt-2 flex items-center gap-2">
          <Button variant="primary" onClick={() => setEditing({ conn: null })}>
            <Plus size={13} /> 添加服务器
          </Button>
          <span className="text-[11px] text-muted">密码 / 私钥在连接对话框里填，只存本机凭据库，明文不显示。</span>
        </div>
      </div>
      {editing && (
        <ConnectionDialog
          target={{
            editing: editing.conn,
            kind: "ssh",
            groupId: null,
            deployProject: project,
            onSaved: (c) => {
              // 新加的才顺手选进正在编辑的部署；改已有的不动服务器清单
              if (!editing.conn) onPicked?.(c);
            },
          }}
          onClose={() => setEditing(null)}
        />
      )}
      {removing && (
        <ConfirmDialog
          open
          title="删除服务器"
          message={
            <>
              确定从项目「{project}」里删除服务器「{removing.name}」（{removing.username ? `${removing.username}@` : ""}
              {removing.host}）吗？
              {usedBy(removing).length > 0 ? `还有 ${usedBy(removing).length} 个部署在用它：要先编辑那些部署、把它移走才能删。` : "它的登录密码 / 私钥也一起删掉。"}
            </>
          }
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            const used = usedBy(removing);
            if (used.length > 0) {
              throw new Error(`「${used.map((d) => d.name).join("」「")}」还在用这台服务器：先编辑这些部署，把它从服务器清单里移走，再删`);
            }
            // 失败就把错误抛给确认框，它会显示在框里、框不关
            const gone = removing;
            await deleteConnection(gone.id);
            setRemoving(null);
            toastSuccess(`已删除服务器「${gone.name}」`, {
              ttl: UNDO_TTL,
              action: {
                label: "撤销",
                run: () => {
                  void undoDeleteConnection(gone.id).then(
                    () => toastSuccess(`已恢复服务器「${gone.name}」`),
                    (e) => toastError(errorMessage(e)),
                  );
                },
              },
            });
          }}
        />
      )}
    </Modal>
  );
}
