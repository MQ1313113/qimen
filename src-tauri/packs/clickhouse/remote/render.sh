#!/usr/bin/env bash
# 在目标节点上以 root 执行：按本机硬件生成这个节点的部署文件到 <BASE_DIR>/.incoming。
# 由 Qimen 部署引擎经标准输入调用；参数全部来自环境变量（引擎把清单里的参数和 QIMEN_* 一起送过来）。
# 与原来的控制机渲染（cluster/clickhouse-cluster/lib/render.sh）逐字节等价，见 cluster/tests/pack-ch-render.sh。
#
# 依赖的环境变量（引擎提供）：
#   QIMEN_NODES       每台一行「地址 SSH端口 角色 分片号 副本号 keeper编号」，不适用写 -
#   QIMEN_NODE_HOST   本节点的地址   QIMEN_NODE_ROLES  本节点的角色（逗号分隔）   QIMEN_NODE_INDEX  序号
#   QIMEN_FIELD_SHARD / QIMEN_FIELD_REPLICA / QIMEN_FIELD_KEEPER_ID
#   QIMEN_ASSUME_CPU / QIMEN_ASSUME_MEM_MB  离线测试用：不探测本机硬件，直接按给定值渲染
#   以及清单里的全部参数（CLUSTER_NAME、BASE_DIR、各密码、端口、VIP …）
set -euo pipefail

H=$(hostname)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
need() { [ -n "${!1:-}" ] || die "缺少参数 $1"; }

for v in CLUSTER_NAME BASE_DIR DATA_DIR KEEPER_DIR DEFAULT_PASSWORD APP_USER APP_PASSWORD RO_USER RO_PASSWORD \
  INTERSERVER_PASSWORD CLUSTER_SECRET HAPROXY_STATS_PASSWORD ALLOW_NETWORKS CH_IMAGE KEEPER_IMAGE HAPROXY_IMAGE \
  CH_HTTP_PORT CH_TCP_PORT CH_INTERSERVER_PORT CH_METRICS_PORT KEEPER_PORT KEEPER_RAFT_PORT KEEPER_METRICS_PORT \
  PROXY_HTTP_PORT PROXY_TCP_PORT PROXY_STATS_PORT PROXY_SERVER_MAXCONN PROXY_TIMEOUT MAX_EXECUTION_TIME \
  SYSTEM_LOG_TTL_DAYS QIMEN_NODES QIMEN_NODE_HOST QIMEN_NODE_ROLES; do
  need "$v"

# TLS：用户自己提供证书，引擎把它们传到 <部署目录>/.certs/{cert,key,ca}/ 下（文件名不变）。
# 选了证书 = 打开 TLS：多出 HTTPS（8443）和 Native 安全端口（9440），原来不加密的端口照常能用；
# 证书在 ClickHouse 上，入口（HAProxy）原样转发。
: "${TLS_CERT:=}" "${TLS_KEY:=}" "${TLS_CA:=}" "${TLS_VERIFY_PEER:=false}"
: "${CH_HTTPS_PORT:=8443}" "${CH_TCP_SECURE_PORT:=9440}" "${PROXY_HTTPS_PORT:=8443}" "${PROXY_TCP_SECURE_PORT:=9440}"
TLS_ENABLE=0
if [ -n "$TLS_CERT" ]; then TLS_ENABLE=1; fi
tls_enabled() { [ "$TLS_ENABLE" = 1 ]; }
# tls_node <输出目录>：把用户的文件放成 node.crt / node.key / ca.crt（ClickHouse 的 openSSL 就认这三个）
tls_node() {
  tls_enabled || return 0
  local dest=$1 src="${BASE_DIR%/}/.certs"
  [ -n "$TLS_KEY" ] || die "选了证书却没有选私钥"
  { [ -s "$src/cert/$TLS_CERT" ] && [ -s "$src/key/$TLS_KEY" ]; } || die "节点上找不到传上来的证书或私钥（${src}）"
  if [ -n "$TLS_CA" ] && [ ! -s "$src/ca/$TLS_CA" ]; then die "节点上找不到传上来的 CA 证书（${src}/ca）"; fi
  mkdir -p "$dest"
  ( umask 077
    cat "$src/cert/$TLS_CERT" >"$dest/node.crt"
    cat "$src/key/$TLS_KEY" >"$dest/node.key"
    # 没给 CA 时用证书文件本身（里面带着中间证书）
    if [ -n "$TLS_CA" ]; then cat "$src/ca/$TLS_CA" >"$dest/ca.crt"; else cat "$src/cert/$TLS_CERT" >"$dest/ca.crt"; fi )
  chmod 644 "$dest/ca.crt" "$dest/node.crt"
}
done

