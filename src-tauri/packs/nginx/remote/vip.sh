#!/usr/bin/env bash
# 在目标节点上以 root 执行：本机 keepalived 的归属检查、配置安装与启停。由控制机通过 ssh stdin 调用，可重复执行。
#
# 一台机器只有一份 /etc/keepalived/keepalived.conf、一个 keepalived 服务，只能给一套集群的 VIP 用。
# 各套集群部署工具（clickhouse-cluster / emqx-cluster / mq-cluster / mysql-cluster）的共同约定：
# 配置文件第一行写 "# managed-by: <工具>/<集群>"，谁先装上归谁；不是自己的就停下，
# 不覆盖、不重启、不停止，否则对方的 VIP 会被悄悄顶掉。
# （clickhouse-cluster / emqx-cluster / mq-cluster 三个包里的这个文件内容相同，改动时三处一起改。）
#
# 用法（--vip 是本集群配置里的 VIP，配置里已经去掉 VIP 时传空）：
#   vip.sh check   --owner O --vip IP --iface IF             只检查这台机器能不能配本集群的 VIP，不做任何改动
#   vip.sh install --owner O --vip IP --iface IF --src DIR   先做同样的检查，再安装 DIR/keepalived.conf 和 DIR/check_haproxy.sh
#   vip.sh restart|reload --owner O --vip IP                 本机的 keepalived 配置不是本集群的就报错，不动它
#   vip.sh stop    --owner O --vip IP                        本机的 keepalived 配置不是本集群的就跳过，不动它
#   vip.sh release --owner O                                 本集群不再用 VIP：keepalived 还挂在本集群名下就停掉并让出，否则什么都不做
set -euo pipefail

CONF=/etc/keepalived/keepalived.conf
ACTION=${1:-}
[ $# -eq 0 ] || shift
OWNER="" VIP="" IFACE="" SRC=""
while [ $# -gt 0 ]; do
  case $1 in
    --owner) OWNER=${2:-} ;;
    --vip) VIP=${2:-} ;;
    --iface) IFACE=${2:-} ;;
    --src) SRC=${2:-} ;;
    *) echo "vip.sh: 未知参数 $1" >&2; exit 2 ;;
  esac
  shift 2 || break
done
[ -n "$OWNER" ] || { echo "vip.sh: 缺少 --owner" >&2; exit 2; }

say() { echo "$*" >&2; }

# 看一眼现有的 keepalived.conf 是谁的，结果放进 STATE（和 CUR_OWNER）：
#   none     没有这个文件
#   mine     归属标记是本集群；或者没有标记、但里面已经是本集群的 VIP（本工具的旧版本生成的文件没有标记）
#   other    归属标记是别的集群，名字在 CUR_OWNER 里
#   unknown  没有标记，里面也没有本集群的 VIP：手写的、别的软件生成的，或安装包自带的样例
STATE=none CUR_OWNER=""
inspect_conf() {
  STATE=none CUR_OWNER=""
  [ -f "$CONF" ] || return 0
  CUR_OWNER=$(awk 'sub(/^# managed-by: /, "") { print; exit }' "$CONF")
  if [ -n "$CUR_OWNER" ]; then
    if [ "$CUR_OWNER" = "$OWNER" ]; then STATE=mine; else STATE=other; fi
  elif [ -n "$VIP" ] && grep -qwF -- "$VIP" "$CONF"; then
    STATE=mine
  else
    STATE=unknown
  fi
}

# keepalived 安装包自带的样例配置（RHEL 系会装到 /etc/keepalived/keepalived.conf）里有作者的示例邮箱
is_stock_sample() { grep -q 'acassen@firewall\.loc' "$CONF"; }

