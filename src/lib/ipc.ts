// 与 src-tauri/src/model.rs、commands.rs 一一对应的类型化 IPC 封装。
import { Channel, invoke } from "@tauri-apps/api/core";

export type ConnectionKind =
  | "ssh"
  | "redis"
  | "mysql"
  | "postgres"
  | "sqlite"
  | "sql_server"
  | "kingbase"
  | "click_house"
  | "mongo_db"
  | "oracle"
  | "dameng"
  | "custom_jdbc";

export type Env = "local" | "test" | "prod";
export type DriverMode = "native" | "jdbc";
export type SecretField = "password" | "private_key" | "passphrase";

export interface Group {
  id: string;
  parentId: string | null;
  name: string;
  sort: number;
}

export interface Connection {
  id: string;
  groupId: string | null;
  kind: ConnectionKind;
  name: string;
  host: string;
  port: number | null;
  username: string;
  env: Env;
  driverMode: DriverMode;
  tunnelId: string | null;
  options: Record<string, unknown>;
  sort: number;
  createdAt: number;
  updatedAt: number;
  savedSecrets: SecretField[];
  /** 部署服务器绑定的项目名（在部署页面里配置，只在那个项目的部署里能选到，不出现在连接树里）；null = 普通连接 */
  deployProject: string | null;
}

export type ConnectionInput = Pick<
  Connection,
  "groupId" | "kind" | "name" | "host" | "port" | "username" | "env" | "driverMode" | "tunnelId" | "options" | "deployProject"
>;

export interface Tree {
  groups: Group[];
  connections: Connection[];
}

/** 后端 AppError 的序列化形式 */
export interface AppError {
  code: string;
  message: string;
}

export function errorMessage(e: unknown): string {
  if (e && typeof e === "object" && "message" in e) return String((e as AppError).message);
  return String(e);
}

/**
 * 这个错误是不是「和数据库服务器的连接断了」：后端把传输层的错误（被对方中断、连接已断开…）
 * 都归在 ssh 这个 code 下；会话已经不在了是 not_found
 */
export function isConnectionLost(e: unknown): boolean {
  if (!e || typeof e !== "object") return false;
  const { code, message } = e as Partial<AppError>;
  return code === "ssh" || (code === "not_found" && String(message ?? "").includes("尚未建立"));
}

export const api = {
  listTree: () => invoke<Tree>("list_tree"),
  createGroup: (name: string, parentId: string | null) => invoke<Group>("create_group", { name, parentId }),
  renameGroup: (id: string, name: string) => invoke<void>("rename_group", { id, name }),
  moveGroup: (id: string, parentId: string | null) => invoke<void>("move_group", { id, parentId }),
  deleteGroup: (id: string) => invoke<void>("delete_group", { id }),
  createConnection: (input: ConnectionInput) => invoke<Connection>("create_connection", { input }),
  updateConnection: (id: string, input: ConnectionInput) => invoke<Connection>("update_connection", { id, input }),
  moveConnection: (id: string, groupId: string | null) => invoke<void>("move_connection", { id, groupId }),
  deleteConnection: (id: string) => invoke<void>("delete_connection", { id }),
  /** 撤销删除：把刚删掉的连接（连同密码和收藏的查询）原样放回去 */
  undoDeleteConnection: (id: string) => invoke<void>("undo_delete_connection", { id }),
  /** value 为 null 表示清除已保存的值 */
  setSecret: (connId: string, field: SecretField, value: string | null) =>
    invoke<void>("set_secret", { connId, field, value }),
  /** 用对话框里还没保存的设置真连一次；没填的密码在后端用已保存的那份 */
  testConnection: (args: {
    testId: string;
    editingId: string | null;
    input: ConnectionInput;
    password: string | null;
    passphrase: string | null;
    cleared: SecretField[];
  }) => invoke<{ message: string; elapsedMs: number }>("connection_test", args),
  appPaths: () => invoke<{ dataDir: string; logDir: string; configDb: string }>("app_paths"),
};

// ---------- SSH ----------

export type OpenTarget =
  | { type: "saved"; connId: string }
  | { type: "adhoc"; host: string; port: number | null; username: string };

export type CloseReason = "exited" | "disconnected" | "closed" | "failed";

export interface ForwardSpec {
  bindHost: string;
  bindPort: number;
  remoteHost: string;
  remotePort: number;
}

export interface ForwardStatus {
  label: string;
  localPort: number | null;
  error: string | null;
  /** local / remote / socks */
  kind: "local" | "remote" | "socks";
  /** 远程转发：服务器上实际监听的端口 */
  serverPort?: number | null;
}

/** 远程转发：在服务器上监听，转到本机 */
export interface RemoteForwardSpec {
  bindHost: string;
  /** 0 = 服务器分配 */
  bindPort: number;
  localHost: string;
  localPort: number;
}

/** 动态转发（SOCKS5） */
export interface SocksSpec {
  bindHost: string;
  /** 0 = 随机分配 */
  bindPort: number;
}

export type SessionEvent =
  | { type: "progress"; message: string }
  | { type: "connected"; route: string; banner: string | null }
  | { type: "forwards"; items: ForwardStatus[] }
  | { type: "closed"; reason: CloseReason; message: string; /** 连接 / 登录没成时错误是哪一类（和命令报错的 code 同一套） */ code?: string };

export interface KiPrompt {
  text: string;
  echo: boolean;
}

export type Prompt =
  | {
      type: "hostKey";
      host: string;
      port: number;
      algorithm: string;
      fingerprint: string;
      status: "unknown" | "changed" | "revoked";
      oldFingerprint: string | null;
    }
  | { type: "password"; host: string; username: string; retry: boolean }
  | { type: "passphrase"; keyPath: string; retry: boolean }
  | { type: "sudo"; host: string; username: string; retry: boolean }
  | {
      type: "keyboardInteractive";
      host: string;
      username: string;
      name: string;
      instructions: string;
      prompts: KiPrompt[];
    }
  | { type: "zmodemReceive"; fileName: string; size: number; defaultDir: string }
  | { type: "zmodemSend" };

export interface PromptEvent {
  id: string;
  sessionId: string;
  prompt: Prompt;
}

export type Answer =
  | { type: "accept"; save: boolean }
  | { type: "text"; value: string; remember: boolean }
  | { type: "texts"; values: string[] }
  | { type: "cancel" };

export const sshApi = {
  /** output 收到的是服务器输出（已转为 UTF-8）的原始字节 */
  open: (sessionId: string, target: OpenTarget, cols: number, rows: number, output: Channel<ArrayBuffer>) =>
    invoke<void>("ssh_open", { sessionId, target, cols, rows, output }),
  write: (sessionId: string, data: string) => invoke<void>("ssh_write", { sessionId, data }),
  resize: (sessionId: string, cols: number, rows: number) => invoke<void>("ssh_resize", { sessionId, cols, rows }),
  ack: (sessionId: string, bytes: number) => invoke<void>("ssh_ack", { sessionId, bytes }),
  close: (sessionId: string) => invoke<void>("ssh_close", { sessionId }),
  answer: (promptId: string, answer: Answer) => invoke<boolean>("ssh_answer", { promptId, answer }),
};

// ---------- 命令片段 ----------

export interface Snippet {
  id: number;
  name: string;
  content: string;
  updatedAt: number;
}

export const snippetApi = {
  list: () => invoke<Snippet[]>("snippet_list"),
  /** id 为 null = 新建 */
  save: (id: number | null, name: string, content: string) => invoke<Snippet>("snippet_save", { id, name, content }),
  remove: (id: number) => invoke<void>("snippet_delete", { id }),
};

// ---------- SFTP ----------

export interface SftpEntry {
  name: string;
  path: string;
  kind: "dir" | "file" | "symlink" | "other";
  size: number;
  mtime: number | null;
  mode: number;
  owner: string | null;
  group: string | null;
  linkTarget: string | null;
  linkIsDir: boolean;
}

export interface SftpListing {
  path: string;
  entries: SftpEntry[];
}

export type TransferDirection = "upload" | "download";
export type OnExists = "overwrite" | "skip" | "rename" | "resume";

/** 传文件夹时没传成的一项（名字是相对传的那个文件夹的路径） */
export interface TransferFailure {
  name: string;
  message: string;
}

export type TransferEvent =
  | { type: "start"; totalBytes: number; totalFiles: number }
  | { type: "progress"; transferred: number; totalBytes: number; current: string; filesDone: number }
  | {
      type: "done";
      transferred: number;
      filesDone: number;
      filesSkipped: number;
      /** 传文件夹时没传成的有几个（别的照传了）；failed 里是其中前若干个和各自的原因 */
      filesFailed?: number;
      failed?: TransferFailure[];
      /** 没有照原样传的地方（没跟进去的链接、跳过的特殊文件） */
      notes?: string[];
    }
  | { type: "error"; message: string; transferred: number }
  | { type: "cancelled"; transferred: number };

export const sftpApi = {
  home: (sessionId: string) => invoke<string>("sftp_home", { sessionId }),
  list: (sessionId: string, path: string) => invoke<SftpListing>("sftp_list", { sessionId, path }),
  mkdir: (sessionId: string, path: string) => invoke<void>("sftp_mkdir", { sessionId, path }),
  rename: (sessionId: string, from: string, to: string) => invoke<void>("sftp_rename", { sessionId, from, to }),
  remove: (sessionId: string, path: string) => invoke<void>("sftp_remove", { sessionId, path }),
  chmod: (sessionId: string, path: string, mode: number) => invoke<void>("sftp_chmod", { sessionId, path, mode }),
  transfer: (
    sessionId: string,
    transferId: string,
    direction: TransferDirection,
    local: string,
    remote: string,
    onExists: OnExists,
    progress: Channel<TransferEvent>,
  ) => invoke<void>("sftp_transfer", { sessionId, transferId, direction, local, remote, onExists, progress }),
  cancel: (transferId: string) => invoke<boolean>("sftp_cancel", { transferId }),
  /** 查询终端 shell 当前目录；不支持时返回 null */
  detectCwd: (sessionId: string) => invoke<string | null>("ssh_detect_cwd", { sessionId }),
};

