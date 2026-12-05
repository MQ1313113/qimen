#!/usr/bin/env bash
# 生成每个节点的部署文件到 build/<host>/。
# 依赖 common.sh（清单）与 tune.sh（调优参数）。

# ---------- 公共片段 ----------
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

# ---------- ClickHouse ----------
render_clickhouse() {
  local i=$1 out=$2 cores=$3 mem_mb=$4
  local host=${N_HOST[$i]} shard=${N_SHARD[$i]} replica=${N_REPLICA[$i]}
  local with_keeper=0
  has_role "$i" keeper && with_keeper=1
  tune_ch "$cores" "$mem_mb" "$with_keeper"

  local cd="$out/clickhouse/config.d" ud="$out/clickhouse/users.d"
  mkdir -p "$cd" "$ud"

  cat >"$cd/network.xml" <<EOF
<clickhouse>
    <listen_host>0.0.0.0</listen_host>
    <listen_try>1</listen_try>
    <http_port>$CH_HTTP_PORT</http_port>
    <tcp_port>$CH_TCP_PORT</tcp_port>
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
printf 'GET /ping HTTP/1.0\\r\\n\\r\\n' >&3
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
}

# ---------- Keeper ----------
render_keeper() {
  local i=$1 out=$2 j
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
        <server_id>${N_KID[$i]}</server_id>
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
}

# ---------- keepalived ----------
# 写在 keepalived.conf 第一行的归属标记。一台机器只有一份 keepalived.conf，
# push 时据此识别“已被别的集群占用”，拒绝覆盖（见 deploy.sh cmd_push）。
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
  local i=$1 out=$2 j peer="" prio=100 first=""
  for j in $(idx_with_role proxy); do
    [ -z "$first" ] && first=$j
    [ "$j" != "$i" ] && peer=${N_HOST[$j]}
  done
  [ "$i" = "$first" ] || prio=90
  mkdir -p "$out/keepalived"
  cat >"$out/keepalived/check_haproxy.sh" <<EOF
#!/bin/bash
# HAProxy 状态端口可连通即认为存活
timeout 2 bash -c 'exec 3<>/dev/tcp/127.0.0.1/$PROXY_STATS_PORT' 2>/dev/null
EOF
  cat >"$out/keepalived/keepalived.conf" <<EOF
# managed-by: $(keepalived_owner)
global_defs {
    router_id ch_proxy_${N_HOST[$i]}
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
    unicast_src_ip ${N_HOST[$i]}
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
  local i=$1 out=$2
  cat >"$out/.env" <<EOF
CH_IMAGE=$CH_IMAGE
KEEPER_IMAGE=$KEEPER_IMAGE
HAPROXY_IMAGE=$HAPROXY_IMAGE
DATA_DIR=$DATA_DIR
KEEPER_DIR=$KEEPER_DIR
EOF
  {
    cat <<'EOF'
# 由 deploy.sh 生成，镜像版本见同目录 .env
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
    if has_role "$i" keeper; then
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
    fi
    if has_role "$i" ch; then
      cat <<EOF
  clickhouse:
    <<: *common
    image: \${CH_IMAGE}
    container_name: ch-server
    cap_add: [SYS_NICE, NET_ADMIN, IPC_LOCK, SYS_PTRACE]
    environment:
      CLICKHOUSE_SKIP_USER_SETUP: "1"
    volumes:
      - ./clickhouse/config.d:/etc/clickhouse-server/config.d
      - ./clickhouse/users.d:/etc/clickhouse-server/users.d
      - ./clickhouse/client.xml:/etc/clickhouse-client/config.xml:ro
      - ./clickhouse/healthcheck.sh:/healthcheck.sh:ro
      - \${DATA_DIR}/data:/var/lib/clickhouse
      - \${DATA_DIR}/logs:/var/log/clickhouse-server
    stop_grace_period: 2m
    healthcheck:
      test: ["CMD", "bash", "/healthcheck.sh"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 120s

EOF
    fi
    if has_role "$i" proxy; then
      cat <<'EOF'
  haproxy:
    <<: *common
    image: ${HAPROXY_IMAGE}
    container_name: ch-haproxy
    user: root
    volumes:
      - ./haproxy/haproxy.cfg:/usr/local/etc/haproxy/haproxy.cfg:ro

EOF
    fi
  } >"$out/docker-compose.yml"
}

# render_node <下标> <输出根目录> <cores> <mem_mb>
render_node() {
  local i=$1 root=$2 cores=$3 mem_mb=$4
  local out="$root/${N_HOST[$i]}"
  rm -rf "$out"
  mkdir -p "$out"
  has_role "$i" ch && render_clickhouse "$i" "$out" "$cores" "$mem_mb"
  has_role "$i" keeper && render_keeper "$i" "$out"
  if has_role "$i" proxy; then
    render_haproxy "$out"
    [ -n "$VIP" ] && render_keepalived "$i" "$out"
  fi
  render_compose "$i" "$out"
  echo "$cores $mem_mb" >"$out/.hardware"
}
