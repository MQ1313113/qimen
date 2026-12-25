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

# ---- 这台机器可能不是新机器（可能正在被别的业务用着）：分清「这套部署自己的」和「别人放的东西」----
# 这套部署之前装过（重复安装 / 升级 / 改配置）的放行；别的程序、别的部署放的东西拦住，一台都不动。
BASE_DIR=${BASE_DIR:-}; BASE_DIR=${BASE_DIR%/}
sfx=${QIMEN_SUFFIX:-}
docker_ok=0
if command -v docker >/dev/null 2>&1 && docker ps >/dev/null 2>&1; then docker_ok=1; fi
# 这套部署在这台机器上的容器名（单机集群时带节点序号后缀）
ours_names=" "
if my_role emqx; then ours_names="${ours_names}emqx${sfx} "; fi
if my_role lb; then ours_names="${ours_names}emqx-haproxy${sfx} "; fi
if [ "${QIMEN_LAYOUT:-}" = local ]; then ours_names="${ours_names}${QIMEN_PACK_ID:-emqx}-net${sfx} "; fi
# 正在运行的、属于这套部署的容器 ID（和 /proc/<pid>/cgroup 里的对得上）
ours_ids=" "; ours_running=0
# 一个容器是不是这套部署的：它的 compose 项目目录就是 BASE_DIR（compose.sh 在 BASE_DIR 里 docker compose）
is_ours() {
  local d
  [ -n "$BASE_DIR" ] || return 1
  d=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$1" 2>/dev/null) || return 1
  d=$(printf '%s' "$d" | tr -d '[:space:]')
  [ -n "$d" ] && [ "${d%/}" = "$BASE_DIR" ]
}
if [ "$docker_ok" = 1 ]; then
  for n in $ours_names; do
    if docker inspect "$n" >/dev/null 2>&1; then
      if is_ours "$n"; then
        echo "容器 ${n} 是这套部署之前起的：接着用"
        id=$(docker inspect -f '{{.Id}}' "$n" 2>/dev/null | tr -d '[:space:]') || id=""
        [ -n "$id" ] && ours_ids="${ours_ids}${id} "
        case "$(docker inspect -f '{{.State.Running}}' "$n" 2>/dev/null | tr -d '[:space:]')" in true) ours_running=$((ours_running + 1)) ;; esac
      else
        st=$(docker inspect -f '{{.State.Status}}' "$n" 2>/dev/null | tr -d '[:space:]') || st=""
        bad "这台机器上已经有一个叫 ${n} 的容器（${st:-状态未知}），不是这套部署创建的：会挡住安装。请先把它删掉（docker rm -f ${n}），或者换一台机器"
      fi
    fi
  done
  # 这台机器上别的容器：只提醒（端口被它们占着的话，下面会拦住）
  not_ours() { while read -r n; do case "$ours_names" in *" $n "*) ;; *) echo "$n" ;; esac; done; }
  others=$(docker ps --format '{{.Names}}' 2>/dev/null | not_ours | head -n 8 | tr '\n' ' ') || others=""
  [ -z "${others// /}" ] || echo "这台机器上还有别的容器在运行：${others% }（不影响安装，只是提醒）"
fi
# 目录里除了 lost+found（新盘挂上去自带的）之外还有没有东西
has_other() { [ -n "$(ls -A "$1" 2>/dev/null | grep -vx 'lost+found' | head -n 1)" ]; }
first_entries() { ls -A "$1" 2>/dev/null | grep -vx 'lost+found' | head -n 3 | tr '\n' ' ' | sed 's/ $//'; }
# check_dir <目录> <说法> <这套部署会留下的东西…>：空的 / 只有我们自己的 → 放行；有别的东西 → 拦住
check_dir() {
  local dir=$1 what=$2 e; shift 2
  [ -d "$dir" ] || return 0
  for e in "$@"; do
    if [ -e "$dir/$e" ]; then echo "${what} ${dir} 里有这套部署之前放的东西（${e}）：会接着用"; return 0; fi
  done
  if has_other "$dir"; then
    bad "${what} ${dir} 里已经有别的东西（$(first_entries "$dir")），不是这套部署放的。请换一个目录，或者先把里面的东西移走"
  fi
}
check_dir "$BASE_DIR" "部署目录" docker-compose.yml .env .incoming .certs .images
if my_role emqx; then check_dir "${DATA_DIR:-}" "数据目录" data log; fi