/** 服务器运行状态的一次采样（原始计数；使用率、速率由前端拿相邻两次去算）。取不到的项是 null */
export interface MonitorSample {
  os: string;
  kernel: string;
  hostname: string;
  cores: number | null;
  cpuTotal: number | null;
  cpuIdle: number | null;
  load1: number | null;
  memTotalKb: number | null;
  memAvailKb: number | null;
  swapTotalKb: number | null;
  swapFreeKb: number | null;
  uptimeSecs: number | null;
  netRx: number | null;
  netTx: number | null;
  disks: { mount: string; totalKb: number; usedKb: number }[];
  users: number | null;
  /** 硬盘用量读不出来：df 一直不回来（多半是挂着的网络盘断了）。这时 disks 是空的 */
  diskStuck?: boolean;
  /** 这一次是等到时限才回来的（服务器上的脚本卡住了）：隔久一点再取下一次 */
  timedOut?: boolean;
  atMs: number;
}

export const monitorApi = {
  /** 另开通道执行一段固定的只读脚本，不碰用户的 shell */
  sample: (sessionId: string) => invoke<MonitorSample>("ssh_monitor", { sessionId }),
};

// ---------- 导入 ----------

export type ImportSource = "ssh_config" | "xshell" | "moba_xterm" | "navicat" | "dbeaver" | "data_grip";

/** 数据库连接内嵌的 SSH 隧道（Navicat / DBeaver） */
export interface ImportSshTunnel {
  host: string;
  port: number;
  username: string;
  auth: "password" | "key" | "agent";
  keyPath: string | null;
}

export interface ImportItem {
  name: string;
  kind: ConnectionKind;
  host: string;
  port: number;
  username: string;
  auth: "password" | "key" | "agent" | "interactive" | "unknown";
  keyPath: string | null;
  folder: string[];
  jump: string | null;
  note: string | null;
  /** 类型专有选项（database / filePath / db / tls …） */
  options: Record<string, unknown>;
  env: Env | null;
  ssh: ImportSshTunnel | null;
}

export interface ImportPreview {
  items: ImportItem[];
  skipped: string[];
}

export interface ImportResult {
  created: number;
  groupsCreated: number;
  tunnelsCreated: number;
  unresolvedJumps: string[];
}

export const importApi = {
  scan: (source: ImportSource, path: string | null) => invoke<ImportPreview>("import_scan", { source, path }),
  apply: (items: ImportItem[], groupId: string | null) => invoke<ImportResult>("import_apply", { items, groupId }),
};

// ---------- 备份 ----------

export interface BackupSummary {
  groups: number;
  connections: number;
  deployments: number;
  favorites: number;
  snippets: number;
  /** 连接的凭据 + 部署保存的密码，合计 */
  secrets: number;
  /** 带没带烧录的设置和记录（v3 起） */
  flash?: boolean;
  createdAt: number;
}

/** 导出范围：一个分组（recursive = 连同子分组）或一个部署项目（连同子项目） */
export type BackupScope = { kind: "group"; id: string; recursive: boolean } | { kind: "project"; id: string };

export interface RestoreResult {
  groupsCreated: number;
  connectionsCreated: number;
  connectionsUpdated: number;
  deploymentsCreated: number;
  deploymentsUpdated: number;
  /** 因为和本机已有的部署重名而改了名的：新名字 */
  deploymentsRenamed: string[];
  /** 新增或覆盖的查询收藏 / 命令片段 */
  favoritesRestored: number;
  snippetsRestored: number;
  skipped: number;
  secretsRestored: number;
  /** 新建的部署项目（分组 / 项目导出的文件里带的） */
  deployProjectsCreated?: number;
  /** 备份里的烧录设置和记录，前端自己放回 localStorage */
  flash?: unknown;
}

/** 备份怎么加密：口令（换电脑也能恢复）、本机钥匙串（不用口令，只能在这台电脑上恢复）、不加密（谁拿到文件都能看） */
export type BackupLockMode = "password" | "keychain" | "plain";

export const backupApi = {
  /** scope 不给 = 全部；给了只导出一个分组（可带子分组）或一个部署项目。mode 不给时按 password 有没有填 */
  export: (path: string, password: string, flash: Record<string, string> | null = null, scope: BackupScope | null = null, mode?: BackupLockMode) =>
    invoke<BackupSummary>("backup_export", { path, password, flash, scope, mode }),
  inspect: (path: string, password: string) => invoke<BackupSummary>("backup_inspect", { path, password }),
  restore: (path: string, password: string, conflict: "skip" | "overwrite") =>
    invoke<RestoreResult>("backup_restore", { path, password, conflict }),
  autoStatus: () => invoke<AutoBackupStatus>("backup_auto_status"),
  /** 备份文件夹里自动写的备份（新的在前）。会读用户的文件夹（默认在「文稿」里）——只在要看、或刚备份完时调，打开设置时不调 */
  autoFiles: () => invoke<AutoBackupFile[]>("backup_auto_files"),
  /** password 有值才换口令；null = 口令不变 */
  autoSave: (settings: AutoBackupSettings, password: string | null) => invoke<AutoBackupStatus>("backup_auto_save", { settings, password }),
  /** force = false：没开 / 没到时间直接返回 */
  autoRun: (flash: Record<string, string> | null, force: boolean) => invoke<AutoBackupOutcome>("backup_auto_run", { flash, force }),
};

export interface AutoBackupSettings {
  enabled: boolean;
  /** 老字段：mode === "password" */
  usePassword: boolean;
  /** 怎么加密：password / keychain（不设口令，只能在这台电脑上恢复）/ plain（不加密） */
  mode: BackupLockMode;
  /** 空 = 默认文件夹（文稿/Qimen备份） */
  dir: string;
  intervalHours: number;
  keep: number;
}

export interface AutoBackupFile {
  name: string;
  path: string;
  size: number;
  modifiedAt: number;
}

export interface AutoBackupStatus extends AutoBackupSettings {
  defaultDir: string;
  hasPassword: boolean;
  lastCheckedAt: number | null;
  lastAt: number | null;
  lastFile: string | null;
  lastError: string | null;
  lastNote: string | null;
}

export interface AutoBackupOutcome {
  kind: "disabled" | "notDue" | "written" | "unchanged" | "empty";
  file: string | null;
  summary: BackupSummary | null;
  message: string;
}

// ---------------- Redis（M2） ----------------

export interface RedisInfo {
  version: string;
  dbSize: number;
  db: number;
  viaTunnel: boolean;
  /** 生产环境：危险操作需二次确认 */
  protected: boolean;
  mode: "standalone" | "sentinel" | "cluster";
  /** 实际读写的数据节点：单机 1 个；哨兵是当前主节点；集群是全部主节点 */
  nodes: string[];
}

/** 一个值的原样：普通字符串，或不是合法 UTF-8 的二进制 */
export type RedisRawValue = string | { $binaryHex: string };

export interface RedisDecoded {
  /** 依次做了什么，如 ["gzip", "MsgPack"]；为空表示就是普通文本 */
  steps: string[];
  text: string;
  kind: "json" | "text" | "hex" | "java";
  bytes: number;
  note: string | null;
}

export interface RedisPubSubMsg {
  channel: string;
  pattern: string | null;
  payload: RedisRawValue;
  timeMs: number;
}

export interface RedisPubSubBatch {
  subId: string;
  messages: RedisPubSubMsg[];
  dropped: number;
  /** 订阅结束的原因（连接断开）；进行中为 null */
  closed: string | null;
}

export interface RedisNodeInfo {
  node: string;
  /** 这个节点没取到时的原因 */
  error: string | null;
  sections: { name: string; items: [string, string][] }[];
}

export interface RedisSlowEntry {
  node: string;
  id: number;
  /** Unix 秒 */
  time: number;
  micros: number;
  command: string;
  client: string | null;
  clientName: string | null;
}

export interface RedisSlowLog {
  entries: RedisSlowEntry[];
  total: number | null;
  /** 负数 = 慢日志已关闭；null = 读不到 */
  thresholdMicros: number | null;
  errors: string[];
}

/** 键名都是「编号」：是文本的就是键名本身，不是文本的见 features/redis/keyName.ts（显示用 displayKey） */
export interface RedisScanPage {
  /** 0 表示本轮扫描结束 */
  cursor: number;
  keys: string[];
}

export interface RedisKeyInfo {
  kind: string;
  /** -1 永不过期 */
  ttl: number;
  encoding: string | null;
  len: number | null;
  /** MEMORY USAGE 字节数；不支持时为 null */
  memory: number | null;
}

export interface RedisKeyValue {
  type: string;
  ttl: number;
  /** 元素总数（string 为 null） */
  total: number | null;
  /** 只取了前 1000 条 */
  truncated: boolean;
  /** 后端按类型返回：string 为字符串；hash 为 [字段, 值, …] 或 {字段: 值}；list/set 为数组；zset 为 [成员, 分数, …]；stream 为嵌套数组 */
  value: unknown;
  /** List：value 里第一项的下标（从头取是 0；从尾巴取时是「总数 − 取了几项」） */
  offset?: number;
}

