#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/rocketmq/remote/render.sh）和原来控制机上的渲染
# （cluster/mq-cluster 的 ./mq.sh rocketmq render）对同一份配置生成的每个文件必须一致。
# 不连任何主机。带 TLS 证书的也比（接入方式 permissive）。
#
# 用法：/bin/bash cluster/tests/pack-rocketmq-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/mq-cluster"
NEW="$ROOT/src-tauri/packs/rocketmq/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-rmq-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# mk_conf <文件> <METRICS 0|1> <MEM_SHARE> <BROKER_HEAP> <自动建topic> <最少同步副本> <NODES>
mk_conf() {
  cat >"$1" <<EOF
CLUSTER_NAME=rmq_prod
ROCKETMQ_IMAGE=apache/rocketmq:5.3.2
DASHBOARD_IMAGE=apacherocketmq/rocketmq-dashboard:2.0.0
BASE_DIR=/opt/mq/rocketmq
DATA_DIR=/data/rocketmq
TZ_NAME=Asia/Shanghai
MEM_SHARE=$3
SSH_USER=root
SSH_KEY=""
TLS_ENABLE=${OLD_TLS:-0}
RMQ_TLS_MODE=${OLD_TLS_MODE:-permissive}
ADMIN_USER=rocketmq
ADMIN_PASSWORD=Admin_Pass_12345
APP_USER=app
APP_PASSWORD=App_Pass_12345
UI_USER=uiadmin
UI_PASSWORD=Ui_Pass_12345
NAMESRV_PORT=9876
CONTROLLER_PORT=9878
BROKER_PORT=10911
HA_PORT=10912
METRICS_PORT=5557
PROXY_METRICS_PORT=5558
GRPC_PORT=8081
PROXY_REMOTING_PORT=8082
DASHBOARD_PORT=8180
FILE_RESERVED_HOURS=72
DELETE_WHEN=04
DISK_MAX_USED_RATIO=85
MAX_MESSAGE_SIZE=4194304
AUTO_CREATE_TOPIC=$5
MIN_INSYNC_REPLICAS=$6
BROKER_HEAP_MB="$4"
NAMESRV_HEAP_MB=""
PROXY_HEAP_MB=""
METRICS_ENABLE=$2
NODES="$7"
EOF
}

# 注释行里的工具名和操作说明不同，不算差异
normalize() {
  find "$1" -type f | while read -r f; do
    LC_ALL=C sed -E 's/^# 由 (mq\.sh|Qimen) 生成(，镜像版本.*)?/# 由部署工具生成/' "$f" >"$f.norm" && mv "$f.norm" "$f"
  done
}

# compare <名称> <核数> <内存GB> <mk_conf 的其余参数…>
compare() {
  local name=$1 cpu=$2 memgb=$3; shift 3
  local metrics=$1 nodes=$6
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build" "$work/old/cache"
  mk_conf "$work/rocketmq.conf" "$@"
  if ! (cd "$work/old" && ./mq.sh rocketmq -c "$work/rocketmq.conf" render --assume-cpu "$cpu" --assume-mem-gb "$memgb") >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(grep -v '^$' "$work/old.log" | tail -4)"
    return
  fi
  local build="$work/old/build/rocketmq-rmq_prod"
  local table n=0 host port roles a1
  table=$(printf '%s\n' "$nodes" | awk 'NF >= 3 { print $1, $2, $3, (NF >= 4 ? $4 : "-") }')
  while read -r host port roles a1; do
    [ -n "${host:-}" ] || continue
    n=$((n + 1))
    # 带 TLS 的：旧工具在控制机上给每台节点签了证书；把它签的那几个文件当成「用户自己提供的」交给新渲染。
    # 旧工具还会多文件一个 node.pem（私钥 + 证书链），RocketMQ 用不着，新的不生成
    local tls_env=""
    if [ "${OLD_TLS:-0}" = 1 ]; then
      tls_env="TLS_CERT=我的证书.crt TLS_KEY=我的证书.key TLS_CA=root-ca.pem TLS_MODE=${OLD_TLS_MODE:-permissive}"
      if [ -d "$build/$host/rocketmq/tls" ]; then
        mkdir -p "$work/new/$host/.certs/cert" "$work/new/$host/.certs/key" "$work/new/$host/.certs/ca"
        cp "$build/$host/rocketmq/tls/node.crt" "$work/new/$host/.certs/cert/我的证书.crt"
        cp "$build/$host/rocketmq/tls/node.key" "$work/new/$host/.certs/key/我的证书.key"
        cp "$build/$host/rocketmq/tls/ca.crt" "$work/new/$host/.certs/ca/root-ca.pem"
        rm -f "$build/$host/rocketmq/tls/node.pem"
      fi
    fi
    ( set -a; . "$work/rocketmq.conf"; set +a
      unset NODES TLS_ENABLE
      # shellcheck disable=SC2086
      if [ -n "$tls_env" ]; then export $tls_env; fi
      if [ "$metrics" = 1 ]; then METRICS_ENABLE=true; else METRICS_ENABLE=false; fi
      export METRICS_ENABLE
      QIMEN_NODES="$table" QIMEN_NODE_HOST="$host" QIMEN_NODE_ROLES="$roles" \
      QIMEN_ASSUME_CPU="$cpu" QIMEN_ASSUME_MEM_MB="$((memgb * 1024))" QIMEN_ALLOW_NONROOT=1 \
      BASE_DIR="$work/new/$host" bash "$NEW" ) >"$work/new-$host.log" 2>&1 \
      || { bad "${host} 的新渲染失败：$(tail -3 "$work/new-$host.log")"; continue; }
    local out="$work/new/$host/.incoming"
    normalize "$build/$host"; normalize "$out"
    if diff -r "$build/$host" "$out" >"$work/diff-$host.txt" 2>&1; then
      ok "${host}（${roles}）的生成文件一致（$(find "$out" -type f | wc -l | tr -d ' ') 个）"
    else
      bad "${host} 的生成文件不一致："
      head -24 "$work/diff-$host.txt" | sed 's/^/        /'
    fi
  done <<EOF
$table
EOF
  [ "$n" -gt 0 ] || bad "没有读到节点清单"
}

