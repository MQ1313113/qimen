#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/clickhouse/remote/render.sh）和原来控制机上的渲染
# （cluster/clickhouse-cluster/lib/render.sh）对同一份配置生成的每个文件必须一致。
# 不连任何主机。
#
# 用法：/bin/bash cluster/tests/pack-ch-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/clickhouse-cluster"
NEW="$ROOT/src-tauri/packs/clickhouse/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-ch-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# 两份配置：一份带 VIP（会生成 keepalived），一份不带
mk_conf() { # <文件> <VIP> <网卡>
  cat >"$1" <<EOF
CLUSTER_NAME=ck_cluster
CH_IMAGE=clickhouse/clickhouse-server:25.8
KEEPER_IMAGE=clickhouse/clickhouse-keeper:25.8
HAPROXY_IMAGE=haproxy:2.8-alpine
DOCKER_REPO=https://mirrors.aliyun.com/docker-ce
REGISTRY_MIRROR=""
OFFLINE_IMAGES_DIR=""
BASE_DIR=/opt/chcluster
DATA_DIR=/data/clickhouse
KEEPER_DIR=/data/clickhouse-keeper
SSH_USER=root
SSH_KEY=~/.ssh/id_rsa
DEFAULT_PASSWORD=Admin_1234
APP_USER=app
APP_PASSWORD=App_1234
RO_USER=reader
RO_PASSWORD=Reader_1234
INTERSERVER_PASSWORD=Inter_1234
CLUSTER_SECRET=Secret_1234
HAPROXY_STATS_PASSWORD=Stats_1234
ALLOW_NETWORKS="::/0"
CH_HTTP_PORT=8123
CH_TCP_PORT=9000
CH_INTERSERVER_PORT=9009
CH_METRICS_PORT=9363
KEEPER_PORT=9181
KEEPER_RAFT_PORT=9234
KEEPER_METRICS_PORT=9364
PROXY_HTTP_PORT=8123
PROXY_TCP_PORT=9000
PROXY_STATS_PORT=8405
VIP="$2"
VIP_IFACE="$3"
VIP_ROUTER_ID=51
VRRP_PASS="vrrpPass"
PROXY_SERVER_MAXCONN=1000
PROXY_TIMEOUT=900s
MAX_CONCURRENT_QUERIES=""
MAX_EXECUTION_TIME=600
SYSTEM_LOG_TTL_DAYS=30
NODES="
10.0.0.11  22  ch,keeper  1  1  1
10.0.0.12  22  ch,keeper  1  2  2
10.0.0.13  22  ch,keeper  2  1  3
10.0.0.14  22  ch         2  2  -
10.0.0.21  22  proxy      -  -  -
10.0.0.22  22  proxy      -  -  -
"
EOF
}

# 注释行里的工具名不算差异；冒烟 SQL 是新加的（旧渲染器不生成）
normalize() {
  find "$1" -name '*.xml' -o -name '*.conf' -o -name '*.cfg' -o -name '*.yml' -o -name '.env' -o -name '*.sh' | while read -r f; do
    sed -i '' -E 's/^# 由 (deploy\.sh|Qimen) 生成/# 由部署工具生成/; s/^<!-- 由 (deploy\.sh|Qimen) 按本机/<!-- 由部署工具按本机/' "$f" 2>/dev/null \
      || sed -i -E 's/^# 由 (deploy\.sh|Qimen) 生成/# 由部署工具生成/; s/^<!-- 由 (deploy\.sh|Qimen) 按本机/<!-- 由部署工具按本机/' "$f"
  done
}

compare() { # <名称> <VIP> <网卡>
  local name=$1 vip=$2 iface=$3
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build"
  mk_conf "$work/cluster.conf" "$vip" "$iface"
  if ! (cd "$work/old" && ./deploy.sh -c "$work/cluster.conf" render --assume-cpu 8 --assume-mem-gb 16) >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(tail -3 "$work/old.log")"
    return
  fi

  # 在子 shell 里读出 conf 的变量，逐个节点跑新渲染
  local nodes
  nodes=$(cd "$work" && . ./cluster.conf >/dev/null 2>&1 && printf '%s\n' "$NODES")
  local n=0
  while read -r host port roles shard replica kid; do
    [ -z "${host:-}" ] && continue
    case "$host" in \#*) continue ;; esac
    n=$((n + 1))
    ( cd "$work" && set -a && . ./cluster.conf && set +a && \
      QIMEN_NODES="$nodes" QIMEN_NODE_HOST="$host" QIMEN_NODE_ROLES="$roles" QIMEN_NODE_INDEX="$((n - 1))" \
      QIMEN_FIELD_SHARD="$shard" QIMEN_FIELD_REPLICA="$replica" QIMEN_FIELD_KEEPER_ID="$kid" \
      QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=16384 QIMEN_ALLOW_NONROOT=1 \
      BASE_DIR="$work/new/$host" bash "$NEW" ) >"$work/new-$host.log" 2>&1 \
      || { bad "$host 的新渲染失败：$(tail -3 "$work/new-$host.log")"; continue; }
    # 新渲染写到 <BASE_DIR>/.incoming；冒烟 SQL 是新增的文件，旧渲染器不生成
    local out="$work/new/$host/.incoming"
    rm -rf "$out/sql"
    normalize "$work/old/build/$host"
    normalize "$out"
    if diff -r "$work/old/build/$host" "$out" >"$work/diff-$host.txt" 2>&1; then
      ok "$host 的生成文件一致（$(find "$out" -type f | wc -l | tr -d ' ') 个）"
    else
      bad "$host 的生成文件不一致："
      head -20 "$work/diff-$host.txt" | sed 's/^/        /'
    fi
  done <<EOF
$nodes
EOF
  [ "$n" -gt 0 ] || bad "没有读到节点清单"
}

