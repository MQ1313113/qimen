#!/usr/bin/env bash
# 离线测试 EMQX 部署包（src-tauri/packs/emqx）里的节点脚本：用假的 docker / curl / timeout 模拟 EMQX 管理接口、
# HAProxy 状态页和 MQTT 应答，把校验规则、种子节点判断、建账号、探测的三种结果、冒烟测试、换镜像、同步配置都跑一遍。
# 不连任何主机，不往仓库里写东西。证明不了真实 Docker / EMQX 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-emqx-scripts.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/emqx"}   # 可以指到一份改过的副本上，验证测试本身抓得到问题
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-emqx-scripts.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
# expect <说明> <期望退出码> <输出里要有的文字（可空）> <命令…>
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  ok "$what"
}

# ---------------- 假命令 ----------------
BIN="$TMP/bin"; mkdir -p "$BIN"
STATE="$TMP/state"; mkdir -p "$STATE"
export STATE CALLS="$TMP/calls.log"
: >"$CALLS"

cat >"$BIN/docker" <<'EOS'
#!/bin/bash
# 假 docker：把每次调用的命令行记下来（用来确认密码没有出现在命令行上），并模拟 EMQX 的管理接口
echo "docker $*" >>"$CALLS"
case "$1" in
  inspect) [ "${FAKE_CONTAINER:-1}" = 1 ] || exit 1; echo running; exit 0 ;;
  compose | pull | kill) exit 0 ;;
  image) exit 0 ;;
  exec) ;;
  stats)
    [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
    printf 'emqx%s\t612.3MiB / 1GiB\t59.79%%\n' "${QIMEN_SUFFIX:-}"
    printf 'emqx-haproxy%s\t80.1MiB / 1GiB\t7.82%%\n' "${QIMEN_SUFFIX:-}"
    printf 'rabbitmq\t400MiB / 1GiB\t39%%\n'
    exit 0 ;;
  *) exit 0 ;;
esac
# Dashboard 的 admin 密码是带状态的（$STATE/dash-pw；没有这个文件 = 安装时的 Dash_12345678）
dash_pw() { if [ -f "$STATE/dash-pw" ]; then cat "$STATE/dash-pw"; else printf 'Dash_12345678'; fi; }
# docker exec -e QIMEN_PW <容器> sh -c 'emqx ctl admins passwd admin "$QIMEN_PW"'：密码在环境变量里。
# 和真的一样：不合规 / 失败时打印 Error、退出码仍是 0
if [ "$2" = -e ]; then
  [ "${FAKE_CONTAINER:-1}" = 1 ] || { echo "Error response from daemon: No such container" >&2; exit 1; }
  echo "CTL admins passwd" >>"$CALLS"
  [ -z "${FAKE_CTL_FAIL:-}" ] || { echo "Error: username_not_found"; exit 0; }
  n=$(($(cat "$STATE/ctl-n" 2>/dev/null || echo 0) + 1)); echo "$n" >"$STATE/ctl-n"
  if [ "${FAKE_CTL_BROKEN:-}" = "$n" ] || [ "${FAKE_CTL_BROKEN:-}" = all ]; then printf 'broken' >"$STATE/dash-pw"; else printf '%s' "$QIMEN_PW" >"$STATE/dash-pw"; fi
  echo ok; exit 0
fi
shift; [ "$1" = -i ] && shift; shift   # exec [-i] emqx
case "$*" in
  "curl -sf -m 3 "*"/status") [ "${FAKE_UP:-1}" = 1 ]; exit $? ;;
  "emqx ctl cluster status") echo "running_nodes: [...]"; exit 0 ;;
esac
# curl -sS -m 15 -K - -X <METHOD> -w … <URL>：凭据和请求体在标准输入里
cfg=$(cat)
method="" url=""
while [ $# -gt 0 ]; do case "$1" in -X) method=$2; shift ;; http*) url=$1 ;; esac; shift; done
path=${url#*/api/v5}
body=$(printf '%s\n' "$cfg" | sed -n 's/^data-binary = "\(.*\)"$/\1/p' | sed 's/\\"/"/g; s/\\\\/\\/g')
jf() { printf '%s' "$body" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }
case "$method $path" in
  "POST /login")
    # 登录不要 API Key；账号密码在请求体里
    [ "${FAKE_CONTAINER:-1}" = 1 ] || { echo "Error response from daemon: No such container" >&2; exit 1; }
    echo "DASH POST /login" >>"$CALLS"
    [ -z "${FAKE_LOGIN_CODE:-}" ] || { printf '{"code":"INTERNAL_ERROR"}\n%s\n' "$FAKE_LOGIN_CODE"; exit 0; }
    if [ "$(jf username)" = admin ] && [ "$(jf password)" = "$(dash_pw)" ]; then echo tok-$$ >"$STATE/token"; printf '{"role":"administrator","token":"%s","version":"5.8.9"}\n200\n' "$(cat "$STATE/token")"
    else printf '{"code":"BAD_USERNAME_OR_PWD","message":"Auth failed"}\n401\n'; fi
    exit 0 ;;
  "POST /users/admin/change_pwd")
    echo "DASH POST /users/admin/change_pwd" >>"$CALLS"
    # 和真的一样：API Key 不让碰 /users，要登录拿到的令牌
    printf '%s\n' "$cfg" | grep -qx "header = \"Authorization: Bearer $(cat "$STATE/token" 2>/dev/null)\"" || { printf '{"code":"TOKEN_TIME_OUT"}\n401\n'; exit 0; }
    [ -z "${FAKE_CHPWD_CODE:-}" ] || { printf '{"code":"BAD_REQUEST","message":"rejected"}\n%s\n' "$FAKE_CHPWD_CODE"; exit 0; }
    [ "$(jf old_pwd)" = "$(dash_pw)" ] || { printf '{"code":"ERROR_PWD_NOT_MATCH","message":"Old password not match"}\n400\n'; exit 0; }
    if [ -n "${FAKE_CHPWD_BROKEN:-}" ]; then printf 'broken' >"$STATE/dash-pw"; else printf '%s' "$(jf new_pwd)" >"$STATE/dash-pw"; fi
    rm -f "$STATE/token"   # 改完密码，已有的令牌都作废
    printf '\n204\n'; exit 0 ;;
esac
printf '%s\n' "$cfg" | grep -q '^user = "' || { printf 'no credentials\n401\n'; exit 0; }
echo "API $method $path $body" >>"$CALLS"
reply() { printf '%s\n%s\n' "$1" "$2"; exit 0; }
[ -z "${FAKE_API_CODE:-}" ] || reply '{"code":"BAD_API_KEY_OR_SECRET"}' "$FAKE_API_CODE"
case "$method $path" in
  "GET /nodes")
    out="["; n=${FAKE_RUNNING:-3}; i=0
    while [ $i -lt "$n" ]; do out="$out{\"node\":\"emqx@n$i\",\"node_status\":\"running\"},"; i=$((i + 1)); done
    reply "${out%,}]" 200 ;;
  "GET /authentication") if [ -f "$STATE/authn" ]; then reply '[{"id":"password_based:built_in_database"}]' 200; else reply '[]' 200; fi ;;
  "POST /authentication") touch "$STATE/authn"; reply '{"id":"password_based:built_in_database"}' 201 ;;
  "POST /authentication/password_based:built_in_database/users")
    u=$(printf '%s' "$body" | sed -n 's/.*"user_id":"\([^"]*\)".*/\1/p')
    if [ -f "$STATE/user-$u" ]; then reply '{"code":"ALREADY_EXISTS"}' 409; fi
    printf '%s' "$body" >"$STATE/user-$u"; reply "{\"user_id\":\"$u\"}" 201 ;;
  "GET /authentication/password_based:built_in_database/users/"*)
    [ -f "$STATE/authn" ] || reply '{"code":"NOT_FOUND","message":"Authenticator not found"}' 400
    u=${path##*/}; if [ -f "$STATE/user-$u" ]; then reply "{\"user_id\":\"$u\",\"is_superuser\":$(grep -q '"is_superuser":true' "$STATE/user-$u" && echo true || echo false)}" 200; else reply '{"code":"NOT_FOUND"}' 404; fi ;;
  "PUT /authentication/password_based:built_in_database/users/"*)
    [ -z "${FAKE_PUT_FAIL:-}" ] || reply '{"code":"BAD_REQUEST"}' 400
    u=${path##*/}; printf '%s' "$body" >"$STATE/user-$u"; reply "{\"user_id\":\"$u\"}" 200 ;;
  "DELETE /authentication/password_based:built_in_database/users/"*) rm -f "$STATE/user-${path##*/}"; reply '' 204 ;;
  "POST /publish")
    p=$(printf '%s' "$body" | sed -n 's/.*"payload":"\([^"]*\)".*/\1/p')
    printf '%s' "$p" | base64 >"$STATE/retained"; reply '{"id":"1"}' 200 ;;
  "GET /mqtt/retainer/message/"*)
    # FAKE_NO_SYNC 里列出的节点读不到（模拟集群没同步）
    host=${url#http://}; host=${host%%:*}
    case " ${FAKE_NO_SYNC:-} " in *" $host "*) reply '{"code":"NOT_FOUND"}' 404 ;; esac
    if [ -f "$STATE/retained" ]; then reply "{\"payload\":\"$(cat "$STATE/retained")\"}" 200; else reply '{"code":"NOT_FOUND"}' 404; fi ;;
  "DELETE /mqtt/retainer/message/"*) rm -f "$STATE/retained"; reply '' 204 ;;
