import type { ConnectionKind, DriverMode, Env } from "./ipc";

/** 连接编辑表单的字段布局 */
export type FormLayout = "ssh" | "redis" | "sql" | "sqlite" | "mongo" | "jdbc";

export interface KindMeta {
  label: string;
  /** 图标上的缩写和颜色 */
  badge: string;
  color: string;
  defaultPort: number | null;
  layout: FormLayout;
  /** 可选驱动；第一个是默认值 */
  drivers: DriverMode[];
  category: "终端" | "缓存" | "关系型" | "国产" | "其他";
}

export const KINDS: Record<ConnectionKind, KindMeta> = {
  ssh: { label: "SSH", badge: ">_", color: "#16a34a", defaultPort: 22, layout: "ssh", drivers: ["native"], category: "终端" },
  redis: { label: "Redis", badge: "R", color: "#dc2626", defaultPort: 6379, layout: "redis", drivers: ["native"], category: "缓存" },
  mysql: { label: "MySQL / MariaDB", badge: "My", color: "#0e7490", defaultPort: 3306, layout: "sql", drivers: ["native", "jdbc"], category: "关系型" },
  postgres: { label: "PostgreSQL", badge: "Pg", color: "#336791", defaultPort: 5432, layout: "sql", drivers: ["native", "jdbc"], category: "关系型" },
  sql_server: { label: "SQL Server", badge: "MS", color: "#a91d22", defaultPort: 1433, layout: "sql", drivers: ["native", "jdbc"], category: "关系型" },
  oracle: { label: "Oracle", badge: "Or", color: "#c74634", defaultPort: 1521, layout: "sql", drivers: ["jdbc"], category: "关系型" },
  sqlite: { label: "SQLite", badge: "Sq", color: "#0f80cc", defaultPort: null, layout: "sqlite", drivers: ["native"], category: "关系型" },
  click_house: { label: "ClickHouse", badge: "CH", color: "#ca8a04", defaultPort: 8123, layout: "sql", drivers: ["native", "jdbc"], category: "关系型" },
  dameng: { label: "达梦 DM", badge: "DM", color: "#1d4ed8", defaultPort: 5236, layout: "sql", drivers: ["jdbc"], category: "国产" },
  kingbase: { label: "人大金仓 Kingbase", badge: "KB", color: "#b45309", defaultPort: 54321, layout: "sql", drivers: ["native", "jdbc"], category: "国产" },
  mongo_db: { label: "MongoDB", badge: "Mg", color: "#15803d", defaultPort: 27017, layout: "mongo", drivers: ["native"], category: "其他" },
  custom_jdbc: { label: "自定义 JDBC", badge: "J", color: "#6b7280", defaultPort: null, layout: "jdbc", drivers: ["jdbc"], category: "其他" },
};

export const KIND_ORDER = Object.keys(KINDS) as ConnectionKind[];

/** 连接环境。界面上只区分「生产」和「普通」（test 是旧数据 / 导入保留的值，按普通处理） */
export const ENV_LABEL: Record<Env, string> = { local: "普通", test: "普通", prod: "生产" };

/** 连接树/标签页上的环境色条：只有生产标红 */
export const ENV_CLASS: Record<Env, string> = {
  local: "bg-transparent",
  test: "bg-transparent",
  prod: "bg-env-prod",
};

export const DRIVER_LABEL: Record<DriverMode, string> = { native: "内置驱动", jdbc: "官方 JDBC 驱动" };

export const SSH_AUTH = [
  { value: "password", label: "密码" },
  { value: "key", label: "私钥" },
  { value: "agent", label: "SSH Agent" },
  { value: "interactive", label: "键盘交互（OTP / 堡垒机）" },
] as const;

export const ENCODINGS = ["UTF-8", "GBK", "GB18030", "Big5"] as const;
