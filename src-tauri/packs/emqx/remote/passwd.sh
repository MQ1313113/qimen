#!/usr/bin/env bash
# 修改账号密码。在每台 EMQX 节点上执行，但只有种子节点真的动手（账号存在集群共享的库里，一台上改、所有节点都生效）。
#
#   ACCOUNT        mqtt（业务系统、设备连 MQTT 用的连接账号）/ dashboard（Dashboard 的 admin）/ stats（HAProxy 状态页，不在 EMQX 里）
#   NEW_PASSWORD   新密码（引擎保证有值、合规）
#
# Dashboard 的密码：先用 Qimen 里保存的旧密码登录管理接口、调「修改密码」，再用新密码真的登录一次。
# 凭据和请求体都经标准输入交给容器里的 curl（-K -），不出现在任何命令行上。
# 旧密码登录不上（有人在 Dashboard 里改过）时退回 `emqx ctl admins passwd`（重设，不要旧密码）：
# 新密码经环境变量传进容器、由容器里的 shell 展开——不出现在这台服务器上 docker 的命令行里，
# 但容器里那条 emqx ctl 命令自己带着它一两秒。
# （管理接口的 API Key 不能用来改 Dashboard 账号：EMQX 对 /users 一律拒绝 API Key。）
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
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
# 种子节点：清单里第一个 core
seed_ip() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" emqx && [ "${N_TYPE[$i]}" = core ]; then echo "${N_IP[$i]}"; return 0; fi; done; }
lb_count() { local i n=0; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" lb; then n=$((n + 1)); fi; done; echo "$n"; }

h=${QIMEN_NODE_HOST:?}
[ -n "${ACCOUNT:-}" ] || die "缺少参数 ACCOUNT（改哪个账号）"
[ -n "${NEW_PASSWORD:-}" ] || die "缺少新密码"
case "$NEW_PASSWORD" in *[!A-Za-z0-9_@#%+=.,-]*) die "新密码里有不能用的字符（只能含字母、数字和 _@#%+=.,-）。没有改" ;; esac
C="emqx${QIMEN_SUFFIX:-}"
USER_NAME=admin

is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
lb_first() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" lb; then echo "${N_IP[$i]}"; return 0; fi; done; }
# ---- MQTT 连接账号：在内置数据库认证里改它的密码，再用新密码真的连一次 MQTT ----
# emqx_api <METHOD> <路径> [JSON]  输出：响应体，最后一行是 HTTP 状态码。凭据和请求体走标准输入，不进命令行
emqx_api() {
  local m=$1 p=$2 body=${3:-} cfg
  cfg="user = \"$API_KEY:$API_SECRET\""
  if [ -n "$body" ]; then
    cfg="$cfg
header = \"Content-Type: application/json\"
data-binary = \"$(printf '%s' "$body" | sed 's/\\/\\\\/g; s/"/\\"/g')\""
  fi
  docker exec -i "$C" curl -sS -m 15 -K - -X "$m" -w '\n%{http_code}' "http://$h:${DASHBOARD_PORT:-18083}/api/v5$p" <<<"$cfg"
}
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

passwd_mqtt() {
  local name=${MQTT_USER:-} old=${MQTT_PASSWORD:-} u r code made=0 super=false target rc
  local path=/authentication/password_based:built_in_database/users
  if is_yes "${ALLOW_ANONYMOUS:-false}"; then die "这套部署开着「允许匿名接入」，没有启用账号认证，连接不需要密码。没有改"; fi
  [ -n "$name" ] || die "这套部署没有配置「MQTT 连接账号」：先在「编辑部署」里填上。没有改"
  case "$name" in *[!A-Za-z0-9_.-]*) die "MQTT 连接账号的名字不对：${name}。没有改" ;; esac
  if [ "${#NEW_PASSWORD}" -lt 6 ]; then die "新密码至少 6 位。没有改"; fi
  for u in ${MQTT_USERS:-}; do
    if [ "${u%%:*}" = "$name" ]; then
      die "「更多 MQTT 账号」里也写了 ${name}（下次点「安装」「同步 MQTT 账号」会按那里的密码改回去）。先在「编辑部署」里把它从「更多 MQTT 账号」里去掉，再来改。没有改"
    fi
  done
  if [ "$(seed_ip)" != "$h" ]; then echo "不是种子节点，这一步跳过（账号在集群内自动同步）"; exit 0; fi
  { [ -n "${API_KEY:-}" ] && [ -n "${API_SECRET:-}" ]; } || die "缺少管理接口的 API Key。没有改"
  r=$(emqx_api GET "$path/$name" 2>&1) || die "连不上管理接口（容器 ${C} 没在运行？）。没有改"
  code=$(printf '%s\n' "$r" | tail -n 1)
  case "$code" in
    200) case "$(printf '%s' "$r" | tr -d ' ')" in *'"is_superuser":true'*) super=true ;; esac ;;
    404) made=1 ;;
    *) die "查不了账号 ${name}（HTTP ${code}）：多半是还没有装好（内置数据库认证还没启用），先点「安装」。没有改" ;;
  esac
  if [ "$made" = 1 ]; then
    r=$(emqx_api POST "$path" "{\"user_id\":\"$name\",\"password\":\"$NEW_PASSWORD\",\"is_superuser\":false}" 2>&1) || die "新建账号 ${name} 失败：连不上管理接口。没有改"
    code=$(printf '%s\n' "$r" | tail -n 1)
    case "$code" in 200 | 201) ;; *) die "新建账号 ${name} 失败（HTTP ${code}）。没有改" ;; esac
  else
    r=$(emqx_api PUT "$path/$name" "{\"password\":\"$NEW_PASSWORD\",\"is_superuser\":$super}" 2>&1) || die "改账号 ${name} 的密码失败：连不上管理接口。密码没有变"
    code=$(printf '%s\n' "$r" | tail -n 1)
    case "$code" in 200 | 204) ;; *) die "改账号 ${name} 的密码失败（HTTP ${code}）。密码没有变" ;; esac
  fi
  # 用新密码真的连一次：节点开着直连就连本节点，否则经入口
  if is_yes "${DIRECT_LISTENER:-true}"; then target=$h; else target=${VIP:-}; [ -n "$target" ] || target=$(lb_first); [ -n "$target" ] || target=$h; fi
  rc=$(mqtt_connect "$target" "${MQTT_PORT:-1883}" "qimen-passwd-$RANDOM" "$name" "$NEW_PASSWORD")
  case "$rc" in
    0) ;;
    unreachable)
      echo "[WARN] 密码已经改了，但从这台服务器连不上 ${target}:${MQTT_PORT:-1883}，没法用新密码试连一次（EMQX 已经回了「修改成功」）" >&2 ;;
    *)
      if [ "$made" = 1 ]; then
        emqx_api DELETE "$path/$name" >/dev/null 2>&1 || true
        die "新建的账号用新密码连不上 MQTT（应答 ${rc}），已经把刚建的账号删掉。没有改成"
      fi
      if [ -n "$old" ]; then
        r=$(emqx_api PUT "$path/$name" "{\"password\":\"$old\",\"is_superuser\":$super}" 2>&1) || r="x