# 端口上是谁在听：空 = 没人听；ours = 这套部署的容器；看不清 = 有人听但看不到是哪个进程；别的 = 占用者
listen_owner() { # $1 = 端口
  local out pids pid cid pn cname name="" all_ours=1
  out=$(ss -ltnp "sport = :$1" 2>/dev/null | awk -v p=":$1" '$1 ~ /^LISTEN/ && $4 ~ p"$" { print }') || out=""
  [ -n "$out" ] || out=$(ss -ltnp 2>/dev/null | awk -v p=":$1" '$1 ~ /^LISTEN/ && $4 ~ p"$" { print }') || out=""
  [ -n "$out" ] || return 0
  pids=$(printf '%s\n' "$out" | grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -u) || pids=""
  if [ -z "$pids" ]; then echo "看不清"; return 0; fi
  for pid in $pids; do
    pn=$(printf '%s\n' "$out" | grep -o "(\"[^\"]*\",pid=${pid}," | head -n 1 | sed 's/^("//; s/",pid=.*//') || pn=""
    cid=$(grep -oE '[0-9a-f]{64}' "/proc/${pid}/cgroup" 2>/dev/null | head -n 1) || cid=""
    if [ -z "$cid" ] && [ "$pn" = docker-proxy ] && [ "$docker_ok" = 1 ]; then
      # 端口映射（单机集群入口映射出来的端口）由宿主机上的 docker-proxy 听着：看这个映射是哪个容器的
      cname=$(docker ps --no-trunc --format '{{.Names}} {{.Ports}}' 2>/dev/null | awk -v p=":$1->" 'index($0, p) { print $1; exit }') || cname=""
      if [ -n "$cname" ]; then
        case "$ours_names" in *" $cname "*) continue ;; esac
        name="${name:+$name }容器 ${cname}"; all_ours=0; continue
      fi
    fi
    if [ -n "$cid" ]; then
      case "$ours_ids" in *" $cid "*) continue ;; esac
      cname=""
      if [ "$docker_ok" = 1 ]; then cname=$(docker ps --no-trunc --format '{{.ID}} {{.Names}}' 2>/dev/null | awk -v id="$cid" '$1 == id { print $2; exit }') || cname=""; fi
      if [ -n "$cname" ]; then name="${name:+$name }容器 ${cname}"; else name="${name:+$name }容器 ${cid:0:12}"; fi
      all_ours=0; continue
    fi
    [ -n "$pn" ] || pn="进程 ${pid}"
    name="${name:+$name }${pn}"; all_ours=0
  done
  if [ "$all_ours" = 1 ]; then echo "ours"; else echo "$name"; fi
}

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
used_ours=""; used_other=""; used_names=""
for p in $(echo $ports | tr ' ' '\n' | sort -nu); do
  who=$(listen_owner "$p")
  [ -n "$who" ] || continue
  case "$who" in
    ours) used_ours="$used_ours $p" ;;
    看不清) if [ "$ours_running" -gt 0 ]; then used_ours="$used_ours $p"; else used_other="$used_other $p"; used_names="${used_names:+$used_names；}${p}（看不到是哪个进程）"; fi ;;
    *) used_other="$used_other $p"; used_names="${used_names:+$used_names；}${p}（${who}）" ;;
  esac
done
if [ -n "${used_other// /}" ]; then
  bad "端口已被别的程序占用：${used_other}（占用者：${used_names}。请改端口或先停掉占用者）"
fi
if [ -n "${used_ours// /}" ]; then
  echo "端口已被本集群的容器占用（重启场景，正常）：${used_ours}"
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
