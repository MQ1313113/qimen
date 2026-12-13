// 新建 / 编辑一个部署：选包、填参数、从连接树里挑服务器并指派角色。
import { Eye, EyeOff, Plus, Trash2 } from "lucide-react";
import { useMemo, useState } from "react";

import { Button, Checkbox, Field, FileInput, FormError, Modal, Select, TextInput } from "../../components/ui";
import { deployParamValue, errorMessage, type DeployNode, type DeployPack, type DeployPackEntry, type DeployParam, type Deployment } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy } from "../../stores/deploy";
import { ConnectionDialog } from "../connections/ConnectionDialog";

/** 新建时默认的部署方式：有「多机集群」就选它，否则选包里写的第一种 */
function defaultLayout(pack: DeployPack | null | undefined): string {
  const ls = pack?.layouts ?? [];
  return ls.length === 0 || ls.some((l) => l.id === "cluster") ? "cluster" : ls[0].id;
}

/** 表单里一个参数的初始值：保存过的 > 清单里的默认值 > 空 */
function initialParams(pack: DeployPack, saved: Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const p of pack.params) if (p.type !== "password") out[p.key] = deployParamValue(p, saved, p.key);
  return out;
}

/** 参数按分组排好（分组按第一次出现的顺序；没写分组的归到「其他」） */
function grouped(params: DeployParam[]): { group: string; items: DeployParam[] }[] {
  const out: { group: string; items: DeployParam[] }[] = [];
  for (const p of params) {
    const g = p.group ?? "其他";
    const slot = out.find((x) => x.group === g);
    if (slot) slot.items.push(p);
    else out.push({ group: g, items: [p] });
  }
  return out;
}

/**
 * 密码框：打了字之后右边有个小眼睛，点一下看看刚打的对不对（密码只打一遍，打错了自己不知道，改完就登不上了）。
 * 只是把这个框里正打着的字显示出来；已经保存的密码不在框里（框是空的），看不到
 */
function PasswordInput({ label, value, placeholder, onChange }: { label: string; value: string; placeholder: string; onChange: (v: string) => void }) {
  const [shown, setShown] = useState(false);
  return (
    <span className="relative block">
      <TextInput aria-label={label} type={shown && value ? "text" : "password"} autoComplete="new-password" value={value} placeholder={placeholder} style={{ paddingRight: value ? 28 : undefined }} onChange={(e) => onChange(e.target.value)} />
      {value && (
        <button
          type="button"
          className="absolute top-1/2 right-1 -translate-y-1/2 rounded p-1 text-muted hover:bg-hover"
          title={shown ? "不显示" : "显示刚打的内容，核对有没有打错"}
          // 名字里不带这一项的标签：按标签找输入框时不能把这个按钮也找出来
          aria-label={shown ? "不显示刚打的内容" : "显示刚打的内容"}
          onClick={() => setShown(!shown)}
        >
          {shown ? <EyeOff size={13} /> : <Eye size={13} />}
        </button>
      )}
    </span>
  );
}

export function ParamInput({ param, value, onChange, saved }: { param: DeployParam; value: string; onChange: (v: string) => void; saved?: boolean }) {
  const label = param.label;
  switch (param.type) {
    case "bool":
      return <Checkbox label={param.hint ?? "启用"} checked={value === "true"} onChange={(v) => onChange(v ? "true" : "false")} />;
    case "enum":
      return <Select value={value} onChange={onChange} options={param.options.map((o, i) => ({ value: o, label: param.optionLabels?.[i] ?? o }))} />;
    case "multi": {
      // 一组勾选框（原来是个文本框，要照着说明手打 basic、troubleshoot 这种英文词）。值 = 勾中的几个，用空格隔开
      const picked = new Set(value.split(/\s+/).filter(Boolean));
      const toggle = (o: string, on: boolean) => {
        const next = new Set(picked);
        if (on) next.add(o);
        else next.delete(o);
        // 按清单里的先后排；清单里已经没有的旧值留在最后，不悄悄丢掉（后端会说它不认识）
        onChange([...param.options.filter((x) => next.has(x)), ...[...next].filter((x) => !param.options.includes(x))].join(" "));
      };
      // 名字写成空的选项是旧写法 / 别名：已经勾着的才摆出来
      const shown = [...param.options.filter((o, i) => param.optionLabels?.[i] !== "" || picked.has(o)), ...[...picked].filter((x) => !param.options.includes(x))];
      return (
        <span className={`grid gap-x-4 ${shown.length > 6 ? "grid-cols-2" : ""}`} data-multi={param.key}>
          {shown.map((o) => (
            <Checkbox key={o} label={param.optionLabels?.[param.options.indexOf(o)] || o} checked={picked.has(o)} onChange={(on) => toggle(o, on)} />
          ))}
        </span>
      );
    }
    case "text":
      return (
        <textarea
          aria-label={label}
          value={value}
          rows={4}
          spellCheck={false}
          className="w-full resize-none rounded border border-line bg-bg px-2 py-1 font-mono text-[12px] outline-none focus:border-accent"
          onChange={(e) => onChange(e.target.value)}
        />
      );
    case "file":
      return <FileInput label={label} title={`选择${label}`} value={value} onChange={onChange} placeholder="这台电脑上的文件（不选 = 不上传）" />;
    case "password":
      return <PasswordInput label={label} value={value} placeholder={saved ? "已保存（留空 = 保持不变）" : param.generate ? "留空 = 自动生成" : ""} onChange={onChange} />;
    default:
      return <TextInput aria-label={label} inputMode={param.type === "int" ? "numeric" : undefined} value={value} onChange={(e) => onChange(e.target.value)} />;
  }
}

