#!/usr/bin/env bash
# 公共函数：日志、配置加载、节点清单解析、SSH 封装、状态文件、等待工具。
# 控制机可能是 macOS 自带 bash 3.2，这里不使用关联数组、mapfile、${x,,} 等 bash4 特性。

# ---------- 日志 ----------
if [ -t 1 ]; then
  C_RED=$'\033[31m'; C_GRN=$'\033[32m'; C_YEL=$'\033[33m'; C_BLU=$'\033[36m'; C_RST=$'\033[0m'
else
  C_RED=""; C_GRN=""; C_YEL=""; C_BLU=""; C_RST=""
fi
log()  { printf '%s[%s]%s %s\n' "$C_BLU" "$(date +%H:%M:%S)" "$C_RST" "$*"; }
ok()   { printf '%s[ OK ]%s %s\n' "$C_GRN" "$C_RST" "$*"; }
warn() { printf '%s[WARN]%s %s\n' "$C_YEL" "$C_RST" "$*" >&2; }
die()  { printf '%s[FAIL]%s %s\n' "$C_RED" "$C_RST" "$*" >&2; exit 1; }

confirm() {
  [ "${YES:-0}" = 1 ] && return 0
  local a
  printf '%s [y/N] ' "$1"; read -r a
  [ "$a" = y ] || [ "$a" = Y ]
}

# ---------- 数值工具 ----------
clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_ipv4() { echo "$1" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; }

# ---------- 节点清单（并行数组，下标一致） ----------
# 每行：主机  SSH端口  角色(逗号分隔)  参数1  参数2，参数含义由各产品定义，不适用写 -
N_HOST=(); N_PORT=(); N_ROLES=(); N_A1=(); N_A2=()
NODE_COUNT=0

parse_nodes() {
  local line
  N_HOST=(); N_PORT=(); N_ROLES=(); N_A1=(); N_A2=(); NODE_COUNT=0
  while IFS= read -r line; do
    line=${line%%#*}
    # shellcheck disable=SC2086
    set -- $line
    [ $# -eq 0 ] && continue
    [ $# -ge 3 ] && [ $# -le 5 ] || die "节点清单格式错误（需 3~5 列）：$line"
    N_HOST[NODE_COUNT]=$1; N_PORT[NODE_COUNT]=$2; N_ROLES[NODE_COUNT]=$3
    N_A1[NODE_COUNT]=${4:--}; N_A2[NODE_COUNT]=${5:--}
    NODE_COUNT=$((NODE_COUNT + 1))
  done <<EOF
$NODES
EOF
  [ "$NODE_COUNT" -gt 0 ] || die "NODES 为空"
}

# has_role <下标> <角色>
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }

# 输出具有某角色的节点下标（空格分隔）
idx_with_role() {
  local i out=""
  for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done
  echo "$out"
}
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
first_with_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo "${1:-}"; }

# hosts_with_role <角色> <端口> [分隔符]：拼接 host:port 列表
hosts_with_role() {
  local role=$1 port=$2 sep=${3:-,} i out=""
  for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done
  echo "$out"
}

# 密码只允许在 properties / JAAS / JSON / haproxy / compose 中都无需转义的字符
check_secret() {
  local name=$1 val=$2
  [ -n "$val" ] || die "$name 不能为空"
  echo "$val" | grep -Eq '^[A-Za-z0-9_@+.:-]{8,}$' \
    || die "$name 至少 8 位，只能包含字母、数字和 _ @ + . : -"
  case "$val" in ChangeMe*) warn "$name 仍是示例密码，生产环境务必修改" ;; esac
}

# 通用清单校验：主机唯一、SSH 端口、角色合法、VIP 规则
validate_common() {
  local i j r errs=0
  for ((i = 0; i < NODE_COUNT; i++)); do
    for ((j = i + 1; j < NODE_COUNT; j++)); do
      [ "${N_HOST[$i]}" = "${N_HOST[$j]}" ] && { warn "主机 ${N_HOST[$i]} 出现多次，同一主机只能写一行（多个角色用逗号分隔）"; errs=1; }
    done
    is_uint "${N_PORT[$i]}" || { warn "${N_HOST[$i]} SSH 端口非法：${N_PORT[$i]}"; errs=1; }
    for r in ${N_ROLES[$i]//,/ }; do
      case " $P_ROLES " in *" $r "*) ;; *) warn "${N_HOST[$i]} 未知角色 ${r}（$P_NAME 支持：${P_ROLES}）"; errs=1 ;; esac
    done
  done
  [ $errs -eq 0 ] || die "节点清单校验失败"
}