esac
reply '{"code":"NOT_FOUND"}' 404
EOS

cat >"$BIN/timeout" <<'EOS'
#!/bin/bash
# 假 timeout：只认 MQTT 连接那一种用法（8 bash -c <脚本> _ <host> <port> <报文文件>），按报文内容给出 CONNACK
pkt="${@: -1}"; port="${@: -2:1}"; host="${@: -3:1}"
echo "MQTT $host:$port $(od -An -tx1 "$pkt" | tr -d ' \n' | cut -c1-24)" >>"$CALLS"
flags=$(od -An -tx1 -j 9 -N 1 "$pkt" | tr -d ' \n')
case " ${FAKE_MQTT_DOWN:-} " in *" $host "*) exit 9 ;; esac
if [ "$flags" = 02 ]; then
  # 匿名：正常情况下服务端直接断开（什么都不回）
  [ "${FAKE_MQTT_OPEN:-0}" = 1 ] && echo " 20 02 00 00"
  exit 0
fi
# FAKE_MQTT_REJECT：带账号密码的连接一律回「账号或密码不对」；FAKE_MQTT_REJECT_ONCE：只拒绝第一次
if [ -n "${FAKE_MQTT_REJECT:-}" ]; then echo " 20 02 00 04"; exit 0; fi
if grep -q wrong_password "$pkt"; then
  if [ "${FAKE_MQTT_OPEN:-0}" = 1 ]; then echo " 20 02 00 00"; else echo " 20 02 00 04"; fi
else
  echo " 20 02 00 00"
fi
EOS

cat >"$BIN/curl" <<'EOS'
#!/bin/bash
# 假 curl：HAProxy 状态页（凭据在标准输入里）
cat >/dev/null
echo "curl $*" >>"$CALLS"
[ -n "${FAKE_STATS:-}" ] || exit 7
cat "$FAKE_STATS"
EOS

cat >"$BIN/chown" <<'EOS'
#!/bin/bash
echo "chown $*" >>"$CALLS"
EOS