# 这台机器能不能配本集群的 VIP。有几条不满足就说几条，返回 1
check() {
  local bad=0
  inspect_conf
  if [ "$STATE" = other ]; then
    say "本机的 keepalived 已被 $CUR_OWNER 使用，继续会覆盖它的 VIP 配置。请把 VIP 入口放到别的机器；如果 $CUR_OWNER 已经不用这台机器的 VIP 了，先在这台机器上执行 systemctl disable --now keepalived 并把 $CONF 改名，再重试"
    bad=1
  elif [ "$STATE" = unknown ] && systemctl is-active --quiet keepalived 2>/dev/null && ! is_stock_sample; then
    # 没有标记的文件分不清是谁的。keepalived 没在运行、或者只是安装包自带的样例时可以换掉（换之前会备份）；
    # 正在运行、里面又没有本集群的 VIP，多半是别人的 VIP 正在生效，不能顶掉
    say "本机的 keepalived 正在运行，用的是一份没有归属标记的配置（手写的，或别的工具生成的），里面没有本集群的 VIP ${VIP}，看起来正在给别的用途提供 VIP，继续会把它顶掉。请把 VIP 入口放到别的机器；确认那份配置可以不要了，先在这台机器上执行 systemctl stop keepalived 再重试（原文件会自动备份）"
    bad=1
  fi
  if ! ip link show "$IFACE" >/dev/null 2>&1; then
    say "网卡 $IFACE 不存在（本机网卡：$(echo $(ls /sys/class/net 2>/dev/null))），VIP 绑不上去，请修改配置里的 VIP_IFACE 后重新 render、push"
    bad=1
  fi
  return $bad
}

case $ACTION in
  check)
    [ -n "$VIP" ] && [ -n "$IFACE" ] || { say "vip.sh: check 需要 --vip 和 --iface"; exit 2; }
    check
    ;;
  install)
    [ -n "$VIP" ] && [ -n "$IFACE" ] && [ -n "$SRC" ] || { say "vip.sh: install 需要 --vip、--iface 和 --src"; exit 2; }
    [ -f "$SRC/keepalived.conf" ] && [ -f "$SRC/check_haproxy.sh" ] \
      || { say "找不到 $SRC/keepalived.conf 或 check_haproxy.sh，请重新 render、push"; exit 1; }
    [ -d "${CONF%/*}" ] || { say "本机没有 ${CONF%/*}（keepalived 还没有安装），请先执行 prepare"; exit 1; }
    check
    # 没有归属标记的旧文件：换掉之前先留一份，万一它另有用途还能找回来
    if [ -f "$CONF" ] && [ -z "$CUR_OWNER" ]; then
      bak="$CONF.bak.$(date +%Y%m%d%H%M%S)"
      cp -p "$CONF" "$bak"
      echo "本机原有的 keepalived.conf 没有归属标记（安装包自带的样例、手写的，或本工具旧版本生成的），已备份为 $bak"
    fi
    install -m 644 "$SRC/keepalived.conf" "$CONF"
    install -m 700 "$SRC/check_haproxy.sh" "${CONF%/*}/check_haproxy.sh"
    ;;
  restart | reload | stop)
    inspect_conf
    if [ "$STATE" != mine ]; then
      case $STATE in
        other) why="本机的 keepalived 属于 ${CUR_OWNER}，不是本集群的" ;;
        unknown) why="本机的 keepalived.conf 不是本集群装的（没有归属标记，里面也没有本集群的 VIP）" ;;
        *) why="本机还没有 keepalived.conf" ;;
      esac
      if [ "$ACTION" = stop ]; then
        [ "$STATE" = none ] || say "${why}，没有停它"
        exit 0
      fi
      say "${why}：本集群的 VIP 还没有配到这台机器上，没有动 keepalived。请先处理上面的原因，再重新 push"
      exit 1
    fi
    case $ACTION in
      restart) systemctl restart keepalived ;;
      reload) systemctl reload keepalived || systemctl restart keepalived ;;
      stop) systemctl stop keepalived ;;
    esac
    ;;
  release)
    # 本集群已经不用 VIP 了（配置里去掉了 VIP）：这台机器的 keepalived 还挂在本集群名下的话，停掉并让出来。
    # 否则旧 VIP 会一直留在机器上，别的集群也永远配不了 VIP。不是本集群的（或根本没有）就什么都不做
    VIP=""
    inspect_conf
    [ "$STATE" = mine ] || exit 0
    systemctl disable --now keepalived >/dev/null 2>&1 || systemctl stop keepalived || true
    bak="$CONF.released.$(date +%Y%m%d%H%M%S)"
    mv -f "$CONF" "$bak"
    echo "本集群已不使用 VIP：已停止本机的 keepalived，原配置改名为 ${bak}（这台机器现在可以给别的集群配 VIP）"
    ;;
  *)
    say "vip.sh: 未知动作 ${ACTION:-（空）}"
    exit 2
    ;;
esac
