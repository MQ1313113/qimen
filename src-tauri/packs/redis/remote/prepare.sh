#!/usr/bin/env bash
# 在每台主机上以 root 执行：安装 Docker、内核调优、关闭透明大页、预留端口、放行防火墙。可重复执行。
# 前半段把引擎送来的参数整理成 os_tune.sh 要的那几个变量，后半段是 os_tune.sh 原文。
set -euo pipefail
info() { echo "$*"; }
ok()   { echo "[ OK ] $*"; }
warn() { echo "[WARN] $*" >&2; }
err()  { echo "[FAIL] $*" >&2; }
die()  { err "$*"; exit 1; }
C_RED=''; C_RST=''
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
# 单机版（部署方式选「单节点」时由 Qimen 固定为 true）：一个实例、不开 Cluster。SA=1 时各脚本走单机版那条路
SA=0
if is_yes "${STANDALONE:-false}"; then SA=1; fi

: "${CLUSTER_NAME:?}" "${DATA_DIR:?}" "${QIMEN_NODE_HOST:?}"
: "${MASTERS:=3}" "${REPLICAS_PER_MASTER:=1}" "${BASE_PORT:=7000}" "${REDIS_UID:=999}"
case "$DATA_DIR" in /?*) ;; *) die "数据目录必须是绝对路径，且不能是 /" ;; esac
case "$DATA_DIR" in *" "*) die "数据目录不能含空格" ;; esac
DATA_DIR=${DATA_DIR%/}
[ -n "$DATA_DIR" ] || die "数据目录不能是 /"