cat >"$BIN/sed" <<'EOS'
#!/bin/bash
# macOS 的 sed -i 要多一个参数；节点上是 GNU sed
if [ "$1" = -i ]; then shift; exec /usr/bin/sed -i '' "$@"; fi
exec /usr/bin/sed "$@"
EOS
chmod +x "$BIN"/*
export PATH="$BIN:$PATH"

# ---------------- 公共环境 ----------------
base_env() {
  export CLUSTER_NAME=emqxcl BASE_DIR="$TMP/base" DATA_DIR=/data/emqx EMQX_IMAGE=emqx/emqx:5.8.9 EMQX_LICENSE=""
  export DASHBOARD_PASSWORD=Dash_12345678 ERLANG_COOKIE=cookieCOOKIE1234567890 HAPROXY_STATS_PASSWORD=Stats_12345678
  export API_KEY=deployKEY12345 API_SECRET=ApiSecret1234567890
  export ALLOW_ANONYMOUS=false MQTT_USERS="app:App_Pass_123 backend:Bk_Pass_123:super" ALLOW_CIDR=""
  export MQTT_PORT=1883 WS_PORT=8083 DASHBOARD_PORT=18083 LB_STATS_PORT=8405 DIST_PORT=4370 RPC_PORT=5369
  export ENABLE_WS=true DIRECT_LISTENER=true UPSTREAM_PORT_BASE=20000 UPSTREAM_POOL_SIZE=""
  export VIP=10.0.0.100 VIP_IFACE=eth0
  export QIMEN_NODES="10.0.0.13 22 emqx replicant
10.0.0.11 22 emqx -
10.0.0.12 22 emqx core
10.0.0.21 22 lb -
10.0.0.22 22 lb -"
  export QIMEN_NODE_HOST=10.0.0.11 QIMEN_NODE_ROLES=emqx
  unset FAKE_STATS_FAIL FAKE_CTL_FAIL FAKE_CTL_BROKEN FAKE_LOGIN_CODE FAKE_CHPWD_CODE FAKE_CHPWD_BROKEN ACCOUNT NEW_PASSWORD MEM_LIMIT_MB QIMEN_SUFFIX QIMEN_LAYOUT
  unset FAKE_CONTAINER FAKE_UP FAKE_RUNNING FAKE_API_CODE FAKE_NO_SYNC FAKE_MQTT_OPEN FAKE_MQTT_DOWN FAKE_STATS IMAGE FAKE_MQTT_REJECT FAKE_PUT_FAIL MQTT_USER MQTT_PASSWORD
  unset TLS_CERT TLS_KEY TLS_CA TLS_VERIFY_PEER
  rm -f "$STATE"/*; : >"$CALLS"
}
# 标准输入给空的：引擎执行节点脚本时就是这样，脚本不该等着读它
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }

echo "== 校验节点和参数 =="
base_env; export EMQX_LICENSE=lic-key-123
expect "合规的清单通过，并指出种子节点是第一个 core" 0 "种子节点 10.0.0.11" run remote/check-inventory.sh
base_env
expect "replicant 没有 License 被拒绝" 1 "replicant 是企业版功能" run remote/check-inventory.sh
export QIMEN_NODES="10.0.0.11 22 emqx,lb -
10.0.0.12 22 emqx -"
expect "启用 VIP 但入口节点不是 2 台" 1 "需要恰好 2 个入口节点（当前 1）" run remote/check-inventory.sh
export VIP=""
expect "入口和 EMQX 同机却没配 VIP" 1 "必须配置 VIP" run remote/check-inventory.sh
export QIMEN_NODES="node-a 22 emqx -"
expect "节点地址不是 IPv4" 1 "不是 IPv4 地址" run remote/check-inventory.sh
export QIMEN_NODES="10.0.0.11 22 emqx -
10.0.0.12 22 emqx -"
expect "没有入口节点、只有两台 EMQX 也可以（客户端直连）" 0 "入口 0 台" run remote/check-inventory.sh
expect "没有入口节点又关了直连：客户端进不来" 1 "客户端无法接入" with DIRECT_LISTENER=false 'run remote/check-inventory.sh'
expect "端口重复" 1 "端口重复" with WS_PORT=1883 'run remote/check-inventory.sh'
expect "端口落在内部端口池里" 1 "落在端口池 20000-20399 内" with DASHBOARD_PORT=20010 'run remote/check-inventory.sh'
expect "镜像不能用 latest" 1 "必须写明版本号" with EMQX_IMAGE=emqx/emqx:latest 'run remote/check-inventory.sh'
expect "5.9+ 镜像没有 License" 1 "BSL 许可" with EMQX_IMAGE=emqx/emqx:5.10.0 'run remote/check-inventory.sh'
expect "5.9+ 镜像有 License 可以" 0 "" with EMQX_IMAGE=emqx/emqx:5.10.0 EMQX_LICENSE=k 'run remote/check-inventory.sh'
expect "MQTT 账号格式不对" 1 "用户名:密码[:super]" with MQTT_USERS=onlyname 'run remote/check-inventory.sh'
expect "MQTT 密码太短" 1 "至少 6 位" with MQTT_USERS=app:short 'run remote/check-inventory.sh'
expect "没填 MQTT 账号只是提醒" 0 "没有配置 MQTT 账号" with MQTT_USERS= 'run remote/check-inventory.sh'
expect "节点间 Cookie 太短" 1 "节点间认证 Cookie至少 6 位" with ERLANG_COOKIE=short 'run remote/check-inventory.sh'
expect "6 位的密码和 Cookie 可以用" 0 "" with ERLANG_COOKIE=abc123 HAPROXY_STATS_PASSWORD=abc123 MQTT_USERS=app:abc123 'run remote/check-inventory.sh'
expect "Dashboard 密码仍然要 8 位（EMQX 自己的要求）" 1 "Dashboard 密码至少 8 位" with DASHBOARD_PASSWORD=abc1234 'run remote/check-inventory.sh'

echo "== 种子节点与滚动身份 =="
base_env
expect "第一个 core 是种子（排在它前面的 replicant 不算）" 0 "seed" run probe/identity.sh
expect "其余 core" 0 "core" with QIMEN_NODE_HOST=10.0.0.12 'run probe/identity.sh'
expect "replicant" 0 "replicant" with QIMEN_NODE_HOST=10.0.0.13 'run probe/identity.sh'
expect "不在清单里的地址问不出身份" 1 "" with QIMEN_NODE_HOST=10.9.9.9 'run probe/identity.sh'
mkdir -p "$TMP/base"
expect "种子节点上先启动" 0 "启动种子节点 10.0.0.11" run remote/up-seed.sh
grep -q "^docker compose up -d emqx$" "$CALLS" && ok "种子节点执行了 compose up" || bad "种子节点没有执行 compose up"
: >"$CALLS"
expect "别的节点这一步跳过" 0 "不是种子节点" with QIMEN_NODE_HOST=10.0.0.12 'run remote/up-seed.sh'
[ ! -s "$CALLS" ] && ok "别的节点没有碰 docker" || bad "别的节点不该调用 docker"
expect "种子就绪探测：别的节点直接算通过（即使容器不在）" 0 "" with QIMEN_NODE_HOST=10.0.0.12 FAKE_CONTAINER=0 'run probe/seed-up.sh'
expect "种子就绪探测：种子没起来 = 不健康" 1 "还没有就绪" with FAKE_UP=0 'run probe/seed-up.sh'

echo "== 探测的三种结果 =="
base_env
expect "EMQX 就绪" 0 "" run probe/emqx-up.sh
expect "EMQX 没起来 = 不健康（退出码 1，带原因）" 1 "还没有就绪" with FAKE_UP=0 'run probe/emqx-up.sh'
expect "容器不存在 = 查不出来（退出码 2）" 2 "容器 emqx 不存在" with FAKE_CONTAINER=0 'run probe/emqx-up.sh'
expect "集群齐全（3 个 EMQX 节点都在运行）" 0 "" run probe/cluster-formed.sh
expect "节点不齐 = 不健康" 1 "只看到 2/3 个节点在运行" with FAKE_RUNNING=2 'run probe/cluster-formed.sh'
expect "管理接口 401 = 查不出来，不会当成齐全" 2 "HTTP 401" with FAKE_API_CODE=401 'run probe/cluster-formed.sh'
expect "容器没了 = 查不出来" 2 "容器 emqx 不存在" with FAKE_CONTAINER=0 'run probe/cluster-formed.sh'

echo "== 启用认证并创建账号 =="
base_env
expect "第一次：建认证器和两个账号" 0 "MQTT 账号 backend 已就绪（超级用户" run remote/setup-auth.sh
grep -q '^API POST /authentication {"mechanism":"password_based"' "$CALLS" && ok "创建了内置数据库认证器" || bad "没有创建认证器"
grep -q '"user_id":"app","password":"App_Pass_123","is_superuser":false' "$STATE/user-app" && grep -q '"is_superuser":true' "$STATE/user-backend" \
  && ok "账号和超级用户标记正确" || bad "账号内容不对"
if grep '^docker ' "$CALLS" | grep -qE 'App_Pass_123|Bk_Pass_123|ApiSecret1234567890'; then bad "密码出现在了 docker 的命令行上"; else ok "密码和接口密钥没有出现在命令行上（走标准输入）"; fi
: >"$CALLS"
expect "再执行一次：认证器已存在，账号改为更新" 0 "内置数据库认证已存在" with 'MQTT_USERS=app:New_Pass_456' 'run remote/setup-auth.sh'
grep -q '^API POST /authentication {' "$CALLS" && bad "不该重复创建认证器" || ok "没有重复创建认证器"
grep -q '^API PUT /authentication/password_based:built_in_database/users/app ' "$CALLS" && grep -q New_Pass_456 "$STATE/user-app" && ok "已有账号用 PUT 更新了密码" || bad "已有账号没有被更新"
base_env; : >"$CALLS"
expect "允许匿名时不启用认证" 0 "不启用认证" with ALLOW_ANONYMOUS=true 'run remote/setup-auth.sh'
grep -q '^API ' "$CALLS" && bad "匿名模式不该调用管理接口" || ok "匿名模式没有调用管理接口"
expect "别的节点跳过" 0 "不是种子节点" with QIMEN_NODE_HOST=10.0.0.12 'run remote/setup-auth.sh'
expect "接口报错时如实失败" 1 "创建认证器失败（HTTP 500）" with FAKE_API_CODE=500 'run remote/setup-auth.sh'

echo "== 冒烟测试 =="
base_env
expect "全部正常" 0 "冒烟测试通过" run remote/smoke.sh
grep -c '^MQTT ' "$CALLS" | grep -qx 12 && ok "MQTT 登录测了 4 个地址 × 3 种（正确 / 错误密码 / 匿名）" || bad "MQTT 登录次数不对：$(grep -c '^MQTT ' "$CALLS")"
grep -q '^MQTT 10.0.0.100:1883 ' "$CALLS" && ok "入口用的是 VIP" || bad "入口没有走 VIP"
ls "$STATE" | grep -q '^user-smoke_' && bad "测试账号没有删掉" || ok "测试账号用完已删除"
[ ! -f "$STATE/retained" ] && ok "测试消息用完已删除" || bad "测试消息没有删掉"
base_env
expect "节点不齐时不测" 1 "集群节点不齐（2/3 在运行）" with FAKE_RUNNING=2 'run remote/smoke.sh'
expect "有节点读不到保留消息" 1 "10.0.0.12 读不到种子节点发布的保留消息" with FAKE_NO_SYNC=10.0.0.12 'run remote/smoke.sh'
[ ! -f "$STATE/retained" ] && ok "失败时测试消息也清掉了" || bad "失败时测试消息留在了集群里"
base_env
expect "认证没生效（错误密码也能连）要报出来" 1 "错误密码竟然连接成功" with FAKE_MQTT_OPEN=1 'run remote/smoke.sh'
ls "$STATE" | grep -q '^user-smoke_' && bad "失败时测试账号没有删掉" || ok "失败时测试账号也删掉了"
base_env
expect "入口连不上" 1 "连接 10.0.0.100:1883 失败：unreachable" with FAKE_MQTT_DOWN=10.0.0.100 'run remote/smoke.sh'
base_env; : >"$CALLS"
expect "没有 VIP 时入口是第一台入口节点" 0 "冒烟测试通过" with VIP= 'run remote/smoke.sh'
grep -q '^MQTT 10.0.0.21:1883 ' "$CALLS" && ok "入口是 10.0.0.21" || bad "入口地址不对"
: >"$CALLS"
expect "允许匿名时只测匿名能连" 0 "匿名连接成功" with ALLOW_ANONYMOUS=true FAKE_MQTT_OPEN=1 'run remote/smoke.sh'
expect "别的节点跳过" 0 "不是种子节点" with QIMEN_NODE_HOST=10.0.0.13 'run remote/smoke.sh'

echo "== 重建容器 / 换镜像 =="
base_env
printf 'EMQX_IMAGE=emqx/emqx:5.8.9\nHAPROXY_IMAGE=haproxy:2.8-alpine\nDATA_DIR=/data/emqx\n' >"$TMP/base/.env"
expect "不带镜像 = 只重建（重启）" 0 "" run remote/recreate-emqx.sh
grep -q '^docker compose up -d --force-recreate emqx$' "$CALLS" && grep -q '^EMQX_IMAGE=emqx/emqx:5.8.9$' "$TMP/base/.env" && ok "重建了容器，镜像没动" || bad "重启不该改镜像"
expect "升级：镜像写进 .env 再重建" 0 "镜像已改为 emqx/emqx:5.8.10" with IMAGE=emqx/emqx:5.8.10 'run remote/recreate-emqx.sh'
grep -q '^EMQX_IMAGE=emqx/emqx:5.8.10$' "$TMP/base/.env" && grep -q '^HAPROXY_IMAGE=haproxy:2.8-alpine$' "$TMP/base/.env" && ok ".env 里只改了 EMQX 镜像" || bad ".env 改得不对：$(tr '\n' ' ' <"$TMP/base/.env")"
: >"$CALLS"
expect "不能升到 latest" 1 "不能用 latest" with IMAGE=emqx/emqx:latest 'run remote/recreate-emqx.sh'
expect "没有 License 不能升到 5.9+" 1 "BSL 许可" with IMAGE=emqx/emqx:5.9.1 'run remote/recreate-emqx.sh'
expect "镜像名里有奇怪的字符" 1 "不支持的字符" with 'IMAGE=emqx/emqx:5.8.9;reboot' 'run remote/recreate-emqx.sh'
grep -q 'force-recreate' "$CALLS" && bad "被拒绝的升级不该重建容器" || ok "被拒绝的升级没有动容器"
grep -q '^EMQX_IMAGE=emqx/emqx:5.8.10$' "$TMP/base/.env" && ok "被拒绝的升级没有改 .env" || bad "被拒绝的升级改了 .env"
rm -f "$TMP/base/.env"
expect "还没安装时说明原因" 1 "还没有安装" run remote/recreate-emqx.sh

echo "== HAProxy 后端 =="
base_env
cat >"$TMP/up.csv" <<'EOF'
# pxname,svname,qcur,qmax,scur,smax,slim,stot,bin,bout,dreq,dresp,ereq,econ,eresp,wretr,wredis,status,weight
fe_tcp,FRONTEND,,,5,9,100,,,,,,,,,,,OPEN,
be_tcp,tcp_10_0_0_11_p0,0,0,2,3,,,,,,,,,,,,UP,1
be_tcp,tcp_10_0_0_12_p0,0,0,3,3,,,,,,,,,,,,UP,1
be_tcp,BACKEND,0,0,5,6,,,,,,,,,,,,UP,2
EOF
sed 's/tcp_10_0_0_12_p0,0,0,3,3,,,,,,,,,,,,UP/tcp_10_0_0_12_p0,0,0,3,3,,,,,,,,,,,,DOWN/' "$TMP/up.csv" >"$TMP/down.csv"
echo "<html>401 Unauthorized</html>" >"$TMP/garbage.csv"
expect "后端全部 UP" 0 "be_tcp         后端 UP 2/2  当前连接 5" with FAKE_STATS="$TMP/up.csv" 'run remote/lb-backends.sh strict'
expect "有后端没起来：严格模式算失败" 1 "有 1 个后端未 UP" with FAKE_STATS="$TMP/down.csv" 'run remote/lb-backends.sh strict'
expect "有后端没起来：刚启动时只提醒" 0 "有 1 个后端未 UP" with FAKE_STATS="$TMP/down.csv" 'run remote/lb-backends.sh warn'
expect "状态页返回的不是 CSV：不能当成「0 个异常」" 1 "不是预期的内容" with FAKE_STATS="$TMP/garbage.csv" 'run remote/lb-backends.sh warn'
expect "状态页连不上" 1 "读不到本机 HAProxy 的状态页" run remote/lb-backends.sh strict
if grep '^curl ' "$CALLS" | grep -q Stats_12345678; then bad "状态页密码出现在了 curl 的命令行上"; else ok "状态页密码没有出现在命令行上"; fi

echo "== 同步配置 =="
base_env
rm -rf "$TMP/base"; mkdir -p "$TMP/base/emqx" "$TMP/base/.incoming/emqx" "$TMP/base/.incoming/haproxy"
echo old >"$TMP/base/emqx/emqx.conf"; echo mine >"$TMP/base/notes.txt"
echo new >"$TMP/base/.incoming/emqx/emqx.conf"; echo cfg >"$TMP/base/.incoming/haproxy/haproxy.cfg"
echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"
expect "暂存目录不完整（缺 .env）时什么都不动" 1 "暂存目录不完整" run remote/apply.sh
[ "$(cat "$TMP/base/emqx/emqx.conf")" = old ] && ok "部署目录没有被改动" || bad "不完整时不该改部署目录"
echo "EMQX_IMAGE=x" >"$TMP/base/.incoming/.env"
expect "完整时同步进去" 0 "配置已同步" run remote/apply.sh
[ "$(cat "$TMP/base/emqx/emqx.conf")" = new ] && [ -f "$TMP/base/haproxy/haproxy.cfg" ] && [ "$(cat "$TMP/base/notes.txt")" = mine ] && [ ! -d "$TMP/base/.incoming" ] \
  && ok "同名文件覆盖、别的文件不动、暂存目录已清掉" || bad "同步结果不对"
[ "$(stat -f %Lp "$TMP/base/.env" 2>/dev/null || stat -c %a "$TMP/base/.env")" = 600 ] && ok ".env 权限是 600" || bad ".env 权限不对"
grep -q "^chown -R 1000:1000 $TMP/base/emqx$" "$CALLS" && ok "emqx 目录属主改成容器里的用户（1000）" || bad "没有设置 emqx 目录的属主"
expect "没有暂存目录时说明原因" 1 "找不到暂存目录" run remote/apply.sh
expect "部署目录是相对路径被拒绝" 1 "必须是绝对路径" with BASE_DIR=relative 'run remote/apply.sh'

echo "== TLS 证书（用户自己提供的） =="
base_env
expect "选了证书没选私钥" 1 "选了 TLS 证书却没有选私钥" with TLS_CERT=a.crt 'run remote/check-inventory.sh'
expect "只选了私钥" 1 "却没有选 TLS 证书" with TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "要求客户端证书却没有 CA" 1 "就必须选 CA 证书" with TLS_CERT=a.crt TLS_KEY=a.key TLS_VERIFY_PEER=true 'run remote/check-inventory.sh'
expect "证书和私钥都选了：通过" 0 "" with EMQX_LICENSE=lic-key-123 TLS_CERT=a.crt TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "没选证书：检查那一步什么都不做" 0 "不开 TLS 接入" run remote/certs.sh
expect "检查那一步也拦「只选了私钥」" 1 "证书」和「私钥」要一起选" with TLS_KEY=a.key 'run remote/certs.sh'

if command -v openssl >/dev/null 2>&1; then
  C="$TMP/pki"; mkdir -p "$C" "$TMP/base/.certs/cert" "$TMP/base/.certs/key" "$TMP/base/.certs/ca"
  mkcert() { # <名字> <天数> [签发者的名字]
    openssl req -newkey rsa:2048 -nodes -keyout "$C/$1.key" -out "$C/$1.csr" -subj "/CN=$1.example.com" >/dev/null 2>&1
    if [ -n "${3:-}" ]; then
      printf 'subjectAltName=DNS:%s.example.com,IP:10.0.0.100\n' "$1" >"$C/$1.ext"
      openssl x509 -req -in "$C/$1.csr" -CA "$C/$3.crt" -CAkey "$C/$3.key" -CAcreateserial -days "$2" -extfile "$C/$1.ext" -out "$C/$1.crt" >/dev/null 2>&1
    else
      openssl x509 -req -in "$C/$1.csr" -signkey "$C/$1.key" -days "$2" -out "$C/$1.crt" >/dev/null 2>&1
    fi
  }
  mkcert ca 3650; mkcert mqtt 365 ca; mkcert other 365 ca; mkcert soon 10 ca; mkcert self 365
  cat "$C/mqtt.crt" "$C/ca.crt" >"$C/fullchain.pem"
  openssl pkey -in "$C/mqtt.key" -aes256 -passout pass:secret123 -out "$C/locked.key" 2>/dev/null
  openssl x509 -in "$C/mqtt.crt" -outform DER -out "$C/mqtt.der" 2>/dev/null
  # 过期的证书：有效期从过去开始、已经结束（老版本的 openssl 没有 -not_after，做不出来就跳过那一项）
  openssl x509 -req -in "$C/mqtt.csr" -CA "$C/ca.crt" -CAkey "$C/ca.key" -CAcreateserial -not_before 20200101000000Z -not_after 20200201000000Z -out "$C/expired.crt" >/dev/null 2>&1 || rm -f "$C/expired.crt"
  put() { cp "$C/$1" "$TMP/base/.certs/cert/$1"; cp "$C/$2" "$TMP/base/.certs/key/$2"; if [ -n "${3:-}" ]; then cp "$C/$3" "$TMP/base/.certs/ca/$3"; fi; }
  tls() { local c=$1 k=$2 ca=${3:-}; shift; shift; [ $# -gt 0 ] && shift; put "$c" "$k" "$ca"; with TLS_CERT="$c" TLS_KEY="$k" TLS_CA="$ca" "$@" 'run remote/certs.sh'; }

  echo "  （本机的 openssl：$(openssl version)）"
  expect "带中间证书的完整链 + 配对的私钥：通过" 0 "证书检查通过" tls fullchain.pem mqtt.key
  out=$(tls fullchain.pem mqtt.key 2>&1)
  printf '%s' "$out" | grep -q "mqtt.example.com" && printf '%s' "$out" | grep -q "到期：" && printf '%s' "$out" | grep -q "DNS:mqtt.example.com, IP Address:10.0.0.100" && printf '%s' "$out" | grep -q "有 2 张证书" \
    && ok "报出证书是给谁的、哪天到期、适用于哪些域名和 IP" || bad "证书的概况没有报全：${out}"
  expect "只有 1 张证书（不是自签的）：提醒要用完整链，但不拦" 0 "带中间证书的那份" tls mqtt.crt mqtt.key
  out=$(tls self.crt self.key 2>&1); rc=$?
  [ "$rc" = 0 ] && ! printf '%s' "$out" | grep -q "带中间证书的那份" && ok "自己签自己的证书：不提醒缺中间证书" || bad "自签证书不该提醒缺中间证书：${out}"
  expect "私钥是别的证书的：拒绝" 1 "证书和私钥不是一对" tls fullchain.pem other.key
  expect "私钥带口令：拒绝并告诉怎么去掉" 1 "私钥带着口令" tls fullchain.pem locked.key
  expect "证书和私钥选反了：拒绝" 1 "不是 PEM 格式的证书" tls mqtt.key mqtt.crt
  expect "证书是二进制的 DER 格式：拒绝" 1 "得先转成 PEM" tls mqtt.der mqtt.key
  expect "10 天后到期：提醒，但不拦" 0 "30 天内到期" tls soon.crt soon.key
  if [ -f "$C/expired.crt" ]; then expect "已经过期：拒绝" 1 "证书已经过期" tls expired.crt mqtt.key; else echo "  [跳过] 本机的 openssl 做不出过期证书"; fi
  expect "双向认证带 CA：通过" 0 "证书检查通过" tls fullchain.pem mqtt.key ca.crt TLS_VERIFY_PEER=true
  expect "双向认证没给 CA：拒绝" 1 "就必须选 CA 证书" tls fullchain.pem mqtt.key "" TLS_VERIFY_PEER=true
  expect "CA 文件不是证书：拒绝" 1 "「CA 证书」那个文件不是 PEM 格式的证书" tls fullchain.pem mqtt.key mqtt.key
  expect "文件没传上来：说明原因" 1 "找不到传上来的文件" with TLS_CERT=nope.crt TLS_KEY=mqtt.key 'run remote/certs.sh'
  # 证书目录可以由参数指定（Redis、MySQL 没有部署目录，证书放在别处）
  mkdir -p "$TMP/elsewhere/cert" "$TMP/elsewhere/key"; cp "$C/fullchain.pem" "$TMP/elsewhere/cert/"; cp "$C/mqtt.key" "$TMP/elsewhere/key/"
  expect "指定证书目录：到那里去找" 0 "证书检查通过" with TLS_CERT=fullchain.pem TLS_KEY=mqtt.key BASE_DIR=/nonexistent "run remote/certs.sh $TMP/elsewhere/"
  expect "指定了目录就不看部署目录（部署目录没给也行）" 0 "证书检查通过" with TLS_CERT=fullchain.pem TLS_KEY=mqtt.key BASE_DIR= "run remote/certs.sh $TMP/elsewhere"
  expect "指定的目录里没有：说明原因" 1 "找不到传上来的文件 $TMP/nowhere/cert/fullchain.pem" with TLS_CERT=fullchain.pem TLS_KEY=mqtt.key "run remote/certs.sh $TMP/nowhere"
  expect "证书目录不是绝对路径：拒绝" 1 "证书目录必须是绝对路径" with TLS_CERT=fullchain.pem TLS_KEY=mqtt.key 'run remote/certs.sh relative/dir'
  # 没有 openssl 的节点：只做看得出来的检查
  NO="$TMP/no-openssl"; mkdir -p "$NO"; for t in bash grep cat sed; do ln -sf "$(command -v $t)" "$NO/$t"; done
  put fullchain.pem mqtt.key; cp "$C/locked.key" "$TMP/base/.certs/key/"
  expect "节点没有 openssl：说明没法进一步检查，不拦" 0 "没有 openssl" with PATH="$NO" TLS_CERT=fullchain.pem TLS_KEY=mqtt.key 'run remote/certs.sh'
  expect "没有 openssl 时带口令的私钥照样拦得住" 1 "私钥带着口令" with PATH="$NO" TLS_CERT=fullchain.pem TLS_KEY=locked.key 'run remote/certs.sh'
  grep -q "docker\|chown\|systemctl" "$CALLS" && bad "检查证书不该动任何东西" || ok "检查证书只读，不动任何东西"
else
  echo "  [跳过] 本机没有 openssl，证书检查的用例没有跑"
fi

echo "== 开了 TLS 之后的端口和旧证书 =="
base_env; export QIMEN_NODE_ROLES=lb QIMEN_NODE_HOST=10.0.0.21
grep -q 'MQTTS_PORT:-8883' "$PACK/remote/check-node.sh" && grep -q 'MQTTS_PORT:-8883' "$PACK/remote/node-prepare.sh" && ok "检查节点、放行防火墙都把 TLS 端口算进去了" || bad "TLS 端口没有进检查 / 防火墙"
awk '/^id = "localize"$/{f=1} f && /^args = /{print; exit}' "$PACK/pack.toml" | grep -q '"?TLS_CERT:lb:${MQTTS_PORT}", "?TLS_CERT:lb:${WSS_PORT}"' && ok "单机集群：选了证书才把 TLS 端口映射出来" || bad "单机集群没有按条件映射 TLS 端口"
for c in install reconfigure; do
  awk -v c="$c" '$0 == "id = \"" c "\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"cert-upload", "key-upload", "ca-upload", "certs", "render"' && ok "${c}：先传证书、检查，再生成配置" || bad "${c} 的步骤里证书没有排在生成配置之前"
done
base_env
mkdir -p "$TMP/base/emqx/certs" "$TMP/base/.incoming/emqx"; echo OLDKEY >"$TMP/base/emqx/certs/key.pem"; : >"$TMP/base/.incoming/docker-compose.yml"; : >"$TMP/base/.incoming/.env"; echo conf >"$TMP/base/.incoming/emqx/emqx.conf"
expect "这次的配置不带证书（TLS 关了）" 0 "配置已同步" run remote/apply.sh
[ ! -e "$TMP/base/emqx/certs" ] && ok "以前放进去的证书和私钥清掉了" || bad "TLS 关掉之后旧私钥还留在节点上"
mkdir -p "$TMP/base/.incoming/emqx/certs"; echo NEWKEY >"$TMP/base/.incoming/emqx/certs/key.pem"; : >"$TMP/base/.incoming/docker-compose.yml"; : >"$TMP/base/.incoming/.env"
expect "这次的配置带证书" 0 "配置已同步" run remote/apply.sh
[ "$(cat "$TMP/base/emqx/certs/key.pem")" = NEWKEY ] && [ "$(stat -f %Lp "$TMP/base/emqx/certs/key.pem" 2>/dev/null || stat -c %a "$TMP/base/emqx/certs/key.pem")" = 600 ] && ok "证书放进部署目录，别人读不了" || bad "证书没有放好或者权限不对"

echo "== 内存上限 =="
base_env
HW3="10.0.0.13 8 16384
10.0.0.11 8 16384
10.0.0.12 8 16384
10.0.0.21 4 8192
10.0.0.22 4 8192"
render_env() {
  export HAPROXY_IMAGE=haproxy:2.8-alpine LB_IDLE_TIMEOUT=5m MAX_PACKET_SIZE=1MB SESSION_EXPIRY=2h MAX_MQUEUE_LEN=1000 MAX_INFLIGHT=32 \
    QIMEN_COLLECT_HW="$HW3" QIMEN_ALLOW_NONROOT=1 VIP="" VIP_IFACE=""
  rm -rf "$TMP/base"; mkdir -p "$TMP/base"
  unset MEM_LIMIT_MB
}
render_env
INC="$TMP/base/.incoming"
cap() { sed -n 's/.*单节点连接上限 \([0-9]*\).*/\1/p' "$INC/emqx/emqx.conf"; }
lbmax() { awk '/^    maxconn/{print $2; exit}' "$INC/haproxy/haproxy.cfg"; }
as_lb() { echo "QIMEN_NODE_HOST=10.0.0.21 QIMEN_NODE_ROLES=lb"; }
expect "没有内存上限这个参数：照常生成" 0 "已生成配置" run remote/render.sh
cp -R "$INC" "$TMP/r-nolimit"; cap0=$(cap)
[ "$cap0" = 419000 ] && [ $((cap0 * 28 / 1024)) -le 16384 ] && ! grep -q mem_limit "$INC/docker-compose.yml" && ok "不设上限：连接上限按整台机器算（${cap0}），容器没有 mem_limit" || bad "不设上限时的结果不对：${cap0}"
with $(as_lb) 'run remote/render.sh' >/dev/null 2>&1; cp -R "$INC" "$TMP/r-lb-nolimit"; lb0=$(lbmax)
! grep -q mem_limit "$INC/docker-compose.yml" && ok "不设上限：入口也没有 mem_limit（最大并发 ${lb0}）" || bad "不设上限时入口多了 mem_limit"
expect "内存上限填 0 = 不限制" 0 "已生成配置" with MEM_LIMIT_MB=0 'run remote/render.sh'
diff -r "$TMP/r-nolimit" "$INC" >/dev/null && ok "填 0 和没有这个参数生成的东西一模一样" || bad "填 0 之后生成的东西变了"
expect "上限 1024MB" 0 "内存上限 1024MB：连接上限按 1024MB 内存算" with MEM_LIMIT_MB=1024 'run remote/render.sh'
c=$(cap)
[ "$c" = 26000 ] && [ $((c * 28 / 1024)) -le 1024 ] && ok "连接上限按上限算（${c} 条，约 $((c * 28 / 1024))MB，没有超过上限）" || bad "连接上限没有按内存上限算：${c}"
[ "$(grep -c mem_limit "$INC/docker-compose.yml")" = 1 ] && awk '/^  emqx:/{f=1} f && /mem_limit: 1024m/{ok=1} END{exit !ok}' "$INC/docker-compose.yml" && ok "EMQX 容器有硬上限 1024m" || bad "compose 里没有 EMQX 的 mem_limit"
grep -v mem_limit "$INC/docker-compose.yml" | diff - "$TMP/r-nolimit/docker-compose.yml" >/dev/null && ok "compose 里只多了 mem_limit 这一行" || bad "compose 别的地方也变了"
expect "入口：上限和 EMQX 一样大，最大并发按它算" 0 "HAProxy 的最大并发按 1024MB 内存算，容器的硬上限 1024MB" with $(as_lb) MEM_LIMIT_MB=1024 'run remote/render.sh'
m=$(lbmax)
[ "$m" = 61000 ] && [ "$m" -lt "$lb0" ] && [ $((m * 12 / 1024)) -le 1024 ] && grep -q 'mem_limit: 1024m' "$INC/docker-compose.yml" && ok "入口的最大并发变小了（${lb0} → ${m}），放得进它的上限" || bad "入口没有按上限算：${m}"
diff "$TMP/r-lb-nolimit/haproxy/haproxy.cfg" "$INC/haproxy/haproxy.cfg" | grep '^[<>]' | grep -v 'maxconn' | grep -qv '^[<>] *# 由' && bad "入口的配置除了 maxconn 还变了别的" || ok "入口的配置只改了最大并发这一行"
expect "入口：上限不低于 512MB" 0 "容器的硬上限 512MB" with $(as_lb) MEM_LIMIT_MB=512 "QIMEN_COLLECT_HW=$HW3" 'run remote/render.sh'
expect "上限比机器内存还大：调优不变" 0 "连接上限按 16384MB 内存算" with MEM_LIMIT_MB=65536 'run remote/render.sh'
[ "$(cap)" = "$cap0" ] && grep -q 'mem_limit: 65536m' "$INC/docker-compose.yml" && ok "上限很大时连接上限不变，硬上限照写" || bad "上限很大时结果不对：$(cap)"
expect "上限太小" 1 "至少要 512MB" with MEM_LIMIT_MB=200 'run remote/render.sh'
expect "上限不是数字" 1 "要填数字" with MEM_LIMIT_MB=2g 'run remote/render.sh'
if command -v ruby >/dev/null 2>&1; then
  with "QIMEN_NODES=10.0.0.11 22 emqx,lb core" "QIMEN_COLLECT_HW=10.0.0.11 8 16384" QIMEN_NODE_ROLES=emqx,lb MEM_LIMIT_MB=2048 'run remote/render.sh' >/dev/null 2>&1
  ruby -ryaml -e 'y = (YAML.load(File.read(ARGV[0]), aliases: true) rescue YAML.load(File.read(ARGV[0]))); exit(y["services"]["emqx"]["mem_limit"] == "2048m" && y["services"]["haproxy"]["mem_limit"] == "2048m" && y["services"]["emqx"]["network_mode"] == "host" ? 0 : 1)' "$INC/docker-compose.yml" \
    && ok "带上限的 compose 是合法的 YAML，两个容器的上限都读得出来" || bad "带上限的 compose 不合法"