# 内存上限（MB）：0 / 留空 = 不限制，生成的东西和没有这个参数时一模一样。
# 大于 0：调优按 min(本机内存, 上限) 算；ClickHouse 自己的总内存上限写成绝对值（上限的 80%）；容器写硬上限（mem_limit）。
: "${MEM_LIMIT_MB:=0}"
case "$MEM_LIMIT_MB" in *[!0-9]*) die "「内存上限」要填数字（MB），0 = 不限制" ;; esac
MEM_LIMIT_MB=$((10#$MEM_LIMIT_MB))
if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "$MEM_LIMIT_MB" -lt 1024 ]; then die "ClickHouse 的「内存上限」至少要 1024（MB）：再小它连启动和后台合并都不够用。0 = 不限制"; fi
mem_limited() { [ "$MEM_LIMIT_MB" -gt 0 ]; }
# 辅助容器的固定上限（只在设了内存上限时写）
KEEPER_MEM_LIMIT_MB=1024
HAPROXY_MEM_LIMIT_MB=512

# ---------- 节点清单（与原来 cluster.conf 的 NODES 同一格式） ----------
N_HOST=(); N_PORT=(); N_ROLES=(); N_SHARD=(); N_REPLICA=(); N_KID=()
NODE_COUNT=0
while IFS= read -r line; do
  line=${line%%#*}
  # shellcheck disable=SC2086
  set -- $line
  [ $# -eq 0 ] && continue
  [ $# -eq 6 ] || die "节点清单格式错误（需 6 列）：$line"
  N_HOST[NODE_COUNT]=$1; N_PORT[NODE_COUNT]=$2; N_ROLES[NODE_COUNT]=$3
  N_SHARD[NODE_COUNT]=$4; N_REPLICA[NODE_COUNT]=$5; N_KID[NODE_COUNT]=$6
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
$QIMEN_NODES
EOF
[ "$NODE_COUNT" -gt 0 ] || die "节点清单为空"

SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do
  [ "${N_HOST[$i]}" = "$QIMEN_NODE_HOST" ] && { SELF=$i; break; }
done
[ -n "$SELF" ] || die "本机 ${QIMEN_NODE_HOST} 不在节点清单里"

MY_ROLES=",$QIMEN_NODE_ROLES,"
has_role() { case "$MY_ROLES" in *",$1,"*) return 0 ;; esac; return 1; }
# 按清单行判断某台节点的角色
row_has() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
idx_with_role() {
  local i out=""
  for ((i = 0; i < NODE_COUNT; i++)); do row_has "$i" "$1" && out="$out $i"; done
  echo "$out"
}
shard_list() {
  local i
  for i in $(idx_with_role ch); do echo "${N_SHARD[$i]}"; done | sort -n | uniq
}

# 本节点的分片 / 副本 / keeper 编号：优先用引擎给的字段，老清单的写法也认
SELF_SHARD=${QIMEN_FIELD_SHARD:-${N_SHARD[$SELF]}}
SELF_REPLICA=${QIMEN_FIELD_REPLICA:-${N_REPLICA[$SELF]}}
SELF_KID=${QIMEN_FIELD_KEEPER_ID:-${N_KID[$SELF]}}

# ---------- 公共 ----------
xml_keeper_nodes() {
  local i
  for i in $(idx_with_role keeper); do
    printf '        <node><host>%s</host><port>%s</port></node>\n' "${N_HOST[$i]}" "$KEEPER_PORT"
  done
}

xml_remote_servers() {
  local s i
  for s in $(shard_list); do
    echo "            <shard>"
    echo "                <internal_replication>true</internal_replication>"
    for i in $(idx_with_role ch); do
      [ "${N_SHARD[$i]}" = "$s" ] || continue
      printf '                <replica><host>%s</host><port>%s</port></replica>\n' "${N_HOST[$i]}" "$CH_TCP_PORT"
    done
    echo "            </shard>"
  done
}

xml_networks() {
  local n
  for n in $ALLOW_NETWORKS; do printf '                <ip>%s</ip>\n' "$n"; done
  # 容器内本机访问（健康检查、运维 client）始终允许
  echo "                <ip>127.0.0.1</ip>"
  echo "                <ip>::1</ip>"
}

xml_system_log_ttl() {
  local t
  for t in query_log query_thread_log part_log trace_log metric_log asynchronous_metric_log; do
    printf '    <%s><ttl>event_date + INTERVAL %s DAY DELETE</ttl></%s>\n' "$t" "$SYSTEM_LOG_TTL_DAYS" "$t"
  done
}

sha256_hex() {
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$1" | sha256sum | awk '{print $1}'
  else
    printf '%s' "$1" | shasum -a 256 | awk '{print $1}'
  fi
}

# ---------- 调优（原 lib/tune.sh） ----------
clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }

tune_ch() {
  local cores=$1 mem_mb=$2 with_keeper=$3
  local mem_b=$((mem_mb * 1024 * 1024))
  local gib=$((1024 * 1024 * 1024))

  # 服务器总内存上限：与 keeper 同机时多留 5% 给 keeper 和系统
  if [ "$with_keeper" = 1 ]; then T_MEM_RATIO=0.8; else T_MEM_RATIO=0.85; fi

  # 并发：每核约 25 个并发查询，HAProxy 侧再做排队削峰
  if [ -n "${MAX_CONCURRENT_QUERIES:-}" ]; then
    T_MAX_CONCURRENT_QUERIES=$MAX_CONCURRENT_QUERIES
  else
    T_MAX_CONCURRENT_QUERIES=$(clamp $((cores * 25)) 200 1000)
  fi
  T_MAX_CONNECTIONS=4096

  # 缓存：mark cache 约内存 8%，[512MiB, 10GiB]
  T_MARK_CACHE=$(clamp $((mem_b * 8 / 100)) $((gib / 2)) $((10 * gib)))
  T_UNCOMPRESSED_CACHE=$((2 * gib))

  # 后台线程池：合并线程≈核数（最少 16），拉取副本数据线程≈核数/2（最少 16）
  T_BG_POOL=$(max "$cores" 16)
  T_BG_FETCHES=$(max $((cores / 2)) 16)
  T_BG_MOVE=8
  T_BG_COMMON=$(max $((cores / 2)) 8)
  T_BG_SCHEDULE=$(max $((cores * 8)) 512)
  T_BG_DISTRIBUTED=$(max "$cores" 16)

  # 单查询资源：内存约 40%，超过 20% 时 GROUP BY / ORDER BY 落盘，避免 OOM
  T_MAX_MEMORY_USAGE=$((mem_b * 40 / 100))
  T_EXTERNAL_SPILL=$((mem_b * 20 / 100))
  T_MAX_THREADS=$(max $((cores / 2)) 4)

  # 设了内存上限：缓存不再有「至少 512MiB」的下限（上限小的时候光缓存就能把容器撑爆），
  # 服务器总内存上限写成绝对值 = 上限的 80%，剩下 20% 留给没被统计到的内存（线程栈、分配器的碎片、页缓存里算在容器头上的那部分）
  T_SERVER_MAX=""
  if mem_limited; then
    T_MARK_CACHE=$(clamp $((mem_b * 8 / 100)) $((64 * 1024 * 1024)) $((10 * gib)))
    T_UNCOMPRESSED_CACHE=$(clamp $((mem_b / 8)) $((64 * 1024 * 1024)) $((2 * gib)))
    T_SERVER_MAX=$((mem_b * 80 / 100))
  fi
}

# ---------- ClickHouse ----------
render_clickhouse() {
  local out=$1 cores=$2 mem_mb=$3
  local host=$QIMEN_NODE_HOST shard=$SELF_SHARD replica=$SELF_REPLICA with_keeper=0
  has_role keeper && with_keeper=1
  tune_ch "$cores" "$mem_mb" "$with_keeper"

  local cd="$out/clickhouse/config.d" ud="$out/clickhouse/users.d"
  mkdir -p "$cd" "$ud" "$out/sql"

  cat >"$cd/network.xml" <<EOF
<clickhouse>
    <listen_host>0.0.0.0</listen_host>
    <listen_try>1</listen_try>
    <http_port>$CH_HTTP_PORT</http_port>
    <tcp_port>$CH_TCP_PORT</tcp_port>
EOF
  if tls_enabled; then
    cat >>"$cd/network.xml" <<EOF
    <https_port>$CH_HTTPS_PORT</https_port>
    <tcp_port_secure>$CH_TCP_SECURE_PORT</tcp_port_secure>
EOF
  fi
  cat >>"$cd/network.xml" <<EOF
    <interserver_http_port>$CH_INTERSERVER_PORT</interserver_http_port>
    <!-- 其他副本通过该地址拉取数据分片，必须是对端可达的地址 -->
    <interserver_http_host>$host</interserver_http_host>
    <interserver_http_credentials>
        <user>interserver</user>
        <password>$INTERSERVER_PASSWORD</password>
    </interserver_http_credentials>
    <max_connections>$T_MAX_CONNECTIONS</max_connections>
    <keep_alive_timeout>30</keep_alive_timeout>
</clickhouse>
EOF

  if tls_enabled; then
    tls_node "$out/clickhouse/tls"
    local mode=none
    case "$TLS_VERIFY_PEER" in yes | y | true | 1) mode=strict ;; esac
    cat >"$cd/openssl.xml" <<EOF
<clickhouse>
    <openSSL>
        <server>
            <certificateFile>/etc/clickhouse-server/tls/node.crt</certificateFile>
            <privateKeyFile>/etc/clickhouse-server/tls/node.key</privateKeyFile>
            <caConfig>/etc/clickhouse-server/tls/ca.crt</caConfig>
            <verificationMode>$mode</verificationMode>
            <loadDefaultCAFile>false</loadDefaultCAFile>
            <cacheSessions>true</cacheSessions>
            <disableProtocols>sslv2,sslv3</disableProtocols>
            <preferServerCiphers>true</preferServerCiphers>
        </server>
    </openSSL>
</clickhouse>
EOF
  fi

  cat >"$cd/cluster.xml" <<EOF
<clickhouse>
    <remote_servers replace="replace">
        <$CLUSTER_NAME>
            <!-- 节点间分布式查询认证，并传递发起查询的真实用户 -->
            <secret>$CLUSTER_SECRET</secret>
$(xml_remote_servers)
        </$CLUSTER_NAME>
    </remote_servers>
    <distributed_ddl>
        <path>/clickhouse/task_queue/ddl</path>
        <pool_size>4</pool_size>
        <task_max_lifetime>604800</task_max_lifetime>
        <max_tasks_in_queue>1000</max_tasks_in_queue>
    </distributed_ddl>
    <!-- 允许 ENGINE = ReplicatedMergeTree() 不写参数 -->
    <default_replica_path>/clickhouse/tables/{shard}/{database}/{table}</default_replica_path>
    <default_replica_name>{replica}</default_replica_name>
</clickhouse>
EOF

  cat >"$cd/macros.xml" <<EOF
<clickhouse>
    <macros>
        <cluster>$CLUSTER_NAME</cluster>
        <shard>$shard</shard>
        <replica>s${shard}r${replica}</replica>
    </macros>
</clickhouse>
EOF

  cat >"$cd/keeper_client.xml" <<EOF
<clickhouse>
    <zookeeper>
$(xml_keeper_nodes)
        <session_timeout_ms>30000</session_timeout_ms>
        <operation_timeout_ms>10000</operation_timeout_ms>
    </zookeeper>
</clickhouse>
EOF

  cat >"$cd/performance.xml" <<EOF
<!-- 由 deploy.sh 按本机 ${cores} 核 / ${mem_mb} MB 内存计算生成 -->
<clickhouse>
    <max_server_memory_usage_to_ram_ratio>$T_MEM_RATIO</max_server_memory_usage_to_ram_ratio>
EOF
  if [ -n "$T_SERVER_MAX" ]; then
    echo "    <!-- 内存上限 ${MEM_LIMIT_MB} MB：两项同时写时 ClickHouse 取小的那个 -->" >>"$cd/performance.xml"
    echo "    <max_server_memory_usage>$T_SERVER_MAX</max_server_memory_usage>" >>"$cd/performance.xml"
  fi
  cat >>"$cd/performance.xml" <<EOF
    <max_concurrent_queries>$T_MAX_CONCURRENT_QUERIES</max_concurrent_queries>
    <mark_cache_size>$T_MARK_CACHE</mark_cache_size>
    <uncompressed_cache_size>$T_UNCOMPRESSED_CACHE</uncompressed_cache_size>

    <background_pool_size>$T_BG_POOL</background_pool_size>
    <background_merges_mutations_concurrency_ratio>2</background_merges_mutations_concurrency_ratio>
    <background_fetches_pool_size>$T_BG_FETCHES</background_fetches_pool_size>
    <background_move_pool_size>$T_BG_MOVE</background_move_pool_size>
    <background_common_pool_size>$T_BG_COMMON</background_common_pool_size>
    <background_schedule_pool_size>$T_BG_SCHEDULE</background_schedule_pool_size>
    <background_distributed_schedule_pool_size>$T_BG_DISTRIBUTED</background_distributed_schedule_pool_size>

    <merge_tree>
        <!-- 异常断电后允许少量损坏分片自动隔离，避免表无法加载 -->
        <max_suspicious_broken_parts>100</max_suspicious_broken_parts>
    </merge_tree>
</clickhouse>
EOF

  cat >"$cd/logger.xml" <<EOF
<clickhouse>
    <logger>
        <level>information</level>
        <log>/var/log/clickhouse-server/clickhouse-server.log</log>
        <errorlog>/var/log/clickhouse-server/clickhouse-server.err.log</errorlog>
        <size>500M</size>
        <count>10</count>
        <console>0</console>
    </logger>
$(xml_system_log_ttl)
</clickhouse>
EOF

  cat >"$cd/prometheus.xml" <<EOF
<clickhouse>
    <prometheus>
        <endpoint>/metrics</endpoint>
        <port>$CH_METRICS_PORT</port>
        <metrics>true</metrics>
        <events>true</events>
        <asynchronous_metrics>true</asynchronous_metrics>
        <errors>true</errors>
    </prometheus>
</clickhouse>
EOF

  cat >"$ud/users.xml" <<EOF
<clickhouse>
    <profiles>
        <default>
            <max_memory_usage>$T_MAX_MEMORY_USAGE</max_memory_usage>
            <max_bytes_before_external_group_by>$T_EXTERNAL_SPILL</max_bytes_before_external_group_by>
            <max_bytes_before_external_sort>$T_EXTERNAL_SPILL</max_bytes_before_external_sort>
            <distributed_ddl_task_timeout>300</distributed_ddl_task_timeout>
            <log_queries>1</log_queries>
        </default>
        <app>
            <max_memory_usage>$T_MAX_MEMORY_USAGE</max_memory_usage>
            <max_bytes_before_external_group_by>$T_EXTERNAL_SPILL</max_bytes_before_external_group_by>
            <max_bytes_before_external_sort>$T_EXTERNAL_SPILL</max_bytes_before_external_sort>
            <max_threads>$T_MAX_THREADS</max_threads>
            <max_execution_time>$MAX_EXECUTION_TIME</max_execution_time>
            <!-- 高并发小批量写入：服务端攒批后落盘，减少小分片与合并压力 -->
            <async_insert>1</async_insert>
            <wait_for_async_insert>1</wait_for_async_insert>
            <log_queries>1</log_queries>
        </app>
        <reader>
            <readonly>1</readonly>
            <max_memory_usage>$T_MAX_MEMORY_USAGE</max_memory_usage>
            <max_bytes_before_external_group_by>$T_EXTERNAL_SPILL</max_bytes_before_external_group_by>
            <max_bytes_before_external_sort>$T_EXTERNAL_SPILL</max_bytes_before_external_sort>
            <max_threads>$T_MAX_THREADS</max_threads>
            <max_execution_time>$MAX_EXECUTION_TIME</max_execution_time>
        </reader>
    </profiles>

    <users>
        <default>
            <password remove="remove"/>
            <password_sha256_hex>$(sha256_hex "$DEFAULT_PASSWORD")</password_sha256_hex>
            <networks replace="replace">
$(xml_networks)
            </networks>
            <profile>default</profile>
            <quota>default</quota>
            <access_management>1</access_management>
            <named_collection_control>1</named_collection_control>
        </default>
        <$APP_USER>
            <password_sha256_hex>$(sha256_hex "$APP_PASSWORD")</password_sha256_hex>
            <networks>
$(xml_networks)
            </networks>
            <profile>app</profile>
            <quota>default</quota>
        </$APP_USER>
        <$RO_USER>
            <password_sha256_hex>$(sha256_hex "$RO_PASSWORD")</password_sha256_hex>
            <networks>
$(xml_networks)
            </networks>
            <profile>reader</profile>
            <quota>default</quota>
        </$RO_USER>
    </users>
</clickhouse>
EOF

  cat >"$out/clickhouse/healthcheck.sh" <<EOF
#!/bin/bash
exec 3<>/dev/tcp/127.0.0.1/$CH_HTTP_PORT || exit 1
printf 'GET /ping HTTP/1.0\r\n\r\n' >&3
grep -q '^Ok' <&3
EOF

  # 容器内 clickhouse-client 默认凭据，便于运维和脚本执行 SQL
  cat >"$out/clickhouse/client.xml" <<EOF
<config>
    <user>default</user>
    <password>$DEFAULT_PASSWORD</password>
    <port>$CH_TCP_PORT</port>
</config>
EOF

  # 冒烟测试用的 SQL（smoke 步骤在任意一台 ch 节点上读它）
  cat >"$out/sql/smoke_test.sql" <<EOF
-- 冒烟测试：建复制表 + 分布式表，写入并校验各副本数据一致（由 Qimen 生成）
DROP DATABASE IF EXISTS chcluster_smoke ON CLUSTER $CLUSTER_NAME SYNC;
CREATE DATABASE chcluster_smoke ON CLUSTER $CLUSTER_NAME;

CREATE TABLE chcluster_smoke.events_local ON CLUSTER $CLUSTER_NAME
(
    ts      DateTime,
    user_id UInt64,
    payload String
)
ENGINE = ReplicatedMergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (user_id, ts);

CREATE TABLE chcluster_smoke.events ON CLUSTER $CLUSTER_NAME
AS chcluster_smoke.events_local
ENGINE = Distributed($CLUSTER_NAME, chcluster_smoke, events_local, cityHash64(user_id));

-- 同步写入分布式表，保证返回时各分片已落盘
INSERT INTO chcluster_smoke.events
SELECT now() - number, number, toString(number)
FROM numbers(100000)
SETTINGS distributed_foreground_insert = 1;
EOF
}

# ---------- Keeper ----------
render_keeper() {
  local out=$1 j
  mkdir -p "$out/keeper"
  {
    cat <<EOF
<clickhouse>
    <logger>
        <level>information</level>
        <log>/var/log/clickhouse-keeper/clickhouse-keeper.log</log>
        <errorlog>/var/log/clickhouse-keeper/clickhouse-keeper.err.log</errorlog>
        <size>200M</size>
        <count>5</count>
        <console>0</console>
    </logger>
    <listen_host>0.0.0.0</listen_host>
    <max_connections>4096</max_connections>
    <keeper_server>
        <tcp_port>$KEEPER_PORT</tcp_port>
        <server_id>${SELF_KID}</server_id>
        <log_storage_path>/var/lib/clickhouse-keeper/coordination/log</log_storage_path>
        <snapshot_storage_path>/var/lib/clickhouse-keeper/coordination/snapshots</snapshot_storage_path>
        <four_letter_word_white_list>conf,cons,crst,envi,ruok,srst,srvr,stat,wchs,dirs,mntr,isro</four_letter_word_white_list>
        <coordination_settings>
            <operation_timeout_ms>10000</operation_timeout_ms>
            <session_timeout_ms>30000</session_timeout_ms>
            <raft_logs_level>warning</raft_logs_level>
            <snapshot_distance>100000</snapshot_distance>
            <snapshots_to_keep>3</snapshots_to_keep>
            <rotate_log_storage_interval>100000</rotate_log_storage_interval>
            <compress_logs>true</compress_logs>
        </coordination_settings>
        <raft_configuration>
EOF
    for j in $(idx_with_role keeper); do
      printf '            <server><id>%s</id><hostname>%s</hostname><port>%s</port></server>\n' \
        "${N_KID[$j]}" "${N_HOST[$j]}" "$KEEPER_RAFT_PORT"
    done
    cat <<EOF
        </raft_configuration>
    </keeper_server>
    <prometheus>
        <endpoint>/metrics</endpoint>
        <port>$KEEPER_METRICS_PORT</port>
        <metrics>true</metrics>
        <events>true</events>
        <asynchronous_metrics>true</asynchronous_metrics>
    </prometheus>
</clickhouse>
EOF
  } >"$out/keeper/keeper_config.xml"
}

# ---------- HAProxy ----------
haproxy_servers() {
  local port=$1 i
  for i in $(idx_with_role ch); do
    printf '    server s%sr%s %s:%s check port %s inter 2s fall 3 rise 2 maxconn %s\n' \
      "${N_SHARD[$i]}" "${N_REPLICA[$i]}" "${N_HOST[$i]}" "$port" "$CH_HTTP_PORT" "$PROXY_SERVER_MAXCONN"
  done
}

render_haproxy() {
  local out=$1
  mkdir -p "$out/haproxy"
  cat >"$out/haproxy/haproxy.cfg" <<EOF
global
    maxconn 100000
    log stdout format raw local0 info
    stats timeout 30s

defaults
    log global
    mode tcp
    option dontlognull
    option redispatch
    retries 3
    timeout connect 5s
    timeout queue 30s
    timeout client $PROXY_TIMEOUT
    timeout server $PROXY_TIMEOUT
    timeout check 3s

# ---------- HTTP 协议 (JDBC/HTTP 客户端) ----------
frontend ch_http
    bind *:$PROXY_HTTP_PORT
    mode http
    option httplog
    option forwardfor
    timeout http-keep-alive 30s
    default_backend ch_http_nodes

backend ch_http_nodes
    mode http
    balance leastconn
    option httpchk GET /ping
    http-check expect status 200
$(haproxy_servers "$CH_HTTP_PORT")

# ---------- Native TCP 协议 (clickhouse-client / native 驱动) ----------
frontend ch_tcp
    bind *:$PROXY_TCP_PORT
    mode tcp
    option tcplog
    option clitcpka
    default_backend ch_tcp_nodes

backend ch_tcp_nodes
    mode tcp
    balance leastconn
    option srvtcpka
    option httpchk GET /ping
    http-check expect status 200
$(haproxy_servers "$CH_TCP_PORT")

# ---------- 状态页与 Prometheus 指标 ----------
frontend stats
    bind *:$PROXY_STATS_PORT
    mode http
    http-request use-service prometheus-exporter if { path /metrics }
    stats enable
    stats uri /stats
    stats refresh 10s
    stats auth admin:$HAPROXY_STATS_PASSWORD
EOF
  if tls_enabled; then
    cat <<EOF >>"$out/haproxy/haproxy.cfg"

# ---------- HTTPS / Native TLS（证书在 ClickHouse 上，入口原样转发） ----------
frontend ch_https
    bind *:$PROXY_HTTPS_PORT
    mode tcp
    option tcplog
    option clitcpka
    default_backend ch_https_nodes

backend ch_https_nodes
    mode tcp
    balance leastconn
    option srvtcpka
$(haproxy_servers "$CH_HTTPS_PORT")

frontend ch_tcp_secure
    bind *:$PROXY_TCP_SECURE_PORT
    mode tcp
    option tcplog
    option clitcpka
    default_backend ch_tcp_secure_nodes

backend ch_tcp_secure_nodes
    mode tcp
    balance leastconn
    option srvtcpka
$(haproxy_servers "$CH_TCP_SECURE_PORT")
EOF
  fi
}

# ---------- keepalived ----------
# 写在 keepalived.conf 第一行的归属标记。一台机器只有一份 keepalived.conf，
# 安装时据此识别“已被别的集群占用”，拒绝覆盖（见 remote/vip.sh）。
keepalived_owner() { echo "clickhouse-cluster/$CLUSTER_NAME"; }

# keepalived 主备通告口令（最多 8 位）。VRRP 的 PASS 认证在网络上是明文，keepalived.conf 也是 644，
# 所以不能直接截取其他密钥的前几位。未配置 VRRP_PASS 时由 CLUSTER_SECRET 单向派生：
# 两台 proxy 算出的结果一致，且无法由它反推出密钥。
vrrp_pass() {
  if [ -n "${VRRP_PASS:-}" ]; then
    printf '%s' "$VRRP_PASS"
  else
    sha256_hex "vrrp:$CLUSTER_NAME:$CLUSTER_SECRET" | cut -c1-8
  fi
}

render_keepalived() {
  local j peer="" prio=100 first=""
  for j in $(idx_with_role proxy); do
    [ -z "$first" ] && first=$j
    [ "$j" != "$SELF" ] && peer=${N_HOST[$j]}
  done
  [ "$SELF" = "$first" ] || prio=90
  mkdir -p "$1/keepalived"
  cat >"$1/keepalived/check_haproxy.sh" <<EOF
#!/bin/bash
# HAProxy 状态端口可连通即认为存活
timeout 2 bash -c 'exec 3<>/dev/tcp/127.0.0.1/$PROXY_STATS_PORT' 2>/dev/null
EOF
  cat >"$1/keepalived/keepalived.conf" <<EOF
# managed-by: $(keepalived_owner)
global_defs {
    router_id ch_proxy_${QIMEN_NODE_HOST}
    script_user root
    enable_script_security
}

vrrp_script chk_haproxy {
    script "/etc/keepalived/check_haproxy.sh"
    interval 2
    timeout 3
    fall 3
    rise 2
}

vrrp_instance VI_CLICKHOUSE {
    state BACKUP
    nopreempt
    interface $VIP_IFACE
    virtual_router_id $VIP_ROUTER_ID
    priority $prio
    advert_int 1
    # 单播通告，兼容禁用组播的云环境
    unicast_src_ip ${QIMEN_NODE_HOST}
    unicast_peer {
        $peer
    }
    authentication {
        auth_type PASS
        auth_pass $(vrrp_pass)
    }
    virtual_ipaddress {
        $VIP dev $VIP_IFACE
    }
    track_script {
        chk_haproxy
    }
}
EOF
}

# ---------- docker compose ----------
render_compose() {
  local out=$1
  cat >"$out/.env" <<EOF
CH_IMAGE=$CH_IMAGE
KEEPER_IMAGE=$KEEPER_IMAGE
HAPROXY_IMAGE=$HAPROXY_IMAGE
DATA_DIR=$DATA_DIR
KEEPER_DIR=$KEEPER_DIR
EOF
  {
    cat <<'EOF'
# 由 Qimen 生成，镜像版本见同目录 .env
x-common: &common
  network_mode: host
  restart: always
  ulimits:
    nofile: { soft: 262144, hard: 262144 }
  logging:
    driver: json-file
    options: { max-size: "100m", max-file: "3" }

services:
EOF
    if has_role keeper; then
      cat <<'EOF'
  keeper:
    <<: *common
    image: ${KEEPER_IMAGE}
    container_name: ch-keeper
    volumes:
      - ./keeper/keeper_config.xml:/etc/clickhouse-keeper/keeper_config.xml:ro
      - ${KEEPER_DIR}/data:/var/lib/clickhouse-keeper
      - ${KEEPER_DIR}/logs:/var/log/clickhouse-keeper
    stop_grace_period: 30s
EOF
      if mem_limited; then echo "    mem_limit: ${KEEPER_MEM_LIMIT_MB}m"; fi
      echo
    fi
    if has_role ch; then
      cat <<'EOF'
  clickhouse:
    <<: *common
    image: ${CH_IMAGE}
    container_name: ch-server
    cap_add: [SYS_NICE, NET_ADMIN, IPC_LOCK, SYS_PTRACE]
    environment:
      CLICKHOUSE_SKIP_USER_SETUP: "1"
    volumes:
      - ./clickhouse/config.d:/etc/clickhouse-server/config.d
      - ./clickhouse/users.d:/etc/clickhouse-server/users.d
      - ./clickhouse/client.xml:/etc/clickhouse-client/config.xml:ro
      - ./clickhouse/healthcheck.sh:/healthcheck.sh:ro
EOF
      if tls_enabled; then echo "      - ./clickhouse/tls:/etc/clickhouse-server/tls:ro"; fi
      cat <<'EOF'
      - ${DATA_DIR}/data:/var/lib/clickhouse
      - ${DATA_DIR}/logs:/var/log/clickhouse-server
    stop_grace_period: 2m
    healthcheck:
      test: ["CMD", "bash", "/healthcheck.sh"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 120s
EOF
      if mem_limited; then echo "    mem_limit: ${MEM_LIMIT_MB}m"; fi
      echo
    fi
    if has_role proxy; then
      cat <<'EOF'
  haproxy:
    <<: *common
    image: ${HAPROXY_IMAGE}
    container_name: ch-haproxy
    user: root
    volumes:
      - ./haproxy/haproxy.cfg:/usr/local/etc/haproxy/haproxy.cfg:ro
EOF
      if mem_limited; then echo "    mem_limit: ${HAPROXY_MEM_LIMIT_MB}m"; fi
      echo
    fi
  } >"$out/docker-compose.yml"
}

# ---------- 入口 ----------
# QIMEN_ALLOW_NONROOT 只给离线比对测试用（在开发机上和旧渲染器逐字节对比），部署时不会设置
if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then
  die "需要 root 权限"
fi

OUT="$BASE_DIR/.incoming"
rm -rf "$OUT"
mkdir -p "$OUT"

if [ -n "${QIMEN_ASSUME_CPU:-}" ] && [ -n "${QIMEN_ASSUME_MEM_MB:-}" ]; then
  cores=$QIMEN_ASSUME_CPU mem=$QIMEN_ASSUME_MEM_MB
else
  cores=$(nproc)
  mem=$(awk '/MemTotal/{print int($2/1024)}' /proc/meminfo)
fi

# 单机集群：几个 ClickHouse 节点挤在一台服务器上，内存和 CPU 按节点数平分（不然每个都以为整台机器归自己）
if [ "${QIMEN_LAYOUT:-}" = local ]; then
  # shellcheck disable=SC2046
  set -- $(idx_with_role ch)
  if [ $# -gt 1 ]; then
    cores=$((cores / $#)); mem=$((mem / $#))
    if [ "$cores" -lt 1 ]; then cores=1; fi
  fi
fi

# 内存上限：先照旧算（本机内存、单机集群按节点数平分），再和上限取小
mem_note=""
if mem_limited; then
  if [ "$mem" -gt "$MEM_LIMIT_MB" ]; then mem=$MEM_LIMIT_MB; fi
  mem_note="；内存上限 ${MEM_LIMIT_MB} MB：ClickHouse 按 ${mem} MB 调优，容器超过上限会被系统杀掉重启"
fi

has_role ch && render_clickhouse "$OUT" "$cores" "$mem"
has_role keeper && render_keeper "$OUT"
if has_role proxy; then
  render_haproxy "$OUT"
  [ -n "${VIP:-}" ] && render_keepalived "$OUT"
fi
render_compose "$OUT"
echo "$cores $mem" >"$OUT/.hardware"
log "已生成 $(find "$OUT" -type f | wc -l | tr -d ' ') 个文件（${cores} 核 / $((mem / 1024)) GB 内存），暂存在 ${OUT}${mem_note}"
