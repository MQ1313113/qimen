#!/usr/bin/env bash
# 离线测试 RabbitMQ 部署包（src-tauri/packs/rabbitmq）里的节点脚本：用假的 docker / curl 模拟容器、rabbitmqctl 和 HTTP API，
# 把校验规则、探测的三种结果、同步配置和 Cookie、重建（维护模式的先后顺序）、收尾、冒烟测试、状态都跑一遍。
# 不连任何主机，不往仓库里写东西。证明不了真实 Docker / RabbitMQ 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-rabbitmq-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/rabbitmq"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-rabbit-scripts.XXXXXX")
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
echo "docker $*" >>"$CALLS"
case "$1" in
  inspect)
    [ "${FAKE_CONTAINER:-1}" = 1 ] || exit 1
    # FAKE_UNHEALTHY_FOR=N：头 N 次问都还在启动
    n=$(($(cat "$STATE/inspects" 2>/dev/null || echo 0) + 1)); echo "$n" >"$STATE/inspects"
    if [ "$n" -le "${FAKE_UNHEALTHY_FOR:-0}" ]; then echo starting; else echo "${FAKE_HEALTH:-healthy}"; fi
    exit 0 ;;
  exec) [ "${FAKE_CONTAINER:-1}" = 1 ] || exit 1 ;;
  stats)
    [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
    printf 'rabbitmq%s\t412.3MiB / 1GiB\t40.26%%\n' "${QIMEN_SUFFIX:-}"
    printf 'rabbitmq-haproxy%s\t20.1MiB / 512MiB\t3.93%%\n' "${QIMEN_SUFFIX:-}"
    printf 'kafka\t900MiB / 2GiB\t43.9%%\n'
    exit 0 ;;
  *) exit 0 ;;
esac
# docker exec -i <容器> rabbitmqctl -q <子命令> …：账号库是带状态的（$STATE/users：账号<TAB>密码<TAB>角色），
# 密码从标准输入来；真的 rabbitmqctl 会拒绝的那一面也做出来（账号不存在、密码不对、vhost 不存在）
if [ "$2" = -i ] && [ "$4" = rabbitmqctl ]; then
  shift 5; sub=$1; shift
  U="$STATE/users"; touch "$U"
  has() { awk -F'\t' -v u="$1" '$1 == u { f = 1 } END { exit !f }' "$U"; }
  case "$sub" in
    list_users) [ -z "${FAKE_USERS_FAIL:-}" ] || { echo "Error: unable to perform an operation on node" >&2; exit 69; }; awk -F'\t' '{ printf "%s\t[%s]\n", $1, $3 }' "$U" ;;
    change_password)
      IFS= read -r pw || { echo "Password is not provided via argument or stdin" >&2; exit 70; }
      has "$1" || { echo "User \"$1\" does not exist" >&2; exit 67; }
      [ -z "${FAKE_CHPW_FAIL:-}" ] || { echo "Error: operation change_password failed" >&2; exit 70; }
      n=$(($(cat "$STATE/chpw" 2>/dev/null || echo 0) + 1)); echo "$n" >"$STATE/chpw"
      # FAKE_CHPW_BROKEN=1：第一次改的时候存进去的不是给的那个（改了却登录不上）；=all：每次都这样
      if [ "${FAKE_CHPW_BROKEN:-}" = all ] || { [ "${FAKE_CHPW_BROKEN:-}" = 1 ] && [ "$n" = 1 ]; }; then pw="broken-$n"; fi
      awk -F'\t' -v u="$1" -v p="$pw" 'BEGIN { OFS = "\t" } $1 == u { $2 = p } { print }' "$U" >"$U.tmp" && mv "$U.tmp" "$U" ;;
    add_user)
      IFS= read -r pw || { echo "Password is not provided via argument or stdin" >&2; exit 70; }
      has "$1" && { echo "User \"$1\" already exists" >&2; exit 70; }
      [ -z "${FAKE_ADD_FAIL:-}" ] || { echo "Error: add_user failed" >&2; exit 70; }
      [ -z "${FAKE_ADD_BROKEN:-}" ] || pw=broken
      printf '%s\t%s\t\n' "$1" "$pw" >>"$U" ;;
    authenticate_user)
      IFS= read -r pw || exit 70
      awk -F'\t' -v u="$1" -v p="$pw" '$1 == u && $2 == p { f = 1 } END { exit !f }' "$U" || { echo "Error: failed to authenticate user \"$1\"" >&2; exit 65; } ;;
    set_user_tags) has "$1" || exit 67; [ -z "${FAKE_TAGS_FAIL:-}" ] || exit 70
      awk -F'\t' -v u="$1" -v t="$2" 'BEGIN { OFS = "\t" } $1 == u { $3 = t } { print }' "$U" >"$U.tmp" && mv "$U.tmp" "$U" ;;
    set_permissions)   # -p <vhost> <账号> <conf> <write> <read>
      has "$3" || exit 67
      case " ${FAKE_VHOSTS:-/} " in *" $2 "*) ;; *) echo "Virtual host \"$2\" does not exist" >&2; exit 68 ;; esac
      printf '%s\t%s\t%s\t%s\t%s\n' "$3" "$2" "$4" "$5" "$6" >>"$STATE/perms" ;;
    delete_user) has "$1" || exit 67; awk -F'\t' -v u="$1" '$1 != u' "$U" >"$U.tmp" && mv "$U.tmp" "$U" ;;
    *) echo "假 rabbitmqctl 不认识 $sub" >&2; exit 64 ;;
  esac
  exit 0
fi
cmd="${@: -1}"   # docker exec rabbitmq bash -c "<命令>"
case "$cmd" in
  *"cluster_status --formatter json"*)
    [ -z "${FAKE_STATUS_FAIL:-}" ] || exit 69
    out='{"running_nodes":['; i=0
    while [ $i -lt "${FAKE_RUNNING:-3}" ]; do out="$out\"rabbit@10.0.0.4$((i + 1))\","; i=$((i + 1)); done
    echo "${out%,}],\"disk_nodes\":[\"rabbit@10.0.0.41\"]}" ;;
  *"rabbitmq-diagnostics -q cluster_status"*) printf 'Disk Nodes\n\nrabbit@10.0.0.41\nrabbit@10.0.0.42\n\nFeature flags\n\nFlag: x\n' ;;
  *await_online_quorum_plus_one*) exit "${FAKE_QUORUM_RC:-0}" ;;
  *"rabbitmq-upgrade -q drain"*) exit "${FAKE_DRAIN_RC:-0}" ;;
  *"rabbitmq-upgrade -q revive"*) exit 0 ;;
  *enable_feature_flag*) exit "${FAKE_FLAGS_RC:-0}" ;;
  *"delete_user guest"*) exit 0 ;;
  *list_users*) [ -z "${FAKE_USERS_FAIL:-}" ] || exit 69; printf 'admin\t[administrator]\n'; [ -n "${FAKE_NO_APP_USER:-}" ] || printf 'app\t[management]\n' ;;
  *"rebalance quorum"*) exit "${FAKE_REBALANCE_RC:-0}" ;;
  *check_local_alarms*) echo "${FAKE_ALARM:-Node rabbit@10.0.0.41 reported no local alarms}" ;;
  *list_queues*) printf 'orders\tquorum\t[rabbit@a,rabbit@b,rabbit@c]\t[rabbit@a,rabbit@b]\nlogs\tquorum\t[rabbit@a,rabbit@b,rabbit@c]\t[rabbit@a,rabbit@b,rabbit@c]\nold\tclassic\t\t\n' ;;
  *quorum_status*) echo "Node Name  Raft State"; echo "rabbit@10.0.0.41  leader" ;;
  *delete_queue*) rm -f "$STATE/queue" ;;
