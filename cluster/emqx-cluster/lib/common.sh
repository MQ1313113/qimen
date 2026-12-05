#!/usr/bin/env bash
# 公共函数：日志、配置加载、节点清单解析与校验、凭据、SSH 封装、并发执行。
# 注意：控制机可能是 macOS 自带 bash 3.2，这里不使用关联数组、mapfile、wait -n 等 bash4 特性。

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
# N_IP: 集群内网 IP（节点名 emqx@IP、监听地址都用它）  N_SSH: SSH 地址  N_PORT: SSH 端口
# N_ROLES: emqx,lb  N_TYPE: core|replicant|-
N_IP=(); N_SSH=(); N_PORT=(); N_ROLES=(); N_TYPE=()
NODE_COUNT=0

load_config() {
  local conf=$1
  [ -f "$conf" ] || die "找不到配置文件 ${conf}（先 cp cluster.conf.example cluster.conf 并修改）"
  # shellcheck disable=SC1090
  . "$conf"
  : "${CLUSTER_NAME:=emqxcl}"
  : "${EMQX_IMAGE:=emqx/emqx:5.8.9}" "${HAPROXY_IMAGE:=haproxy:2.8-alpine}" "${BENCH_IMAGE:=emqx/emqtt-bench:latest}"
  : "${EMQX_LICENSE:=}" "${DOCKER_REPO:=https://download.docker.com}" "${REGISTRY_MIRROR:=}" "${OFFLINE_IMAGES_DIR:=}"
  : "${BASE_DIR:=/opt/emqxcluster}" "${DATA_DIR:=/data/emqx}"
  : "${SSH_USER:=root}" "${SSH_KEY:=}"
  : "${DASHBOARD_PASSWORD:=}" "${ERLANG_COOKIE:=}" "${HAPROXY_STATS_PASSWORD:=}"
  : "${MQTT_USERS:=}" "${ALLOW_ANONYMOUS:=no}" "${ALLOW_CIDR:=}"
  : "${TLS_CERT_DIR:=}" "${TLS_VERIFY_PEER:=no}"
  : "${MQTT_PORT:=1883}" "${MQTTS_PORT:=8883}" "${WS_PORT:=8083}" "${WSS_PORT:=8084}" "${DASHBOARD_PORT:=18083}"
  : "${LB_STATS_PORT:=8405}" "${DIST_PORT:=4370}" "${RPC_PORT:=5369}"
  : "${ENABLE_WS:=yes}" "${DIRECT_LISTENER:=yes}"
  : "${UPSTREAM_PORT_BASE:=20000}" "${UPSTREAM_POOL_SIZE:=}"
  : "${VIP:=}" "${VIP_IFACE:=eth0}" "${VIP_ROUTER_ID:=52}"
  : "${LB_IDLE_TIMEOUT:=10m}"
  : "${MAX_CONN_PER_NODE:=}" "${CONN_RATE_PER_NODE:=}"
  : "${MAX_PACKET_SIZE:=1MB}" "${SESSION_EXPIRY:=2h}" "${MAX_MQUEUE_LEN:=1000}" "${MAX_INFLIGHT:=32}"
  SSH_KEY=${SSH_KEY/#\~/$HOME}
  OUTPUT_DIR="$ROOT/output/$CLUSTER_NAME"
  SSH_CTL_DIR="/tmp/emqx-deploy-ssh-$(id -u)"
  mkdir -p "$SSH_CTL_DIR" && chmod 700 "$SSH_CTL_DIR"
  parse_nodes
}

parse_nodes() {
  local line
  N_IP=(); N_SSH=(); N_PORT=(); N_ROLES=(); N_TYPE=(); NODE_COUNT=0
  while IFS= read -r line; do
    line=${line%%#*}
    # shellcheck disable=SC2086
    set -- $line
    [ $# -eq 0 ] && continue
    [ $# -eq 5 ] || die "节点清单格式错误（需 5 列）：$line"
    N_IP[NODE_COUNT]=$1
    if [ "$2" = - ]; then N_SSH[NODE_COUNT]=$1; else N_SSH[NODE_COUNT]=$2; fi
    N_PORT[NODE_COUNT]=$3; N_ROLES[NODE_COUNT]=$4; N_TYPE[NODE_COUNT]=$5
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

idx_with_type() {
  local i out=""
  for i in $(idx_with_role emqx); do [ "${N_TYPE[$i]}" = "$1" ] && out="$out $i"; done
  echo "$out"
}

count_words() { echo $#; }
count_role() { # shellcheck disable=SC2046
  count_words $(idx_with_role "$1"); }
first_of() { echo "${1:-}"; }
first_core() { # shellcheck disable=SC2046
  first_of $(idx_with_type core); }
first_lb() { # shellcheck disable=SC2046
  first_of $(idx_with_role lb); }

# 所有节点 IP（空格分隔）
all_ips() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do out="$out ${N_IP[$i]}"; done; echo "$out"; }

is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_ipv4() { echo "$1" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; }
is_yes() { case "$1" in yes|y|true|1) return 0 ;; esac; return 1; }
tls_enabled() { [ -n "$TLS_CERT_DIR" ]; }

# 镜像 tag 是否需要 License（5.9 起 BSL，默认单节点）
image_needs_license() {
  local tag=${1##*:} major minor
  case "$tag" in
    latest|'') return 0 ;;
  esac
  major=$(echo "$tag" | sed -n 's/^\([0-9]*\)\..*/\1/p')
  minor=$(echo "$tag" | sed -n 's/^[0-9]*\.\([0-9]*\).*/\1/p')
  is_uint "$major" && is_uint "$minor" || return 0
  [ "$major" -gt 5 ] || { [ "$major" -eq 5 ] && [ "$minor" -ge 9 ]; }
}

check_image() {
  local img=$1
  case "${img##*:}" in latest|"$img") die "镜像 $img 必须写明版本号（如 emqx/emqx:5.8.9），不能用 latest" ;; esac
  if image_needs_license "$img" && [ -z "$EMQX_LICENSE" ]; then
    die "$img 属于 5.9+（BSL 许可），组集群必须配置 EMQX_LICENSE；免费集群请用 5.8.x"
  fi
}

check_secret() {
  local name=$1 val=$2 min=${3:-8}
  [ -n "$val" ] || die "$name 不能为空"
  printf '%s' "$val" | grep -Eq '^[A-Za-z0-9_@#%+=.,-]+$' || die "$name 只能包含字母数字和 _@#%+=.,-"
  [ ${#val} -ge "$min" ] || die "$name 至少 $min 位"
  case "$val" in ChangeMe_*) warn "$name 仍是示例密码，生产环境务必修改" ;; esac
}

port_list() {
  # 本集群用到的全部固定端口（不含端口池）
  echo "$MQTT_PORT $MQTTS_PORT $WS_PORT $WSS_PORT $DASHBOARD_PORT $LB_STATS_PORT $DIST_PORT $RPC_PORT"
}

validate_inventory() {
  local i j r errs=0
  for ((i = 0; i < NODE_COUNT; i++)); do
    for ((j = i + 1; j < NODE_COUNT; j++)); do
      [ "${N_IP[$i]}" = "${N_IP[$j]}" ] && { warn "主机 ${N_IP[$i]} 出现多次，同一主机只能写一行"; errs=1; }
    done
    is_ipv4 "${N_IP[$i]}" || { warn "${N_IP[$i]} 不是 IPv4 地址（EMQX 节点名与监听地址需要固定 IP）"; errs=1; }
    is_uint "${N_PORT[$i]}" || { warn "${N_IP[$i]} SSH 端口非法"; errs=1; }
    for r in ${N_ROLES[$i]//,/ }; do
      case $r in emqx|lb) ;; *) warn "${N_IP[$i]} 未知角色 $r"; errs=1 ;; esac
    done
    if has_role "$i" emqx; then
      case ${N_TYPE[$i]} in
        core) ;;
        replicant) [ -n "$EMQX_LICENSE" ] || { warn "${N_IP[$i]}：replicant 是企业版功能，需要 EMQX_LICENSE"; errs=1; } ;;
        *) warn "${N_IP[$i]} 是 emqx 节点，类型需为 core 或 replicant"; errs=1 ;;
      esac
    fi
    if has_role "$i" lb && has_role "$i" emqx && [ -z "$VIP" ]; then
      warn "${N_IP[$i]} 同时是 lb 和 emqx，必须配置 VIP（HAProxy 绑定 VIP，EMQX 绑定节点 IP，端口才不冲突）"; errs=1
    fi
  done
  [ $errs -eq 0 ] || die "节点清单校验失败"

  # 端口不能重复，也不能落在端口池范围里
  local p dup pool_end=$((UPSTREAM_PORT_BASE + 400))
  for p in $(port_list) "$UPSTREAM_PORT_BASE"; do is_uint "$p" || die "端口配置非法：$p"; done
  dup=$(port_list | tr ' ' '\n' | sort | uniq -d)
  [ -z "$dup" ] || die "端口重复：$dup"
  for p in $(port_list); do
    [ "$p" -ge "$UPSTREAM_PORT_BASE" ] && [ "$p" -lt "$pool_end" ] \
      && die "端口 $p 落在端口池 $UPSTREAM_PORT_BASE-$((pool_end - 1)) 内，请调整 UPSTREAM_PORT_BASE"
  done
  [ "$UPSTREAM_PORT_BASE" -ge 1024 ] && [ "$pool_end" -le 65535 ] || die "UPSTREAM_PORT_BASE 需在 1024-65135 之间"
  if [ -n "$UPSTREAM_POOL_SIZE" ]; then
    is_uint "$UPSTREAM_POOL_SIZE" && [ "$UPSTREAM_POOL_SIZE" -ge 1 ] && [ "$UPSTREAM_POOL_SIZE" -le 64 ] \
      || die "UPSTREAM_POOL_SIZE 需在 1-64 之间"
  fi

  # emqx 节点
  local ecount ccount lcount
  ecount=$(count_role emqx)
  ccount=$(count_words $(idx_with_type core))
  [ "$ecount" -ge 1 ] || die "至少需要 1 个 emqx 节点"
  [ "$ccount" -ge 1 ] || die "至少需要 1 个 core 节点"
  [ "$ecount" -ge 2 ] || warn "只有 1 个 emqx 节点，不具备高可用，生产建议 3 个"
  if [ -z "$EMQX_LICENSE" ] && [ "$ccount" -gt 3 ]; then
    warn "开源版官方建议 core 节点不超过 3 个（core 之间全量复制，节点越多写入越慢）"
  fi
  check_image "$EMQX_IMAGE"

  # lb 节点
  lcount=$(count_role lb)
  [ "$lcount" -ge 1 ] || warn "没有 lb 节点，客户端需自行连接各 EMQX 节点（或使用云 SLB）"
  [ "$lcount" -eq 1 ] && warn "只有 1 个 lb，入口存在单点，建议 2 台 + VIP"
  if [ -n "$VIP" ]; then
    is_ipv4 "$VIP" || die "VIP 不是 IPv4 地址：$VIP"
    [ "$lcount" -eq 2 ] || die "启用 VIP 时需要恰好 2 个 lb 节点（当前 ${lcount}）"
  fi
  if [ "$lcount" -eq 0 ] && ! is_yes "$DIRECT_LISTENER"; then
    die "没有 lb 节点时 DIRECT_LISTENER 必须为 yes，否则客户端无法接入"
  fi

  # TLS
  if tls_enabled; then
    [ -f "$TLS_CERT_DIR/cert.pem" ] && [ -f "$TLS_CERT_DIR/key.pem" ] \
      || die "TLS_CERT_DIR=$TLS_CERT_DIR 下需要 cert.pem 和 key.pem"
    if is_yes "$TLS_VERIFY_PEER"; then
      [ -f "$TLS_CERT_DIR/cacert.pem" ] || die "TLS_VERIFY_PEER=yes 时需要 $TLS_CERT_DIR/cacert.pem"
    fi
  fi

  # MQTT 账号：user:password[:super]
  local u name pw
  for u in $MQTT_USERS; do
    name=${u%%:*}; pw=${u#*:}; pw=${pw%:super}
    [ "$name" != "$u" ] || die "MQTT_USERS 格式应为 用户名:密码[:super]，当前：$u"
    printf '%s' "$name" | grep -Eq '^[A-Za-z0-9_.-]+$' || die "MQTT 用户名只能包含字母数字和 _.-：$name"
    check_secret "MQTT 用户 $name 的密码" "$pw"
  done
  case "$ALLOW_ANONYMOUS" in yes|no) ;; *) die "ALLOW_ANONYMOUS 只能是 yes 或 no" ;; esac
}