export type RedisNewKind = "string" | "hash" | "list" | "set" | "zset";

export const redisApi = {
  connect: (connId: string) => invoke<RedisInfo>("redis_connect", { connId }),
  close: (connId: string) => invoke<void>("redis_close", { connId }),
  select: (connId: string, db: number) => invoke<void>("redis_select", { connId, db }),
  dbsize: (connId: string) => invoke<number>("redis_dbsize", { connId }),
  /** 各库里有多少个键（INFO keyspace；空的库不在里面，集群是各主节点加起来的）。INFO 被禁用时会失败 */
  keyspace: (connId: string) => invoke<{ db: number; keys: number }[]>("redis_keyspace", { connId }),
  scan: (connId: string, cursor: number, pattern: string, count = 500) =>
    invoke<RedisScanPage>("redis_scan", { connId, cursor, pattern, count }),
  keyInfo: (connId: string, key: string) => invoke<RedisKeyInfo>("redis_key_info", { connId, key }),
  /**
   * limit：集合类最多取多少项（默认 1000；界面上点「再多显示一些」时调大，后端最多给 2 万）；
   * reverse：只对 ZSet 有用，分数从高到低；tail：只对 List 有用，取最后的那一批（value 仍然按列表里的先后，offset 是第一项的下标）
   */
  keyValue: (connId: string, key: string, filter: string | null = null, limit: number | null = null, reverse = false, tail = false) =>
    invoke<RedisKeyValue>("redis_key_value", { connId, key, filter, limit, reverse, tail }),
  keyCreate: (connId: string, key: string, kind: RedisNewKind, value: unknown, ttl: number | null) =>
    invoke<void>("redis_key_create", { connId, key, kind, value, ttl }),
  keysPreview: (connId: string, pattern: string, limit = 500) =>
    invoke<{ keys: string[]; more: boolean }>("redis_keys_preview", { connId, pattern, limit }),
  /** group：撤销用的组号（删之前后端会拍一份快照，同一次删除的几批放一起恢复） */
  keysDelete: (connId: string, keys: string[], group?: string) => invoke<number>("redis_keys_delete", { connId, keys, group: group ?? null }),
  keyDelete: (connId: string, key: string, group?: string) => invoke<number>("redis_key_delete", { connId, key, group: group ?? null }),
  /** 撤销删除：恢复这一组记下的键；返回恢复了几个、这一组记下了几个 */
  undoDelete: (connId: string, group: string) => invoke<{ restored: number; total: number }>("redis_undo_delete", { connId, group }),
  keyRename: (connId: string, key: string, newKey: string) => invoke<void>("redis_key_rename", { connId, key, newKey }),
  keyExpire: (connId: string, key: string, ttl: number | null) => invoke<void>("redis_key_expire", { connId, key, ttl }),
  /** keepTtl：过期时间原样留着（只改了值）；否则按 ttl 重设（null = 永久） */
  stringSet: (connId: string, key: string, value: string, ttl: number | null, keepTtl = false) =>
    invoke<void>("redis_string_set", { connId, key, value, ttl, keepTtl }),
  /** 下面几条里的 field / member 和键名一样是编号（features/redis/keyName.ts 的 idOfName）：不是文本的名字也能原样送回去 */
  hashSet: (connId: string, key: string, field: string, value: string) =>
    invoke<void>("redis_hash_set", { connId, key, field, value }),
  hashDel: (connId: string, key: string, field: string) => invoke<void>("redis_hash_del", { connId, key, field }),
  listPush: (connId: string, key: string, value: string, left: boolean) =>
    invoke<void>("redis_list_push", { connId, key, value, left }),
  listSet: (connId: string, key: string, index: number, value: string) =>
    invoke<void>("redis_list_set", { connId, key, index, value }),
  listRemove: (connId: string, key: string, index: number) => invoke<void>("redis_list_remove", { connId, key, index }),
  setAdd: (connId: string, key: string, member: string) => invoke<void>("redis_set_add", { connId, key, member }),
  setRemove: (connId: string, key: string, member: string) => invoke<void>("redis_set_remove", { connId, key, member }),
  zsetAdd: (connId: string, key: string, member: string, score: number) =>
    invoke<void>("redis_zset_add", { connId, key, member, score }),
  zsetRemove: (connId: string, key: string, member: string) => invoke<void>("redis_zset_remove", { connId, key, member }),
  exec: (connId: string, line: string, confirmed = false) => invoke<unknown>("redis_exec", { connId, line, confirmed }),
  /**
   * 保活 / 探测：发一个 PING。回来的是现在读写的节点（哨兵切了主节点之后会变）；
   * null = 连接正忙、这次没问。失败且 isConnectionLost = 连接已经断了
   */
  ping: (connId: string) => invoke<string[] | null>("redis_ping", { connId }),
  /** 解码一个值（纯计算，不访问服务器）：auto / json / msgpack / gzip / java / text / hex */
  decode: (data: RedisRawValue, format = "auto") => invoke<RedisDecoded>("redis_decode", { data, format }),
  /** 开始订阅；消息经事件 `redis://pubsub` 一批一批送来。同一个 subId 再订阅会替换原来的 */
  subscribe: (connId: string, subId: string, channels: string[], patterns: string[]) => invoke<void>("redis_subscribe", { connId, subId, channels, patterns }),
  unsubscribe: (subId: string) => invoke<boolean>("redis_unsubscribe", { subId }),
  /** 返回收到消息的订阅者个数 */
  publish: (connId: string, channel: string, message: string) => invoke<number>("redis_publish", { connId, channel, message }),
  /** 每个数据节点的 INFO */
  info: (connId: string) => invoke<RedisNodeInfo[]>("redis_info", { connId }),
  slowlog: (connId: string, count = 128) => invoke<RedisSlowLog>("redis_slowlog", { connId, count }),
  slowlogReset: (connId: string, confirmed = false) => invoke<void>("redis_slowlog_reset", { connId, confirmed }),
};

// ---------------- 数据库（M3） ----------------

export interface DbServerInfo {
  product: string;
  version: string;
  currentSchema: string | null;
  viaTunnel: boolean;
  protected: boolean;
  readOnly: boolean;
  /** MySQL 的会话开着 NO_BACKSLASH_ESCAPES（引号里的反斜杠不是转义）：拆语句时要照这个规矩 */
  noBackslashEscapes?: boolean;
}

/** 会话此刻的状态（只有 MySQL 有的问） */
export interface DbSessionState {
  /** 连接现在在哪个库里（MySQL 没有「不在任何库里」的切法：别的页面用过哪个库，它就还在哪个库里） */
  database: string | null;
  noBackslashEscapes: boolean;
}

export interface DbSchema {
  name: string;
  isSystem: boolean;
}

export interface DbTable {
  name: string;
  kind: "table" | "view";
  rows: number | null;
  sizeBytes: number | null;
  engine: string | null;
  comment: string | null;
}

export interface DbColumnInfo {
  name: string;
  typeName: string;
  nullable: boolean;
  default: string | null;
  key: string | null;
  extra: string | null;
  comment: string | null;
}

export interface DbIndex {
  name: string;
  columns: string[];
  unique: boolean;
  kind: string;
}

export interface DbColumn {
  name: string;
  typeName: string;
  numeric: boolean;
}

/** 单元格：null / 字符串 / 数字 / 布尔 / 数组对象（ClickHouse）/ { $hex } 二进制 */
export type DbCell = null | string | number | boolean | unknown[] | { $hex: string } | Record<string, unknown>;

export interface DbResultSet {
  statement: string;
  columns: DbColumn[];
  rows: DbCell[][];
  truncated: boolean;
  affected: number | null;
  elapsedMs: number;
  error: string | null;
  /** 出错的原因是和服务器的连接断了 */
  lost?: boolean;
}

export interface DbTablePage {
  set: DbResultSet;
  total: number | null;
  sql: string;
}

export interface DbSort {
  column: string;
  desc: boolean;
}

export type DbFilterOp = "=" | "!=" | ">" | "<" | ">=" | "<=" | "like" | "notLike" | "isNull" | "isNotNull" | "in";

export interface DbFilter {
  column: string;
  op: DbFilterOp;
  value: string | null;
}

export interface DbHistoryItem {
  id: number;
  sql: string;
  ok: boolean;
  elapsedMs: number;
  rows: number | null;
  createdAt: number;
}

/** 这张表能不能在网格里改，以及用哪些列定位一行 */
export interface DbEditInfo {
  keyColumns: string[];
  canModify: boolean;
  canInsert: boolean;
  /** 提交是否在事务里（失败全部回滚） */
  transactional: boolean;
  reason: string | null;
}

export interface DbEditValue {
  column: string;
  value: DbCell;
}

export type DbRowEdit =
  | { op: "update"; key: DbEditValue[]; set: DbEditValue[] }
  | { op: "insert"; values: DbEditValue[] }
  | { op: "delete"; key: DbEditValue[] };

export interface DbEditOutcome {
  statements: string[];
  affected: number;
}

export interface DbFavorite {
  id: number;
  name: string;
  sql: string;
  updatedAt: number;
}

export interface DbColumnDef {
  name: string;
  typeName: string;
  nullable: boolean;
  /** 默认值表达式原文；null = 没有 */
  default: string | null;
  comment: string | null;
  primary?: boolean;
  autoIncrement?: boolean;
}

export type DbDesignOp =
  | { op: "addColumn"; column: DbColumnDef }
  | { op: "dropColumn"; name: string }
  | { op: "renameColumn"; name: string; to: string }
  /** 只带改了的项；comment 为空字符串表示清空注释 */
  | { op: "alterColumn"; name: string; typeName?: string; nullable?: boolean; default?: { kind: "set"; value: string } | { kind: "drop" }; comment?: string }
  | { op: "addIndex"; name: string; columns: string[]; unique: boolean }
  | { op: "dropIndex"; name: string };