# ---------- 配置加载 ----------
load_config() {
  local conf=$1
  [ -f "$conf" ] || die "找不到配置文件 ${conf}（先 cp conf/$P_NAME.conf.example conf/$P_NAME.conf 并修改）"
  # shellcheck disable=SC1090
  . "$conf"
  : "${CLUSTER_NAME:=mq_$P_NAME}"
  : "${SSH_USER:=root}" "${SSH_KEY:=}"
  : "${BASE_DIR:=/opt/mq/$P_NAME}" "${DATA_DIR:=/data/$P_NAME}"
  : "${DOCKER_REPO:=https://download.docker.com}" "${REGISTRY_MIRROR:=}" "${OFFLINE_IMAGES_DIR:=}"
  : "${TZ_NAME:=Asia/Shanghai}" "${MEM_SHARE:=100}"
  : "${TLS_ENABLE:=0}" "${TLS_CA_CERT:=}" "${TLS_CA_KEY:=}" "${TLS_EXTRA_SANS:=}"
  : "${VIP:=}" "${VIP_IFACE:=eth0}" "${VIP_ROUTER_ID:=60}" "${VRRP_PASS:=}"
  SSH_KEY=${SSH_KEY/#\~/$HOME}
  is_uint "$MEM_SHARE" && [ "$MEM_SHARE" -ge 10 ] && [ "$MEM_SHARE" -le 100 ] || die "MEM_SHARE 需为 10~100 的整数"
  case "$CLUSTER_NAME" in *[!A-Za-z0-9_-]*) die "CLUSTER_NAME 只能包含字母、数字、_ 和 -" ;; esac
  p_defaults
  parse_nodes
  BUILD="$ROOT/build/$P_NAME-$CLUSTER_NAME"
}

# ---------- 状态文件（集群 ID、自动生成的密码等，生成后保持不变） ----------
state_file() { echo "$BUILD/state"; }
state_get() { local f; f=$(state_file); [ -f "$f" ] && sed -n "s/^$1=//p" "$f" | tail -1; return 0; }
state_set() {
  local f tmp
  f=$(state_file); mkdir -p "$BUILD"; chmod 700 "$BUILD"
  tmp="$f.tmp"
  ( umask 077; { [ -f "$f" ] && grep -v "^$1=" "$f"; printf '%s=%s\n' "$1" "$2"; } >"$tmp" )
  mv -f "$tmp" "$f"
}
# 不用 tr </dev/urandom | head：pipefail 下 tr 收到 SIGPIPE 会使整条管道失败
gen_secret() { openssl rand -base64 64 | LC_ALL=C tr -dc 'A-Za-z0-9' | cut -c1-"${1:-24}"; }

sha256_hex() {
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$1" | sha256sum | awk '{print $1}'
  else
    printf '%s' "$1" | shasum -a 256 | awk '{print $1}'
  fi
}

# ensure_secret <变量名> [gen]：配置里留空则从状态文件取；没有时 gen 模式生成并保存，否则报错
ensure_secret() {
  local var=$1 gen=${2:-} val
  val=${!var:-}
  if [ -z "$val" ]; then
    val=$(state_get "$var")
    if [ -z "$val" ]; then
      [ "$gen" = gen ] || die "$var 未配置且 $(state_file) 中没有记录，请先执行 render（或把 build/ 目录从原控制机拷过来）"
      val=$(gen_secret 24)
      state_set "$var" "$val"
      log "已自动生成 ${var}（保存在 $(state_file)）"
    fi
    printf -v "$var" '%s' "$val"
  fi
  check_secret "$var" "$val"
}