# ---- 主机清单（每行「集群内地址 SSH端口 角色」，顺序就是规划拓扑时的主机顺序）----
HOSTS=()
while read -r _h _rest; do
  [ -n "${_h:-}" ] || continue
  HOSTS[${#HOSTS[@]}]=$_h
done <<EOF
${QIMEN_NODES:-}
EOF
[ ${#HOSTS[@]} -gt 0 ] || die "主机清单为空"

cname() { echo "${CLUSTER_NAME}-$1"; }  # 容器名

# ---- 拓扑（以下函数原样取自 cluster/redis-cluster/lib/topology.sh）----
# 拓扑文件保存在每台主机的数据目录下，每台一份、内容相同；扩容时只追加，不移动已有实例
T_SHARD=(); T_ROLE=(); T_HOST=(); T_PORT=()
topo_file() { echo "$DATA_DIR/topology.txt"; }

host_idx() {
  # 由集群 IP 找到 HOSTS 下标
  local i
  for i in "${!HOSTS[@]}"; do [[ "${HOSTS[$i]}" == "$1" ]] && { echo "$i"; return 0; }; done
  return 1
}

topo_load() {
  T_SHARD=(); T_ROLE=(); T_HOST=(); T_PORT=()
  local f s r h p
  f=$(topo_file)
  [[ -f "$f" ]] || return 0
  while read -r s r h p; do
    [[ -z "$s" || "$s" == \#* ]] && continue
    host_idx "$h" >/dev/null || die "topology.txt 中的主机 $h 不在 HOSTS 里（不支持直接删除主机）"
    T_SHARD+=("$s"); T_ROLE+=("$r"); T_HOST+=("$h"); T_PORT+=("$p")
  done <"$f"
}

topo_save() {
  local f i
  f=$(topo_file)
  {
    echo "# 分片 角色 主机 端口  —— 自动生成，扩容时只追加；请勿手工修改已有行"
    for i in "${!T_SHARD[@]}"; do
      echo "${T_SHARD[$i]} ${T_ROLE[$i]} ${T_HOST[$i]} ${T_PORT[$i]}"
    done
  } >"$f"
}

_count() { # _count <主机> [角色] -> 该主机上的实例数
  local h=$1 role=${2:-} i n=0
  for i in "${!T_HOST[@]}"; do
    [[ "${T_HOST[$i]}" == "$h" ]] || continue
    [[ -z "$role" || "${T_ROLE[$i]}" == "$role" ]] && n=$((n + 1))
  done
  echo "$n"
}

_next_port() {
  local h=$1 i p=$BASE_PORT
  for i in "${!T_HOST[@]}"; do
    [[ "${T_HOST[$i]}" == "$h" && "${T_PORT[$i]}" -ge "$p" ]] && p=$((T_PORT[$i] + 1))
  done
  [[ $p -le 55535 ]] || die "端口超出范围（集群总线端口 = 端口 + 10000）"
  echo "$p"
}

_shard_hosts() { # 某分片已使用的主机，空格分隔
  local s=$1 i out=" "
  for i in "${!T_SHARD[@]}"; do [[ "${T_SHARD[$i]}" == "$s" ]] && out+="${T_HOST[$i]} "; done
  echo "$out"
}

_shard_size() {
  local s=$1 i n=0
  for i in "${!T_SHARD[@]}"; do [[ "${T_SHARD[$i]}" == "$s" ]] && n=$((n + 1)); done
  echo "$n"
}

_shard_master_host() {
  local s=$1 i
  for i in "${!T_SHARD[@]}"; do
    [[ "${T_SHARD[$i]}" == "$s" && "${T_ROLE[$i]}" == master ]] && { echo "${T_HOST[$i]}"; return; }
  done
}

_add() {
  local port; port=$(_next_port "$3")
  T_SHARD+=("$1"); T_ROLE+=("$2"); T_HOST+=("$3"); T_PORT+=("$port")
}

# 补齐缺失的主/从节点。返回时 TOPO_ADDED 为新增节点下标列表
topo_extend() {
  local nh=${#HOSTS[@]} s h i best best_key key used mh mi n
  TOPO_ADDED=()
  local before=${#T_SHARD[@]}

  # 已有分片数
  local shards=0
  for i in "${!T_SHARD[@]}"; do [[ ${T_SHARD[$i]} -ge $shards ]] && shards=$((T_SHARD[$i] + 1)); done
  [[ $shards -le $MASTERS ]] || warn "topology.txt 已有 $shards 个分片，大于 MASTERS=${MASTERS}（不支持缩容，忽略）"

  # 1) 主节点：选 (主节点数, 实例数, 下标) 最小的主机
  for ((s = shards; s < MASTERS; s++)); do
    best=""; best_key=""
    for i in "${!HOSTS[@]}"; do
      h=${HOSTS[$i]}
      key=$(printf '%05d%05d%05d' "$(_count "$h" master)" "$(_count "$h")" "$i")
      if [[ -z "$best" || "$key" < "$best_key" ]]; then best=$h; best_key=$key; fi
    done
    _add "$s" master "$best"
  done

  # 2) 从节点：优先选该分片未使用的主机，按 (实例数, 与主节点所在主机的环形距离) 最小
  local total=$MASTERS
  [[ $shards -gt $total ]] && total=$shards
  for ((s = 0; s < total; s++)); do
    mh=$(_shard_master_host "$s")
    [[ -n "$mh" ]] || die "分片 $s 没有 master 记录，topology.txt 已损坏"
    mi=$(host_idx "$mh")
    while n=$(_shard_size "$s"); [[ $n -lt $((REPLICAS_PER_MASTER + 1)) ]]; do
      used=$(_shard_hosts "$s")
      best=""; best_key=""
      for i in "${!HOSTS[@]}"; do
        h=${HOSTS[$i]}
        local colo=0
        [[ "$used" == *" $h "* ]] && colo=1
        key=$(printf '%d%05d%05d' "$colo" "$(_count "$h")" $(( (i - mi + nh) % nh )))
        if [[ -z "$best" || "$key" < "$best_key" ]]; then best=$h; best_key=$key; fi
      done
      _add "$s" replica "$best"
    done
  done

  for ((i = before; i < ${#T_SHARD[@]}; i++)); do TOPO_ADDED+=("$i"); done
}

# 校验：任一主机宕机后，(1) 存活的初始主节点仍过半，能完成选举；(2) 每个分片仍有存活节点。
topo_validate() {
  local h i s bad=0 masters=0 alive
  for i in "${!T_ROLE[@]}"; do [[ "${T_ROLE[$i]}" == master ]] && masters=$((masters + 1)); done
  for h in "${HOSTS[@]}"; do
    alive=$((masters - $(_count "$h" master)))
    if (( alive * 2 <= masters )); then
      warn "主机 $h 宕机后只剩 $alive/$masters 个主节点，不过半，集群无法自动故障转移"; bad=1
    fi
  done
  local shards=0
  for i in "${!T_SHARD[@]}"; do [[ ${T_SHARD[$i]} -ge $shards ]] && shards=$((T_SHARD[$i] + 1)); done
  for ((s = 0; s < shards; s++)); do
    local used; used=$(_shard_hosts "$s")
    local distinct; distinct=$(echo "$used" | tr ' ' '\n' | sed '/^$/d' | sort -u | wc -l | tr -d ' ')
    if [[ $distinct -lt $(_shard_size "$s") ]]; then
      warn "分片 $s 有多个节点在同一主机上:${used}（该主机宕机会丢失这些副本）"; bad=1
    fi
    if [[ $distinct -lt 2 ]]; then
      warn "分片 $s 的全部节点都在同一台主机，该主机宕机则 1/$shards 的槽位不可用"; bad=1
    fi
  done
  [[ ${#HOSTS[@]} -ge 3 ]] || { warn "只有 ${#HOSTS[@]} 台主机，生产高可用至少需要 3 台"; bad=1; }
  return $bad
}

topo_print() {
  local i
  printf '  %-6s %-8s %-18s %s\n' 分片 初始角色 主机 端口
  for i in "${!T_SHARD[@]}"; do
    printf '  %-6s %-8s %-18s %s\n' "${T_SHARD[$i]}" "${T_ROLE[$i]}" "${T_HOST[$i]}" "${T_PORT[$i]}"
  done
}

# 某主机上的端口列表
host_ports() {
  local h=$1 i out=()
  for i in "${!T_HOST[@]}"; do [[ "${T_HOST[$i]}" == "$h" ]] && out+=("${T_PORT[$i]}"); done
  echo "${out[*]-}"
}

require_topology() {
  [ -f "$(topo_file)" ] || die "这台主机上还没有拓扑文件 $(topo_file)，请先执行「安装」"
  topo_load
}

require_topology
yn() { if is_yes "${1:-}"; then echo yes; else echo no; fi; }
export PORTS; PORTS=$(host_ports "$QIMEN_NODE_HOST")
export INSTALL_DOCKER; INSTALL_DOCKER=$(yn "${INSTALL_DOCKER:-true}")
export OS_TUNE; OS_TUNE=$(yn "${OS_TUNE:-true}")
export FIREWALL_MANAGE; FIREWALL_MANAGE=$(yn "${FIREWALL_MANAGE:-true}")
export DOCKER_REPO=${DOCKER_REPO:-https://download.docker.com} REGISTRY_MIRROR=${REGISTRY_MIRROR:-} ALLOW_CIDR=${ALLOW_CIDR:-}
export CLUSTER_HOSTS="${HOSTS[*]}"
export SYSCTL_CONTENT
SYSCTL_CONTENT=$(cat <<'QIMEN_SYSCTL_EOF'
vm.overcommit_memory = 1
vm.swappiness = 1
net.core.somaxconn = 65535
net.ipv4.tcp_max_syn_backlog = 65535
net.core.netdev_max_backlog = 65535
net.ipv4.tcp_keepalive_time = 300
net.ipv4.tcp_keepalive_intvl = 30
net.ipv4.tcp_keepalive_probes = 3
net.ipv4.tcp_fin_timeout = 15
net.ipv4.tcp_tw_reuse = 1
fs.file-max = 2097152
fs.nr_open = 2097152
QIMEN_SYSCTL_EOF
)

# ======== 以下原样取自 cluster/redis-cluster/lib/os_tune.sh ========
# shellcheck shell=bash
# 在节点上以 root 执行（由 deploy.sh 通过 SSH 下发），可重复执行。
# 依赖调用方预先 export：PORTS INSTALL_DOCKER DOCKER_REPO REGISTRY_MIRROR OS_TUNE
#                      FIREWALL_MANAGE ALLOW_CIDR CLUSTER_HOSTS SYSCTL_CONTENT

. /etc/os-release
ID_LIKE=${ID_LIKE:-}; VERSION_ID=${VERSION_ID:-}
OS_FAMILY=""
case " ${ID:-} ${ID_LIKE:-} " in
  *" debian "*|*" ubuntu "*) OS_FAMILY=debian;;
  *" rhel "*|*" centos "*|*" fedora "*|*" rocky "*|*" almalinux "*|*" openEuler "*|*" kylin "*|*" anolis "*) OS_FAMILY=rhel;;
esac
[ -n "$OS_FAMILY" ] || { echo "不支持的系统: ${PRETTY_NAME:-unknown}"; exit 1; }
echo "系统: ${PRETTY_NAME:-$ID}（$OS_FAMILY 系）"

pkg_install() {
  if [ "$OS_FAMILY" = debian ]; then
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$@"
  elif command -v dnf >/dev/null; then dnf install -y -q "$@"
  else yum install -y -q "$@"; fi
}

# ---------------------------------------------------------------- Docker
install_docker() {
  if [ "$OS_FAMILY" = debian ]; then
    local distro=$ID
    [ "$distro" = ubuntu ] || [ "$distro" = debian ] || distro=$( [ "${ID_LIKE#*ubuntu}" != "$ID_LIKE" ] && echo ubuntu || echo debian )
    apt-get update -q
    pkg_install ca-certificates curl gnupg
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "$DOCKER_REPO/linux/$distro/gpg" | gpg --dearmor --yes -o /etc/apt/keyrings/docker.gpg
    local codename=${UBUNTU_CODENAME:-${VERSION_CODENAME:-}}
    [ -n "$codename" ] || { echo "无法确定发行版代号"; return 1; }
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.gpg] $DOCKER_REPO/linux/$distro $codename stable" \
      >/etc/apt/sources.list.d/docker.list
    apt-get update -q
    pkg_install docker-ce docker-ce-cli containerd.io || pkg_install docker.io
  else
    # CentOS / Rocky / Alma / 麒麟 / openEuler 等统一用 centos 仓库
    # 麒麟 V10、openEuler 22.03 等版本号不对应 CentOS，按 8 处理
    local major=${VERSION_ID%%.*}
    case "$major" in 7|8|9|10) ;; *) major=8;; esac
    cat >/etc/yum.repos.d/docker-ce.repo <<EOF
[docker-ce-stable]
name=Docker CE Stable
baseurl=$DOCKER_REPO/linux/centos/$major/\$basearch/stable
enabled=1
gpgcheck=1
gpgkey=$DOCKER_REPO/linux/centos/gpg
EOF
    pkg_install docker-ce docker-ce-cli containerd.io || { rm -f /etc/yum.repos.d/docker-ce.repo; pkg_install docker; }
  fi
}

if ! command -v docker >/dev/null 2>&1; then
  [ "$INSTALL_DOCKER" = yes ] || { echo "未安装 docker，且 INSTALL_DOCKER!=yes"; exit 1; }
  echo "安装 Docker（源: ${DOCKER_REPO}）..."
  install_docker
fi

# daemon.json 只在不存在（或为空）时写入；已存在则保持不变（可能由用户或同机其他集群工具维护）。
DAEMON_JSON=/etc/docker/daemon.json
write_daemon_json() {
  local mirrors
  daemon_json_changed=0
  [ -n "$REGISTRY_MIRROR" ] || return 0
  if [ -s "$DAEMON_JSON" ]; then
    echo "提示: $DAEMON_JSON 已存在，未改动镜像加速配置"
    return 0
  fi
  mkdir -p "$(dirname "$DAEMON_JSON")"
  mirrors=$(printf '"%s",' $REGISTRY_MIRROR); mirrors=${mirrors%,}
  printf '{\n  "registry-mirrors": [%s],\n  "live-restore": true\n}\n' "$mirrors" >"$DAEMON_JSON"
  daemon_json_changed=1
  echo "已写入 $DAEMON_JSON"
}

# 镜像加速是否已在运行中的 Docker 里生效（docker info 里的地址末尾带 /，两种写法都认）
docker_mirrors_active() {
  local have m
  have=$(docker info --format '{{range .RegistryConfig.Mirrors}}{{.}} {{end}}' 2>/dev/null) || return 1
  for m in $REGISTRY_MIRROR; do
    case " $have " in
      *" ${m%/}/ "* | *" ${m%/} "*) ;;
      *) return 1 ;;
    esac
  done
  return 0
}

# 让运行中的 Docker 用上刚写入的 daemon.json（不处理的话镜像加速要等下次重启 Docker 才生效，随后的拉镜像就会失败或很慢）。
# 本工具只写 registry-mirrors 和 live-restore，这两项 Docker 都支持热加载（systemctl reload，即给 dockerd 发 SIGHUP），
# 所以先 reload：守护进程不重启，本机已有的容器（可能属于别的集群）不受影响。
# reload 之后核对镜像加速是否真的生效；没生效（Docker 太老、单元文件不支持 reload）才退回重启。
# 注意那一次重启时 live-restore 还没生效，本机其他容器会跟着重启一次。
apply_daemon_json() {
  local i
  if systemctl reload docker 2>/dev/null; then
    for i in 1 2 3 4 5; do
      if docker_mirrors_active; then
        echo "已让 Docker 重新加载 daemon.json（未重启，运行中的容器不受影响）"
        return 0
      fi
      sleep 1
    done
  fi
  echo "Docker 热加载未生效，改为重启 Docker（本机其他容器会随之重启一次）"
  systemctl restart docker
}

# 没在运行就启动（启动时自然会读到 daemon.json）；在运行且 daemon.json 是本次新写的，就让它生效；其余情况不动
ensure_docker_running() {
  systemctl enable docker >/dev/null 2>&1 || true
  if ! systemctl is-active -q docker; then
    systemctl start docker
  elif [ "${daemon_json_changed:-0}" = 1 ]; then
    apply_daemon_json
  fi
}

write_daemon_json
ensure_docker_running
echo "Docker: $(docker version --format '{{.Server.Version}}')"

# ---------------------------------------------------------------- 保留端口
# net.ipv4.ip_local_reserved_ports 整机只有一个值，同机可能还装着其他集群（EMQX / MySQL 等），
# 各部署工具约定写入同一个文件并合并「文件已有值 ∪ 内核当前生效值 ∪ 本工具需要的端口」，
# 谁后写谁合并，不能各写各的互相覆盖。文件名排在其他 99-*.conf 之后，重启后也以它为准。
RESERVED_PORTS_FILE=/etc/sysctl.d/99-zz-reserved-ports.conf
LEGACY_PORTS_FILE=/etc/sysctl.d/99-redis-ports.conf

merge_ports() { # 合并两组逗号分隔的端口：去空格、按逗号拆开、去空项、去重、重新用逗号拼接
  printf '%s,%s' "$1" "$2" | tr -d ' ' | tr ',' '\n' | awk 'NF' | sort -u | paste -sd, -
}

reserve_ports() { # reserve_ports <本工具要保留的端口，逗号分隔>
  local want=$1 old cur legacy merged
  old=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$RESERVED_PORTS_FILE" 2>/dev/null | tail -n 1 || true)
  cur=$(sysctl -n net.ipv4.ip_local_reserved_ports 2>/dev/null || true)
  # 旧版本本工具单独写过 99-redis-ports.conf：先把其中的值并入新文件再删除，避免升级后丢失预留
  legacy=""
  if [ -f "$LEGACY_PORTS_FILE" ]; then
    legacy=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$LEGACY_PORTS_FILE" 2>/dev/null | tail -n 1 || true)
  fi
  merged=$(merge_ports "$old,$cur,$legacy" "$want")
  {
    echo "# 各集群部署工具共用：本机需要保留、不允许被随机源端口占用的端口（合并写入，不要手工删减）"
    if [ -n "$merged" ]; then
      echo "net.ipv4.ip_local_reserved_ports = $merged"
    fi
  } >"$RESERVED_PORTS_FILE"
  echo "保留端口已合并到 $RESERVED_PORTS_FILE: ${merged:-（空）}"
  if [ -f "$LEGACY_PORTS_FILE" ]; then
    rm -f "$LEGACY_PORTS_FILE"
    echo "旧文件 $LEGACY_PORTS_FILE 已并入并删除"
  fi
}

# ---------------------------------------------------------------- 内核调优
if [ "$OS_TUNE" = yes ]; then
  printf '%s\n' "$SYSCTL_CONTENT" >/etc/sysctl.d/99-redis.conf
  # 预留 Redis 数据/总线端口，避免被出站连接的临时端口占用导致实例起不来
  reserved=""
  for p in $PORTS; do reserved="$reserved,$p,$((p + 10000))"; done
  reserve_ports "${reserved#,}"
  # -e 忽略内核不支持的键；容器/LXC 中部分参数不可写时只警告，不中断部署
  if sysctl -q -e -p /etc/sysctl.d/99-redis.conf && sysctl -q -e -p "$RESERVED_PORTS_FILE"; then
    echo "sysctl 已生效"
  else
    echo "警告: 部分 sysctl 参数未能生效，请人工检查"
  fi

  # 关闭透明大页：THP 会让 fork 后的写时复制延迟和内存占用暴涨
  cat >/etc/systemd/system/disable-thp.service <<'EOF'
[Unit]
Description=Disable Transparent Huge Pages (Redis)
DefaultDependencies=no
After=sysinit.target local-fs.target
Before=docker.service

[Service]
Type=oneshot
ExecStart=/bin/sh -c 'for f in /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag; do [ -w $f ] && echo never > $f; done; true'

[Install]
WantedBy=basic.target
EOF
  systemctl daemon-reload
  systemctl enable disable-thp.service >/dev/null 2>&1
  systemctl start disable-thp.service
  echo "THP: $(cat /sys/kernel/mm/transparent_hugepage/enabled 2>/dev/null || echo 不支持)"
fi

# ---------------------------------------------------------------- 防火墙
if [ "$FIREWALL_MANAGE" = yes ]; then
  # 数据端口：ALLOW_CIDR 留空 = 对所有来源开放（任何电脑都能连，靠密码保护）；
  # 填了网段 = 只对集群主机 + 这些网段开放（集群主机始终要在：复制、槽位迁移等集群自身流量都走数据端口）。
  # 总线端口（port+10000）只对集群主机开放。
  sources_data=""
  if [ -n "$ALLOW_CIDR" ]; then sources_data="$CLUSTER_HOSTS $ALLOW_CIDR"; fi
  if systemctl is-active -q firewalld 2>/dev/null; then
    for p in $PORTS; do
      if [ -z "$sources_data" ]; then
        firewall-cmd -q --permanent --add-port="$p/tcp" || true
      fi
      for src in $sources_data; do
        firewall-cmd -q --permanent --add-rich-rule="rule family=ipv4 source address=$src port port=$p protocol=tcp accept" || true
      done
      for src in $CLUSTER_HOSTS; do
        firewall-cmd -q --permanent --add-rich-rule="rule family=ipv4 source address=$src port port=$((p + 10000)) protocol=tcp accept" || true
      done
    done
    firewall-cmd -q --reload
    if [ -z "$sources_data" ]; then echo "firewalld 规则已更新（数据端口对所有来源开放）"; else echo "firewalld 规则已更新（数据端口只对集群主机和 ${ALLOW_CIDR} 开放）"; fi
  elif command -v ufw >/dev/null 2>&1 && ufw status | grep -q 'Status: active'; then
    for p in $PORTS; do
      if [ -z "$sources_data" ]; then ufw allow "$p/tcp" >/dev/null; fi
      for src in $sources_data; do ufw allow from "$src" to any port "$p" proto tcp >/dev/null; done
      for src in $CLUSTER_HOSTS; do ufw allow from "$src" to any port "$((p + 10000))" proto tcp >/dev/null; done
    done
    if [ -z "$sources_data" ]; then echo "ufw 规则已更新（数据端口对所有来源开放）"; else echo "ufw 规则已更新（数据端口只对集群主机和 ${ALLOW_CIDR} 开放）"; fi
  else
    echo "未检测到启用的 firewalld/ufw，跳过防火墙配置"
  fi
fi