# 包里的公共节点脚本必须和原包里的一字不差（node-prepare.sh 例外：参数改为从环境变量取）
for f in remote/vip.sh remote/apply-config.sh; do
  if cmp -s "$OLD_SRC/$f" "$ROOT/src-tauri/packs/clickhouse/$f"; then ok "$f 与原包一致"; else bad "$f 与原包不一致"; fi
done
if ! cmp -s "$OLD_SRC/remote/node-prepare.sh" "$ROOT/src-tauri/packs/clickhouse/remote/node-prepare.sh"; then
  echo "  [说明] remote/node-prepare.sh 有意改动：参数和端口默认为从引擎的环境变量取（见文件头）"
  pass=$((pass + 1))
fi

compare "带 VIP" 10.0.0.100 eth0
compare "不带 VIP" "" ""

# ---- TLS（原脚本没有这个功能，没有旧的可比：直接检查生成的结果） ----
echo "== 选了 TLS 证书 =="
work="$TMP/带 VIP"
tls_nodes=$(cd "$work" && . ./cluster.conf >/dev/null 2>&1 && printf '%s\n' "$NODES")
# render_tls <节点地址> <角色> <分片> <副本> <keeper编号> <额外的环境变量…>
render_tls() {
  local host=$1 roles=$2 shard=$3 replica=$4 kid=$5; shift 5
  local base="$TMP/tls/$host"
  rm -rf "$base/.incoming"
  mkdir -p "$base/.certs/cert" "$base/.certs/key" "$base/.certs/ca"
  printf -- '-----BEGIN CERTIFICATE-----\nCERT\n-----END CERTIFICATE-----\n' >"$base/.certs/cert/我的证书.crt"
  printf -- '-----BEGIN PRIVATE KEY-----\nKEY\n-----END PRIVATE KEY-----\n' >"$base/.certs/key/我的证书.key"
  printf -- '-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n' >"$base/.certs/ca/root-ca.pem"
  ( cd "$work" && set -a && . ./cluster.conf && set +a
    for kv in "$@"; do export "$kv"; done
    QIMEN_NODES="$tls_nodes" QIMEN_NODE_HOST="$host" QIMEN_NODE_ROLES="$roles" QIMEN_NODE_INDEX=0 \
    QIMEN_FIELD_SHARD="$shard" QIMEN_FIELD_REPLICA="$replica" QIMEN_FIELD_KEEPER_ID="$kid" \
    QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=16384 QIMEN_ALLOW_NONROOT=1 BASE_DIR="$base" bash "$NEW" ) 2>&1
}
perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
xml_ok() { if command -v xmllint >/dev/null 2>&1; then xmllint --noout "$1" 2>/dev/null; else return 0; fi; }

out=$(render_tls 10.0.0.11 ch,keeper 1 1 1 TLS_CERT=我的证书.crt TLS_KEY=我的证书.key); rc=$?
f="$TMP/tls/10.0.0.11/.incoming"
[ "$rc" = 0 ] && ok "ClickHouse 节点带证书渲染成功" || bad "带证书渲染失败（退出码 ${rc}）：${out}"
grep -q '<https_port>8443</https_port>' "$f/clickhouse/config.d/network.xml" && grep -q '<tcp_port_secure>9440</tcp_port_secure>' "$f/clickhouse/config.d/network.xml" \
  && grep -q '<http_port>8123</http_port>' "$f/clickhouse/config.d/network.xml" && grep -q '<tcp_port>9000</tcp_port>' "$f/clickhouse/config.d/network.xml" \
  && ok "多出 HTTPS（8443）和 Native 安全端口（9440），原来不加密的两个端口还在" || bad "network.xml 里的端口不对"
grep -q '<interserver_http_host>10.0.0.11</interserver_http_host>' "$f/clickhouse/config.d/network.xml" && grep -q '</clickhouse>' "$f/clickhouse/config.d/network.xml" && xml_ok "$f/clickhouse/config.d/network.xml" \
  && ok "network.xml 后半截完整，是合法的 XML" || bad "network.xml 不完整或不是合法的 XML"
