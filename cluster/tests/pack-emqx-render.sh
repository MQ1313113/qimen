#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/emqx/remote/render.sh）和原来控制机上的渲染
# （cluster/emqx-cluster/lib/render.sh + tune.sh）对同一份配置生成的每个文件必须一致。
# 不连任何主机。带 TLS 证书的也比（单向、双向各一种）。
#
# 用法：/bin/bash cluster/tests/pack-emqx-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/emqx-cluster"
PACK="$ROOT/src-tauri/packs/emqx"
NEW="$PACK/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-emqx-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# mk_conf <文件> <VIP> <ALLOW_CIDR> <ENABLE_WS> <DIRECT_LISTENER> <ALLOW_ANONYMOUS> <连接上限> <NODES（旧格式）>
mk_conf() {
  cat >"$1" <<EOF
CLUSTER_NAME=emqxcl
EMQX_IMAGE=emqx/emqx:5.8.9
EMQX_LICENSE=""
HAPROXY_IMAGE=haproxy:2.8-alpine
BASE_DIR=/opt/emqxcluster
DATA_DIR=/data/emqx
SSH_USER=root
SSH_KEY=""
DASHBOARD_PASSWORD=Dash_12345678
ERLANG_COOKIE=cookieCOOKIE1234567890
HAPROXY_STATS_PASSWORD=Stats_12345678
ALLOW_ANONYMOUS=$6
MQTT_USERS="app:App_12345678"
ALLOW_CIDR="$3"
TLS_CERT_DIR="${TLS_DIR:-}"
TLS_VERIFY_PEER=${TLS_PEER:-no}
MQTT_PORT=1883
WS_PORT=8083
DASHBOARD_PORT=18083
LB_STATS_PORT=8405
DIST_PORT=4370
RPC_PORT=5369
ENABLE_WS=$4
DIRECT_LISTENER=$5
UPSTREAM_PORT_BASE=20000
UPSTREAM_POOL_SIZE=""
VIP="$2"
VIP_IFACE=eth0
VIP_ROUTER_ID=52
LB_IDLE_TIMEOUT=10m
MAX_CONN_PER_NODE="$7"
CONN_RATE_PER_NODE=""
MAX_PACKET_SIZE=1MB
SESSION_EXPIRY=2h
MAX_MQUEUE_LEN=1000
MAX_INFLIGHT=32
NODES="$8"
EOF
}

yn() { if [ "$1" = yes ]; then echo true; else echo false; fi; }

# 生成时间无关的注释行里工具名不同，不算差异
normalize() {
  find "$1" -type f | while read -r f; do
    LC_ALL=C sed -E 's/由 (deploy\.sh|Qimen) 生成/由部署工具生成/; s/push 覆盖配置后/分发配置后/' "$f" >"$f.norm" && mv "$f.norm" "$f"
  done
}