# ---------- 凭据：配置里没写就生成一次并持久化，之后重复执行保持不变 ----------
# tr 被 head 截断时会收到 SIGPIPE，在 pipefail 下需要忽略
gen_secret() { (LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom 2>/dev/null || true) | head -c "${1:-24}"; }

ensure_credentials() {
  local f="$OUTPUT_DIR/credentials" v
  mkdir -p "$OUTPUT_DIR" && chmod 700 "$OUTPUT_DIR"
  for v in DASHBOARD_PASSWORD ERLANG_COOKIE HAPROXY_STATS_PASSWORD API_KEY API_SECRET VRRP_PASS; do
    eval "[ -n \"\${$v:-}\" ]" && continue
    if [ -f "$f" ] && grep -q "^$v=" "$f"; then
      eval "$v=\$(sed -n 's/^$v=//p' \"\$f\")"
    else
      case $v in
        API_KEY) API_KEY="deploy$(gen_secret 10)" ;;
        VRRP_PASS) VRRP_PASS=$(gen_secret 8) ;;
        ERLANG_COOKIE) ERLANG_COOKIE=$(gen_secret 32) ;;
        *) eval "$v=\$(gen_secret 24)" ;;
      esac
      log "已自动生成 ${v}，保存在 $f"
    fi
  done
  check_secret DASHBOARD_PASSWORD "$DASHBOARD_PASSWORD"
  check_secret ERLANG_COOKIE "$ERLANG_COOKIE" 16
  check_secret HAPROXY_STATS_PASSWORD "$HAPROXY_STATS_PASSWORD"
  ( umask 077
    for v in DASHBOARD_PASSWORD ERLANG_COOKIE HAPROXY_STATS_PASSWORD API_KEY API_SECRET VRRP_PASS; do
      eval "printf '%s=%s\n' $v \"\$$v\""
    done >"$f" )
}

