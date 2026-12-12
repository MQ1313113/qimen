#!/usr/bin/env bash
# 在任意一台节点上执行（只读）：按引擎送来的节点清单和参数检查拓扑。和原来 cluster.conf 的 validate_inventory 同一套规则。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
errs=0
bad() { echo "$*" >&2; errs=1; }
warn() { echo "[WARN] $*" >&2; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_ipv4() { echo "$1" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }

# ---- 节点清单（每行「内网IP SSH端口 角色 类型」；类型没填按 core）----
N_IP=(); N_ROLES=(); N_TYPE=(); NODE_COUNT=0
while read -r ip _ roles type _; do
  [ -n "${ip:-}" ] || continue
  N_IP[NODE_COUNT]=$ip; N_ROLES[NODE_COUNT]=$roles
  if [ "${type:--}" = - ]; then N_TYPE[NODE_COUNT]=core; else N_TYPE[NODE_COUNT]=$type; fi
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
# 种子节点：清单里第一个 core。集群从它开始组建，初始化账号、冒烟测试也只在它上面做
seed_ip() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" emqx && [ "${N_TYPE[$i]}" = core ]; then echo "${N_IP[$i]}"; return 0; fi; done; }
emqx_ips() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" emqx; then echo "${N_IP[$i]}"; fi; done; }
lb_ips() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" lb; then echo "${N_IP[$i]}"; fi; done; }
[ "$NODE_COUNT" -gt 0 ] || die "节点清单为空"

# 镜像 tag 是否需要 License（5.9 起 BSL，默认单节点）
image_needs_license() {
  local tag=${1##*:} major minor
  case "$tag" in latest|'') return 0 ;; esac
  major=$(echo "$tag" | sed -n 's/^\([0-9]*\)\..*/\1/p')
  minor=$(echo "$tag" | sed -n 's/^[0-9]*\.\([0-9]*\).*/\1/p')
  is_uint "$major" && is_uint "$minor" || return 0
  [ "$major" -gt 5 ] || { [ "$major" -eq 5 ] && [ "$minor" -ge 9 ]; }
}
check_secret() { # <给人看的名字> <值> [最短位数]
  local name=$1 val=$2 min=${3:-6}
  [ -n "$val" ] || { bad "${name}不能为空"; return 0; }
  printf '%s' "$val" | grep -Eq '^[A-Za-z0-9_@#%+=.,-]+$' || bad "${name}只能包含字母数字和 _@#%+=.,-"
  [ ${#val} -ge "$min" ] || bad "${name}至少 ${min} 位"
}

# ---------- 每台节点 ----------
ecount=0 ccount=0 lcount=0
for ((i = 0; i < NODE_COUNT; i++)); do
  h=${N_IP[$i]}
  is_ipv4 "$h" || bad "$h 不是 IPv4 地址：EMQX 的节点名和监听地址都要用节点自己的内网 IP（经公网连接的，在「集群内地址」里填内网 IP）"
  for r in ${N_ROLES[$i]//,/ }; do
    case $r in emqx|lb) ;; *) bad "${h}：未知角色 $r" ;; esac
  done
  if has_role "$i" emqx; then
    ecount=$((ecount + 1))
    case ${N_TYPE[$i]} in
      core) ccount=$((ccount + 1)) ;;
      replicant) [ -n "${EMQX_LICENSE:-}" ] || bad "${h}：replicant 是企业版功能，需要填写 License" ;;
      *) bad "${h}：类型只能是 core 或 replicant（不填 = core）" ;;
    esac
  fi
  if has_role "$i" lb; then
    lcount=$((lcount + 1))
    if has_role "$i" emqx && [ -z "${VIP:-}" ]; then
      bad "$h 同时是入口节点和 EMQX 节点，必须配置 VIP（HAProxy 绑定 VIP，EMQX 绑定节点 IP，端口才不冲突）"
    fi
  fi
done

# ---------- TLS：证书和私钥要一起选 ----------
if [ -n "${TLS_CERT:-}" ] && [ -z "${TLS_KEY:-}" ]; then bad "选了 TLS 证书却没有选私钥：两样要一起选"; fi
if [ -z "${TLS_CERT:-}" ] && { [ -n "${TLS_KEY:-}" ] || [ -n "${TLS_CA:-}" ]; }; then bad "选了私钥或 CA 证书，却没有选 TLS 证书"; fi
if is_yes "${TLS_VERIFY_PEER:-false}"; then
  [ -n "${TLS_CERT:-}" ] || bad "打开了「要求客户端证书」，但没有选 TLS 证书"
  [ -n "${TLS_CA:-}" ] || bad "打开了「要求客户端证书」，就必须选 CA 证书"
fi

