#!/usr/bin/env bash
# 冒烟测试。在每台 EMQX 节点上执行，但只有种子节点真的动手：
#   1. 集群节点都在运行；2. 在种子节点发布一条保留消息，到其余每个节点都能读到（集群数据同步）；
#   3. 经入口（VIP / 第一台入口节点）和各节点直连做 MQTT 登录：正确账号能连、错误密码和匿名被拒绝。
# 测试账号和测试消息用完即删。HAProxy 后端由下一步在入口节点上检查。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
# ---- 节点清单（每行「内网IP SSH端口 角色 类型」；类型没填按 core）----
N_IP=(); N_ROLES=(); N_TYPE=(); NODE_COUNT=0
while read -r ip _ roles type _; do
  [ -n "${ip:-}" ] || continue
  N_IP[NODE_COUNT]=$ip; N_ROLES[NODE_COUNT]=$roles
  if [ "${type:--}" = - ]; then N_TYPE[NODE_COUNT]=core; else N_TYPE[NODE_COUNT]=$type; fi
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
# 种子节点：清单里第一个 core。集群从它开始组建，初始化账号、冒烟测试也只在它上面做
seed_ip() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" emqx && [ "${N_TYPE[$i]}" = core ]; then echo "${N_IP[$i]}"; return 0; fi; done; }
emqx_ips() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" emqx; then echo "${N_IP[$i]}"; fi; done; }
lb_ips() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" lb; then echo "${N_IP[$i]}"; fi; done; }
# ---- EMQX 管理接口：在本机的 emqx 容器里调 REST API；凭据和请求体走标准输入，不进命令行 ----
# emqx_api <节点IP> <METHOD> <路径> [JSON]  输出：响应体，最后一行是 HTTP 状态码
emqx_api() {
  local ip=$1 m=$2 p=$3 body=${4:-} cfg
  cfg="user = \"$API_KEY:$API_SECRET\""
  if [ -n "$body" ]; then
    cfg="$cfg
header = \"Content-Type: application/json\"
data-binary = \"$(printf '%s' "$body" | sed 's/\\/\\\\/g; s/"/\\"/g')\""
  fi
  docker exec -i "emqx${QIMEN_SUFFIX:-}" curl -sS -m 15 -K - -X "$m" -w '\n%{http_code}' "http://$ip:${DASHBOARD_PORT:-18083}/api/v5$p" <<<"$cfg"
}
api_code() { printf '%s\n' "$1" | tail -n 1; }
api_body() { printf '%s\n' "$1" | sed '$d'; }
h=${QIMEN_NODE_HOST:?}
if [ "$(seed_ip)" != "$h" ]; then echo "不是种子节点，这一步跳过"; exit 0; fi