# ---------- SSH ----------
ssh_opts() {
  # $1 = 下标
  local o="-o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o ServerAliveInterval=15"
  o="$o -o ControlMaster=auto -o ControlPath=$SSH_CTL_DIR/%C -o ControlPersist=120"
  [ -n "$SSH_KEY" ] && [ -f "$SSH_KEY" ] && o="$o -i $SSH_KEY"
  echo "$o -p ${N_PORT[$1]}"
}

sudo_prefix() { [ "$SSH_USER" = "root" ] && echo "" || echo "sudo -n"; }

# rsh <下标> <命令>：在远程以 root 权限执行（stdin 透传）
rsh() {
  local i=$1; shift
  # shellcheck disable=SC2046
  ssh $(ssh_opts "$i") "$SSH_USER@${N_SSH[$i]}" "$(sudo_prefix) bash -c $(printf '%q' "$*")"
}

# rscript <下标> <本地脚本> [参数...]：把本地脚本通过 stdin 在远程执行
rscript() {
  local i=$1 script=$2; shift 2
  local args="" a
  for a in "$@"; do args="$args $(printf '%q' "$a")"; done
  # shellcheck disable=SC2046
  ssh $(ssh_opts "$i") "$SSH_USER@${N_SSH[$i]}" "$(sudo_prefix) bash -s --$args" <"$script"
}