export function DeployEditor({ editing, packs, defaultProject, onClose, onSaved }: { editing: Deployment | null; packs: DeployPackEntry[]; defaultProject: string; onClose: () => void; onSaved: (d: Deployment) => void }) {
  const usable = useMemo(() => packs.filter((e) => e.pack), [packs]);
  const connections = useConnections((s) => s.connections);
  const save = useDeploy((s) => s.save);
  const deployments = useDeploy((s) => s.deployments);
  const projectRows = useDeploy((s) => s.projects);
  // 在这个框上面直接新建 SSH 连接（要用的服务器还不在连接里时，不用先取消、丢掉填了一半的东西）
  const [newConn, setNewConn] = useState(false);

  const [packId, setPackId] = useState(editing?.packId ?? usable[0]?.id ?? "");
  const pack = usable.find((e) => e.id === packId)?.pack ?? null;
  const [name, setName] = useState(editing?.name ?? "");
  // 可以选的项目：项目表里的都算（刚建的空项目也在里面——原来只列已经有部署的，想放进新项目只能手打，打错一个字就多出一个项目）
  const projects = [...new Set([defaultProject, ...projectRows.map((x) => x.name), ...deployments.map((x) => x.project)])].filter(Boolean).sort((a, b) => a.localeCompare(b, "zh"));
  const [prod, setProd] = useState(editing?.prod ?? false);
  const [layoutId, setLayoutId] = useState(editing?.layout ?? defaultLayout(pack));
  const layout = pack?.layouts.find((l) => l.id === layoutId) ?? null;
  // 单节点 / 单机集群：只挑一台服务器，角色和字段照包里的预设来
  const preset = layout && layout.nodes.length > 0 ? layout.nodes[0] : null;
  // 命令自己用的设置（清单里命令的 uses）在点命令时填，不在这个表单里出现；值照样跟着部署保存
  const perCommand = new Set(pack?.commands.flatMap((c) => c.uses ?? []) ?? []);
  const [project, setProject] = useState(editing?.project || defaultProject || "默认");
  const [params, setParams] = useState<Record<string, string>>(() => (pack ? initialParams(pack, editing?.params ?? {}) : {}));
  const [secrets, setSecrets] = useState<Record<string, string>>({});
  const [nodes, setNodes] = useState<DeployNode[]>(editing?.nodes ?? []);
  const [pick, setPick] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const choosePack = (id: string) => {
    setPackId(id);
    const next = usable.find((e) => e.id === id)?.pack;
    setParams(next ? initialParams(next, {}) : {});
    setLayoutId(defaultLayout(next));
    setSecrets({});
    // 角色和字段是包定义的，换了包就对不上了；选好的服务器留着
    setNodes((ns) => ns.map((n) => ({ ...n, roles: [], fields: {} })));
  };

  // 换部署方式不动已经选好的服务器和角色：点一下「单节点」看看再点回「多机集群」，原来选的几台、勾的角色都还在。
  // 只用一台服务器的方式下用的是第一台，角色照预设来（保存时才整理，见 submit）
  const chooseLayout = (id: string) => setLayoutId(id);
  const sshConns = connections.filter((c) => c.kind === "ssh");
  const free = sshConns.filter((c) => !nodes.some((n) => n.connId === c.id));
  const picked = free.some((c) => c.id === pick) ? pick : (free[0]?.id ?? "");
  const patchNode = (i: number, patch: Partial<DeployNode>) => setNodes((ns) => ns.map((n, j) => (j === i ? { ...n, ...patch } : n)));

  // 节点表里的字段列：各角色字段的并集（同名的只占一列）
  const columns: { key: string; label: string }[] = [];
  for (const f of pack?.roles.flatMap((r) => r.fields) ?? []) if (!columns.some((c) => c.key === f.key)) columns.push({ key: f.key, label: f.label });
  const fieldEnabled = (n: DeployNode, key: string) => pack?.roles.some((r) => n.roles.includes(r.id) && r.fields.some((f) => f.key === key)) ?? false;

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!pack) return;
    setBusy(true);
    setError(null);
    try {
      // 没勾的角色用不到的字段不保存
      const cleaned = preset
        ? nodes.slice(0, 1).map((n) => ({ ...n, address: n.address?.trim() || null, roles: [...preset.roles], fields: { ...preset.fields } }))
        : nodes.map((n) => ({ ...n, address: n.address?.trim() || null, fields: Object.fromEntries(Object.entries(n.fields).filter(([k, v]) => v.trim() && fieldEnabled(n, k))) }));
      const typed = Object.fromEntries(Object.entries(secrets).filter(([, v]) => v));
      // 这种部署方式下固定的参数不送（后端以包里写的为准）
      const open = Object.fromEntries(Object.entries(params).filter(([k]) => !(layout && k in layout.params)));
      onSaved(await save(editing?.id ?? null, { name, project, packId, params: open, nodes: cleaned, prod, layout: layoutId }, typed));
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={editing ? `编辑部署「${editing.name}」` : "新建部署"}
      width={900}
      confirmDiscard
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" type="submit" form="deploy-form" disabled={busy || !pack}>
            保存
          </Button>
        </>
      }
    >
      <form id="deploy-form" onSubmit={submit} className="text-[12px]" data-deploy-editor>
        {error && <FormError>{error}</FormError>}
        <Field label="项目" hint="左侧列表按项目分组。可以填新的项目名，也可以选现有的（同一个项目里可以放很多套部署）">
          <TextInput aria-label="项目" list="deploy-projects" value={project} placeholder="例如：生产、测试、本地" onChange={(e) => setProject(e.target.value)} />
          <datalist id="deploy-projects">
            {projects.map((x) => (
              <option key={x} value={x} />
            ))}
          </datalist>
        </Field>
        <Field label="名称" hint="不用自己起：留空就按部署类型（部署包的名称）来；同一个项目里重名会自动加编号">
          <TextInput autoFocus aria-label="部署名称" value={name} placeholder={pack ? `留空 = ${pack.meta.name}` : "留空 = 按部署类型起名"} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field label="部署包" hint={editing ? "已有的部署不能换包" : pack?.meta.description || undefined}>
          <Select value={packId} onChange={choosePack} disabled={!!editing} options={usable.map((e) => ({ value: e.id, label: `${e.pack!.meta.name}（${e.pack!.meta.version}）` }))} />
        </Field>
        <Field label="">
          <Checkbox label="生产环境（危险操作的确认框里会醒目标出）" checked={prod} onChange={setProd} />
        </Field>

        {!pack && <div className="py-6 text-center text-muted">没有可用的部署包</div>}
        {pack && pack.layouts.length > 0 && (
          <div className="mb-2.5 grid grid-cols-[96px_1fr] items-start gap-2">
            {/* 不用 Field：它是个 <label>，里面第一个按钮的名字会被标签文字顶掉（读屏软件会把「单节点」念成「部署方式」） */}
            <span className="pt-1.5 text-right text-[12px] text-muted">部署方式</span>
            <span className="flex flex-col gap-1">
              <span className="flex gap-1" role="radiogroup" aria-label="部署方式">
              {pack.layouts.map((l) => (
                <button
                  key={l.id}
                  type="button"
                  role="radio"
                  aria-checked={l.id === layoutId}
                  disabled={!!editing && l.id !== layoutId}
                  title={l.hint ?? undefined}
                  className={`rounded border px-3 py-1 disabled:opacity-40 ${l.id === layoutId ? "border-accent bg-selected font-medium" : "border-line hover:bg-hover"}`}
                  onClick={() => chooseLayout(l.id)}
                >
                  {l.label}
                </button>
              ))}
              </span>
              <span className="text-[11px] text-muted">{editing ? "已有的部署不能改部署方式" : layout?.hint}</span>
            </span>
          </div>
        )}
        {pack && preset && (
          <>
            <h3 className="mt-4 mb-2 font-semibold">服务器</h3>
            <div className="grid grid-cols-2 gap-x-6" data-deploy-single>
              <Field label="装在哪台" hint="从连接树里的 SSH 连接里挑一台">
                <Select
                  value={nodes[0]?.connId ?? ""}
                  // 只换第一台；在「多机集群」下选好的其余几台留着（切回去还在）
                  onChange={(id) => setNodes((ns) => (id ? [{ connId: id, address: ns[0]?.address ?? null, roles: [], fields: {} }, ...ns.slice(1).filter((n) => n.connId !== id)] : []))}
                  options={[{ value: "", label: sshConns.length ? "（还没有选）" : "连接树里还没有 SSH 连接" }, ...sshConns.map((c) => ({ value: c.id, label: `${c.name}（${c.host}）` }))]}
                />
              </Field>
              <Field label="服务地址" hint="别的机器连这个服务用的地址。不填就是连接的主机地址；Qimen 是经公网连它、别的机器走内网时，填它的内网地址">
                <TextInput
                  aria-label="服务地址"
                  disabled={!nodes[0]}
                  value={nodes[0]?.address ?? ""}
                  placeholder={connections.find((c) => c.id === nodes[0]?.connId)?.host ?? ""}
                  onChange={(e) => patchNode(0, { address: e.target.value })}
                />
              </Field>
            </div>
            <div className="mb-1 ml-[104px] text-[11px] text-muted">
              要用的服务器还不在连接里？
              <button type="button" className="ml-1 text-accent hover:underline" onClick={() => setNewConn(true)}>
                新建 SSH 连接…
              </button>
            </div>
            <div className="mb-1 ml-[104px] text-[11px] text-muted" data-preset-roles>
              {layout && layout.nodes.length > 1 ? (
                <>
                  这台服务器上会起 {layout.nodes.length} 个节点（按「{layout.label}」自动安排，不用自己指派）：
                  {layout.nodes.map((n, i) => (
                    <span key={i} className="block">
                      节点 {i + 1}：{n.roles.map((r) => pack.roles.find((x) => x.id === r)?.label ?? r).join("、")}
                    </span>
                  ))}
                </>
              ) : (
                <>
                  这台服务器上会装：{preset.roles.map((r) => pack.roles.find((x) => x.id === r)?.label ?? r).join("、")}（按「{layout?.label}」自动安排，不用自己指派）
                </>
              )}
            </div>
          </>
        )}
        {pack && !preset && (
          <>
            <h3 className="mt-4 mb-2 font-semibold">服务器与角色</h3>
            <div className="overflow-x-auto rounded border border-line">
              <table className="w-full border-collapse" data-deploy-nodes>
                <thead className="bg-panel text-left text-muted">
                  <tr>
                    <th className="px-2 py-1 font-normal">服务器</th>
                    <th className="px-2 py-1 font-normal" title="节点之间互相访问用的地址。经公网连接、集群内部走内网时填内网地址；不填就用连接的主机地址">
                      集群内地址
                    </th>
                    <th className="px-2 py-1 font-normal">角色</th>
                    {columns.map((c) => (
                      <th key={c.key} className="px-2 py-1 font-normal">
                        {c.label}
                      </th>
                    ))}
                    <th />
                  </tr>
                </thead>
                <tbody>
                  {nodes.length === 0 && (
                    <tr>
                      <td colSpan={4 + columns.length} className="px-2 py-3 text-center text-muted">
                        还没有选服务器。从下面挑一条 SSH 连接加进来
                      </td>
                    </tr>
                  )}
                  {nodes.map((n, i) => {
                    const conn = connections.find((c) => c.id === n.connId);
                    const title = conn?.name ?? "（连接已删除）";
                    return (
                      <tr key={n.connId} className="border-t border-line/60" data-node={title}>
                        <td className={`px-2 py-1 ${conn ? "" : "text-danger"}`}>
                          {title}
                          {conn && <span className="ml-1 text-muted">{conn.host}</span>}
                        </td>
                        <td className="w-36 px-2 py-1">
                          <TextInput aria-label={`${title} 的集群内地址`} value={n.address ?? ""} placeholder={conn?.host ?? ""} onChange={(e) => patchNode(i, { address: e.target.value })} />
                        </td>
                        <td className="px-2 py-1">
                          <span className="flex flex-wrap gap-x-3">
                            {pack.roles.map((r) => (
                              <Checkbox key={r.id} label={r.label} checked={n.roles.includes(r.id)} onChange={(on) => patchNode(i, { roles: on ? [...n.roles, r.id] : n.roles.filter((x) => x !== r.id) })} />
                            ))}
                          </span>
                        </td>
                        {columns.map((c) => (
                          <td key={c.key} className="w-24 px-2 py-1">
                            <TextInput
                              aria-label={`${title} 的${c.label}`}
                              value={n.fields[c.key] ?? ""}
                              disabled={!fieldEnabled(n, c.key)}
                              onChange={(e) => patchNode(i, { fields: { ...n.fields, [c.key]: e.target.value } })}
                            />
                          </td>
                        ))}
                        <td className="w-8 px-1 py-1 text-right">
                          <button type="button" className="rounded p-1 text-muted hover:bg-hover hover:text-danger" title={`移除 ${title}`} aria-label={`移除 ${title}`} onClick={() => setNodes((ns) => ns.filter((_, j) => j !== i))}>
                            <Trash2 size={13} />
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <div className="mt-2 flex items-center gap-2">
              <span className="w-64" data-node-picker>
                <Select value={picked} onChange={setPick} disabled={free.length === 0} options={free.length ? free.map((c) => ({ value: c.id, label: `${c.name}（${c.host}）` })) : [{ value: "", label: sshConns.length ? "所有 SSH 连接都已加入" : "连接树里还没有 SSH 连接" }]} />
              </span>
              <Button disabled={!picked} onClick={() => setNodes((ns) => [...ns, { connId: picked, address: null, roles: [], fields: {} }])}>
                <Plus size={13} /> 添加服务器
              </Button>
              <button type="button" className="text-[11px] text-accent hover:underline" title="要用的服务器还不在连接里：在这里直接建，不用先关掉这个框" onClick={() => setNewConn(true)}>
                新建 SSH 连接…
              </button>
              <span className="ml-auto flex flex-wrap justify-end gap-x-3 text-[11px]" data-role-counts>
                {pack.roles.map((r) => {
                  const n = nodes.filter((x) => x.roles.includes(r.id)).length;
                  const bad = n < r.min || (r.max != null && n > r.max) || (r.odd && n > 0 && n % 2 === 0);
                  const rule = [r.min > 0 ? `至少 ${r.min}` : "", r.max != null ? `最多 ${r.max}` : "", r.odd ? "奇数台" : ""].filter(Boolean).join("，");
                  return (
                    <span key={r.id} className={bad ? "text-danger" : "text-muted"}>
                      {r.label} {n} 台{rule && `（${rule}）`}
                    </span>
                  );
                })}
              </span>
            </div>

          </>
        )}
        {pack && (
          <>
            {layout && Object.keys(layout.params).length > 0 && (
              <div className="mt-3 text-[11px] text-muted" data-fixed-params>
                「{layout.label}」下这几项由 Qimen 定好，不用填：{Object.keys(layout.params).map((k) => pack.params.find((p) => p.key === k)?.label ?? k).join("、")}
              </div>
            )}
            {perCommand.size > 0 && (
              <div className="mt-3 text-[11px] text-muted" data-per-command-note>
                各条命令自己的设置（共 {perCommand.size} 项）不在这里：点那条命令时会摆出来让你填，填过的会记住。
              </div>
            )}
            {grouped(pack.params.filter((p) => !perCommand.has(p.key) && !(layout && p.key in layout.params) && (p.layouts.length === 0 || p.layouts.includes(layoutId)))).map(({ group, items }) => (
              <section key={group}>
                <h3 className="mt-4 mb-2 font-semibold">{group}</h3>
                <div className="grid grid-cols-2 gap-x-6">
                  {items.map((p) => (
                    <Field key={p.key} label={p.label} group={p.type === "multi"} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
                      {p.type === "password" ? (
                        <ParamInput param={p} value={secrets[p.key] ?? ""} saved={editing?.secretKeys.includes(p.key)} onChange={(v) => setSecrets((s) => ({ ...s, [p.key]: v }))} />
                      ) : (
                        <ParamInput param={p} value={params[p.key] ?? ""} onChange={(v) => setParams((s) => ({ ...s, [p.key]: v }))} />
                      )}
                    </Field>
                  ))}
                </div>
              </section>
            ))}
          </>
        )}
      </form>
      {newConn && <ConnectionDialog target={{ editing: null, kind: "ssh", groupId: null }} onClose={() => setNewConn(false)} />}
    </Modal>
  );
}
