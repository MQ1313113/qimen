/** Redis 常用命令表：命令行补全与语法提示用。只列日常会敲的，不求全。 */
export interface RedisCmd {
  name: string;
  /** 参数语法（显示用） */
  args: string;
  summary: string;
  /** 生产环境需确认 */
  danger?: boolean;
}

export const REDIS_COMMANDS: RedisCmd[] = [
  // 通用
  { name: "KEYS", args: "pattern", summary: "列出匹配的键（会阻塞大库，请改用 SCAN）" },
  { name: "SCAN", args: "cursor [MATCH pattern] [COUNT count] [TYPE type]", summary: "增量遍历键" },
  { name: "EXISTS", args: "key [key ...]", summary: "键是否存在" },
  { name: "TYPE", args: "key", summary: "键的类型" },
  { name: "DEL", args: "key [key ...]", summary: "删除键" },
  { name: "UNLINK", args: "key [key ...]", summary: "异步删除键" },
  { name: "RENAME", args: "key newkey", summary: "重命名" },
  { name: "RENAMENX", args: "key newkey", summary: "新名不存在时重命名" },
  { name: "EXPIRE", args: "key seconds", summary: "设置过期秒数" },
  { name: "PEXPIRE", args: "key milliseconds", summary: "设置过期毫秒数" },
  { name: "EXPIREAT", args: "key unix-time", summary: "设置过期时间点" },
  { name: "TTL", args: "key", summary: "剩余秒数（-1 永久，-2 不存在）" },
  { name: "PTTL", args: "key", summary: "剩余毫秒数" },
  { name: "PERSIST", args: "key", summary: "移除过期时间" },
  { name: "DUMP", args: "key", summary: "序列化值" },
  { name: "OBJECT", args: "ENCODING|FREQ|IDLETIME|REFCOUNT key", summary: "对象内部信息" },
  { name: "MEMORY", args: "USAGE key [SAMPLES n] | STATS | DOCTOR", summary: "内存占用" },
  { name: "RANDOMKEY", args: "", summary: "随机返回一个键" },
  { name: "DBSIZE", args: "", summary: "当前库键数" },
  { name: "SELECT", args: "index", summary: "切换数据库" },
  { name: "MOVE", args: "key db", summary: "把键移到另一个库" },
  { name: "COPY", args: "source destination [DB db] [REPLACE]", summary: "复制键" },
  { name: "FLUSHDB", args: "[ASYNC|SYNC]", summary: "清空当前库（危险）", danger: true },
  { name: "FLUSHALL", args: "[ASYNC|SYNC]", summary: "清空所有库（危险）", danger: true },
  // String
  { name: "GET", args: "key", summary: "取字符串" },
  { name: "SET", args: "key value [EX seconds|PX ms] [NX|XX] [KEEPTTL] [GET]", summary: "设字符串" },
  { name: "SETNX", args: "key value", summary: "不存在时设置" },
  { name: "SETEX", args: "key seconds value", summary: "设置并指定过期秒数" },
  { name: "GETSET", args: "key value", summary: "设新值返回旧值" },
  { name: "GETDEL", args: "key", summary: "取值并删除" },
  { name: "GETRANGE", args: "key start end", summary: "取子串" },
  { name: "SETRANGE", args: "key offset value", summary: "覆盖子串" },
  { name: "MGET", args: "key [key ...]", summary: "批量取" },
  { name: "MSET", args: "key value [key value ...]", summary: "批量设" },
  { name: "STRLEN", args: "key", summary: "字符串长度" },
  { name: "APPEND", args: "key value", summary: "追加" },
  { name: "INCR", args: "key", summary: "加 1" },
  { name: "INCRBY", args: "key increment", summary: "加整数" },
  { name: "INCRBYFLOAT", args: "key increment", summary: "加浮点数" },
  { name: "DECR", args: "key", summary: "减 1" },
  { name: "DECRBY", args: "key decrement", summary: "减整数" },
  // Hash
  { name: "HGET", args: "key field", summary: "取字段" },
  { name: "HSET", args: "key field value [field value ...]", summary: "设字段" },
  { name: "HSETNX", args: "key field value", summary: "字段不存在时设" },
  { name: "HMGET", args: "key field [field ...]", summary: "批量取字段" },
  { name: "HGETALL", args: "key", summary: "取全部字段（大 key 慎用）" },
  { name: "HKEYS", args: "key", summary: "所有字段名" },
  { name: "HVALS", args: "key", summary: "所有值" },
  { name: "HLEN", args: "key", summary: "字段数" },
  { name: "HDEL", args: "key field [field ...]", summary: "删字段" },
  { name: "HEXISTS", args: "key field", summary: "字段是否存在" },
  { name: "HINCRBY", args: "key field increment", summary: "字段加整数" },
  { name: "HINCRBYFLOAT", args: "key field increment", summary: "字段加浮点数" },
  { name: "HSCAN", args: "key cursor [MATCH pattern] [COUNT count]", summary: "增量遍历字段" },
  // List
  { name: "LPUSH", args: "key element [element ...]", summary: "左推" },
  { name: "RPUSH", args: "key element [element ...]", summary: "右推" },
  { name: "LPOP", args: "key [count]", summary: "左弹" },
  { name: "RPOP", args: "key [count]", summary: "右弹" },
  { name: "LRANGE", args: "key start stop", summary: "取区间（0 -1 全部）" },
  { name: "LINDEX", args: "key index", summary: "按下标取" },
  { name: "LSET", args: "key index element", summary: "按下标设" },
  { name: "LLEN", args: "key", summary: "长度" },
  { name: "LREM", args: "key count element", summary: "删除等于 element 的元素" },
  { name: "LTRIM", args: "key start stop", summary: "只保留区间" },
  { name: "LINSERT", args: "key BEFORE|AFTER pivot element", summary: "在某元素前后插入" },
  { name: "LPOS", args: "key element [RANK rank] [COUNT n]", summary: "查找下标" },
  { name: "RPOPLPUSH", args: "source destination", summary: "右弹左推到另一列表" },
  // Set
  { name: "SADD", args: "key member [member ...]", summary: "加成员" },
  { name: "SREM", args: "key member [member ...]", summary: "删成员" },
  { name: "SMEMBERS", args: "key", summary: "所有成员（大 key 慎用）" },
  { name: "SISMEMBER", args: "key member", summary: "是否成员" },
  { name: "SCARD", args: "key", summary: "成员数" },
  { name: "SPOP", args: "key [count]", summary: "随机弹出" },
  { name: "SRANDMEMBER", args: "key [count]", summary: "随机取" },
  { name: "SSCAN", args: "key cursor [MATCH pattern] [COUNT count]", summary: "增量遍历成员" },
  { name: "SINTER", args: "key [key ...]", summary: "交集" },
  { name: "SUNION", args: "key [key ...]", summary: "并集" },
  { name: "SDIFF", args: "key [key ...]", summary: "差集" },
  { name: "SMOVE", args: "source destination member", summary: "移动成员" },
  // ZSet
  { name: "ZADD", args: "key [NX|XX] [GT|LT] [CH] [INCR] score member [score member ...]", summary: "加成员" },
  { name: "ZREM", args: "key member [member ...]", summary: "删成员" },
  { name: "ZSCORE", args: "key member", summary: "取分数" },
  { name: "ZINCRBY", args: "key increment member", summary: "分数加" },
  { name: "ZCARD", args: "key", summary: "成员数" },
  { name: "ZCOUNT", args: "key min max", summary: "分数区间内成员数" },
  { name: "ZRANGE", args: "key start stop [BYSCORE|BYLEX] [REV] [LIMIT offset count] [WITHSCORES]", summary: "按排名取" },
  { name: "ZREVRANGE", args: "key start stop [WITHSCORES]", summary: "倒序按排名取" },
  { name: "ZRANGEBYSCORE", args: "key min max [WITHSCORES] [LIMIT offset count]", summary: "按分数取" },
  { name: "ZRANK", args: "key member", summary: "排名（升序）" },
  { name: "ZREVRANK", args: "key member", summary: "排名（降序）" },
  { name: "ZREMRANGEBYRANK", args: "key start stop", summary: "按排名删" },
  { name: "ZREMRANGEBYSCORE", args: "key min max", summary: "按分数删" },
  { name: "ZPOPMIN", args: "key [count]", summary: "弹出最小" },
  { name: "ZPOPMAX", args: "key [count]", summary: "弹出最大" },
  { name: "ZSCAN", args: "key cursor [MATCH pattern] [COUNT count]", summary: "增量遍历成员" },
  // Stream
  { name: "XADD", args: "key [MAXLEN ~ n] *|id field value [field value ...]", summary: "追加条目" },
  { name: "XRANGE", args: "key start end [COUNT count]", summary: "按 ID 区间取（- + 全部）" },
  { name: "XREVRANGE", args: "key end start [COUNT count]", summary: "倒序取" },
  { name: "XLEN", args: "key", summary: "条目数" },
  { name: "XDEL", args: "key id [id ...]", summary: "删条目" },
  { name: "XTRIM", args: "key MAXLEN|MINID [=|~] threshold", summary: "裁剪" },
  { name: "XINFO", args: "STREAM|GROUPS|CONSUMERS key", summary: "流信息" },
  { name: "XGROUP", args: "CREATE key group id|$ [MKSTREAM]", summary: "消费组" },
  { name: "XPENDING", args: "key group [start end count]", summary: "待确认条目" },
  // 服务器 / 其他
  { name: "PING", args: "[message]", summary: "连通性" },
  { name: "ECHO", args: "message", summary: "回显" },
  { name: "INFO", args: "[section]", summary: "服务器信息" },
  { name: "TIME", args: "", summary: "服务器时间" },
  { name: "CLIENT", args: "LIST|INFO|KILL|SETNAME|GETNAME", summary: "客户端连接" },
  { name: "CONFIG", args: "GET parameter | SET parameter value | REWRITE", summary: "配置（生产需确认）", danger: true },
  { name: "SLOWLOG", args: "GET [count] | LEN | RESET", summary: "慢日志" },
  { name: "LATENCY", args: "LATEST|HISTORY|DOCTOR", summary: "延迟" },
  { name: "ROLE", args: "", summary: "主从角色" },
  { name: "LASTSAVE", args: "", summary: "上次持久化时间" },
  { name: "BGSAVE", args: "", summary: "后台 RDB 快照" },
  { name: "PUBLISH", args: "channel message", summary: "发布消息" },
  { name: "PUBSUB", args: "CHANNELS [pattern] | NUMSUB channel", summary: "频道信息" },
  { name: "EVAL", args: "script numkeys [key ...] [arg ...]", summary: "执行 Lua" },
  { name: "SCRIPT", args: "LOAD|FLUSH|EXISTS|KILL", summary: "脚本管理（生产需确认）", danger: true },
  { name: "ACL", args: "LIST|USERS|WHOAMI|SETUSER|DELUSER|CAT", summary: "访问控制" },
  { name: "AUTH", args: "[username] password", summary: "认证" },
  { name: "DEBUG", args: "OBJECT key | SLEEP seconds", summary: "调试（生产需确认）", danger: true },
];

const BY_NAME = new Map(REDIS_COMMANDS.map((c) => [c.name, c]));

/** 按已输入的首个单词给出补全候选（前缀匹配优先，其次包含） */
export function completeCommand(prefix: string, limit = 8): RedisCmd[] {
  const p = prefix.trim().toUpperCase();
  if (!p) return [];
  const starts = REDIS_COMMANDS.filter((c) => c.name.startsWith(p));
  const contains = REDIS_COMMANDS.filter((c) => !c.name.startsWith(p) && c.name.includes(p));
  return [...starts, ...contains].slice(0, limit);
}

/** 当前这一行对应的命令（用于显示语法提示） */
export function describeCommand(line: string): RedisCmd | undefined {
  const first = line.trim().split(/\s+/)[0];
  return first ? BY_NAME.get(first.toUpperCase()) : undefined;
}