export interface DbTableDef {
  name: string;
  comment: string | null;
  columns: DbColumnDef[];
  indexes: { name: string; columns: string[]; unique: boolean }[];
}

export type DbExportFormat = "csv" | "xlsx" | "sql";

export interface DbExportOptions {
  format: DbExportFormat;
  /** CSV：文件开头写 UTF-8 BOM */
  bom?: boolean;
  /** SQL：带建表语句 */
  includeDdl?: boolean;
}

export interface DbExportSummary {
  path: string;
  rows: number;
  bytes: number;
  elapsedMs: number;
  note: string | null;
}

/** 转储 SQL 文件的选项 */
export interface DbDumpOptions {
  /** all 结构和数据 / structure 仅结构 / data 仅数据 */
  content: "all" | "structure" | "data";
  /** 只转储这几张表 / 视图；不给 = 整个库（连同视图、存储过程、函数、触发器） */
  tables?: string[] | null;
  /** 建之前先写 DROP … IF EXISTS（默认 true） */
  dropFirst?: boolean;
  /** MySQL：去掉定义里的 DEFINER（默认 true） */
  stripDefiner?: boolean;
}

export interface DbDumpSummary {
  path: string;
  tables: number;
  views: number;
  /** 存储过程、函数、触发器、事件、序列、类型这些别的对象 */
  routines: number;
  rows: number;
  bytes: number;
  elapsedMs: number;
  /** 要让用户知道的事：哪些东西没有导出、为什么 */
  notes: string[];
}

export interface DbRunFileSummary {
  path: string;
  /** 执行成功的语句数 */
  statements: number;
  failed: number;
  affected: number;
  bytes: number;
  elapsedMs: number;
  /** 文件按什么编码读的 */
  encoding: string;
  /** 前若干条错误（最多 50 条，failed 是总数） */
  errors: { line: number; statement: string; message: string }[];
  /** 出错之后停下了，后面的语句没有执行 */
  stopped: boolean;
  cancelled: boolean;
  /** 结束时文件里开的事务还没提交：已经回滚，那个事务里的语句没有生效 */
  rolledBack: boolean;
  notes: string[];
}

/** 转储 / 运行 SQL 文件的进度（事件 `db://transfer`） */
export interface DbJobProgress {
  jobId: string;
  /** 转储：已经写出的行数；运行文件：已经执行成功的语句数 */
  rows: number;
  /** 转储：做完了几张表；运行文件：读到了文件的第几个字节 */
  done?: number;
  total?: number;
  /** 转储：正在处理的表 */
  label?: string | null;
}

export type DbNamespaceKind = "database" | "schema";

/** 「新建数据库」对话框要用的东西 */
export interface DbDatabaseOptions {
  /** 这个连接上能建什么（第一个是对象树上显示的那一层）；空 = 不能建（SQLite） */
  kinds: DbNamespaceKind[];
  charsets: { name: string; description: string; defaultCollation: string }[];
  collations: { name: string; charset: string }[];
  defaultCharset: string | null;
  defaultCollation: string | null;
}

export interface DbDatabaseDef {
  name: string;
  kind?: DbNamespaceKind | null;
  charset?: string | null;
  collation?: string | null;
}

/** 对一张表 / 视图做什么 */
export type DbTableOp = { type: "drop" } | { type: "truncate" } | { type: "rename"; to: string };

export interface DbCsvPreview {
  delimiter: string;
  encoding: string;
  headers: string[];
  rows: string[][];
  totalRows: number;
  /** 文件里有按这个编码解不出来的字节（预览里是 �）：不让导入，换一个编码 */
  garbled?: boolean;
}

export interface DbImportOptions {
  delimiter?: string | null;
  encoding?: string | null;
  header: boolean;
  /** 文件里第 i 列写进表的哪一列；null = 不导入 */
  mapping: (string | null)[];
  emptyAsNull: boolean;
}

export const dbApi = {
  connect: (connId: string) => invoke<DbServerInfo>("db_connect", { connId }),
  close: (connId: string) => invoke<void>("db_close", { connId }),
  schemas: (connId: string) => invoke<DbSchema[]>("db_schemas", { connId }),
  tables: (connId: string, schema: string) => invoke<DbTable[]>("db_tables", { connId, schema }),
  columns: (connId: string, schema: string, table: string) => invoke<DbColumnInfo[]>("db_columns", { connId, schema, table }),
  indexes: (connId: string, schema: string, table: string) => invoke<DbIndex[]>("db_indexes", { connId, schema, table }),
  ddl: (connId: string, schema: string, table: string) => invoke<string>("db_ddl", { connId, schema, table }),
  /** schema：这个查询页选的库 / 模式，语句就在它里面执行；不给 = 会话的当前库 */
  query: (connId: string, sql: string, limit: number | null = null, confirmed = false, schema: string | null = null) =>
    invoke<DbResultSet[]>("db_query", { connId, sql, schema, limit, confirmed }),
  /** 连接此刻在哪个库里、反斜杠是不是转义（MySQL；别的库一律是 null / false） */
  sessionState: (connId: string) => invoke<DbSessionState>("db_session_state", { connId }),
  /** 保活 / 探测：最轻的一次请求。失败且 isConnectionLost = 连接已经断了 */
  ping: (connId: string) => invoke<void>("db_ping", { connId }),
  tableRows: (
    connId: string,
    schema: string,
    table: string,
    opts: { sort?: DbSort | null; filters?: DbFilter[]; limit?: number; offset?: number; withCount?: boolean } = {},
  ) =>
    invoke<DbTablePage>("db_table_rows", {
      connId,
      schema,
      table,
      sort: opts.sort ?? null,
      filters: opts.filters ?? [],
      limit: opts.limit ?? 500,
      offset: opts.offset ?? 0,
      withCount: opts.withCount ?? true,
    }),
  editInfo: (connId: string, schema: string, table: string) => invoke<DbEditInfo>("db_edit_info", { connId, schema, table }),
  /** 只生成 SQL，不执行 */
  editPreview: (connId: string, schema: string, table: string, edits: DbRowEdit[]) => invoke<string[]>("db_edit_preview", { connId, schema, table, edits }),
  editApply: (connId: string, schema: string, table: string, edits: DbRowEdit[], confirmed = false) =>
    invoke<DbEditOutcome>("db_edit_apply", { connId, schema, table, edits, confirmed }),
  /** 表设计：只生成 SQL，不执行 */
  designPreview: (connId: string, schema: string, table: string, ops: DbDesignOp[]) => invoke<string[]>("db_design_preview", { connId, schema, table, ops }),
  designApply: (connId: string, schema: string, table: string, ops: DbDesignOp[], confirmed = false) => invoke<string[]>("db_design_apply", { connId, schema, table, ops, confirmed }),
  createTablePreview: (connId: string, schema: string, def: DbTableDef) => invoke<string[]>("db_create_table_preview", { connId, schema, def }),
  createTableApply: (connId: string, schema: string, def: DbTableDef, confirmed = false) => invoke<string[]>("db_create_table_apply", { connId, schema, def, confirmed }),
  /** 整表导出（按当前筛选和排序）；进度经事件 `db://transfer` 推送 */
  exportTable: (jobId: string, connId: string, schema: string, table: string, scope: { sort?: DbSort | null; filters?: DbFilter[] }, path: string, options: DbExportOptions) =>
    invoke<DbExportSummary>("db_export_table", { jobId, connId, schema, table, sort: scope.sort ?? null, filters: scope.filters ?? [], path, options }),
  /** 把手里的一份结果集写成文件 */
  exportRows: (connId: string, name: string, columns: DbColumn[], rows: DbCell[][], path: string, options: DbExportOptions) =>
    invoke<DbExportSummary>("db_export_rows", { connId, name, columns, rows, path, options }),
  importPreview: (path: string, options: { delimiter?: string | null; encoding?: string | null; header: boolean }) => invoke<DbCsvPreview>("db_import_preview", { path, options }),
  importCsv: (jobId: string, connId: string, schema: string, table: string, path: string, options: DbImportOptions, confirmed = false) =>
    invoke<{ rows: number; elapsedMs: number }>("db_import_csv", { jobId, connId, schema, table, path, options, confirmed }),
  transferCancel: (jobId: string) => invoke<boolean>("db_transfer_cancel", { jobId }),
  /** 转储 SQL 文件：整个库，或 options.tables 点名的几张表；进度经事件 `db://transfer` 推送 */
  dump: (jobId: string, connId: string, schema: string, path: string, options: DbDumpOptions) => invoke<DbDumpSummary>("db_dump", { jobId, connId, schema, path, options }),
  /** 运行 SQL 文件。语句出错不抛异常：看返回的 errors / stopped */
  runSqlFile: (jobId: string, connId: string, path: string, options: { schema?: string | null; continueOnError?: boolean }, confirmed = false) =>
    invoke<DbRunFileSummary>("db_run_sql_file", { jobId, connId, path, options, confirmed }),
  databaseOptions: (connId: string) => invoke<DbDatabaseOptions>("db_database_options", { connId }),
  /** 只生成 SQL，不执行 */
  databaseCreatePreview: (connId: string, def: DbDatabaseDef) => invoke<string[]>("db_database_create_preview", { connId, def }),
  databaseCreate: (connId: string, def: DbDatabaseDef) => invoke<string[]>("db_database_create", { connId, def }),
  databaseDropPreview: (connId: string, name: string) => invoke<string[]>("db_database_drop_preview", { connId, name }),
  /** typed：用户照着名字又输了一遍的内容，和 name 不一样后端不删 */
  databaseDrop: (connId: string, name: string, typed: string) => invoke<string[]>("db_database_drop", { connId, name, typed }),
  tableOpPreview: (connId: string, schema: string, table: string, op: DbTableOp) => invoke<string[]>("db_table_op_preview", { connId, schema, table, op }),
  tableOp: (connId: string, schema: string, table: string, op: DbTableOp, confirmed = false) => invoke<string[]>("db_table_op", { connId, schema, table, op, confirmed }),
  cancel: (connId: string) => invoke<boolean>("db_cancel", { connId }),
  history: (connId: string, limit = 100) => invoke<DbHistoryItem[]>("db_history", { connId, limit }),
  historyClear: (connId: string) => invoke<void>("db_history_clear", { connId }),
  favorites: (connId: string) => invoke<DbFavorite[]>("db_favorites", { connId }),
  /** overwrite=false 时同名已存在会报错 */
  favoriteSave: (connId: string, name: string, sql: string, overwrite = false) => invoke<DbFavorite>("db_favorite_save", { connId, name, sql, overwrite }),
  favoriteDelete: (connId: string, id: number) => invoke<void>("db_favorite_delete", { connId, id }),
};