EXAMPLE="
10.0.0.31  22  namesrv,broker            broker-a
10.0.0.32  22  namesrv,broker            broker-a
10.0.0.33  22  namesrv,broker,grpc       broker-b
10.0.0.34  22  broker,grpc,dashboard     broker-b
"
SPLIT="
10.0.0.11  22  namesrv
10.0.0.12  22  namesrv
10.0.0.13  22  namesrv
10.0.0.21  22  broker     broker-a
10.0.0.22  22  broker     broker-a
10.0.0.23  22  broker     broker-a
10.0.0.41  22  grpc
10.0.0.42  22  dashboard
"
SMALL="
10.0.0.11  22  namesrv,broker,grpc,dashboard  broker-a
"

compare "示例配置（两个 broker 组，角色混部）" 16 64 1 100 "" false 1 "$EXAMPLE"
compare "角色全部分开、不带监控、与别的服务混部" 8 16 0 60 "" false 2 "$SPLIT"
compare "单机全角色、手工指定堆、自动建 topic" 4 8 1 100 3072 true 1 "$SMALL"
compare "小内存（堆取下限）" 2 4 1 100 "" false 1 "$EXAMPLE"

# Proxy 的 gRPC 端口一定要有证书才起得来。没开 TLS 时要用它自己现签的那张（tlsTestModeEnable=true）：
# 原来固定写 false 又没给证书，真机上 Proxy 一启动就退出（grpc tls set failed: …/conf/tls/rocketmq.key）
pj="$TMP/单机全角色、手工指定堆、自动建 topic/new/10.0.0.11/.incoming/rocketmq/rmq-proxy.json"
grep -q '^  "tlsTestModeEnable": true,$' "$pj" && ! grep -q 'tlsKeyPath' "$pj" && ok "没开 TLS：Proxy 用自己现签的证书（不然它起不来）" || bad "没开 TLS 时 Proxy 的 gRPC 证书设置不对：$(grep -i tls "$pj")"
# Proxy 自己连 broker 时要带上管理员的签名：这个开关默认是关的，关着时上面那行凭据根本不会被用到，
# broker 开着认证就拒绝它——真机上 Proxy 启动时建不了系统 topic、反复重启（create system broadcast topic … failed）
grep -q '^  "enableAclRpcHookForClusterMode": true,$' "$pj" && grep -q '"innerClientAuthenticationCredentials": "{\\"accessKey\\":\\"rocketmq\\"' "$pj" && ok "Proxy 连 broker 时带管理员的签名（开关开着、凭据在）" || bad "Proxy 连 broker 的签名没有打开：$(grep -i -e acl -e inner "$pj")"
if command -v python3 >/dev/null 2>&1; then python3 -I -c 'import json,sys; json.load(open(sys.argv[1]))' "$pj" 2>/dev/null && ok "rmq-proxy.json 是合法的 JSON" || bad "rmq-proxy.json 不是合法的 JSON"; fi

