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
if my_role minio; then ports="$ports ${API_PORT:-9002} ${CONSOLE_PORT:-9001}"; fi
# 单机集群：节点的端口都在各自的内部地址上，服务器上只占入口映射出来的那几个
LOCAL=0
if [ "${QIMEN_LAYOUT:-}" = local ]; then LOCAL=1; ports=""; fi
if my_role proxy; then ports="$ports ${PROXY_API_PORT:-9002} ${PROXY_CONSOLE_PORT:-9001} ${PROXY_STATS_PORT:-8407}"; fi
ours=$(docker ps -q --filter name='^minio' 2>/dev/null | wc -l | tr -d ' ')
listening=$(ss -ltn 2>/dev/null | awk 'NR>1{print $4}')
used=""
for p in $(echo $ports | tr ' ' '\n' | sort -nu); do
  if printf '%s\n' "$listening" | grep -qE ":${p}$"; then used="$used $p"; fi
done
if [ -n "${used// /}" ]; then
  if [ "${ours:-0}" -eq 0 ]; then bad "端口已被其他程序占用：${used}"; else echo "端口已被这套部署的容器占用（重复安装，正常）：${used}"; fi
fi
if [ "$LOCAL" = 0 ] && echo "$h" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; then
  addrs=$(ip -o addr show 2>/dev/null) || addrs=""
  if ! printf '%s\n' "$addrs" | grep -qw "$h"; then
    warn "${h} 不是这台机器网卡上的地址（NAT / 云弹性 IP？）。MinIO 各节点靠这个地址认出哪块盘是自己的，请在部署的「集群内地址」里填内网 IP"
  fi
fi
if [ -n "${QIMEN_NOW:-}" ]; then
  skew=$(($(date +%s) - QIMEN_NOW)); skew=${skew#-}
  # MinIO 的请求签名带时间，节点之间、客户端和服务器之间时钟差太多会被拒绝
  [ "$skew" -le 2 ] || warn "与 Qimen 控制机时钟相差 ${skew}s，请配置时间同步（初始化步骤会安装 chrony）。相差超过 15 分钟 MinIO 会拒绝请求"
fi
if my_role minio; then
  [ "$mem_mb" -ge 3800 ] || warn "内存 $((mem_mb / 1024))GB，低于建议值 4GB"
  [ "${free_gb:-0}" -ge 20 ] || warn "数据目录可用空间不足 20GB"
  n=${DRIVES_PER_NODE:-1}
  if [ "$n" -gt 1 ] 2>/dev/null; then
    # 几块「盘」其实在同一个文件系统上：坏一块就是全坏，纠删码起不到作用
    devs=""; i=1
    while [ "$i" -le "$n" ]; do
      x="${DATA_DIR:-/}/data$i"; while [ ! -d "$x" ] && [ "$x" != / ]; do x=$(dirname "$x"); done
      devs="$devs $(df -P "$x" 2>/dev/null | awk 'NR==2{print $1}')"
      i=$((i + 1))
    done
    uniq=$(echo $devs | tr ' ' '\n' | sort -u | wc -l | tr -d ' ')
    if [ "$uniq" -lt "$n" ]; then
      warn "${DATA_DIR}/data1～data${n} 里有几个在同一块硬盘上：那块盘坏了它们一起坏。生产环境请先把每块硬盘各挂到一个 dataN 目录（「服务器准备」里有「挂载数据盘」）"
    fi
  fi
fi
[ $fail -eq 0 ] || { echo "这台节点的检查没有通过" >&2; exit 1; }
echo "检查通过"
