#!/usr/bin/env bash
# 修改账号密码。在第一台 rabbit 节点上以 root 执行：在运行中的集群里把一个账号的密码改成 NEW_PASSWORD，
# 再用新密码真的登录一次；登录不上就改回去。账号存在集群共享的库里，在一台上改，所有节点都生效。
#
#   ACCOUNT        app（业务账号）/ admin（管理员）/ monitor（监控账号）/ stats（HAProxy 状态页，不在 RabbitMQ 里）
#   NEW_PASSWORD   新密码（引擎保证有值、合规）
#
# 管理命令在本机的 rabbitmq 容器里跑，节点间用 Erlang cookie 认证——**不需要旧密码**，所以 Qimen 里保存的旧密码
# 和集群里的对不上（有人在服务器上手工改过）时也照样能改。新密码从标准输入交给 rabbitmqctl，不出现在任何命令行上。
# 这一步只改运行中的集群；各节点 definitions.json 里的密码哈希由这条命令后面的「生成配置」「同步配置」换掉
# （不换的话，节点下次重启时会按文件把密码导回旧的）。
set -euo pipefail
H=${QIMEN_NODE_HOST:-$(hostname)}
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
[ -n "${ACCOUNT:-}" ] || die "缺少参数 ACCOUNT（改哪个账号）"
[ -n "${NEW_PASSWORD:-}" ] || die "缺少新密码"
case "$NEW_PASSWORD" in *[!A-Za-z0-9_@+.:-]*) die "新密码里有不能用的字符（只能含字母、数字和 _ @ + . : -）。没有改" ;; esac
if [ "${#NEW_PASSWORD}" -lt 6 ]; then die "新密码至少 6 位。没有改"; fi
C="rabbitmq${QIMEN_SUFFIX:-}"
vhost=${APP_VHOST:-/}

case "$ACCOUNT" in
  app) user=${APP_USER:-}; old=${APP_PASSWORD:-}; what="业务账号"; tags=management ;;
  admin) user=${ADMIN_USER:-}; old=${ADMIN_PASSWORD:-}; what="管理员"; tags=administrator ;;
  monitor) user=${MONITOR_USER:-}; old=${MONITOR_PASSWORD:-}; what="监控账号"; tags=monitoring ;;
  stats)
    # 状态页的密码只写在入口节点的 haproxy.cfg 里：这里没有东西可改，后面的步骤重新生成配置并逐台重建入口
    n=0
    while read -r host _ roles _; do
      [ -n "${host:-}" ] || continue
      case ",$roles," in *,proxy,*) n=$((n + 1)) ;; esac
    done <<EOF
${QIMEN_NODES:-}
EOF
    if [ "$n" -eq 0 ]; then die "这套部署没有入口节点（HAProxy），没有状态页密码可改。没有改"; fi
    log "HAProxy 状态页的密码不在 RabbitMQ 里：接下来重新生成入口的配置，并逐台重建入口（${n} 台）"
    exit 0 ;;
  *) die "不认识的账号：${ACCOUNT}。没有改" ;;
esac
[ -n "$user" ] || die "参数里没有填${what}的账号名。没有改"
case "$user" in *[!A-Za-z0-9_.-]*) die "${what}的账号名不对：${user}。没有改" ;; esac

# 在本机的 rabbitmq 容器里执行 rabbitmqctl。密码类的输入都走标准输入
ctl() { docker exec -i "$C" rabbitmqctl -q "$@"; }
set_pw() { printf '%s\n' "$2" | ctl change_password "$1" 2>&1; }
add_user() { printf '%s\n' "$2" | ctl add_user "$1" 2>&1; }
auth_ok() { printf '%s\n' "$2" | ctl authenticate_user "$1" >/dev/null 2>&1; }
said() { printf '%s' "$1" | grep -v '^[[:space:]]*$' | tail -n 2 | tr '\n' ' ' | cut -c1-300; }