fi
awk '/^key = "MEM_LIMIT_MB"$/{f=1} f && /^default = /{print; exit}' "$PACK/pack.toml" | grep -q '"1024"' && ok "清单里有内存上限，默认 1024" || bad "清单里没有内存上限"
base_env
expect "状态里带每个容器的内存" 0 "内存 emqx：612.3MiB / 1GiB（59.79%）" run remote/status.sh
out=$(run remote/status.sh 2>&1); printf '%s' "$out" | grep -q 'rabbitmq' && bad "状态里混进了别的服务的容器" || ok "只列这个包自己的容器"
expect "单机集群：只列这个节点的容器" 0 "内存 emqx-2：" with QIMEN_SUFFIX=-2 'run remote/status.sh'
expect "查不出内存不影响状态命令" 0 "EMQX：" with FAKE_STATS_FAIL=1 'run remote/status.sh'

echo "== 修改账号密码 =="
NEWPW=New_Dash_998877
dpw() { if [ -f "$STATE/dash-pw" ]; then cat "$STATE/dash-pw"; else printf 'Dash_12345678'; fi; }
pw() { with ACCOUNT="${1:-dashboard}" NEW_PASSWORD="${2:-$NEWPW}" "${@:3}" 'run remote/passwd.sh'; }
no_leak() { if printf '%s' "$2" | grep -qF -e "$NEWPW" -e Dash_12345678 || grep -qF -e "$NEWPW" -e Dash_12345678 "$CALLS"; then bad "$1"; else ok "$1"; fi; }
base_env
out=$(pw dashboard 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "Dashboard 的 admin 密码已修改，并用新密码登录验证过" && ok "改 Dashboard 密码" || bad "改 Dashboard 密码失败（${rc}）：${out}"
[ "$(dpw)" = "$NEWPW" ] && ok "集群里换成了新密码" || bad "集群里的密码不对"
[ "$(grep -c '^DASH POST /login' "$CALLS")" = 2 ] && tail -n 1 "$CALLS" | grep -q '^DASH POST /login' && ok "改完真的用新密码登录了一次" || bad "没有用新密码验证"
! grep -q '^CTL ' "$CALLS" && ok "旧密码对的时候走管理接口，不用 emqx ctl" || bad "旧密码对的时候不该用 emqx ctl"
no_leak "密码不在输出里，也不在任何命令行上" "$out"
base_env
expect "别的节点跳过" 0 "不是种子节点" pw dashboard "$NEWPW" QIMEN_NODE_HOST=10.0.0.12
! grep -q '^DASH \|^CTL ' "$CALLS" && ok "别的节点没有碰集群" || bad "不是种子节点却动了"
base_env
out=$(pw dashboard "$NEWPW" DASHBOARD_PASSWORD=Wrong_Old_1234 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "旧密码登录不上" && printf '%s' "$out" | grep -q "已重设，并用新密码登录验证过" && [ "$(dpw)" = "$NEWPW" ] && ok "旧密码不对（在 Dashboard 里改过）：改用 emqx ctl 重设并验证" || bad "旧密码不对时没有重设（${rc}）：${out}"
if grep -qF -e "$NEWPW" -e Wrong_Old_1234 "$CALLS"; then bad "重设时密码上了命令行"; else ok "重设时密码经环境变量进容器，不在命令行上"; fi
base_env
expect "旧密码不对、重设也失败" 1 "重设 Dashboard 密码失败：Error: username_not_found。密码没有变" pw dashboard "$NEWPW" DASHBOARD_PASSWORD=Wrong_Old_1234 FAKE_CTL_FAIL=1
[ "$(dpw)" = Dash_12345678 ] && ok "失败之后密码还是原来的" || bad "失败之后密码变了"
base_env
expect "EMQX 拒绝修改" 1 "修改 Dashboard 密码失败（HTTP 400）" pw dashboard "$NEWPW" FAKE_CHPWD_CODE=400
[ "$(dpw)" = Dash_12345678 ] && ok "拒绝之后密码还是原来的" || bad "拒绝之后密码变了"
base_env
out=$(pw dashboard "$NEWPW" FAKE_CHPWD_BROKEN=1 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "已经改回原来的密码。没有改成" && [ "$(dpw)" = Dash_12345678 ] && ok "改了却登录不上：改回原来的密码并报失败" || bad "验证失败时没有改回去（${rc}）：${out}"
no_leak "回滚时密码也不上命令行" "$out"
base_env
expect "改了登录不上、改回去也不行：如实说密码不确定" 1 "现在的密码不确定" pw dashboard "$NEWPW" FAKE_CHPWD_BROKEN=1 FAKE_CTL_BROKEN=all
base_env
expect "管理接口不通" 1 "连不上管理接口" pw dashboard "$NEWPW" FAKE_CONTAINER=0
expect "管理接口出错" 1 "管理接口回了 HTTP 500" pw dashboard "$NEWPW" FAKE_LOGIN_CODE=500
[ "$(dpw)" = Dash_12345678 ] && ! grep -q 'change_pwd\|^CTL ' "$CALLS" && ok "接口不通 / 出错时什么都没动（不会误当成旧密码不对去重设）" || bad "接口出错时还是动了"
: >"$CALLS"
expect "新密码太短" 1 "8～64 位" pw dashboard Ab1_x
expect "新密码只有一种字符" 1 "至少占两种" pw dashboard abcdefghijk
expect "新密码里有不能用的字符" 1 "有不能用的字符" pw dashboard 'bad pass$123'
expect "不认识的账号" 1 "不认识的账号" pw cookie
expect "没给新密码" 1 "缺少新密码" with ACCOUNT=dashboard 'run remote/passwd.sh'
! grep -q '^DASH \|^CTL ' "$CALLS" && ok "参数不对时没有碰集群" || bad "参数不对时碰了集群"
base_env
expect "状态页密码：不碰 EMQX" 0 "让入口平滑 reload" pw stats Stats_New_1
! grep -q '^DASH \|^CTL \|^docker exec' "$CALLS" && ok "改状态页密码时没有碰 EMQX" || bad "改状态页密码时碰了 EMQX"
expect "没有入口节点时改状态页密码" 1 "没有入口节点" pw stats Stats_New_1 "QIMEN_NODES=10.0.0.11 22 emqx core"
expect "单机集群：用带序号的容器" 0 "已修改" pw dashboard "$NEWPW" QIMEN_SUFFIX=-1
grep -q '^docker exec -i emqx-1 curl' "$CALLS" && ok "容器名带了序号" || bad "单机集群时容器名不对"

# 入口那一步
base_env; echo "A=1" >"$TMP/base/.env"
expect "改 Dashboard 密码：入口不用动" 0 "入口不用动" with $(as_lb) ACCOUNT=dashboard 'run remote/passwd-lb.sh'
! grep -q 'docker kill\|docker compose' "$CALLS" && ok "没有 reload HAProxy" || bad "改 Dashboard 密码时动了 HAProxy"
expect "改状态页密码：平滑 reload" 0 "状态页换上了新密码" with $(as_lb) ACCOUNT=stats 'run remote/passwd-lb.sh'
grep -q 'docker kill -s HUP emqx-haproxy' "$CALLS" && ok "给 HAProxy 发了 HUP（已有连接不断开）" || bad "没有 reload HAProxy"
rm -f "$TMP/base/.env"
expect "入口还没安装" 1 "还没有安装" with $(as_lb) ACCOUNT=stats 'run remote/passwd-lb.sh'

# 配置文件里的也换了：改完之后引擎带着新密码接着「生成配置」「同步配置」
base_env; render_env
run remote/render.sh >/dev/null 2>&1 && run remote/apply.sh >/dev/null 2>&1
grep -q 'default_password = "Dash_12345678"' "$TMP/base/emqx/emqx.conf" || bad "准备：emqx.conf 里没有初始密码"
with DASHBOARD_PASSWORD="$NEWPW" 'run remote/render.sh >/dev/null 2>&1 && run remote/apply.sh >/dev/null 2>&1'
grep -q "default_password = \"$NEWPW\"" "$TMP/base/emqx/emqx.conf" && ok "emqx.conf 里的初始密码跟着换了" || bad "emqx.conf 没有跟着换"
with $(as_lb) HAPROXY_STATS_PASSWORD=Stats_New_1 'run remote/render.sh >/dev/null 2>&1 && run remote/apply.sh >/dev/null 2>&1'
grep -q 'Stats_New_1' "$TMP/base/haproxy/haproxy.cfg" && ! grep -q 'Stats_12345678' "$TMP/base/haproxy/haproxy.cfg" && ok "入口的 haproxy.cfg 里状态页密码跟着换了" || bad "haproxy.cfg 没有跟着换"

# 清单
cmd_line() { awk -v c="$1" -v k="$2" '/^\[\[command\]\]/{f=0} $0 == "id = \"" c "\"" {f=1} f && index($0, k " = ") == 1 {print; exit}' "$PACK/pack.toml"; }
cmd_line passwd steps | grep -q '"inventory", "passwd", "hw", .*"render", "localize", "apply", "passwd-lb"\]' && ok "清单：先改集群里的，再生成并同步配置，最后换入口" || bad "passwd 命令的步骤顺序不对：$(cmd_line passwd steps)"
cmd_line passwd after | grep -q '"passwd"' && cmd_line passwd danger | grep -q true && ok "清单：集群里改成了就保存新密码；是危险命令" || bad "passwd 命令没有 after / danger"
for kv in 'dashboard = "DASHBOARD_PASSWORD"' 'stats = "HAPROXY_STATS_PASSWORD"'; do
  grep -qx "$kv" "$PACK/pack.toml" && ok "清单：${kv%% *} 存到 ${kv##* }" || bad "清单里没有 ${kv}"
done
cmd_line passwd options | grep -qi 'cookie\|api' && bad "Cookie / API Key 不该在这里改" || ok "Cookie、API Key 不在可改的账号里"
cmd_line mqtt-users steps | grep -q '\["inventory", "setup-auth"\]' && ok "清单：有「同步 MQTT 账号」，把参数里的账号写进运行中的集群" || bad "没有同步 MQTT 账号的命令"
cmd_line reconfigure steps | grep -q 'setup-auth' && bad "「更新配置」不该去碰运行中的账号" || ok "「更新配置」不碰账号（集群没起来时也能用）"
base_env; run remote/setup-auth.sh >/dev/null 2>&1; : >"$CALLS"
expect "同步 MQTT 账号：改了密码的更新、新加的新建" 0 "MQTT 账号 device 已就绪" with 'MQTT_USERS=app:Changed_Pass_9 device:Dev_Pass_123' 'run remote/setup-auth.sh'
grep -q Changed_Pass_9 "$STATE/user-app" && grep -q Dev_Pass_123 "$STATE/user-device" && [ -f "$STATE/user-backend" ] && ok "运行中的集群里：app 换了密码、device 新建、参数里删掉的 backend 还在（不删）" || bad "MQTT 账号没有同步对"

echo "== MQTT 连接账号：安装时建好；「修改账号密码」默认改的就是它 =="
MQ_OLD=Mq_Old_112233; MQ_NEW=Mq_New_445566
mq_env() { base_env; export MQTT_USER=app MQTT_PASSWORD=$MQ_OLD MQTT_USERS="backend:Bk_Pass_123:super"; touch "$STATE/authn"; printf '{"user_id":"app","password":"%s","is_superuser":false}' "$MQ_OLD" >"$STATE/user-app"; : >"$CALLS"; }
upw() { sed -n 's/.*"password":"\([^"]*\)".*/\1/p' "$STATE/user-$1" 2>/dev/null; }
base_env; export MQTT_USER=app MQTT_PASSWORD=$MQ_OLD MQTT_USERS="backend:Bk_Pass_123:super"
expect "安装时建好连接账号" 0 "MQTT 连接账号 app 已就绪" run remote/setup-auth.sh
[ "$(upw app)" = "$MQ_OLD" ] && [ "$(upw backend)" = Bk_Pass_123 ] && ok "连接账号和更多账号都建了，密码各是各的" || bad "账号没建对"
grep -q '"is_superuser":false' "$STATE/user-app" && ok "连接账号不是超级用户" || bad "连接账号成了超级用户"
expect "更多账号里也写了连接账号：按那里的来，并提醒" 0 "这次按那里的密码来" with 'MQTT_USERS=app:From_List_999' 'run remote/setup-auth.sh'
[ "$(upw app)" = From_List_999 ] && ok "没有悄悄换成另一个密码" || bad "同名时密码不对：$(upw app)"
ONE="QIMEN_NODES=10.0.0.11 22 emqx -"
expect "检查参数时也提醒同名" 0 "「更多 MQTT 账号」里也写了连接账号 app" with "$ONE" VIP= 'MQTT_USERS=app:From_List_999' 'run remote/check-inventory.sh'
expect "连接密码太短" 1 "至少 6 位" with "$ONE" VIP= MQTT_PASSWORD=abc 'run remote/check-inventory.sh'
mq_env
out=$(pw mqtt "$MQ_NEW" 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "MQTT 连接账号 app 的密码已修改，并用新密码连接验证过" && ok "改连接账号的密码" || bad "改连接账号密码失败（${rc}）：${out}"
[ "$(upw app)" = "$MQ_NEW" ] && ok "集群里换成了新密码" || bad "集群里的密码不对：$(upw app)"
grep -q '^MQTT 10.0.0.11:1883 ' "$CALLS" && ok "改完真的用新密码连了一次 MQTT" || bad "没有用新密码试连"
[ "$(upw backend)" = "" ] || [ "$(upw backend)" = Bk_Pass_123 ] && ok "别的账号没动" || bad "动了别的账号"
if printf '%s' "$out" | grep -qF -e "$MQ_NEW" -e "$MQ_OLD" || grep -v '^API ' "$CALLS" | grep -qF -e "$MQ_NEW" -e "$MQ_OLD"; then bad "新旧密码出现在输出或命令行上"; else ok "新旧密码都不在输出里，也不在任何命令行上"; fi
! grep -q '^DASH \|^CTL ' "$CALLS" && ok "没有碰 Dashboard 的账号" || bad "改 MQTT 账号却动了 Dashboard"
mq_env; printf '{"user_id":"app","password":"%s","is_superuser":true}' "$MQ_OLD" >"$STATE/user-app"
pw mqtt "$MQ_NEW" >/dev/null 2>&1; grep -q '"is_superuser":true' "$STATE/user-app" && ok "原来是超级用户的，改完还是" || bad "改密码把超级用户弄丢了"
mq_env
expect "别的节点跳过" 0 "不是种子节点" pw mqtt "$MQ_NEW" QIMEN_NODE_HOST=10.0.0.12
[ "$(upw app)" = "$MQ_OLD" ] && ok "别的节点没有改" || bad "不是种子节点却改了"
mq_env; rm -f "$STATE/user-app"
expect "账号还不存在（改过账号名）：新建" 0 "原来还不存在，已经新建" pw mqtt "$MQ_NEW"
[ "$(upw app)" = "$MQ_NEW" ] && ok "新账号的密码是新的" || bad "新账号没建对"
mq_env
expect "新密码连不上：改回原来的" 1 "已经改回原来的密码" pw mqtt "$MQ_NEW" FAKE_MQTT_REJECT=1
[ "$(upw app)" = "$MQ_OLD" ] && ok "确实改回去了" || bad "没有改回去：$(upw app)"
mq_env; rm -f "$STATE/user-app"
expect "新建的账号连不上：删掉刚建的" 1 "已经把刚建的账号删掉" pw mqtt "$MQ_NEW" FAKE_MQTT_REJECT=1
[ ! -e "$STATE/user-app" ] && ok "没有留下半个账号" || bad "失败了账号还在"
mq_env
expect "MQTT 端口连不上：密码已改，如实提醒没法试连" 0 "没法用新密码试连一次" pw mqtt "$MQ_NEW" FAKE_MQTT_DOWN=10.0.0.11
mq_env
expect "EMQX 不让改：密码没有变" 1 "密码没有变" pw mqtt "$MQ_NEW" FAKE_PUT_FAIL=1
[ "$(upw app)" = "$MQ_OLD" ] && ok "原密码还在" || bad "失败了密码却变了"
mq_env
expect "更多账号里有同名的：先让用户去掉" 1 "先在「编辑部署」里把它从「更多 MQTT 账号」里去掉" pw mqtt "$MQ_NEW" 'MQTT_USERS=app:From_List_999'
[ "$(upw app)" = "$MQ_OLD" ] && ok "没有改" || bad "不该改的改了"
mq_env
expect "开着匿名接入：没有密码可改" 1 "允许匿名接入" pw mqtt "$MQ_NEW" ALLOW_ANONYMOUS=true
mq_env; rm -f "$STATE/authn"
expect "还没装好（认证没启用）：说清先安装" 1 "先点「安装」" pw mqtt "$MQ_NEW"
mq_env
expect "新密码太短" 1 "至少 6 位" pw mqtt abc
expect "新密码里有引号" 1 "不能用的字符" pw mqtt 'a"b12345'
mq_env
expect "关了节点直连：经入口试连" 0 "并用新密码连接验证过" pw mqtt "$MQ_NEW" DIRECT_LISTENER=false
grep -q '^MQTT 10.0.0.100:1883 \|^MQTT 10.0.0.21:1883 ' "$CALLS" && ok "试连走的是入口" || bad "没有经入口：$(grep '^MQTT' "$CALLS")"
T2="$PACK/pack.toml"
awk '/^\[\[command\]\]/{c=0} /^id = "passwd"$/{c=1} c && /^options = /{print; exit}' "$T2" | grep -q '^options = \["mqtt", "dashboard", "stats"\]' && awk '/^\[\[command\]\]/{c=0} /^id = "passwd"$/{c=1} c && /^key = "ACCOUNT"/{k=1} c && k && /^default = /{print; exit}' "$T2" | grep -q '"mqtt"' && ok "「修改账号密码」第一个、默认的就是 MQTT 连接账号" || bad "默认改的不是连接账号"
grep -q '^mqtt = "MQTT_PASSWORD"$' "$T2" && ok "改成了之后存到「MQTT 连接密码」" || bad "saves.to 里没有 mqtt"
[ "$(grep -c '^password = "MQTT_PASSWORD"$' "$T2")" = 6 ] && ! grep -q '^password = "MQTT_USERS"$' "$T2" && ok "连接信息里 MQTT 的账号密码指到连接账号" || bad "连接信息里 MQTT 的密码没有指到连接账号"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
