// 与 src-tauri/src/model.rs、commands.rs 一一对应的类型化 IPC 封装。
import { invoke } from "@tauri-apps/api/core";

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
};