o="$f/clickhouse/config.d/openssl.xml"
grep -q '<certificateFile>/etc/clickhouse-server/tls/node.crt</certificateFile>' "$o" && grep -q '<privateKeyFile>/etc/clickhouse-server/tls/node.key</privateKeyFile>' "$o" \
  && grep -q '<verificationMode>none</verificationMode>' "$o" && grep -q '<disableProtocols>sslv2,sslv3</disableProtocols>' "$o" && xml_ok "$o" \
  && ok "openssl.xml：证书、私钥的位置对，不要求客户端证书，是合法的 XML" || bad "openssl.xml 不对"
[ "$(cat "$f/clickhouse/tls/node.key")" = "$(cat "$TMP/tls/10.0.0.11/.certs/key/我的证书.key")" ] && [ "$(perm "$f/clickhouse/tls/node.key")" = 600 ] \
  && ok "用户的文件叫什么都行，放进去时统一成 node.key；私钥只有自己能读" || bad "私钥没有放好或者权限不对"
cmp -s "$f/clickhouse/tls/ca.crt" "$TMP/tls/10.0.0.11/.certs/cert/我的证书.crt" && ok "没给 CA：用证书文件本身" || bad "没给 CA 时 ca.crt 不对"
grep -q -- '- ./clickhouse/tls:/etc/clickhouse-server/tls:ro' "$f/docker-compose.yml" && ok "证书目录只读挂进 ClickHouse 容器" || bad "compose 里没有挂证书目录"
ruby -ryaml -e 'YAML.load(File.read(ARGV[0]), aliases: true) rescue YAML.load(File.read(ARGV[0]))' "$f/docker-compose.yml" 2>/dev/null && ok "docker-compose.yml 还是合法的 YAML" || bad "docker-compose.yml 不是合法的 YAML 了"

out=$(render_tls 10.0.0.11 ch,keeper 1 1 1 TLS_CERT=我的证书.crt TLS_KEY=我的证书.key TLS_CA=root-ca.pem TLS_VERIFY_PEER=true CH_HTTPS_PORT=18443 CH_TCP_SECURE_PORT=19440); rc=$?
[ "$rc" = 0 ] && grep -q '<verificationMode>strict</verificationMode>' "$f/clickhouse/config.d/openssl.xml" && cmp -s "$f/clickhouse/tls/ca.crt" "$TMP/tls/10.0.0.11/.certs/ca/root-ca.pem" \
  && ok "双向认证：要求客户端证书，用用户给的 CA 来验" || bad "双向认证的配置不对（退出码 ${rc}）：${out}"
grep -q '<https_port>18443</https_port>' "$f/clickhouse/config.d/network.xml" && grep -q '<tcp_port_secure>19440</tcp_port_secure>' "$f/clickhouse/config.d/network.xml" && ok "TLS 端口可以改" || bad "改了 TLS 端口没有生效"

out=$(render_tls 10.0.0.21 proxy - - - TLS_CERT=我的证书.crt TLS_KEY=我的证书.key); rc=$?
f="$TMP/tls/10.0.0.21/.incoming"
h="$f/haproxy/haproxy.cfg"
[ "$rc" = 0 ] && grep -q '^    bind \*:8443$' "$h" && grep -q '^    bind \*:9440$' "$h" && grep -q '^    server s1r1 10.0.0.11:8443 check port 8123 ' "$h" && grep -q '^    server s2r2 10.0.0.14:9440 check port 8123 ' "$h" \
  && ok "入口多出 8443 / 9440 两个端口，原样转给每个 ClickHouse 的安全端口（健康检查仍走 8123）" || bad "入口的 TLS 段不对（退出码 ${rc}）：${out}"
[ "$(grep -c '^frontend ' "$h")" = 5 ] && [ ! -e "$f/clickhouse" ] && ok "原来的三个入口还在；证书不放在入口节点上" || bad "入口节点的文件不对"

out=$(render_tls 10.0.0.11 ch,keeper 1 1 1); rc=$?
f="$TMP/tls/10.0.0.11/.incoming"
[ "$rc" = 0 ] && [ ! -e "$f/clickhouse/config.d/openssl.xml" ] && [ ! -e "$f/clickhouse/tls" ] && ! grep -q 'https_port\|tcp_port_secure' "$f/clickhouse/config.d/network.xml" && ! grep -q 'clickhouse/tls' "$f/docker-compose.yml" \
  && ok "没选证书：不生成任何 TLS 的东西（下次同步时节点上的旧证书会被清掉）" || bad "没选证书时还留着 TLS 的配置"
out=$(render_tls 10.0.0.11 ch,keeper 1 1 1 TLS_CERT=不存在.crt TLS_KEY=我的证书.key); rc=$?
[ "$rc" != 0 ] && printf '%s' "$out" | grep -q "找不到传上来的证书或私钥" && ok "证书没传上来：渲染失败并说明原因" || bad "证书没传上来时渲染没有拦住（退出码 ${rc}）：${out}"
out=$(render_tls 10.0.0.11 ch,keeper 1 1 1 TLS_CERT=我的证书.crt); rc=$?
[ "$rc" != 0 ] && printf '%s' "$out" | grep -q "选了证书却没有选私钥" && ok "没选私钥：渲染失败并说明原因" || bad "没选私钥时渲染没有拦住（退出码 ${rc}）：${out}"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
