import { CircleAlert, CircleCheck, Loader2, PlugZap } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { Button, Checkbox, FileInput, Field, KindIcon, Modal, Select, TextInput } from "../../components/ui";
import type {
  Connection,
  ConnectionInput,
  ConnectionKind,
  DriverMode,
  Env,
  ForwardSpec,
  RemoteForwardSpec,
  SocksSpec,
  Group,
  SecretField,
} from "../../lib/ipc";
import { api, errorMessage } from "../../lib/ipc";
import { DRIVER_LABEL, ENCODINGS, KIND_ORDER, KINDS, SSH_AUTH } from "../../lib/kinds";
import { isMac } from "../../lib/shortcuts";
import { useConnections, type SecretChanges } from "../../stores/connections";
import { usePrompts } from "../../stores/prompts";
import { PromptHost } from "../ssh/PromptDialogs";
import { ForwardsEditor } from "./ForwardsEditor";
import { RemoteForwardsEditor, SocksEditor } from "./RemoteForwards";

type Options = Record<string, unknown>;

export interface ConnectionDialogTarget {
  /** 编辑已有连接；为空表示新建 */
  editing: Connection | null;
  kind: ConnectionKind;
  groupId: string | null;
  /** 新建时预填（如把快速连接保存为正式连接） */
  prefill?: Partial<Pick<ConnectionInput, "name" | "host" | "port" | "username">>;
  /** 保存成功后的回调 */
  onSaved?: (conn: Connection) => void;
}

/** 分组按层级展开成带缩进的下拉选项 */
export function groupOptions(groups: Group[]) {
  const out: { value: string; label: string }[] = [{ value: "", label: "（不分组）" }];
  const walk = (parentId: string | null, depth: number) => {
    for (const g of groups.filter((g) => g.parentId === parentId)) {
      out.push({ value: g.id, label: `${"　".repeat(depth)}${g.name}` });
      walk(g.id, depth + 1);
    }
  };
  walk(null, 0);
  return out;
}