# ---------- 端口：不能重复，也不能落在端口池里 ----------
base=${UPSTREAM_PORT_BASE:-20000}
ports="${MQTT_PORT:-} ${MQTTS_PORT:-8883} ${WS_PORT:-} ${WSS_PORT:-8084} ${DASHBOARD_PORT:-} ${LB_STATS_PORT:-} ${DIST_PORT:-} ${RPC_PORT:-}"
for p in $ports "$base"; do is_uint "$p" || bad "端口配置非法：$p"; done
if [ $errs -eq 0 ]; then
  pool_end=$((base + 400))
  dup=$(echo $ports | tr ' ' '\n' | sort | uniq -d | tr '\n' ' ')
  [ -z "${dup// /}" ] || bad "端口重复：${dup}（MQTT TLS 和 WebSocket TLS 的端口没开 TLS 时也留着，不能占用）"
  for p in $ports; do
    if [ "$p" -ge "$base" ] && [ "$p" -lt "$pool_end" ]; then bad "端口 $p 落在端口池 $base-$((pool_end - 1)) 内，请调整「内部端口池起点」"; fi
  done
  { [ "$base" -ge 1024 ] && [ "$pool_end" -le 65535 ]; } || bad "「内部端口池起点」需在 1024-65135 之间"
fi
if [ -n "${UPSTREAM_POOL_SIZE:-}" ]; then
  { is_uint "$UPSTREAM_POOL_SIZE" && [ "$UPSTREAM_POOL_SIZE" -ge 1 ] && [ "$UPSTREAM_POOL_SIZE" -le 64 ]; } || bad "「每节点内部端口数」需在 1-64 之间"
fi

# ---------- 角色数量 ----------
[ "$ecount" -ge 1 ] || bad "至少需要 1 个 EMQX 节点"
[ "$ccount" -ge 1 ] || bad "至少需要 1 个 core 节点"
[ "$ecount" -ge 2 ] || warn "只有 1 个 EMQX 节点，不具备高可用，生产建议 3 个"
if [ -z "${EMQX_LICENSE:-}" ] && [ "$ccount" -gt 3 ]; then
  warn "开源版官方建议 core 节点不超过 3 个（core 之间全量复制，节点越多写入越慢）"
fi
img=${EMQX_IMAGE:-}
case "${img##*:}" in latest|"$img") bad "镜像 $img 必须写明版本号（如 emqx/emqx:5.8.9），不能用 latest" ;; esac
if image_needs_license "$img" && [ -z "${EMQX_LICENSE:-}" ]; then
  bad "$img 属于 5.9+（BSL 许可），组集群必须填写 License；免费集群请用 5.8.x"
fi

[ "$lcount" -ge 1 ] || warn "没有入口节点，客户端需自行连接各 EMQX 节点（或使用云 SLB）"
[ "$lcount" -eq 1 ] && warn "只有 1 个入口节点，入口存在单点，建议 2 台 + VIP"
if [ -n "${VIP:-}" ]; then
  is_ipv4 "$VIP" || bad "VIP 不是 IPv4 地址：$VIP"
  [ "$lcount" -eq 2 ] || bad "启用 VIP 时需要恰好 2 个入口节点（当前 ${lcount}）"
  [ -n "${VIP_IFACE:-}" ] || bad "启用 VIP 时必须填写「VIP 网卡」"
fi
if [ "$lcount" -eq 0 ] && ! is_yes "${DIRECT_LISTENER:-true}"; then
  bad "没有入口节点时必须开启「EMQX 节点直接开放接入端口」，否则客户端无法接入"
fi

# ---------- 凭据与 MQTT 账号 ----------
# Dashboard 的密码 EMQX 自己要求 8～64 位，不够它不认；别的几项 6 位起
check_secret "Dashboard 密码" "${DASHBOARD_PASSWORD:-}" 8
check_secret "节点间认证 Cookie" "${ERLANG_COOKIE:-}"
check_secret "HAProxy 状态页密码" "${HAPROXY_STATS_PASSWORD:-}"
for u in ${MQTT_USERS:-}; do
  name=${u%%:*}; pw=${u#*:}; pw=${pw%:super}
  if [ "$name" = "$u" ]; then bad "MQTT 账号格式应为 用户名:密码[:super]（多个用空格分隔）"; continue; fi
  printf '%s' "$name" | grep -Eq '^[A-Za-z0-9_.-]+$' || bad "MQTT 用户名只能包含字母数字和 _.-：$name"
  check_secret "MQTT 用户 $name 的密码" "$pw"
done
if [ -n "${MQTT_USER:-}" ]; then
  printf '%s' "$MQTT_USER" | grep -Eq '^[A-Za-z0-9_.-]+$' || bad "MQTT 连接账号只能包含字母数字和 _.-：$MQTT_USER"
  check_secret "MQTT 连接密码" "${MQTT_PASSWORD:-}"
  for u in ${MQTT_USERS:-}; do
    if [ "${u%%:*}" = "$MQTT_USER" ]; then warn "「更多 MQTT 账号」里也写了连接账号 ${MQTT_USER}：会按那里的密码来。建议从那里去掉，只留「MQTT 连接密码」一处"; fi
  done
fi
if is_yes "${ALLOW_ANONYMOUS:-false}"; then
  warn "已允许匿名接入：不启用认证，任何客户端都能连接（仅限测试环境）"
elif [ -z "${MQTT_USERS:-}" ] && [ -z "${MQTT_USER:-}" ]; then
  warn "没有配置 MQTT 账号：安装后需要在 Dashboard 里添加账号，设备才能接入"
fi

[ $errs -eq 0 ] || die "节点清单或参数校验没有通过，请按上面的提示修改"
echo "校验通过：EMQX ${ecount} 台（core ${ccount}），入口 ${lcount} 台${VIP:+，VIP ${VIP}}；种子节点 $(seed_ip)"