# compare <名称> <核数> <内存GB> <mk_conf 的其余参数…>
compare() {
  local name=$1 cpu=$2 memgb=$3; shift 3
  local vip=$1 cidr=$2 ws=$3 direct=$4 anon=$5 maxconn=$6 nodes=$7
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build" "$work/old/output"
  mk_conf "$work/cluster.conf" "$vip" "$cidr" "$ws" "$direct" "$anon" "$maxconn" "$nodes"
  if ! (cd "$work/old" && ./deploy.sh -c "$work/cluster.conf" render --assume-cpu "$cpu" --assume-mem-gb "$memgb") >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(tail -3 "$work/old.log")"
    return
  fi
  # 旧工具自动生成的凭据（API key、VRRP 口令）读出来交给新渲染
  local cred="$work/old/output/emqxcl/credentials"
  [ -f "$cred" ] || { bad "旧工具没有生成 credentials"; return; }

  # 旧格式「内网IP SSH地址 SSH端口 角色 类型」→ 引擎给节点的「内网IP SSH端口 角色 类型」
  local table hw
  table=$(printf '%s\n' "$nodes" | awk 'NF == 5 { print $1, $3, $4, $5 }')
  hw=$(printf '%s\n' "$table" | awk -v c="$cpu" -v m="$((memgb * 1024))" '{ print $1, c, m }')

  local n=0 ip port roles type
  while read -r ip port roles type; do
    [ -n "${ip:-}" ] || continue
    n=$((n + 1))
    # 带 TLS 的：旧工具从一个目录里拿固定名字的文件；新的由引擎把用户选的文件（名字随意）传到节点的 <部署目录>/.certs/ 下
    local tls_env=""
    if [ -n "${TLS_DIR:-}" ]; then
      mkdir -p "$work/new/$ip/.certs/cert" "$work/new/$ip/.certs/key" "$work/new/$ip/.certs/ca"
      cp "$TLS_DIR/cert.pem" "$work/new/$ip/.certs/cert/我的域名.crt"
      cp "$TLS_DIR/key.pem" "$work/new/$ip/.certs/key/我的域名.key"
      tls_env="TLS_CERT=我的域名.crt TLS_KEY=我的域名.key"
      if [ -f "$TLS_DIR/cacert.pem" ]; then
        cp "$TLS_DIR/cacert.pem" "$work/new/$ip/.certs/ca/root-ca.pem"
        tls_env="$tls_env TLS_CA=root-ca.pem"
      fi
      if [ "${TLS_PEER:-no}" = yes ]; then tls_env="$tls_env TLS_VERIFY_PEER=true"; fi
    fi
    ( set -a; . "$work/cluster.conf"; . "$cred"; set +a
      unset NODES TLS_CERT_DIR TLS_VERIFY_PEER
      # shellcheck disable=SC2086
      export $tls_env
      ENABLE_WS=$(yn "$ws") DIRECT_LISTENER=$(yn "$direct") ALLOW_ANONYMOUS=$(yn "$anon") \
      QIMEN_NODES="$table" QIMEN_COLLECT_HW="$hw" QIMEN_NODE_HOST="$ip" QIMEN_NODE_ROLES="$roles" QIMEN_FIELD_TYPE="$type" \
      QIMEN_ALLOW_NONROOT=1 BASE_DIR="$work/new/$ip" bash "$NEW" ) >"$work/new-$ip.log" 2>&1 \
      || { bad "$ip 的新渲染失败：$(tail -3 "$work/new-$ip.log")"; continue; }
    local out="$work/new/$ip/.incoming"
    # 部署目录在新渲染里是临时目录：.env 里的 DATA_DIR 等不受影响，无需替换
    normalize "$work/old/build/$ip"
    normalize "$out"
    if diff -r "$work/old/build/$ip" "$out" >"$work/diff-$ip.txt" 2>&1; then
      ok "$ip 的生成文件一致（$(find "$out" -type f | wc -l | tr -d ' ') 个）"
    else
      bad "$ip 的生成文件不一致："
      head -24 "$work/diff-$ip.txt" | sed 's/^/        /'
    fi
  done <<EOF
$table
EOF
  [ "$n" -gt 0 ] || bad "没有读到节点清单"
}

if cmp -s "$OLD_SRC/remote/vip.sh" "$PACK/remote/vip.sh"; then ok "remote/vip.sh 与原包一致"; else bad "remote/vip.sh 与原包不一致"; fi
if cmp -s "$PACK/remote/vip.sh" "$ROOT/src-tauri/packs/clickhouse/remote/vip.sh"; then ok "remote/vip.sh 与 ClickHouse 包里的一致"; else bad "remote/vip.sh 与 ClickHouse 包里的不一致（三处要一起改）"; fi

SPLIT="
10.0.0.11  -  22  emqx     core
10.0.0.12  -  22  emqx     core
10.0.0.13  -  22  emqx     core
10.0.0.21  -  22  lb       -
10.0.0.22  -  22  lb       -
"
MIXED="
10.0.0.11  -  22  emqx,lb  core
10.0.0.12  -  22  emqx,lb  core
10.0.0.13  -  22  emqx     core
"
ONE_LB="
10.0.0.11  -  22  emqx     core
10.0.0.12  -  22  emqx     core
10.0.0.21  -  22  lb       -
"
NO_LB="
10.0.0.11  -  22  emqx     core
10.0.0.12  -  22  emqx     core
"

compare "独立 lb + VIP" 8 16 10.0.0.100 "" yes yes no "" "$SPLIT"
compare "lb 与 emqx 同机 + VIP" 4 8 10.0.0.100 "10.0.0.0/8 192.168.0.0/16" yes yes no "" "$MIXED"
compare "单 lb、无 VIP、关闭直连和 WebSocket、匿名" 16 64 "" "" no no yes "" "$ONE_LB"
compare "没有 lb、手工指定连接上限" 2 4 "" "" yes yes no 120000 "$NO_LB"
compare "大内存（端口池多于 1 个）" 32 128 10.0.0.100 "" yes yes no "" "$SPLIT"

