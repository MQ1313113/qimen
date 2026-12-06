#!/usr/bin/env bash
# 在目标节点上以 root 执行：安装前的只读检查（系统、硬件、磁盘、Docker、端口、时钟）。
# 只读，不做任何改动。有任何一项不通过就以非 0 退出，整个安装一台都不会动。
set -uo pipefail

fail=0
bad() { echo "$*" >&2; fail=1; }
warn() { echo "[WARN] $*" >&2; }

[ -r /etc/os-release ] && . /etc/os-release && echo "系统：${PRETTY_NAME:-未知}"
cpu=$(nproc)
mem_mb=$(awk '/MemTotal/{print int($2/1024)}' /proc/meminfo)
echo "CPU：${cpu} 核；内存：$((mem_mb / 1024)) GB"

# 磁盘：从数据目录往上找第一个存在的目录
d=${DATA_DIR:-/}
while [ ! -d "$d" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
free_gb=$(df -Pk "$d" | awk 'NR==2{print int($4/1024/1024)}')
echo "磁盘：$d 可用 ${free_gb} GB"

docker_ver=$(docker --version 2>/dev/null | awk '{print $3}' | tr -d ,)
if [ -n "$docker_ver" ]; then echo "Docker：$docker_ver"; else echo "Docker：未安装（安装步骤会自动装）"; fi

# 端口：本集群自己的容器在跑时（改配置重启的场景）不算占用
ours=$(docker ps -q --filter name='^ch-' 2>/dev/null | wc -l | tr -d ' ')
ports=""
case ",${QIMEN_NODE_ROLES:-}," in
  *,ch,*) ports="$ports ${CH_HTTP_PORT:-8123} ${CH_TCP_PORT:-9000} ${CH_INTERSERVER_PORT:-9009} ${CH_METRICS_PORT:-9363}" ;;
esac
case ",${QIMEN_NODE_ROLES:-}," in
  *,keeper,*) ports="$ports ${KEEPER_PORT:-9181} ${KEEPER_RAFT_PORT:-9234} ${KEEPER_METRICS_PORT:-9364}" ;;
esac
case ",${QIMEN_NODE_ROLES:-}," in
  *,proxy,*) ports="$ports ${PROXY_HTTP_PORT:-8123} ${PROXY_TCP_PORT:-9000} ${PROXY_STATS_PORT:-8405}" ;;
esac
# 选了 TLS 证书：多出加密的端口
if [ -n "${TLS_CERT:-}" ]; then
  case ",${QIMEN_NODE_ROLES:-}," in *,ch,*) ports="$ports ${CH_HTTPS_PORT:-8443} ${CH_TCP_SECURE_PORT:-9440}" ;; esac
  case ",${QIMEN_NODE_ROLES:-}," in *,proxy,*) ports="$ports ${PROXY_HTTPS_PORT:-8443} ${PROXY_TCP_SECURE_PORT:-9440}" ;; esac
fi
# 单机集群：节点的端口都在各自的内部地址上，服务器上只占入口（proxy）映射出来的那几个
if [ "${QIMEN_LAYOUT:-}" = local ]; then
  ports=""
  case ",${QIMEN_NODE_ROLES:-}," in
    *,proxy,*)
      ports="${PROXY_HTTP_PORT:-8123} ${PROXY_TCP_PORT:-9000} ${PROXY_STATS_PORT:-8405}"
      if [ -n "${TLS_CERT:-}" ]; then ports="$ports ${PROXY_HTTPS_PORT:-8443} ${PROXY_TCP_SECURE_PORT:-9440}"; fi
      ;;
  esac
fi
used=""
for p in $(echo $ports | tr ' ' '\n' | sort -nu); do
  if ss -ltn 2>/dev/null | awk 'NR>1{print $4}' | grep -qE ":${p}$"; then used="$used $p"; fi
done
if [ -n "${used// /}" ]; then
  if [ "${ours:-0}" -eq 0 ]; then bad "端口已被别的程序占用：${used}（请改端口或先停掉占用者）"; else echo "端口已被本集群的容器占用（重启场景，正常）：${used}"; fi
fi

# 时钟：副本复制与 Keeper 对时钟敏感
if [ -n "${QIMEN_NOW:-}" ]; then
  now=$(date +%s)
  skew=$((now - QIMEN_NOW)); skew=${skew#-}
  [ "$skew" -le 2 ] || warn "与 Qimen 控制机时钟相差 ${skew}s，请配置时间同步（NTP / chrony）"
fi

case ",${QIMEN_NODE_ROLES:-}," in *,ch,*)
  [ "$mem_mb" -ge 7000 ] || warn "内存不足 8GB，生产环境建议 ≥32GB"
  [ "${free_gb:-0}" -ge 50 ] || warn "数据盘可用空间不足 50GB"
;; esac

[ $fail -eq 0 ] || { echo "这台节点的检查没有通过" >&2; exit 1; }
echo "检查通过"