# ---- 用 bash /dev/tcp 发 MQTT 3.1.1 CONNECT，输出 CONNACK 返回码（不依赖任何 MQTT 客户端）----
#   0 = 成功   4 = 用户名或密码错误   5 = 未授权   closed = 服务端直接断开   unreachable = TCP 不通
mqtt_connect() { # <host> <port> <clientid> [username] [password]
  local host=$1 port=$2 cid=$3 user=${4:-} pass=${5:-} flags=2 tmp len resp rc
  hex() { printf "\\x$(printf %02x "$1")"; }
  w16() { hex $(($1 >> 8)); hex $(($1 & 255)); }
  wstr() { w16 ${#1}; printf '%s' "$1"; }
  varint() { local n=$1 b; while :; do b=$((n % 128)); n=$((n / 128)); [ $n -gt 0 ] && b=$((b | 128)); hex $b; [ $n -gt 0 ] || break; done; }
  [ -n "$user" ] && flags=$((flags | 128))
  [ -n "$pass" ] && flags=$((flags | 64))
  tmp=$(mktemp)
  { wstr MQTT; hex 4; hex $flags; w16 30; wstr "$cid"; [ -n "$user" ] && wstr "$user"; [ -n "$pass" ] && wstr "$pass"; true; } >"$tmp"
  len=$(wc -c <"$tmp" | tr -d ' ')
  { hex 16; varint "$len"; cat "$tmp"; } >"$tmp.pkt"
  rc=0
  resp=$(timeout 8 bash -c 'exec 3<>"/dev/tcp/$1/$2" || exit 9; cat "$3" >&3; head -c 4 <&3 | od -An -tx1' _ "$host" "$port" "$tmp.pkt" 2>/dev/null) || rc=$?
  rm -f "$tmp" "$tmp.pkt"
  resp=$(printf '%s' "$resp" | tr -d ' \n')
  if [ "$rc" -eq 9 ]; then echo unreachable; return 0; fi
  case $resp in 2002????) echo $((16#${resp:6:2})) ;; *) echo closed ;; esac
}

expect=$(emqx_ips | wc -l | tr -d ' ')
r=$(emqx_api "$h" GET /nodes) || die "管理接口调不通"
n=$(api_body "$r" | grep -o '"node_status" *: *"running"' | wc -l | tr -d ' ')
[ "$n" = "$expect" ] || die "集群节点不齐（${n}/${expect} 在运行），先用「状态」命令排查"
echo "集群 ${expect} 个节点均为 running"

# 1. 跨节点数据同步
topic="emqxcluster/smoke/$(date +%s)$RANDOM"; payload="smoke-$RANDOM$RANDOM"
b64=$(printf '%s' "$payload" | base64)
enc=$(printf '%s' "$topic" | sed 's#/#%2F#g')
r=$(emqx_api "$h" POST /publish "{\"topic\":\"$topic\",\"payload\":\"$payload\",\"qos\":1,\"retain\":true}")
case $(api_code "$r") in 200|202) ;; *) die "发布测试消息失败（HTTP $(api_code "$r")）：$(api_body "$r")" ;; esac
for ip in $(emqx_ips); do
  got=""
  for ((t = 0; t < 10; t++)); do
    r=$(emqx_api "$ip" GET "/mqtt/retainer/message/$enc") || true
    if [ "$(api_code "$r")" = 200 ] && api_body "$r" | grep -q "\"$b64\""; then got=1; break; fi
    sleep 1
  done
  [ -n "$got" ] || { emqx_api "$h" DELETE "/mqtt/retainer/message/$enc" >/dev/null 2>&1 || true; die "$ip 读不到种子节点发布的保留消息，集群数据同步异常"; }
  echo "$ip 读到跨节点保留消息"
done
emqx_api "$h" DELETE "/mqtt/retainer/message/$enc" >/dev/null 2>&1 || true

# 2. MQTT 接入与认证：经入口，以及各节点直连
if [ -n "${VIP:-}" ]; then entry=$VIP; else entry=$(lb_ips | head -n 1); fi
[ -n "$entry" ] || entry=$h
targets="$entry:${MQTT_PORT:-1883}"
if is_yes "${DIRECT_LISTENER:-true}"; then for ip in $(emqx_ips); do targets="$targets $ip:${MQTT_PORT:-1883}"; done; fi
AUTHN_PATH=/authentication/password_based:built_in_database
tu="smoke_$RANDOM" tp="Smoke_$( (LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom 2>/dev/null || true) | head -c 16)"
cleanup() { is_yes "${ALLOW_ANONYMOUS:-false}" || emqx_api "$h" DELETE "$AUTHN_PATH/users/$tu" >/dev/null 2>&1 || true; }
if ! is_yes "${ALLOW_ANONYMOUS:-false}"; then
  r=$(emqx_api "$h" POST "$AUTHN_PATH/users" "{\"user_id\":\"$tu\",\"password\":\"$tp\",\"is_superuser\":false}")
  case $(api_code "$r") in 200|201) ;; *) die "创建测试账号失败（HTTP $(api_code "$r")）" ;; esac
  trap cleanup EXIT
fi
for tgt in $targets; do
  th=${tgt%:*}; tpo=${tgt#*:}
  if is_yes "${ALLOW_ANONYMOUS:-false}"; then
    rc=$(mqtt_connect "$th" "$tpo" "smoke-anon-$RANDOM")
    [ "$rc" = 0 ] || die "从 $h 连接 $tgt 失败：$rc"
    echo "$tgt 匿名连接成功（已允许匿名接入）"
    continue
  fi
  rc=$(mqtt_connect "$th" "$tpo" "smoke-$RANDOM" "$tu" "$tp")
  [ "$rc" = 0 ] || die "从 $h 用测试账号连接 $tgt 失败：$rc"
  rc=$(mqtt_connect "$th" "$tpo" "smoke-$RANDOM" "$tu" "wrong_password")
  [ "$rc" != 0 ] || die "$tgt 错误密码竟然连接成功，认证未生效"
  rc=$(mqtt_connect "$th" "$tpo" "smoke-anon-$RANDOM")
  [ "$rc" != 0 ] || die "$tgt 匿名连接竟然成功，认证未生效"
  echo "$tgt 账号连接成功，错误密码与匿名连接被拒绝"
done
echo "冒烟测试通过：集群同步、认证均正常"