// ---------------- 部署编排（M3.5） ----------------

/** file：这台电脑上的一个文件（保存的是路径），执行时由引擎传到服务器上 */
/** multi：从 options 里勾几个；值是勾中的那几个、用空格隔开 */
export type DeployParamKind = "string" | "int" | "bool" | "password" | "enum" | "multi" | "text" | "file";

/** 部署里这项参数现在算什么值：保存的（作废的旧默认值不算）> 清单里的默认值 > 空。和后端 `resolve_params_without` 是同一套规则 */
export function deployParamValue(p: DeployParam | undefined, saved: Record<string, string>, key: string): string {
  const v = saved[key];
  if (v !== undefined && !(p?.retired ?? []).includes(v)) return v;
  return p?.default ?? (p?.type === "bool" ? "false" : "");
}

export interface DeployParam {
  key: string;
  label: string;
  type: DeployParamKind;
  default: string | null;
  required: boolean;
  pattern: string | null;
  min: number | null;
  max: number | null;
  options: string[];
  /**
   * 每个选项给人看的名字（和 options 一一对应；没写就直接显示选项的值）。
   * multi 类型里名字写成空的 = 旧写法 / 别名：这个值照样认，但界面上不单独列出来（已经勾着的才显示，好让人去掉）
   */
  optionLabels?: string[];
  group: string | null;
  hint: string | null;
  /** 留空时自动生成一次（如 password:24） */
  generate: string | null;
  /** 只在这些部署方式下用得着（别的方式下表单里不显示）；空 = 都用 */
  layouts: string[];
  /** 只在别的参数取这几个值时显示（showWhen）；值照样保存 */
  showWhen?: Record<string, string[]>;
  /** 可选的值到服务器上去问（只有命令自己的参数会有）：界面用 `deployApi.paramOptions` 取 */
  optionsFrom?: string | null;
  /** 作废的旧默认值：部署里存的正好是其中一个时，当作没填、用现在的默认值 */
  retired?: string[];
}

/** 服务器上问来的一个可选值 */
export interface DeployParamOption {
  value: string;
  label: string;
  /** 几台服务器一起做时：哪几台上没有这个值（有的话不让选） */
  missing?: string[];
}

/** 「按顺序做一遍」：几条命令排好先后，用户勾选要做哪些 */
export interface DeployPlan {
  id: string;
  label: string;
  hint: string | null;
  commands: string[];
  /** 默认勾上的 */
  default: string[];
}

export interface DeployRoleField {
  key: string;
  label: string;
  type: "string" | "int";
  required: boolean;
  unique: boolean;
}

export interface DeployRole {
  id: string;
  label: string;
  min: number;
  max: number | null;
  odd: boolean;
  fields: DeployRoleField[];
}

export interface DeployStep {
  id: string;
  label: string;
  on: string[];
  mode: "serial" | "parallel" | "rolling";
  precheck: string | null;
}

export interface DeployCommand {
  id: string;
  label: string;
  /** 界面上归到哪一组（只是把按钮分组摆放） */
  group?: string | null;
  steps: string[];
  hint: string | null;
  danger: boolean;
  confirm: string | null;
  /** 做完之后还有一步要用户做：界面上常驻一条提醒，直到那一步做成 */
  followUp?: DeployFollowUp | null;
  /** 这条命令是另一条的「下一步 / 反过来做」：紧挨着那条、框在一起显示 */
  after?: string | null;
  /** 和 after 那条是什么关系：不写 = 下一步；reverse = 反过来做；also = 同一件事的另一种做法 */
  pair?: "reverse" | "also" | null;
  /** 这条命令用到的全局参数：点命令时摆出来（带着部署里保存的值），执行时存回部署 */
  uses?: string[];
  /** `uses` 里至少要填一项的那几个：都空着就不执行 */
  needs?: string[];
  /** 只在这几种部署方式下有这条命令（不写 = 都有） */
  layouts?: string[];
  /** 只在全局参数取这几个值时才能执行（如「发布网站文件」只给静态网站）：别的值时按钮是灰的、写明原因，后端也不执行 */
  onlyWhen?: Record<string, string[]>;
  /** 不满足 onlyWhen 时告诉用户该怎么办 */
  onlyWhenHint?: string | null;
  /** 「修改账号密码」这类命令：服务里改成了之后，后端把新密码（命令的参数 `param`）存成部署的密码 `to[<参数 by 的值>]` */
  saves?: { param: string; by: string; to: Record<string, string>; after?: string | null } | null;
  params: DeployParam[];
}

export interface DeployFollowUp {
  /** 接下来要做的那条命令；没有 = 只是提醒去做一件 Qimen 之外的事（比如改连接设置） */
  command?: string | null;
  text: string;
  /** 要在多少秒之内做（服务器到点会自动撤销）；没有 = 不限时 */
  within?: number | null;
  /** 超时之后提醒换成这句话 */
  expired?: string | null;
  /** 只有这次执行的输出里出现了这段文字才提醒 */
  ifOutput?: string | null;
  /** 这一步要用户去改连接设置：提醒里放直接打开连接设置的按钮 */
  connection?: boolean;
}

/** 部署的项目：左侧列表按它分组，能新建、改名、删除、排序（和连接的分组一样） */
export interface DeployProject {
  id: string;
  name: string;
  /** 上级项目（子项目）；null = 顶层 */
  parentId: string | null;
  sort: number;
}

/** 部署方式：single 单节点 / local 单机集群 / cluster 多机集群 */
export interface DeployLayout {
  id: string;
  label: string;
  hint: string | null;
  /** 这种方式下固定的参数（表单里不让填） */
  params: Record<string, string>;
  /** 预设的节点：有的话用户只挑一台服务器，角色和字段照它来。不止一个 = 这一台服务器上起多个节点 */
  nodes: { roles: string[]; fields: Record<string, string>; address: string | null; params: Record<string, string> }[];
}

export interface DeployPack {
  meta: { id: string; name: string; version: string; description: string; verified: string[]; order?: number };
  params: DeployParam[];
  roles: DeployRole[];
  steps: DeployStep[];
  commands: DeployCommand[];
  /** 这个包支持的部署方式；空 = 只有多机集群 */
  layouts: DeployLayout[];
  plans?: DeployPlan[];
  /** 装好之后别的系统怎么连它（界面汇总成「连接信息」） */
  endpoints?: DeployEndpoint[];
}

/** 一个对外的连接点：担任 `on` 里某个角色的节点上的 `port`。地址由界面按部署里的服务器算 */
export interface DeployEndpoint {
  label: string;
  kind: "service" | "console";
  /** 端口，可写 `${参数名}`；几个端口用逗号隔开 */
  port: string;
  scheme?: string | null;
  path?: string | null;
  on: string[];
  layouts: string[];
  /** 账号，可写 `${参数名}` */
  user?: string | null;
  /** 密码是哪个密码类参数 */
  password?: string | null;
  /** 存 VIP 的那个参数 */
  vip?: string | null;
  when?: string | null;
  unless?: string | null;
  note?: string | null;
  /** 连接信息里这一行前面的小标签（「管理账号」「超级管理员」「只读账号」…）；不写按 kind 用默认的 */
  badge?: string | null;
}

/** 部署包列表里的一项；清单有问题的包 `pack` 为 null、`error` 是原因 */
export interface DeployPackEntry {
  id: string;
  builtin: boolean;
  pack: DeployPack | null;
  error: string | null;
}

export interface DeployNode {
  connId: string;
  /** 内网地址：节点之间（服务之间）互相访问用的地址；不填用连接的主机地址 */
  address: string | null;
  /** 外网地址：外面的人 / 系统连这台服务器上的服务用的（连接信息里给出的、对外通告的）；不填用连接的主机地址 */
  publicAddress?: string | null;
  roles: string[];
  fields: Record<string, string>;
}

export interface DeploymentInput {
  name: string;
  /** 项目：部署列表按它分组；同一个项目里的名字要唯一（重名时后端自动加编号） */
  project: string;
  packId: string;
  /** 非密码类参数 */
  params: Record<string, string>;
  nodes: DeployNode[];
  prod: boolean;
  /** 部署方式：single / local / cluster。建好之后不能改 */
  layout: string;
}

