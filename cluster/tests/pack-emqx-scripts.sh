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
  *) exit 0 ;;
esac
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
  "PUT /authentication/password_based:built_in_database/users/"*) u=${path##*/}; printf '%s' "$body" >"$STATE/user-$u"; reply "{\"user_id\":\"$u\"}" 200 ;;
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
  unset FAKE_CONTAINER FAKE_UP FAKE_RUNNING FAKE_API_CODE FAKE_NO_SYNC FAKE_MQTT_OPEN FAKE_MQTT_DOWN FAKE_STATS IMAGE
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

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