# ---- 带 TLS 证书（接入方式 permissive：明文和加密都收，和原脚本一样） ----
if command -v openssl >/dev/null 2>&1; then
  echo "  （本机的 openssl：$(openssl version)）"
  export OLD_TLS=1 OLD_TLS_MODE=permissive
  compare "TLS：示例配置" 16 64 1 100 "" false 1 "$EXAMPLE"
  compare "TLS：角色全部分开" 8 16 0 60 "" false 2 "$SPLIT"
  f="$TMP/TLS：示例配置/new/10.0.0.31/.incoming"
  grep -q '^tls.server.mode=permissive$' "$f/rocketmq/tls.properties" && grep -q '^tls.server.keyPath=/home/rocketmq/mq-conf/tls/node.key$' "$f/rocketmq/tls.properties" && grep -q '^tls.client.authServer=true$' "$f/rocketmq/tls.properties" \
    && ok "TLS 的配置（tls.properties）：permissive，节点之间互相验证书" || bad "tls.properties 不对"
  grep -q -- '-Dtls.config.file=/home/rocketmq/mq-conf/tls.properties -Dtls.enable=true' "$f/docker-compose.yml" && ok "三个 Java 服务都开了 TLS" || bad "服务的 JAVA_OPT 里没有 TLS"
  pj="$TMP/TLS：示例配置/new/10.0.0.33/.incoming/rocketmq/rmq-proxy.json"
  grep -q '^  "tlsTestModeEnable": false,$' "$pj" && grep -q '^  "tlsKeyPath": "/home/rocketmq/mq-conf/tls/node.key",$' "$pj" && grep -q '^  "tlsCertPath": "/home/rocketmq/mq-conf/tls/node.crt",$' "$pj" \
    && ok "开了 TLS：Proxy 的 gRPC 端口用的是用户的证书和私钥" || bad "开了 TLS 时 Proxy 的 gRPC 证书设置不对：$(grep -i tls "$pj")"
  if command -v python3 >/dev/null 2>&1; then python3 -I -c 'import json,sys; json.load(open(sys.argv[1]))' "$pj" 2>/dev/null && ok "带 TLS 的 rmq-proxy.json 是合法的 JSON" || bad "带 TLS 的 rmq-proxy.json 不是合法的 JSON"; fi
  [ "$(ls "$f/rocketmq/tls" | sort | tr '\n' ' ')" = "ca.crt node.crt node.key " ] && ok "证书三个文件都在（不再生成用不着的 node.pem）" || bad "证书文件不对：$(ls "$f/rocketmq/tls")"
  # 权限要在刚渲染出来的文件上看（上面比对时文件被重写过一遍，权限会变）
  pc="$TMP/permcheck"; mkdir -p "$pc/.certs/cert" "$pc/.certs/key" "$pc/.certs/ca"
  src="$TMP/TLS：示例配置/new/10.0.0.31/.certs"
  cp "$src/cert/我的证书.crt" "$pc/.certs/cert/"; cp "$src/key/我的证书.key" "$pc/.certs/key/"; cp "$src/ca/root-ca.pem" "$pc/.certs/ca/"
  ( set -a; . "$TMP/TLS：示例配置/rocketmq.conf"; set +a; unset NODES TLS_ENABLE
    TLS_CERT=我的证书.crt TLS_KEY=我的证书.key TLS_CA=root-ca.pem TLS_MODE=permissive \
    QIMEN_NODES="10.0.0.31 22 namesrv,broker broker-a" QIMEN_NODE_HOST=10.0.0.31 QIMEN_NODE_ROLES=namesrv,broker \
    QIMEN_ASSUME_CPU=16 QIMEN_ASSUME_MEM_MB=65536 QIMEN_ALLOW_NONROOT=1 BASE_DIR="$pc" bash "$NEW" ) >/dev/null 2>&1
  perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
  [ "$(perm "$pc/.incoming/rocketmq/tls/node.key")" = 600 ] && [ "$(perm "$pc/.incoming/rocketmq/tls/ca.crt")" = 644 ] && ok "私钥只有自己能读，CA 谁都能读" || bad "证书的权限不对"

  export OLD_TLS_MODE=enforcing
  compare "TLS enforcing：只接受加密" 8 16 1 100 "" false 1 "$EXAMPLE"
  grep -q '^tls.server.mode=enforcing$' "$TMP/TLS enforcing：只接受加密/new/10.0.0.31/.incoming/rocketmq/tls.properties" && ok "enforcing：只接受加密连接" || bad "enforcing 的配置不对"
  unset OLD_TLS OLD_TLS_MODE

  work="$TMP/TLS：示例配置"
  out=$( ( set -a; . "$work/rocketmq.conf"; set +a; unset NODES TLS_ENABLE
    TLS_CERT=不存在.crt TLS_KEY=我的证书.key QIMEN_NODES="10.0.0.31 22 namesrv,broker broker-a" QIMEN_NODE_HOST=10.0.0.31 QIMEN_NODE_ROLES=namesrv,broker \
    QIMEN_ASSUME_CPU=16 QIMEN_ASSUME_MEM_MB=65536 QIMEN_ALLOW_NONROOT=1 BASE_DIR="$work/new/10.0.0.31" bash "$NEW" ) 2>&1 ); rc=$?
  [ "$rc" != 0 ] && printf '%s' "$out" | grep -q "找不到传上来的证书或私钥" && ok "证书没传上来：渲染失败并说明原因" || bad "证书没传上来时渲染没有拦住（退出码 ${rc}）：${out}"
else
  echo "  [跳过] 本机没有 openssl，带 TLS 的比对没有跑"
fi

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
