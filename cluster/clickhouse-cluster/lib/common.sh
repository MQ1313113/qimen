#!/usr/bin/env bash
# 公共函数：日志、配置加载、节点清单解析与校验、SSH 封装。
# 注意：控制机可能是 macOS 自带 bash 3.2，这里不使用关联数组等 bash4 特性。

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

# ---------- 节点清单（并行数组，下标一致） ----------
N_HOST=(); N_PORT=(); N_ROLES=(); N_SHARD=(); N_REPLICA=(); N_KID=()
NODE_COUNT=0

load_config() {
  local conf=$1
  [ -f "$conf" ] || die "找不到配置文件 ${conf}（先 cp cluster.conf.example cluster.conf 并修改）"
  # shellcheck disable=SC1090
  . "$conf"
  SSH_KEY=${SSH_KEY/#\~/$HOME}
  : "${VRRP_PASS:=}" "${VIP_IFACE:=}"   # VRRP_PASS 是后加的可选项，旧的 cluster.conf 里没有；VIP_IFACE 只在启用 VIP 时才需要
  parse_nodes
}

parse_nodes() {
  local line host port roles shard replica kid
  N_HOST=(); N_PORT=(); N_ROLES=(); N_SHARD=(); N_REPLICA=(); N_KID=()
  while IFS= read -r line; do
    line=${line%%#*}
    # shellcheck disable=SC2086
    set -- $line
    [ $# -eq 0 ] && continue
    [ $# -eq 6 ] || die "节点清单格式错误（需 6 列）：$line"
    host=$1 port=$2 roles=$3 shard=$4 replica=$5 kid=$6
    N_HOST[NODE_COUNT]=$host; N_PORT[NODE_COUNT]=$port; N_ROLES[NODE_COUNT]=$roles
    N_SHARD[NODE_COUNT]=$shard; N_REPLICA[NODE_COUNT]=$replica; N_KID[NODE_COUNT]=$kid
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

# 分片号列表（去重、排序）
shard_list() {
  local i
  for i in $(idx_with_role ch); do echo "${N_SHARD[$i]}"; done | sort -n | uniq
}

is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }

check_secret() {
  local name=$1 val=$2
  [ -n "$val" ] || die "$name 不能为空"
  case "$val" in *[[:space:]\<\>\&\"\']*) die "$name 不能包含空白或 < > & \" ' 字符" ;; esac
  case "$val" in ChangeMe_*) warn "$name 仍是示例密码，生产环境务必修改" ;; esac
}

VALIDATED=0
validate_inventory() {
  [ "$VALIDATED" = 1 ] && return 0
  local i j roles r errs=0
  for ((i = 0; i < NODE_COUNT; i++)); do
    for ((j = i + 1; j < NODE_COUNT; j++)); do
      [ "${N_HOST[$i]}" = "${N_HOST[$j]}" ] && { warn "主机 ${N_HOST[$i]} 出现多次，同一主机只能写一行"; errs=1; }
    done
    is_uint "${N_PORT[$i]}" || { warn "${N_HOST[$i]} SSH 端口非法"; errs=1; }
    roles=${N_ROLES[$i]//,/ }
    for r in $roles; do
      case $r in ch|keeper|proxy) ;; *) warn "${N_HOST[$i]} 未知角色 $r"; errs=1 ;; esac
    done
    if has_role "$i" ch; then
      is_uint "${N_SHARD[$i]}" && is_uint "${N_REPLICA[$i]}" \
        || { warn "${N_HOST[$i]} 是 ch 节点，分片号/副本号必须是数字"; errs=1; }
    fi
    if has_role "$i" keeper; then
      is_uint "${N_KID[$i]}" || { warn "${N_HOST[$i]} 是 keeper 节点，keeper_id 必须是数字"; errs=1; }
    fi
    if has_role "$i" proxy && has_role "$i" ch; then
      if [ "$PROXY_HTTP_PORT" = "$CH_HTTP_PORT" ] || [ "$PROXY_TCP_PORT" = "$CH_TCP_PORT" ]; then
        warn "${N_HOST[$i]} 同时是 proxy 和 ch，PROXY_*_PORT 不能与 CH_*_PORT 相同"; errs=1
      fi
    fi
  done
  [ $errs -eq 0 ] || die "节点清单校验失败"

  # keeper：数量奇数、id 唯一
  local kcount kids
  kcount=$(count_role keeper)
  [ "$kcount" -ge 1 ] || die "至少需要 1 个 keeper 节点（高可用需 3 个）"
  [ $((kcount % 2)) -eq 1 ] || die "keeper 节点数必须为奇数（当前 ${kcount}）"
  [ "$kcount" -ge 3 ] || warn "只有 $kcount 个 keeper，协调服务不具备高可用，生产建议 3 个"
  kids=$(for i in $(idx_with_role keeper); do echo "${N_KID[$i]}"; done | sort | uniq -d)
  [ -z "$kids" ] || die "keeper_id 重复：$kids"

  # ch：分片连续、副本号唯一、每片副本数一致
  [ "$(count_role ch)" -ge 1 ] || die "至少需要 1 个 ch 节点"
  local s expect=1 rc first_rc="" reps dup
  for s in $(shard_list); do
    [ "$s" = "$expect" ] || die "分片号需从 1 开始连续编号（缺少分片 ${expect}）"
    expect=$((expect + 1))
    reps=$(for i in $(idx_with_role ch); do [ "${N_SHARD[$i]}" = "$s" ] || continue; echo "${N_REPLICA[$i]}"; done)
    dup=$(echo "$reps" | sort | uniq -d)
    [ -z "$dup" ] || die "分片 $s 副本号重复：$dup"
    rc=$(echo "$reps" | wc -l | tr -d ' ')
    [ -z "$first_rc" ] && first_rc=$rc
    [ "$rc" = "$first_rc" ] || die "各分片副本数不一致（分片 $s 有 $rc 个，分片 1 有 $first_rc 个）"
  done
  [ "$first_rc" -ge 2 ] || warn "每个分片只有 1 个副本，数据节点不具备高可用"

  local pcount
  pcount=$(count_role proxy)
  [ "$pcount" -ge 1 ] || warn "没有 proxy 节点，客户端需自行连接各 ClickHouse 节点"
  if [ -n "$VIP" ] && [ "$pcount" -ne 2 ]; then
    die "启用 VIP 时需要恰好 2 个 proxy 节点（当前 ${pcount}）"
  fi
  if [ -n "$VIP" ]; then
    [ -n "$VIP_IFACE" ] || die "启用 VIP 时必须填写 VIP_IFACE（VIP 绑定的网卡名）"
    case "${VRRP_PASS:-}" in
      *[!A-Za-z0-9_]*) die "VRRP_PASS 只能包含字母、数字和下划线" ;;
    esac
    [ "${#VRRP_PASS}" -le 8 ] || die "VRRP_PASS 最多 8 位（keepalived 只取前 8 位）"
  fi
  [ "$pcount" -eq 1 ] && warn "只有 1 个 proxy，入口存在单点，建议 2 台 + VIP"

  check_secret DEFAULT_PASSWORD "$DEFAULT_PASSWORD"
  check_secret APP_PASSWORD "$APP_PASSWORD"
  check_secret RO_PASSWORD "$RO_PASSWORD"
  check_secret INTERSERVER_PASSWORD "$INTERSERVER_PASSWORD"
  check_secret CLUSTER_SECRET "$CLUSTER_SECRET"
  check_secret HAPROXY_STATS_PASSWORD "$HAPROXY_STATS_PASSWORD"
  VALIDATED=1
}

# ---------- SSH ----------
ssh_opts() {
  # $1 = 下标
  local o="-o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o ServerAliveInterval=15"
  [ -n "$SSH_KEY" ] && [ -f "$SSH_KEY" ] && o="$o -i $SSH_KEY"
  echo "$o -p ${N_PORT[$1]}"
}

sudo_prefix() { [ "$SSH_USER" = "root" ] && echo "" || echo "sudo"; }

# rsh <下标> <命令>：在远程以 root 权限执行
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
  ssh $(ssh_opts "$i") "$SSH_USER@${N_HOST[$i]}" "$(sudo_prefix) bash -s --$args" < "$script"
}

# rpush_dir <下标> <本地目录> <远程目录>：打包推送并覆盖
rpush_dir() {
  local i=$1 src=$2 dst=$3
  # shellcheck disable=SC2046
  COPYFILE_DISABLE=1 tar --no-xattrs -C "$src" -cf - . | ssh $(ssh_opts "$i") "$SSH_USER@${N_HOST[$i]}" \
    "$(sudo_prefix) bash -c 'mkdir -p $dst && tar -C $dst -xf - --no-same-owner'"
}

# rpush_file <下标> <本地文件> <远程路径>
rpush_file() {
  local i=$1 src=$2 dst=$3
  # shellcheck disable=SC2046
  ssh $(ssh_opts "$i") "$SSH_USER@${N_HOST[$i]}" "$(sudo_prefix) bash -c 'cat > $dst'" < "$src"
}

# ch_query <下标> <SQL>：在节点的 ClickHouse 容器内以 default 用户执行（凭据来自容器内 client 配置）
ch_query() {
  local i=$1; shift
  rsh "$i" "docker exec -i ch-server clickhouse-client --multiquery" <<<"$*"
}

sha256_hex() {
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$1" | sha256sum | awk '{print $1}'
  else
    printf '%s' "$1" | shasum -a 256 | awk '{print $1}'
  fi
}
