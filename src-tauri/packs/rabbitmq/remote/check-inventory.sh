#!/usr/bin/env bash
# 在任意一台节点上执行（只读）：按引擎送来的节点清单和参数检查拓扑。和原来 mq.sh 的 validate（通用 + RabbitMQ + 入口）同一套规则。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
errs=0
bad() { echo "$*" >&2; errs=1; }
warn() { echo "[WARN] $*" >&2; }
# ---- 节点清单（每行「地址 SSH端口 角色」）----
N_HOST=(); N_ROLES=(); NODE_COUNT=0
while read -r host _ roles _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_ipv4() { echo "$1" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; }
first_rabbit() { local i; for i in $(idx_with_role rabbit); do echo "${N_HOST[$i]}"; return 0; done; }
# 入口地址：VIP > 第一台 proxy > 空（没有入口）
entry_host() { local i; if [ -n "${VIP:-}" ]; then echo "$VIP"; return 0; fi; for i in $(idx_with_role proxy); do echo "${N_HOST[$i]}"; return 0; done; }
[ "$NODE_COUNT" -gt 0 ] || die "节点清单为空"
# TLS：证书和私钥要一起选
is_on() { case "${1:-}" in yes | y | true | 1) return 0 ;; esac; return 1; }
if [ -n "${TLS_CERT:-}" ] && [ -z "${TLS_KEY:-}" ]; then bad "选了 TLS 证书却没有选私钥：两样要一起选"; fi
if [ -z "${TLS_CERT:-}" ] && { [ -n "${TLS_KEY:-}" ] || [ -n "${TLS_CA:-}" ]; }; then bad "选了私钥或 CA 证书，却没有选 TLS 证书"; fi
if is_on "${TLS_VERIFY_PEER:-false}"; then
  [ -n "${TLS_CERT:-}" ] || bad "打开了「要求客户端证书」，但没有选 TLS 证书"
  [ -n "${TLS_CA:-}" ] || bad "打开了「要求客户端证书」，就必须选 CA 证书"
fi
if [ -n "${TLS_CERT:-}" ]; then
  for p in "${AMQPS_PORT:-5671}" "${PROXY_AMQPS_PORT:-5671}"; do
    for q in "${AMQP_PORT:-}" "${MGMT_PORT:-}" "${PROM_PORT:-}" "${PROXY_STATS_PORT:-}"; do
      if [ "$p" = "$q" ]; then bad "TLS 的端口 ${p} 和别的端口重复了"; fi
    done
  done
fi
ip=0 name=0
for ((i = 0; i < NODE_COUNT; i++)); do
  h=${N_HOST[$i]}
  for r in ${N_ROLES[$i]//,/ }; do
    case $r in rabbit|proxy) ;; *) bad "${h}：未知角色 $r" ;; esac
  done
  if has_role "$i" rabbit; then
    if is_ipv4 "$h"; then ip=1; else name=1; fi
    if has_role "$i" proxy; then
      pairs="${PROXY_AMQP_PORT:-}:${AMQP_PORT:-} ${PROXY_MGMT_PORT:-}:${MGMT_PORT:-}"
      # 选了 TLS 证书：加密的那一对端口也要错开
      if [ -n "${TLS_CERT:-}" ]; then pairs="$pairs ${PROXY_AMQPS_PORT:-5671}:${AMQPS_PORT:-5671}"; fi
      for p in $pairs; do
        if [ "${p%:*}" = "${p#*:}" ]; then bad "${h} 同时是 rabbit 和入口节点，入口端口不能和节点端口相同（${p%:*}）"; fi
      done
    fi
  fi
done
rc=$(count_role rabbit); pc=$(count_role proxy)
[ "$rc" -ge 1 ] || bad "至少需要 1 个 rabbit 节点"
[ $((rc % 2)) -eq 1 ] || bad "rabbit 节点数必须为奇数（当前 ${rc}）：偶数节点在网络分区时两边都会暂停"
[ "$rc" -ge 3 ] || warn "只有 ${rc} 个 rabbit 节点，仲裁队列不具备高可用，生产建议 3 或 5 个"
[ $((ip + name)) -le 1 ] || bad "rabbit 节点的地址要么全部是 IP，要么全部是主机名（Erlang 长短名不能混用）"
if [ -n "${VIP:-}" ]; then
  is_ipv4 "$VIP" || bad "VIP 需为 IPv4 地址"
  [ "$pc" -eq 2 ] || bad "启用 VIP 时需要恰好 2 个入口节点（当前 ${pc}）"
  [ -n "${VIP_IFACE:-}" ] || bad "启用 VIP 时必须填写「VIP 网卡」"
  printf '%s' "${VRRP_PASS:-}" | grep -Eq '^[A-Za-z0-9_]{1,8}$' || bad "VRRP 通告口令要 1～8 位字母数字"
fi
[ "$pc" -ne 0 ] || warn "没有入口节点，客户端需要配置全部节点的地址"
[ "$pc" -ne 1 ] || warn "只有 1 个入口节点，入口存在单点，建议 2 台 + VIP"
mw=${MEM_WATERMARK:-60}
{ is_uint "$mw" && [ "$mw" -ge 20 ] && [ "$mw" -le 80 ]; } || bad "「内存告警阈值」需为 20～80"
case "${APP_VHOST:-/}" in *[\"\'\ ]*) bad "业务 vhost 不能包含引号或空格" ;; esac
[ "${ADMIN_USER:-}" != "${APP_USER:-}" ] || bad "管理员账号和业务账号不能相同"
for name in ADMIN_PASSWORD APP_PASSWORD MONITOR_PASSWORD ERLANG_COOKIE STATS_PASSWORD; do
  val=${!name:-}
  printf '%s' "$val" | grep -Eq '^[A-Za-z0-9_@+.:-]{8,}$' || bad "${name} 至少 8 位，只能包含字母、数字和 _ @ + . : -"
done
[ $errs -eq 0 ] || die "节点清单或参数校验没有通过，请按上面的提示修改"
qs=${QUORUM_GROUP_SIZE:-3}; if [ "$qs" -gt "$rc" ]; then qs=$rc; fi
echo "校验通过：rabbit ${rc} 台，入口 ${pc} 台${VIP:+，VIP ${VIP}}；仲裁队列副本数 ${qs}"
