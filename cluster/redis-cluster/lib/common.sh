# shellcheck shell=bash
# 通用函数：日志、配置加载、SSH 封装、并发执行。
# 控制机可能是 macOS 自带的 bash 3.2，这里不使用关联数组、mapfile、wait -n 等 bash4 特性。

if [[ -t 1 ]]; then
  C_RED=$'\033[31m'; C_GRN=$'\033[32m'; C_YLW=$'\033[33m'; C_BLU=$'\033[36m'; C_RST=$'\033[0m'
else
  C_RED=''; C_GRN=''; C_YLW=''; C_BLU=''; C_RST=''
fi

_ts()  { date '+%H:%M:%S'; }
info() { printf '%s %s[INFO]%s %s\n' "$(_ts)" "$C_BLU" "$C_RST" "$*"; }
ok()   { printf '%s %s[ OK ]%s %s\n' "$(_ts)" "$C_GRN" "$C_RST" "$*"; }
warn() { printf '%s %s[WARN]%s %s\n' "$(_ts)" "$C_YLW" "$C_RST" "$*" >&2; }
err()  { printf '%s %s[FAIL]%s %s\n' "$(_ts)" "$C_RED" "$C_RST" "$*" >&2; }
DIED=""
die()  { err "$*"; DIED=1; exit 1; }

# set -e 触发的退出默认没有任何提示：ERR trap 只记录最后失败的命令（在 $(...) 子 shell 里记录不影响主进程），
# 被 if / || / && 正常处理的失败虽然也会触发 ERR，但不会走到退出，所以不会打印；
# 只有既没经过 die、也不是正常结束的非零退出，才在 _on_exit 里补报「意外退出」。
_on_exit() {
  local rc=$?
  if [[ $rc -ne 0 && -z "$DIED" && -n "${ERR_INFO:-}" ]]; then
    err "意外退出（${ERR_INFO}，退出码 ${rc}）"
  fi
  exit "$rc"
}
install_err_trap() {
  set -E
  trap 'ERR_INFO="${FUNCNAME[0]:-main}: $BASH_COMMAND"' ERR
  trap _on_exit EXIT
}

confirm() {
  # confirm "提示" 期望输入的词
  local prompt=$1 expect=${2:-yes} ans
  [[ "${ASSUME_YES:-0}" == 1 ]] && return 0
  read -r -p "$prompt [输入 $expect 确认]: " ans
  [[ "$ans" == "$expect" ]]
}

# ---------------------------------------------------------------- 配置