# rpush_dir <下标> <本地目录> <远程目录>：打包推送（覆盖同名文件）
rpush_dir() {
  local i=$1 src=$2 dst=$3
  # shellcheck disable=SC2046
  COPYFILE_DISABLE=1 tar -C "$src" -cf - . | ssh $(ssh_opts "$i") "$SSH_USER@${N_SSH[$i]}" \
    "$(sudo_prefix) bash -c 'mkdir -p $dst && tar -C $dst -xf - --no-same-owner'"
}

# rstream <下标> <本地文件> <远程命令>：本地文件作为远程命令的 stdin（用于 docker load）
rstream() {
  local i=$1 src=$2; shift 2
  # shellcheck disable=SC2046
  ssh $(ssh_opts "$i") "$SSH_USER@${N_SSH[$i]}" "$(sudo_prefix) bash -c $(printf '%q' "$*")" <"$src"
}

# ---------- 并发执行 ----------
# for_each_node <函数名> <下标...>：每个节点并发执行，输出按节点分段打印，任一失败则返回 1
# 注意：调用方通常写成 `for_each_node 函数 ... || die`。写在 || 左边时 bash 会在整条调用链上忽略 set -e
# （下面内层的 set -e 也不起作用），所以被调用的函数必须自己对每一步写 `|| return 1`，不能指望 set -e 兜底。
for_each_node() {
  local fn=$1; shift
  local tmp i rc=0 failed="" pids="" p code
  tmp=$(mktemp -d)
  for i in "$@"; do
    # 内层 set -e：仅在调用方没有用 || / && / if 包住本函数时才生效；外层 set +e：保证能记录退出码
    ( set +e; ( set -e; "$fn" "$i" ) >"$tmp/$i.log" 2>&1; echo $? >"$tmp/$i.rc" ) &
    pids="$pids $!"
  done
  for p in $pids; do wait "$p" || true; done
  for i in "$@"; do
    code=$(cat "$tmp/$i.rc" 2>/dev/null || echo 255)
    if [ "$code" = 0 ]; then ok "[${N_IP[$i]}] 完成"; else warn "[${N_IP[$i]}] 失败 (exit=$code)"; failed="$failed ${N_IP[$i]}"; rc=1; fi
    sed "s/^/    [${N_IP[$i]}] /" "$tmp/$i.log"
  done
  rm -rf "$tmp"
  [ $rc -eq 0 ] || warn "失败的节点:$failed"
  return $rc
}

# ---------- EMQX 管理接口 ----------
# 转义成 curl 配置文件里的双引号字符串
curl_cfg_escape() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'; }

# emqx_api <下标> <METHOD> <路径> [JSON]：在节点容器内调用 REST API，凭据与请求体走 stdin
# 输出：响应体，最后一行为 HTTP 状态码
emqx_api() {
  local i=$1 m=$2 p=$3 body=${4:-} cfg
  cfg="user = \"$API_KEY:$API_SECRET\""
  if [ -n "$body" ]; then
    cfg="$cfg
header = \"Content-Type: application/json\"
data-binary = \"$(curl_cfg_escape "$body")\""
  fi
  rsh "$i" "docker exec -i emqx curl -sS -m 15 -K - -X $m -w '\n%{http_code}' 'http://${N_IP[$i]}:$DASHBOARD_PORT/api/v5$p'" <<<"$cfg"
}

api_code() { printf '%s\n' "$1" | tail -n 1; }
api_body() { printf '%s\n' "$1" | sed '$d'; }