# ---- 带 TLS 证书 ----
TLS_DIR="$TMP/tls-one"; mkdir -p "$TLS_DIR"
printf -- '-----BEGIN CERTIFICATE-----\nCERT\n-----END CERTIFICATE-----\n' >"$TLS_DIR/cert.pem"
printf -- '-----BEGIN PRIVATE KEY-----\nKEY\n-----END PRIVATE KEY-----\n' >"$TLS_DIR/key.pem"
export TLS_DIR TLS_PEER=no
compare "TLS（只有证书和私钥）+ 独立 lb + VIP" 8 16 10.0.0.100 "" yes yes no "" "$SPLIT"
compare "TLS + 没有 lb、关闭 WebSocket" 4 8 "" "" no yes no "" "$NO_LB"
for ip in 10.0.0.11; do
  f="$TMP/TLS（只有证书和私钥）+ 独立 lb + VIP/new/$ip/.incoming"
  grep -q 'listeners.ssl.default' "$f/emqx/emqx.conf" && grep -q 'listeners.wss.default' "$f/emqx/emqx.conf" && grep -q 'verify = verify_none' "$f/emqx/emqx.conf" && ! grep -q cacertfile "$f/emqx/emqx.conf" \
    && ok "选了证书：多出 MQTT TLS 和 WebSocket TLS 两个监听，不要求客户端证书" || bad "emqx.conf 里的 TLS 监听不对"
  [ "$(cat "$f/emqx/certs/cert.pem")" = "$(cat "$TLS_DIR/cert.pem")" ] && [ "$(cat "$f/emqx/certs/key.pem")" = "$(cat "$TLS_DIR/key.pem")" ] && [ ! -e "$f/emqx/certs/cacert.pem" ] \
    && ok "用户的文件叫什么都行，放进去时统一成 cert.pem / key.pem" || bad "证书没有按固定名字放好"
  grep -q './emqx/certs:/opt/emqx/etc/certs-cluster:ro' "$f/docker-compose.yml" && ok "证书目录只读挂进容器" || bad "compose 里没有挂证书目录"
done
f="$TMP/TLS（只有证书和私钥）+ 独立 lb + VIP/new/10.0.0.21/.incoming"
grep -q 'bind 10.0.0.100:8883' "$f/haproxy/haproxy.cfg" && grep -q 'bind 10.0.0.100:8084' "$f/haproxy/haproxy.cfg" && [ ! -e "$f/emqx" ] \
  && ok "入口多出 8883 / 8084 两个端口（原样转给 EMQX，证书不放在入口节点上）" || bad "入口的 TLS 端口不对"

TLS_DIR="$TMP/tls-two"; mkdir -p "$TLS_DIR"; cp "$TMP/tls-one/"*.pem "$TLS_DIR/"
printf -- '-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n' >"$TLS_DIR/cacert.pem"
export TLS_DIR TLS_PEER=yes
compare "TLS 双向认证（带 CA）+ lb 与 emqx 同机" 4 8 10.0.0.100 "" yes yes no "" "$MIXED"
f="$TMP/TLS 双向认证（带 CA）+ lb 与 emqx 同机/new/10.0.0.13/.incoming"
grep -q 'verify = verify_peer' "$f/emqx/emqx.conf" && grep -q 'fail_if_no_peer_cert = true' "$f/emqx/emqx.conf" && grep -q 'cacertfile = "/opt/emqx/etc/certs-cluster/cacert.pem"' "$f/emqx/emqx.conf" && [ -s "$f/emqx/certs/cacert.pem" ] \
  && ok "双向认证：要求客户端证书，用 CA 来验" || bad "双向认证的配置不对"
unset TLS_DIR TLS_PEER

# 证书文件没传上来：渲染在动任何东西之前就停下
work="$TMP/tls-missing"; mkdir -p "$work"
render_one() {
  ( set -a; . "$TMP/独立 lb + VIP/cluster.conf"; . "$TMP/独立 lb + VIP/old/output/emqxcl/credentials"; set +a; unset NODES TLS_CERT_DIR
    TLS_CERT=a.crt TLS_KEY=a.key ENABLE_WS=true DIRECT_LISTENER=true ALLOW_ANONYMOUS=false QIMEN_NODES="10.0.0.11 22 emqx core" QIMEN_COLLECT_HW="10.0.0.11 4 8192" \
    QIMEN_NODE_HOST=10.0.0.11 QIMEN_NODE_ROLES=emqx QIMEN_FIELD_TYPE=core QIMEN_ALLOW_NONROOT=1 BASE_DIR="$work" bash "$NEW" ) 2>&1
}
out=$(render_one); rc=$?
[ "$rc" != 0 ] && printf '%s' "$out" | grep -q "找不到传上来的证书或私钥" && ok "证书没传上来：渲染失败并说明原因" || bad "证书没传上来时渲染没有拦住（退出码 ${rc}）：${out}"
mkdir -p "$work/.certs/cert" "$work/.certs/key"; cp "$TMP/tls-one/cert.pem" "$work/.certs/cert/a.crt"; cp "$TMP/tls-one/key.pem" "$work/.certs/key/a.key"
out=$(render_one); rc=$?
perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
[ "$rc" = 0 ] && [ "$(perm "$work/.incoming/emqx/certs/key.pem")" = 600 ] && [ "$(perm "$work/.incoming/emqx/certs/cert.pem")" = 600 ] && ok "传上来之后渲染成功；证书和私钥的权限是 600" || bad "渲染出来的证书权限不对（退出码 ${rc}）：${out}"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
