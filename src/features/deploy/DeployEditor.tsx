// 新建 / 编辑一个部署：选包、填参数、从连接树里挑服务器并指派角色。
import { Eye, EyeOff, Plus, Trash2 } from "lucide-react";
import { useMemo, useState } from "react";

import { Button, Checkbox, Field, FileInput, FormError, Modal, Select, TextInput } from "../../components/ui";
import { deployApi, deployParamValue, errorMessage, type DeployNode, type DeployNodeNetwork, type DeployPack, type DeployPackEntry, type DeployParam, type Deployment } from "../../lib/ipc";
import { useConnections } from "../../stores/connections";
import { useDeploy } from "../../stores/deploy";
import { ConnectionDialog } from "../connections/ConnectionDialog";
import { PromptHost } from "../ssh/PromptDialogs";
import { deployServersOf, DeployServersDialog } from "./DeployServers";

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

/** 文件类参数的值以它开头 = 不是这台电脑上的文件，是服务器上已经有的（后端 `pack::SERVER_FILE`） */
export const SERVER_FILE = "server:";
/** 「服务器准备」→「给 IP 签证书」签好的文件在服务器上的位置；各服务包的证书三项都叫这几个名字 */
export const IP_CERT_FILES: Record<string, string> = {
  TLS_CERT: `${SERVER_FILE}/etc/qimen/ip-cert/fullchain.pem`,
  TLS_KEY: `${SERVER_FILE}/etc/qimen/ip-cert/server.key`,
  TLS_CA: `${SERVER_FILE}/etc/qimen/ip-cert/ca.crt`,
};

/** 文件类参数：这台电脑上的文件，或者（证书那几项）服务器上签好的 IP 证书 */
function FileParam({ param, value, onChange, onFill }: { param: DeployParam; value: string; onChange: (v: string) => void; onFill?: (kv: Record<string, string>) => void }) {
  if (value.startsWith(SERVER_FILE)) {
    const path = value.slice(SERVER_FILE.length);
    return (
      <span className="flex items-center gap-2" data-server-file={param.key}>
        {/* 只读的框放在前面：外层 Field 是 <label>，点标签文字时落到它上面，不会误点「不用了」 */}
        <TextInput readOnly aria-label={param.label} title={path} value={`服务器上的 ${path}`} />
        <button
          type="button"
          aria-label="不用了"
          className="inline-flex h-7 shrink-0 items-center justify-center rounded border border-line bg-panel px-3 text-[12px] whitespace-nowrap hover:bg-hover"
          onClick={() => (onFill && param.key in IP_CERT_FILES ? onFill(Object.fromEntries(Object.keys(IP_CERT_FILES).map((k) => [k, ""]))) : onChange(""))}
        >
          不用了
        </button>
      </span>
    );
  }
  return (
    <span className="flex flex-col gap-1">
      <FileInput label={param.label} title={`选择${param.label}`} value={value} onChange={onChange} placeholder="这台电脑上的文件（不选 = 不上传）" />
      {param.key in IP_CERT_FILES && (
        <button
          type="button"
          className="self-start text-[11px] text-accent hover:underline"
          data-use-ip-cert={param.key}
          title="用「服务器准备」→「给 IP 签证书」在每台服务器上签好的证书（/etc/qimen/ip-cert），部署时在服务器上直接复制，不从这台电脑传"
          onClick={() => (onFill ? onFill(IP_CERT_FILES) : onChange(IP_CERT_FILES[param.key]))}
        >
          用服务器上签好的 IP 证书
        </button>
      )}
    </span>
  );
}

export function ParamInput({ param, value, onChange, saved, onFill }: { param: DeployParam; value: string; onChange: (v: string) => void; saved?: boolean; onFill?: (kv: Record<string, string>) => void }) {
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
      return <FileParam param={param} value={value} onChange={onChange} onFill={onFill} />;
    case "password":
      return <PasswordInput label={label} value={value} placeholder={saved ? "已保存（留空 = 保持不变）" : param.generate ? "留空 = 自动生成" : ""} onChange={onChange} />;
    default:
      return <TextInput aria-label={label} inputMode={param.type === "int" ? "numeric" : undefined} value={value} onChange={(e) => onChange(e.target.value)} />;
  }
}

