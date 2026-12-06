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
TLS_ENABLE=${OLD_TLS:-0}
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
    # 带 TLS 的：旧工具在控制机上给每台节点签了证书；把它签的那几个文件当成「用户自己提供的」交给新渲染
    # （引擎会把用户选的文件传到 <部署目录>/.certs/ 下），这样两边连证书文件都能比
    local tls_env=""
    if [ "${OLD_TLS:-0}" = 1 ]; then
      tls_env="TLS_CERT=我的证书.crt TLS_KEY=我的证书.key TLS_CA=root-ca.pem ${NEW_TLS_ENV:-}"
      if [ -d "$build/$host/rabbitmq/tls" ]; then
        mkdir -p "$work/new/$host/.certs/cert" "$work/new/$host/.certs/key" "$work/new/$host/.certs/ca"
        cp "$build/$host/rabbitmq/tls/node.crt" "$work/new/$host/.certs/cert/我的证书.crt"
        cp "$build/$host/rabbitmq/tls/node.key" "$work/new/$host/.certs/key/我的证书.key"
        cp "$build/$host/rabbitmq/tls/ca.crt" "$work/new/$host/.certs/ca/root-ca.pem"
        # 旧工具另外拼的「私钥 + 证书链」合订本 RabbitMQ 用不着，新的不再生成（少放一份私钥）
        rm -f "$build/$host/rabbitmq/tls/node.pem"
      fi
    fi
    ( set -a; . "$work/rabbitmq.conf"; set +a
      unset NODES
      # shellcheck disable=SC2086
      if [ -n "$tls_env" ]; then export $tls_env; fi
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

# ---- 带 TLS 证书 ----
if command -v openssl >/dev/null 2>&1; then
  export OLD_TLS=1
  compare "TLS + 独立 proxy + VIP" 8 16 10.0.0.100 100 / 3 5672 15672 "$SPLIT"
  compare "TLS + proxy 与 rabbit 同机（入口换端口）" 4 8 10.0.0.100 100 / 3 5673 15673 "$MIXED"
  f="$TMP/TLS + 独立 proxy + VIP/new/10.0.0.41/.incoming"
  grep -q '^listeners.ssl.default = 5671$' "$f/rabbitmq/rabbitmq.conf" && grep -q '^ssl_options.verify = verify_none$' "$f/rabbitmq/rabbitmq.conf" && grep -q '^ssl_options.fail_if_no_peer_cert = false$' "$f/rabbitmq/rabbitmq.conf" \
    && ok "选了证书：多出 AMQPS 监听，不要求客户端证书" || bad "rabbitmq.conf 里的 TLS 不对"
  [ ! -e "$f/rabbitmq/tls/node.pem" ] && [ -s "$f/rabbitmq/tls/node.key" ] && ok "证书按固定名字放好；不另外生成带私钥的合订本" || bad "证书文件不对"
  perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
  f="$TMP/TLS + 独立 proxy + VIP/new/10.0.0.51/.incoming"
  grep -q 'bind \*:5674' "$f/haproxy/haproxy.cfg" && grep -q 'server .* 10.0.0.41:5671 ' "$f/haproxy/haproxy.cfg" && [ ! -e "$f/rabbitmq" ] && ok "入口多出 AMQPS 端口（原样转给节点，证书不放在入口节点上）" || bad "入口的 AMQPS 不对"

  # 双向认证：旧工具没有这个开关，只验新渲染自己
  work="$TMP/TLS + 独立 proxy + VIP"
  render_new() { # <额外的环境变量…>
    ( set -a; . "$work/rabbitmq.conf"; set +a; unset NODES
      for kv in "$@"; do export "$kv"; done
      QIMEN_NODES="10.0.0.41 22 rabbit" QIMEN_NODE_HOST=10.0.0.41 QIMEN_NODE_ROLES=rabbit QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=16384 QIMEN_ALLOW_NONROOT=1 \
      BASE_DIR="$work/new/10.0.0.41" bash "$NEW" ) 2>&1
  }
  out=$(render_new TLS_CERT=我的证书.crt TLS_KEY=我的证书.key TLS_CA=root-ca.pem TLS_VERIFY_PEER=true); rc=$?
  f="$work/new/10.0.0.41/.incoming"
  [ "$rc" = 0 ] && grep -q '^ssl_options.verify = verify_peer$' "$f/rabbitmq/rabbitmq.conf" && grep -q '^ssl_options.fail_if_no_peer_cert = true$' "$f/rabbitmq/rabbitmq.conf" && cmp -s "$f/rabbitmq/tls/ca.crt" "$work/new/10.0.0.41/.certs/ca/root-ca.pem" \
    && ok "双向认证：要求客户端证书，用用户给的 CA 来验" || bad "双向认证的配置不对（退出码 ${rc}）：${out}"
  [ "$(perm "$f/rabbitmq/tls/node.key")" = 600 ] && [ "$(perm "$f/rabbitmq/tls/node.crt")" = 600 ] && ok "证书和私钥的权限是 600" || bad "证书或私钥的权限不是 600"
  out=$(render_new TLS_CERT=我的证书.crt TLS_KEY=我的证书.key TLS_CA=); rc=$?
  [ "$rc" = 0 ] && cmp -s "$f/rabbitmq/tls/ca.crt" "$work/new/10.0.0.41/.certs/cert/我的证书.crt" && ok "没给 CA：用证书文件本身（里面带着中间证书）" || bad "没给 CA 时 ca.crt 不对（退出码 ${rc}）：${out}"
  out=$(render_new TLS_CERT=不存在.crt TLS_KEY=我的证书.key TLS_CA=); rc=$?
  [ "$rc" != 0 ] && printf '%s' "$out" | grep -q "找不到传上来的证书或私钥" && ok "证书没传上来：渲染失败并说明原因" || bad "证书没传上来时渲染没有拦住（退出码 ${rc}）：${out}"
  unset OLD_TLS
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
