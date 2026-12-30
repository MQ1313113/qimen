#!/usr/bin/env bash
# 在每台主机上以 root 执行：选了 TLS 证书时，处理这台主机上各实例的「加密端口」。
#
#   tls-ports.sh check   只读：加密端口有没有被别的程序占着（本集群自己的实例在跑时不算）
#   tls-ports.sh open    把加密端口加进保留端口；防火墙在运行时放行（「允许访问的客户端网段」留空 = 所有来源，填了 = 只对集群主机和这些网段）
#
# 没选证书时两种用法都什么也不做。
# 为什么单独一个脚本：prepare.sh / check-node.sh 的主体是从原来的脚本原样搬过来的（有测试逐字节守着），不往里加东西。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }

mode=${1:-}
case "$mode" in check | open) ;; *) die "tls-ports.sh：只认 check / open" ;; esac
if [ -z "${TLS_CERT:-}" ]; then
  echo "没有选 TLS 证书：不开加密端口"
  exit 0
fi
: "${CLUSTER_NAME:?}" "${DATA_DIR:?}" "${QIMEN_NODE_HOST:?}"
: "${BASE_PORT:=7000}" "${TLS_BASE_PORT:=8000}"
DATA_DIR=${DATA_DIR%/}
case "$BASE_PORT$TLS_BASE_PORT" in *[!0-9]*) die "起始端口和 TLS 起始端口要填数字" ;; esac

# 这台主机上的实例端口：拓扑文件里每行「分片 角色 主机 端口」
topo="$DATA_DIR/topology.txt"
[ -f "$topo" ] || die "这台主机上还没有拓扑文件 ${topo}（规划拓扑那一步没有成功？）"
ports=$(awk -v h="$QIMEN_NODE_HOST" '$1 !~ /^#/ && NF >= 4 && $3 == h { print $4 }' "$topo")
if [ -z "$ports" ]; then
  echo "这台主机上没有分到实例"
  exit 0
fi
tls_ports=""
for p in $ports; do
  case "$p" in '' | *[!0-9]*) die "拓扑文件里的端口不对：${p}" ;; esac
  [ "$p" -ge "$BASE_PORT" ] || die "实例端口 ${p} 比起始端口 ${BASE_PORT} 还小（装好之后改过起始端口？），算不出它的加密端口"
  tp=$((TLS_BASE_PORT + p - BASE_PORT))
  [ "$tp" -le 65535 ] || die "实例 ${p} 的加密端口算出来是 ${tp}，超出范围了：把「TLS 起始端口」调小"
  tls_ports="$tls_ports $tp"
done
tls_ports=${tls_ports# }

if [ "$mode" = check ]; then
  listening() {
    if command -v ss >/dev/null 2>&1; then [ -n "$(ss -Hltn "sport = :$1")" ]
    else [ -n "$(netstat -ltn 2>/dev/null | awk -v p="$1" '$4 ~ "[:.]"p"$"')" ]; fi
  }
  running=$(docker ps --format '{{.Names}}' 2>/dev/null || true)
  bad=""
  set -- $tls_ports
  for p in $ports; do
    tp=$1; shift
    # 这个实例自己的容器在跑：端口是它占的（改配置重启的场景），不算
    if listening "$tp" && ! printf '%s\n' "$running" | grep -qx "$CLUSTER_NAME-$p"; then bad="$bad $tp"; fi
  done
  if [ -n "$bad" ]; then die "加密端口已被别的程序占用：${bad# }。请换一个「TLS 起始端口」"; fi
  echo "加密端口都空着：${tls_ports}"
  exit 0
fi

# ---- open ----
# 保留端口：整机只有一个值，各部署工具约定合并写进同一个文件（文件已有的 ∪ 内核当前的 ∪ 这次要加的），不覆盖别人的
if is_yes "${OS_TUNE:-true}"; then
  # QIMEN_TEST_ROOT 只给离线测试用（部署时不会设置）
  f=${QIMEN_TEST_ROOT:-}/etc/sysctl.d/99-zz-reserved-ports.conf
  old=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$f" 2>/dev/null | tail -n 1 || true)
  cur=$(sysctl -n net.ipv4.ip_local_reserved_ports 2>/dev/null || true)
  merged=$(printf '%s,%s,%s' "$old" "$cur" "$(echo "$tls_ports" | tr ' ' ',')" | tr -d ' ' | tr ',' '\n' | awk 'NF' | sort -u | paste -sd, -)
  {
    echo "# 各集群部署工具共用：本机需要保留、不允许被随机源端口占用的端口（合并写入，不要手工删减）"
    echo "net.ipv4.ip_local_reserved_ports = $merged"
  } >"$f"
  if sysctl -q -e -p "$f"; then echo "加密端口已加进保留端口：${tls_ports}"; else echo "警告：保留端口没能生效，请人工检查 ${f}"; fi
fi

# 防火墙：和数据端口同一个规矩——「允许访问的客户端网段」留空 = 所有来源；填了 = 只对集群主机和这些网段
if is_yes "${FIREWALL_MANAGE:-true}"; then
  sources=""
  if [ -n "${ALLOW_CIDR:-}" ]; then
    sources=$(printf '%s\n' "${QIMEN_NODES:-}" | awk 'NF { printf "%s ", $1 }')
    sources="$sources$ALLOW_CIDR"
  fi
  if systemctl is-active -q firewalld 2>/dev/null; then
    for p in $tls_ports; do
      if [ -z "$sources" ]; then firewall-cmd -q --permanent --add-port="$p/tcp" || true; fi
      for src in $sources; do
        firewall-cmd -q --permanent --add-rich-rule="rule family=ipv4 source address=$src port port=$p protocol=tcp accept" || true
      done
    done
    firewall-cmd -q --reload
    echo "firewalld 已放行加密端口：${tls_ports}"
  elif command -v ufw >/dev/null 2>&1 && ufw status | grep -q 'Status: active'; then
    for p in $tls_ports; do
      if [ -z "$sources" ]; then ufw allow "$p/tcp" >/dev/null; fi
      for src in $sources; do ufw allow from "$src" to any port "$p" proto tcp >/dev/null; done
    done
    echo "ufw 已放行加密端口：${tls_ports}"
  else
    echo "未检测到启用的 firewalld/ufw，跳过防火墙配置"
  fi
fi