export interface Deployment extends DeploymentInput {
  id: string;
  createdAt: number;
  updatedAt: number;
  /** 在项目里的先后（左侧列表可以拖动换位置）：小的排前面 */
  sort: number;
  /** 已经保存了值的密码类参数（只有名字） */
  secretKeys: string[];
}

export type DeployHealth = { state: "healthy" } | { state: "unhealthy" | "unknown"; reason: string };
export type DeployNodeState = "running" | "ok" | "failed" | "skipped";

export type DeployEvent =
  | { type: "stepStart"; step: string; label: string; nodes: string[] }
  | { type: "node"; step: string; node: string; state: DeployNodeState; message: string | null }
  | { type: "line"; step: string; node: string; stream: "out" | "err"; text: string }
  | { type: "probe"; step: string; node: string; probe: string; health: DeployHealth }
  | { type: "stepEnd"; step: string; ok: boolean; message: string | null };

export interface DeployRunEvent {
  runId: string;
  event: DeployEvent;
}

export interface DeployRunRequest {
  deployId: string;
  /** 前端生成：先开始听事件再发起执行 */
  runId: string;
  command: string;
  params: Record<string, string>;
  /** 跳过滚动步骤开始前的整体检查 */
  force: boolean;
  /** 危险命令已经确认过 */
  confirmed: boolean;
}

/** 一次执行的结果；interrupted = 执行到一半 Qimen 退出了，结果未知 */
export type DeployRunStatus = "ok" | "failed" | "cancelled" | "interrupted";

/** 以前的一次执行（执行记录列表里的一行） */
export interface DeployRunSummary {
  runId: string;
  command: string;
  /** 命令在界面上的名字 */
  label: string;
  /** 当时的部署名 */
  deployment: string;
  status: DeployRunStatus;
  error: string | null;
  startedAt: number;
  endedAt: number | null;
  nodes: { id: string; name: string; host: string }[];
  /** 记录文件在这台电脑上的位置 */
  path: string;
}

export interface DeployRunLog {
  summary: DeployRunSummary;
  events: DeployEvent[];
  /** 输出太多时没带上的、最早的行数（完整的在记录文件里） */
  dropped: number;
  /** 记录文件到了大小上限，后面的输出当时就没有记 */
  capped: boolean;
}

/** 一台服务器上的一块网卡地址（选服务器时读出来，给内网地址填默认值） */
export interface DeployNic {
  name: string;
  address: string;
  cidr: string;
  /** 私有网段（10 / 172.16–31 / 192.168 / 100.64） */
  private: boolean;
  /** 默认路由走这块网卡 */
  default: boolean;
}
export interface DeployNodeNetwork {
  /** 内网地址的建议值：默认路由那块网卡上的私有地址，其次任何私有地址；没有 = null */
  lan: string | null;
  nics: DeployNic[];
}

export const deployApi = {
  packs: () => invoke<DeployPackEntry[]>("deploy_packs"),
  list: () => invoke<Deployment[]>("deploy_list"),
  /** id 为 null = 新建。`secrets` 是这次填的密码类参数，没填的保持原样（从没存过且标了自动生成的会生成一次） */
  save: (id: string | null, input: DeploymentInput, secrets: Record<string, string>) => invoke<Deployment>("deploy_save", { id, input, secrets }),
  /** 部署的项目：左侧按它分组，能新建、改名、删除、上移下移 */
  projects: () => invoke<DeployProject[]>("deploy_projects"),
  /** parentId 给了就是新建子项目 */
  projectCreate: (name: string, parentId: string | null = null) => invoke<DeployProject>("deploy_project_create", { name, parentId }),
  /** 改名：里面的部署跟着改 */
  projectRename: (id: string, name: string) => invoke<void>("deploy_project_rename", { id, name }),
  /** 删除：里面的部署挪到「默认」，不删部署 */
  projectDelete: (id: string) => invoke<void>("deploy_project_delete", { id }),
  projectMove: (id: string, up: boolean) => invoke<void>("deploy_project_move", { id, up }),
  /** 拖到同一级的 `before` 前面（null = 放到最后）。`before` 不在同一级或就是自己时不动 */
  projectMoveTo: (id: string, before: string | null) => invoke<void>("deploy_project_move_to", { id, before }),
  /** 把部署拖到某个项目里、放在 `before` 前面（null = 放到那个项目的最后）；换项目时 project 传目标项目名 */
  move: (id: string, project: string, before: string | null) => invoke<void>("deploy_move", { id, project, before }),
  /** 只删 Qimen 里的记录和保存的密码，不动节点上的任何东西 */
  remove: (id: string) => invoke<void>("deploy_delete", { id }),
  /** 这个部署现在能不能执行命令；返回全部问题（空 = 可以） */
  check: (id: string) => invoke<string[]>("deploy_check", { id }),
  /** 这套部署和同一台服务器上别的部署撞在哪（端口、目录、内部网段、只能有一份的东西）；空 = 不撞 */
  conflicts: (id: string) => invoke<string[]>("deploy_conflicts", { id }),
  /** 把密码放进系统剪贴板（明文不经过前端），30 秒后自动清空 */
  copySecret: (id: string, key: string) => invoke<void>("deploy_secret_copy", { id, key }),
  /** 执行一条命令，跑完才返回；过程经事件 `deploy://run` 送来。危险命令没确认时以 needs_confirm 拒绝 */
  run: (request: DeployRunRequest) => invoke<void>("deploy_run", { request }),
  cancel: (runId: string) => invoke<boolean>("deploy_cancel", { runId }),
  /** 某条命令的某个参数有哪些值可选：到每台服务器上去问、合成一份（有的服务器上没有的带 missing）。连接过程的提问用 `sessionId` 这个会话 */
  paramOptions: (id: string, command: string, key: string, sessionId: string) => invoke<DeployParamOption[]>("deploy_param_options", { id, command, key, sessionId }),
  /** 到一台服务器上读网卡（只读，不用 sudo）。连接过程的提问用 `sessionId` 这个会话 */
  nodeNetwork: (connId: string, sessionId: string) => invoke<DeployNodeNetwork>("deploy_node_network", { connId, sessionId }),
  /** 这个部署以前的执行记录，从新到旧（正在执行的那一次不算）。记录在本机文件里，重启后还在 */
  runs: (id: string) => invoke<DeployRunSummary[]>("deploy_runs", { id }),
  runLog: (id: string, runId: string) => invoke<DeployRunLog>("deploy_run_log", { id, runId }),
};

// ---- 烧录（src-tauri/src/flash/）：MCU 经 CMSIS-DAP 探针，WIFI 模组（乐鑫 ESP）经串口 ----

export interface FlashChip {
  id: string;
  name: string;
  vendor: string;
  ramBase: number;
  ramSize: number;
  flmName: string | null;
  hasFlm: boolean;
  note: string;
}
export interface FlashFlmSummary {
  file: string;
  name: string;
  devAdr: number;
  szDev: number;
  szPage: number;
  sectorSizes: number[];
  imageSize: number;
  sectorCount: number;
}
export interface FlashProbe {
  path: string;
  label: string;
  vid: number;
  pid: number;
  serial: string;
}
export interface McuConnected {
  probe: string;
  core: string;
  cpuid: number;
  firmware: string;
  packetSize: number;
  dpidr: number;
}
export interface FirmwareInfo {
  name: string;
  kind: "hex" | "bin";
  segments: { address: number; size: number }[];
  total: number;
  lo: number;
  hi: number;
  crc: number;
}
export type FlashEvent =
  | { type: "log"; text: string; level: "info" | "ok" | "error" }
  | { type: "progress"; stage: string; done: number; total: number }
  | { type: "phase"; phase: "sync" | "download" | "verify" | "erase" | "finish" };
export interface McuRequest {
  op: "program" | "erase" | "reset";
  chipId: string;
  flmPath: string | null;
  ramBase: number;
  ramSize: number;
  firmwarePath: string | null;
  binAddress: number | null;
  chipErase: boolean;
  verify: boolean;
  runAfter: boolean;
}
export interface SerialPortEntry {
  path: string;
  label: string;
  vid: number | null;
  pid: number | null;
}
export interface EspFileProbe {
  size: number;
  merged: boolean;
  partitionTable: boolean;
  guess: number | null;
  md5: string;
}
export interface EspInfo {
  chipName: string;
  chip: string;
  mac: string;
  features: string;
  crystal: string;
  flashSize: string;
}
export interface EspFileRef {
  name: string;
  path: string;
  address: number;
}
export interface EspRequest {
  op: "write" | "erase" | "info";
  port: string;
  /** flashMode / flashFreq 为 null = DoNotChgBin（按固件里的设置） */
  options: { baud: number; flashMode: number | null; flashFreq: number | null; eraseAll: boolean };
  files: EspFileRef[];
}

export const flashApi = {
  chips: () => invoke<FlashChip[]>("flash_chips"),
  /** 不给 flmPath = 芯片内置的算法 */
  flmInfo: (chipId: string, flmPath: string | null) => invoke<FlashFlmSummary>("flash_flm_info", { chipId, flmPath }),
  probes: () => invoke<FlashProbe[]>("flash_probes"),
  connect: (path: string, clockHz: number) => invoke<McuConnected>("flash_mcu_connect", { path, clockHz }),
  disconnect: () => invoke<void>("flash_mcu_disconnect"),
  firmwareInfo: (path: string, binAddress: number | null) => invoke<FirmwareInfo>("flash_firmware_info", { path, binAddress }),
  /** 跑完才返回；被停止时以 cancelled 拒绝 */
  mcuRun: (request: McuRequest, events: Channel<FlashEvent>) => invoke<{ seconds: number; crc: number | null }>("flash_mcu_run", { request, events }),
  cancel: (which: "mcu" | "esp") => invoke<void>("flash_cancel", { which }),
  serialPorts: () => invoke<SerialPortEntry[]>("flash_serial_ports"),
  probeEspFile: (path: string, chipName: string) => invoke<EspFileProbe>("flash_esp_probe_file", { path, chipName }),
  espRun: (request: EspRequest, events: Channel<FlashEvent>) => invoke<{ seconds: number; info: EspInfo }>("flash_esp_run", { request, events }),
  /** 合成一个从 0x0 开始的 bin，返回字节数 */
  espCombine: (files: EspFileRef[], outPath: string) => invoke<number>("flash_esp_combine", { files, outPath }),
  /** 写文本文件（UTF-8 带 BOM），导出 CSV 用 */
  saveText: (path: string, text: string) => invoke<void>("flash_save_text", { path, text }),
};