users=$(ctl list_users --no-table-headers </dev/null 2>&1) || die "查不出集群里的账号（容器 ${C} 没在运行？）：$(said "$users")。没有改"
exists=0
if printf '%s\n' "$users" | awk -F'\t' -v u="$user" '$1 == u { f = 1 } END { exit !f }'; then exists=1; fi

if [ "$exists" = 1 ]; then
  out=$(set_pw "$user" "$NEW_PASSWORD") || die "修改${what} ${user} 的密码失败：$(said "$out")。密码没有变"
  if ! auth_ok "$user" "$NEW_PASSWORD"; then
    # 改了却登录不上：改回 Qimen 里保存的那个，别留一个谁都不知道的状态
    if [ -n "$old" ] && out=$(set_pw "$user" "$old") && auth_ok "$user" "$old"; then
      die "${what} ${user} 的密码改了之后用新密码登录不上，已经改回原来的密码。没有改成"
    fi
    die "${what} ${user} 的密码改了之后用新密码登录不上，改回原来的也没有成功：这个账号现在的密码不确定。再点一次这条命令重设一遍"
  fi
  log "${what} ${user} 的密码已修改，并用新密码登录验证过（集群里所有节点都生效）"
else
  # 账号不存在：多半是在部署里改了账号名。不做重命名——新建这个账号、给一样的权限，原来的账号不动
  log "集群里没有账号 ${user}（在部署里改过账号名？）：新建它，权限和安装时一样；原来的账号不删"
  out=$(add_user "$user" "$NEW_PASSWORD") || die "新建${what} ${user} 失败：$(said "$out")。什么都没有改"
  undo() { ctl delete_user "$user" </dev/null >/dev/null 2>&1 || true; }
  out=$(ctl set_user_tags "$user" "$tags" </dev/null 2>&1) || { undo; die "给 ${user} 设角色（${tags}）失败：$(said "$out")。新建的账号已删掉，什么都没有改"; }
  case "$ACCOUNT" in
    app) out=$(ctl set_permissions -p "$vhost" "$user" '.*' '.*' '.*' </dev/null 2>&1) || { undo; die "给 ${user} 授 vhost ${vhost} 的权限失败（这个 vhost 还不存在？先「更新配置」「滚动重启」）：$(said "$out")。新建的账号已删掉，什么都没有改"; } ;;
    admin)
      out=$(ctl set_permissions -p / "$user" '.*' '.*' '.*' </dev/null 2>&1) || { undo; die "给 ${user} 授权失败：$(said "$out")。新建的账号已删掉，什么都没有改"; }
      if [ "$vhost" != / ]; then
        out=$(ctl set_permissions -p "$vhost" "$user" '.*' '.*' '.*' </dev/null 2>&1) || { undo; die "给 ${user} 授 vhost ${vhost} 的权限失败：$(said "$out")。新建的账号已删掉，什么都没有改"; }
      fi ;;
    monitor) out=$(ctl set_permissions -p / "$user" '^$' '^$' '.*' </dev/null 2>&1) || { undo; die "给 ${user} 授权失败：$(said "$out")。新建的账号已删掉，什么都没有改"; } ;;
  esac
  if ! auth_ok "$user" "$NEW_PASSWORD"; then undo; die "新建的账号 ${user} 用新密码登录不上，已删掉。什么都没有改"; fi
  log "${what} ${user} 已新建并用新密码登录验证过。原来的账号还在集群里，不用了请在这台服务器上手工删：docker exec ${C} rabbitmqctl delete_user <原来的账号名>"
fi
case "$ACCOUNT" in
  app) log "正在用旧密码的业务系统要改成新密码（新密码在 Qimen 的部署页面上点「复制」）" ;;
  monitor) log "入口（HAProxy）的健康检查也用这个账号：接下来马上重新生成配置并逐台重建入口。换好之前入口可能有十来秒把节点判成不可用" ;;
esac
log "接下来把各节点 definitions.json 里的密码也换掉（不用重启；不换的话节点下次重启会把密码导回旧的）"
