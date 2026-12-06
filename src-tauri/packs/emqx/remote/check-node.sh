#!/usr/bin/env bash
# 在目标节点上以 root 执行：安装前的只读检查（内网 IP、系统、硬件、磁盘、Docker、端口、时钟、节点互通）。
# 不做任何改动。有一项不通过就以非 0 退出，整个安装一台都不会动。
set -uo pipefail
fail=0
bad() { echo "$*" >&2; fail=1; }
warn() { echo "[WARN] $*" >&2; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
h=${QIMEN_NODE_HOST:?}

[ -r /etc/os-release ] && . /etc/os-release
cpu=$(nproc); mem_mb=$(awk '/MemTotal/{print int($2/1024)}' /proc/meminfo)
d=${DATA_DIR:-/}; while [ ! -d "$d" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
free_gb=$(df -Pk "$d" | awk 'NR==2{print int($4/1024/1024)}')
docker_ver=$(docker --version 2>/dev/null | awk '{print $3}' | tr -d ,)
echo "系统：${PRETTY_NAME:-未知} / $(uname -r)；${cpu} 核 $((mem_mb / 1024)) GB；$d 可用 ${free_gb} GB；Docker ${docker_ver:-未安装（安装步骤会自动装）}"

# 单机集群：节点的地址在内部网络里（容器起来才有），端口也都在那个地址上；服务器上只占入口映射出来的那几个
LOCAL=0
if [ "${QIMEN_LAYOUT:-}" = local ]; then LOCAL=1; fi
# 节点名和监听地址都用这个 IP，它必须真的在本机网卡上
[ "$LOCAL" = 1 ] || ip -o -4 addr show | grep -q " $h/" || bad "本机网卡上没有 ${h}：节点地址必须是这台机器自己的内网 IP（经公网连接的，在部署的「集群内地址」里填内网 IP）"

# 端口：本集群自己的容器在跑时（改配置重启的场景）不算占用
lb_count=$(printf '%s\n' "${QIMEN_NODES:-}" | awk '$3 ~ /(^|,)lb(,|$)/ { n++ } END { print n + 0 }')
proto_ports="${MQTT_PORT:-1883}"
is_yes "${ENABLE_WS:-true}" && proto_ports="$proto_ports ${WS_PORT:-8083}"
# 选了证书：多出 TLS 的两个端口
if [ -n "${TLS_CERT:-}" ]; then
  proto_ports="$proto_ports ${MQTTS_PORT:-8883}"
  is_yes "${ENABLE_WS:-true}" && proto_ports="$proto_ports ${WSS_PORT:-8084}"
fi
ports=""
if my_role emqx; then
  is_yes "${DIRECT_LISTENER:-true}" && ports="$ports $proto_ports"
  ports="$ports ${DASHBOARD_PORT:-18083} ${DIST_PORT:-4370} ${RPC_PORT:-5369}"
fi
if [ "$LOCAL" = 1 ]; then ports=""; fi
my_role lb && ports="$ports $proto_ports ${DASHBOARD_PORT:-18083} ${LB_STATS_PORT:-8405}"
ours=$(docker ps -q --filter name='^emqx' 2>/dev/null | wc -l | tr -d ' ')
used=""
for p in $(echo $ports | tr ' ' '\n' | sort -nu); do
  if ss -ltnH 2>/dev/null | awk '{print $4}' | grep -qE ":${p}$"; then used="$used $p"; fi
done
if [ -n "${used// /}" ]; then
  if [ "${ours:-0}" -eq 0 ]; then bad "端口已被别的程序占用：${used}"; else echo "端口已被本集群的容器占用（重启场景，正常）：${used}"; fi
fi

# 节点互通（22 端口或 ping 任一能通即可；只提醒，不拦截——有的环境两样都不开）
unreach=""
for peer in $(printf '%s\n' "${QIMEN_NODES:-}" | awk 'NF { print $1 }'); do
  [ "$LOCAL" = 1 ] && continue
  [ "$peer" = "$h" ] && continue
  timeout 2 bash -c "exec 3<>/dev/tcp/$peer/22" 2>/dev/null || ping -c1 -W1 "$peer" >/dev/null 2>&1 || unreach="$unreach $peer"
done
[ -z "${unreach// /}" ] || warn "访问不到节点：${unreach}（检查安全组 / 防火墙，集群需要互通 ${DIST_PORT:-4370} ${RPC_PORT:-5369} 等端口）"

if [ -n "${QIMEN_NOW:-}" ]; then
  skew=$(($(date +%s) - QIMEN_NOW)); skew=${skew#-}
  [ "$skew" -le 2 ] || warn "与 Qimen 控制机时钟相差 ${skew}s，请配置时间同步（NTP / chrony）"
fi
if my_role emqx; then
  [ "$mem_mb" -ge 3800 ] || warn "内存不足 4GB，生产环境建议 ≥8GB"
  [ "${free_gb:-0}" -ge 20 ] || warn "数据盘可用空间不足 20GB"
fi

[ $fail -eq 0 ] || { echo "这台节点的检查没有通过" >&2; exit 1; }
echo "检查通过"