// ---- 串口日志（src-tauri/src/uartlog/）：从串口收设备日志，实时落盘、按大小 / 时间分割、关键字记事件 ----

/** 设置（字段名和后端的 UartOptions 一样，也是 localStorage `qimen.uartlog` 里存的样子） */
export interface UartOptions {
  port: string;
  baud: number;
  dataBits: number;
  parity: "N" | "E" | "O";
  stopBits: "1" | "2";
  dtr: boolean;
  rts: boolean;
  /** 留空 = 文稿 / Qimen串口日志 */
  logDir: string;
  /** 0 = 不按大小分割 */
  splitMb: number;
  /** 0 = 不按时间分割 */
  splitHours: number;
  /** 0 = 全部保留 */
  keepFiles: number;
  timestamp: boolean;
  hex: boolean;
  saveRaw: boolean;
  encoding: "gbk" | "utf8";
  /** 多个用 | 分隔，不分大小写 */
  keywords: string;
  logTx: boolean;
  beep: boolean;
}
export interface UartStatus {
  running: boolean;
  connected: boolean;
  waitReason: string;
  rx: number;
  tx: number;
  hits: number;
  disconnects: number;
  seconds: number;
  file: string;
  size: number;
  parts: number;
  totalWrite: number;
  eventsFile: string;
  hasEvents: boolean;
  logDir: string;
  diskFree: number | null;
  port: string;
  frame: string;
  files: string[];
}
/** level：hit（关键字命中）/ alert（断开、警告）/ error / ok / info */
export interface UartNotice {
  level: string;
  text: string;
  beep: boolean;
}
export interface UartSnapshot {
  status: UartStatus;
  display: string;
  events: UartNotice[];
}
/** 事件 `uartlog://push` 的内容：data = 屏幕上新加的文字，notice = 一条事件 */
export type UartPush = { type: "data"; text: string } | ({ type: "notice" } & UartNotice);
export const UARTLOG_PUSH = "uartlog://push";

export const uartlogApi = {
  start: (options: UartOptions) => invoke<UartStatus>("uartlog_start", { options }),
  /** 停止并等收尾（写完「停止记录」、刷盘） */
  stop: () => invoke<UartStatus>("uartlog_stop"),
  status: () => invoke<UartStatus>("uartlog_status"),
  /** 打开页面时恢复：屏幕上的文字、事件、状态（采集在后台一直在跑） */
  snapshot: () => invoke<UartSnapshot>("uartlog_snapshot"),
  /** eol：crlf / cr / lf / none；HEX 模式不加结尾符 */
  send: (text: string, hex: boolean, eol: string, escape: boolean) => invoke<void>("uartlog_send", { text, hex, eol, escape }),
  mark: (text: string) => invoke<void>("uartlog_mark", { text }),
  newFile: () => invoke<void>("uartlog_new_file"),
};

// ---- 压测（src-tauri/src/stress/）：照 DeskBoxSim 重做的 MQTT 并发测试和整机模拟 ----

export type StressPattern = "empty" | "supine" | "side";
/** A 板面板（字段和后端 frames::Sensor 一样） */
export interface StressSensor {
  rate: number;
  strokeRisk: number;
  onbedRatio: number;
  stateInBed: number;
  bodyMovement: number;
  sosFlag: number;
  currentThreshold: number;
  leaveSensitivity: number;
  sittingSensitivity: number;
  mergedAlarm: number;
  alarmCounter: number;
  runtime: number;
  bodyMovementFlag: number;
  breathTh: number;
  awakeState: number;
  onbedRatioMinute: number;
  onbedState: number;
  rateMinute: number;
  bedType: number;
  version: [number, number, number];
  pattern: StressPattern;
}
export interface StressBroker {
  host: string;
  port: number;
  username: string;
  password: string;
}
export interface StressLoadConfig extends StressBroker {
  count: number;
  startMac: string;
  reportIntervalMs: number;
  connectIntervalMs: number;
  deviceInfo: boolean;
  heartbeat: boolean;
  replyQuery: boolean;
  durationSecs: number;
  sensor: StressSensor;
}
export interface StressDeviceConfig extends StressBroker {
  mac: string;
  reportIntervalMs: number;
  minuteIntervalMs: number;
  autoRealtime: boolean;
  autoMinute: boolean;
  sensor: StressSensor;
}
export interface StressStats {
  running: boolean;
  clients: number;
  online: number;
  connecting: number;
  waiting: number;
  connectedTotal: number;
  failed: number;
  sent: number;
  received: number;
  sentBytes: number;
  recvBytes: number;
  elapsedMs: number;
}
export interface StressLastFrame {
  kind: "realtime" | "minute" | "alarm";
  at: string;
  bytes: number;
  rate: number;
  stateInBed: number;
  bodyMovement: number;
  mergedAlarm: number;
}
export interface StressDeviceStatus {
  running: boolean;
  phase: "connecting" | "online" | "waiting" | "stopped";
  mac: string;
  broker: string;
  subscribe: string;
  error: string | null;
  connectedAt: string | null;
  frames: number;
  last: StressLastFrame | null;
  params: { id: number; value: number; name: string }[];
}
export type StressEvent =
  | { type: "log"; at: string; text: string; level: "info" | "ok" | "error" }
  | ({ type: "stats" } & StressStats)
  | ({ type: "device" } & StressDeviceStatus);

export const stressApi = {
  /** 跑完（被停止 / 到时长）才返回最后的统计 */
  loadStart: (config: StressLoadConfig, events: Channel<StressEvent>) => invoke<StressStats>("stress_load_start", { config, events }),
  loadStop: () => invoke<void>("stress_load_stop"),
  loadStatus: () => invoke<StressStats | null>("stress_load_status"),
  /** 停止之后才返回 */
  deviceStart: (config: StressDeviceConfig, events: Channel<StressEvent>) => invoke<void>("stress_device_start", { config, events }),
  deviceStop: () => invoke<void>("stress_device_stop"),
  deviceStatus: () => invoke<StressDeviceStatus | null>("stress_device_status"),
  deviceSensor: (sensor: StressSensor) => invoke<void>("stress_device_sensor", { sensor }),
  /** 模拟云端：往设备订阅的 Topic 发一条 */
  devicePublish: (text: string) => invoke<void>("stress_device_publish", { text }),
};

// ---------- 版本号与自动更新（src-tauri/src/updater.rs） ----------

export interface UpdateInfo {
  version: string;
  notes: string | null;
  /** 发布时间（Unix 秒） */
  date: number | null;
}
export type UpdateEvent = { kind: "progress"; downloaded: number; total: number | null } | { kind: "installing" };

export const updateApi = {
  version: () => invoke<string>("app_version"),
  /** 没有新版本返回 null */
  check: () => invoke<UpdateInfo | null>("update_check"),
  /** 下载、校验签名、安装刚才检查到的那个版本；装完要重启才生效 */
  install: (events: Channel<UpdateEvent>) => invoke<void>("update_install", { events }),
  restart: () => invoke<void>("app_restart"),
};

// ---------- Git 管理（src-tauri/src/git/） ----------

export interface GitRepo {
  id: string;
  path: string;
  name: string;
  pinned: boolean;
  openedAt: number;
}
export interface GitSummary {
  id: string;
  branch: string | null;
  detached: boolean;
  head: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  changes: number;
  conflicts: number;
  operation: string | null;
  error: string | null;
}
export interface GitFileChange {
  path: string;
  orig: string | null;
  /** 暂存区：null = 没暂存；M / A / D / R / C / T / U */
  staged: string | null;
  /** 工作区：null = 和暂存区一样；? = 没跟踪 */
  worktree: string | null;
  conflict: boolean;
  untracked: boolean;
}
export interface GitStatus {
  files: GitFileChange[];
  branch: string | null;
  detached: boolean;
  head: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  root: string;
  operation: string | null;
}
export interface GitDiffLine {
  kind: " " | "+" | "-";
  text: string;
  oldNo: number | null;
  newNo: number | null;
}
export interface GitHunk {
  header: string;
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  lines: GitDiffLine[];
}
export interface GitDiff {
  header: string;
  hunks: GitHunk[];
  binary: boolean;
  empty: boolean;
  added: number;
  deleted: number;
  status: string;
  newFile: boolean;
}
export interface GitCommit {
  hash: string;
  short: string;
  author: string;
  authorEmail: string;
  authorTime: number;
  committer: string;
  committerTime: number;
  parents: string[];
  refs: string[];
  subject: string;
  body: string;
}
export interface GitCommitFile {
  path: string;
  orig: string | null;
  status: string;
  added: number | null;
  deleted: number | null;
}
export type GitCommitDetail = GitCommit & { files: GitCommitFile[] };
export interface GitRef {
  full: string;
  short: string;
  hash: string;
  shortHash: string;
  upstream: string | null;
  ahead: number;
  behind: number;
  gone: boolean;
  time: number;
  subject: string;
  current: boolean;
}
export interface GitTag {
  name: string;
  hash: string;
  time: number;
  subject: string;
}
export interface GitBranches {
  local: GitRef[];
  remote: GitRef[];
  tags: GitTag[];
}
export interface GitStash {
  index: number;
  hash: string;
  message: string;
  time: number;
  branch: string | null;
}
export interface GitRemote {
  name: string;
  url: string;
  pushUrl: string | null;
}
export interface GitIdentity {
  name: string | null;
  email: string | null;
}
export interface GitSyncOpts {
  remote?: string | null;
  branch?: string | null;
  setUpstream?: boolean;
  force?: boolean;
  tags?: boolean;
  prune?: boolean;
  merge?: boolean;
  rebase?: boolean;
  all?: boolean;
}

