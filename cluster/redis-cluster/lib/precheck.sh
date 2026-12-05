# shellcheck shell=bash
# 预检：并发检查所有主机，所有问题汇总后一次性报出。
# 同时采集内存/CPU 等信息写入 $OUTPUT_DIR/hostinfo/<主机>，供配置渲染使用。

cname() { echo "${CLUSTER_NAME}-$1"; }  # 容器名

# 远端执行的采集脚本（变量由调用方前置）
read -r -d '' PRECHECK_SCRIPT <<'EOF' || true
echo "MEM_KB=$(awk '/^MemTotal:/{print $2}' /proc/meminfo)"
echo "NPROC=$(nproc)"
. /etc/os-release; echo "OS=${PRETTY_NAME:-$ID}"
echo "KERNEL=$(uname -r)"
if command -v docker >/dev/null 2>&1; then
  v=$(docker version --format '{{.Server.Version}}' 2>/dev/null || true)
  echo "DOCKER=${v:-down}"
else
  echo "DOCKER=none"
fi
running=$(docker ps --format '{{.Names}}' 2>/dev/null || true)
listening() {
  if command -v ss >/dev/null 2>&1; then [ -n "$(ss -Hltn "sport = :$1")" ]
  else [ -n "$(netstat -ltn 2>/dev/null | awk -v p="$1" '$4 ~ "[:.]"p"$"')" ]; fi
}
for p in $PORTS; do
  for q in $p $((p + 10000)); do
    if listening "$q" && ! printf '%s\n' "$running" | grep -qx "$NAME_PREFIX-$p"; then
      echo "ERR=端口 $q 已被其他进程占用"
    fi
  done
done
d=$DATA_DIR; while [ ! -d "$d" ]; do d=$(dirname "$d"); done
echo "DISK_AVAIL_KB=$(df -Pk "$d" | awk 'NR==2{print $4}')"
if command -v timedatectl >/dev/null 2>&1; then
  echo "NTP=$(timedatectl show -p NTPSynchronized --value 2>/dev/null || echo unknown)"
fi
echo "THP=$(sed -n 's/.*\[\(.*\)\].*/\1/p' /sys/kernel/mm/transparent_hugepage/enabled 2>/dev/null || true)"
echo "OVERCOMMIT=$(cat /proc/sys/vm/overcommit_memory)"
EOF

_precheck_host() {
  local h=$1 ports out
  ports=$(host_ports "$h")
  out=$(remote "$h" "PORTS='$ports'; NAME_PREFIX='$CLUSTER_NAME'; DATA_DIR='$DATA_DIR'
$PRECHECK_SCRIPT") || { echo "SSH 连接或远端执行失败（检查免密登录、sudo -n 权限）"; return 1; }

  mkdir -p "$OUTPUT_DIR/hostinfo"
  printf '%s\n' "$out" | grep -v '^ERR=' >"$OUTPUT_DIR/hostinfo/$h"

  local rc=0 v n
  _get() { printf '%s\n' "$out" | sed -n "s/^$1=//p" | head -1; }
  echo "系统 $(_get OS) / 内核 $(_get KERNEL) / $(_get NPROC) 核 / 内存 $(( $(_get MEM_KB) / 1024 / 1024 ))GB / 实例 $(_count "$h") 个（端口 ${ports}）"

  while IFS= read -r v; do
    [[ -n "$v" ]] && { echo "错误: $v"; rc=1; }
  done < <(printf '%s\n' "$out" | sed -n 's/^ERR=//p')

  case "$(_get DOCKER)" in
    none) if [[ "$INSTALL_DOCKER" == yes ]]; then echo "提示: 未安装 Docker，install 时自动安装"
          else echo "错误: 未安装 Docker（可设 INSTALL_DOCKER=yes 自动安装）"; rc=1; fi;;
    down) echo "错误: Docker 已安装但守护进程未运行"; rc=1;;
    *)    echo "Docker $(_get DOCKER)";;
  esac

  # 持久化开启时，每实例至少预留 3 倍 maxmemory 的磁盘（RDB + AOF 重写）
  v=$(_get DISK_AVAIL_KB)
  if [[ "$PERSISTENCE" != none && -n "$v" ]]; then
    n=$(( $(_count "$h") * $(node_maxmemory_mb "$h") * 3 * 1024 ))
    if (( v < n )); then echo "警告: $DATA_DIR 可用磁盘 $((v / 1024 / 1024))GB，建议至少 $((n / 1024 / 1024))GB"; fi
  fi
  if [[ "$(_get NTP)" == no ]]; then echo "警告: 时间未同步（建议启用 chronyd），影响故障排查"; fi
  if [[ "$(_get THP)" == always ]]; then echo "提示: 透明大页为 always，install 时会关闭"; fi
  if [[ "$(_get OVERCOMMIT)" != 1 ]]; then echo "提示: vm.overcommit_memory != 1，install 时会调整"; fi
  return $rc
}

precheck_all() {
  info "预检 ${#HOSTS[@]} 台主机 ..."
  for_each_host _precheck_host "${HOSTS[@]}" || die "预检未通过，请先处理上面的错误"
}
