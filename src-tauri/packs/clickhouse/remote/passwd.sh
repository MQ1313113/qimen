#!/usr/bin/env bash
# 在每台 ch 节点上以 root 执行：「修改账号密码」这条命令的头尾两步。
#   passwd.sh check    改之前（只读）：容器在、管理员能登录；要改的账号现在的密码对不对。这一步不改任何东西
#   passwd.sh verify   改之后：用新密码真的登录一次（等 ClickHouse 自动重新加载账号配置）
# 中间是现成的「生成配置」→「同步配置」：ClickHouse 的三个账号（default 管理员 / 业务账号 / 只读账号）都定义在
# users.d/users.xml 里（存的是密码的 SHA-256），改密码 = 换这个文件；ClickHouse 每隔几秒检查配置文件的变化、自动重新加载，不用重启。
# 容器里 clickhouse-client 的默认凭据（client.xml，default 账号）由「同步配置」原地改写。
#
# 环境变量：ACCOUNT（app / ro / default）、NEW_PASSWORD（引擎保证有值），以及清单里的参数。
# 密码不上任何命令行：登录验证时把一份临时的客户端配置经标准输入写进容器的 /tmp（600），用完就删。
set -uo pipefail
H=$(hostname 2>/dev/null || echo node)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }

stage=${1:-}
case "$stage" in check | verify) ;; *) die "用法：passwd.sh check|verify" ;; esac
case ",${QIMEN_NODE_ROLES:-}," in *,ch,*) ;; *) exit 0 ;; esac
C="ch-server${QIMEN_SUFFIX:-}"
PORT=${CH_TCP_PORT:-9000}
NEW=${NEW_PASSWORD:-}
case "${ACCOUNT:-}" in
  app) U=${APP_USER:-}; OLD=${APP_PASSWORD:-}; WHO="业务账号" ;;
  ro) U=${RO_USER:-}; OLD=${RO_PASSWORD:-}; WHO="只读账号" ;;
  default) U=default; OLD=${DEFAULT_PASSWORD:-}; WHO="管理员账号" ;;
  *) die "不认识的账号：${ACCOUNT:-（空）}（只能是 app / ro / default）。没有改任何东西" ;;
esac
case "$U" in '' | [0-9]* | *[!A-Za-z0-9_]*) die "${WHO}的名字不对：「${U}」。没有改任何东西" ;; esac
[ -n "$NEW" ] || die "没有收到新密码。没有改任何东西"
[ -n "${BASE_DIR:-}" ] || die "缺少 BASE_DIR"
USERS_XML="${BASE_DIR%/}/clickhouse/users.d/users.xml"

# 容器在不在：看退出码，不看输出（新版 Docker 查不到容器时会往标准输出打一个空行）
container_exists() { docker inspect "$C" >/dev/null 2>&1; }

# login <账号> <密码>：在容器里用这组账号密码连本节点执行一条查询。
# 返回 0 = 登录成功；1 = 服务明确说账号或密码不对；2 = 别的原因（连不上、容器里写不了临时文件…）。说明放在 LOGIN_SAID 里
LOGIN_SAID=""
login() {
  local u=$1 pw=$2 f="/tmp/.qimen-passwd-$$.xml" out rc
  LOGIN_SAID=""
  if ! printf '<config>\n    <user>%s</user>\n    <password>%s</password>\n    <port>%s</port>\n</config>\n' "$u" "$pw" "$PORT" \
    | docker exec -i "$C" sh -c "umask 077; cat >$f" 2>/dev/null; then
    LOGIN_SAID="在容器 ${C} 里写不了临时文件"
    return 2
  fi
  out=$(docker exec -i "$C" clickhouse-client --config-file "$f" --query "SELECT currentUser()" </dev/null 2>&1); rc=$?
  docker exec "$C" rm -f "$f" >/dev/null 2>&1 || true
  if [ "$rc" = 0 ]; then
    out=$(printf '%s' "$out" | tr -d '[:space:]')
    if [ "$out" = "$u" ]; then return 0; fi
    LOGIN_SAID="登录上了，但服务说现在的身份是「${out}」，不是 ${u}"
    return 2
  fi
  LOGIN_SAID=$(printf '%s' "$out" | grep -v '^[[:space:]]*$' | tail -n 2 | cut -c1-300 | tr '\n' ' ') || LOGIN_SAID=""
  case "$out" in
    *AUTHENTICATION_FAILED* | *"Authentication failed"* | *"password is incorrect"* | *"Code: 516"* | *"Code: 192"* | *UNKNOWN_USER*) return 1 ;;
  esac
  return 2
}
# 容器里自带的客户端（凭据在 client.xml，default 账号）还能不能用
admin_client_ok() { docker exec -i "$C" clickhouse-client --query "SELECT 1" </dev/null >/dev/null 2>&1; }
# 配置文件的 <users> 一节里有没有这个账号（<profiles> 里也有叫 default / app / reader 的节，不能算）
account_in_config() { [ -f "$USERS_XML" ] && awk -v u="<$U>" '/<users>/{on=1} on && index($0, u){f=1} END{exit f ? 0 : 1}' "$USERS_XML"; }