esac
exit 0
EOS
cat >"$BIN/curl" <<'EOS'
#!/bin/bash
# 假 curl：RabbitMQ 的 HTTP API。凭据在标准输入里（-K -）
cfg=$(cat)
echo "curl $*" >>"$CALLS"
printf '%s\n' "$cfg" | grep -q '^user = "' && echo "CRED-VIA-STDIN" >>"$CALLS"
method="" url="" data=""
while [ $# -gt 0 ]; do case "$1" in -X) method=$2; shift ;; -d) data=$2; shift ;; http*) url=$1 ;; esac; shift; done
case " ${FAKE_API_DOWN:-} " in *" $(printf '%s' "$url" | sed 's#http://\([^/]*\)/.*#\1#') "*) exit 7 ;; esac
case "$method $url" in
  "PUT "*/api/queues/*) [ -z "${FAKE_DECLARE_FAIL:-}" ] || exit 22; : >"$STATE/queue"; printf '%s' "$url" >"$STATE/queue-url" ;;
  "POST "*/publish)
    n=$(($(cat "$STATE/published" 2>/dev/null || echo 0) + 1)); echo "$n" >"$STATE/published"
    if [ "$n" -gt "${FAKE_ROUTED:-50}" ]; then echo '{"routed":false}'; exit 0; fi
    printf '%s\n' "$data" | sed -n 's/.*"payload":"\([^"]*\)".*/\1/p' >>"$STATE/payloads"
    echo '{"routed":true}' ;;
  "POST "*/get) head -n "${FAKE_GET:-50}" "$STATE/payloads" 2>/dev/null | sed 's/.*/{"payload":"&"}/' | tr '\n' ',' ;;
