// 浏览器内模拟 Tauri 后端（与 src-tauri/src/commands.rs、ssh/manager.rs 行为对齐），供 Playwright 在 WebKit 中测试前端。
(() => {
  const now = Math.floor(Date.now() / 1000);
  const entry = (name, kind, size = 0, extra = {}) => ({
    name,
    kind,
    size,
    mtime: now - 3600,
    mode: kind === "dir" ? 0o755 : 0o644,
    owner: "root",
    group: "root",
    linkTarget: null,
    linkIsDir: false,
    ...extra,
  });
  const db = {
    groups: [],
    connections: [],
    secrets: {},
    sshWrites: [],
    answers: [],
    closed: [],
    transfers: [],
    cancelledTransfers: new Set(),
    importScans: [],
    prompts: [],
    opens: [],
    fs: {
      "/": [entry("home", "dir"), entry("etc", "dir"), entry("var", "dir")],
      "/home": [entry("mm5dps2", "dir")],
      "/home/u": [
        entry("app", "dir"),
        entry(".bashrc", "file", 3771),
        entry("报表.xlsx", "file", 1048576),
        entry("notes.txt", "file", 42),
        entry("link-logs", "symlink", 0, { linkTarget: "/var/log", linkIsDir: true }),
      ],
      "/home/u/app": [entry("server.py", "file", 2048)],
      "/etc": [entry("hosts", "file", 220)],
      "/var": [entry("log", "dir")],
      "/var/log": [entry("syslog", "file", 999999)],
    },
  };
  // 测试里往某个目录放一批文件：db.addFiles("/var/log", ["a.log", "b.log"], { mtime: 100 })
  db.addFiles = (dir, names, extra = {}) => {
    db.fs[dir] ??= [];
    for (const name of names) db.fs[dir].push({ ...entry(name, "file", 10), ...extra });
  };
  let n = 0;
  const id = () => `id-${++n}`;
  // ---- 部署编排：一个演示用的包（参数类型、角色、命令都覆盖到）和一个清单写坏的包 ----
  const dp = (key, label, type, extra = {}) => ({ key, label, type, default: null, required: false, pattern: null, min: null, max: null, options: [], group: null, hint: null, generate: null, layouts: [], optionsFrom: null, ...extra });
  const ds = (sid, label, on, extra = {}) => ({ id: sid, label, on, mode: "parallel", precheck: null, ...extra });
  const deployPacks = [
    {
      id: "clickhouse",
      builtin: true,
      error: null,
      pack: {
        meta: { id: "clickhouse", name: "ClickHouse 高可用集群", version: "0.1.0", description: "ClickHouse Server + Keeper + HAProxy，Docker Compose 部署。", verified: [] },
        params: [
          dp("CLUSTER_NAME", "集群名", "string", { default: "ck_cluster", required: true, group: "基础", pattern: "[a-z][a-z0-9_]{0,31}", hint: "小写字母开头，可含数字和下划线" }),
          dp("BASE_DIR", "部署目录", "string", { default: "/opt/chcluster", required: true, group: "基础" }),
          dp("LOG_LEVEL", "日志级别", "enum", { default: "information", options: ["information", "debug"], group: "基础" }),
          dp("METRICS", "监控指标", "bool", { default: "true", group: "基础", hint: "开启 Prometheus 指标端口" }),
          dp("LOCAL_SUBNET", "内部网段", "string", { default: "172.30.71", required: true, group: "基础", layouts: ["local"], hint: "单机集群里几个节点互相通信用的内部网段" }),
          dp("IMAGE_TAR", "离线镜像包", "file", { group: "基础", hint: "服务器不能上网时用：docker save 导出的镜像包" }),
          dp("APP_USER", "业务账号", "string", { default: "app", group: "账号" }),
          dp("DEFAULT_PASSWORD", "管理员密码", "password", { group: "账号", generate: "password:24" }),
          dp("APP_PASSWORD", "业务账号密码", "password", { group: "账号", generate: "password:24" }),
          dp("CH_HTTP_PORT", "HTTP 端口", "int", { default: "8123", group: "端口", min: 1, max: 65535 }),
          dp("VIP", "VIP 地址", "string", { default: "", group: "VIP", hint: "留空 = 不用 VIP" }),
          // 命令自己用的设置（清单里命令的 uses）：点命令时填，「编辑部署」里不出现
          dp("SWAP_SIZE", "swap 大小", "string", { default: "", group: "系统", hint: "如 4G" }),
          dp("TOOLS", "常用工具", "string", { default: "nano htop", group: "系统" }),
          // 多选：值是勾中的几个、用空格隔开；名字是空的那个是旧写法（已经勾着的才摆出来）
          dp("TOOL_GROUPS", "工具组", "multi", { default: "", group: "系统", options: ["basic", "dev", "ops", "legacy"], optionLabels: ["基础（curl wget）", "编译开发（git gcc）", "运维（tmux jq）", ""] }),
        ],
        roles: [
          { id: "ch", label: "数据节点", min: 1, max: null, odd: false, fields: [{ key: "shard", label: "分片号", type: "int", required: true, unique: false }, { key: "replica", label: "副本号", type: "int", required: true, unique: false }] },
          { id: "keeper", label: "协调节点", min: 1, max: null, odd: true, fields: [{ key: "keeper-id", label: "Keeper 编号", type: "int", required: true, unique: true }] },
          { id: "proxy", label: "入口节点", min: 0, max: null, odd: false, fields: [] },
        ],
        steps: [
          ds("check", "检查每台节点", []),
          ds("render", "在本机生成配置", []),
          ds("up-keeper", "启动 Keeper", ["keeper"]),
          ds("up-ch", "启动 ClickHouse", ["ch"]),
          ds("up-proxy", "启动 HAProxy", ["proxy"]),
          ds("status", "状态", []),
          ds("restart-keeper", "滚动重启 Keeper", ["keeper"], { mode: "rolling", precheck: "keeper-quorum" }),
          ds("restart-ch", "滚动重启 ClickHouse", ["ch"], { mode: "rolling", precheck: "ch-ready" }),
          ds("set-image-ch", "换 ClickHouse 镜像", ["ch"]),
          ds("smoke", "冒烟测试", ["ch"]),
        ],
        commands: [
          { id: "install", label: "安装", steps: ["check", "render", "up-keeper", "up-ch", "up-proxy"], hint: "校验 → 生成配置 → 按 Keeper → ClickHouse → HAProxy 启动", danger: false, confirm: null, params: [] },
          { id: "status", label: "状态", steps: ["status"], hint: "每台节点的容器和复制状态", danger: false, confirm: null, params: [] },
          // 只在某几种部署方式下有的命令（真实的包里：MySQL 的「切换主节点」单节点没有）
          { id: "rebalance", label: "副本再均衡", steps: ["status"], hint: "只有多台服务器时才有意义", danger: false, confirm: null, layouts: ["local", "cluster"], params: [] },
          // 修改账号密码：服务里改成了，新密码才存进部署（主机名里带 pwfail 的服务器上改不成）
          {
            id: "passwd", label: "修改账号密码", steps: ["status"], hint: "到服务里把密码改掉，改成了才更新这里保存的", danger: true, confirm: "会到 ClickHouse 里把这个账号的密码改掉，正在用旧密码的业务系统要跟着改。确认继续？",
            saves: { param: "NEW_PASSWORD", by: "ACCOUNT", to: { admin: "DEFAULT_PASSWORD", app: "APP_PASSWORD" }, after: null },
            params: [dp("ACCOUNT", "哪个账号", "enum", { default: "app", options: ["admin", "app"], optionLabels: ["管理员（default）", "连接账号 ${APP_USER}（业务系统用）"] }), dp("NEW_PASSWORD", "新密码", "password", { hint: "留空 = 自动生成" })],
          },
          { id: "restart", label: "滚动重启", steps: ["restart-keeper", "restart-ch"], hint: null, danger: true, confirm: "会逐台重启 Keeper 和 ClickHouse，每台恢复后才动下一台。确认继续？", params: [] },
          { id: "smoke", label: "冒烟测试", steps: ["smoke"], hint: "建表、写 10 万行、核对各副本一致", danger: false, confirm: null, params: [dp("SMOKE_KEEP", "保留测试库", "bool", { default: "false", hint: "测试完不清理" })] },
          { id: "upgrade-ch", label: "滚动升级 ClickHouse", steps: ["set-image-ch", "restart-ch"], hint: "输入新镜像", danger: true, confirm: "会按新镜像逐台重建 ClickHouse 容器。", params: [dp("IMAGE", "新镜像", "string", { required: true, pattern: "[A-Za-z0-9._/:@-]+" })] },
          // 参数的可选值要到服务器上去问的命令（真实的包里是「挂载数据盘」）
          { id: "mount", label: "挂载数据盘", group: "数据盘", steps: ["status"], hint: null, danger: false, confirm: null, params: [dp("DISK_DEVICE", "设备", "string", { required: true, optionsFrom: "status", hint: "列出来的是这台服务器上现在能挂的盘" }), dp("DISK_MOUNT_POINT", "挂载点", "string", { default: "/data", required: true })] },
          // 和上一条是「反过来做」的一对（真实的包里：挂载 ⇄ 卸载）
          { id: "umount", label: "卸载数据盘", group: "数据盘", after: "mount", pair: "reverse", steps: ["status"], hint: null, danger: false, confirm: null, params: [] },
          // 用到全局设置的命令：点的时候摆出来填，执行时存回部署；needs 里的至少要填一项
          { id: "swap", label: "配置 swap", group: "系统", steps: ["status"], hint: null, danger: false, confirm: null, uses: ["SWAP_SIZE"], needs: ["SWAP_SIZE"], params: [] },
          { id: "tools", label: "配工具", group: "系统", steps: ["status"], hint: null, danger: false, confirm: null, uses: ["TOOL_GROUPS", "TOOLS"], needs: ["TOOL_GROUPS", "TOOLS"], params: [] },
          // 只是提醒去做一件 Qimen 之外的事（没有「下一条命令」）
          { id: "root-on", label: "开启 root 登录", group: "分两步的", steps: ["status"], hint: null, danger: false, confirm: null, followUp: { command: null, text: "到连接设置里把登录用户名改成 root。", within: null, expired: null, connection: true }, params: [] },
          // 输出里有约定的那句话才提醒（mock 的步骤输出是「[步骤] 在 <地址> 上执行」，里面没有「地址变了」）
          { id: "maybe-yes", label: "有时要下一步", group: "分两步的", steps: ["status"], hint: null, danger: false, confirm: null, followUp: { command: null, text: "这次要下一步。", within: null, expired: null, ifOutput: "] 在 10.0.0.1 上执行" }, params: [] },
          { id: "maybe-no", label: "这次不用", group: "分两步的", steps: ["status"], hint: null, danger: false, confirm: null, followUp: { command: null, text: "不该出现。", within: null, expired: null, ifOutput: "地址变了" }, params: [] },
          // 分两步的事：做完第一步留一条提醒，直到第二步做成（真实的包里是「SSH 加新端口」和「换成新的固定 IP」）
          { id: "port-add", label: "加新端口", group: "分两步的", steps: ["status"], hint: null, danger: false, confirm: null, followUp: { command: "port-drop", text: "新端口已经加上，旧端口还开着。改好连接端口后点「关掉旧端口」。", within: null, expired: null }, params: [] },
          { id: "port-drop", label: "关掉旧端口", group: "分两步的", after: "port-add", steps: ["status"], hint: null, danger: false, confirm: null, params: [] },
          { id: "ip-change", label: "换新地址", group: "分两步的", steps: ["status"], hint: null, danger: false, confirm: null, followUp: { command: "ip-ok", text: "地址已经换了，还没有确认。", within: 3, expired: "超过时限没有确认：服务器已经自己改回去了。" }, params: [] },
          { id: "ip-ok", label: "确认新地址", group: "分两步的", after: "ip-change", steps: ["status"], hint: null, danger: false, confirm: null, params: [] },
        ],
        // 「按顺序做一遍」：只能放不用另外填参数的命令
        plans: [
          { id: "routine", label: "按顺序做一遍", hint: "从上到下一条一条做，失败了不耽误后面的", commands: ["install", "restart", "status"], default: ["install", "status"] },
          // 带设置的：勾上的每一条下面可以直接改它的设置
          { id: "prepare", label: "按顺序准备", hint: null, commands: ["status", "swap", "tools"], default: ["status", "swap", "tools"] },
        ],
        layouts: [
          { id: "single", label: "单节点", hint: "一台服务器：一个 ClickHouse + 一个 Keeper。没有副本；适合开发、测试", params: { VIP: "" }, nodes: [{ roles: ["ch", "keeper"], fields: { shard: "1", replica: "1", "keeper-id": "1" }, address: null, params: {} }] },
          {
            id: "local", label: "单机集群", hint: "一台服务器上起 2 个 ClickHouse 副本 + 3 个 Keeper + 1 个入口。对外只开入口的端口", params: { VIP: "" },
            nodes: [
              { roles: ["ch", "keeper"], fields: { shard: "1", replica: "1", "keeper-id": "1" }, address: "${LOCAL_SUBNET}.11", params: { BASE_DIR: "${BASE_DIR}/n1" } },
              { roles: ["ch", "keeper"], fields: { shard: "1", replica: "2", "keeper-id": "2" }, address: "${LOCAL_SUBNET}.12", params: { BASE_DIR: "${BASE_DIR}/n2" } },
              { roles: ["keeper"], fields: { "keeper-id": "3" }, address: "${LOCAL_SUBNET}.13", params: { BASE_DIR: "${BASE_DIR}/n3" } },
              { roles: ["proxy"], fields: {}, address: "${LOCAL_SUBNET}.14", params: { BASE_DIR: "${BASE_DIR}/n4" } },
            ],
          },
          { id: "cluster", label: "多机集群", hint: "自己挑服务器、指派角色。生产建议 3 台 Keeper、每个分片 2 个副本", params: {}, nodes: [] },
        ],
        // 装好之后怎么连：界面汇总成「连接信息」
        endpoints: [
          { label: "HTTP 接口", kind: "service", scheme: "http", port: "${CH_HTTP_PORT}", path: null, on: ["ch"], layouts: [], user: "${APP_USER}", password: "APP_PASSWORD", vip: null, when: null, unless: null, note: "JDBC / HTTP 客户端用" },
          { label: "HTTP 接口（入口）", kind: "service", scheme: "http", port: "${CH_HTTP_PORT}", path: null, on: ["proxy"], layouts: [], user: "${APP_USER}", password: "APP_PASSWORD", vip: "VIP", when: null, unless: null, note: null },
          { label: "网页查询界面", kind: "console", scheme: "http", port: "${CH_HTTP_PORT}", path: "/play", on: ["ch"], layouts: [], user: "default", password: "DEFAULT_PASSWORD", vip: null, when: null, unless: null, note: null },
          { label: "只有集群才有的", kind: "service", scheme: null, port: "9999", path: null, on: ["ch"], layouts: ["local"], user: null, password: null, vip: null, when: null, unless: null, note: null },
        ],
      },
    },
    { id: "my-kafka", builtin: false, pack: null, error: "参数无效：部署包「my-kafka」的清单有 1 处问题：\n步骤 start：包里没有文件「remote/start.sh」" },
  ];
  // 部署的项目：和真实程序一样是单独一张表（新建、改名、删除、排序）；部署里出现过的项目自动补进来
  const ensureProjects = () => {
    db.deployProjects ??= [];
    for (const d of db.deployments ?? []) {
      const name = d.project || "默认";
      if (!db.deployProjects.some((p) => p.name === name)) {
        const sibs = db.deployProjects.filter((p) => (p.parentId ?? null) === null);
        db.deployProjects.push({ id: `proj-${++n}`, name, parentId: null, sort: sibs.length });
      }
    }
    return db.deployProjects;
  };
  const deployView = (d) => ({ layout: "cluster", project: "默认", ...d, secretKeys: Object.keys(db.deploySecrets?.[d.id] ?? {}).sort() });
  /** 和后端冲突检查同一个意思的简化版：同一台服务器上两套部署的 HTTP 端口相同就算撞 */
  const deployClash = (did) => {
    const me = (db.deployments ?? []).find((x) => x.id === did);
    if (!me) return [];
    const port = (d) => d.params.CH_HTTP_PORT || "8123";
    const out = [];
    for (const other of db.deployments.filter((x) => x.id !== did)) {
      for (const n of me.nodes) {
        if (other.nodes.some((x) => x.connId === n.connId) && port(other) === port(me)) {
          const name = db.connections.find((c) => c.id === n.connId)?.name ?? n.connId;
          out.push(`服务器 ${name} 上：这里的「HTTP 端口」（端口 ${port(me)}），和部署「${other.name}」的「HTTP 端口」（端口 ${port(other)}）撞了`);
        }
      }
    }
    return [...new Set(out)];
  };
  /** 和后端 `Pack::check_nodes` 同一套规则的简化版 */
  const deployProblems = (d) => {
    const pack = deployPacks.find((e) => e.id === d.packId)?.pack;
    if (!pack) return [`未找到：部署包「${d.packId}」（没有安装，或者它的清单有问题）`];
    const out = [];
    const name = (x) => db.connections.find((c) => c.id === x.connId)?.name ?? "（已删除）";
    if (d.nodes.length === 0) out.push("还没有选节点");
    // 单节点 / 单机集群：角色和字段是包里预设的，不用再查
    if (pack.layouts.find((l) => l.id === (d.layout ?? "cluster"))?.nodes.length) return out;
    for (const x of d.nodes) {
      if (!db.connections.some((c) => c.id === x.connId)) out.push("节点清单里有一条连接已经被删除，请编辑部署把它移出去");
      if (x.roles.length === 0) out.push(`${name(x)} 还没有指派角色`);
      for (const r of pack.roles.filter((r) => x.roles.includes(r.id))) for (const f of r.fields) if (f.required && !x.fields[f.key]) out.push(`${name(x)}：担任「${r.label}」必须填「${f.label}」`);
    }
    for (const r of pack.roles) {
      const c = d.nodes.filter((x) => x.roles.includes(r.id)).length;
      if (c < r.min) out.push(`「${r.label}」至少要 ${r.min} 台，现在 ${c} 台`);
      if (r.odd && c > 0 && c % 2 === 0) out.push(`「${r.label}」的台数必须是奇数，现在 ${c} 台`);
    }
    return out;
  };
  // 连接 / 分组 / 凭据存在 localStorage 里：真实的配置库刷新后还在，测试「重启后恢复标签」要能重建同样的连接
  const DB_KEY = "__QIMEN_MOCK_DB__";
  try {
    const saved = JSON.parse(localStorage.getItem(DB_KEY) ?? "null");
    if (saved) {
      db.groups = saved.groups ?? [];
      db.connections = saved.connections ?? [];
      db.secrets = saved.secrets ?? {};
      n = saved.n ?? 0;
    }
  } catch {}
  const persist = () => localStorage.setItem(DB_KEY, JSON.stringify({ groups: db.groups, connections: db.connections, secrets: db.secrets, n }));
  const err = (code, message) => Promise.reject({ code, message });
  // 数据库：新建 / 删除库、表上的操作要执行的语句（真实程序在后端按各库的语法生成，这里只模拟 MySQL）
  const SYSTEM_DBS = ["mysql", "information_schema", "performance_schema", "sys"];
  const createDbSql = (def) => {
    const name = (def.name ?? "").trim();
    const label = def.kind === "schema" ? "模式" : "数据库";
    if (!name) return err("invalid", `参数无效：${label}名称不能为空`);
    if (def.kind === "schema") return [`CREATE SCHEMA "${name}"`];
    return [`CREATE DATABASE \`${name}\`${def.charset ? ` CHARACTER SET ${def.charset}` : ""}${def.collation ? ` COLLATE ${def.collation}` : ""}`];
  };
  const dropDbSql = (name) => (SYSTEM_DBS.includes(name) ? err("invalid", `参数无效：${name} 是系统自带的数据库，不能在这里删除`) : [`DROP DATABASE \`${name}\``]);
  const tableOpSql = (schema, table, op) => {
    const t = db.sql[schema]?.[table];
    if (!t) return err("not_found", `未找到：表 ${schema}.${table} 不存在（可能刚被删掉，刷新一下再试）`);
    const q = (n) => `\`${schema}\`.\`${n}\``;
    if (op.type === "drop") return [`DROP ${t.kind === "view" ? "VIEW" : "TABLE"} ${q(table)}`];
    if (op.type === "truncate") return t.kind === "view" ? err("invalid", "参数无效：视图里没有自己的数据，不能清空") : [`TRUNCATE TABLE ${q(table)}`];
    const to = (op.to ?? "").trim();
    if (!to) return err("invalid", "参数无效：新的名称不能为空");
    return [`RENAME TABLE ${q(table)} TO ${q(to)}`];
  };
  // 表设计的 SQL（只为让界面测试能核对「预览里出现了什么」，不追求和后端逐字一致）
  const colSql = (c) => `\`${c.name}\` ${c.typeName}${c.nullable && !c.primary ? " NULL" : " NOT NULL"}${c.default ? ` DEFAULT ${c.default}` : ""}${c.autoIncrement ? " AUTO_INCREMENT" : ""}${c.comment ? ` COMMENT '${c.comment}'` : ""}`;
  const designSql = (schema, table, ops) => {
    const t = `\`${schema}\`.\`${table}\``;
    return ops.flatMap((o) => {
      switch (o.op) {
        case "dropIndex": return [`DROP INDEX \`${o.name}\` ON ${t}`];
        case "addIndex": return [`CREATE ${o.unique ? "UNIQUE " : ""}INDEX \`${o.name}\` ON ${t} (${o.columns.map((c) => `\`${c}\``).join(", ")})`];
        case "dropColumn": return [`ALTER TABLE ${t} DROP COLUMN \`${o.name}\``];
        case "renameColumn": return [`ALTER TABLE ${t} CHANGE COLUMN \`${o.name}\` \`${o.to}\` …`];
        case "addColumn": return [`ALTER TABLE ${t} ADD COLUMN ${colSql(o.column)}`];
        case "alterColumn": {
          const out = [];
          const parts = [o.typeName, o.nullable === undefined ? null : o.nullable ? "NULL" : "NOT NULL", o.comment === undefined ? null : `COMMENT '${o.comment}'`].filter(Boolean);
          if (parts.length) out.push(`ALTER TABLE ${t} MODIFY COLUMN \`${o.name}\` ${parts.join(" ")}`);
          if (o.default) out.push(`ALTER TABLE ${t} ALTER COLUMN \`${o.name}\` ${o.default.kind === "drop" ? "DROP DEFAULT" : `SET DEFAULT ${o.default.value}`}`);
          return out;
        }
        default: return [];
      }
    });
  };
  const createSql = (schema, def) => {
    const pk = def.columns.filter((c) => c.primary).map((c) => `\`${c.name}\``);
    const lines = [...def.columns.map((c) => `  ${colSql(c)}`), ...(pk.length ? [`  PRIMARY KEY (${pk.join(", ")})`] : [])];
    return [`CREATE TABLE \`${schema}\`.\`${def.name}\` (\n${lines.join(",\n")}\n)${def.comment ? ` COMMENT='${def.comment}'` : ""}`, ...def.indexes.map((i) => `CREATE ${i.unique ? "UNIQUE " : ""}INDEX \`${i.name}\` ON \`${schema}\`.\`${def.name}\` (${i.columns.map((c) => `\`${c}\``).join(", ")})`)];
  };
  // 行内编辑的 SQL（MySQL 写法，与后端 db/edit.rs 的规则一致：数字列里的纯数字不加引号）
  const editSql = (db, schema, table, edits) => {
    const t = db.sql[schema][table];
    const q = (n) => "`" + n + "`";
    const lit = (v) => {
      const col = t.columns.find((c) => c.name === v.column);
      if (v.value === null || v.value === undefined) return "NULL";
      if (typeof v.value === "number") return String(v.value);
      if (col?.numeric && /^-?\d+(\.\d+)?$/.test(String(v.value).trim())) return String(v.value).trim();
      return "'" + String(v.value).replace(/\\/g, "\\\\").replace(/'/g, "\\'") + "'";
    };
    const target = `${q(schema)}.${q(table)}`;
    const where = (key) => key.map((k) => `${q(k.column)} = ${lit(k)}`).join(" AND ");
    return edits.map((e) =>
      e.op === "delete"
        ? `DELETE FROM ${target} WHERE ${where(e.key)}`
        : e.op === "update"
          ? `UPDATE ${target} SET ${e.set.map((v) => `${q(v.column)} = ${lit(v)}`).join(", ")} WHERE ${where(e.key)}`
          : e.values.length
            ? `INSERT INTO ${target} (${e.values.map((v) => q(v.column)).join(", ")}) VALUES (${e.values.map(lit).join(", ")})`
            : `INSERT INTO ${target} () VALUES ()`,
    );
  };
  const withSecrets = (c) => ({ ...c, savedSecrets: Object.keys(db.secrets[c.id] || {}) });

  // ---- 回调 / 事件 / Channel ----
  const callbacks = new Map();
  let cbSeq = 1;
  const listeners = new Map(); // event -> Set<callbackId>
  const emit = (event, payload) => {
    for (const cb of listeners.get(event) ?? []) callbacks.get(cb)?.({ event, id: 0, payload });
  };
  /** 向前端 Channel 推送一条消息（按 Tauri 的 { index, message } 协议） */
  const channelIndex = new Map();
  const pushChannel = (channelRef, message) => {
    const cid = Number(String(channelRef).replace("__CHANNEL__:", ""));
    const index = channelIndex.get(cid) ?? 0;
    channelIndex.set(cid, index + 1);
    callbacks.get(cid)?.({ index, message });
  };
  const bytes = (s) => new TextEncoder().encode(s).buffer;

  // Redis 的 glob → 正则：* 任意一串，? 任意一个，反斜杠 + 字符 = 这个字符本身（[ ] 这里按普通字符算）
  const redisGlob = (pattern) => {
    let re = "";
    for (let i = 0; i < pattern.length; i++) {
      const ch = pattern[i];
      if (ch === "\\" && i + 1 < pattern.length) re += pattern[++i].replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      else if (ch === "*") re += ".*";
      else if (ch === "?") re += ".";
      else re += ch.replace(/[.+^${}()|[\]\\]/g, "\\$&");
    }
    return new RegExp("^" + re + "$", "s");
  };
  // 键的编号 → 匹配模式时看的文字：名字不是文本的键（标记 + 十六进制）按字节还原成一串字符，和真的服务器一样按内容匹配
  const redisKeyText = (id) => (id.startsWith("\u0001hex:") ? (id.slice(5).match(/../g) ?? []).map((h) => String.fromCharCode(parseInt(h, 16))).join("") : id);

  // 存着的一个名字（Hash 的字段、Set / ZSet 的成员）→ 界面送回来的编号：不是文本的是标记 + 十六进制
  const redisName = (x) => (x && typeof x === "object" && typeof x.$binaryHex === "string" ? "\u0001hex:" + x.$binaryHex : x);

  // Redis 现在读写的节点：单机就是它自己，哨兵是当前的主节点，集群是全部主节点
  const redisNodes = (c) => {
    const mode = c?.options?.mode ?? "standalone";
    return mode === "cluster" ? ["10.0.0.1:7000", "10.0.0.2:7001", "10.0.0.3:7002"] : mode === "sentinel" ? [db.redisMaster ?? "10.0.0.9:6379"] : [`${c?.host}:${c?.port}`];
  };

  // 把一条消息送给所有订阅了它的订阅（频道名相同，或模式匹配）；返回送达的订阅者个数
  const globToRe = (g) => new RegExp("^" + g.replace(/[.+^${}()|\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".") + "$");
  const deliver = (channel, payload) => {
    let n = 0;
    for (const [subId, sub] of Object.entries(db.redisSubs ?? {})) {
      const messages = [];
      if (sub.channels.includes(channel)) messages.push({ channel, pattern: null, payload, timeMs: Date.now() });
      for (const p of sub.patterns) if (globToRe(p).test(channel)) messages.push({ channel, pattern: p, payload, timeMs: Date.now() });
      if (messages.length) {
        n += messages.length;
        emit("redis://pubsub", { subId, messages, dropped: 0, closed: null });
      }
    }
    return n;
  };
  // 测试用：模拟别的客户端发布、消息过快被丢弃、订阅连接断开
  window.__QIMEN_PUBSUB__ = {
    publish: deliver,
    drop: (count) => Object.keys(db.redisSubs ?? {}).forEach((subId) => emit("redis://pubsub", { subId, messages: [], dropped: count, closed: null })),
    close: (reason) => {
      for (const subId of Object.keys(db.redisSubs ?? {})) emit("redis://pubsub", { subId, messages: [], dropped: 0, closed: reason });
      db.redisSubs = {};
    },
  };

  /** 每个 SSH 会话：{ output, promptIds } */
  const sessions = new Map();
  // 打开过的、打开之后又被关掉的会话。和真的后端一样：「关闭」一个还没打开的会话什么都不做，
  // 之后它照样会被打开、照样去登录（原来这里把「先关后开」也当成取消，界面多登录一次的毛病就测不出来）
  const opened = new Set();
  const aborted = new Set();
  const pendingPrompts = new Map(); // promptId -> resolve
  let promptSeq = 0;
  const ask = (sessionId, prompt) =>
    new Promise((resolve) => {
      // 已经被关掉的会话不会再来问（真的后端里它的任务已经中止了）
      if (aborted.has(sessionId)) return;
      const pid = `p-${++promptSeq}`;
      pendingPrompts.set(pid, resolve);
      db.prompts.push({ id: pid, sessionId, type: prompt.type, listeners: (listeners.get("ssh://prompt") ?? new Set()).size });
      emit("ssh://prompt", { id: pid, sessionId, prompt });
    });

  /** 模拟连接流程：首次连接确认指纹；host 含 "pw" 时询问密码；host 含 "fail" 时连接失败 */
  const knownHosts = new Set();
  async function runSession(sessionId, target, output) {
    const host = target.type === "adhoc" ? target.host : db.connections.find((c) => c.id === target.connId)?.host;
    const ev = (e) => emit(`ssh://session/${sessionId}`, e);
    await new Promise((r) => setTimeout(r, 30));
    ev({ type: "progress", message: `正在连接 ${host}:22 …` });
    if (host.includes("fail")) {
      ev({ type: "closed", reason: "failed", message: "连接被拒绝（端口未开放或被防火墙拦截）" });
      return;
    }
    // 主机名里带 hang 的：一直连不上也不报错（对方不回应），用来测「连接中可以取消」
    if (host.includes("hang")) await new Promise(() => {});
    if (!knownHosts.has(host)) {
      const a = await ask(sessionId, {
        type: "hostKey",
        host,
        port: 22,
        algorithm: "ssh-ed25519",
        fingerprint: "SHA256:mockmockmockmockmockmockmockmockmockmockmo",
        status: "unknown",
        oldFingerprint: null,
      });
      db.answers.push(a);
      if (a.type !== "accept") {
        ev({ type: "closed", reason: "failed", message: "已拒绝服务器的主机指纹，连接已中止" });
        return;
      }
      if (a.save) knownHosts.add(host);
    }
    // 主机名里带 denied 的：密码登不上（这台服务器只认私钥）
    if (host.includes("denied")) {
      ev({ type: "closed", reason: "failed", message: "认证失败：密码错误次数过多" });
      return;
    }
    if (host.includes("pw")) {
      const a = await ask(sessionId, { type: "password", host, username: "root", retry: false });
      db.answers.push(a);
      if (a.type !== "text") {
        ev({ type: "closed", reason: "failed", message: "已取消" });
        return;
      }
    }
    // 连接期间被关掉了：不再注册
    if (aborted.has(sessionId)) return;
    sessions.set(sessionId, { output });
    db.sessionIds.push(sessionId);
    const conn = target.type === "saved" ? db.connections.find((c) => c.id === target.connId) : null;
    const fw = conn?.options?.forwards ?? [];
    if (fw.length)
      ev({
        type: "forwards",
        items: fw.map((f, i) => ({
          label: `${f.bindHost}:${f.bindPort} → ${f.remoteHost}:${f.remotePort}`,
          localPort: i === 0 ? f.bindPort || 50000 + i : null,
          error: i === 0 ? null : `本地端口 ${f.bindHost}:${f.bindPort} 已被占用`,
        })),
      });
    // 远程转发 / SOCKS：服务器上监听的端口由「服务器分配」时给个假端口；端口 8080 模拟被占用
    const remote = conn?.options?.remoteForwards ?? [];
    const socks = conn?.options?.socks;
    if (remote.length || socks) {
      const items = [];
      for (const f of remote) {
        const busy = f.bindPort === 8080;
        const serverPort = f.bindPort || 41000;
        items.push({
          label: `服务器 ${f.bindHost}:${serverPort} → 本机 ${f.localHost}:${f.localPort}`,
          localPort: null,
          error: busy ? `服务器无法在 ${f.bindHost}:${f.bindPort} 上监听：端口被占用` : null,
          kind: "remote",
          serverPort: busy ? null : serverPort,
        });
      }
      if (socks) items.push({ label: `SOCKS5 ${socks.bindHost}:${socks.bindPort}`, localPort: socks.bindPort || 1080, error: null, kind: "socks", serverPort: null });
      ev({ type: "forwards", items });
    }
    ev({ type: "connected", route: host, banner: null });
    pushChannel(output, bytes(`Welcome to ${host}\r\n\x1b[32mroot@${host}\x1b[0m:~# `));
  }

  const handlers = {
    list_tree: () => ({ groups: db.groups, connections: db.connections.map(withSecrets) }),
    create_group: ({ name, parentId }) => {
      const g = { id: id(), parentId: parentId ?? null, name, sort: db.groups.length };
      db.groups.push(g);
      return g;
    },
    rename_group: ({ id, name }) => void (db.groups.find((g) => g.id === id).name = name),
    move_group: ({ id, parentId }) => void (db.groups.find((g) => g.id === id).parentId = parentId),
    delete_group: ({ id }) => {
      const g = db.groups.find((g) => g.id === id);
      if (!g) return err("not_found", "未找到：分组（可能已被删除）");
      // 和真实程序一样：里面还有连接（包括子分组里的）就不许删
      const ids = new Set([id]);
      for (let grew = true; grew; ) {
        grew = false;
        for (const x of db.groups) if (x.parentId && ids.has(x.parentId) && !ids.has(x.id)) (ids.add(x.id), (grew = true));
      }
      const inside = db.connections.filter((c) => c.groupId && ids.has(c.groupId)).length;
      if (inside > 0) return err("invalid", `参数无效：分组「${g.name}」里还有 ${inside} 个连接（包括子分组里的），先把它们移走或删掉，再删分组`);
      db.groups.forEach((x) => x.parentId === id && (x.parentId = g.parentId));
      db.groups = db.groups.filter((x) => x.id !== id);
    },
    create_connection: ({ input }) => {
      if (!input.name.trim()) return err("invalid", "参数无效：连接名称不能为空");
      const now = Date.now();
      const c = { ...input, id: id(), sort: db.connections.length, createdAt: now, updatedAt: now };
      db.connections.push(c);
      return withSecrets(c);
    },
    update_connection: ({ id, input }) => {
      const c = db.connections.find((c) => c.id === id);
      Object.assign(c, input, { updatedAt: Date.now() });
      return withSecrets(c);
    },
    move_connection: ({ id, groupId }) => void (db.connections.find((c) => c.id === id).groupId = groupId),
    delete_connection: ({ id }) => {
      db.connections = db.connections.filter((c) => c.id !== id);
      db.connections.forEach((c) => c.tunnelId === id && (c.tunnelId = null));
      delete db.secrets[id];
    },
    connection_test: async ({ editingId, input, password, cleared }) => {
      db.connTests = [...(db.connTests ?? []), { editingId, input, password, cleared }];
      await new Promise((r) => setTimeout(r, 60));
      if (input.host.includes("fail")) return err("ssh", "连接被拒绝（端口未开放或被防火墙拦截）");
      // 没填密码时用已保存的那份（没勾清除）
      const pw = password ?? (editingId && !cleared.includes("password") ? db.secrets[editingId]?.password : null) ?? null;
      if (input.host.includes("auth") && pw !== "right") return err("auth_failed", "认证失败：用户名或密码不正确");
      const via = input.tunnelId ? "，经 SSH 隧道" : "";
      const rmode = input.options?.mode;
      const message = input.kind === "ssh" ? "登录成功" : input.kind === "redis" ? (rmode === "cluster" ? `连接成功：Redis 7.2.4 集群，3 个主节点，共 5 个键${via}` : rmode === "sentinel" ? `连接成功：Redis 7.2.4，当前主节点 10.0.0.9:6379，db0 有 5 个键${via}` : `连接成功：Redis 7.2.4，db0 有 5 个键${via}`) : input.kind === "sqlite" ? "打开成功：SQLite 3.45.0，3 张表 / 视图" : `连接成功：MySQL 8.0.36${via}`;
      return { message, elapsedMs: 42 };
    },
    snippet_list: () => [...(db.snippets ?? [])].sort((a, b) => a.name.localeCompare(b.name)),
    snippet_save: ({ id: sid, name, content }) => {
      db.snippets ??= [];
      if (db.snippets.some((x) => x.name === name.trim() && x.id !== sid)) return err("invalid", `参数无效：已经有一个叫「${name.trim()}」的片段`);
      if (sid != null) return Object.assign(db.snippets.find((x) => x.id === sid), { name: name.trim(), content, updatedAt: Date.now() });
      const sn = { id: ++n, name: name.trim(), content, updatedAt: Date.now() };
      db.snippets.push(sn);
      return sn;
    },
    snippet_delete: ({ id: sid }) => void (db.snippets = (db.snippets ?? []).filter((x) => x.id !== sid)),
    // db.secretFail：密码存不上（系统钥匙串没授权）
    set_secret: ({ connId, field, value }) => {
      if (db.secretFail && value !== null) return err("keyring", "系统凭据库不可用：没有拿到钥匙串的授权");
      db.secrets[connId] ??= {};
      if (value === null) delete db.secrets[connId][field];
      else db.secrets[connId][field] = value;
    },

    // ---- SSH ----
    ssh_open: async ({ sessionId, target, output }) => {
      // 测试用：「打开」慢一点才到后端（这期间发来的「关闭」找不到这个会话，等于没关）
      if (db.sshOpenDelay) await new Promise((r) => setTimeout(r, db.sshOpenDelay));
      db.opens.push(sessionId);
      opened.add(sessionId);
      runSession(sessionId, target, output);
    },
    ssh_write: ({ sessionId, data }) => {
      db.sshWrites.push(data);
      // 按会话记录（广播测试要知道每个会话各收到了什么）
      (db.sshWriteLog ??= []).push({ sessionId, data });
      const s = sessions.get(sessionId);
      if (!s) return err("not_found", "会话不存在");
      // 回显；回车时模拟执行
      if (data === "\r") {
        const line = db.sshWrites.slice(0, -1).join("").split("\r").pop();
        let out = "\r\n";
        if (line === "exit") {
          pushChannel(s.output, bytes("\r\nlogout\r\n"));
          sessions.delete(sessionId);
          emit(`ssh://session/${sessionId}`, { type: "closed", reason: "exited", message: "会话已结束" });
          return;
        }
        if (line.startsWith("echo ")) out += line.slice(5) + "\r\n";
        if (line.startsWith("sz ") || line === "rz") {
          // 模拟 ZMODEM：询问保存位置 / 文件，然后在终端里打印完成
          const prompt = line === "rz" ? { type: "zmodemSend" } : { type: "zmodemReceive", fileName: line.slice(3), size: 2048, defaultDir: "/Users/test/Downloads" };
          ask(sessionId, prompt).then((a) => {
            db.answers.push(a);
            const text = a.type === "cancel" ? "传输已取消\r\n" : line === "rz" ? `发送完成：${a.values.length} 个文件\r\n` : `接收完成 → ${a.value}\r\n`;
            pushChannel(s.output, bytes(text + "root:~# "));
          });
          pushChannel(s.output, bytes(out));
          return;
        }
        pushChannel(s.output, bytes(out + "root:~# "));
      } else {
        pushChannel(s.output, bytes(data));
      }
    },
    ssh_resize: () => {},
    ssh_ack: () => {},
    ssh_close: ({ sessionId }) => {
      db.closed.push(sessionId);
      // 还没打开的会话：什么都不做
      if (!opened.has(sessionId)) return;
      aborted.add(sessionId);
      sessions.delete(sessionId);
      // sessionIds 只保留仍然活着的会话
      db.sessionIds = db.sessionIds.filter((id) => id !== sessionId);
    },
    ssh_answer: ({ promptId, answer }) => {
      const r = pendingPrompts.get(promptId);
      pendingPrompts.delete(promptId);
      r?.(answer);
      return !!r;
    },

    // ---- SFTP（内存文件树）----
    sftp_home: () => "/home/u",
    // db.sftpSlow = { "/etc": 400 }：读这个目录要等这么多毫秒（测「慢的那次晚回来」）
    sftp_list: async ({ path }) => {
      const p = path.replace(/\/+$/, "") || "/";
      let norm = p.endsWith("/..") ? p.split("/").slice(0, -2).join("/") || "/" : p;
      // 与真实后端一致：路径会被规范化，符号链接解析为目标
      const dir = norm.slice(0, norm.lastIndexOf("/")) || "/";
      const leaf = db.fs[dir]?.find((e) => e.name === norm.slice(norm.lastIndexOf("/") + 1));
      if (leaf?.linkTarget) norm = leaf.linkTarget;
      if (!db.fs[norm]) return err("ssh", "文件或目录不存在");
      if (db.sftpSlow?.[norm]) await new Promise((r) => setTimeout(r, db.sftpSlow[norm]));
      return {
        path: norm,
        entries: db.fs[norm].map((e) => ({ ...e, path: `${norm === "/" ? "" : norm}/${e.name}` })),
      };
    },
    sftp_mkdir: ({ path }) => {
      const dir = path.slice(0, path.lastIndexOf("/")) || "/";
      const name = path.slice(path.lastIndexOf("/") + 1);
      db.fs[dir].push(entry(name, "dir"));
      db.fs[path] = [];
    },
    // db.sftpDeny：这几个名字的文件服务器不让动（测试「没做成」时界面怎么说）
    sftp_rename: ({ from, to }) => {
      const dir = from.slice(0, from.lastIndexOf("/")) || "/";
      const [a, b] = [from.slice(from.lastIndexOf("/") + 1), to.slice(to.lastIndexOf("/") + 1)];
      if ((db.sftpDeny ?? []).includes(a)) return err("ssh", "没有权限");
      if (a !== b && db.fs[dir].some((x) => x.name === b)) return err("ssh", `这里已经有一个叫「${b}」的了，没有改名。要用这个名字，先把原来那个删掉或者改成别的名字`);
      const e = db.fs[dir].find((x) => x.name === a);
      e.name = b;
    },
    sftp_remove: ({ path }) => {
      if ((db.sftpDeny ?? []).includes(path.slice(path.lastIndexOf("/") + 1))) return err("ssh", "没有权限");
      const dir = path.slice(0, path.lastIndexOf("/")) || "/";
      db.fs[dir] = db.fs[dir].filter((x) => x.name !== path.slice(path.lastIndexOf("/") + 1));
      delete db.fs[path];
    },
    sftp_chmod: ({ path, mode }) => {
      if ((db.sftpDeny ?? []).includes(path.slice(path.lastIndexOf("/") + 1))) return err("ssh", "没有权限");
      const dir = path.slice(0, path.lastIndexOf("/")) || "/";
      db.fs[dir].find((x) => x.name === path.slice(path.lastIndexOf("/") + 1)).mode = mode;
    },
    sftp_transfer: ({ transferId, direction, local, remote, onExists, progress }) => {
      db.transfers.push({ transferId, direction, local, remote, onExists });
      const total = 3 * 1024 * 1024;
      pushChannel(progress, { type: "start", totalBytes: total, totalFiles: 1 });
      // 测试里把 db.sftpSkip 打开：模拟「目标已存在，按设置跳过了」
      if (db.sftpSkip) return void setTimeout(() => pushChannel(progress, { type: "done", transferred: 0, filesDone: 0, filesSkipped: 1 }), 40);
      let sent = 0;
      const tick = () => {
        if (db.cancelledTransfers.has(transferId)) return pushChannel(progress, { type: "cancelled", transferred: sent });
        sent = Math.min(total, sent + total / 4);
        if (sent < total) {
          pushChannel(progress, { type: "progress", transferred: sent, totalBytes: total, current: remote, filesDone: 0 });
          setTimeout(tick, 40);
        } else {
          if (direction === "upload") {
            const dir = remote.slice(0, remote.lastIndexOf("/")) || "/";
            db.fs[dir]?.push(entry(remote.slice(remote.lastIndexOf("/") + 1), "file", total));
          }
          pushChannel(progress, { type: "done", transferred: total, filesDone: 1, filesSkipped: 0 });
        }
      };
      setTimeout(tick, 40);
    },
    sftp_cancel: ({ transferId }) => {
      db.cancelledTransfers.add(transferId);
      return true;
    },
    ssh_detect_cwd: () => db.detectCwd ?? null,
    // 监控栏：测试往 window.__QIMEN_MOCK__.monitor 放一份采样，monitorStep 里是每次调用各个计数涨多少
    // （第 n 次 = 采样 + n × 涨幅；这样不管界面取了几次，相邻两次的差都一样）。没放采样就报错
    ssh_monitor: () => {
      const n = db.monitorCalls ?? 0;
      db.monitorCalls = n + 1;
      if (!db.monitor) return err("ssh", "这台服务器不能执行命令（受限的 shell？），取不到运行状态");
      const out = { ...db.monitor };
      for (const [k, v] of Object.entries(db.monitorStep ?? {})) out[k] += n * v;
      return out;
    },

    import_scan: ({ source, path }) => {
      db.importScans.push({ source, path });
      if (path && path.includes("empty")) return err("invalid", "该位置没有找到 .xsh 会话文件");
      return {
        items: [
          { name: "jump", kind: "ssh", host: "203.0.113.10", port: 2222, username: "deploy", auth: "key", keyPath: "~/.ssh/jump_key", folder: [], jump: null, note: null, options: {}, env: null, ssh: null },
          { name: "web", kind: "ssh", host: "10.0.0.8", port: 22, username: "root", auth: "password", keyPath: null, folder: ["生产"], jump: "jump", note: "密码未导入，首次连接时输入并勾选记住", options: {}, env: null, ssh: null },
          { name: "telnet-old", kind: "ssh", host: "10.0.0.2", port: 23, username: "", auth: "unknown", keyPath: null, folder: [], jump: null, note: null, options: {}, env: null, ssh: null },
          { name: "订单库", kind: "mysql", host: "10.0.0.5", port: 3306, username: "app", auth: "password", keyPath: null, folder: ["生产", "数据库"], jump: null, note: "密码未导入，首次连接时输入并勾选记住", options: { database: "orders", tls: "require" }, env: "prod", ssh: { host: "203.0.113.10", port: 2222, username: "deploy", auth: "key", keyPath: "/Users/test/.ssh/id_ed25519" } },
          { name: "cache", kind: "redis", host: "r.local", port: 6380, username: "", auth: "password", keyPath: null, folder: [], jump: null, note: "密码未导入，首次连接时输入并勾选记住；原连接配置了多个主机，只导入了第一个", options: { db: 3 }, env: null, ssh: null },
        ],
        skipped: ["*.internal：通配符主机，无法对应单台服务器"],
      };
    },
    import_apply: ({ items, groupId }) => {
      db.importApplied = { items, groupId };
      const now = Date.now();
      const tunnels = new Map();
      for (const it of items) {
        let tunnelId = null;
        if (it.ssh) {
          const key = `${it.ssh.host}:${it.ssh.port}:${it.ssh.username}`;
          if (!tunnels.has(key)) {
            const t = { id: id(), groupId: groupId ?? null, kind: "ssh", name: `跳板 ${it.ssh.host}`, host: it.ssh.host, port: it.ssh.port, username: it.ssh.username, env: "local", driverMode: "native", tunnelId: null, options: { auth: it.ssh.auth }, sort: 0, createdAt: now, updatedAt: now };
            db.connections.push(t);
            tunnels.set(key, t.id);
          }
          tunnelId = tunnels.get(key);
        }
        const kind = it.kind ?? "ssh";
        const options = kind === "ssh" ? { ...it.options, auth: it.auth === "unknown" ? "password" : it.auth } : { ...it.options };
        db.connections.push({ id: id(), groupId: groupId ?? null, kind, name: it.name, host: it.host, port: it.port || null, username: it.username, env: it.env ?? "local", driverMode: kind === "oracle" ? "jdbc" : "native", tunnelId, options, sort: 0, createdAt: now, updatedAt: now });
      }
      return { created: items.length, groupsCreated: new Set(items.flatMap((i) => i.folder)).size, tunnelsCreated: tunnels.size, unresolvedJumps: items.some((i) => i.name === "web") && !items.some((i) => i.name === "jump") ? ["web → jump"] : [] };
    },
    backup_export: ({ path, password }) => {
      if (password.length < 6) return err("invalid", "参数无效：备份口令至少 6 个字符");
      const clone = (v) => JSON.parse(JSON.stringify(v ?? null));
      db.backup = { path, password, connections: db.connections.map((c) => ({ ...c })), groups: db.groups.map((g) => ({ ...g })), deployments: clone(db.deployments) ?? [], deploySecrets: clone(db.deploySecrets) ?? {}, favorites: clone(db.favorites) ?? {}, snippets: clone(db.snippets) ?? [] };
      const count = (m) => Object.values(m ?? {}).reduce((n, x) => n + Object.keys(x).length, 0);
      return { groups: db.groups.length, connections: db.connections.length, deployments: db.backup.deployments.length, favorites: Object.values(db.backup.favorites).flat().length, snippets: db.backup.snippets.length, secrets: count(db.secrets) + count(db.backup.deploySecrets), createdAt: Date.now() };
    },
    backup_inspect: ({ password }) => {
      if (!db.backup) return err("invalid", "这不是 Qimen 备份文件");
      if (password !== db.backup.password) return err("auth_failed", "认证失败：口令错误，或备份文件已被改动");
      return { groups: db.backup.groups.length, connections: db.backup.connections.length, deployments: db.backup.deployments.length, favorites: Object.values(db.backup.favorites).flat().length, snippets: db.backup.snippets.length, secrets: Object.values(db.backup.deploySecrets).reduce((n, x) => n + Object.keys(x).length, 0), createdAt: Date.now() - 86400000 };
    },
    backup_restore: ({ password, conflict }) => {
      if (password !== db.backup.password) return err("auth_failed", "认证失败：口令错误，或备份文件已被改动");
      let created = 0, skipped = 0, updated = 0;
      for (const c of db.backup.connections) {
        const i = db.connections.findIndex((x) => x.id === c.id);
        if (i < 0) { db.connections.push({ ...c }); created++; }
        else if (conflict === "overwrite") { db.connections[i] = { ...c }; updated++; }
        else skipped++;
      }
      // 部署：按 ID 合并；名字被本机另一个部署占了就加「（来自备份）」
      db.deployments ??= [];
      db.deploySecrets ??= {};
      let dCreated = 0, dUpdated = 0, secrets = 0;
      const renamed = [];
      for (const d of db.backup.deployments) {
        const i = db.deployments.findIndex((x) => x.id === d.id);
        if (i >= 0 && conflict !== "overwrite") { skipped++; continue; }
        let name = d.name;
        if (db.deployments.some((x) => x.name === name && x.id !== d.id)) renamed.push((name = `${d.name}（来自备份）`));
        const copy = { ...JSON.parse(JSON.stringify(d)), name };
        if (i >= 0) { db.deployments[i] = copy; dUpdated++; } else { db.deployments.push(copy); dCreated++; }
        db.deploySecrets[d.id] = { ...(db.backup.deploySecrets[d.id] ?? {}) };
        secrets += Object.keys(db.deploySecrets[d.id]).length;
      }
      // 查询收藏按「连接 + 名字」、命令片段按名字合并：内容一样的不算，不一样时按 conflict 处理
      db.favorites ??= {};
      db.snippets ??= [];
      let favs = 0, snips = 0;
      for (const [connId, list] of Object.entries(db.backup.favorites)) {
        const mine = (db.favorites[connId] ??= []);
        for (const f of list) {
          const old = mine.find((x) => x.name === f.name);
          if (old && old.sql === f.sql) continue;
          if (old && conflict !== "overwrite") { skipped++; continue; }
          if (old) old.sql = f.sql; else mine.push({ ...f, id: ++n });
          favs++;
        }
      }
      for (const s of db.backup.snippets) {
        const old = db.snippets.find((x) => x.name === s.name);
        if (old && old.content === s.content) continue;
        if (old && conflict !== "overwrite") { skipped++; continue; }
        if (old) old.content = s.content; else db.snippets.push({ ...s, id: ++n });
        snips++;
      }
      return { groupsCreated: 0, connectionsCreated: created, connectionsUpdated: updated, deploymentsCreated: dCreated, deploymentsUpdated: dUpdated, deploymentsRenamed: renamed, favoritesRestored: favs, snippetsRestored: snips, skipped, secretsRestored: secrets };
    },
    // ---- Redis（内存模拟）----
    redis_connect: ({ connId }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (!c) return err("not_found", "连接不存在");
      // db.redisConnectFail：模拟这次连不上（测试「重新连接」）；db.redisDown 在连上时复位
      if (c.host.includes("fail") || db.redisConnectFail) return err("ssh", "连接被拒绝（端口未开放或被防火墙拦截）");
      db.redisDown = false;
      db.redisConnects = (db.redisConnects ?? 0) + 1;
      db.redisConnected = [...(db.redisConnected ?? []).filter((x) => x !== connId), connId];
      db.redisDb ??= { 0: { "big:h": { type: "hash", value: Array.from({ length: 40 }, (_, i) => [`field${i}`, String(i)]).flat(), ttl: -1 }, "user:1": { type: "string", value: '{"name":"张三"}', ttl: -1 }, "user:2": { type: "string", value: "b", ttl: 120 }, "session:abc": { type: "hash", value: ["token", "t1", "uid", "1"], ttl: -1 }, "queue": { type: "list", value: ["a", "b", "c"], ttl: -1 }, "tags": { type: "set", value: ["x", "y"], ttl: -1 }, "rank": { type: "zset", value: ["p1", "10", "p2", "20"], ttl: -1 } }, 1: { "other": { type: "string", value: "1", ttl: -1 } } };
      db.redisCur = Number(c.options?.db ?? 0);
      db.redisDb[db.redisCur] ??= {};
      const mode = c.options?.mode ?? "standalone";
      if (mode === "sentinel" && c.options?.sentinelMaster !== "mymaster") return err("invalid", `参数无效：哨兵 ${c.host}:${c.port} 不认识主节点名称「${c.options?.sentinelMaster}」，它监控的是：mymaster`);
      return { version: "7.2.4", dbSize: Object.keys(db.redisDb[db.redisCur]).length, db: db.redisCur, viaTunnel: !!c.tunnelId, protected: c.env === "prod", mode, nodes: redisNodes(c) };
    },
    // 保活。db.redisPingFail：接下来这么多次探不通（之后又好了——直连的 Redis 会自己重连）；
    // db.redisBusy：连接正忙，这次没问（回 null）；db.redisMaster：哨兵现在的主节点（切换之后）
    redis_ping: ({ connId }) => {
      db.redisPings = (db.redisPings ?? 0) + 1;
      if ((db.redisPingFail ?? 0) > 0) {
        db.redisPingFail--;
        return err("ssh", "连接被对方中断");
      }
      if (db.redisBusy) return null;
      return redisNodes(db.connections.find((x) => x.id === connId));
    },
    redis_close: ({ connId }) => void (db.redisConnected = (db.redisConnected ?? []).filter((x) => x !== connId)),
    redis_select: ({ connId, db: n }) => {
      if (n !== 0 && db.connections.find((x) => x.id === connId)?.options?.mode === "cluster") return err("redis", "集群模式只有 db0，不能切换数据库");
      // 和真的一样：服务器只有 16 个库
      if (n > 15) return err("redis", "ERR DB index is out of range");
      // db.redisSelectFail：这个账号不许切库
      if (db.redisSelectFail) return err("redis", "Redis 拒绝执行：NOPERM this user has no permissions to run the 'select' command");
      db.redisSelects = [...(db.redisSelects ?? []), n];
      db.redisCur = n;
      db.redisDb[n] ??= {};
    },
    redis_dbsize: () => Object.keys(db.redisDb[db.redisCur] ?? {}).length,
    // db.redisNoInfo：模拟 INFO 被禁用（托管的 Redis）
    redis_keyspace: () => {
      if (db.redisNoInfo) return err("redis", "ERR unknown command 'INFO'");
      db.redisKeyspaceCalls = (db.redisKeyspaceCalls ?? 0) + 1;
      return Object.entries(db.redisDb).map(([n, d]) => ({ db: Number(n), keys: Object.keys(d).length })).filter((x) => x.keys > 0);
    },
    // db.redisScanStall：带着匹配模式的头几次扫描什么都没碰到、还没扫完（库大、匹配的键少）
    // db.redisScanPage：一次最多给这么多个键（测试「加载更多」）；游标就是给到第几个
    // db.redisScanDelay：{ 模式: 毫秒 }——这个模式扫得慢（测试「先搜的回来得晚」）
    redis_scan: async ({ cursor, pattern }) => {
      db.redisScans = [...(db.redisScans ?? []), { cursor, pattern }];
      if (db.redisScanDelay?.[pattern]) await new Promise((r) => setTimeout(r, db.redisScanDelay[pattern]));
      if (pattern && pattern !== "*" && (db.redisScanStall ?? 0) > 0) {
        db.redisScanStall--;
        return { cursor: 7, keys: [] };
      }
      // 与后端一致：空模式等于 *
      const re = redisGlob(pattern || "*");
      const all = Object.keys(db.redisDb[db.redisCur] ?? {}).filter((k) => re.test(redisKeyText(k)));
      const page = db.redisScanPage ?? 0;
      if (!page) return { cursor: 0, keys: all };
      const from = cursor === 7 ? 0 : cursor;
      return { cursor: from + page >= all.length ? 0 : from + page, keys: all.slice(from, from + page) };
    },
    redis_key_info: ({ key }) => {
      const k = db.redisDb[db.redisCur]?.[key];
      if (!k) return { kind: "none", ttl: -2, encoding: null, len: null, memory: null };
      const len = k.type === "string" ? (typeof k.value === "string" ? k.value.length : (k.value?.$binaryHex?.length ?? 0) / 2) : k.type === "hash" || k.type === "zset" ? k.value.length / 2 : k.value.length;
      return { kind: k.type, ttl: k.ttl, encoding: k.type === "string" ? "embstr" : "listpack", len, memory: 64 + len * 16 };
    },
    // db.redisSlowKeys：{ 键: 毫秒 }——这个键读得慢（测试「读到一半又点了别的键」）
    redis_key_value: async ({ key, filter, limit, reverse, tail }) => {
      db.redisReads = [...(db.redisReads ?? []), { key, filter: filter ?? null, limit: limit ?? null, ...(reverse ? { reverse: true } : {}), ...(tail ? { tail: true } : {}) }];
      if (db.redisSlowKeys?.[key]) await new Promise((r) => setTimeout(r, db.redisSlowKeys[key]));
      // db.redisReadFail：这几个键读不出来
      if ((db.redisReadFail ?? []).includes(key)) return err("redis", "WRONGTYPE Operation against a key holding the wrong kind of value");
      const stored = db.redisDb[db.redisCur]?.[key];
      if (!stored) return { type: "none", ttl: -2, total: null, truncated: false, value: null };
      // ZSet 和真的一样按分数排（分数一样的按成员），reverse 时从高到低
      const k = stored.type !== "zset" ? stored : { ...stored, value: (() => {
        const ps = [];
        for (let i = 0; i + 1 < stored.value.length; i += 2) ps.push([stored.value[i], stored.value[i + 1]]);
        ps.sort((a, b) => Number(a[1]) - Number(b[1]) || (String(a[0]) < String(b[0]) ? -1 : String(a[0]) > String(b[0]) ? 1 : 0));
        if (reverse) ps.reverse();
        return ps.flat();
      })() };
      // 模块自己的类型（RedisJSON…）：后端只给类型名
      if (!["string", "hash", "list", "set", "zset", "stream"].includes(k.type)) return { type: k.type, ttl: k.ttl, total: null, truncated: false, value: null };
      // 流：最新的 100 条，新的在前
      if (k.type === "stream") return { type: "stream", ttl: k.ttl, total: k.value.length, truncated: k.value.length > 100, value: [...k.value].reverse().slice(0, 100) };
      // 真的超过上限的集合（键名里不带 big 的）：和后端一样按 limit 截断
      const cap = Math.min(20000, Math.max(1000, limit ?? 1000));
      const count = k.type === "hash" || k.type === "zset" ? k.value.length / 2 : k.value.length;
      // 列表不在后端筛选，所以带着筛选词也照样按上限截；从尾巴取（tail）时给的是最后那一批，offset 是第一项的下标
      if (k.type === "list" && !key.includes("big") && count > cap) {
        const from = tail ? count - cap : 0;
        return { type: "list", ttl: k.ttl, total: count, truncated: true, value: k.value.slice(from, from + cap), offset: from };
      }
      if (k.type !== "string" && !filter && !key.includes("big") && count > cap) {
        return { type: k.type, ttl: k.ttl, total: count, truncated: true, value: k.value.slice(0, k.type === "hash" || k.type === "zset" ? cap * 2 : cap) };
      }
      const total = k.type === "string" ? null : k.type === "hash" || k.type === "zset" ? k.value.length / 2 : k.value.length;
      let value = k.value;
      // 列表不在后端筛选（界面按下标改、删，筛掉一部分下标就对不上了）
      if (filter && k.type !== "string" && k.type !== "list") {
        const f = filter.toLowerCase().replace(/\*/g, "");
        if (k.type === "hash" || k.type === "zset") {
          const out = [];
          for (let i = 0; i + 1 < k.value.length; i += 2) if (String(k.value[i]).toLowerCase().includes(f)) out.push(k.value[i], k.value[i + 1]);
          value = out;
        } else value = k.value.filter((v) => String(v).toLowerCase().includes(f));
      }
      // 模拟大 key 截断：键名含 big 时报 total 超限
      const truncated = key.includes("big");
      return { type: k.type, ttl: k.ttl, total: truncated ? 5000 : total, truncated, value };
    },
    redis_key_create: ({ key, kind, value, ttl }) => {
      const d = db.redisDb[db.redisCur];
      if (d[key]) return err("invalid", `参数无效：键「${key}」已存在`);
      const flat = (o) => Object.entries(o).flatMap(([k, v]) => [k, String(v)]);
      d[key] = { type: kind, ttl: ttl ?? -1, value: kind === "string" ? String(value) : kind === "hash" || kind === "zset" ? flat(value) : value.map(String) };
    },
    redis_keys_preview: async ({ pattern, limit }) => {
      if (!pattern || pattern === "*") return err("invalid", "参数无效：批量删除不允许用空模式或 *");
      if (db.redisPreviewDelay) await new Promise((r) => setTimeout(r, db.redisPreviewDelay));
      // db.redisPreviewLimit：一次最多列这么多个（真的是 500；测试「超过一批」时调小）
      limit = db.redisPreviewLimit ?? limit;
      const re = redisGlob(pattern);
      const all = Object.keys(db.redisDb[db.redisCur] ?? {}).filter((k) => re.test(redisKeyText(k)));
      return { keys: all.slice(0, limit), more: all.length > limit };
    },
    redis_keys_delete: ({ keys }) => {
      db.redisBulkDeleted = keys;
      db.redisBulkBatches = [...(db.redisBulkBatches ?? []), keys.length];
      const d = db.redisDb[db.redisCur];
      let n = 0;
      for (const k of keys) if (k in d) { delete d[k]; n++; }
      return n;
    },
    // db.redisDeny：这几个键服务器不让删（测试「没删成」时界面怎么说）
    redis_key_delete: ({ key }) => {
      if ((db.redisDeny ?? []).includes(key)) return err("redis", "没有权限执行这条命令");
      const d = db.redisDb[db.redisCur]; const had = key in d; delete d[key]; return had ? 1 : 0;
    },
    redis_key_rename: ({ key, newKey }) => {
      const d = db.redisDb[db.redisCur];
      if (key === newKey) return;
      if (!(key in d)) return err("redis", `键「${key}」已经不在了（可能过期了，或者被别的程序删掉了），没有改名`);
      if (newKey in d) return err("redis", `已经有一个叫「${newKey}」的键了，没有改名。要用这个名字，先把原来那个键删掉或者改成别的名字`);
      d[newKey] = d[key]; delete d[key];
    },
    redis_key_expire: ({ key, ttl }) => void (db.redisDb[db.redisCur][key].ttl = ttl == null ? -1 : ttl),
    redis_string_set: ({ key, value, ttl, keepTtl }) => {
      const d = db.redisDb[db.redisCur];
      db.redisSets = [...(db.redisSets ?? []), { key, value, ttl: ttl ?? null, keepTtl: !!keepTtl }];
      d[key] = { type: "string", value, ttl: keepTtl ? (d[key]?.ttl ?? -1) : (ttl ?? -1) };
    },
    redis_hash_set: ({ key, field, value }) => { if (db.redisWriteFail) return err("redis", "OOM command not allowed when used memory > 'maxmemory'");
      const k = db.redisDb[db.redisCur][key] ??= { type: "hash", value: [], ttl: -1 };
      const i = k.value.findIndex((v, j) => j % 2 === 0 && redisName(v) === field);
      if (i >= 0) k.value[i + 1] = value; else k.value.push(field, value);
    },
    redis_hash_del: ({ key, field }) => { const k = db.redisDb[db.redisCur][key]; const i = k.value.findIndex((v, j) => j % 2 === 0 && redisName(v) === field); if (i >= 0) k.value.splice(i, 2); },
    redis_list_push: ({ key, value, left }) => { if (db.redisWriteFail) return err("redis", "OOM command not allowed when used memory > 'maxmemory'"); const k = db.redisDb[db.redisCur][key] ??= { type: "list", value: [], ttl: -1 }; left ? k.value.unshift(value) : k.value.push(value); },
    redis_list_set: ({ key, index, value }) => {
      if (db.redisWriteFail) return err("redis", "OOM command not allowed when used memory > 'maxmemory'");
      db.redisDb[db.redisCur][key].value[index] = value;
    },
    // db.redisWriteDelay：服务器慢一点（测试「连点两下」）
    redis_list_remove: async ({ key, index }) => {
      if (db.redisWriteDelay) await new Promise((r) => setTimeout(r, db.redisWriteDelay));
      db.redisDb[db.redisCur][key].value.splice(index, 1);
    },
    redis_set_add: ({ key, member }) => { if (db.redisWriteFail) return err("redis", "OOM command not allowed when used memory > 'maxmemory'"); const k = db.redisDb[db.redisCur][key] ??= { type: "set", value: [], ttl: -1 }; if (!k.value.includes(member)) k.value.push(member); },
    redis_set_remove: ({ key, member }) => { const k = db.redisDb[db.redisCur][key]; k.value = k.value.filter((m) => redisName(m) !== member); },
    redis_zset_add: ({ key, member, score }) => { if (db.redisWriteFail) return err("redis", "OOM command not allowed when used memory > 'maxmemory'"); const k = db.redisDb[db.redisCur][key] ??= { type: "zset", value: [], ttl: -1 }; const i = k.value.findIndex((v, j) => j % 2 === 0 && redisName(v) === member); if (i >= 0) k.value[i + 1] = String(score); else k.value.push(member, String(score)); },
    redis_zset_remove: ({ key, member }) => { const k = db.redisDb[db.redisCur][key]; const i = k.value.findIndex((v, j) => j % 2 === 0 && redisName(v) === member); if (i >= 0) k.value.splice(i, 2); },
    // ---- 解码（真正的解码在后端，这里只模拟几种结果，够测界面） ----
    redis_decode: ({ data, format }) => {
      db.redisDecodes = [...(db.redisDecodes ?? []), { data, format }];
      const binary = typeof data === "object";
      const hex = binary ? data.$binaryHex : "";
      const bytes = binary ? hex.length / 2 : new TextEncoder().encode(data).length;
      const hexView = () => ({ steps: [], kind: "hex", bytes, note: null, text: `00000000  ${(hex.match(/../g) ?? []).join(" ")}\n` });
      if (format === "hex") return hexView();
      if (format === "msgpack") return err("invalid", "参数无效：不能按 MsgPack 解码：解出一个值之后还剩 3 字节，这不像是 MsgPack");
      if (binary) {
        // 1f8b 开头：当作「gzip 里包着 JSON」
        if (hex.startsWith("1f8b")) return { steps: ["gzip", "JSON"], kind: "json", bytes, note: null, text: '{\n  "from": "gzip",\n  "n": 1\n}' };
        if (hex.startsWith("81")) return { steps: ["MsgPack"], kind: "json", bytes, note: null, text: '{\n  "id": 1000\n}' };
        return hexView();
      }
      try {
        const t = data.trim();
        if (t.startsWith("{") || t.startsWith("[")) return { steps: ["JSON"], kind: "json", bytes, note: null, text: JSON.stringify(JSON.parse(t), null, 2) };
      } catch { /* 不是 JSON */ }
      return { steps: [], kind: "text", bytes, note: null, text: data };
    },
    // ---- 发布 / 订阅 ----
    redis_subscribe: async ({ connId, subId, channels, patterns }) => {
      if (!channels?.length && !patterns?.length) return err("invalid", "参数无效：请填写要订阅的频道");
      if (channels?.includes("denied")) return err("redis", "Redis 拒绝执行：NOPERM this user has no permissions to access the 'denied' channel");
      db.redisSubs ??= {};
      db.redisSubs[subId] = { connId, channels: channels ?? [], patterns: patterns ?? [] };
    },
    redis_unsubscribe: ({ subId }) => {
      const had = !!db.redisSubs?.[subId];
      delete db.redisSubs?.[subId];
      return had;
    },
    redis_publish: ({ channel, message }) => deliver(channel, message),
    // ---- 监控 ----
    redis_info: ({ connId }) => {
      const c = db.connections.find((x) => x.id === connId);
      db.redisInfoCalls = (db.redisInfoCalls ?? 0) + 1;
      const mode = c?.options?.mode ?? "standalone";
      const addrs = mode === "cluster" ? ["10.0.0.1:7000", "10.0.0.2:7001", "10.0.0.3:7002"] : mode === "sentinel" ? ["10.0.0.9:6379"] : [`${c.host}:${c.port}`];
      const keys = Object.keys(db.redisDb[0]).length;
      return addrs.map((node, i) =>
        // 集群的第三个节点模拟「取不到」
        mode === "cluster" && i === 2
          ? { node, error: "连接被对方中断", sections: [] }
          : {
              node,
              error: null,
              sections: [
                { name: "Server", items: [["redis_version", "7.2.4"], ["uptime_in_seconds", "273600"], ["os", "Linux 5.10 x86_64"]] },
                { name: "Clients", items: [["connected_clients", String(7 + i)]] },
                { name: "Memory", items: [["used_memory", "1258291"], ["used_memory_human", "1.20M"], ["maxmemory", i === 0 ? "0" : "1073741824"], ["mem_fragmentation_ratio", "1.08"]] },
                { name: "Stats", items: [["instantaneous_ops_per_sec", String(42 + db.redisInfoCalls)], ["keyspace_hits", "300"], ["keyspace_misses", "100"]] },
                { name: "Replication", items: [["role", "master"], ["connected_slaves", "1"]] },
                { name: "Keyspace", items: [["db0", `keys=${keys},expires=1,avg_ttl=0`], ["db1", "keys=1,expires=0,avg_ttl=0"]] },
              ],
            },
      );
    },
    redis_slowlog: ({ connId }) => {
      const c = db.connections.find((x) => x.id === connId);
      const cluster = c?.options?.mode === "cluster";
      db.redisSlow ??= [
        { node: cluster ? "10.0.0.1:7000" : `${c.host}:${c.port}`, id: 3, time: 1700000300, micros: 1530, command: "GET user:1", client: "10.0.0.5:51234", clientName: null },
        { node: cluster ? "10.0.0.2:7001" : `${c.host}:${c.port}`, id: 2, time: 1700000200, micros: 2500000, command: "KEYS *", client: "10.0.0.6:40000", clientName: "worker-1" },
        { node: cluster ? "10.0.0.1:7000" : `${c.host}:${c.port}`, id: 1, time: 1700000100, micros: 120500, command: 'SET slow:key "value with space"', client: "10.0.0.5:51234", clientName: null },
      ];
      return { entries: db.redisSlow, total: db.redisSlow.length, thresholdMicros: 10000, errors: cluster ? ["10.0.0.3:7002：连接被对方中断"] : [] };
    },
    redis_slowlog_reset: ({ connId, confirmed }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.env === "prod" && !confirmed) return err("needs_confirm", "生产环境清空慢日志需要确认");
      db.redisSlowResets = [...(db.redisSlowResets ?? []), { confirmed: !!confirmed }];
      db.redisSlow = [];
    },
    redis_exec: ({ connId, line, confirmed }) => {
      db.redisExec = [...(db.redisExec ?? []), line];
      const [c, ...a] = line.trim().split(/\s+/);
      const d = db.redisDb[db.redisCur];
      const conn = db.connections.find((x) => x.id === connId);
      const DANGER = ["FLUSHALL", "FLUSHDB", "DEBUG", "SHUTDOWN", "CONFIG", "SCRIPT"];
      if (conn?.env === "prod" && !confirmed && DANGER.includes((c ?? "").toUpperCase())) return err("needs_confirm", `生产环境执行 ${c.toUpperCase()} 需要确认`);
      // 和后端一样：会把这条共用的连接变成别的用途、或者一直占着它的命令不执行
      const up = (c ?? "").toUpperCase();
      if (["SUBSCRIBE", "PSUBSCRIBE", "SSUBSCRIBE"].includes(up)) return err("redis", "命令行和界面共用一条连接，在这里订阅会让它只能收消息、别的什么都做不了，所以没有执行。订阅请用工具条上的「发布 / 订阅」");
      if (["MULTI", "EXEC", "DISCARD"].includes(up)) return err("redis", "命令行和界面共用一条连接：界面每做一件事都会用它发命令，事务（MULTI … EXEC）会把这些命令也排进队里，所以在这里用不了。要一次原子地执行几条命令，可以用 EVAL 脚本");
      if (up === "BLPOP" && a.at(-1) === "0") return err("redis", "这条 BLPOP 的超时写的是 0，意思是一直等到有数据为止。命令行和界面共用一条连接，它等着的时候整个界面都卡着，所以没有执行。把超时改成 20 秒以内再试");
      switch (up) {
        case "FLUSHDB": db.redisDb[db.redisCur] = {}; db.redisFlushed = (db.redisFlushed ?? 0) + 1; return "OK";
        case "PING": return "PONG";
        case "GET": return d[a[0]]?.value ?? null;
        case "SET": d[a[0]] = { type: "string", value: a.slice(1).join(" "), ttl: -1 }; return "OK";
        case "DEL": { const had = a[0] in d; delete d[a[0]]; return had ? 1 : 0; }
        case "DBSIZE": return Object.keys(d).length;
        case "TTL": return d[a[0]] ? d[a[0]].ttl : -2;
        default: return err("redis", `ERR unknown command '${c}'`);
      }
    },
    // ---- 数据库（内存模拟：两个库、若干表）----
    db_connect: ({ connId }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (!c) return err("not_found", "连接不存在");
      if (c.host.includes("fail") || db.dbDown) return err("ssh", "连接被拒绝（端口未开放或被防火墙拦截）");
      db.dbLost = false;
      db.dbConnected = [...(db.dbConnected ?? []), connId];
      db.dbHistory ??= {};
      if (!db.sql) {
        const users = Array.from({ length: 1234 }, (_, i) => [i + 1, `user${i + 1}`, i % 3 === 0 ? null : `u${i + 1}@example.com`, (i * 37) % 100, i % 2 === 0 ? "2024-01-0" + ((i % 9) + 1) + " 10:00:00" : "2023-12-31 23:59:59"]);
        db.sql = {
          shop: {
            users: { kind: "table", engine: "InnoDB", comment: "用户表", columns: [
              { name: "id", typeName: "int unsigned", nullable: false, default: null, key: "PRI", extra: "auto_increment", comment: null, numeric: true },
              { name: "name", typeName: "varchar(64)", nullable: false, default: null, key: "MUL", extra: null, comment: "名称", numeric: false },
              { name: "email", typeName: "varchar(128)", nullable: true, default: null, key: "UNI", extra: null, comment: null, numeric: false },
              { name: "score", typeName: "int", nullable: false, default: "0", key: null, extra: null, comment: null, numeric: true },
              { name: "created_at", typeName: "datetime", nullable: false, default: "CURRENT_TIMESTAMP", key: null, extra: null, comment: null, numeric: false },
            ], indexes: [
              { name: "PRIMARY", columns: ["id"], unique: true, kind: "BTREE" },
              { name: "uq_email", columns: ["email"], unique: true, kind: "BTREE" },
              { name: "idx_name", columns: ["name"], unique: false, kind: "BTREE" },
            ], rows: users },
            orders: { kind: "table", engine: "InnoDB", comment: null, columns: [
              { name: "id", typeName: "bigint", nullable: false, default: null, key: "PRI", extra: null, comment: null, numeric: true },
              { name: "payload", typeName: "json", nullable: true, default: null, key: null, extra: null, comment: null, numeric: false },
              { name: "blob", typeName: "varbinary", nullable: true, default: null, key: null, extra: null, comment: null, numeric: false },
            ], indexes: [{ name: "PRIMARY", columns: ["id"], unique: true, kind: "BTREE" }], rows: [[1, '{"items":[1,2],"total":9.5}', { $hex: "deadbeef" }], [2, null, null]] },
            slow_big: { kind: "table", engine: "InnoDB", comment: null, columns: [{ name: "id", typeName: "int", nullable: false, default: null, key: "PRI", extra: null, comment: null, numeric: true }], indexes: [{ name: "PRIMARY", columns: ["id"], unique: true, kind: "BTREE" }], rows: Array.from({ length: 300 }, (_, i) => [i + 1]) },
            logs: { kind: "table", engine: "InnoDB", comment: "没有主键的表", columns: [
              { name: "msg", typeName: "varchar(64)", nullable: true, default: null, key: null, extra: null, comment: null, numeric: false },
              { name: "level", typeName: "int", nullable: true, default: null, key: null, extra: null, comment: null, numeric: true },
            ], indexes: [], rows: [["boot", 1]] },
            v_users: { kind: "view", engine: null, comment: null, columns: [{ name: "id", typeName: "int unsigned", nullable: false, default: null, key: null, extra: null, comment: null, numeric: true }], indexes: [], rows: users.map((r) => [r[0]]) },
          },
          empty_db: {},
        };
      }
      return { product: "MySQL", version: "8.0.36", currentSchema: c.options?.database || null, viaTunnel: !!c.tunnelId, protected: c.env === "prod", readOnly: !!c.options?.readOnly };
    },
    db_close: ({ connId }) => void (db.dbConnected = (db.dbConnected ?? []).filter((x) => x !== connId)),
    db_schemas: () => [...Object.keys(db.sql).map((name) => ({ name, isSystem: false })), { name: "information_schema", isSystem: true }, { name: "mysql", isSystem: true }],
    db_tables: ({ schema }) => Object.entries(db.sql[schema] ?? {}).map(([name, t]) => ({ name, kind: t.kind, rows: t.rows.length, sizeBytes: t.rows.length * 120, engine: t.engine, comment: t.comment })),
    db_columns: ({ schema, table }) => (db.sql[schema]?.[table]?.columns ?? []).map(({ numeric: _n, ...c }) => c),
    db_indexes: ({ schema, table }) => db.sql[schema]?.[table]?.indexes ?? [],
    db_ddl: ({ schema, table }) => `CREATE TABLE \`${table}\` (\n  \`id\` int unsigned NOT NULL AUTO_INCREMENT,\n  PRIMARY KEY (\`id\`)\n) ENGINE=InnoDB /* ${schema} */`,
    db_table_rows: ({ schema, table, sort, filters, limit, offset, withCount }) => {
      const t = db.sql[schema]?.[table];
      if (!t) return err("sql", `[1146] Table '${schema}.${table}' doesn't exist`);
      db.dbLastPage = { schema, table, sort, filters, limit, offset };
      let rows = [...t.rows];
      const idx = (name) => t.columns.findIndex((c) => c.name === name);
      for (const f of filters ?? []) {
        const i = idx(f.column); if (i < 0) continue;
        rows = rows.filter((r) => {
          const v = r[i];
          switch (f.op) {
            case "=": return String(v) === f.value;
            case "!=": return String(v) !== f.value;
            case ">": return Number(v) > Number(f.value);
            case "<": return Number(v) < Number(f.value);
            case ">=": return Number(v) >= Number(f.value);
            case "<=": return Number(v) <= Number(f.value);
            case "like": return v != null && new RegExp("^" + f.value.replace(/%/g, ".*") + "$", "i").test(String(v));
            case "notLike": return !(v != null && new RegExp("^" + f.value.replace(/%/g, ".*") + "$", "i").test(String(v)));
            case "isNull": return v == null;
            case "isNotNull": return v != null;
            case "in": return f.value.split(",").map((x) => x.trim()).includes(String(v));
            default: return true;
          }
        });
      }
      if (sort) { const i = idx(sort.column); rows.sort((a, b) => (a[i] > b[i] ? 1 : a[i] < b[i] ? -1 : 0) * (sort.desc ? -1 : 1)); }
      const total = rows.length;
      const page = rows.slice(offset, offset + limit + 1);
      const truncated = page.length > limit;
      const where = (filters ?? []).map((f) => `\`${f.column}\` ${f.op} ${f.value ?? ""}`).join(" AND ");
      return {
        set: { statement: "", columns: t.columns.map(({ name, typeName, numeric }) => ({ name, typeName, numeric })), rows: page.slice(0, limit), truncated, affected: null, elapsedMs: 3, error: null },
        total: withCount ? total : null,
        sql: `SELECT * FROM \`${schema}\`.\`${table}\`${where ? " WHERE " + where : ""}${sort ? ` ORDER BY \`${sort.column}\` ${sort.desc ? "DESC" : "ASC"}` : ""} LIMIT ${limit + 1} OFFSET ${offset}`,
      };
    },
    // db.dbQueryDelay：服务器慢一点（测试「上一条还在跑时再按执行」）
    db_query: async ({ connId, sql, schema, limit, confirmed }) => {
      if (db.dbQueryDelay) await new Promise((r) => setTimeout(r, db.dbQueryDelay));
      const conn = db.connections.find((x) => x.id === connId);
      const stmts = sql.split(";").map((s) => s.trim()).filter(Boolean);
      db.dbQueries = [...(db.dbQueries ?? []), sql];
      // 每次执行带的是哪个库（查询页上选的那个）
      db.dbQueryIn = [...(db.dbQueryIn ?? []), { sql, schema: schema ?? null }];
      // 这一批语句所在的库：查询页选的 > 连接的默认库；批里 USE 过就跟着换
      let cur = schema ?? conn?.options?.database ?? null;
      const DANGER = /^(DROP|TRUNCATE)\b|^(DELETE|UPDATE)\b(?![\s\S]*\bWHERE\b)/i;
      for (const st of stmts) {
        if (conn?.options?.readOnly && !/^(SELECT|SHOW|EXPLAIN|DESC|WITH)/i.test(st)) return err("invalid", "参数无效：该连接是只读模式，不能执行写操作（可在连接设置里关闭只读）");
        if (conn?.env === "prod" && !confirmed && DANGER.test(st)) return err("needs_confirm", `生产环境：${st.split(/\s+/)[0].toUpperCase()} 需要确认`);
      }
      const out = [];
      for (const st of stmts) {
        const use = st.match(/^USE\s+\`?([^\`\s;]+)\`?$/i);
        if (use) {
          if (!db.sql[use[1]]) { out.push({ statement: st, columns: [], rows: [], truncated: false, affected: null, elapsedMs: 1, error: `数据库不存在：Unknown database '${use[1]}'` }); break; }
          cur = use[1];
          out.push({ statement: st, columns: [], rows: [], truncated: false, affected: 0, elapsedMs: 1, error: null });
          continue;
        }
        const m = st.match(/^SELECT\s+\*\s+FROM\s+(?:\`?(\w+)\`?\.)?\`?(\w+)\`?/i);
        if (/^SELECT\s+1\b/i.test(st)) { out.push({ statement: st, columns: [{ name: "1", typeName: "bigint", numeric: true }], rows: [[1]], truncated: false, affected: null, elapsedMs: 1, error: null }); continue; }
        if (/^SELECT\s+SLEEP/i.test(st)) { out.push({ statement: st, columns: [{ name: "SLEEP(5)", typeName: "int", numeric: true }], rows: [[0]], truncated: false, affected: null, elapsedMs: 5000, error: null }); continue; }
        if (m) {
          const t = db.sql[m[1] ?? cur ?? "shop"]?.[m[2]];
          if (!t) { out.push({ statement: st, columns: [], rows: [], truncated: false, affected: null, elapsedMs: 1, error: `[1146] Table '${m[2]}' doesn't exist` }); break; }
          const lim = limit ?? 500;
          out.push({ statement: st, columns: t.columns.map(({ name, typeName, numeric }) => ({ name, typeName, numeric })), rows: t.rows.slice(0, lim), truncated: t.rows.length > lim, affected: null, elapsedMs: 7, error: null });
          continue;
        }
        if (/^(INSERT|UPDATE|DELETE|CREATE|DROP|TRUNCATE|ALTER)/i.test(st)) {
          if (/^DROP TABLE users/i.test(st)) delete db.sql.shop.users;
          out.push({ statement: st, columns: [], rows: [], truncated: false, affected: /^UPDATE/i.test(st) ? 1234 : 1, elapsedMs: 2, error: null });
          continue;
        }
        out.push({ statement: st, columns: [], rows: [], truncated: false, affected: null, elapsedMs: 1, error: `[1064] You have an error in your SQL syntax near '${st.slice(0, 20)}'` });
        break;
      }
      const ok = out.every((s) => !s.error);
      (db.dbHistory[connId] ??= []).unshift({ id: ++n, sql, ok, elapsedMs: out.reduce((a, s) => a + s.elapsedMs, 0), rows: out.reduce((a, s) => a + (s.affected ?? s.rows.length), 0), createdAt: Date.now() });
      return out;
    },
    // ---- 行内编辑：SQL 按 MySQL 写法生成；apply 真的改内存里的行 ----
    db_edit_info: ({ connId, schema, table }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return { keyColumns: [], canModify: false, canInsert: false, transactional: true, reason: "该连接是只读模式" };
      const pk = db.sql[schema]?.[table]?.indexes.find((i) => i.name === "PRIMARY");
      return pk
        ? { keyColumns: pk.columns, canModify: true, canInsert: true, transactional: true, reason: null }
        : { keyColumns: [], canModify: false, canInsert: true, transactional: true, reason: "这张表没有主键，也没有非空的唯一索引，无法准确定位一行：这里只能新增行，修改和删除请用 SQL" };
    },
    db_edit_preview: ({ schema, table, edits }) => editSql(db, schema, table, edits),
    db_edit_apply: ({ connId, schema, table, edits, confirmed }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return err("invalid", "参数无效：该连接是只读模式，不能修改数据（可在连接设置里关闭只读）");
      const statements = editSql(db, schema, table, edits);
      if (c?.env === "prod" && !confirmed) return err("needs_confirm", `生产环境：将对 ${schema}.${table} 执行 ${statements.length} 条修改语句`);
      db.dbEdits = [...(db.dbEdits ?? []), { schema, table, edits, confirmed: !!confirmed }];
      const t = db.sql[schema][table];
      const ci = (name) => t.columns.findIndex((x) => x.name === name);
      const val = (v) => (t.columns[ci(v.column)].numeric && typeof v.value === "string" && /^-?\d+(\.\d+)?$/.test(v.value) ? Number(v.value) : v.value);
      const match = (key) => (r) => key.every((k) => String(r[ci(k.column)]) === String(k.value));
      // 先在副本上做，全部成功才换上去（模拟事务）
      let rows = t.rows.map((r) => [...r]);
      for (let i = 0; i < edits.length; i++) {
        const e = edits[i];
        const fail = (reason) => err("sql", `第 ${i + 1} 条语句没有成功，全部修改已回滚，数据没有变化。\n原因：${reason}\n${statements[i]}`);
        if (e.op === "insert") {
          const row = t.columns.map((col, j) => (col.extra === "auto_increment" ? Math.max(0, ...rows.map((r) => Number(r[j]))) + 1 : null));
          for (const v of e.values) row[ci(v.column)] = val(v);
          rows.push(row);
          continue;
        }
        const hit = rows.filter(match(e.key));
        if (hit.length !== 1) return fail("这一行已经不存在（可能被别人删除，或主键被改了）");
        if (e.op === "delete") rows = rows.filter((r) => r !== hit[0]);
        else {
          if (e.set.some((v) => v.value === "boom")) return fail("[1062] Duplicate entry 'boom' for key 'uq_name'");
          for (const v of e.set) hit[0][ci(v.column)] = val(v);
        }
      }
      t.rows = rows;
      return { statements, affected: edits.length };
    },
    // ---- 表设计：SQL 按 MySQL 写法简单拼；apply 真的改内存里的表 ----
    db_design_preview: ({ schema, table, ops }) => designSql(schema, table, ops),
    db_design_apply: ({ connId, schema, table, ops, confirmed }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return err("invalid", "参数无效：该连接是只读模式，不能修改表结构（可在连接设置里关闭只读）");
      const statements = designSql(schema, table, ops);
      if (c?.env === "prod" && !confirmed) return err("needs_confirm", `生产环境：将修改 ${schema}.${table} 的表结构（${statements.length} 条语句）`);
      const t = db.sql[schema][table];
      // 类型写成 boom：模拟服务端拒绝（一条都不生效）
      if (ops.some((o) => (o.typeName ?? o.column?.typeName) === "boom")) return err("sql", `第 1 条语句没有成功，表结构没有变化。\n原因：[1064] You have an error in your SQL syntax near 'boom'\n${statements[0]}`);
      db.designs = [...(db.designs ?? []), { schema, table, ops, confirmed: !!confirmed }];
      const ci = (name) => t.columns.findIndex((x) => x.name === name);
      for (const o of ops) {
        if (o.op === "dropIndex") t.indexes = t.indexes.filter((i) => i.name !== o.name);
        else if (o.op === "addIndex") t.indexes.push({ name: o.name, columns: o.columns, unique: o.unique, kind: "BTREE" });
        else if (o.op === "dropColumn") { const i = ci(o.name); t.columns.splice(i, 1); t.rows.forEach((r) => r.splice(i, 1)); }
        else if (o.op === "renameColumn") t.columns[ci(o.name)].name = o.to;
        else if (o.op === "addColumn") { t.columns.push({ name: o.column.name, typeName: o.column.typeName, nullable: o.column.nullable, default: o.column.default, key: null, extra: null, comment: o.column.comment, numeric: /int|decimal/.test(o.column.typeName) }); t.rows.forEach((r) => r.push(null)); }
        else if (o.op === "alterColumn") {
          const col = t.columns[ci(o.name)];
          if (o.typeName !== undefined) col.typeName = o.typeName;
          if (o.nullable !== undefined) col.nullable = o.nullable;
          if (o.comment !== undefined) col.comment = o.comment || null;
          if (o.default) col.default = o.default.kind === "drop" ? null : o.default.value;
        }
      }
      return statements;
    },
    db_create_table_preview: ({ schema, def }) => createSql(schema, def),
    db_create_table_apply: ({ connId, schema, def, confirmed }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.env === "prod" && !confirmed) return err("needs_confirm", `生产环境：将在 ${schema} 里新建表 ${def.name}`);
      if (db.sql[schema][def.name]) return err("sql", `第 1 条语句没有成功，表结构没有变化。\n原因：[1050] Table '${def.name}' already exists\nCREATE TABLE …`);
      db.creates = [...(db.creates ?? []), { schema, def }];
      db.sql[schema][def.name] = {
        kind: "table", engine: "InnoDB", comment: def.comment,
        columns: def.columns.map((x) => ({ name: x.name, typeName: x.typeName, nullable: x.nullable, default: x.default, key: x.primary ? "PRI" : null, extra: x.autoIncrement ? "auto_increment" : null, comment: x.comment, numeric: /int|decimal/.test(x.typeName) })),
        indexes: [...(def.columns.some((x) => x.primary) ? [{ name: "PRIMARY", columns: def.columns.filter((x) => x.primary).map((x) => x.name), unique: true, kind: "BTREE" }] : []), ...def.indexes.map((i) => ({ ...i, kind: "BTREE" }))],
        rows: [],
      };
      return createSql(schema, def);
    },
    // ---- 导出 / 导入：不真的读写文件；导出内容记在 db.exports 里供测试核对 ----
    db_export_table: async ({ jobId, schema, table, sort, filters, path, options }) => {
      const t = db.sql[schema]?.[table];
      if (!t) return err("sql", `[1146] Table '${schema}.${table}' doesn't exist`);
      const ci = (name) => t.columns.findIndex((c) => c.name === name);
      let rows = [...t.rows];
      for (const f of filters ?? []) if (f.op === ">=") rows = rows.filter((r) => Number(r[ci(f.column)]) >= Number(f.value));
      if (sort) { const i = ci(sort.column); rows.sort((a, b) => (a[i] > b[i] ? 1 : a[i] < b[i] ? -1 : 0) * (sort.desc ? -1 : 1)); }
      db.transferJobs ??= {};
      db.transferJobs[jobId] = { cancelled: false };
      // 分几步推进度；table 名含 slow 时放慢，给测试留出点「取消」的时间
      const steps = table.includes("slow") ? 40 : 2;
      for (let i = 1; i <= steps; i++) {
        await new Promise((r) => setTimeout(r, table.includes("slow") ? 100 : 20));
        if (db.transferJobs[jobId].cancelled) return err("cancelled", "已取消");
        emit("db://transfer", { jobId, rows: Math.floor((rows.length * i) / steps) });
      }
      db.exports = [...(db.exports ?? []), { path, options, schema, table, sort, filters, rows: rows.length, first: rows[0] }];
      return { path, rows: rows.length, bytes: rows.length * 40, elapsedMs: 1234, note: null };
    },
    db_export_rows: ({ name, columns, rows, path, options }) => {
      db.exports = [...(db.exports ?? []), { path, options, name, columns: columns.map((c) => c.name), rows: rows.length, first: rows[0] }];
      return { path, rows: rows.length, bytes: rows.length * 40, elapsedMs: 5, note: null };
    },
    db_import_preview: ({ path, options }) => {
      const f = db.csvFiles?.[path];
      if (!f) return err("invalid", "参数无效：无法读取文件：No such file or directory");
      const delimiter = options?.delimiter ?? f.delimiter ?? ",";
      const all = f.text.trim().split("\n").map((l) => l.split(delimiter === "\\t" ? "\t" : delimiter));
      const width = Math.max(...all.map((r) => r.length));
      const header = options?.header ?? true;
      const headers = header ? all[0] : Array.from({ length: width }, (_, i) => `第 ${i + 1} 列`);
      const rows = header ? all.slice(1) : all;
      return { delimiter, encoding: options?.encoding ?? f.encoding ?? "UTF-8", headers, rows: rows.slice(0, 50), totalRows: rows.length };
    },
    db_import_csv: async ({ jobId, connId, schema, table, path, options, confirmed }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return err("invalid", "参数无效：该连接是只读模式，不能导入数据（可在连接设置里关闭只读）");
      const f = db.csvFiles?.[path];
      const t = db.sql[schema][table];
      const d = options.delimiter === "\\t" ? "\t" : options.delimiter;
      let lines = f.text.trim().split("\n").map((l) => l.split(d));
      if (options.header) lines = lines.slice(1);
      if (c?.env === "prod" && !confirmed) return err("needs_confirm", `生产环境：将向 ${schema}.${table} 导入 ${lines.length} 行`);
      db.imports = [...(db.imports ?? []), { schema, table, path, options, confirmed: !!confirmed }];
      const ci = (name) => t.columns.findIndex((x) => x.name === name);
      const added = [];
      for (let n = 0; n < lines.length; n++) {
        const row = t.columns.map((col, j) => (col.extra === "auto_increment" ? Math.max(0, ...t.rows.map((r) => Number(r[j]))) + n + 1 : null));
        options.mapping.forEach((m, i) => {
          if (!m) return;
          const v = lines[n][i] ?? "";
          row[ci(m)] = v === "" && options.emptyAsNull ? null : t.columns[ci(m)].numeric && /^-?\d+(\.\d+)?$/.test(v) ? Number(v) : v;
        });
        // name 列出现 boom：模拟服务端报错，整批回滚（一行都不加）
        if (row.includes("boom")) return err("sql", `第 1–${lines.length} 行数据导入失败：[1062] Duplicate entry 'boom' for key 'uq_name'\n已全部回滚，表里的数据没有变化。`);
        added.push(row);
      }
      await new Promise((r) => setTimeout(r, 30));
      emit("db://transfer", { jobId, rows: added.length });
      t.rows.push(...added);
      return { rows: added.length, elapsedMs: 321 };
    },
    // ---- 新建 / 删除数据库、表上的操作 ----
    db_database_options: ({ connId }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.kind === "sqlite") return { kinds: [], charsets: [], collations: [], defaultCharset: null, defaultCollation: null };
      if (["postgres", "kingbase", "sql_server"].includes(c?.kind)) return { kinds: ["schema", "database"], charsets: [], collations: [], defaultCharset: null, defaultCollation: null };
      return {
        kinds: ["database"],
        charsets: [
          { name: "latin1", description: "cp1252 West European", defaultCollation: "latin1_swedish_ci" },
          { name: "utf8mb4", description: "UTF-8 Unicode", defaultCollation: "utf8mb4_0900_ai_ci" },
        ],
        collations: [
          { name: "latin1_swedish_ci", charset: "latin1" },
          { name: "utf8mb4_0900_ai_ci", charset: "utf8mb4" },
          { name: "utf8mb4_bin", charset: "utf8mb4" },
          { name: "utf8mb4_general_ci", charset: "utf8mb4" },
        ],
        defaultCharset: "latin1",
        defaultCollation: "latin1_swedish_ci",
      };
    },
    db_database_create_preview: ({ def }) => createDbSql(def),
    db_database_create: ({ connId, def }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return err("invalid", "参数无效：该连接是只读模式，不能新建（可在连接设置里关闭只读）");
      const name = (def.name ?? "").trim();
      if (!name) return createDbSql(def);
      if (db.sql[name]) return err("sql", `[1007] Can't create database '${name}'; database exists`);
      // PostgreSQL / SQL Server 的连接只连着一个数据库，树里列的是模式：新建的「数据库」不会出现在树里
      const elsewhere = def.kind === "database" && ["postgres", "kingbase", "sql_server"].includes(c?.kind);
      if (!elsewhere) db.sql[name] = {};
      db.dbCreated = [...(db.dbCreated ?? []), { ...def, name }];
      return createDbSql(def);
    },
    db_database_drop_preview: ({ name }) => dropDbSql(name),
    db_database_drop: ({ connId, name, typed }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return err("invalid", "参数无效：该连接是只读模式，不能删除（可在连接设置里关闭只读）");
      if (SYSTEM_DBS.includes(name)) return dropDbSql(name);
      if (typed !== name) return err("invalid", "参数无效：输入的名称和要删除的不一致，没有删除");
      delete db.sql[name];
      db.dbDropped = [...(db.dbDropped ?? []), name];
      return dropDbSql(name);
    },
    db_table_op_preview: ({ schema, table, op }) => tableOpSql(schema, table, op),
    // db.dbTableOpHang：语句卡在服务器上（表被别的事务锁着），直到有人点「停止」（db_cancel）才以「已取消」结束
    db_table_op: async ({ connId, schema, table, op, confirmed }) => {
      if (db.dbTableOpHang) {
        const before = db.dbCancelled ?? 0;
        while ((db.dbCancelled ?? 0) === before) await new Promise((r) => setTimeout(r, 30));
        return err("cancelled", "已取消");
      }
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return err("invalid", "参数无效：该连接是只读模式，不能修改（可在连接设置里关闭只读）");
      const t = db.sql[schema]?.[table];
      if (!t || (op.type === "truncate" && t.kind === "view") || (op.type === "rename" && !(op.to ?? "").trim())) return tableOpSql(schema, table, op);
      if (c?.env === "prod" && !confirmed) return err("needs_confirm", `生产环境：${op.type} ${schema}.${table}`);
      // 语句要在动手之前拼好：删掉之后这张表就查不到了
      const sql = tableOpSql(schema, table, op);
      if (op.type === "rename") {
        const to = op.to.trim();
        if (db.sql[schema][to]) return err("sql", `[1050] Table '${to}' already exists`);
        db.sql[schema][to] = t;
        delete db.sql[schema][table];
      } else if (op.type === "truncate") t.rows = [];
      else delete db.sql[schema][table];
      db.tableOps = [...(db.tableOps ?? []), { schema, table, op, confirmed: !!confirmed }];
      return sql;
    },
    // ---- 转储 SQL 文件 / 运行 SQL 文件：不真的读写文件 ----
    db_dump: async ({ jobId, schema, path, options }) => {
      const all = Object.entries(db.sql[schema] ?? {});
      const missing = (options?.tables ?? []).find((n) => !db.sql[schema]?.[n]);
      if (missing) return err("not_found", `未找到：表 ${schema}.${missing} 不存在（可能刚被删掉，刷新一下再试）`);
      const want = options?.tables ? all.filter(([n]) => options.tables.includes(n)) : all;
      const tables = want.filter(([, t]) => t.kind === "table");
      const views = want.filter(([, t]) => t.kind === "view");
      const withData = options?.content !== "structure";
      db.transferJobs ??= {};
      db.transferJobs[jobId] = { cancelled: false };
      let rows = 0;
      for (const [i, [name, t]] of tables.entries()) {
        // 测试里把 db.dumpSlow 打开时，名字含 slow 的表放慢：留出点「取消」的时间
        const slow = db.dumpSlow && name.includes("slow");
        const steps = slow ? 40 : 1;
        for (let k = 1; k <= steps; k++) {
          await new Promise((r) => setTimeout(r, slow ? 100 : 15));
          if (db.transferJobs[jobId].cancelled) return err("cancelled", "已取消");
          emit("db://transfer", { jobId, rows: rows + (withData ? Math.floor((t.rows.length * k) / steps) : 0), done: i, total: tables.length, label: name });
        }
        if (withData) rows += t.rows.length;
      }
      db.dumps = [...(db.dumps ?? []), { schema, path, options }];
      const structure = options?.content !== "data";
      return { path, tables: tables.length, views: structure ? views.length : 0, routines: structure && !options?.tables ? 2 : 0, rows, bytes: rows * 60 + 2048, elapsedMs: 1500, notes: db.dumpNotes ?? [] };
    },
    // 文件的内容放在 db.sqlFiles[路径] 里：{ statements: 一共几条, failAt: 第几条出错（可没有）, slow: 每条多少毫秒, creates: 跑完后目标库里多出来的表, encoding, notes,
    //   inTx: 文件把语句包在一个事务里——停在半路（出错 / 取消）时这个事务回滚 }
    db_run_sql_file: async ({ jobId, connId, path, options, confirmed }) => {
      const c = db.connections.find((x) => x.id === connId);
      if (c?.options?.readOnly) return err("invalid", "参数无效：该连接是只读模式，不能运行 SQL 文件（可在连接设置里关闭只读）");
      const f = db.sqlFiles?.[path];
      if (!f) return err("invalid", `参数无效：打不开 ${path}：No such file or directory (os error 2)`);
      if (c?.env === "prod" && !confirmed) return err("needs_confirm", `生产环境：要运行 SQL 文件「${path.split("/").pop()}」`);
      db.sqlFileRuns = [...(db.sqlFileRuns ?? []), { path, options, confirmed: !!confirmed }];
      db.transferJobs ??= {};
      db.transferJobs[jobId] = { cancelled: false };
      const total = f.statements * 100;
      const errors = [];
      let [ok, failed, stopped, cancelled] = [0, 0, false, false];
      for (let i = 1; i <= f.statements; i++) {
        await new Promise((r) => setTimeout(r, f.slow ?? 5));
        if (db.transferJobs[jobId].cancelled) {
          cancelled = true;
          break;
        }
        if (f.failAt === i) {
          failed++;
          errors.push({ line: i * 2, statement: `INSERT INTO t VALUES (${i})`, message: "[1062] Duplicate entry '1' for key 'PRIMARY'" });
          if (!options?.continueOnError) {
            stopped = true;
            break;
          }
        } else ok++;
        emit("db://transfer", { jobId, rows: ok, done: i * 100, total });
      }
      const schema = options?.schema ?? "shop";
      if (ok > 0 && f.creates && !(f.inTx && (stopped || cancelled))) {
        db.sql[schema] ??= {};
        db.sql[schema][f.creates] = { kind: "table", engine: "InnoDB", comment: null, columns: [{ name: "id", typeName: "int", nullable: false, default: null, key: "PRI", extra: null, comment: null, numeric: true }], indexes: [], rows: [] };
      }
      const rolledBack = !!f.inTx && (stopped || cancelled);
      const notes = [...(f.notes ?? []), ...(rolledBack ? ["文件里开的事务到结束时还没有提交（中途停下了，或者文件里少了 COMMIT）：这个事务里已经执行的语句撤销了，没有生效"] : [])];
      return { path, statements: ok, failed, affected: ok, bytes: total, elapsedMs: 800, encoding: f.encoding ?? "UTF-8", errors, stopped, cancelled, rolledBack, notes };
    },
    db_transfer_cancel: ({ jobId }) => {
      const j = db.transferJobs?.[jobId];
      if (j) j.cancelled = true;
      return !!j;
    },
    db_cancel: () => { db.dbCancelled = (db.dbCancelled ?? 0) + 1; return true; },
    db_ping: () => { db.dbPings = (db.dbPings ?? 0) + 1; },
    db_history: ({ connId, limit }) => (db.dbHistory?.[connId] ?? []).slice(0, limit ?? 100),
    db_history_clear: ({ connId }) => void (db.dbHistory[connId] = []),
    db_favorites: ({ connId }) => [...(db.favorites?.[connId] ?? [])].sort((a, b) => a.name.localeCompare(b.name)),
    db_favorite_save: ({ connId, name, sql, overwrite }) => {
      db.favorites ??= {};
      const list = (db.favorites[connId] ??= []);
      const old = list.find((f) => f.name === name);
      if (old && !overwrite) return err("invalid", `参数无效：已经有一个叫「${name}」的收藏`);
      if (old) return Object.assign(old, { sql, updatedAt: Date.now() });
      const f = { id: ++n, name, sql, updatedAt: Date.now() };
      list.push(f);
      return f;
    },
    db_favorite_delete: ({ connId, id }) => void (db.favorites[connId] = (db.favorites?.[connId] ?? []).filter((f) => f.id !== id)),
    // ---- 部署编排 ----
    deploy_packs: () => deployPacks,
    // 和后端一样：按项目（「默认」第一个）、再按名字
    deploy_list: () => {
      ensureProjects();
      return [...(db.deployments ??=[])].sort((a, b) => {
        const pa = a.project || "默认";
        const pb = b.project || "默认";
        if (pa !== pb) return pa === "默认" ? -1 : pb === "默认" ? 1 : pa.localeCompare(pb);
        return a.name.localeCompare(b.name);
      }).map(deployView);
    },
    deploy_projects: () =>
      ensureProjects()
        .slice()
        .sort((a, b) => a.sort - b.sort || a.name.localeCompare(b.name))
        .map(({ id: pid, name, parentId, sort }) => ({ id: pid, name, parentId: parentId ?? null, sort })),
    deploy_project_create: ({ name, parentId }) => {
      const list = ensureProjects();
      const clean = (name ?? "").trim();
      if (!clean) return err("invalid", "参数无效：项目名称不能为空");
      const have = list.find((p) => p.name === clean);
      if (have) return { id: have.id, name: have.name, parentId: have.parentId ?? null, sort: have.sort };
      const parent = parentId ?? null;
      if (parent && !list.some((p) => p.id === parent)) return err("not_found", "未找到：上级项目（可能已被删除）");
      const sibs = list.filter((p) => (p.parentId ?? null) === parent);
      const p = { id: `proj-${++n}`, name: clean, parentId: parent, sort: sibs.length };
      list.push(p);
      return { id: p.id, name: p.name, parentId: parent, sort: p.sort };
    },
    deploy_project_rename: ({ id: pid, name }) => {
      const list = ensureProjects();
      const p = list.find((x) => x.id === pid);
      if (!p) return err("not_found", "未找到：项目（可能已被删除）");
      const clean = (name ?? "").trim();
      if (!clean) return err("invalid", "参数无效：项目名称不能为空");
      if (list.some((x) => x.name === clean && x.id !== pid)) return err("invalid", `参数无效：已经有一个叫「${clean}」的项目`);
      for (const d of db.deployments ?? []) if ((d.project || "默认") === p.name) d.project = clean;
      p.name = clean;
    },
    deploy_project_delete: ({ id: pid }) => {
      const list = ensureProjects();
      const p = list.find((x) => x.id === pid);
      if (!p) return err("not_found", "未找到：项目（可能已被删除）");
      if (p.name === "默认" && !p.parentId) return err("invalid", "参数无效：「默认」项目不能删除");
      // 里面还有部署（包括子项目里的）就不许删
      const ids = new Set([pid]);
      for (let grew = true; grew; ) {
        grew = false;
        for (const x of list) if (x.parentId && ids.has(x.parentId) && !ids.has(x.id)) (ids.add(x.id), (grew = true));
      }
      const names = new Set(list.filter((x) => ids.has(x.id)).map((x) => x.name));
      const inside = (db.deployments ?? []).filter((d) => names.has(d.project || "默认")).length;
      if (inside > 0) return err("invalid", `参数无效：项目「${p.name}」里还有 ${inside} 个部署（包括子项目里的），先把它们移走或删掉，再删项目`);
      // 空项目：子项目挂到上级
      for (const x of list) if (x.parentId === pid) x.parentId = p.parentId ?? null;
      db.deployProjects = list.filter((x) => x.id !== pid);
    },
    deploy_project_move: ({ id: pid, up }) => {
      const list = ensureProjects();
      const me = list.find((x) => x.id === pid);
      if (!me) return err("not_found", "未找到：项目（可能已被删除）");
      // 在同一级里换位
      const sibs = list.filter((x) => (x.parentId ?? null) === (me.parentId ?? null));
      const i = sibs.indexOf(me);
      const j = up ? i - 1 : i + 1;
      if (j < 0 || j >= sibs.length) return;
      [sibs[i], sibs[j]] = [sibs[j], sibs[i]];
      sibs.forEach((p, k) => (p.sort = k));
    },
    deploy_save: ({ id: did, input, secrets }) => {
      db.deployments ??= [];
      db.deploySecrets ??= {};
      const pack = deployPacks.find((e) => e.id === input.packId)?.pack;
      if (!pack) return err("not_found", `未找到：部署包「${input.packId}」（没有安装，或者它的清单有问题）`);
      const project = (input.project ?? "").trim() || "默认";
      if (!ensureProjects().some((p) => p.name === project)) db.deployProjects.push({ id: `proj-${++n}`, name: project, sort: db.deployProjects.length });
      // 名字不用手动起：空着按部署类型来；同一个项目里重名自动加编号
      const base = input.name.trim() || pack.meta.name;
      const taken = (n) => db.deployments.some((d) => d.name === n && (d.project || "默认") === project && d.id !== did);
      let name = base;
      for (let n = 2; taken(name); n++) name = `${base} ${n}`;
      if (did && db.deployRunning?.[did]) return err("invalid", "参数无效：这个部署正在执行命令，等它结束再修改");
      // 部署方式：包得认；建好之后不能改；单节点 / 单机集群只用一台服务器，角色和字段照预设来，固定的参数不存
      input = { layout: "cluster", ...input, project, nodes: input.nodes.map((x) => ({ ...x })), params: { ...input.params } };
      const lay = pack.layouts.find((l) => l.id === input.layout);
      if (!lay) return err("invalid", `参数无效：部署包「${pack.meta.name}」不支持部署方式 ${input.layout}`);
      const before = db.deployments.find((x) => x.id === did);
      if (before && (before.layout ?? "cluster") !== input.layout) return err("invalid", "参数无效：已有的部署不能改部署方式（单节点 / 单机集群 / 多机集群），请新建一个部署");
      if (lay.nodes.length > 0) {
        if (input.nodes.length > 1) return err("invalid", `参数无效：「${lay.label}」只用一台服务器，现在选了 ${input.nodes.length} 台`);
        // 存下来的只是「哪台服务器」；角色记预设节点的并集
        input.nodes.forEach((x) => Object.assign(x, { roles: [...new Set(lay.nodes.flatMap((p) => p.roles))], fields: lay.nodes.length === 1 ? { ...lay.nodes[0].fields } : {} }));
        for (const k of Object.keys(lay.params)) delete input.params[k];
      }
      const bad = Object.entries(input.params).flatMap(([k, v]) => {
        const p = pack.params.find((x) => x.key === k);
        if (!p) return [`这个包没有参数 ${k}`];
        if (p.type === "int" && v && !/^-?\d+$/.test(v)) return [`「${p.label}」必须是整数`];
        if (p.pattern && v && !new RegExp(`^(?:${p.pattern})$`).test(v)) return [`「${p.label}」${p.hint ? `格式不对。${p.hint}` : "格式不对"}`];
        return [];
      });
      if (bad.length) return err("invalid", `参数无效：${bad.join("；")}`);
      const now = Date.now();
      let d = db.deployments.find((x) => x.id === did);
      if (d) Object.assign(d, { ...input, name, updatedAt: now });
      else db.deployments.push((d = { ...input, name, id: id(), createdAt: now, updatedAt: now }));
      const store = (db.deploySecrets[d.id] ??= {});
      for (const [k, v] of Object.entries(secrets ?? {})) if (v) store[k] = v;
      // 标了自动生成、又从没存过的密码：生成一次
      for (const p of pack.params) if (p.type === "password" && p.generate && !store[p.key]) store[p.key] = `gen-${p.key}-${++n}`;
      return deployView(d);
    },
    deploy_delete: ({ id: did }) => {
      db.deployments = (db.deployments ?? []).filter((d) => d.id !== did);
      delete db.deploySecrets?.[did];
      delete db.deployHistory?.[did];
    },
    deploy_conflicts: ({ id: did }) => deployClash(did),
    deploy_check: ({ id: did }) => {
      const d = (db.deployments ?? []).find((x) => x.id === did);
      return d ? deployProblems(d) : ["未找到：部署（可能已被删除）"];
    },
    deploy_secret_copy: ({ id: did, key }) => {
      const v = db.deploySecrets?.[did]?.[key];
      if (!v) return err("not_found", "未找到：这个密码还没有保存");
      db.clipboard = v;
    },
    deploy_runs: ({ id: did }) => (db.deployHistory?.[did] ?? []).filter((r) => r.summary.runId !== db.deployRunning?.[did]?.runId).map((r) => r.summary),
    deploy_run_log: ({ id: did, runId }) => (db.deployHistory?.[did] ?? []).find((r) => r.summary.runId === runId) ?? err("not_found", "未找到：这次执行的记录（可能已经被更新的记录挤掉了）"),
    // 某个参数有哪些值可选：到服务器上去问（真实程序是每台都问、合成一份；这里只看第一台）。连不上（主机名里带 down）时报错；
    // 测试可以往 db.paramOptions 里放想要的结果，每次调用记在 db.paramOptionCalls 里
    deploy_param_options: async ({ id: did, command, key, sessionId }) => {
      (db.paramOptionCalls ??= []).push({ command, key, sessionId });
      const d = (db.deployments ?? []).find((x) => x.id === did);
      const c = d && db.connections.find((x) => x.id === d.nodes[0]?.connId);
      if (!c) return err("invalid", "参数无效：这个部署里还没有服务器");
      await new Promise((r) => setTimeout(r, 30));
      if (c.host.includes("down")) return err("ssh", `连不上 ${c.name}：连接被拒绝（端口未开放或被防火墙拦截）`);
      return (
        db.paramOptions ?? [
          { value: "/dev/sdb1", label: "/dev/sdb1　100G　ext4（已有文件系统，直接挂，不会格式化）" },
          { value: "/dev/sdc", label: "/dev/sdc　500G　空盘（要在下面选「空盘格式化成」）" },
        ]
      );
    },
    deploy_cancel: ({ runId }) => {
      const r = Object.values(db.deployRunning ?? {}).find((x) => x.runId === runId);
      if (r) r.cancelled = true;
      return !!r;
    },
    deploy_run: async ({ request: req }) => {
      db.deployRuns = [...(db.deployRuns ?? []), req];
      db.deployRunning ??= {};
      const d = (db.deployments ?? []).find((x) => x.id === req.deployId);
      // 还没开始就被拒绝的（参数不对、正在执行别的命令…）是单独一类 not_started：界面不把它记成一次失败的执行
      if (!d) return err("not_started", "未找到：部署（可能已被删除）");
      const pack = deployPacks.find((e) => e.id === d.packId).pack;
      const cmd = pack.commands.find((c) => c.id === req.command);
      const problems = deployProblems(d);
      for (const p of cmd.params) if (p.required && !req.params[p.key]) problems.push(`「${p.label}」不能为空`);
      // 这条命令要的设置一项都没填：不执行
      const valueOf = (k) => d.params[k] ?? pack.params.find((p) => p.key === k)?.default ?? "";
      if (cmd.needs?.length && !cmd.needs.some((k) => valueOf(k))) problems.push(`「${cmd.label}」还没有填设置。没有执行`);
      // 命令自己的参数的格式（测试包里只有「新镜像」这类有 pattern 的）
      for (const p of cmd.params) {
        const v = req.params[p.key] ?? "";
        if (p.pattern && v && !new RegExp(`^(?:${p.pattern})$`).test(v)) problems.push(`「${p.label}」${p.hint ? `格式不对。${p.hint}` : "格式不对"}`);
      }
      if (problems.length) return err("not_started", `参数无效：${problems.join("\n")}`);
      // 测试里设了 db.deployRefuse：这条命令还没开始就被拒绝（比如要传的文件在这台电脑上找不到了）
      if (db.deployRefuse) return err("not_started", db.deployRefuse);
      if (!req.confirmed) {
        // 要先确认的几种情况：安装时和别的部署撞了；危险命令；生产环境上的安装
        const ask = [];
        const clash = cmd.id === "install" ? deployClash(d.id) : [];
        if (clash.length) ask.push(`和 Qimen 里别的部署撞了，装上去多半会互相打架：\n${clash.map((c) => `· ${c}`).join("\n")}\n\n建议先取消，编辑部署把端口 / 目录错开。确认不要紧（比如那套部署已经不用了）再继续。`);
        if (cmd.danger) ask.push(cmd.confirm ?? `确认执行「${cmd.label}」？`);
        else if (cmd.id === "install" && d.prod && ask.length === 0) ask.push(`这套部署标着「生产环境」。确认执行「${cmd.label}」？`);
        // 写明是哪几台服务器（同一台只算一次，多了只列前 4 台）
        const names = [...new Set(d.nodes.map((n) => n.connId.split("#")[0]))].map((id) => db.connections.find((c) => c.id === id)?.name ?? id);
        const servers = `${names.length} 台服务器：${names.slice(0, 4).join("、")}${names.length > 4 ? " 等" : ""}`;
        if (ask.length) return err("needs_confirm", `${d.prod ? "【生产环境】" : ""}${d.name}（${servers}）\n\n${ask.join("\n\n")}`);
      }
      if (db.deployRunning[d.id]) return err("not_started", "这个部署正在执行另一条命令，等它结束（或先取消）再试");
      const me = (db.deployRunning[d.id] = { runId: req.runId, cancelled: false });
      // 执行记录：事件一边发给界面一边记下来，结束时存一条（真实程序是写到本机文件里）
      const record = { startedAt: Date.now(), events: [], result: null };
      const send = (event) => (record.events.push(event), emit("deploy://run", { runId: req.runId, event }));
      const fail = (code, message) => ((record.result = { status: code === "cancelled" ? "cancelled" : "failed", error: code === "cancelled" ? null : message }), err(code, message));
      const tick = (ms = 8) => new Promise((r) => setTimeout(r, ms));
      const conn = (node) => db.connections.find((c) => c.id === node.connId.split("#")[0]);
      // 单机集群：用户挑的那一台服务器按预设展开成几个节点（节点 ID 是「连接 ID#序号」，地址是内部网络里的）
      const preset = pack.layouts.find((l) => l.id === (d.layout ?? "cluster"))?.nodes ?? [];
      const subnet = d.params.LOCAL_SUBNET || pack.params.find((p) => p.key === "LOCAL_SUBNET")?.default;
      const runNodes = preset.length > 1 && d.nodes[0] ? preset.map((p, i) => ({ connId: `${d.nodes[0].connId}#${i + 1}`, address: p.address.replace("${LOCAL_SUBNET}", subnet), roles: p.roles, fields: p.fields })) : d.nodes;
      try {
        // 先把所有节点连上，有一台连不上就什么都不做
        send({ type: "stepStart", step: "connect", label: "连接节点", nodes: runNodes.map((x) => x.connId) });
        for (const [i, node] of runNodes.entries()) {
          send({ type: "node", step: "connect", node: node.connId, state: "running", message: null });
          await tick();
          if (conn(node).host.includes("down")) {
            send({ type: "node", step: "connect", node: node.connId, state: "failed", message: "连接被拒绝（端口未开放或被防火墙拦截）" });
            for (const rest of runNodes.slice(i + 1)) send({ type: "node", step: "connect", node: rest.connId, state: "skipped", message: null });
            const message = `连不上 ${conn(node).name}：连接被拒绝（端口未开放或被防火墙拦截）。还没有在任何节点上执行操作`;
            send({ type: "stepEnd", step: "connect", ok: false, message });
            return fail("ssh", message);
          }
          // 登录的不是 root、sudo 又要密码的服务器（主机名里带 sudo）：问密码，对的是 db.sudoPassword；最多试 3 次。
          // 勾了「记住」的放在 db.sudoRemembered 里，下次不再问
          if (conn(node).host.includes("sudo") && conn(node).username !== "root") {
            const giveUp = (code, why) => {
              send({ type: "node", step: "connect", node: node.connId, state: "failed", message: why });
              for (const rest of runNodes.slice(i + 1)) send({ type: "node", step: "connect", node: rest.connId, state: "skipped", message: null });
              const message = `${conn(node).name} 上拿不到 root 权限：${why}。还没有在任何节点上执行操作`;
              send({ type: "stepEnd", step: "connect", ok: false, message });
              return fail(code, message);
            };
            db.sudoRemembered ??= {};
            let ok = db.sudoRemembered[conn(node).id] === db.sudoPassword;
            // 测试里设了 db.sudoDelay：提问晚一点出来（留出时间切到别的界面）
            if (!ok && db.sudoDelay) await tick(db.sudoDelay);
            for (let tries = 0, retry = false; !ok; retry = true) {
              const a = await ask(`deploy-${req.runId}`, { type: "sudo", host: conn(node).host, username: conn(node).username, retry });
              db.answers.push(a);
              if (a.type !== "text") return giveUp("cancelled", "已取消");
              tries += 1;
              if (a.value === db.sudoPassword) {
                ok = true;
                if (a.remember) db.sudoRemembered[conn(node).id] = a.value;
              } else if (tries >= 3) return giveUp("auth_failed", "认证失败：sudo 密码试了 3 次都不对，先停下（再试下去服务器可能把这个账号锁住）");
            }
          }
          send({ type: "node", step: "connect", node: node.connId, state: "ok", message: null });
        }
        send({ type: "stepEnd", step: "connect", ok: true, message: null });

        for (const sid of cmd.steps) {
          const step = pack.steps.find((x) => x.id === sid);
          const targets = runNodes.filter((x) => step.on.length === 0 || x.roles.some((r) => step.on.includes(r)));
          send({ type: "stepStart", step: sid, label: step.label, nodes: targets.map((x) => x.connId) });
          // 滚动步骤开始前的整体检查：有不健康的节点就一台都不动（勾了「跳过检查」除外）
          const sick = targets.filter((x) => conn(x).host.includes("sick"));
          if (step.precheck && sick.length && !req.force) {
            for (const x of sick) send({ type: "probe", step: sid, node: x.connId, probe: step.precheck, health: { state: "unhealthy", reason: "复制延迟 99 秒" } });
            const message = `参数无效：「${step.label}」开始前的检查没有全部通过，一台都没有动：${sick.map((x) => `${conn(x).name}（不健康：复制延迟 99 秒）`).join("、")}；确认风险后可以勾选「跳过开始前的检查」再执行`;
            send({ type: "stepEnd", step: sid, ok: false, message });
            return fail("invalid", message);
          }
          for (const x of targets) {
            send({ type: "node", step: sid, node: x.connId, state: "running", message: null });
            send({ type: "line", step: sid, node: x.connId, stream: "out", text: `[${sid}] 在 ${x.address || conn(x).host} 上执行` });
            if (sid === "render") send({ type: "line", step: sid, node: x.connId, stream: "out", text: "管理员密码 ******" });
            if (req.params.IMAGE) send({ type: "line", step: sid, node: x.connId, stream: "out", text: `镜像改为 ${req.params.IMAGE}` });
            if (cmd.saves && conn(x).host.includes("pwfail")) {
              send({ type: "node", step: sid, node: x.connId, state: "failed", message: "旧密码登录不了" });
              const message = "脚本失败：用保存的旧密码登录不了，密码没有改";
              send({ type: "stepEnd", step: sid, ok: false, message });
              return fail("ssh", message);
            }
            if (conn(x).host.includes("boom")) {
              send({ type: "line", step: sid, node: x.connId, stream: "out", text: "正在检查端口…" });
              send({ type: "line", step: sid, node: x.connId, stream: "err", text: "端口 8123 已经被别的程序占着（nginx，进程 812）" });
              send({ type: "line", step: sid, node: x.connId, stream: "err", text: "没有改动任何东西" });
              const why = `脚本 remote/${sid}.sh 失败（退出码 1）`;
              send({ type: "node", step: sid, node: x.connId, state: "failed", message: why });
              const message = `「${step.label}」在 1 台节点上失败——${conn(x).name}：${why}`;
              send({ type: "stepEnd", step: sid, ok: false, message });
              return fail("ssh", message);
            }
            if (conn(x).host.includes("warn")) send({ type: "line", step: sid, node: x.connId, stream: "err", text: "[WARN] 内存不足 8GB" });
            // slow：这台节点一直做不完，直到被取消
            for (let t = 0; conn(x).host.includes("slow") && t < 1500; t++) {
              if (me.cancelled) {
                send({ type: "node", step: sid, node: x.connId, state: "failed", message: "已取消" });
                send({ type: "stepEnd", step: sid, ok: false, message: "已取消" });
                return fail("cancelled", "已取消");
              }
              await tick(10);
            }
            await tick();
            send({ type: "node", step: sid, node: x.connId, state: "ok", message: null });
          }
          send({ type: "stepEnd", step: sid, ok: true, message: null });
        }
        // 改成了才存：存到「哪个账号」对应的那个密码；留空就现生成一个
        if (cmd.saves) {
          const by = req.params[cmd.saves.by] || cmd.params.find((p) => p.key === cmd.saves.by)?.default;
          const target = cmd.saves.to[by];
          send({ type: "stepStart", step: "save-secret", label: "把新密码保存到这个部署", nodes: [] });
          ((db.deploySecrets ??= {})[d.id] ??= {})[target] = req.params[cmd.saves.param] || `generated-${Date.now()}`;
          send({ type: "stepEnd", step: "save-secret", ok: true, message: null });
        }
      } finally {
        delete db.deployRunning[d.id];
        const result = record.result ?? { status: "ok", error: null };
        const summary = { runId: req.runId, command: cmd.id, label: cmd.label, deployment: d.name, ...result, startedAt: record.startedAt, endedAt: Date.now(), nodes: runNodes.map((x) => ({ id: x.connId, name: (conn(x)?.name ?? x.connId) + (x.connId.includes("#") ? ` #${x.connId.split("#")[1]}` : ""), host: x.address || conn(x)?.host })), path: `/Users/test/Library/Application Support/com.qimen.app/deploy-runs/${d.id}/${record.startedAt}-${req.runId}.jsonl` };
        ((db.deployHistory ??= {})[d.id] ??= []).unshift({ summary, events: record.events, dropped: 0, capped: false });
        db.deployHistory[d.id].length = Math.min(db.deployHistory[d.id].length, 50);
      }
    },
    app_paths: () => ({ dataDir: "/Users/test/Library/Application Support/com.qimen.app", logDir: "/Users/test/Library/Logs/com.qimen.app", configDb: "/Users/test/Library/Application Support/com.qimen.app/qimen.db" }),

    // ---- 插件 ----
    "plugin:opener|reveal_item_in_dir": ({ paths }) => void (db.revealed = paths[0]),
    "plugin:path|resolve_directory": ({ directory }) => (directory === 7 ? "/Users/test/Downloads" : "/Users/test"),
    "plugin:dialog|save": ({ options }) => `/Users/test/Downloads/${(options?.defaultPath ?? "file").split("/").pop()}`,
    // 和真的一样：拼起来之后把 . 和 .. 化掉（.. 会退到上一级——所以服务器给的名字不能原样拿来拼）
    "plugin:path|join": ({ paths }) => {
      const whole = paths.join("/");
      const out = [];
      for (const seg of whole.split("/")) {
        if (seg === "" || seg === ".") continue;
        if (seg === "..") out.pop();
        else out.push(seg);
      }
      return (whole.startsWith("/") ? "/" : "") + out.join("/");
    },
    "plugin:path|dirname": ({ path }) => path.slice(0, path.lastIndexOf("/")) || "/",
    "plugin:dialog|open": ({ options }) =>
      db.nextOpenPath ? db.nextOpenPath : options?.directory ? "/Users/test/Downloads" : options?.multiple ? ["/Users/test/.ssh/id_ed25519", "/Users/test/b.txt"] : "/Users/test/.ssh/id_ed25519",
    // 窗口标题（跟着当前标签走）
    "plugin:window|set_title": ({ value }) => void (db.windowTitle = value),
    "plugin:event|listen": ({ event, handler }) => {
      if (!listeners.has(event)) listeners.set(event, new Set());
      listeners.get(event).add(handler);
      return handler;
    },
    "plugin:event|unlisten": ({ event, eventId }) => void listeners.get(event)?.delete(eventId),
    "plugin:clipboard-manager|read_text": () => db.clipboard ?? "",
    "plugin:clipboard-manager|write_text": ({ text }) => (db.clipboardFail ? err("internal", "剪贴板不可用") : void (db.clipboard = text)),
  };
  // 测试用：模拟从系统拖入文件。按类型发到 Tauri 的四条独立事件上（见 @tauri-apps/api 的 TauriEvent）
  db.sessionIds = [];
  const DRAG_EVENT = { enter: "tauri://drag-enter", over: "tauri://drag-over", drop: "tauri://drag-drop", leave: "tauri://drag-leave" };
  window.__QIMEN_DRAG__ = ({ type, ...payload }) => emit(DRAG_EVENT[type] ?? "tauri://drag-over", payload);
  db.dropLatest = () => {
    const sid = db.sessionIds[db.sessionIds.length - 1];
    sessions.delete(sid);
    emit(`ssh://session/${sid}`, { type: "closed", reason: "disconnected", message: "连接已断开" });
  };
  // 测试用：模拟后端发来一个事件（比如 macOS 应用菜单里点了「设置…」）
  db.emitEvent = emit;
  window.__QIMEN_MOCK__ = db;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback: (cb) => {
      const cid = cbSeq++;
      callbacks.set(cid, cb);
      return cid;
    },
    unregisterCallback: (cid) => callbacks.delete(cid),
    invoke: async (cmd, args) => {
      const h = handlers[cmd];
      if (!h) return err("internal", `mock 未实现命令 ${cmd}`);
      if (db.dbLost && /^db_/.test(cmd) && !["db_connect", "db_close", "db_cancel", "db_transfer_cancel", "db_history", "db_history_clear", "db_favorites", "db_favorite_save", "db_favorite_delete"].includes(cmd)) {
        // 用户的 SQL：错误在结果里（带「连接断了」的记号）；其余命令直接报错
        if (cmd === "db_query") return [{ statement: args?.sql ?? "", columns: [], rows: [], truncated: false, affected: null, elapsedMs: 0, error: "连接被对方中断", lost: true }];
        return err("ssh", "连接被对方中断");
      }
      // db.redisDown：Redis 的连接断了（经 SSH 隧道、隧道没了的那种：不重新连接就一直不通）
      if (db.redisDown && /^redis_/.test(cmd) && !["redis_connect", "redis_close", "redis_decode", "redis_unsubscribe"].includes(cmd)) return err("ssh", "连接被对方中断");
      // Channel 参数按 Tauri 的序列化方式转成 "__CHANNEL__:id"
      const a = { ...(args || {}) };
      for (const [k, v] of Object.entries(a)) if (v && typeof v === "object" && "toJSON" in v && v.id) a[k] = v.toJSON();
      const r = await h(a);
      if (/connection|group|backup|import/.test(cmd)) persist();
      return r;
    },
  };
})();