000"
        case "$(printf '%s\n' "$r" | tail -n 1)" in 200 | 204) die "改完之后用新密码连不上 MQTT（应答 ${rc}），已经改回原来的密码。没有改成" ;; esac
      fi
      die "改完之后用新密码连不上 MQTT（应答 ${rc}），改回原来的也没有成功：账号 ${name} 现在的密码不确定。再点一次这条命令重设一遍" ;;
  esac
  if [ "$made" = 1 ]; then
    echo "MQTT 连接账号 ${name} 原来还不存在，已经新建，并用新密码连接验证过"
  else
    echo "MQTT 连接账号 ${name} 的密码已修改，并用新密码连接验证过（集群里所有节点都生效；已经连着的不断开，下次重连要用新密码）"
  fi
  exit 0
}

case "$ACCOUNT" in
  mqtt) passwd_mqtt ;;
  dashboard) ;;
  stats)
    if [ "${#NEW_PASSWORD}" -lt 6 ]; then die "新密码至少 6 位。没有改"; fi
    if [ "$(lb_count)" -eq 0 ]; then die "这套部署没有入口节点（HAProxy），没有状态页密码可改。没有改"; fi
    if [ "$(seed_ip)" = "$h" ]; then echo "HAProxy 状态页的密码不在 EMQX 里：接下来重新生成入口的配置，并让入口平滑 reload（已有连接不断开）"; fi
    exit 0 ;;
  *) die "不认识的账号：${ACCOUNT}。没有改" ;;
esac

# EMQX 自己对 Dashboard 密码的要求（emqx_dashboard_admin:legal_password）：8～64 位，字母、数字、符号里至少占两种
n=${#NEW_PASSWORD}
if [ "$n" -lt 8 ] || [ "$n" -gt 64 ]; then die "Dashboard 密码要 8～64 位（EMQX 自己的要求）。没有改"; fi
kinds=0
case "$NEW_PASSWORD" in *[A-Za-z]*) kinds=$((kinds + 1)) ;; esac
case "$NEW_PASSWORD" in *[0-9]*) kinds=$((kinds + 1)) ;; esac
case "$NEW_PASSWORD" in *[!A-Za-z0-9]*) kinds=$((kinds + 1)) ;; esac
if [ "$kinds" -lt 2 ]; then die "Dashboard 密码要在字母、数字、符号里至少占两种（EMQX 自己的要求）。没有改"; fi