load_config() {
  local cfg=$1
  [[ -f "$cfg" ]] || die "配置文件不存在: $cfg （cp cluster.conf.example cluster.conf 后修改）"
  # shellcheck source=/dev/null
  source "$cfg"

  : "${CLUSTER_NAME:=redis-cluster}"
  : "${SSH_USER:=root}" "${SSH_PORT:=22}" "${SSH_KEY:=}"
  : "${MASTERS:=3}" "${REPLICAS_PER_MASTER:=1}" "${BASE_PORT:=7000}"
  : "${REDIS_IMAGE:=redis:7.4}" "${IMAGE_TAR:=}" "${REDIS_UID:=999}"
  : "${REDIS_PASSWORD:=}"
  : "${MAXMEMORY_PER_NODE:=}" "${MEM_RATIO:=0.6}" "${MEM_LIMIT_FACTOR:=1.5}"
  : "${MAXMEMORY_POLICY:=allkeys-lru}"
  : "${PERSISTENCE:=both}" "${IO_THREADS:=}" "${MAXCLIENTS:=50000}"
  : "${DISABLE_COMMANDS:=FLUSHALL FLUSHDB KEYS}"
  : "${DATA_DIR:=/data/redis-cluster}"
  : "${TZ_NAME:=Asia/Shanghai}"
  : "${INSTALL_DOCKER:=yes}" "${DOCKER_REPO:=https://download.docker.com}" "${REGISTRY_MIRROR:=}"
  : "${OS_TUNE:=yes}" "${FIREWALL_MANAGE:=yes}" "${ALLOW_CIDR:=}"
  : "${OUTPUT_DIR:=$ROOT_DIR/output/$CLUSTER_NAME}"

  [[ -n "${HOSTS+x}" ]] && [[ ${#HOSTS[@]} -gt 0 ]] || die "HOSTS 未配置"
  if [[ -n "${SSH_HOSTS+x}" && ${#SSH_HOSTS[@]} -gt 0 ]]; then
    [[ ${#SSH_HOSTS[@]} -eq ${#HOSTS[@]} ]] || die "SSH_HOSTS 数量必须与 HOSTS 一致"
  else
    SSH_HOSTS=("${HOSTS[@]}")
  fi

  [[ "$MASTERS" =~ ^[0-9]+$ && "$MASTERS" -ge 3 ]] || die "MASTERS 至少为 3（故障转移需要过半主节点投票）"
  [[ "$REPLICAS_PER_MASTER" =~ ^[0-9]+$ ]] || die "REPLICAS_PER_MASTER 必须是非负整数"
  [[ "$REPLICAS_PER_MASTER" -ge 1 ]] || warn "REPLICAS_PER_MASTER=0：没有从节点，不具备高可用"
  [[ "$BASE_PORT" =~ ^[0-9]+$ && "$BASE_PORT" -ge 1024 ]] || die "BASE_PORT 非法"
  [[ "$DATA_DIR" == /?* && "$DATA_DIR" != *" "* && "${DATA_DIR%/}" != "" ]] || die "DATA_DIR 必须是绝对路径且不能是 / 或含空格"
  DATA_DIR=${DATA_DIR%/}
  case "$PERSISTENCE" in aof|rdb|both|none) ;; *) die "PERSISTENCE 只能是 aof|rdb|both|none";; esac
  case "$MAXMEMORY_POLICY" in
    noeviction|allkeys-lru|allkeys-lfu|allkeys-random|volatile-lru|volatile-lfu|volatile-random|volatile-ttl) ;;
    *) die "MAXMEMORY_POLICY 非法: $MAXMEMORY_POLICY";;
  esac
  if [[ -n "$REDIS_PASSWORD" ]]; then
    [[ "$REDIS_PASSWORD" =~ ^[A-Za-z0-9_@#%+=.,:-]{12,}$ ]] \
      || die "REDIS_PASSWORD 至少 12 位，只能包含字母数字和 _@#%+=.,:-"
  fi

  mkdir -p "$OUTPUT_DIR/conf"
  chmod 700 "$OUTPUT_DIR"
  SSH_CTL_DIR="/tmp/redis-deploy-ssh-$(id -u)"
  mkdir -p "$SSH_CTL_DIR" && chmod 700 "$SSH_CTL_DIR"
}

# 密码：配置里没写就生成一次并持久化，之后重复执行保持不变
ensure_password() {
  local f="$OUTPUT_DIR/credentials"
  if [[ -n "$REDIS_PASSWORD" ]]; then
    :
  elif [[ -f "$f" ]]; then
    REDIS_PASSWORD=$(sed -n 's/^REDIS_PASSWORD=//p' "$f")
  else
    # head 提前关闭管道会让 tr 收到 SIGPIPE，pipefail 下需屏蔽
    REDIS_PASSWORD=$(LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom 2>/dev/null | head -c 32 || true)
    [[ ${#REDIS_PASSWORD} -eq 32 ]] || die "生成密码失败"
    info "已自动生成 Redis 密码，保存在 $f"
  fi
  ( umask 077; printf 'REDIS_PASSWORD=%s\n' "$REDIS_PASSWORD" >"$f" )
}

# ---------------------------------------------------------------- 主机索引

host_idx() {
  # 由集群 IP 找到 HOSTS 下标
  local i
  for i in "${!HOSTS[@]}"; do [[ "${HOSTS[$i]}" == "$1" ]] && { echo "$i"; return 0; }; done
  return 1
}
ssh_addr() { local i; i=$(host_idx "$1") || die "未知主机 $1"; echo "${SSH_HOSTS[$i]}"; }

# ---------------------------------------------------------------- SSH

_ssh_opts() {
  SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new
            -o ServerAliveInterval=30 -o ServerAliveCountMax=3
            -o ControlMaster=auto -o "ControlPath=$SSH_CTL_DIR/%C" -o ControlPersist=120
            -p "$SSH_PORT")
  if [[ -n "$SSH_KEY" ]]; then SSH_OPTS+=(-i "${SSH_KEY/#\~/$HOME}"); fi
}

_sudo() { [[ "$SSH_USER" == root ]] && echo "" || echo "sudo -n"; }

# remote <集群IP> <脚本文本>：以 root 在远端 bash 中执行，脚本通过 stdin 传入（不出现在进程列表中）
remote() {
  local host=$1 script=$2 addr
  addr=$(ssh_addr "$host")
  _ssh_opts
  # shellcheck disable=SC2029
  ssh "${SSH_OPTS[@]}" "$SSH_USER@$addr" "$(_sudo) bash -s" <<<"set -euo pipefail
$script"
}

# upload <集群IP> <本地文件> <远端路径> [权限] [属主]
upload() {
  local host=$1 src=$2 dst=$3 mode=${4:-644} owner=${5:-root:root} addr s
  addr=$(ssh_addr "$host")
  s=$(_sudo)
  _ssh_opts
  # shellcheck disable=SC2029
  ssh "${SSH_OPTS[@]}" "$SSH_USER@$addr" \
    "$s mkdir -p '$(dirname "$dst")' && $s sh -c 'umask 077; cat > \"$dst.tmp\"' && $s chmod $mode '$dst.tmp' && $s chown $owner '$dst.tmp' && $s mv -f '$dst.tmp' '$dst'" <"$src"
}

# stream_to <集群IP> <本地文件> <远端命令>：把本地文件作为远端命令的 stdin（用于 docker load）
stream_to() {
  local host=$1 src=$2 cmd=$3 addr
  addr=$(ssh_addr "$host")
  _ssh_opts
  # shellcheck disable=SC2029
  ssh "${SSH_OPTS[@]}" "$SSH_USER@$addr" "$(_sudo) $cmd" <"$src"
}

# ---------------------------------------------------------------- 并发执行

# for_each_host <函数名> <host...>：每台主机并发执行函数，输出按主机分段打印，任一失败则返回 1
for_each_host() {
  local fn=$1; shift
  local tmp h i rc=0 failed=()
  local pids=()
  tmp=$(mktemp -d)
  for h in "$@"; do
    # 内层子 shell 开 errexit：函数中任一命令失败即终止该主机的执行
    ( set +e; ( set -e; trap - ERR; "$fn" "$h" ) >"$tmp/$h.log" 2>&1; echo $? >"$tmp/$h.rc" ) &
    pids+=($!)
  done
  for i in "${!pids[@]}"; do wait "${pids[$i]}" || true; done
  for h in "$@"; do
    local code; code=$(cat "$tmp/$h.rc" 2>/dev/null || echo 255)
    if [[ "$code" == 0 ]]; then
      ok "[$h] 完成"
    else
      err "[$h] 失败 (exit=$code)"; failed+=("$h"); rc=1
    fi
    sed "s/^/    [$h] /" "$tmp/$h.log"
  done
  rm -rf "$tmp"
  [[ $rc == 0 ]] || err "失败的主机: ${failed[*]}"
  return $rc
}

# 单位换算：4gb / 4096mb / 4g / 4096m -> MB
to_mb() {
  local v; v=$(printf '%s' "$1" | tr 'A-Z' 'a-z')
  case "$v" in
    *gb|*g) v=${v%b}; echo $(( ${v%g} * 1024 ));;
    *mb|*m) v=${v%b}; echo $(( ${v%m} ));;
    *) die "无法识别的内存大小: $1（示例 4gb / 512mb）";;
  esac
}