esac
exit 0
EOS
printf '#!/bin/bash\nexit 0\n' >"$BIN/sleep"
printf '#!/bin/bash\necho "chown $*" >>"$CALLS"\n' >"$BIN/chown"
cat >"$BIN/sed" <<'EOS'
#!/bin/bash
# macOS 的 sed -i 要多一个参数；节点上是 GNU sed
if [ "$1" = -i ]; then shift; exec /usr/bin/sed -i '' "$@"; fi
exec /usr/bin/sed "$@"
EOS
chmod +x "$BIN"/*
export PATH="$BIN:$PATH"

SPLIT="10.0.0.41 22 rabbit
10.0.0.42 22 rabbit
10.0.0.43 22 rabbit
10.0.0.51 22 proxy
10.0.0.52 22 proxy"

base_env() {
  export BASE_DIR="$TMP/base" DATA_DIR="$TMP/data" CLUSTER_NAME=rabbit_prod
  export ADMIN_USER=admin ADMIN_PASSWORD=Admin_Pass_12345 APP_USER=app APP_PASSWORD=App_Pass_12345 APP_VHOST=/
  export MONITOR_USER=monitor MONITOR_PASSWORD=Monitor_Pass_12345 ERLANG_COOKIE=CookieCookie1234567890 STATS_PASSWORD=Stats_Pass_12345
  export AMQP_PORT=5672 MGMT_PORT=15672 PROM_PORT=15692 PROXY_AMQP_PORT=5672 PROXY_MGMT_PORT=15672 PROXY_STATS_PORT=8405
  export VIP="" VIP_IFACE="" VRRP_PASS=abc12345 MEM_WATERMARK=60 QUORUM_GROUP_SIZE=3
  export QIMEN_NODES="$SPLIT" QIMEN_NODE_HOST=10.0.0.41 QIMEN_NODE_ROLES=rabbit
  unset FAKE_CONTAINER FAKE_HEALTH FAKE_UNHEALTHY_FOR FAKE_STATUS_FAIL FAKE_RUNNING FAKE_QUORUM_RC FAKE_DRAIN_RC FAKE_FLAGS_RC FAKE_USERS_FAIL \
    FAKE_NO_APP_USER FAKE_STATS_FAIL FAKE_CHPW_FAIL FAKE_CHPW_BROKEN FAKE_ADD_FAIL FAKE_ADD_BROKEN FAKE_TAGS_FAIL FAKE_VHOSTS QIMEN_SUFFIX ACCOUNT NEW_PASSWORD MEM_LIMIT_MB FAKE_REBALANCE_RC FAKE_ALARM FAKE_API_DOWN FAKE_DECLARE_FAIL FAKE_ROUTED FAKE_GET IMAGE SMOKE_KEEP \
    TLS_CERT TLS_KEY TLS_CA TLS_VERIFY_PEER AMQPS_PORT PROXY_AMQPS_PORT QIMEN_LAYOUT
  rm -rf "$TMP/base" "$TMP/data"; mkdir -p "$TMP/base"; rm -f "$STATE"/*; : >"$CALLS"
}
# 标准输入给空的：引擎执行节点脚本时就是这样，脚本不该等着读它
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
as() { echo "QIMEN_NODE_HOST=$1 QIMEN_NODE_ROLES=$2"; }
# 某条命令在调用记录里第一次出现的行号（用来核对先后顺序）
at() { grep -n -- "$1" "$CALLS" | head -1 | cut -d: -f1; }

echo "== 校验节点和参数 =="
base_env
expect "示例清单通过" 0 "校验通过：rabbit 3 台，入口 2 台；仲裁队列副本数 3" run remote/check-inventory.sh
expect "rabbit 是偶数台" 1 "必须为奇数（当前 2）" with "QIMEN_NODES=10.0.0.41 22 rabbit
10.0.0.42 22 rabbit" 'run remote/check-inventory.sh'
expect "单节点可以，仲裁副本数自动降为 1" 0 "仲裁队列副本数 1" with "QIMEN_NODES=10.0.0.41 22 rabbit" 'run remote/check-inventory.sh'
expect "IP 和主机名混用" 1 "要么全部是 IP，要么全部是主机名" with "QIMEN_NODES=10.0.0.41 22 rabbit
mq-b 22 rabbit
mq-c 22 rabbit" 'run remote/check-inventory.sh'
expect "入口和 rabbit 同机、端口没错开" 1 "入口端口不能和节点端口相同（5672）" with "QIMEN_NODES=10.0.0.41 22 rabbit,proxy" 'run remote/check-inventory.sh'
expect "入口和 rabbit 同机、端口错开了" 0 "" with "QIMEN_NODES=10.0.0.41 22 rabbit,proxy" PROXY_AMQP_PORT=5673 PROXY_MGMT_PORT=15673 'run remote/check-inventory.sh'
expect "启用 VIP 但入口不是 2 台" 1 "需要恰好 2 个入口节点（当前 1）" with VIP=10.0.0.100 VIP_IFACE=eth0 "QIMEN_NODES=10.0.0.41 22 rabbit
10.0.0.51 22 proxy" 'run remote/check-inventory.sh'
expect "启用 VIP 没填网卡" 1 "必须填写「VIP 网卡」" with VIP=10.0.0.100 'run remote/check-inventory.sh'
expect "启用 VIP、两台入口、填了网卡" 0 "VIP 10.0.0.100" with VIP=10.0.0.100 VIP_IFACE=eth0 'run remote/check-inventory.sh'
expect "内存告警阈值超范围" 1 "需为 20～80" with MEM_WATERMARK=95 'run remote/check-inventory.sh'
expect "vhost 里有空格" 1 "不能包含引号或空格" with 'APP_VHOST=my vhost' 'run remote/check-inventory.sh'
expect "节点间 Cookie 太短" 1 "ERLANG_COOKIE 至少 6 位" with ERLANG_COOKIE=short 'run remote/check-inventory.sh'

echo "== 探测的三种结果 =="
base_env
expect "容器健康" 0 "" run probe/rabbit-healthy.sh
expect "还在启动 = 不健康" 1 "状态 starting" with FAKE_HEALTH=starting 'run probe/rabbit-healthy.sh'
expect "容器不存在 = 查不出来" 2 "容器 rabbitmq 不存在" with FAKE_CONTAINER=0 'run probe/rabbit-healthy.sh'
expect "集群成员全部在线" 0 "" run probe/cluster-full.sh
expect "少一个成员 = 不健康，给出数量" 1 "集群只有 2/3 个节点在线" with FAKE_RUNNING=2 'run probe/cluster-full.sh'
expect "查询失败 = 查不出来，不当成全部在线" 2 "查询集群状态失败" with FAKE_STATUS_FAIL=1 'run probe/cluster-full.sh'
expect "容器没在运行 = 查不出来" 2 "查询集群状态失败" with FAKE_CONTAINER=0 'run probe/cluster-full.sh'
expect "入口节点不算在成员数里（5 台清单、3 个 rabbit）" 1 "集群只有 5/3 个节点在线" with FAKE_RUNNING=5 'run probe/cluster-full.sh'

echo "== 同步配置和节点间 Cookie =="
base_env
mkdir -p "$TMP/base/rabbitmq" "$TMP/base/.incoming/rabbitmq" "$TMP/base/.incoming/haproxy"
echo old >"$TMP/base/rabbitmq/rabbitmq.conf"
echo new >"$TMP/base/.incoming/rabbitmq/rabbitmq.conf"; echo cfg >"$TMP/base/.incoming/haproxy/haproxy.cfg"
echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"
expect "暂存目录不完整（缺 .env）时什么都不动" 1 "暂存目录不完整" run remote/apply.sh
echo "RABBITMQ_IMAGE=x" >"$TMP/base/.incoming/.env"
expect "Cookie 是空的：拒绝，而且什么都不动" 1 "节点间 Cookie 是空的" with ERLANG_COOKIE= 'run remote/apply.sh'
[ "$(cat "$TMP/base/rabbitmq/rabbitmq.conf")" = old ] && [ ! -e "$TMP/data/data/.erlang.cookie" ] && ok "配置没有被换掉，也没有写出空的 Cookie 文件" || bad "Cookie 为空时不该动任何东西"
expect "完整时同步进去并写 Cookie" 0 "节点间 Cookie 已写入" run remote/apply.sh
[ "$(cat "$TMP/base/rabbitmq/rabbitmq.conf")" = new ] && [ ! -d "$TMP/base/.incoming" ] && ok "配置换成新的，暂存目录已清掉" || bad "同步结果不对"
[ "$(cat "$TMP/data/data/.erlang.cookie")" = CookieCookie1234567890 ] && ok "Cookie 内容正确（没有多出换行）" || bad "Cookie 内容不对"
[ "$(stat -f %Lp "$TMP/data/data/.erlang.cookie" 2>/dev/null || stat -c %a "$TMP/data/data/.erlang.cookie")" = 400 ] && ok "Cookie 权限是 400" || bad "Cookie 权限不对"
grep -q "^chown 999:999 $TMP/data/data/.erlang.cookie.tmp$" "$CALLS" && grep -q "^chown -R 999:999 $TMP/base/rabbitmq$" "$CALLS" && grep -q "^chown -R 0:0 $TMP/base/haproxy$" "$CALLS" \
  && ok "Cookie 和 rabbitmq 目录归容器用户（999），haproxy 目录归 root" || bad "属主不对"
if grep -q CookieCookie1234567890 "$CALLS"; then bad "Cookie 出现在了命令行上"; else ok "Cookie 没有出现在任何命令行上"; fi
base_env
mkdir -p "$TMP/base/.incoming/haproxy"; echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"; echo "A=1" >"$TMP/base/.incoming/.env"
expect "入口节点不写 Cookie（Cookie 为空也不影响）" 0 "配置已同步" with $(as 10.0.0.51 proxy) ERLANG_COOKIE= 'run remote/apply.sh'
[ ! -e "$TMP/data/data/.erlang.cookie" ] && ok "入口节点上没有 Cookie 文件" || bad "入口节点不该有 Cookie"

echo "== 重建 RabbitMQ（维护模式的先后顺序） =="
base_env
printf 'RABBITMQ_IMAGE=rabbitmq:4.1-management\nHAPROXY_IMAGE=haproxy:2.8-alpine\n' >"$TMP/base/.env"
expect "正常重建" 0 "已重建并退出维护模式" with FAKE_UNHEALTHY_FOR=2 'run remote/recreate-rabbit.sh'
a=$(at await_online_quorum_plus_one); b=$(at 'rabbitmq-upgrade -q drain'); c=$(at 'compose up -d --force-recreate rabbitmq'); d=$(at 'rabbitmq-upgrade -q revive')
[ -n "$a" ] && [ -n "$b" ] && [ -n "$c" ] && [ -n "$d" ] && [ "$a" -lt "$b" ] && [ "$b" -lt "$c" ] && [ "$c" -lt "$d" ] && ok "顺序：查多数派 → 进维护模式 → 重建 → 退出维护模式" || bad "顺序不对：$a $b $c $d"
[ "$(grep -c '^docker inspect' "$CALLS")" -ge 3 ] && ok "等到容器健康之后才退出维护模式" || bad "没有等容器健康"
grep -q '^RABBITMQ_IMAGE=rabbitmq:4.1-management$' "$TMP/base/.env" && ok "重启不改镜像" || bad "重启不该改镜像"
: >"$CALLS"; rm -f "$STATE/inspects"
expect "停掉会让队列失去多数派：不动它" 1 "失去多数派，没有动它" with FAKE_QUORUM_RC=69 'run remote/recreate-rabbit.sh'
if grep -q 'drain\|force-recreate' "$CALLS"; then bad "多数派检查没过时不该进维护模式或重建"; else ok "没有进维护模式，也没有重建"; fi
: >"$CALLS"; rm -f "$STATE/inspects"
expect "进维护模式失败只提醒，照样重建" 0 "进入维护模式失败，继续重启" with FAKE_DRAIN_RC=1 'run remote/recreate-rabbit.sh'
: >"$CALLS"; rm -f "$STATE/inspects"
expect "升级：镜像写进 .env 再重建" 0 "镜像已改为 rabbitmq:4.1.4-management" with IMAGE=rabbitmq:4.1.4-management 'run remote/recreate-rabbit.sh'
grep -q '^RABBITMQ_IMAGE=rabbitmq:4.1.4-management$' "$TMP/base/.env" && grep -q '^HAPROXY_IMAGE=haproxy:2.8-alpine$' "$TMP/base/.env" && ok ".env 里只改了 RabbitMQ 镜像" || bad ".env 改得不对"
e=$(at 'rabbitmq-upgrade -q drain'); f=$(at 'docker image inspect'); [ -n "$e" ] && [ -n "$f" ] && [ "$e" -lt "$f" ] && ok "先进维护模式，再换镜像" || bad "换镜像的时机不对"
: >"$CALLS"; rm -f "$STATE/inspects"
expect "镜像名里有奇怪的字符：一开始就拒绝" 1 "不支持的字符" with 'IMAGE=rabbitmq:4.1;reboot' 'run remote/recreate-rabbit.sh'
[ ! -s "$CALLS" ] && ok "被拒绝时什么都没做（没有进维护模式）" || bad "镜像名不合法时不该碰容器"
: >"$CALLS"; rm -f "$STATE/inspects"
expect "重建后一直不健康：超时失败，不退出维护模式" 1 "600 秒内没有恢复健康" with FAKE_HEALTH=starting 'run remote/recreate-rabbit.sh'
grep -q 'rabbitmq-upgrade -q revive' "$CALLS" && bad "没恢复健康时不该执行 revive" || ok "没有执行 revive"
rm -f "$TMP/base/.env"
expect "还没安装时说明原因" 1 "还没有安装" run remote/recreate-rabbit.sh

echo "== 收尾、特性开关、均衡 =="
base_env
expect "收尾：启用特性开关、删 guest、确认账号" 0 "账号已导入：admin（管理员）/ app（业务）/ monitor（监控）" run remote/post-up.sh
grep -q 'enable_feature_flag all' "$CALLS" && grep -q 'delete_user guest' "$CALLS" && ok "启用了特性开关并删除 guest" || bad "收尾命令不全"
expect "业务账号没导入要失败" 1 "业务账号没有导入" with FAKE_NO_APP_USER=1 'run remote/post-up.sh'
expect "账号查不出来要失败（不当成已导入）" 1 "查询账号失败" with FAKE_USERS_FAIL=1 'run remote/post-up.sh'
expect "特性开关失败只提醒" 0 "启用特性开关失败" with FAKE_FLAGS_RC=1 'run remote/post-up.sh'
expect "升级后启用特性开关" 0 "特性开关已启用" run remote/enable-flags.sh
expect "均衡队列 leader" 0 "已重新均衡" run remote/rebalance.sh
expect "均衡失败只提醒" 0 "重新均衡队列 leader 失败" with FAKE_REBALANCE_RC=1 'run remote/rebalance.sh'

echo "== 冒烟测试 =="
base_env
expect "发 50 条、读回 50 条" 0 "冒烟测试通过" run remote/smoke.sh
[ ! -f "$STATE/queue" ] && ok "测试队列用完已删除" || bad "测试队列没有删掉"
grep -q '^curl .*http://10.0.0.51:15672/api/queues/%2F/mq_smoke_' "$CALLS" && ok "没有 VIP 时入口是第一台入口节点，默认 vhost 写成 %2F" || bad "入口地址或 vhost 不对：$(grep '^curl' "$CALLS" | head -1)"
if grep '^curl ' "$CALLS" | grep -q 'App_Pass_12345'; then bad "业务账号密码出现在了 curl 的命令行上"; else ok "业务账号密码没有出现在命令行上"; fi
[ "$(grep -c '^CRED-VIA-STDIN' "$CALLS")" = 52 ] && ok "52 次 API 调用的凭据都走标准输入" || bad "凭据的传法不对"
base_env
expect "有 VIP 时入口走 VIP" 0 "经 10.0.0.100:15672" with VIP=10.0.0.100 'run remote/smoke.sh'
base_env
expect "没有入口节点时直连本节点" 0 "经 10.0.0.41:15672" with "QIMEN_NODES=10.0.0.41 22 rabbit" 'run remote/smoke.sh'
base_env
expect "单独的业务 vhost" 0 "冒烟测试通过" with APP_VHOST=orders 'run remote/smoke.sh'
grep -q '/api/queues/orders/mq_smoke_' "$CALLS" && grep -q "delete_queue 'mq_smoke_[0-9]*' --vhost 'orders'" "$CALLS" && ok "队列建在业务 vhost 里，也从那里删" || bad "vhost 用得不对"
base_env
expect "入口连不上" 1 "声明队列失败" with FAKE_API_DOWN=10.0.0.51:15672 'run remote/smoke.sh'
base_env
expect "有消息没被路由要失败" 1 "第 31 条消息没有被路由到队列" with FAKE_ROUTED=30 'run remote/smoke.sh'
[ ! -f "$STATE/queue" ] && ok "失败时测试队列也删掉了" || bad "失败时测试队列留在了集群里"
base_env
expect "读回的条数不够要失败" 1 "读回 48 条，期望 50" with FAKE_GET=48 'run remote/smoke.sh'
base_env
expect "勾了保留就不删" 0 "已保留测试队列" with SMOKE_KEEP=true 'run remote/smoke.sh'
[ -f "$STATE/queue" ] && ok "测试队列还在" || bad "勾了保留却删掉了"

echo "== 状态 =="
base_env
expect "第一台 rabbit：告警、集群成员、副本不足的队列" 0 "orders 成员=3 在线=2" run remote/status.sh
out=$(run remote/status.sh 2>&1)
printf '%s' "$out" | grep -q 'logs 成员' && bad "副本齐全的队列不该列出来" || ok "副本齐全的队列和普通队列不列出来"
printf '%s' "$out" | grep -q 'Flag: x' && bad "特性开关列表不该打印" || ok "集群状态只打印成员部分"
expect "别的 rabbit 节点只看自己的容器和告警" 0 "告警：Node rabbit@10.0.0.41 reported no local alarms" with $(as 10.0.0.42 rabbit) 'run remote/status.sh'
out=$(with $(as 10.0.0.42 rabbit) 'run remote/status.sh' 2>&1); printf '%s' "$out" | grep -q '== 集群状态' && bad "不是第一台不该打印集群状态" || ok "不是第一台不打印集群状态"

echo "== 重建 HAProxy =="
base_env
expect "还没安装时说明原因" 1 "还没有安装" run remote/recreate-proxy.sh
echo "A=1" >"$TMP/base/.env"
expect "重建 haproxy 容器" 0 "" run remote/recreate-proxy.sh
grep -q '^docker compose up -d --force-recreate haproxy$' "$CALLS" && ok "执行了 compose up --force-recreate haproxy" || bad "没有重建 haproxy"

echo "== 初始化脚本从环境变量算出的目录和端口 =="
prep_vars() { ( eval "$(awk '/^\[ -n "\$PRODUCT" \]/{exit} NR>1{print}' "$PACK/remote/node-prepare.sh" | grep -v '^set -euo')"; echo "product=$PRODUCT dirs=[$DIRS] ports=[$PORTS] ka=$KEEPALIVED" ); }
base_env
expect "rabbit：数据目录、AMQP / 管理 / 指标 / 节点间端口" 0 "product=rabbitmq dirs=[$TMP/data/data:999] ports=[4369 5672 15672 15692 25672 35672-35682 ] ka=0" prep_vars
expect "入口、没有 VIP：不装 keepalived" 0 "dirs=[] ports=[5672 8405 15672 ] ka=0" with $(as 10.0.0.51 proxy) prep_vars
expect "入口、有 VIP：装 keepalived" 0 "ka=1" with $(as 10.0.0.51 proxy) VIP=10.0.0.100 prep_vars
expect "rabbit 节点有 VIP 也不装 keepalived" 0 "ka=0" with VIP=10.0.0.100 prep_vars

echo "== TLS 证书（用户自己提供的） =="
EMQX_PACK="$(cd "$(dirname "$0")/../.." && pwd)/src-tauri/packs/emqx"
cmp -s "$PACK/remote/certs.sh" "$EMQX_PACK/remote/certs.sh" && ok "检查证书的脚本和 EMQX 包里的一字不差（它的用例在 pack-emqx-scripts.sh 里）" || bad "remote/certs.sh 和 EMQX 包里的不一样（几个包要一起改）"
base_env
expect "选了证书没选私钥" 1 "选了 TLS 证书却没有选私钥" with TLS_CERT=a.crt 'run remote/check-inventory.sh'
expect "只选了私钥" 1 "却没有选 TLS 证书" with TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "要求客户端证书却没有 CA" 1 "就必须选 CA 证书" with TLS_CERT=a.crt TLS_KEY=a.key TLS_VERIFY_PEER=true 'run remote/check-inventory.sh'
expect "证书和私钥都选了：通过" 0 "校验通过" with TLS_CERT=a.crt TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "TLS 端口和别的端口重复" 1 "TLS 的端口 15672 和别的端口重复了" with TLS_CERT=a.crt TLS_KEY=a.key AMQPS_PORT=15672 'run remote/check-inventory.sh'
expect "没开 TLS 时不查 TLS 端口" 0 "校验通过" with AMQPS_PORT=15672 'run remote/check-inventory.sh'
MIXED_NODES="10.0.0.41 22 rabbit,proxy
10.0.0.42 22 rabbit,proxy
10.0.0.43 22 rabbit"
expect "入口和 rabbit 同机、开了 TLS：加密的两个端口也要错开" 1 "入口端口不能和节点端口相同（5671）" with "QIMEN_NODES=$MIXED_NODES" VIP=10.0.0.100 VIP_IFACE=eth0 PROXY_AMQP_PORT=5673 PROXY_MGMT_PORT=15673 TLS_CERT=a.crt TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "错开之后通过" 0 "校验通过" with "QIMEN_NODES=$MIXED_NODES" VIP=10.0.0.100 VIP_IFACE=eth0 PROXY_AMQP_PORT=5673 PROXY_MGMT_PORT=15673 PROXY_AMQPS_PORT=5674 TLS_CERT=a.crt TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "同机但没开 TLS：加密端口相同不算问题" 0 "校验通过" with "QIMEN_NODES=$MIXED_NODES" VIP=10.0.0.100 VIP_IFACE=eth0 PROXY_AMQP_PORT=5673 PROXY_MGMT_PORT=15673 'run remote/check-inventory.sh'
expect "没选证书：检查那一步什么都不做" 0 "不开 TLS 接入" run remote/certs.sh

expect "开了 TLS：rabbit 节点多放行 AMQPS 端口" 0 "ports=[4369 5671 5672 15672 15692 25672 35672-35682 ]" with TLS_CERT=a.crt prep_vars
expect "开了 TLS：入口多放行入口的 AMQPS 端口" 0 "ports=[5672 5674 8405 15672 ]" with $(as 10.0.0.51 proxy) TLS_CERT=a.crt PROXY_AMQPS_PORT=5674 prep_vars
expect "单机集群：rabbit 节点的 AMQPS 端口不对外" 0 "ports=[]" with TLS_CERT=a.crt QIMEN_LAYOUT=local prep_vars
expect "单机集群：只有入口的 AMQPS 端口对外" 0 "ports=[5671 5672 8405 15672 ]" with $(as 10.0.0.51 proxy) TLS_CERT=a.crt QIMEN_LAYOUT=local prep_vars
grep -q 'AMQPS_PORT:-5671' "$PACK/remote/check-node.sh" && ok "检查节点时把 TLS 端口算进去了" || bad "TLS 端口没有进节点检查"
awk '/^id = "localize"$/{f=1} f && /^args = /{print; exit}' "$PACK/pack.toml" | grep -q '"?TLS_CERT:proxy:${PROXY_AMQPS_PORT}"' && ok "单机集群：选了证书才把入口的 AMQPS 端口映射出来" || bad "单机集群没有按条件映射 TLS 端口"
for c in install reconfigure; do
  awk -v c="$c" '$0 == "id = \"" c "\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"cert-upload", "key-upload", "ca-upload", "certs", "render"' && ok "${c}：先传证书、检查，再生成配置" || bad "${c} 的步骤里证书没有排在生成配置之前"
done

base_env
mkdir -p "$TMP/base/rabbitmq/tls" "$TMP/base/.incoming/rabbitmq"; echo OLDKEY >"$TMP/base/rabbitmq/tls/node.key"
echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"; echo "A=1" >"$TMP/base/.incoming/.env"; echo conf >"$TMP/base/.incoming/rabbitmq/rabbitmq.conf"
expect "这次的配置不带证书（TLS 关了）" 0 "配置已同步" run remote/apply.sh
[ ! -e "$TMP/base/rabbitmq/tls" ] && ok "以前放进去的证书和私钥清掉了" || bad "TLS 关掉之后旧私钥还留在节点上"
mkdir -p "$TMP/base/.incoming/rabbitmq/tls"; echo NEWKEY >"$TMP/base/.incoming/rabbitmq/tls/node.key"
echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"; echo "A=1" >"$TMP/base/.incoming/.env"
expect "这次的配置带证书" 0 "配置已同步" run remote/apply.sh
[ "$(cat "$TMP/base/rabbitmq/tls/node.key")" = NEWKEY ] && [ "$(stat -f %Lp "$TMP/base/rabbitmq/tls/node.key" 2>/dev/null || stat -c %a "$TMP/base/rabbitmq/tls/node.key")" = 600 ] && ok "证书放进部署目录，别人读不了" || bad "证书没有放好或者权限不对"

echo "== 内存上限 =="
base_env
render_env() {
  export TZ_NAME=Asia/Shanghai MEM_SHARE=100 RABBITMQ_IMAGE=rabbitmq:4.1-management HAPROXY_IMAGE=haproxy:3.0 DELIVERY_LIMIT=20 DISK_FREE_LIMIT=5GB \
    MAX_MESSAGE_SIZE=16777216 PROXY_TIMEOUT_CLIENT=3h PROXY_TIMEOUT_SERVER=3h PROXY_SERVER_MAXCONN=20000 \
    QIMEN_ALLOW_NONROOT=1 QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=16384
  unset MEM_LIMIT_MB
}
render_env
INC="$TMP/base/.incoming"
wm() { sed -n 's/^vm_memory_high_watermark.absolute = //p' "$INC/rabbitmq/rabbitmq.conf"; }
expect "没有内存上限这个参数：照常生成" 0 "已生成配置" run remote/render.sh
cp -R "$INC" "$TMP/render-nolimit"
[ "$(wm)" = 9830MB ] && ! grep -q mem_limit "$INC/docker-compose.yml" && ok "不设上限：告警线按整台机器算（9830MB），容器没有 mem_limit" || bad "不设上限时的结果不对：$(wm)"
expect "内存上限填 0 = 不限制" 0 "已生成配置" with MEM_LIMIT_MB=0 'run remote/render.sh'
diff -r "$TMP/render-nolimit" "$INC" >/dev/null && ok "填 0 和没有这个参数生成的东西一模一样" || bad "填 0 之后生成的东西变了"
expect "上限 1024MB：说明告警线和硬上限" 0 "内存上限 1024MB：内存告警线按它算（60% = 614MB）" with MEM_LIMIT_MB=1024 'run remote/render.sh'
[ "$(wm)" = 614MB ] && ok "告警线按上限算（614MB），没有超过上限" || bad "告警线没有按上限算：$(wm)"
[ "$(grep -c 'mem_limit' "$INC/docker-compose.yml")" = 1 ] && awk '/^  rabbitmq:/{f=1} f && /mem_limit: 1024m/{ok=1} END{exit !ok}' "$INC/docker-compose.yml" && ok "RabbitMQ 容器有硬上限 1024m" || bad "compose 里没有 RabbitMQ 的 mem_limit"
grep -v 'mem_limit' "$INC/docker-compose.yml" | diff - "$TMP/render-nolimit/docker-compose.yml" >/dev/null && ok "compose 里只多了 mem_limit 这一行" || bad "compose 别的地方也变了"
expect "上限比本来可用的还大：告警线不变" 0 "内存告警线不变" with MEM_LIMIT_MB=32768 'run remote/render.sh'
[ "$(wm)" = 9830MB ] && grep -q 'mem_limit: 32768m' "$INC/docker-compose.yml" && ok "上限很大时调优不变，硬上限照写" || bad "上限很大时结果不对：$(wm)"
expect "可用内存百分比和上限取小的" 0 "" with MEM_LIMIT_MB=4096 MEM_SHARE=10 'run remote/render.sh'
[ "$(wm)" = 982MB ] && ok "百分比折算后比上限小：按折算后的算（982MB）" || bad "没有取小的：$(wm)"
expect "单机集群：先按节点数平分，再和上限取小" 0 "" with MEM_LIMIT_MB=1024 QIMEN_LAYOUT=local QIMEN_ASSUME_MEM_MB=2400 'run remote/render.sh'
[ "$(wm)" = 480MB ] && ok "平分后（800MB）比上限小：按平分后的算（480MB）" || bad "单机集群没有先平分：$(wm)"
expect "入口节点：HAProxy 固定 512m" 0 "" with $(as 10.0.0.51 proxy) MEM_LIMIT_MB=1024 'run remote/render.sh'
[ "$(grep -c 'mem_limit' "$INC/docker-compose.yml")" = 1 ] && awk '/^  haproxy:/{f=1} f && /mem_limit: 512m/{ok=1} END{exit !ok}' "$INC/docker-compose.yml" && ok "HAProxy 容器上限 512m" || bad "HAProxy 没有上限"
expect "入口节点、不设上限" 0 "" with $(as 10.0.0.51 proxy) 'run remote/render.sh'
! grep -q mem_limit "$INC/docker-compose.yml" && ok "不设上限时 HAProxy 也没有 mem_limit" || bad "不设上限时 HAProxy 多了 mem_limit"
expect "上限太小" 1 "至少要 256MB" with MEM_LIMIT_MB=100 'run remote/render.sh'
expect "上限不是数字" 1 "要填数字" with MEM_LIMIT_MB=1g 'run remote/render.sh'
if command -v ruby >/dev/null 2>&1; then
  with "QIMEN_NODES=10.0.0.41 22 rabbit,proxy" QIMEN_NODE_ROLES=rabbit,proxy PROXY_AMQP_PORT=5673 PROXY_MGMT_PORT=15673 MEM_LIMIT_MB=1024 'run remote/render.sh' >/dev/null 2>&1
  ruby -ryaml -e 'y = (YAML.load(File.read(ARGV[0]), aliases: true) rescue YAML.load(File.read(ARGV[0]))); exit(y["services"]["rabbitmq"]["mem_limit"] == "1024m" && y["services"]["haproxy"]["mem_limit"] == "512m" && y["services"]["rabbitmq"]["network_mode"] == "host" ? 0 : 1)' "$INC/docker-compose.yml" \
    && ok "带上限的 compose 是合法的 YAML，两个容器的上限都读得出来" || bad "带上限的 compose 不合法"
fi
grep -q '^key = "MEM_LIMIT_MB"$' "$PACK/pack.toml" && awk '/^key = "MEM_LIMIT_MB"$/{f=1} f && /^default = /{print; exit}' "$PACK/pack.toml" | grep -q '"1024"' && ok "清单里有内存上限，默认 1024" || bad "清单里没有内存上限"
base_env
expect "状态里带每个容器的内存" 0 "内存 rabbitmq：412.3MiB / 1GiB（40.26%）" run remote/status.sh
out=$(run remote/status.sh 2>&1); printf '%s' "$out" | grep -q 'kafka' && bad "状态里混进了别的服务的容器" || ok "只列这个包自己的容器"
expect "单机集群：只列这个节点的容器" 0 "内存 rabbitmq-2：" with QIMEN_SUFFIX=-2 'run remote/status.sh'
expect "查不出内存不影响状态命令" 0 "告警：" with FAKE_STATS_FAIL=1 'run remote/status.sh'

echo "== 修改账号密码 =="
NEWPW=New_Pass_998877
users_init() { printf 'admin\tAdmin_Pass_12345\tadministrator\napp\tApp_Pass_12345\tmanagement\nmonitor\tMonitor_Pass_12345\tmonitoring\n' >"$STATE/users"; rm -f "$STATE/perms" "$STATE/chpw"; : >"$CALLS"; }
pw_of() { awk -F'\t' -v u="$1" '$1 == u { print $2 }' "$STATE/users"; }
pw() { with ACCOUNT="${1:-app}" NEW_PASSWORD="${2:-$NEWPW}" "${@:3}" 'run remote/passwd.sh'; }
no_leak() { # <说明> <输出>：新旧密码都不在输出和任何命令行里
  if printf '%s' "$2" | grep -qF -e "$NEWPW" -e App_Pass_12345 -e Admin_Pass_12345 -e Monitor_Pass_12345 || grep -qF -e "$NEWPW" -e App_Pass_12345 -e Admin_Pass_12345 -e Monitor_Pass_12345 "$CALLS"; then bad "$1"; else ok "$1"; fi
}
base_env; users_init
out=$(pw app 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "业务账号 app 的密码已修改，并用新密码登录验证过" && ok "改业务账号的密码" || bad "改业务账号的密码失败（${rc}）：${out}"
[ "$(pw_of app)" = "$NEWPW" ] && [ "$(pw_of admin)" = Admin_Pass_12345 ] && ok "集群里业务账号换成了新密码，别的账号没动" || bad "集群里的密码不对"
grep -q 'authenticate_user app' "$CALLS" && [ "$(at 'change_password app')" -lt "$(at 'authenticate_user app')" ] && ok "改完真的用新密码登录了一次" || bad "没有用新密码验证"
no_leak "密码不在输出里，也不在任何命令行上" "$out"
users_init
expect "改管理员的密码" 0 "管理员 admin 的密码已修改" pw admin
[ "$(pw_of admin)" = "$NEWPW" ] && [ "$(pw_of app)" = App_Pass_12345 ] && ok "只动了管理员" || bad "管理员的密码不对"
users_init
expect "改监控账号的密码：说明入口要跟着换" 0 "逐台重建入口" pw monitor
[ "$(pw_of monitor)" = "$NEWPW" ] && ok "监控账号换成了新密码" || bad "监控账号的密码不对"
users_init
expect "Qimen 里保存的旧密码不对（有人在服务器上改过）：照样能改" 0 "已修改" pw app "$NEWPW" APP_PASSWORD=Wrong_Old_Password
[ "$(pw_of app)" = "$NEWPW" ] && ok "不依赖旧密码" || bad "旧密码不对时没改成"
users_init
expect "集群拒绝修改" 1 "修改业务账号 app 的密码失败：Error: operation change_password failed 。密码没有变" pw app "$NEWPW" FAKE_CHPW_FAIL=1
[ "$(pw_of app)" = App_Pass_12345 ] && ok "拒绝之后密码还是原来的" || bad "拒绝之后密码变了"
users_init
out=$(pw app "$NEWPW" FAKE_CHPW_BROKEN=1 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "已经改回原来的密码。没有改成" && [ "$(pw_of app)" = App_Pass_12345 ] && ok "改了却登录不上：改回原来的密码并报失败" || bad "验证失败时没有改回去（${rc}）：${out}"
no_leak "回滚时密码也不上命令行" "$out"
users_init
expect "改了登录不上、改回去也不行：如实说密码不确定" 1 "现在的密码不确定" pw app "$NEWPW" FAKE_CHPW_BROKEN=all
users_init
expect "容器没在运行" 1 "查不出集群里的账号" pw app "$NEWPW" FAKE_CONTAINER=0
expect "查账号失败" 1 "没有改" pw app "$NEWPW" FAKE_USERS_FAIL=1
[ "$(pw_of app)" = App_Pass_12345 ] && ! grep -q change_password "$CALLS" && ok "查不出账号时什么都没动" || bad "查不出账号时还是动了"
expect "新密码里有不能用的字符" 1 "有不能用的字符" pw app 'bad pass$1'
expect "新密码太短" 1 "至少 6 位" pw app abc
expect "不认识的账号" 1 "不认识的账号" pw cookie
expect "没给新密码" 1 "缺少新密码" with ACCOUNT=app 'run remote/passwd.sh'
! grep -q change_password "$CALLS" && ok "参数不对时没有碰集群" || bad "参数不对时碰了集群"

users_init
out=$(pw app "$NEWPW" APP_USER=orders 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "业务账号 orders 已新建并用新密码登录验证过" && printf '%s' "$out" | grep -q "手工删" && ok "业务账号改过名：新建并提醒手工删原来的" || bad "账号不存在时没有新建（${rc}）：${out}"
[ "$(pw_of orders)" = "$NEWPW" ] && [ "$(awk -F'\t' '$1 == "orders" { print $3 }' "$STATE/users")" = management ] && [ "$(pw_of app)" = App_Pass_12345 ] && ok "新账号的密码和角色对，原来的账号没动" || bad "新账号不对"
[ "$(cat "$STATE/perms")" = "$(printf 'orders\t/\t.*\t.*\t.*')" ] && ok "新账号对业务 vhost 有全部权限" || bad "新账号的权限不对：$(cat "$STATE/perms" 2>/dev/null)"
no_leak "新建账号时密码也不上命令行" "$out"
users_init
out=$(pw app "$NEWPW" APP_USER=orders APP_VHOST=biz 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "授 vhost biz 的权限失败" && [ -z "$(pw_of orders)" ] && ok "授权失败：新建的账号删掉，什么都没留下" || bad "授权失败时留下了半截账号（${rc}）：${out}"
users_init
expect "新建的账号登录不上：删掉并报失败" 1 "已删掉。什么都没有改" pw app "$NEWPW" APP_USER=orders FAKE_ADD_BROKEN=1
[ -z "$(pw_of orders)" ] && ok "登录不上的新账号没留下" || bad "登录不上的新账号还在"
users_init
expect "监控账号改过名：新建成只读的" 0 "监控账号 mon2 已新建" pw monitor "$NEWPW" MONITOR_USER=mon2
[ "$(cat "$STATE/perms")" = "$(printf 'mon2\t/\t^$\t^$\t.*')" ] && [ "$(awk -F'\t' '$1 == "mon2" { print $3 }' "$STATE/users")" = monitoring ] && ok "新的监控账号只读" || bad "新监控账号的权限不对"
users_init
expect "管理员改过名、业务 vhost 不是 /：两个 vhost 都授权" 0 "管理员 root2 已新建" pw admin "$NEWPW" ADMIN_USER=root2 APP_VHOST=biz "FAKE_VHOSTS=/ biz"
[ "$(wc -l <"$STATE/perms" | tr -d ' ')" = 2 ] && ok "管理员在两个 vhost 上都有权限" || bad "管理员的权限不全"

users_init
expect "状态页密码：不碰 RabbitMQ" 0 "逐台重建入口（2 台）" pw stats
! grep -q 'docker exec' "$CALLS" && ok "改状态页密码时没有碰集群里的账号" || bad "改状态页密码时碰了集群"
expect "没有入口节点时改状态页密码" 1 "没有入口节点" pw stats "$NEWPW" "QIMEN_NODES=10.0.0.41 22 rabbit"
expect "单机集群：用带序号的容器" 0 "已修改" pw app "$NEWPW" QIMEN_SUFFIX=-1
grep -q 'docker exec -i rabbitmq-1 rabbitmqctl' "$CALLS" && ok "容器名带了序号" || bad "单机集群时容器名不对"

# 入口那一步
base_env; echo "A=1" >"$TMP/base/.env"
expect "改业务账号：入口不用动" 0 "入口不用动" with $(as 10.0.0.51 proxy) ACCOUNT=app 'run remote/passwd-proxy.sh'
! grep -q 'compose' "$CALLS" && ok "没有重建 HAProxy" || bad "改业务账号时重建了 HAProxy"
expect "改监控账号：重建入口" 0 "入口已换上新密码" with $(as 10.0.0.51 proxy) ACCOUNT=monitor 'run remote/passwd-proxy.sh'
grep -q 'docker compose up -d --force-recreate haproxy' "$CALLS" && ok "重建了 HAProxy" || bad "改监控账号时没有重建 HAProxy"
: >"$CALLS"
expect "改状态页密码：重建入口" 0 "入口已换上新密码" with $(as 10.0.0.51 proxy) ACCOUNT=stats 'run remote/passwd-proxy.sh'
grep -q 'force-recreate haproxy' "$CALLS" && ok "状态页密码也重建 HAProxy" || bad "改状态页密码时没有重建 HAProxy"
rm -f "$TMP/base/.env"
expect "入口还没安装" 1 "还没有安装" with $(as 10.0.0.51 proxy) ACCOUNT=stats 'run remote/passwd-proxy.sh'

# 配置文件里的也换了：改完之后引擎带着新密码接着「生成配置」「同步配置」
base_env; render_env
run remote/render.sh >/dev/null 2>&1 && run remote/apply.sh >/dev/null 2>&1
DEF="$TMP/base/rabbitmq/definitions.json"
hash_of() { sed -n "s/.*\"name\": \"$1\", \"password_hash\": \"\([^\"]*\)\".*/\1/p" "$DEF"; }
h_app=$(hash_of app); h_admin=$(hash_of admin)
with APP_PASSWORD="$NEWPW" 'run remote/render.sh >/dev/null 2>&1 && run remote/apply.sh >/dev/null 2>&1'
[ -n "$h_app" ] && [ "$(hash_of app)" != "$h_app" ] && [ "$(hash_of admin)" = "$h_admin" ] && ok "definitions.json 里业务账号的哈希跟着换了，别的没变（重启不会导回旧密码）" || bad "definitions.json 没有跟着换"
! grep -qF "$NEWPW" "$DEF" && ok "definitions.json 里没有明文密码" || bad "definitions.json 里有明文密码"
with $(as 10.0.0.51 proxy) 'run remote/render.sh >/dev/null 2>&1 && run remote/apply.sh >/dev/null 2>&1'; c1=$(cat "$TMP/base/haproxy/haproxy.cfg")
with $(as 10.0.0.51 proxy) MONITOR_PASSWORD="$NEWPW" STATS_PASSWORD=Stats_New_1 'run remote/render.sh >/dev/null 2>&1 && run remote/apply.sh >/dev/null 2>&1'
grep -q 'stats auth admin:Stats_New_1' "$TMP/base/haproxy/haproxy.cfg" && [ "$c1" != "$(cat "$TMP/base/haproxy/haproxy.cfg")" ] && grep -q "Basic $(printf 'monitor:%s' "$NEWPW" | base64)" "$TMP/base/haproxy/haproxy.cfg" && ok "入口的 haproxy.cfg 里监控账号和状态页的密码跟着换了" || bad "haproxy.cfg 没有跟着换"

