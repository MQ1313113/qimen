# 由 deploy.sh 自动生成：{{CLUSTER_NAME}} {{HOST}}:{{PORT}}
# 修改请改 cluster.conf 或模板后重新执行 ./deploy.sh install，再 ./deploy.sh restart 滚动生效

# ---------------- 网络 ----------------
bind {{HOST}} 127.0.0.1
port {{PORT}}
protected-mode yes
tcp-backlog 65535
tcp-keepalive 300
timeout 0
maxclients {{MAXCLIENTS}}

# ---------------- 集群 ----------------
cluster-enabled yes
cluster-config-file nodes.conf
cluster-node-timeout 5000
cluster-announce-ip {{HOST}}
cluster-port {{BUS_PORT}}
# 部分槽位不可用时，其余槽位继续提供服务
cluster-require-full-coverage no
cluster-allow-reads-when-down no
cluster-replica-validity-factor 10
cluster-migration-barrier 1
cluster-allow-replica-migration yes

# ---------------- 认证与安全 ----------------
requirepass "{{PASSWORD}}"
masterauth "{{PASSWORD}}"
{{RENAME_COMMANDS}}

# ---------------- 线程 / 性能 ----------------
io-threads {{IO_THREADS}}
io-threads-do-reads yes
hz 10
dynamic-hz yes
jemalloc-bg-thread yes

# ---------------- 内存 ----------------
maxmemory {{MAXMEMORY_MB}}mb
maxmemory-policy {{MAXMEMORY_POLICY}}
maxmemory-samples 10
lazyfree-lazy-eviction yes
lazyfree-lazy-expire yes
lazyfree-lazy-server-del yes
lazyfree-lazy-user-del yes
lazyfree-lazy-user-flush yes
replica-lazy-flush yes
activedefrag yes
active-defrag-ignore-bytes 200mb
active-defrag-threshold-lower 20
active-defrag-cycle-min 1
active-defrag-cycle-max 25

# ---------------- 持久化 ----------------
dir /data
dbfilename dump.rdb
{{SAVE_RULES}}
stop-writes-on-bgsave-error yes
rdbcompression yes
rdbchecksum yes
appendonly {{APPENDONLY}}
appendfilename "appendonly.aof"
appenddirname "appendonlydir"
appendfsync everysec
no-appendfsync-on-rewrite yes
auto-aof-rewrite-percentage 100
auto-aof-rewrite-min-size 1gb
aof-use-rdb-preamble yes
aof-load-truncated yes

# ---------------- 复制 ----------------
replica-read-only yes
replica-serve-stale-data yes
repl-diskless-sync yes
repl-diskless-sync-delay 5
repl-backlog-size 256mb
repl-backlog-ttl 3600
repl-timeout 60
repl-ping-replica-period 10
client-output-buffer-limit normal 0 0 0
client-output-buffer-limit replica 512mb 128mb 60
client-output-buffer-limit pubsub 32mb 8mb 60

# ---------------- 观测 ----------------
loglevel notice
logfile ""
slowlog-log-slower-than 10000
slowlog-max-len 1024
latency-monitor-threshold 100
