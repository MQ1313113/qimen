#!/usr/bin/env bash
# 离线测试「单机集群」用的通用脚本 remote/local.sh（建内部网络、把 compose 文件改成单机集群的样子），
# 以及 ClickHouse 包里跟着部署方式变的几处（预检查和状态里用哪个地址、哪些端口）。docker / ip / ss 是假的。
# 不连任何主机。证明不了真实 Docker 网络的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-local.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的 ClickHouse 包副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACKS="$ROOT/src-tauri/packs"
PACK=${QIMEN_TEST_PACK:-"$PACKS/clickhouse"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-local.XXXXXX")
TMP=$(cd "$TMP" && pwd -P)
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  ok "$what"
}

echo "== 有单机集群的包里，local.sh 内容相同 =="
n=0
for p in emqx kafka rocketmq rabbitmq minio; do
  [ -f "$PACKS/$p/remote/local.sh" ] || continue
  n=$((n + 1))
  cmp -s "$PACKS/clickhouse/remote/local.sh" "$PACKS/$p/remote/local.sh" && ok "$p 和 clickhouse 的一字不差" || bad "$p 的 local.sh 和 clickhouse 的不一样"
done
echo "  （另外 ${n} 个包里有 local.sh）"

# ---------------- 假命令 ----------------
BIN="$TMP/bin"; mkdir -p "$BIN"
export STATE="$TMP/state" CALLS="$TMP/calls.log"
cat >"$BIN/docker" <<'EOF'
#!/bin/bash
# 已有的网络：$STATE/net-<名字>（内容是网段）
# 已有的容器：$STATE/containers，每行「名字|ID|compose 项目目录|运行中(true/false)|状态|端口映射」
echo "docker $*" >>"$CALLS"
# 在 $STATE/containers 里找：$1 = 名字
c_line() { [ -f "$STATE/containers" ] && awk -F'|' -v n="$1" '$1 == n { print; exit }' "$STATE/containers"; }
# 按 --format 打印 $STATE/containers 里的行（只打印运行中的，除非 -a）
c_list() {
  local fmt=$1 all=0 trunc=0; shift
  for a in "$@"; do [ "$a" = -a ] && all=1; [ "$a" = --no-trunc ] && trunc=1; done
  [ -f "$STATE/containers" ] || return 0
  while IFS='|' read -r n id dir run st ports; do
    [ -n "$n" ] || continue
    [ "$all" = 1 ] || [ "$run" = true ] || continue
    [ "$trunc" = 1 ] || id=${id:0:12}
    case "$fmt" in
      '{{.Names}}') echo "$n" ;;
      '{{.ID}} {{.Names}}') echo "$id $n" ;;
      '{{.Names}} {{.Ports}}') echo "$n $ports" ;;
      '{{.ID}} {{.Names}} {{.Ports}}') echo "$id $n $ports" ;;
      *) echo "$n" ;;
    esac
  done <"$STATE/containers"
}
case "$1 ${2:-}" in
  "network inspect") f="$STATE/net-${@: -1}"; [ -f "$f" ] || exit 1; cat "$f"; exit 0 ;;
  "network create") [ -z "${FAKE_CREATE_FAIL:-}" ] || exit 1
    name="${@: -1}"; sub=""; while [ $# -gt 0 ]; do [ "$1" = --subnet ] && sub=$2; shift; done
    echo "$sub" >"$STATE/net-$name"; echo id; exit 0 ;;
  "ps -q") [ -z "${FAKE_OURS:-}" ] || echo abc; exit 0 ;;
  "ps -a") echo "  ch-server-2：Up 3 minutes (healthy)"; exit 0 ;;
  "ps "*) fmt=""; flags=""
    while [ $# -gt 0 ]; do case "$1" in --format) fmt=$2; shift ;; -a|--no-trunc) flags="$flags $1" ;; esac; shift; done
    c_list "$fmt" $flags; exit 0 ;;
  "inspect "*) shift; fmt=""
    if [ "${1:-}" = -f ]; then fmt=$2; shift 2; fi
    line=$(c_line "${1:-}"); [ -n "$line" ] || { echo "Error: No such object: ${1:-}" >&2; exit 1; }
    IFS='|' read -r n id dir run st ports <<<"$line"
    case "$fmt" in
      '{{index .Config.Labels "com.docker.compose.project.working_dir"}}') echo "$dir" ;;
      '{{.Id}}') echo "$id" ;;
      '{{.State.Running}}') echo "$run" ;;
      '{{.State.Status}}') echo "$st" ;;
    esac
    exit 0 ;;
  "--version ") echo "Docker version 27.3.1, build x"; exit 0 ;;
  "exec -i") echo "复制表 3 张，只读 0 张，最大延迟 0 秒，最大队列 0"; exit 0 ;;