if [ "$(seed_ip)" != "$h" ]; then echo "不是种子节点，这一步跳过（账号在集群内自动同步）"; exit 0; fi

# dash_api <METHOD> <路径> <JSON> [令牌]   输出：响应体，最后一行是 HTTP 状态码
dash_api() {
  local m=$1 p=$2 body=$3 token=${4:-} cfg
  cfg="header = \"Content-Type: application/json\"
data-binary = \"$(printf '%s' "$body" | sed 's/\\/\\\\/g; s/"/\\"/g')\""
  if [ -n "$token" ]; then cfg="$cfg
header = \"Authorization: Bearer $token\""; fi
  docker exec -i "$C" curl -sS -m 15 -K - -X "$m" -w '\n%{http_code}' "http://$h:${DASHBOARD_PORT:-18083}/api/v5$p" <<<"$cfg"
}
api_code() { printf '%s\n' "$1" | tail -n 1; }
api_body() { printf '%s\n' "$1" | sed '$d'; }
said() { printf '%s' "$1" | tr '\n' ' ' | cut -c1-300; }
# login <密码>：返回 0 登录上了（输出令牌）；1 账号或密码不对；2 管理接口不通 / 别的错（输出原因）
login() {
  local r code
  r=$(dash_api POST /login "{\"username\":\"$USER_NAME\",\"password\":\"$1\"}" 2>&1) || { echo "连不上管理接口（容器 ${C} 没在运行？）：$(said "$r")"; return 2; }
  code=$(api_code "$r")
  case "$code" in
    200)
      api_body "$r" | sed -n 's/.*"token" *: *"\([^"]*\)".*/\1/p' | head -n 1
      return 0 ;;
    401 | 400) return 1 ;;
    *) echo "管理接口回了 HTTP ${code}：$(said "$(api_body "$r")")"; return 2 ;;
  esac
}
# ctl_reset <密码>：不要旧密码，直接重设。密码经环境变量进容器
ctl_reset() {
  local out
  out=$(QIMEN_PW="$1" docker exec -e QIMEN_PW "$C" sh -c 'emqx ctl admins passwd admin "$QIMEN_PW"' 2>&1) || { CTL_WHY=$(said "$out"); return 1; }
  case "$(printf '%s' "$out" | tr -d '[:space:]')" in ok) return 0 ;; esac
  CTL_WHY=$(said "$out")
  return 1
}

CTL_WHY="" how=""
old=${DASHBOARD_PASSWORD:-}
token=""; rc=0
if [ -n "$old" ]; then token=$(login "$old") || rc=$?; else rc=1; fi
case "$rc" in
  0)
    [ -n "$token" ] || die "登录上了但没有拿到令牌（管理接口的应答认不出来）。没有改"
    r=$(dash_api POST "/users/$USER_NAME/change_pwd" "{\"old_pwd\":\"$old\",\"new_pwd\":\"$NEW_PASSWORD\"}" "$token" 2>&1) || die "修改 Dashboard 密码失败：连不上管理接口。密码没有变"
    code=$(api_code "$r")
    case "$code" in
      200 | 204) how="api" ;;
      *) die "修改 Dashboard 密码失败（HTTP ${code}）：$(said "$(api_body "$r")")。密码没有变" ;;
    esac ;;
  1)
    echo "用 Qimen 里保存的旧密码登录不上 Dashboard（在 Dashboard 里改过？）：改用 emqx ctl 直接重设"
    ctl_reset "$NEW_PASSWORD" || die "重设 Dashboard 密码失败：${CTL_WHY:-emqx ctl 没有回 ok}。密码没有变"
    how="ctl" ;;
  *) die "${token}。没有改" ;;
esac

# 用新密码真的登录一次
rc=0
login "$NEW_PASSWORD" >/dev/null || rc=$?
if [ "$rc" != 0 ]; then
  # 改了却登录不上：改回 Qimen 里保存的那个，别留一个谁都不知道的状态
  if [ -n "$old" ] && ctl_reset "$old" && login "$old" >/dev/null; then
    die "Dashboard 的密码改了之后用新密码登录不上，已经改回原来的密码。没有改成"
  fi
  die "Dashboard 的密码改了之后用新密码登录不上，改回原来的也没有成功：admin 现在的密码不确定。再点一次这条命令重设一遍"
fi
if [ "$how" = ctl ]; then
  echo "Dashboard 的 admin 密码已重设，并用新密码登录验证过（集群里所有节点都生效；已经登录着的会被退出）"
else
  echo "Dashboard 的 admin 密码已修改，并用新密码登录验证过（集群里所有节点都生效；已经登录着的会被退出）"
fi
echo "接下来把各节点配置文件里的初始密码也换掉（不用重启；它只在全新的数据目录第一次启动时用）"