export function ConnectionDialog({ target, onClose }: { target: ConnectionDialogTarget; onClose: () => void }) {
  const { groups, connections, saveConnection } = useConnections();
  const editing = target.editing;

  const [kind, setKind] = useState<ConnectionKind>(editing?.kind ?? target.kind);
  const meta = KINDS[kind];
  const [name, setName] = useState(editing?.name ?? target.prefill?.name ?? "");
  const [groupId, setGroupId] = useState(editing?.groupId ?? target.groupId ?? "");
  const [env, setEnv] = useState<Env>(editing?.env ?? "local");
  const [host, setHost] = useState(editing?.host ?? target.prefill?.host ?? "");
  const [port, setPort] = useState(editing?.port?.toString() ?? target.prefill?.port?.toString() ?? "");
  const [username, setUsername] = useState(editing?.username ?? target.prefill?.username ?? (kind === "ssh" ? "root" : ""));
  const [driverMode, setDriverMode] = useState<DriverMode>(editing?.driverMode ?? meta.drivers[0]);
  const [tunnelId, setTunnelId] = useState(editing?.tunnelId ?? "");
  const [options, setOptions] = useState<Options>(editing?.options ?? {});
  const [secrets, setSecrets] = useState<Partial<Record<SecretField, string>>>({});
  const [clearSecrets, setClearSecrets] = useState<Partial<Record<SecretField, boolean>>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // 测试连接：每次测试一个新 ID；结果带着 ID 回来，对不上（期间又点了一次，或改了设置）就丢弃
  const [test, setTest] = useState<{ id: string; fp: string; state: "running" | "ok" | "fail"; message?: string; elapsedMs?: number } | null>(null);
  const testSeq = useRef(0);
  const [dialogId] = useState(() => Math.random().toString(36).slice(2, 10));
  const liveTest = useRef<string | null>(null);
  const testBox = useRef<HTMLDivElement>(null);
  useEffect(
    () => () => {
      // 对话框关了：还在等回答的提问（指纹 / 密码）直接取消，后端的测试随之结束
      if (liveTest.current) usePrompts.getState().dropSession(`conn-test-${liveTest.current}`);
    },
    [],
  );

  const opt = <T,>(key: string, fallback: T) => (options[key] as T | undefined) ?? fallback;
  const setOpt = (key: string, value: unknown) => {
    setOptions((o) => ({ ...o, [key]: value }));
    setError(null);
  };
  const saved = (f: SecretField) => editing?.savedSecrets.includes(f) ?? false;

  const changeKind = (k: ConnectionKind) => {
    setKind(k);
    setDriverMode(KINDS[k].drivers[0]);
    setOptions({});
    // 只替换上一个类型的默认用户名，不覆盖用户手填的值
    setUsername((u) => (u === "" || u === "root" ? (k === "ssh" ? "root" : "") : u));
  };

  const sshConns = useMemo(
    () => connections.filter((c) => c.kind === "ssh" && c.id !== editing?.id),
    [connections, editing?.id],
  );

  // 测试结果只对「测的那一份设置」有效：之后改了主机 / 密码等，旧结果就不再显示，免得误以为新设置也通
  const formFp = JSON.stringify([kind, host, port, username, driverMode, tunnelId, options, secrets, clearSecrets]);
  const shownTest = test && test.fp === formFp ? test : null;
  // 结果条在表单最下面：出现 / 变化时滚到可见（SSH 的表单很长）
  const shownState = shownTest?.state;
  useEffect(() => {
    if (shownState) testBox.current?.scrollIntoView({ block: "nearest" });
  }, [shownState]);

  /** 校验并组装要提交的设置；有问题时返回给用户看的说明。测试连接不要求先起名字、也不管端口转发 */
  const buildInput = (forSave: boolean): ConnectionInput | string => {
    const layout = meta.layout;
    if (forSave && !name.trim()) return "请填写连接名称";
    if (layout !== "sqlite" && layout !== "jdbc" && !host.trim()) return "请填写主机地址";
    if (layout === "sqlite" && !opt("filePath", "")) return "请填写数据库文件路径";
    if (layout === "jdbc" && !opt("jdbcUrl", "")) return "请填写 JDBC URL";
    if (kind === "redis" && options.mode === "sentinel" && !String(options.sentinelMaster ?? "").trim()) return "哨兵模式要填主节点名称";
    if (kind === "redis" && options.tls && !!String(options.tlsCertPath ?? "").trim() !== !!String(options.tlsKeyPath ?? "").trim()) return "客户端证书和客户端私钥要一起填（或者都不填）";
    const portNum = port.trim() ? Number(port) : null;
    if (portNum !== null && !(Number.isInteger(portNum) && portNum >= 1 && portNum <= 65535)) return "端口必须是 1–65535 的整数";

    if (forSave) {
      const forwards = (options.forwards as ForwardSpec[] | undefined) ?? [];
      const badForward = forwards.findIndex((f) => !f.remoteHost || !f.remotePort);
      if (meta.layout === "ssh" && badForward >= 0) return `第 ${badForward + 1} 条端口转发缺少远程主机或端口`;
      const ports = forwards.filter((f) => f.bindPort).map((f) => `${f.bindHost}:${f.bindPort}`);
      if (new Set(ports).size !== ports.length) return "端口转发中有重复的本地端口";
      if (meta.layout === "ssh") {
        const remote = (options.remoteForwards as RemoteForwardSpec[] | undefined) ?? [];
        const bad = remote.findIndex((f) => !f.localPort || !f.localHost);
        if (bad >= 0) return `第 ${bad + 1} 条远程转发缺少本机目标（地址或端口）`;
        const keys = remote.filter((f) => f.bindPort).map((f) => `${f.bindHost}:${f.bindPort}`);
        if (new Set(keys).size !== keys.length) return "远程转发中有重复的服务器端口";
        const socks = options.socks as SocksSpec | null | undefined;
        if (socks && socks.bindPort === 0 && socks.bindHost !== "127.0.0.1" && socks.bindHost !== "0.0.0.0") return "SOCKS 代理的监听地址无效";
      }
    }

    return {
      groupId: groupId || null,
      kind,
      name: name.trim(),
      host: host.trim(),
      // 哨兵的默认端口是 26379，不是 Redis 的 6379
      port: portNum ?? (kind === "redis" && options.mode === "sentinel" ? 26379 : meta.defaultPort),
      username: username.trim(),
      env,
      driverMode,
      tunnelId: tunnelId || null,
      options,
    };
  };

  const runTest = async () => {
    setError(null);
    const input = buildInput(false);
    if (typeof input === "string") return setError(input);
    const id = `${dialogId}-${++testSeq.current}`;
    liveTest.current = id;
    const fp = formFp;
    setTest({ id, fp, state: "running" });
    try {
      const r = await api.testConnection({
        testId: id,
        editingId: editing?.id ?? null,
        input,
        password: secrets.password || null,
        passphrase: secrets.passphrase || null,
        cleared: (["password", "passphrase"] as SecretField[]).filter((f) => clearSecrets[f]),
      });
      setTest((t) => (t?.id === id ? { id, fp, state: "ok", message: r.message, elapsedMs: r.elapsedMs } : t));
    } catch (err) {
      setTest((t) => (t?.id === id ? { id, fp, state: "fail", message: errorMessage(err) } : t));
    } finally {
      if (liveTest.current === id) liveTest.current = null;
    }
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    const input = buildInput(true);
    if (typeof input === "string") return setError(input);
    const changes: SecretChanges = {};
    for (const f of ["password", "private_key", "passphrase"] as SecretField[]) {
      if (secrets[f]) changes[f] = secrets[f];
      else if (clearSecrets[f]) changes[f] = null;
    }
    setBusy(true);
    try {
      const saved = await saveConnection(editing?.id ?? null, input, changes);
      target.onSaved?.(saved);
      onClose();
    } catch (err) {
      setError(String((err as { message?: string })?.message ?? err));
    } finally {
      setBusy(false);
    }
  };

  const secretField = (field: SecretField, label: string) => (
    <Field label={label} hint={saved(field) && !clearSecrets[field] ? "已加密保存；留空则保持不变" : undefined}>
      <TextInput
        type="password"
        autoComplete="off"
        value={secrets[field] ?? ""}
        disabled={clearSecrets[field]}
        placeholder={saved(field) ? "••••••••" : ""}
        onChange={(e) => setSecrets((s) => ({ ...s, [field]: e.target.value }))}
      />
      {saved(field) && (
        <Checkbox
          label={`清除已保存的${label}`}
          checked={!!clearSecrets[field]}
          onChange={(v) => setClearSecrets((c) => ({ ...c, [field]: v }))}
        />
      )}
    </Field>
  );

  const hostPort = (
    <Field label="主机">
      <span className="grid grid-cols-[1fr_88px] gap-2">
        <TextInput value={host} onChange={(e) => setHost(e.target.value)} placeholder="IP 或域名" autoFocus={!!editing} />
        <TextInput
          value={port}
          inputMode="numeric"
          onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))}
          placeholder={meta.defaultPort?.toString() ?? "端口"}
        />
      </span>
    </Field>
  );

  const usernameField = (label = "用户名", placeholder = "") => (
    <Field label={label}>
      <TextInput value={username} onChange={(e) => setUsername(e.target.value)} placeholder={placeholder} />
    </Field>
  );

  const tunnelField = (
    <Field
      label={kind === "ssh" ? "跳板机" : "SSH 隧道"}
      hint={kind === "ssh" ? "先登录跳板机，再从跳板机连到本机（可多级）" : "经由所选 SSH 连接转发到目标地址"}
    >
      <Select
        value={tunnelId}
        onChange={setTunnelId}
        options={[
          { value: "", label: "不使用（直连）" },
          ...sshConns.map((c) => ({ value: c.id, label: `${c.name}（${c.username}@${c.host}）` })),
        ]}
      />
    </Field>
  );

  const tlsField = (
    <Field label="SSL / TLS">
      <Select
        value={opt("tls", "prefer")}
        onChange={(v) => setOpt("tls", v)}
        options={[
          { value: "disable", label: "不使用" },
          { value: "prefer", label: "优先使用（服务端支持时）" },
          { value: "require", label: "必须使用" },
          { value: "verify", label: "必须使用并校验证书" },
        ]}
      />
    </Field>
  );

  const driverField =
    meta.drivers.length > 1 ? (
      <Field label="驱动" hint={driverMode === "jdbc" ? "老版本服务端无法用内置驱动连接时使用；首次使用会下载运行环境" : undefined}>
        <Select
          value={driverMode}
          onChange={setDriverMode}
          options={meta.drivers.map((d) => ({ value: d, label: DRIVER_LABEL[d] }))}
        />
      </Field>
    ) : null;

  const layoutFields = () => {
    switch (meta.layout) {
      case "ssh": {
        const auth = opt<string>("auth", "password");
        return (
          <>
            {hostPort}
            {usernameField()}
            <Field label="认证方式">
              <Select value={auth} onChange={(v) => setOpt("auth", v)} options={SSH_AUTH} />
            </Field>
            {auth === "password" && secretField("password", "密码")}
            {auth === "key" && (
              <>
                <Field
                  label="私钥文件"
                  hint={`支持 OpenSSH、PEM、PuTTY .ppk 格式${isMac ? "；选择框中按 ⌘⇧. 可显示隐藏文件" : ""}`}
                >
                  <FileInput
                    title="选择私钥文件"
                    value={opt("privateKeyPath", "")}
                    onChange={(v) => setOpt("privateKeyPath", v)}
                    placeholder="~/.ssh/id_ed25519"
                    defaultDir="~/.ssh"
                  />
                </Field>
                {secretField("passphrase", "私钥口令")}
              </>
            )}
            {tunnelField}
            <Field label="终端编码">
              <Select
                value={opt("encoding", "UTF-8")}
                onChange={(v) => setOpt("encoding", v)}
                options={ENCODINGS.map((e) => ({ value: e, label: e }))}
              />
            </Field>
            <Field label="断线处理">
              <Checkbox
                label="网络断开后自动重连（登录失败或主动退出不会重连）"
                checked={opt("autoReconnect", false)}
                onChange={(v) => setOpt("autoReconnect", v)}
              />
            </Field>
            <Field label="心跳间隔" hint="定期发送心跳，防止防火墙断开空闲连接；连续 3 次无响应判定断线">
              <Select
                value={String(opt("keepaliveSecs", 30))}
                onChange={(v) => setOpt("keepaliveSecs", Number(v))}
                options={[
                  { value: "15", label: "15 秒" },
                  { value: "30", label: "30 秒（推荐）" },
                  { value: "60", label: "60 秒" },
                  { value: "0", label: "关闭" },
                ]}
              />
            </Field>
            {/* 不用 Field（label 元素）：里面有多个输入框和按钮 */}
            <div className="mb-2.5 grid grid-cols-[96px_1fr] items-start gap-2">
              <span className="pt-1.5 text-right text-[12px] text-muted">端口转发</span>
              <div className="flex flex-col gap-1">
                <ForwardsEditor
                  value={opt<ForwardSpec[]>("forwards", [])}
                  onChange={(v) => setOpt("forwards", v)}
                />
                <span className="text-[11px] text-muted">打开终端时自动建立，关闭终端时停止。本地端口留空则自动分配。</span>
              </div>
            </div>
            <div className="mb-2.5 grid grid-cols-[96px_1fr] items-start gap-2">
              <span className="pt-1.5 text-right text-[12px] text-muted">远程转发</span>
              <div className="flex flex-col gap-1">
                <RemoteForwardsEditor
                  value={opt<RemoteForwardSpec[]>("remoteForwards", [])}
                  onChange={(v) => setOpt("remoteForwards", v)}
                />
                <span className="text-[11px] text-muted">在服务器上开一个端口，连到它的连接会转到本机。服务器上的端口留空则由服务器分配。</span>
              </div>
            </div>
            <div className="mb-2.5 grid grid-cols-[96px_1fr] items-start gap-2">
              <span className="pt-1.5 text-right text-[12px] text-muted">动态转发</span>
              <div>
                <SocksEditor value={opt<SocksSpec | null>("socks", null) || null} onChange={(v) => setOpt("socks", v)} />
              </div>
            </div>
          </>
        );
      }
      case "redis": {
        const mode = opt<string>("mode", "standalone");
        return (
          <>
            <Field label="模式">
              <Select
                value={mode}
                onChange={(v) => setOpt("mode", v)}
                options={[
                  { value: "standalone", label: "单机" },
                  { value: "sentinel", label: "哨兵 Sentinel" },
                  { value: "cluster", label: "集群 Cluster" },
                ]}
              />
            </Field>
            <Field
              label={mode === "sentinel" ? "哨兵地址" : mode === "cluster" ? "任一节点" : "主机"}
              hint={
                mode === "sentinel"
                  ? "填任意一个哨兵的地址（端口通常是 26379）；Qimen 向它问出当前主节点再连过去，主节点切换后自动跟随"
                  : mode === "cluster"
                    ? "填集群里任意一个节点即可，其余节点自动发现"
                    : undefined
              }
            >
              <span className="grid grid-cols-[1fr_88px] gap-2">
                <TextInput value={host} onChange={(e) => setHost(e.target.value)} placeholder="IP 或域名" autoFocus={!!editing} />
                <TextInput value={port} inputMode="numeric" onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))} placeholder={mode === "sentinel" ? "26379" : "6379"} />
              </span>
            </Field>
            {mode === "sentinel" && (
              <Field label="主节点名称" hint="哨兵配置里 sentinel monitor 后面的名字">
                <TextInput value={opt("sentinelMaster", "")} onChange={(e) => setOpt("sentinelMaster", e.target.value)} placeholder="mymaster" />
              </Field>
            )}
            {usernameField("用户名", "Redis 6+ ACL，可留空")}
            {secretField("password", "密码")}
            {mode !== "cluster" && (
              <Field label="默认数据库">
                <TextInput
                  value={String(opt("db", 0))}
                  inputMode="numeric"
                  onChange={(e) => setOpt("db", Number(e.target.value.replace(/\D/g, "") || 0))}
                />
              </Field>
            )}
            <Field label="SSL / TLS">
              <Checkbox label="使用 TLS 连接" checked={opt("tls", false)} onChange={(v) => setOpt("tls", v)} />
            </Field>
            {opt("tls", false) && (
              <>
                <Field
                  label="证书校验"
                  hint={
                    opt<string>("tlsVerify", "full") === "none"
                      ? "只加密，不确认对方是谁：防不了中间人，只建议在内网临时使用"
                      : tunnelId && opt<string>("tlsVerify", "full") === "full"
                        ? "经 SSH 隧道时实际连的是本机转发端口，主机名对不上，所以只校验证书链"
                        : undefined
                  }
                >
                  <Select
                    value={opt<string>("tlsVerify", "full")}
                    onChange={(v) => setOpt("tlsVerify", v)}
                    options={[
                      { value: "full", label: "完整校验（证书 + 主机名）" },
                      { value: "chain", label: "只校验证书，不校验主机名" },
                      { value: "none", label: "不校验（不安全）" },
                    ]}
                  />
                </Field>
                {opt<string>("tlsVerify", "full") !== "none" && (
                  <Field label="CA 证书" hint="自签证书或内部 CA 时填（PEM 文件）；留空则用系统信任的根证书">
                    <FileInput title="选择 CA 证书" value={opt("tlsCaPath", "")} onChange={(v) => setOpt("tlsCaPath", v)} placeholder="/path/to/ca.crt" />
                  </Field>
                )}
                <Field label="客户端证书" hint="服务器要求双向认证时填，证书和私钥要一起填（PEM 文件，私钥不能带口令）">
                  <span className="flex flex-col gap-1">
                    <FileInput title="选择客户端证书" value={opt("tlsCertPath", "")} onChange={(v) => setOpt("tlsCertPath", v)} placeholder="客户端证书 client.crt（可留空）" />
                    <FileInput title="选择客户端私钥" value={opt("tlsKeyPath", "")} onChange={(v) => setOpt("tlsKeyPath", v)} placeholder="客户端私钥 client.key（可留空）" />
                  </span>
                </Field>
              </>
            )}
            {tunnelField}
          </>
        );
      }
      case "sql":
        return (
          <>
            {kind === "sql_server" ? (
              <Field label="主机" hint="命名实例写成 主机\\实例名（端口留空，经 SQL Browser 自动发现）；Windows 认证把用户名写成 域\\用户（仅 Windows 版可用）">
                <span className="grid grid-cols-[1fr_88px] gap-2">
                  <TextInput value={host} onChange={(e) => setHost(e.target.value)} placeholder="IP、域名 或 主机\\实例名" autoFocus={!!editing} />
                  <TextInput
                    value={port}
                    inputMode="numeric"
                    onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))}
                    placeholder={meta.defaultPort?.toString() ?? "端口"}
                  />
                </span>
              </Field>
            ) : (
              hostPort
            )}
            {usernameField("用户名", kind === "sql_server" ? "sa" : "")}
            {secretField("password", "密码")}
            {kind === "oracle" ? (
              <Field label="服务名 / SID">
                <span className="grid grid-cols-[96px_1fr] gap-2">
                  <Select
                    value={opt("oracleConnectBy", "service")}
                    onChange={(v) => setOpt("oracleConnectBy", v)}
                    options={[
                      { value: "service", label: "服务名" },
                      { value: "sid", label: "SID" },
                    ]}
                  />
                  <TextInput value={opt("database", "")} onChange={(e) => setOpt("database", e.target.value)} placeholder="ORCLPDB1" />
                </span>
              </Field>
            ) : (
              <Field label="数据库">
                <TextInput value={opt("database", "")} onChange={(e) => setOpt("database", e.target.value)} placeholder="可留空" />
              </Field>
            )}
            {driverField}
            {driverMode === "jdbc" && (
              <Field label="JDBC URL" hint="留空则根据主机、端口、数据库自动生成">
                <TextInput value={opt("jdbcUrl", "")} onChange={(e) => setOpt("jdbcUrl", e.target.value)} />
              </Field>
            )}
            {tlsField}
            <Field label="安全" hint="只读模式下只允许 SELECT / SHOW / EXPLAIN 等查询语句">
              <Checkbox label="只读模式（禁止写操作）" checked={opt("readOnly", false)} onChange={(v) => setOpt("readOnly", v)} />
            </Field>
            {tunnelField}
          </>
        );
      case "sqlite":
        return (
          <Field label="数据库文件">
            <FileInput
              title="选择 SQLite 数据库文件"
              value={opt("filePath", "")}
              onChange={(v) => setOpt("filePath", v)}
              placeholder="/path/to/data.db"
              filters={[
                { name: "SQLite 数据库", extensions: ["db", "sqlite", "sqlite3", "db3"] },
                { name: "所有文件", extensions: ["*"] },
              ]}
            />
          </Field>
        );
      case "mongo":
        return (
          <>
            {hostPort}
            {usernameField("用户名", "可留空")}
            {secretField("password", "密码")}
            <Field label="数据库">
              <TextInput value={opt("database", "")} onChange={(e) => setOpt("database", e.target.value)} placeholder="可留空" />
            </Field>
            <Field label="认证库">
              <TextInput value={opt("authSource", "")} onChange={(e) => setOpt("authSource", e.target.value)} placeholder="admin" />
            </Field>
            <Field label="SSL / TLS">
              <Checkbox label="使用 TLS 连接" checked={opt("tls", false)} onChange={(v) => setOpt("tls", v)} />
            </Field>
            {tunnelField}
          </>
        );
      case "jdbc":
        return (
          <>
            <Field label="驱动 JAR">
              <FileInput
                title="选择 JDBC 驱动"
                value={opt("driverJar", "")}
                onChange={(v) => setOpt("driverJar", v)}
                placeholder="/path/to/driver.jar"
                filters={[{ name: "JDBC 驱动", extensions: ["jar"] }]}
              />
            </Field>
            <Field label="驱动类名">
              <TextInput value={opt("driverClass", "")} onChange={(e) => setOpt("driverClass", e.target.value)} placeholder="com.example.Driver" />
            </Field>
            <Field label="JDBC URL" hint="密码请填在下方密码框，不要写进 URL">
              <TextInput value={opt("jdbcUrl", "")} onChange={(e) => setOpt("jdbcUrl", e.target.value)} placeholder="jdbc:..." />
            </Field>
            {usernameField()}
            {secretField("password", "密码")}
            {tunnelField}
          </>
        );
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title={editing ? `编辑连接 · ${editing.name}` : "新建连接"}
      width={520}
      footer={
        <>
          <Button onClick={runTest} disabled={shownTest?.state === "running" || busy}>
            {shownTest?.state === "running" ? <Loader2 size={13} className="animate-spin" /> : <PlugZap size={13} />} 测试连接
          </Button>
          {error && <span className="mr-auto self-center text-[12px] text-danger">{error}</span>}
          {!error && <span className="mr-auto" />}
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" type="submit" form="conn-form" disabled={busy}>
            保存
          </Button>
        </>
      }
    >
      <form id="conn-form" onSubmit={submit} autoComplete="off">
        <Field label="类型">
          <span className="flex items-center gap-2">
            <KindIcon kind={kind} size={20} />
            <span className="flex-1">
              <Select
                value={kind}
                onChange={changeKind}
                disabled={!!editing}
                options={KIND_ORDER.map((k) => ({ value: k, label: `${KINDS[k].category} · ${KINDS[k].label}` }))}
              />
            </span>
          </span>
        </Field>
        <Field label="名称">
          <TextInput autoFocus={!editing} value={name} onChange={(e) => setName(e.target.value)} placeholder="例如：生产-订单库" />
        </Field>
        <Field label="分组">
          <Select value={groupId} onChange={setGroupId} options={groupOptions(groups)} />
        </Field>
        <Field label="安全" hint="勾选后连接标红；FLUSHDB、DROP、无 WHERE 的 UPDATE / DELETE 等危险操作要二次确认">
          <Checkbox label="生产环境（危险操作需二次确认）" checked={env === "prod"} onChange={(v) => setEnv(v ? "prod" : "local")} />
        </Field>
        <div className="my-3 border-t border-line" />
        {layoutFields()}
      </form>
      {shownTest && (
        <div
          ref={testBox}
          role="status"
          data-test-result={shownTest.state}
          className={`mt-1 flex items-start gap-1.5 rounded px-2 py-1.5 text-[12px] leading-relaxed ${
            shownTest.state === "ok" ? "bg-green-500/10 text-green-700" : shownTest.state === "fail" ? "bg-red-500/10 text-danger" : "bg-panel text-muted"
          }`}
        >
          {shownTest.state === "running" ? (
            <Loader2 size={14} className="mt-0.5 shrink-0 animate-spin" />
          ) : shownTest.state === "ok" ? (
            <CircleCheck size={14} className="mt-0.5 shrink-0" />
          ) : (
            <CircleAlert size={14} className="mt-0.5 shrink-0" />
          )}
          <span className="selectable min-w-0 break-words whitespace-pre-wrap">
            {shownTest.state === "running" ? "正在连接…" : shownTest.state === "fail" ? `连接失败：${shownTest.message}` : `${shownTest.message}（${shownTest.elapsedMs} ms）`}
          </span>
        </div>
      )}
      {/* 测试过程中的提问（主机指纹、密码、OTP）显示在这个对话框上面 */}
      <PromptHost sessionPrefix={`conn-test-${dialogId}-`} visible />
    </Modal>
  );
}
