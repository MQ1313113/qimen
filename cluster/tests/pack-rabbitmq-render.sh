#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/rabbitmq/remote/render.sh）和原来控制机上的渲染
# （cluster/mq-cluster 的 ./mq.sh rabbitmq render）对同一份配置生成的每个文件必须一致。
# 唯一的例外是账号定义文件里的密码哈希：原来用随机盐，现在的盐是派生出来的——这里把哈希值遮掉再比对，
# 另外单独验证新的哈希确实是 base64(盐 + sha256(盐 + 密码))，而且每台节点、每次渲染都一样。
# 不连任何主机。TLS 不在比对范围内（新包这一版不支持）。
#
# 用法：/bin/bash cluster/tests/pack-rabbitmq-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/mq-cluster"
NEW="$ROOT/src-tauri/packs/rabbitmq/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-rabbit-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# mk_conf <文件> <VIP> <MEM_SHARE> <业务 vhost> <仲裁副本数> <入口 AMQP 端口> <入口管理端口> <NODES>
mk_conf() {
  cat >"$1" <<EOF
CLUSTER_NAME=rabbit_prod
RABBITMQ_IMAGE=rabbitmq:4.1-management
HAPROXY_IMAGE=haproxy:2.8-alpine
BASE_DIR=/opt/mq/rabbitmq
DATA_DIR=/data/rabbitmq
TZ_NAME=Asia/Shanghai
MEM_SHARE=$3
SSH_USER=root
SSH_KEY=""
TLS_ENABLE=0
ADMIN_USER=admin
ADMIN_PASSWORD=Admin_Pass_12345
APP_USER=app
APP_PASSWORD=App_Pass_12345
APP_VHOST=$4
MONITOR_USER=monitor
MONITOR_PASSWORD=Monitor_Pass_12345
ERLANG_COOKIE=CookieCookie1234567890
STATS_PASSWORD=Stats_Pass_12345
AMQP_PORT=5672
MGMT_PORT=15672
PROM_PORT=15692
PROXY_AMQP_PORT=$6
PROXY_MGMT_PORT=$7
PROXY_AMQPS_PORT=5674
PROXY_STATS_PORT=8405
VIP="$2"
VIP_IFACE=eth0
VIP_ROUTER_ID=61
VRRP_PASS="vrrpPass"
PROXY_TIMEOUT_CLIENT=3h
PROXY_TIMEOUT_SERVER=3h
PROXY_SERVER_MAXCONN=20000
QUORUM_GROUP_SIZE=$5
DELIVERY_LIMIT=20
MEM_WATERMARK=60
DISK_FREE_LIMIT=5GB
MAX_MESSAGE_SIZE=16777216
NODES="$8"
EOF
}

# 注释行里的工具名不同、密码哈希的盐不同，不算差异
normalize() {
  find "$1" -type f | while read -r f; do
    LC_ALL=C sed -E 's/^# 由 (mq\.sh|Qimen) 生成(，镜像版本.*)?/# 由部署工具生成/; s/"password_hash": "[A-Za-z0-9+\/=]+"/"password_hash": "<哈希>"/' "$f" >"$f.norm" && mv "$f.norm" "$f"
  done
}

# hash_ok <definitions.json> <用户> <密码>：哈希是不是 base64(4 字节盐 + sha256(盐 + 密码))
hash_ok() {
  local h hex salt want
  h=$(sed -n "s/.*\"name\": \"$2\", \"password_hash\": \"\([^\"]*\)\".*/\1/p" "$1")
  [ -n "$h" ] || return 1
  hex=$(printf '%s' "$h" | base64 -d 2>/dev/null | od -An -tx1 | tr -d ' \n')
  [ ${#hex} -eq 72 ] || return 1
  salt=${hex:0:8}
  want=$({ printf "$(printf '%s' "$salt" | sed 's/../\\x&/g')"; printf '%s' "$3"; } | shasum -a 256 | awk '{print $1}')
  [ "${hex:8}" = "$want" ]
}

# compare <名称> <核数> <内存GB> <mk_conf 的其余参数…>
compare() {
  local name=$1 cpu=$2 memgb=$3; shift 3
  local nodes=$7
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build" "$work/old/cache"
  mk_conf "$work/rabbitmq.conf" "$@"
  if ! (cd "$work/old" && ./mq.sh rabbitmq -c "$work/rabbitmq.conf" render --assume-cpu "$cpu" --assume-mem-gb "$memgb") >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(grep -v '^$' "$work/old.log" | tail -4)"
    return
  fi
  local build="$work/old/build/rabbitmq-rabbit_prod"
  local table n=0 host port roles first_def=""
  table=$(printf '%s\n' "$nodes" | awk 'NF >= 3 { print $1, $2, $3 }')
  while read -r host port roles; do
    [ -n "${host:-}" ] || continue
    n=$((n + 1))
    ( set -a; . "$work/rabbitmq.conf"; set +a
      unset NODES
      QIMEN_NODES="$table" QIMEN_NODE_HOST="$host" QIMEN_NODE_ROLES="$roles" \
      QIMEN_ASSUME_CPU="$cpu" QIMEN_ASSUME_MEM_MB="$((memgb * 1024))" QIMEN_ALLOW_NONROOT=1 \
      BASE_DIR="$work/new/$host" bash "$NEW" ) >"$work/new-$host.log" 2>&1 \
      || { bad "${host} 的新渲染失败：$(tail -3 "$work/new-$host.log")"; continue; }
    local out="$work/new/$host/.incoming" def="$work/new/$host/.incoming/rabbitmq/definitions.json"
    if [ -f "$def" ]; then
      # 哈希要在遮掉之前验
      if hash_ok "$def" admin Admin_Pass_12345 && hash_ok "$def" app App_Pass_12345 && hash_ok "$def" monitor Monitor_Pass_12345; then
        ok "${host} 的三个密码哈希都对得上（盐 + sha256）"
      else
        bad "${host} 的密码哈希算得不对"
      fi
      cp "$def" "$work/def-$host.json"
      if [ -z "$first_def" ]; then first_def="$work/def-$host.json"
      elif ! cmp -s "$first_def" "$work/def-$host.json"; then bad "${host} 的账号定义文件和别的节点不一样（每台应该完全相同）"; fi
    fi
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
  [ -n "$first_def" ] && ok "各 rabbit 节点的账号定义文件完全相同"
}

SPLIT="
10.0.0.41  22  rabbit
10.0.0.42  22  rabbit
10.0.0.43  22  rabbit
10.0.0.51  22  proxy
10.0.0.52  22  proxy
"
MIXED="
10.0.0.41  22  rabbit,proxy
10.0.0.42  22  rabbit,proxy
10.0.0.43  22  rabbit
"
ONE="
10.0.0.41  22  rabbit
"
NAMES="
mq-a  22  rabbit
mq-b  22  rabbit
mq-c  22  rabbit
mq-lb 22  proxy
"

compare "示例配置（独立 proxy，不带 VIP）" 16 32 "" 100 / 3 5672 15672 "$SPLIT"
compare "独立 proxy + VIP、单独的业务 vhost、与别的服务混部" 8 16 10.0.0.100 60 orders 3 5672 15672 "$SPLIT"
compare "proxy 与 rabbit 同机 + VIP（入口换端口）" 4 8 10.0.0.100 100 / 3 5673 15673 "$MIXED"
compare "单节点（仲裁副本数自动降为 1）" 2 4 "" 100 / 3 5672 15672 "$ONE"
compare "节点写主机名（短名）、单 proxy" 8 16 "" 100 / 5 5672 15672 "$NAMES"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