type NetState = { loading: true } | { loading: false; data: DeployNodeNetwork } | { loading: false; error: string };

/**
 * 一台服务器的网卡（`deployApi.nodeNetwork` 读回来的）：一排小按钮，点私有地址 = 填进内网地址，点公网地址 = 填进外网地址。
 * 读的时候 / 读不出来时说一句，并给「重新识别」
 */
function NicLine({ title, state, onProbe, onPick }: { title: string; state: NetState | undefined; onProbe: () => void; onPick: (nic: { address: string; private: boolean }) => void }) {
  if (!state)
    return (
      <button type="button" className="text-[11px] text-accent hover:underline" title="连上这台服务器读一下它有哪几块网卡、各是什么地址（只读）" onClick={onProbe} data-nic-probe={title}>
        识别网卡
      </button>
    );
  if (state.loading) return <span className="text-[11px] text-muted" data-nic-line={title}>正在读这台服务器的网卡…</span>;
  if ("error" in state)
    return (
      <span className="text-[11px] text-muted" data-nic-line={title}>
        没能读出网卡：{state.error}
        <button type="button" className="ml-2 text-accent hover:underline" onClick={onProbe}>
          重新识别
        </button>
      </span>
    );
  const nics = state.data.nics;
  return (
    <span className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px] text-muted" data-nic-line={title}>
      {nics.length === 0 ? "没读到网卡地址（不是 Linux，或者没有 ip 命令）" : "网卡："}
      {nics.map((n) => (
        <button
          key={`${n.name}-${n.address}`}
          type="button"
          className="rounded border border-line px-1 hover:bg-hover"
          title={n.private ? "点一下填进「内网地址」" : "点一下填进「外网地址」"}
          data-nic={n.address}
          onClick={() => onPick(n)}
        >
          {n.name} {n.address}（{n.private ? "内网" : "公网"}
          {n.default ? "，默认路由" : ""}）
        </button>
      ))}
      <button type="button" className="text-accent hover:underline" onClick={onProbe}>
        重新识别
      </button>
    </span>
  );
}

/** 服务器那一段下面的一句话：项目还没有服务器时醒目地说要先配置（部署只能选本项目的服务器） */
function ServerNotice({ project, servers, foreign, onManage, onNew, className }: { project: string; servers: number; foreign: string[]; onManage: () => void; onNew: () => void; className?: string }) {
  return (
    <div className={className} data-server-notice>
      {servers === 0 && foreign.length === 0 ? (
        <div className="mb-1 rounded bg-amber-500/10 px-2 py-1 text-[11px] text-amber-800" data-no-servers>
          项目「{project}」还没有配置服务器。新建部署前，要先在部署页面里配置这个项目的服务器连接信息（地址、账号、密码 / 私钥）。
        </div>
      ) : null}
      <span className="text-[11px] text-muted">
        要用的服务器不在这里？
        <button type="button" className="ml-1 text-accent hover:underline" onClick={onManage}>
          配置服务器…
        </button>
        <button type="button" className="ml-2 text-accent hover:underline" onClick={onNew} data-new-deploy-server>
          新建服务器…
        </button>
      </span>
    </div>
  );
}