export const gitApi = {
  version: () => invoke<string>("git_version"),
  repos: () => invoke<GitRepo[]>("git_repos"),
  add: (path: string) => invoke<GitRepo>("git_repo_add", { path }),
  update: (id: string, patch: { name?: string; pinned?: boolean; touch?: boolean }) => invoke<GitRepo>("git_repo_update", { id, name: patch.name ?? null, pinned: patch.pinned ?? null, touch: patch.touch ?? null }),
  remove: (id: string) => invoke<void>("git_repo_remove", { id }),
  scan: (path: string) => invoke<string[]>("git_scan", { path }),
  summaries: () => invoke<GitSummary[]>("git_summaries"),
  status: (id: string) => invoke<GitStatus>("git_status", { id }),
  diff: (id: string, path: string, staged: boolean, untracked: boolean) => invoke<GitDiff>("git_diff", { id, path, staged, untracked }),
  stage: (id: string, paths: string[]) => invoke<void>("git_stage", { id, paths }),
  unstage: (id: string, paths: string[]) => invoke<void>("git_unstage", { id, paths }),
  discard: (id: string, paths: string[]) => invoke<void>("git_discard", { id, paths }),
  /** 拼一段（几段）改动的补丁：补丁由后端照当前的 diff 拼 */
  makePatch: (id: string, path: string, staged: boolean, untracked: boolean, hunks: number[]) => invoke<string>("git_make_patch", { id, path, staged, untracked, hunks }),
  applyPatch: (id: string, patch: string, mode: "stage" | "unstage" | "discard") => invoke<void>("git_apply_patch", { id, patch, mode }),
  commit: (id: string, message: string, amend: boolean, all: boolean) => invoke<string>("git_commit", { id, message, amend, all }),
  lastMessage: (id: string) => invoke<string>("git_last_message", { id }),
  log: (id: string, opts: { rev?: string | null; skip?: number; limit?: number; search?: string | null; path?: string | null }) =>
    invoke<GitCommit[]>("git_log", { id, rev: opts.rev ?? null, skip: opts.skip ?? 0, limit: opts.limit ?? 100, search: opts.search ?? null, path: opts.path ?? null }),
  show: (id: string, hash: string) => invoke<GitCommitDetail>("git_show", { id, hash }),
  commitDiff: (id: string, hash: string, path: string) => invoke<GitDiff>("git_commit_diff", { id, hash, path }),
  branches: (id: string) => invoke<GitBranches>("git_branches", { id }),
  checkout: (id: string, target: string, create?: string | null) => invoke<void>("git_checkout", { id, target, create: create ?? null }),
  branchCreate: (id: string, name: string, from: string | null, checkout: boolean) => invoke<void>("git_branch_create", { id, name, from, checkout }),
  branchRename: (id: string, from: string, to: string) => invoke<void>("git_branch_rename", { id, from, to }),
  branchDelete: (id: string, name: string, force: boolean) => invoke<void>("git_branch_delete", { id, name, force }),
  merge: (id: string, branch: string) => invoke<string>("git_merge", { id, branch }),
  operation: (id: string, action: "abort" | "continue" | "skip") => invoke<void>("git_operation", { id, action }),
  tagCreate: (id: string, name: string, target: string | null, message: string | null) => invoke<void>("git_tag_create", { id, name, target, message }),
  tagDelete: (id: string, name: string) => invoke<void>("git_tag_delete", { id, name }),
  stashes: (id: string) => invoke<GitStash[]>("git_stashes", { id }),
  stashSave: (id: string, message: string | null, untracked: boolean) => invoke<void>("git_stash_save", { id, message, untracked }),
  stashAction: (id: string, index: number, action: "apply" | "pop" | "drop") => invoke<void>("git_stash_action", { id, index, action }),
  reset: (id: string, target: string, mode: "soft" | "mixed" | "hard") => invoke<void>("git_reset", { id, target, mode }),
  revert: (id: string, hash: string) => invoke<string>("git_revert", { id, hash }),
  cherryPick: (id: string, hash: string) => invoke<string>("git_cherry_pick", { id, hash }),
  remotes: (id: string) => invoke<GitRemote[]>("git_remotes", { id }),
  remoteSet: (id: string, name: string, url: string, add: boolean) => invoke<void>("git_remote_set", { id, name, url, add }),
  remoteRemove: (id: string, name: string) => invoke<void>("git_remote_remove", { id, name }),
  /** 拉取 / 推送 / 抓取：跑完才返回 git 的原话；job 用来取消 */
  sync: (id: string, job: string, action: "fetch" | "pull" | "push", opts: GitSyncOpts) => invoke<string>("git_sync", { id, job, action, opts }),
  clone: (job: string, url: string, dir: string) => invoke<GitRepo>("git_clone", { job, url, dir }),
  init: (dir: string) => invoke<GitRepo>("git_init", { dir }),
  cancel: (job: string) => invoke<void>("git_cancel", { job }),
  identity: (id: string) => invoke<GitIdentity>("git_identity", { id }),
  identitySet: (id: string, name: string, email: string, global: boolean) => invoke<void>("git_identity_set", { id, name, email, global }),
  ignoreAdd: (id: string, pattern: string) => invoke<void>("git_ignore_add", { id, pattern }),
};

// ---------- MQ 调试（src-tauri/src/mq/）----------

/** 连接类型：MQTT（标准）/ EMQX（走标准 MQTT 协议）/ RabbitMQ（AMQP 0-9-1）/ RocketMQ（remoting） */
export type MqKind = "mqtt" | "emqx" | "rabbitmq" | "rocketmq";

/** MQ 连接设置（字段名和后端 MqConfig 一致，camelCase） */
export interface MqConfig {
  kind: MqKind;
  host: string;
  port: number;
  clientId: string;
  username: string;
  password: string;
  keepAlive: number;
  cleanSession: boolean;
  /** 4 = MQTT 3.1.1，5 = MQTT 5.0 */
  version: 4 | 5;
  tls: boolean;
  tlsVerify: boolean;
  tlsCaPath: string;
  /** RabbitMQ 的虚拟主机（留空 = "/"） */
  vhost: string;
  /** RocketMQ 的消费组（留空 = "qimen-debug"） */
  group: string;
}
export interface MqInfo {
  protocol: string;
  sessionPresent: boolean;
  clientId: string;
  /** 服务器的自我介绍（RabbitMQ 的产品和版本） */
  server?: string;
}
export interface MqMessage {
  direction: "in" | "out";
  topic: string;
  /** 有效载荷的十六进制（小写） */
  payloadHex: string;
  /** 有效载荷是合法 UTF-8 时给文本 */
  text: string | null;
  bytes: number;
  qos: number;
  retain: boolean;
  dup: boolean;
  packetId: number | null;
  /** 毫秒时间戳 */
  ts: number;
  /** 附加说明（RabbitMQ：交换机 / 路由键 / 类型 / headers；RocketMQ：标签 / 键 / 队列） */
  detail?: string;
}
export type MqEvent = { kind: "closed"; reason: string } | { kind: "message"; message: MqMessage } | { kind: "notice"; reason: string };
export type MqPayloadFormat = "text" | "json" | "hex" | "base64";
/** 发布时的附加参数：RabbitMQ 用 exchange；RocketMQ 用 tag / key */
export interface MqPublishOpts {
  exchange?: string;
  tag?: string;
  key?: string;
}

export const mqApi = {
  /** 连上并等到握手完成才返回；之后的消息和断线经 events 送来 */
  connect: (sessionId: string, config: MqConfig, events: Channel<MqEvent>) => invoke<MqInfo>("mq_connect", { sessionId, config, events }),
  /** MQTT：QoS 0 直接返回，QoS 1 / 2 等服务器确认；RabbitMQ：等发布确认；RocketMQ：等发送结果 */
  publish: (sessionId: string, topic: string, payload: string, format: MqPayloadFormat, qos: number, retain: boolean, opts?: MqPublishOpts) =>
    invoke<void>("mq_publish", {
      sessionId,
      topic,
      payload,
      format,
      qos,
      retain,
      exchange: opts?.exchange ?? null,
      tag: opts?.tag ?? null,
      key: opts?.key ?? null,
    }),
  /** 返回服务器给的结果码（MQTT：0/1/2 = 授予的 QoS，≥ 0x80 = 失败）。`tag` 只给 RocketMQ（按标签过滤） */
  subscribe: (sessionId: string, topic: string, qos: number, tag?: string) => invoke<number[]>("mq_subscribe", { sessionId, topic, qos, tag: tag ?? null }),
  unsubscribe: (sessionId: string, topic: string) => invoke<number[]>("mq_unsubscribe", { sessionId, topic }),
  disconnect: (sessionId: string) => invoke<void>("mq_disconnect", { sessionId }),
};
