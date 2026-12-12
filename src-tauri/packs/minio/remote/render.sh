#!/usr/bin/env bash
# 在目标节点上以 root 执行：生成这个节点的部署文件到 <BASE_DIR>/.incoming
# （docker-compose.yml、.env、minio/minio.env、minio/endpoints.txt、haproxy/haproxy.cfg）。
# 由 Qimen 部署引擎经标准输入调用；参数全部来自环境变量。
#
# MinIO 怎么组集群：每台节点的启动命令里都列出**全部**节点的全部硬盘（http://地址:端口/dataN），而且各台列的要一模一样；
# 节点拿列表里的地址和自己网卡上的地址比，认出哪几块是自己的。所以这里按服务器清单的顺序拼，每台算出来的都相同。
# 只有一台时不用写地址，直接列本机的目录（单机模式）。
set -euo pipefail

H=$(hostname)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
need() { [ -n "${!1:-}" ] || die "缺少参数 $1"; }
for v in CLUSTER_NAME BASE_DIR DATA_DIR TZ_NAME MINIO_IMAGE HAPROXY_IMAGE ROOT_USER ROOT_PASSWORD API_PORT CONSOLE_PORT \
  PROXY_API_PORT PROXY_CONSOLE_PORT PROXY_STATS_PORT STATS_PASSWORD DRIVES_PER_NODE QIMEN_NODES QIMEN_NODE_HOST QIMEN_NODE_ROLES; do
  need "$v"
done
if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then die "需要 root 权限"; fi   # QIMEN_ALLOW_NONROOT 只给离线测试用
case "$DRIVES_PER_NODE" in '' | *[!0-9]*) die "「每台的硬盘数」要填数字" ;; esac
if [ "$DRIVES_PER_NODE" -lt 1 ] || [ "$DRIVES_PER_NODE" -gt 16 ]; then die "「每台的硬盘数」要在 1～16 之间"; fi
# 内存上限（MB）：0 / 留空 = 不限制，生成的东西和没有这个参数时一模一样。
# 大于 0：MinIO 的容器写硬上限（mem_limit），并用 GOMEMLIMIT 告诉它的运行时「到上限的 85% 就抓紧回收内存」，
# 这样它平时会自己压在上限以内，而不是一路涨到被系统杀掉。入口（HAProxy）固定 512MB。
: "${MEM_LIMIT_MB:=0}"
case "$MEM_LIMIT_MB" in *[!0-9]*) die "「内存上限」要填数字（MB），0 = 不限制" ;; esac
MEM_LIMIT_MB=$((10#$MEM_LIMIT_MB))
if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "$MEM_LIMIT_MB" -lt 512 ]; then die "MinIO 的「内存上限」至少要 512（MB）：再小它一有并发请求就会被杀。0 = 不限制"; fi
mem_limited() { [ "$MEM_LIMIT_MB" -gt 0 ]; }
GO_MEM_MB=$((MEM_LIMIT_MB * 85 / 100))
HAPROXY_MEM_LIMIT_MB=512

# ---- 节点清单（每行「地址 SSH端口 角色」）----
N_HOST=(); N_ROLES=(); NODE_COUNT=0
while read -r host _ roles _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
$QIMEN_NODES
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",$QIMEN_NODE_ROLES," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }

# 全部硬盘的列表，每行一个。各台节点算出来的必须一模一样
endpoints() {
  local i d
  if [ "$(count_role minio)" -le 1 ]; then
    for ((d = 1; d <= DRIVES_PER_NODE; d++)); do echo "/data$d"; done
  else
    for i in $(idx_with_role minio); do
      for ((d = 1; d <= DRIVES_PER_NODE; d++)); do echo "http://${N_HOST[$i]}:$API_PORT/data$d"; done
    done
  fi
}

compose_header() {
  cat <<EOF
# 由 Qimen 生成，镜像版本见同目录 .env；修改请改部署参数后执行「更新配置」→「滚动重启」
name: $1

x-common: &common
  network_mode: host
  restart: always
  ulimits:
    nofile: { soft: 655350, hard: 655350 }
  logging:
    driver: json-file
    options: { max-size: "100m", max-file: "5" }

services:
EOF
}

