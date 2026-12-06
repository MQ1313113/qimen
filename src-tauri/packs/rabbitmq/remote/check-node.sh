#!/usr/bin/env bash
# 在目标节点上以 root 执行：安装前的只读检查（系统、硬件、磁盘、Docker、端口、时钟、地址是不是本机的）。
# 不做任何改动。有一项不通过就以非 0 退出，整个安装一台都不会动。
set -uo pipefail
fail=0
bad() { echo "$*" >&2; fail=1; }
warn() { echo "[WARN] $*" >&2; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
h=${QIMEN_NODE_HOST:?}
[ -r /etc/os-release ] && . /etc/os-release
cpu=$(nproc); mem_mb=$(awk '/MemTotal/{print int($2/1024)}' /proc/meminfo)
d=${DATA_DIR:-/}; while [ ! -d "$d" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
free_gb=$(df -Pk "$d" | awk 'NR==2{print int($4/1024/1024)}')
docker_ver=$(docker --version 2>/dev/null | awk '{print $3}' | tr -d ,)
echo "系统：${PRETTY_NAME:-未知}；${cpu} 核 $((mem_mb / 1024)) GB；$d 可用 ${free_gb} GB；Docker ${docker_ver:-未安装（安装步骤会自动装）}"

ports=""
if my_role rabbit; then ports="$ports ${AMQP_PORT:-5672} ${MGMT_PORT:-15672} ${PROM_PORT:-15692} 4369 $((${AMQP_PORT:-5672} + 20000))"; fi
# 单机集群：节点的端口都在各自的内部地址上，服务器上只占入口映射出来的那几个
LOCAL=0
if [ "${QIMEN_LAYOUT:-}" = local ]; then LOCAL=1; ports=""; fi
if my_role proxy; then ports="$ports ${PROXY_AMQP_PORT:-5672} ${PROXY_MGMT_PORT:-15672} ${PROXY_STATS_PORT:-8405}"; fi
# 选了 TLS 证书：多出加密的端口
if [ -n "${TLS_CERT:-}" ]; then
  if my_role rabbit && [ "${QIMEN_LAYOUT:-}" != local ]; then ports="$ports ${AMQPS_PORT:-5671}"; fi
  if my_role proxy; then ports="$ports ${PROXY_AMQPS_PORT:-5671}"; fi
fi
ours=$(docker ps -q --filter name='^rabbitmq' 2>/dev/null | wc -l | tr -d ' ')
used=""
for p in $(echo $ports | tr ' ' '\n' | sort -nu); do
  if ss -ltn 2>/dev/null | awk 'NR>1{print $4}' | grep -qE ":${p}$"; then used="$used $p"; fi
done
if [ -n "${used// /}" ]; then
  if [ "${ours:-0}" -eq 0 ]; then bad "端口已被其他程序占用：${used}"; else echo "端口已被本集群的容器占用（重启场景，正常）：${used}"; fi
fi
if [ "$LOCAL" = 0 ] && echo "$h" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$' && ! ip -o addr show 2>/dev/null | grep -qw "$h"; then
  warn "${h} 不是这台机器网卡上的地址（NAT / 云弹性 IP？）。节点名和 keepalived 都依赖这个地址，请在部署的「集群内地址」里填内网 IP"
fi
if [ -n "${QIMEN_NOW:-}" ]; then
  skew=$(($(date +%s) - QIMEN_NOW)); skew=${skew#-}
  [ "$skew" -le 2 ] || warn "与 Qimen 控制机时钟相差 ${skew}s，请配置时间同步（初始化步骤会安装 chrony）"
fi
if my_role rabbit; then
  [ "$mem_mb" -ge 3800 ] || warn "内存 $((mem_mb / 1024))GB，低于建议值 4GB"
  [ "${free_gb:-0}" -ge 50 ] || warn "数据目录可用空间不足 50GB"
fi
[ $fail -eq 0 ] || { echo "这台节点的检查没有通过" >&2; exit 1; }
echo "检查通过"