export function DeployEditor({ editing, packs, defaultProject, onClose, onSaved }: { editing: Deployment | null; packs: DeployPackEntry[]; defaultProject: string; onClose: () => void; onSaved: (d: Deployment) => void }) {
  const usable = useMemo(() => packs.filter((e) => e.pack), [packs]);
  const connections = useConnections((s) => s.connections);
  const save = useDeploy((s) => s.save);
  const deployments = useDeploy((s) => s.deployments);
  const projectRows = useDeploy((s) => s.projects);
  // 在这个框上面直接新建 SSH 连接（要用的服务器还不在连接里时，不用先取消、丢掉填了一半的东西）
  const [newConn, setNewConn] = useState(false);
  // 这个项目的部署服务器清单（管理对话框）
  const [serversOpen, setServersOpen] = useState(false);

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
  // 各台服务器读出来的网卡（只在这次编辑里有效，不保存）
  const [nets, setNets] = useState<Record<string, NetState>>({});
  const [netSession] = useState(() => `deploy-net-${crypto.randomUUID()}`);
  /**
   * 到服务器上读网卡。读到了、内网地址还空着、建议的内网地址又不是连接的主机地址时，自动填进去
   * （服务之间默认走内网；连接的主机地址就是内网地址的话不用填）
   */
  const probe = (connId: string) => {
    setNets((s) => ({ ...s, [connId]: { loading: true } }));
    deployApi
      .nodeNetwork(connId, `${netSession}-${connId}`)
      .then((data) => {
        setNets((s) => ({ ...s, [connId]: { loading: false, data } }));
        const host = connections.find((c) => c.id === connId)?.host.trim() ?? "";
        if (data.lan && data.lan !== host) setNodes((ns) => ns.map((n) => (n.connId === connId && !n.address?.trim() ? { ...n, address: data.lan } : n)));
      })
      .catch((e) => setNets((s) => ({ ...s, [connId]: { loading: false, error: errorMessage(e) } })));
  };
  const pickNic = (connId: string, nic: { address: string; private: boolean }) =>
    setNodes((ns) => ns.map((n) => (n.connId === connId ? (nic.private ? { ...n, address: nic.address } : { ...n, publicAddress: nic.address }) : n)));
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
  // 能选的服务器只有两种：绑定在这个项目上的部署服务器；以及老部署里已经用着的普通 SSH 连接（兼容老数据，不绑项目）
  const projectServers = deployServersOf(connections, project);
  const legacyIds = new Set((editing?.nodes ?? []).map((n) => n.connId).filter((id) => connections.find((c) => c.id === id)?.deployProject == null));
  const sshConns = [...projectServers, ...connections.filter((c) => c.kind === "ssh" && legacyIds.has(c.id) && !projectServers.some((p) => p.id === c.id))];
  const free = sshConns.filter((c) => !nodes.some((n) => n.connId === c.id));
  const picked = free.some((c) => c.id === pick) ? pick : (free[0]?.id ?? "");
  // 选了几台已经不属于这个项目的服务器（部署挪了项目 / 项目名改了）：保存前拦下
  const foreign = nodes.map((n) => connections.find((c) => c.id === n.connId)).filter((c) => c && !sshConns.some((x) => x.id === c.id));
  const patchNode = (i: number, patch: Partial<DeployNode>) => setNodes((ns) => ns.map((n, j) => (j === i ? { ...n, ...patch } : n)));

  // 节点表里的字段列：各角色字段的并集（同名的只占一列）
  const columns: { key: string; label: string }[] = [];
  for (const f of pack?.roles.flatMap((r) => r.fields) ?? []) if (!columns.some((c) => c.key === f.key)) columns.push({ key: f.key, label: f.label });
  const fieldEnabled = (n: DeployNode, key: string) => pack?.roles.some((r) => n.roles.includes(r.id) && r.fields.some((f) => f.key === key)) ?? false;

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!pack) return;
    if (!editing && projectServers.length === 0) {
      setError(`项目「${project || "默认"}」还没有配置服务器。先点「配置服务器…」把这个项目要用的服务器（地址、账号、密码 / 私钥）配好，再新建部署`);
      return;
    }
    if (foreign.length > 0) {
      setError(`「${foreign.map((c) => c!.name).join("」「")}」不是项目「${project}」的部署服务器。先在部署页面给这个项目配置服务器（「配置服务器…」），或者把它们从服务器清单里移走`);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      // 没勾的角色用不到的字段不保存
      const cleaned = preset
        ? nodes.slice(0, 1).map((n) => ({ ...n, address: n.address?.trim() || null, publicAddress: n.publicAddress?.trim() || null, roles: [...preset.roles], fields: { ...preset.fields } }))
        : nodes.map((n) => ({ ...n, address: n.address?.trim() || null, publicAddress: n.publicAddress?.trim() || null, fields: Object.fromEntries(Object.entries(n.fields).filter(([k, v]) => v.trim() && fieldEnabled(n, k))) }));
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
          <Button variant="primary" type="submit" form="deploy-form" disabled={!pack} loading={busy}>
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
              <Field label="装在哪台" hint="从本项目的部署服务器里挑一台（在部署页面里按项目配置）">
                <Select
                  value={nodes[0]?.connId ?? ""}
                  // 只换第一台；在「多机集群」下选好的其余几台留着（切回去还在）
                  onChange={(id) => {
                    // 换了服务器：地址是那台的，不带过去；读一下新那台的网卡
                    setNodes((ns) => (id ? [{ connId: id, address: null, publicAddress: null, roles: [], fields: {} }, ...ns.slice(1).filter((n) => n.connId !== id)] : []));
                    if (id) probe(id);
                  }}
                  options={[{ value: "", label: sshConns.length ? "（还没有选）" : "这个项目还没有配置服务器" }, ...sshConns.map((c) => ({ value: c.id, label: `${c.name}（${c.host}）` }))]}
                />
              </Field>
              <Field label="内网地址" hint="别的服务连它用的地址（服务之间一律走内网）。选服务器时会读它的网卡自动填；不填就是连接的主机地址">
                <TextInput
                  aria-label="内网地址"
                  disabled={!nodes[0]}
                  value={nodes[0]?.address ?? ""}
                  placeholder={connections.find((c) => c.id === nodes[0]?.connId)?.host ?? ""}
                  onChange={(e) => patchNode(0, { address: e.target.value })}
                />
              </Field>
              <Field label="外网地址" hint="外面的人 / 系统连这个服务用的地址，连接信息里给的就是它。不填就是连接的主机地址；云主机的公网 IP 不在网卡上，要自己填">
                <TextInput
                  aria-label="外网地址"
                  disabled={!nodes[0]}
                  value={nodes[0]?.publicAddress ?? ""}
                  placeholder={connections.find((c) => c.id === nodes[0]?.connId)?.host ?? ""}
                  onChange={(e) => patchNode(0, { publicAddress: e.target.value })}
                />
              </Field>
            </div>
            {nodes[0] && (
              <div className="mb-1 ml-[104px]">
                <NicLine title={connections.find((c) => c.id === nodes[0].connId)?.name ?? ""} state={nets[nodes[0].connId]} onProbe={() => probe(nodes[0].connId)} onPick={(nic) => pickNic(nodes[0].connId, nic)} />
              </div>
            )}
            <ServerNotice project={project} servers={projectServers.length} foreign={foreign.map((c) => c!.name)} onManage={() => setServersOpen(true)} onNew={() => setNewConn(true)} className="mb-1 ml-[104px]" />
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
            {projectServers.length === 0 && foreign.length === 0 && (
              <div className="mb-2 rounded bg-amber-500/10 px-2 py-1 text-[11px] text-amber-800" data-no-servers>
                项目「{project}」还没有配置服务器。新建部署前，要先在部署页面里配置这个项目的服务器连接信息（下面的「配置服务器…」）。
              </div>
            )}
            <div className="overflow-x-auto rounded border border-line">
              <table className="w-full border-collapse" data-deploy-nodes>
                <thead className="bg-panel text-left text-muted">
                  <tr>
                    <th className="px-2 py-1 font-normal">服务器</th>
                    <th className="px-2 py-1 font-normal" title="服务之间互相访问用的地址（一律走内网）。加服务器时会读它的网卡自动填；不填就用连接的主机地址">
                      内网地址
                    </th>
                    <th className="px-2 py-1 font-normal" title="外面的人 / 系统连服务用的地址，连接信息里给的就是它。不填就用连接的主机地址；云主机的公网 IP 不在网卡上，要自己填">
                      外网地址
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
                      <td colSpan={5 + columns.length} className="px-2 py-3 text-center text-muted">
                        还没有选服务器。从下面挑一台本项目的部署服务器加进来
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
                          {conn && (
                            <span className="block">
                              <NicLine title={title} state={nets[n.connId]} onProbe={() => probe(n.connId)} onPick={(nic) => pickNic(n.connId, nic)} />
                            </span>
                          )}
                        </td>
                        <td className="w-36 px-2 py-1">
                          <TextInput aria-label={`${title} 的内网地址`} value={n.address ?? ""} placeholder={conn?.host ?? ""} onChange={(e) => patchNode(i, { address: e.target.value })} />
                        </td>
                        <td className="w-36 px-2 py-1">
                          <TextInput aria-label={`${title} 的外网地址`} value={n.publicAddress ?? ""} placeholder={conn?.host ?? ""} onChange={(e) => patchNode(i, { publicAddress: e.target.value })} />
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
            {foreign.length > 0 && (
              <div className="mb-1 text-[11px] text-danger" data-foreign-servers>
                「{foreign.map((c) => c!.name).join("」「")}」不属于项目「{project}」：请先把它移走，或在上面把项目改回原来的
              </div>
            )}
            <div className="mt-2 flex items-center gap-2">
              <span className="w-64" data-node-picker>
                <Select value={picked} onChange={setPick} disabled={free.length === 0} options={free.length ? free.map((c) => ({ value: c.id, label: `${c.name}（${c.host}）` })) : [{ value: "", label: sshConns.length ? "本项目的服务器都已加入" : "这个项目还没有配置服务器" }]} />
              </span>
              <Button
                disabled={!picked}
                onClick={() => {
                  setNodes((ns) => [...ns, { connId: picked, address: null, publicAddress: null, roles: [], fields: {} }]);
                  probe(picked);
                }}
              >
                <Plus size={13} /> 添加服务器
              </Button>
              <button type="button" className="text-[11px] text-accent hover:underline" title="在部署页面里配置这个项目的服务器（增删改、密码 / 私钥）" onClick={() => setServersOpen(true)} data-manage-servers>
                配置服务器…
              </button>
              <button type="button" className="text-[11px] text-accent hover:underline" title="要用的服务器还不在里面：在这里直接建成这个项目的部署服务器，不用先关掉这个框" onClick={() => setNewConn(true)}>
                新建服务器…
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
            {grouped(
              pack.params.filter(
                (p) =>
                  !perCommand.has(p.key) &&
                  !(layout && p.key in layout.params) &&
                  (p.layouts.length === 0 || p.layouts.includes(layoutId)) &&
                  // 只在别的参数取特定值时用得着的（showWhen）：值照样保存
                  Object.entries(p.showWhen ?? {}).every(([k, allowed]) => allowed.includes(params[k] ?? "")),
              ),
            ).map(({ group, items }) => (
              <section key={group}>
                <h3 className="mt-4 mb-2 font-semibold">{group}</h3>
                <div className="grid grid-cols-2 gap-x-6">
                  {items.map((p) => (
                    <Field key={p.key} label={p.label} group={p.type === "multi"} hint={p.type === "bool" ? undefined : (p.hint ?? undefined)}>
                      {p.type === "password" ? (
                        <ParamInput param={p} value={secrets[p.key] ?? ""} saved={editing?.secretKeys.includes(p.key)} onChange={(v) => setSecrets((s) => ({ ...s, [p.key]: v }))} />
                      ) : (
                        <ParamInput
                          param={p}
                          value={params[p.key] ?? ""}
                          onChange={(v) => setParams((s) => ({ ...s, [p.key]: v }))}
                          // 证书、私钥、CA 一起换成服务器上签好的（包里没有的那项不填）
                          onFill={(kv) => setParams((s) => ({ ...s, ...Object.fromEntries(Object.entries(kv).filter(([k]) => pack.params.some((x) => x.key === k))) }))}
                        />
                      )}
                    </Field>
                  ))}
                </div>
              </section>
            ))}
          </>
        )}
      </form>
      {/* 读网卡时连服务器要问的（主机指纹、密码…） */}
      <PromptHost sessionPrefix={netSession} visible context="正在读这台服务器的网卡（给内网地址填默认值）" />
      {newConn && (
        <ConnectionDialog
          target={{ editing: null, kind: "ssh", groupId: null, deployProject: project, onSaved: (c) => setPick(c.id) }}
          onClose={() => setNewConn(false)}
        />
      )}
      {serversOpen && (
        <DeployServersDialog
          project={project}
          onClose={() => setServersOpen(false)}
          onPicked={(c) => setNodes((ns) => (ns.some((n) => n.connId === c.id) ? ns : [...ns, { connId: c.id, address: null, publicAddress: null, roles: [], fields: {} }]))}
        />
      )}
    </Modal>
  );
}