if [ "$stage" = check ]; then
  case "$NEW" in
    *[[:space:]\<\>\&\"\']*) die "新密码不能包含空白或 < > & \" ' 这几个字符（它要写进 XML 配置）。没有改任何东西" ;;
  esac
  [ "${#NEW}" -ge 6 ] || die "新密码至少 6 位。没有改任何东西"
  container_exists || die "容器 ${C} 不存在（还没有安装，或者已经停止）。没有改任何东西"
  [ -f "$USERS_XML" ] || die "找不到 ${USERS_XML}（还没有安装？）。没有改任何东西"
  admin_client_ok || die "这台的 ClickHouse 现在连不上，或者容器里的管理员凭据登录不了（先点「状态」看看）。没有改任何东西"
  if account_in_config; then
    login "$U" "$OLD"
    case $? in
      0) log "${WHO} ${U}：现在的密码和 Qimen 里保存的一致" ;;
      1) log "注意：${WHO} ${U} 现在在服务里的密码和 Qimen 里保存的不一样（有人手工改过配置？）。这次会按新密码覆盖" ;;
      *) die "核对不了${WHO} ${U} 现在的密码：${LOGIN_SAID}。没有改任何东西" ;;
    esac
  else
    log "这台的配置里还没有账号 ${U}（改过账号名？）：这次会按新名字建出来。ClickHouse 的账号都由配置文件定义，原来那个名字的账号会随之消失"
  fi
  log "检查通过，接下来换配置文件（不重启）"
  exit 0
fi

# ---- verify ----
container_exists || die "容器 ${C} 不存在。配置文件已经换成新密码、Qimen 里保存的也是新密码，但没法验证"
WAIT=${QIMEN_WAIT_SECS:-60}
STEP=${QIMEN_WAIT_STEP:-2}
i=0
while :; do
  login "$U" "$NEW"; rc=$?
  if [ "$rc" = 0 ]; then break; fi
  if [ "$i" -ge "$WAIT" ]; then
    if [ "$rc" = 1 ]; then
      die "配置文件已经换成新密码、Qimen 里保存的也是新密码，但等了 ${WAIT} 秒 ClickHouse 还不认新密码（它本该几秒内自动重新加载 users.d）：${LOGIN_SAID}。现在服务里这个账号多半还是旧密码；看 ${DATA_DIR:-数据目录}/logs/clickhouse-server.err.log 里有没有配置加载的报错，或者点「滚动重启」让它重新读配置"
    fi
    die "配置文件已经换成新密码、Qimen 里保存的也是新密码，但用新密码登录验证不了：${LOGIN_SAID}。先点「状态」看这台 ClickHouse 是不是正常"
  fi
  sleep "$STEP"; i=$((i + STEP))
done
if [ "$U" = default ]; then
  # 容器里的客户端（状态、冒烟测试、滚动重启前的检查都靠它）也要跟上
  admin_client_ok || die "管理员的新密码已经生效，但容器里自带的客户端凭据（client.xml）还是旧的：点一次「更新配置」把它同步过去，否则「状态」「冒烟测试」会登录不了"
fi
log "${WHO} ${U} 的密码已经改成新的，并用新密码登录验证过（ClickHouse 自动重新加载了账号配置，没有重启）"
exit 0