minio_service() {
  local e d args=""
  while read -r e; do
    [ -n "$e" ] || continue
    args="$args, \"$e\""
  done <<EOF
$(endpoints)
EOF
  cat <<EOF
  minio:
    <<: *common
    image: \${MINIO_IMAGE}
    container_name: minio
    env_file: ./minio/minio.env
    command: ["server", "--address", ":$API_PORT", "--console-address", ":$CONSOLE_PORT"$args]
    volumes:
EOF
  for ((d = 1; d <= DRIVES_PER_NODE; d++)); do echo "      - \${DATA_DIR}/data$d:/data$d"; done
  cat <<EOF
    stop_grace_period: 1m
    healthcheck:
      test: ["CMD-SHELL", "curl -fsS -m 3 -o /dev/null http://127.0.0.1:$API_PORT/minio/health/live 2>/dev/null || bash -c 'exec 3<>/dev/tcp/127.0.0.1/$API_PORT'"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 60s
EOF
  if mem_limited; then echo "    mem_limit: ${MEM_LIMIT_MB}m"; fi
  echo
}

haproxy_service() {
  cat <<EOF
  haproxy:
    <<: *common
    image: \${HAPROXY_IMAGE}
    container_name: minio-haproxy
    user: root
    volumes:
      - ./haproxy:/usr/local/etc/haproxy:ro
    healthcheck:
      test: ["CMD-SHELL", "wget -q -O /dev/null http://127.0.0.1:$PROXY_STATS_PORT/metrics"]
      interval: 30s
      timeout: 5s
      retries: 3
EOF
  if mem_limited; then echo "    mem_limit: ${HAPROXY_MEM_LIMIT_MB}m"; fi
  echo
}

# 入口：S3 和管理界面各一个端口，原样转发（不拆 HTTP：大文件上传、签名都不受影响），只分给健康检查通过的节点
render_haproxy() {
  local out=$1 i k
  mkdir -p "$out/haproxy"
  {
    cat <<EOF
# 由 Qimen 生成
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
    timeout client 1h
    timeout server 1h
    timeout check 3s

# ---------- S3 接口 ----------
frontend s3
    bind *:$PROXY_API_PORT
    default_backend s3

backend s3
    balance leastconn
    option httpchk
    http-check send meth GET uri /minio/health/live
    http-check expect status 200
EOF
    k=1
    for i in $(idx_with_role minio); do
      echo "    server minio$k ${N_HOST[$i]}:$API_PORT check inter 3s fall 3 rise 2"
      k=$((k + 1))
    done
    cat <<EOF

# ---------- 管理界面（同一个来源固定到同一台；健康检查借用 S3 端口） ----------
frontend console
    bind *:$PROXY_CONSOLE_PORT
    default_backend console

backend console
    balance source
    option httpchk
    http-check send meth GET uri /minio/health/live
    http-check expect status 200
EOF
    k=1
    for i in $(idx_with_role minio); do
      echo "    server minio$k ${N_HOST[$i]}:$CONSOLE_PORT check port $API_PORT inter 3s fall 3 rise 2"
      k=$((k + 1))
    done
    cat <<EOF

# ---------- 状态页与 Prometheus 指标 ----------
frontend stats
    bind *:$PROXY_STATS_PORT
    mode http
    http-request use-service prometheus-exporter if { path /metrics }
    stats enable
    stats uri /stats
    stats refresh 10s
    stats auth admin:$STATS_PASSWORD
EOF
  } >"$out/haproxy/haproxy.cfg"
}

OUT="${BASE_DIR%/}/.incoming"
rm -rf "$OUT"
mkdir -p "$OUT"
cat >"$OUT/.env" <<EOF
MINIO_IMAGE=$MINIO_IMAGE
HAPROXY_IMAGE=$HAPROXY_IMAGE
DATA_DIR=$DATA_DIR
EOF
{
  compose_header "minio-$CLUSTER_NAME"
  if my_role minio; then minio_service; fi
  if my_role proxy; then haproxy_service; fi
} >"$OUT/docker-compose.yml"

if my_role minio; then
  mkdir -p "$OUT/minio"
  ( umask 077
    cat >"$OUT/minio/minio.env" <<EOF
MINIO_ROOT_USER=$ROOT_USER
MINIO_ROOT_PASSWORD=$ROOT_PASSWORD
TZ=$TZ_NAME
EOF
    if mem_limited; then echo "GOMEMLIMIT=${GO_MEM_MB}MiB" >>"$OUT/minio/minio.env"; fi
  )
  endpoints >"$OUT/minio/endpoints.txt"
fi
if my_role proxy; then
  [ "$(count_role minio)" -ge 1 ] || die "没有 MinIO 节点，入口没有东西可转发"
  ( umask 077; render_haproxy "$OUT" )
fi

n=$(endpoints | wc -l | tr -d ' ')
if mem_limited && my_role minio; then log "内存上限 ${MEM_LIMIT_MB} MB：容器超过它会被系统杀掉重启；MinIO 到 ${GO_MEM_MB} MB 就开始抓紧回收内存"; fi
if my_role minio; then
  if [ "$(count_role minio)" -le 1 ]; then
    log "已生成配置（单机，${n} 块盘），暂存在 ${OUT}"
  else
    log "已生成配置（$(count_role minio) 台 × ${DRIVES_PER_NODE} 块盘 = ${n} 块），暂存在 ${OUT}"
  fi
else
  log "已生成入口的配置（后面挂 $(count_role minio) 台 MinIO），暂存在 ${OUT}"
fi
