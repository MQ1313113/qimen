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
}

export type ConnectionInput = Pick<
  Connection,
  "groupId" | "kind" | "name" | "host" | "port" | "username" | "env" | "driverMode" | "tunnelId" | "options"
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
  /** value 为 null 表示清除已保存的值 */
  setSecret: (connId: string, field: SecretField, value: string | null) =>
    invoke<void>("set_secret", { connId, field, value }),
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
}

export type SessionEvent =
  | { type: "progress"; message: string }
  | { type: "connected"; route: string; banner: string | null }
  | { type: "forwards"; items: ForwardStatus[] }
  | { type: "closed"; reason: CloseReason; message: string };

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

export type TransferEvent =
  | { type: "start"; totalBytes: number; totalFiles: number }
  | { type: "progress"; transferred: number; totalBytes: number; current: string; filesDone: number }
  | { type: "done"; transferred: number; filesDone: number; filesSkipped: number }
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
  secrets: number;
  createdAt: number;
}

export interface RestoreResult {
  groupsCreated: number;
  connectionsCreated: number;
  connectionsUpdated: number;
  skipped: number;
  secretsRestored: number;
}

export const backupApi = {
  export: (path: string, password: string) => invoke<BackupSummary>("backup_export", { path, password }),
  inspect: (path: string, password: string) => invoke<BackupSummary>("backup_inspect", { path, password }),
  restore: (path: string, password: string, conflict: "skip" | "overwrite") =>
    invoke<RestoreResult>("backup_restore", { path, password, conflict }),
};