# ---------- SSH ----------
ssh_opts() {
  local o="-o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o ServerAliveInterval=15 -o ServerAliveCountMax=4"
  o="$o -o ControlMaster=auto -o ControlPath=/tmp/mqc-ssh-%C -o ControlPersist=120"
  [ -n "$SSH_KEY" ] && [ -f "$SSH_KEY" ] && o="$o -i $SSH_KEY"
  echo "$o -p ${N_PORT[$1]}"
}
sudo_prefix() { [ "$SSH_USER" = "root" ] && echo "" || echo "sudo -n"; }

# rsh <下标> <命令>：在远程以 root 执行
rsh() {
  local i=$1; shift
  # shellcheck disable=SC2046
  ssh $(ssh_opts "$i") "$SSH_USER@${N_HOST[$i]}" "$(sudo_prefix) bash -c $(printf '%q' "$*")"
}

# rscript <下标> <本地脚本> [参数...]：把本地脚本通过 stdin 在远程执行
rscript() {
  local i=$1 script=$2; shift 2
  local args="" a
  for a in "$@"; do args="$args $(printf '%q' "$a")"; done
  # shellcheck disable=SC2046
  ssh $(ssh_opts "$i") "$SSH_USER@${N_HOST[$i]}" "$(sudo_prefix) bash -s --$args" <"$script"
}

# rpush_dir <下标> <本地目录> <远程目录>：打包推送，覆盖同名文件（不删除目录，避免已挂载目录失效）
rpush_dir() {
  local i=$1 src=$2 dst=$3
  # shellcheck disable=SC2046
  COPYFILE_DISABLE=1 tar --no-xattrs -C "$src" -cf - . 2>/dev/null | ssh $(ssh_opts "$i") "$SSH_USER@${N_HOST[$i]}" \
    "$(sudo_prefix) bash -c 'mkdir -p $dst && tar -C $dst -xf - --no-same-owner'"
}

# rstdin <下标> <远程命令>：把本地 stdin 交给远程命令（用于 docker load）
rstdin() {
  local i=$1; shift
  # shellcheck disable=SC2046
  ssh $(ssh_opts "$i") "$SSH_USER@${N_HOST[$i]}" "$(sudo_prefix) $*"
}

compose() { local i=$1; shift; rsh "$i" "cd $BASE_DIR && docker compose $*"; }

# dexec <下标> <容器> <命令>：在容器内执行（bash -c）
dexec() { local i=$1 c=$2; shift 2; rsh "$i" "docker exec $c bash -c $(printf '%q' "$*")"; }

# ---------- 等待工具 ----------
# wait_for <超时秒> <描述> <函数及参数...>：每 3 秒重试，直到函数返回 0
wait_for() {
  local timeout=$1 desc=$2 t=0; shift 2
  while ! "$@" >/dev/null 2>&1; do
    t=$((t + 3))
    [ $t -ge "$timeout" ] && die "${desc}：${timeout} 秒内未就绪"
    sleep 3
  done
}

container_healthy() {
  local st
  st=$(rsh "$1" "docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' $2" 2>/dev/null) || return 1
  [ "$st" = healthy ] || [ "$st" = running ]
}

wait_healthy() {
  local i=$1 c=$2 timeout=${3:-300}
  wait_for "$timeout" "${N_HOST[$i]} 容器 $c" container_healthy "$i" "$c"
}

# 替换远程 .env 中的镜像（滚动升级用）
set_remote_image() {
  local i=$1 var=$2 image=$3
  rsh "$i" "sed -i 's#^$var=.*#$var=$image#' $BASE_DIR/.env && (docker image inspect $image >/dev/null 2>&1 || docker pull -q $image >/dev/null)"
}

# ---------- docker compose 公共头 ----------
# compose_header <项目名>
compose_header() {
  cat <<EOF
# 由 mq.sh 生成，镜像版本见同目录 .env；修改请改 conf 后 render → push → restart
name: $1

x-common: &common
  network_mode: host
  restart: always
  ulimits:
    nofile: { soft: 655350, hard: 655350 }
    nproc: { soft: 655350, hard: 655350 }
    memlock: { soft: -1, hard: -1 }
  logging:
    driver: json-file
    options: { max-size: "100m", max-file: "5" }

services:
EOF
}