# 清单
cmd_line() { awk -v k="$1" '/^\[\[command\]\]/{f=0} $0 == "id = \"passwd\"" {f=1} f && index($0, k " = ") == 1 {print; exit}' "$PACK/pack.toml"; }
cmd_line steps | grep -q '"inventory", "passwd", .*"render", "localize", "apply", "passwd-proxy"\]' && ok "清单：先改集群里的，再生成并同步配置，最后换入口" || bad "passwd 命令的步骤顺序不对：$(cmd_line steps)"
cmd_line after | grep -q '"passwd"' && cmd_line danger | grep -q true && ok "清单：集群里改成了就保存新密码；是危险命令" || bad "passwd 命令没有 after / danger"
for kv in 'app = "APP_PASSWORD"' 'admin = "ADMIN_PASSWORD"' 'monitor = "MONITOR_PASSWORD"' 'stats = "STATS_PASSWORD"'; do
  grep -qx "$kv" "$PACK/pack.toml" && ok "清单：${kv%% *} 存到 ${kv##* }" || bad "清单里没有 ${kv}"
done
grep -q 'cookie\|COOKIE' <<EOF && bad "节点间 Cookie 不该能在这里改" || ok "节点间 Cookie 不在可改的账号里"
$(awk '/^\[\[command\]\]/{f=0} $0 == "id = \"passwd\"" {f=1} f && /^options = /' "$PACK/pack.toml")
EOF

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