esac
exit 0
EOF
cat >"$BIN/ip" <<'EOF'
#!/bin/bash
[ -z "${FAKE_IP_FAIL:-}" ] || exit 1
printf 'default via 10.0.0.1 dev eth0\n10.0.0.0/24 dev eth0 proto kernel scope link src 10.0.0.11\n172.17.0.0/16 dev docker0 proto kernel scope link src 172.17.0.1\n%s\n' "${FAKE_ROUTE:-}"
EOF
cat >"$BIN/ss" <<'EOF'
#!/bin/bash
echo "State Recv-Q Send-Q Local Address:Port Peer Address:Port"
for p in ${FAKE_BUSY:-}; do echo "LISTEN 0 128 0.0.0.0:$p 0.0.0.0:*"; done
# 带进程信息的（ss -ltnp 才有）：FAKE_USERS="端口:进程名:pid …"
for t in ${FAKE_USERS:-}; do
  port=${t%%:*}; rest=${t#*:}; name=${rest%%:*}; pid=${rest#*:}
  echo "LISTEN 0 128 0.0.0.0:$port 0.0.0.0:* users:((\"$name\",pid=$pid,fd=6))"
done
EOF
printf '#!/bin/bash\necho 8\n' >"$BIN/nproc"
cat >"$BIN/timeout" <<'EOF'
#!/bin/bash
# 假 timeout：记下 bash -c 里要连的地址，按「Keeper 是 follower」回答
echo "probe ${@: -1}" >>"$CALLS"
echo "Mode: follower"
EOF
chmod +x "$BIN"/*
export PATH="$BIN:$PATH"

COMPOSE='# 由 Qimen 生成，镜像版本见同目录 .env
x-common: &common
  network_mode: host
  restart: always
  ulimits:
    nofile: { soft: 262144, hard: 262144 }

services:
  keeper:
    <<: *common
    image: ${KEEPER_IMAGE}
    container_name: ch-keeper
    volumes:
      - ./keeper/keeper_config.xml:/etc/clickhouse-keeper/keeper_config.xml:ro
    stop_grace_period: 30s

  clickhouse:
    <<: *common
    image: ${CH_IMAGE}
    container_name: ch-server
    cap_add: [SYS_NICE, NET_ADMIN]
    healthcheck:
      test: ["CMD", "bash", "/healthcheck.sh"]
      interval: 10s
'
base_env() {
  export QIMEN_LAYOUT=local LOCAL_SUBNET=172.30.71 BASE_DIR="$TMP/base" QIMEN_PACK_ID=clickhouse CLUSTER_NAME=ck_cluster
  export QIMEN_NODE_HOST=172.30.71.12 QIMEN_SUFFIX=-2 QIMEN_INSTANCE=2 QIMEN_NODE_ROLES=ch,keeper
  unset FAKE_CREATE_FAIL FAKE_ROUTE FAKE_IP_FAIL FAKE_BUSY FAKE_OURS
  rm -rf "$TMP/base" "$STATE"; mkdir -p "$TMP/base/.incoming" "$STATE"; : >"$CALLS"
  printf '%s' "$COMPOSE" >"$TMP/base/.incoming/docker-compose.yml"
}
F="$TMP/base/.incoming/docker-compose.yml"
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
# 用 ruby 把 YAML 读进来再取值（顺便证明改完之后还是合法的 YAML）
y() { ruby -ryaml -e 'd = YAML.load(File.read(ARGV[0]), aliases: true) rescue YAML.load(File.read(ARGV[0])); v = ARGV[1..-1].inject(d) { |a, k| a.is_a?(Array) ? a[k.to_i] : a[k] }; puts v.is_a?(String) ? v : v.inspect' "$F" "$@" 2>&1; }

echo "== 建内部网络 =="
base_env
expect "第一次：建出来" 0 "已建好内部网络 qimen-172-30-71（172.30.71.0/24）" run remote/local.sh net
grep -q '^docker network create --driver bridge --subnet 172.30.71.0/24 --gateway 172.30.71.1 qimen-172-30-71$' "$CALLS" && ok "网段、网关、名字都对" || bad "建网络的命令不对：$(grep 'network create' "$CALLS")"
: >"$CALLS"
expect "再执行一次：已经有了，不重复建" 0 "已经有了" run remote/local.sh net
grep -q 'network create' "$CALLS" && bad "已有时不该再建" || ok "没有再建"
echo "10.9.0.0/24" >"$STATE/net-qimen-172-30-71"
expect "同名的网络是别的网段：拒绝，让用户换网段" 1 "它的网段是 10.9.0.0/24" run remote/local.sh net
base_env
expect "网段已经在这台服务器的路由表里：拒绝" 1 "已经有人在用" with "FAKE_ROUTE=172.30.71.0/24 dev br-x proto kernel scope link" 'run remote/local.sh net'
grep -q 'network create' "$CALLS" && bad "网段撞了还去建网络" || ok "没有建网络"
expect "只是前缀像（172.30.7.0/24）不算撞" 0 "已建好" with "FAKE_ROUTE=172.30.7.0/24 dev br-y" 'run remote/local.sh net'
base_env
expect "路由表查不了：不敢建" 1 "查不了这台服务器的路由表" with FAKE_IP_FAIL=1 'run remote/local.sh net'
expect "建失败：如实失败" 1 "建不了内部网络" with FAKE_CREATE_FAIL=1 'run remote/local.sh net'
expect "网段写了四段" 1 "要写成前三段" with LOCAL_SUBNET=172.30.71.0 'run remote/local.sh net'
expect "网段里有别的字符" 1 "要写成前三段" with 'LOCAL_SUBNET=172.30.71;reboot' 'run remote/local.sh net'
expect "不是单机集群的部署不能用这个脚本" 1 "只在「单机集群」这种部署方式下用" with QIMEN_LAYOUT=cluster 'run remote/local.sh net'
expect "不认识的用法" 1 "只认 net / compose" run remote/local.sh up

echo "== 改 compose 文件 =="
base_env
expect "数据节点：不对外开端口" 0 "节点 172.30.71.12：容器名加后缀 -2；不对外开端口" run remote/local.sh compose proxy:8123 proxy:9000
[ "$(y name)" = clickhouse-ck_cluster-2 ] && ok "项目名带集群名和节点序号（改完还是合法的 YAML）" || bad "项目名不对：$(y name)"
[ "$(y services net container_name)" = clickhouse-net-2 ] && [ "$(y services net image)" = '${KEEPER_IMAGE}' ] && [ "$(y services net networks cluster ipv4_address)" = 172.30.71.12 ] \
  && ok "多了一个只占地址的 net 容器：用本节点已有的镜像，地址是节点的内部地址" || bad "net 服务不对：$(y services net)"
[ "$(y services net ports)" = nil ] && ok "net 容器没有端口映射" || bad "数据节点不该映射端口：$(y services net ports)"
[ "$(y services keeper network_mode)" = service:net ] && [ "$(y services clickhouse network_mode)" = service:net ] && [ "$(y services clickhouse depends_on)" = '["net"]' ] \
  && ok "其余容器和 net 共用网络，并且等它先起来" || bad "network_mode 不对：$(y services clickhouse network_mode) / $(y services clickhouse depends_on)"
[ "$(y services keeper container_name)" = ch-keeper-2 ] && [ "$(y services clickhouse container_name)" = ch-server-2 ] && ok "容器名带节点的后缀" || bad "容器名不对"
[ "$(y networks cluster name)" = qimen-172-30-71 ] && [ "$(y networks cluster external)" = true ] && ok "用的是事先建好的那个内部网络" || bad "networks 不对：$(y networks)"
[ "$(y services clickhouse cap_add)" = '["SYS_NICE", "NET_ADMIN"]' ] && [ "$(y services keeper stop_grace_period)" = 30s ] && [ "$(y services clickhouse restart)" = always ] && ok "别的设置原样保留" || bad "别的设置被改动了"
cp "$F" "$TMP/once.yml"
expect "再执行一次：不重复改" 0 "已经是单机集群的样子" run remote/local.sh compose proxy:8123
cmp -s "$F" "$TMP/once.yml" && ok "文件没有变" || bad "重复执行又改了一遍"

base_env; export QIMEN_NODE_HOST=172.30.71.14 QIMEN_SUFFIX=-4 QIMEN_NODE_ROLES=proxy
expect "入口节点：端口映射到服务器上" 0 "对外的端口（服务器端口:节点端口）：8123:8123 9000:9000 18405:8405" run remote/local.sh compose proxy:8123 proxy:9000 proxy:18405:8405 proxy:8123 ch:9363
[ "$(y services net ports)" = '["8123:8123", "9000:9000", "18405:8405"]' ] && ok "只映射自己担任的角色的端口；重复的不重复写；可以指定服务器上用另一个端口" || bad "端口映射不对：$(y services net ports)"

base_env; export QIMEN_NODE_HOST=172.30.71.14 QIMEN_SUFFIX=-4 QIMEN_NODE_ROLES=proxy
expect "带条件的端口：参数有值才映射" 0 "对外的端口（服务器端口:节点端口）：8123:8123 8443:8443" with TLS_CERT=site.pem OFF_FLAG=false 'run remote/local.sh compose proxy:8123 ?TLS_CERT:proxy:8443 ?NOT_SET:proxy:9440 ?OFF_FLAG:proxy:9441 ?TLS_CERT:ch:9999'
[ "$(y services net ports)" = '["8123:8123", "8443:8443"]' ] && ok "参数没值、是 false、不是自己角色的都不映射" || bad "带条件的端口映射不对：$(y services net ports)"
base_env; export QIMEN_NODE_HOST=172.30.71.14 QIMEN_SUFFIX=-4 QIMEN_NODE_ROLES=proxy
expect "带条件的写法里参数名不对" 1 "参数名不对" run remote/local.sh compose '?TLS-CERT;x:proxy:8443'
expect "带条件的写法缺了后半截" 1 "要写成「?参数名:角色:端口」" run remote/local.sh compose '?TLS_CERT'
expect "条件成立时后半截照样要检查" 1 "端口写法不对" with TLS_CERT=a.pem 'run remote/local.sh compose ?TLS_CERT:proxy:84x3'
cmp -s "$F" <(printf '%s' "$COMPOSE") && ok "带条件的写法被拒绝时文件没有动" || bad "带条件的写法被拒绝时不该改文件"

base_env
expect "节点地址不在内部网段里" 1 "不在内部网段 172.30.71.0/24 里" with QIMEN_NODE_HOST=10.0.0.11 'run remote/local.sh compose'
expect "节点地址占了网关的位置" 1 "最后一段要在 2～254 之间" with QIMEN_NODE_HOST=172.30.71.1 'run remote/local.sh compose'
expect "节点没有序号（容器名错不开）" 1 "没有序号" with QIMEN_SUFFIX= 'run remote/local.sh compose'
expect "端口参数写法不对" 1 "参数要写成「角色:端口」" run remote/local.sh compose 8123
expect "端口里有别的字符" 1 "端口写法不对" run remote/local.sh compose 'proxy:81;23'
cmp -s "$F" <(printf '%s' "$COMPOSE") && ok "被拒绝时文件没有动" || bad "被拒绝时不该改文件"
rm -f "$F"
expect "还没生成配置" 1 "找不到刚生成的" run remote/local.sh compose
base_env; printf 'services:\n  x:\n    image: a\n' >"$F"
expect "认不出来的 compose 文件：停下，不瞎改" 1 "没有找到预期的那一行 network_mode: host" run remote/local.sh compose
base_env; printf '%s\nnetworks:\n  other: {}\n' "$COMPOSE" >"$F"
expect "文件里已经有 networks：停下" 1 "已经有 networks 一节" run remote/local.sh compose
base_env; printf '%s    depends_on: [keeper]\n' "$COMPOSE" >"$F"
expect "有服务自己写了 depends_on（会盖掉对 net 的依赖）：停下" 1 "自己写了 depends_on" run remote/local.sh compose
base_env; printf '# 注释\nname: rabbitmq-rabbit_prod\n\n%s' "$COMPOSE" >"$F"
expect "文件里已经写了项目名（RabbitMQ / Kafka / RocketMQ 的写法）：换掉，不重复写" 0 "" run remote/local.sh compose
[ "$(grep -c '^name: ' "$F")" = 1 ] && [ "$(y name)" = clickhouse-ck_cluster-2 ] && ok "只有一个项目名，而且带节点序号" || bad "项目名不对：$(grep '^name: ' "$F" | tr '\n' ' ')"
base_env
expect "集群名里有大写和点：项目名换成合规的" 0 "" with CLUSTER_NAME=Prod.CK 'run remote/local.sh compose'
[ "$(y name)" = clickhouse-prod-ck-2 ] && ok "项目名是 clickhouse-prod-ck-2" || bad "项目名不对：$(y name)"

echo "== 五个包生成的 compose 都是 local.sh 认得的写法 =="
for p in clickhouse emqx kafka rocketmq rabbitmq minio; do
  f="$PACKS/$p/remote/render.sh"
  [ "$(grep -c '^  network_mode: host$' "$f")" = 1 ] && ! grep -q '^networks:' "$f" && ! grep -q '^    depends_on:' "$f" && grep -q '^    container_name: ' "$f" \
    && ok "${p}：公共段里一行 network_mode: host，容器名各占一行，没有 networks / depends_on" || bad "$p 的 compose 写法 local.sh 处理不了"
done

echo "== ClickHouse：预检查只看对外的端口，状态和探测连节点自己的地址 =="
base_env
FX="$TMP/fx"; mkdir -p "$FX"; printf 'MemTotal:       16384000 kB\n' >"$FX/meminfo"; printf 'PRETTY_NAME="Rocky Linux 9.4"\n' >"$FX/os-release"
sed -e "s#/proc/meminfo#$FX/meminfo#g" -e "s#/etc/os-release#$FX/os-release#g" -e "s#/proc/#$FX/proc/#g" "$PACK/remote/check-node.sh" >"$TMP/check-node.sh"
mkdir -p "$FX/proc"
chk() { bash "$TMP/check-node.sh" </dev/null; }
# 假容器：add_c <名字> <目录> <运行中> <状态> <ID> <端口映射>
add_c() { printf '%s|%s|%s|%s|%s|%s\n' "$1" "${5:-$(printf 'a%.0s' {1..64})}" "$2" "${3:-true}" "${4:-running}" "${6:-}" >>"$STATE/containers"; }
# 假 /proc/<pid>/cgroup：这个进程在哪个容器里
cg() { mkdir -p "$FX/proc/$1"; echo "0::/system.slice/docker-$2.scope" >"$FX/proc/$1/cgroup"; }
ID1=$(printf '1%.0s' {1..64}); ID2=$(printf '2%.0s' {1..64})
expect "数据节点：服务器上 8123 / 9000 被别人占着也不要紧（节点有自己的地址）" 0 "检查通过" with "FAKE_BUSY=8123 9000 9181" chk
expect "入口节点：对外的端口被占了要拦住" 1 "端口已被别的程序占用： 8123" with QIMEN_NODE_ROLES=proxy "FAKE_BUSY=8123 9181" chk
expect "多机集群照旧：本机的端口被占就拦住" 1 "端口已被别的程序占用" with QIMEN_LAYOUT=cluster "FAKE_BUSY=9181" chk
# ---- 目标机器不一定是新机器 ----
run_chk() { eval "$1"; chk; }
: >"$STATE/containers"
expect "端口被占：说出占用者是谁（进程名）" 1 "占用者：9181（nginx）" with QIMEN_LAYOUT=cluster "FAKE_USERS=9181:nginx:4242" chk
cg 4242 "$ID1"
expect "端口是这套部署的容器在用（重复安装 / 重启）：放行" 0 "端口已被本集群的容器占用（重启场景，正常）： 9181" with QIMEN_LAYOUT=cluster QIMEN_SUFFIX= "FAKE_USERS=9181:clickhouse-server:4242" 'add_c ch-server "$BASE_DIR" true running "$ID1"; chk'
: >"$STATE/containers"
expect "端口是这套部署的容器在用（单机集群：名字带后缀）：放行" 0 "端口已被本集群的容器占用（重启场景，正常）： 8123" with QIMEN_NODE_ROLES=proxy "FAKE_USERS=8123:haproxy:4242" 'add_c ch-haproxy-2 "$BASE_DIR" true running "$ID1"; chk'
: >"$STATE/containers"
cg 4242 "$ID2"
expect "端口是别的容器在用：说是哪个容器" 1 "占用者：9181（容器 other-app）" with QIMEN_LAYOUT=cluster QIMEN_SUFFIX= "FAKE_USERS=9181:nginx:4242" 'add_c other-app /opt/other true running "$ID2"; chk'
: >"$STATE/containers"; rm -rf "$FX/proc"
expect "看不到是哪个进程在听（ss 太老）：我们的容器在跑就当成重启，没在跑就拦住" 1 "看不到是哪个进程" with QIMEN_LAYOUT=cluster QIMEN_SUFFIX= "FAKE_BUSY=9181" chk
expect "看不到进程、但我们的容器在跑：当成重启场景放行" 0 "端口已被本集群的容器占用（重启场景，正常）" with QIMEN_LAYOUT=cluster QIMEN_SUFFIX= "FAKE_BUSY=9181" 'add_c ch-server "$BASE_DIR" true running "$ID1"; chk'
: >"$STATE/containers"
expect "同名的容器不是这套部署的（别的部署 / 别的程序建的）：拦住，说清楚" 1 "已经有一个叫 ch-server-2 的容器（running），不是这套部署创建的" run_chk 'add_c ch-server-2 /opt/other-cluster true running "$ID1"'
: >"$STATE/containers"
expect "同名的容器是这套部署之前起的：接着用" 0 "容器 ch-server-2 是这套部署之前起的：接着用" run_chk 'add_c ch-server-2 "$BASE_DIR" true running "$ID1"'
: >"$STATE/containers"
expect "这台机器上还有别的容器：提醒一句，不拦" 0 "还有别的容器在运行：some-app" with QIMEN_LAYOUT=cluster QIMEN_SUFFIX= 'add_c some-app /opt/some-app true running "$ID2"; chk'
: >"$STATE/containers"
expect "部署目录里有别的东西（不是这套部署放的）：拦住" 1 "部署目录 $BASE_DIR 里已经有别的东西（other.txt）" run_chk 'rm -rf "$BASE_DIR"; mkdir -p "$BASE_DIR"; echo x >"$BASE_DIR/other.txt"'
rm -rf "$BASE_DIR"; mkdir -p "$BASE_DIR/.incoming"; printf '%s' "$COMPOSE" >"$BASE_DIR/.incoming/docker-compose.yml"
expect "部署目录里是这套部署之前放的（.incoming / compose 文件）：接着用" 0 "部署目录 $BASE_DIR 里有这套部署之前放的东西（.incoming）：会接着用" chk
rm -rf "$TMP/data"; mkdir -p "$TMP/data"; echo x >"$TMP/data/other.db"
expect "数据目录里有别的东西（不是这套部署放的）：拦住" 1 "数据目录 $TMP/data 里已经有别的东西（other.db）" with DATA_DIR="$TMP/data" chk
rm -rf "$TMP/data"; mkdir -p "$TMP/data/data" "$TMP/data/lost+found"
expect "数据目录里是这套部署之前的数据（data 子目录）：接着用" 0 "数据目录 $TMP/data 里有这套部署之前放的东西（data）：会接着用" with DATA_DIR="$TMP/data" chk
rm -rf "$TMP/data"; mkdir -p "$TMP/data/lost+found"
expect "数据目录只有新盘自带的 lost+found：不算有东西" 0 "检查通过" with DATA_DIR="$TMP/data" chk
rm -rf "$TMP/data" "$TMP/kdata"; mkdir -p "$TMP/kdata"; echo x >"$TMP/kdata/other"
expect "Keeper 数据目录里有别的东西：拦住" 1 "Keeper 数据目录 $TMP/kdata 里已经有别的东西（other）" with KEEPER_DIR="$TMP/kdata" chk
rm -rf "$TMP/kdata"
# 单机集群入口：端口由 docker-proxy 映射出来（映射的是自己的 net 容器）
: >"$STATE/containers"
expect "单机集群入口：映射端口的是这套部署自己的 net 容器：放行" 0 "端口已被本集群的容器占用（重启场景，正常）： 8123" with QIMEN_NODE_ROLES=proxy "FAKE_USERS=8123:docker-proxy:555" 'add_c clickhouse-net-2 "$BASE_DIR" true running "$ID1" "0.0.0.0:8123->8123/tcp, :::8123->8123/tcp"; chk'
: >"$STATE/containers"
expect "映射端口的 docker-proxy 是别的容器的：拦住，说是哪个容器" 1 "占用者：8123（容器 other-net）" with QIMEN_NODE_ROLES=proxy "FAKE_USERS=8123:docker-proxy:555" 'add_c other-net /opt/other true running "$ID2" "0.0.0.0:8123->8123/tcp"; chk'
: >"$STATE/containers"
: >"$CALLS"
expect "状态：列出本节点的容器和 Keeper 的身份" 0 "Keeper：follower" run remote/status.sh
grep -q 'probe exec 3<>/dev/tcp/172.30.71.12/9181 ' "$CALLS" && ok "连的是节点自己的内部地址" || bad "状态没有连节点的地址：$(grep probe "$CALLS")"
grep -q 'docker exec -i ch-server-2 ' "$CALLS" && ok "进的是带后缀的容器（ch-server-2）" || bad "容器名没有带后缀：$(grep 'docker exec' "$CALLS")"
: >"$CALLS"
expect "探测 Keeper 身份" 0 "follower" run probe/keeper-mode.sh
grep -q '/dev/tcp/172.30.71.12/9181' "$CALLS" && ok "探测也连节点自己的地址" || bad "探测没有连节点的地址"
: >"$CALLS"
( unset QIMEN_SUFFIX QIMEN_INSTANCE; export QIMEN_LAYOUT=cluster QIMEN_NODE_HOST=10.0.0.11; run remote/status.sh >/dev/null 2>&1 )
grep -q '/dev/tcp/127.0.0.1/9181' "$CALLS" && grep -q 'docker exec -i ch-server ' "$CALLS" && ok "多机集群照旧：连 127.0.0.1，容器名不带后缀" || bad "多机集群的行为变了：$(cat "$CALLS" | tr '\n' ';')"

echo "== ClickHouse：TLS 证书（用户自己提供的） =="
cmp -s "$PACK/remote/certs.sh" "$PACKS/emqx/remote/certs.sh" && ok "检查证书的脚本和 EMQX 包里的一字不差（它的用例在 pack-emqx-scripts.sh 里）" || bad "remote/certs.sh 和 EMQX 包里的不一样（几个包要一起改）"
base_env
expect "入口节点、开了 TLS：对外的安全端口被占了也要拦住" 1 "端口已被别的程序占用： 8443" with QIMEN_NODE_ROLES=proxy TLS_CERT=a.crt "FAKE_BUSY=8443" chk
expect "入口节点、没开 TLS：8443 被占不要紧" 0 "检查通过" with QIMEN_NODE_ROLES=proxy "FAKE_BUSY=8443 9440" chk
expect "单机集群的数据节点：安全端口在内部地址上，被占不要紧" 0 "检查通过" with TLS_CERT=a.crt "FAKE_BUSY=8443 9440" chk
expect "多机集群的数据节点、开了 TLS：安全端口被占要拦住" 1 "端口已被别的程序占用： 9440" with QIMEN_LAYOUT=cluster TLS_CERT=a.crt "FAKE_BUSY=9440" chk
# 只取 node-prepare.sh 里「算要放行哪些端口」的那一段来执行（到「带 VIP 的 proxy 才装 keepalived」之前）
ports_of() { ( eval "$(awk '/^# 要放行的端口/{f=1} /^# 带 VIP 的 proxy 才装 keepalived/{f=0} f' "$PACK/remote/node-prepare.sh")"; echo "ports=[$(echo $PORTS | tr ' ' '\n' | sort -n | tr '\n' ' ')]" ); }
expect "放行防火墙：多机集群的 ClickHouse 节点多放行两个安全端口" 0 "ports=[8123 8443 9000 9009 9363 9440 ]" with ROLES=ch PORTS= QIMEN_LAYOUT=cluster TLS_CERT=a.crt ports_of
expect "放行防火墙：单机集群只放行入口的（含两个安全端口）" 0 "ports=[8123 8405 8443 9000 9440 ]" with ROLES=proxy PORTS= TLS_CERT=a.crt ports_of
expect "放行防火墙：没开 TLS 时不放行安全端口" 0 "ports=[8123 8405 9000 ]" with ROLES=proxy PORTS= ports_of
awk '/^id = "localize"$/{f=1; next} f && /^id = /{exit} f && /^args = /{print; exit}' "$PACK/pack.toml" | grep -q '"?TLS_CERT:proxy:${PROXY_HTTPS_PORT}", "?TLS_CERT:proxy:${PROXY_TCP_SECURE_PORT}"' && ok "单机集群：选了证书才把入口的两个安全端口映射出来" || bad "单机集群没有按条件映射 TLS 端口"
for c in install reconfigure; do
  awk -v c="$c" '$0 == "id = \"" c "\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"cert-upload", "key-upload", "ca-upload", "certs", "render"' && ok "${c}：先传证书、检查，再生成配置" || bad "${c} 的步骤里证书没有排在生成配置之前"
done
ku=$(awk '/^id = "key-upload"$/{f=1; next} f && /^id = /{exit} f && /^on = /{print; exit}' "$PACK/pack.toml")
[ "$ku" = 'on = ["ch"]' ] && ok "私钥只传到 ClickHouse 节点（入口和 Keeper 不拿）" || bad "私钥上传的范围不对：${ku}"

INV="10.0.0.11 22 ch,keeper 1 1 1
10.0.0.12 22 ch,keeper 1 2 2
10.0.0.13 22 keeper - - 3
10.0.0.21 22 proxy - - -"
inv() { ( export QIMEN_LAYOUT=cluster QIMEN_NODES="$INV" CH_HTTP_PORT=8123 CH_TCP_PORT=9000 CH_INTERSERVER_PORT=9009 CH_METRICS_PORT=9363 KEEPER_PORT=9181 KEEPER_RAFT_PORT=9234 KEEPER_METRICS_PORT=9364 \
  PROXY_HTTP_PORT=8123 PROXY_TCP_PORT=9000 PROXY_STATS_PORT=8405 DEFAULT_PASSWORD=Admin_1234 APP_USER=app APP_PASSWORD=App_1234 RO_USER=reader RO_PASSWORD=Reader_1234 \
  INTERSERVER_PASSWORD=Inter_1234 CLUSTER_SECRET=Secret_1234 HAPROXY_STATS_PASSWORD=Stats_1234 ALLOW_NETWORKS=::/0 BASE_DIR=/opt/chcluster DATA_DIR=/data/clickhouse KEEPER_DIR=/data/clickhouse-keeper VRRP_PASS=vrrpPass CH_IMAGE=clickhouse/clickhouse-server:25.8 KEEPER_IMAGE=clickhouse/clickhouse-keeper:25.8 HAPROXY_IMAGE=haproxy:2.8-alpine CLUSTER_NAME=ck_cluster
  unset QIMEN_SUFFIX QIMEN_INSTANCE; for kv in "$@"; do export "$kv"; done; bash "$PACK/remote/check-inventory.sh" </dev/null ); }
if inv >/dev/null 2>&1; then
  expect "选了证书没选私钥" 1 "选了 TLS 证书却没有选私钥" inv TLS_CERT=a.crt
  expect "只选了私钥" 1 "却没有选 TLS 证书" inv TLS_KEY=a.key
  expect "要求客户端证书却没有 CA" 1 "就必须选 CA 证书" inv TLS_CERT=a.crt TLS_KEY=a.key TLS_VERIFY_PEER=true
  expect "证书和私钥都选了：通过" 0 "" inv TLS_CERT=a.crt TLS_KEY=a.key
  expect "TLS 端口和别的端口重复" 1 "TLS 的端口 9181 和别的端口重复了" inv TLS_CERT=a.crt TLS_KEY=a.key CH_HTTPS_PORT=9181
  expect "两个安全端口相同" 1 "不能相同" inv TLS_CERT=a.crt TLS_KEY=a.key CH_HTTPS_PORT=9440
  expect "没开 TLS 时不查这些端口" 0 "" inv CH_HTTPS_PORT=9181
  MIXED_INV="10.0.0.11 22 ch,keeper,proxy 1 1 1
10.0.0.12 22 ch,keeper,proxy 1 2 2
10.0.0.13 22 keeper - - 3"
  # 入口和 ClickHouse 同机时，不加密的那两对端口本来就要错开（原有的规则）；这里把它们错开，只看加密的那两对
  mixed() { inv "QIMEN_NODES=$MIXED_INV" VIP=10.0.0.100 VIP_IFACE=eth0 PROXY_HTTP_PORT=18123 PROXY_TCP_PORT=19000 "$@"; }
  if mixed >/dev/null 2>&1; then
    expect "入口和 ClickHouse 同机、开了 TLS：加密的两对端口也要错开" 1 "入口 HTTPS 端口不能和 ClickHouse HTTPS 端口相同（8443）" mixed TLS_CERT=a.crt TLS_KEY=a.key
    expect "错开之后通过" 0 "" mixed TLS_CERT=a.crt TLS_KEY=a.key PROXY_HTTPS_PORT=18443 PROXY_TCP_SECURE_PORT=19440
    expect "同机但没开 TLS：不查" 0 "" mixed
  else
    echo "  [跳过] 入口和 ClickHouse 同机的基准清单没过校验：$(mixed 2>&1 | tail -1)"
  fi
else
  bad "基准清单没过校验，TLS 的校验用例没法跑：$(inv 2>&1 | tail -2)"
fi

# 关掉 TLS 之后重新同步：节点上以前的证书和私钥要清掉（apply-config.sh 本来就会删「这次不再生成的旧文件」）
AB="$TMP/apply"; rm -rf "$AB"; mkdir -p "$AB/clickhouse/tls" "$AB/clickhouse/config.d" "$AB/.incoming/clickhouse/config.d"
echo OLDKEY >"$AB/clickhouse/tls/node.key"; echo old >"$AB/clickhouse/config.d/openssl.xml"; echo old >"$AB/clickhouse/config.d/network.xml"
echo new >"$AB/.incoming/clickhouse/config.d/network.xml"; echo "x: 1" >"$AB/.incoming/docker-compose.yml"; echo "A=1" >"$AB/.incoming/.env"
# macOS 上 chown 在 /usr/sbin 里（节点是 Linux，在 /usr/bin）：测试时把它补进 PATH
if PATH="$PATH:/usr/sbin:/sbin" bash "$PACK/remote/apply-config.sh" --base-dir "$AB" --owner "$(id -u):$(id -g)" </dev/null >"$TMP/apply.log" 2>&1; then
  [ ! -e "$AB/clickhouse/tls/node.key" ] && [ ! -e "$AB/clickhouse/config.d/openssl.xml" ] && [ "$(cat "$AB/clickhouse/config.d/network.xml")" = new ] \
    && ok "关掉 TLS 后重新同步：节点上的私钥和 openssl.xml 清掉了，别的配置换成新的" || bad "关掉 TLS 之后旧私钥还留在节点上：$(ls "$AB/clickhouse/tls" 2>/dev/null)"
else
  bad "apply-config.sh 没跑成：$(tail -2 "$TMP/apply.log")"
fi

echo "== Keeper 探测（probe/keeper-quorum.sh）：单节点报的是 standalone，也算就绪 =="
# 一个假 Keeper：每来一个连接，按顺序回一个身份（写在 $TMP/kq-modes 里，一行一个；「down」= 不回话直接断开）
KQB="$TMP/kq-bin"; mkdir -p "$KQB"
printf '#!/bin/bash\nshift\nexec "$@"\n' >"$KQB/timeout"; chmod +x "$KQB/timeout"   # macOS 没有 timeout
cat >"$TMP/kq-server.py" <<'EOF2'
import socket, sys
modes_file, port_file = sys.argv[1], sys.argv[2]
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 0)); s.listen(8)
open(port_file, "w").write(str(s.getsockname()[1]))
while True:
    c, _ = s.accept()
    try:
        lines = [l for l in open(modes_file).read().split("\n") if l]
        mode = lines[0] if lines else "down"
        open(modes_file, "w").write("\n".join(lines[1:]) + "\n")
        c.recv(16)
        if mode != "down":
            c.sendall(("ClickHouse Keeper version: v25.8\nMode: %s\nNode count: 5\n" % mode).encode())
    finally:
        c.close()
EOF2
: >"$TMP/kq-modes"; rm -f "$TMP/kq-port"
python3 "$TMP/kq-server.py" "$TMP/kq-modes" "$TMP/kq-port" & KQPID=$!
trap 'kill "$KQPID" 2>/dev/null || true; rm -rf "$TMP"' EXIT   # 接着原来的清理（同一个信号只能挂一个 trap）
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s "$TMP/kq-port" ] && break; sleep 0.3; done
KQPORT=$(cat "$TMP/kq-port" 2>/dev/null || true)
kq() { # $1 = 各台的身份（空格分隔，按节点清单的先后）  $2 = 期望的退出码  $3 = 期望的话  $4 = 说明
  local modes=$1 want=$2 text=$3 what=$4 nodes="" out rc m
  for m in $modes; do nodes="${nodes}127.0.0.1 22 ch,keeper"$'\n'; done
  printf '%s\n' $modes >"$TMP/kq-modes"
  out=$(PATH="$KQB:$PATH" KEEPER_PORT=$KQPORT QIMEN_NODES="$nodes" bash "$PACK/probe/keeper-quorum.sh" 2>&1 </dev/null); rc=$?
  if [ "$rc" = "$want" ] && printf '%s' "$out" | grep -qF -- "$text"; then ok "$what"; else bad "${what}：退出码 ${rc}（期望 ${want}），输出：${out}"; fi
}
if [ -n "$KQPORT" ]; then
  kq "standalone" 0 "Keeper 就绪：单节点（standalone）" "只有 1 台 Keeper、报 standalone：就绪（单节点部署就是这样）"
  kq "leader follower follower" 0 "Keeper 就绪：1 leader + 2 follower" "3 台：1 个 leader + 2 个 follower：就绪"
  kq "follower follower follower" 1 "leader 0 个" "3 台都是 follower（还没选出 leader）：没就绪"
  kq "standalone standalone standalone" 1 "3 台是 standalone（没有加进集群" "3 台各自 standalone（没组成集群）：没就绪，不能当成好的"
  kq "leader standalone follower" 1 "1 台是 standalone" "有一台没加进集群：没就绪"
  kq "leader down follower" 1 "无响应" "有一台不回话：没就绪"
  kq "down" 1 "所有 keeper 都没有响应" "唯一的一台不回话：没就绪"
else
  bad "假 Keeper 没起来，Keeper 探测没有测"
fi
kill "$KQPID" 2>/dev/null; wait "$KQPID" 2>/dev/null || true

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
