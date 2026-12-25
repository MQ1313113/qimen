#!/usr/bin/env bash
# 离线测试 Redis 部署包（src-tauri/packs/redis）里的节点脚本：用假的 docker 模拟容器和容器里的 redis-cli
# （有状态：建集群、加节点、主从切换都会改一份「cluster nodes」），把拓扑规划的各种拒绝、生成配置和启动实例、
# 建集群 / 扩容、状态和健康检查、滚动重启的先后顺序、主节点归位、探测的三种结果、启停、销毁、预检都跑一遍。
# 不连任何主机，不往仓库里写东西。证明不了真实 Docker / Redis 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-redis-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/redis"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-redis-scripts.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
check() { local what=$1; shift; if "$@"; then ok "$what"; else bad "$what"; fi; }
# expect <说明> <期望退出码> <输出里要有的文字（可空）> <命令…>
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  ok "$what"
}

# ---------------- 假命令 ----------------
BIN="$TMP/bin"; mkdir -p "$BIN"
STATE="$TMP/state"; mkdir -p "$STATE"
export STATE CALLS="$TMP/calls.log"
: >"$CALLS"

cat >"$BIN/docker" <<'EOS2'
#!/bin/bash
# 假 docker。容器的状态在 $STATE/c/<容器名>（running / stopped）；集群的状态在 $STATE/nodes（cluster nodes 的格式）。
echo "docker $*" >>"$CALLS"
mkdir -p "$STATE/c"
N="$STATE/nodes"
last="${@: -1}"
# 假容器 ID：64 位十六进制（名字算出来，同一个名字每次都一样）
id64() { local h; h=$(printf '%s' "$1" | md5); echo "$h$h"; }
case "$1" in
  version) [ -z "${FAKE_NO_DOCKER_DAEMON:-}" ] || exit 1; echo 27.3.1; exit 0 ;;
  ps) case "$*" in
        *'{{.ID}} {{.Names}}'*) for f in "$STATE"/c/*; do [ -f "$f" ] && [ "$(cat "$f")" = running ] && echo "$(id64 "$(basename "$f")") $(basename "$f")"; done ;;
        *) for f in "$STATE"/c/*; do [ -f "$f" ] && [ "$(cat "$f")" = running ] && basename "$f"; done ;;
      esac; exit 0 ;;
  image) [ -z "${FAKE_NO_IMAGE:-}" ] || [ -f "$STATE/image-loaded" ]; exit $? ;;
  load) [ -z "${FAKE_LOAD_FAIL:-}" ] || exit 1; [ -n "${FAKE_LOAD_OTHER:-}" ] || : >"$STATE/image-loaded"; exit 0 ;;
  pull) exit "${FAKE_PULL_RC:-0}" ;;
  # 和真的一样：查不到容器时往标准输出打一个空行、报错走标准错误、退出码非 0（新版 Docker 的行为）
  inspect) [ -f "$STATE/c/$last" ] || { echo; echo "Error response from daemon: No such container: $last" >&2; exit 1; }
    # 容器的内存上限（字节）：$STATE/mem/<容器名> 里记的是 MB，没有 = 0（不限制）
    case "$*" in *HostConfig.Memory*) [ -z "${FAKE_INSPECT_MEM_FAIL:-}" ] || exit 1; echo $(( $(cat "$STATE/mem/$last" 2>/dev/null || echo 0) * 1048576 )); exit 0 ;; esac
    # 标签 redis-cluster：$STATE/label/<容器名> 里记（没有 = 就是本集群的 CLUSTER_NAME，和 instances.sh 起的一样）
    case "$*" in *redis-cluster*) cat "$STATE/label/$last" 2>/dev/null || echo "${CLUSTER_NAME:-}"; exit 0 ;; esac
    case "$*" in *'.Id'*) id64 "$last"; exit 0 ;; esac
    case "$*" in *State.Running*) if [ "$(cat "$STATE/c/$last")" = running ]; then echo true; else echo false; fi; exit 0 ;; esac
    case "$*" in *State.Status*) if [ "$(cat "$STATE/c/$last")" = running ]; then echo running; else echo exited; fi; exit 0 ;; esac
    if [ "$(cat "$STATE/c/$last")" = running ]; then echo true; else echo false; fi; exit 0 ;;
  run) [ -z "${FAKE_RUN_FAIL:-}" ] || { echo "docker: Error response from daemon: driver failed programming external connectivity" >&2; exit 125; }; name=""; mem=""; while [ $# -gt 0 ]; do [ "$1" = --name ] && name=$2; [ "$1" = --memory ] && mem=${2%m}; shift; done; echo running >"$STATE/c/$name"; mkdir -p "$STATE/mem"; [ -z "$mem" ] || echo "$mem" >"$STATE/mem/$name"; echo cid; exit 0 ;;
  update) [ -z "${FAKE_UPDATE_FAIL:-}" ] || { echo "Error response from daemon: Cannot update container: memory limit below current usage" >&2; exit 1; }
    [ -f "$STATE/c/$last" ] || { echo "No such container: $last" >&2; exit 1; }
    mem=""; while [ $# -gt 0 ]; do [ "$1" = --memory ] && mem=${2%m}; shift; done; mkdir -p "$STATE/mem"; [ -z "$mem" ] || echo "$mem" >"$STATE/mem/$last"; exit 0 ;;
  stats) [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
    for a in "$@"; do case "$a" in rc-*) printf '%s\t%s\t%s\n' "$a" "120.5MiB / $(cat "$STATE/mem/$a" 2>/dev/null || echo 0)MiB" "11.77%" ;; esac; done; exit 0 ;;
  start|restart) [ -f "$STATE/c/$last" ] || { echo "No such container: $last" >&2; exit 1; }; echo running >"$STATE/c/$last"; exit 0 ;;
  stop) [ -f "$STATE/c/$last" ] || { echo "No such container: $last" >&2; exit 1; }; echo stopped >"$STATE/c/$last"; exit 0 ;;
  rm) rm -f "$STATE/c/$last"; exit 0 ;;
  logs) echo "fake log line"; exit 0 ;;
  exec)
    # exec 的选项：-i（接标准输入）、-e 变量名（把这个环境变量带进容器）。去掉之后参数的位置和原来一样
    shift; EI=0; EAUTH=0
    while :; do case "${1:-}" in -i) EI=1; shift ;; -e) if [ "$2" = REDISCLI_AUTH ]; then EAUTH=1; fi; shift 2 ;; *) break ;; esac; done
    set -- exec "$@" ;;
  *) exit 0 ;;
esac
# exec <容器> sh -c <脚本> sh <参数…>
c=$2
[ "$(cat "$STATE/c/$c" 2>/dev/null)" = running ] || { echo "Error response from daemon: container $c is not running" >&2; exit 1; }
script=$5; shift 6
id_of() { echo "id-$1"; }                      # 节点 ID：id-<主机>:<端口>
line_of() { awk -v hp="$1" '{split($2, a, "@"); if (a[1] == hp) print}' "$N" 2>/dev/null; }
case "$script" in
  *"--cluster create"*)
    [ -z "${FAKE_CREATE_FAIL:-}" ] || { echo "[ERR] Node is not empty" >&2; exit 1; }
    : >"$N"; n=0
    for hp in "$@"; do
      case "$hp" in --*) continue ;; esac
      echo "$(id_of "$hp") $hp@1${hp#*:} master - 0 0 $n connected slots-$n" >>"$N"; n=$((n + 1))
    done
    echo "[OK] All 16384 slots covered."; exit 0 ;;
  *"--cluster add-node"*"--cluster-slave"*)
    echo "$(id_of "$1") $1@1${1#*:} slave $3 0 0 1 connected" >>"$N"; exit 0 ;;
  *"--cluster add-node"*)
    echo "$(id_of "$1") $1@1${1#*:} master - 0 0 9 connected" >>"$N"; exit 0 ;;
  *"--cluster rebalance"*)
    [ -z "${FAKE_REBALANCE_FAIL:-}" ] || exit 1
    awk '$3 ~ /master/ && NF < 9 { print $0, "slots-moved"; next } { print }' "$N" >"$N.t" && mv "$N.t" "$N"; exit 0 ;;
  *"--cluster check"*) exit "${FAKE_CHECK_RC:-0}" ;;
esac
# 其余都是：redis-cli -h <主机> -p <端口> <命令…>
h=$1; p=$2; shift 2
hp="$h:$p"
[ ! -f "$STATE/$h.$p.down" ] || { echo "Could not connect to Redis at $hp: Connection refused" >&2; exit 1; }
# 带密码的实例（$STATE/pw/<主机>.<端口> 在才查，里面是它运行中的密码）：
# 客户端给的密码 = 带了 -e REDISCLI_AUTH 就是那个环境变量，否则是执行 redis-cli 的那个容器里 redis.conf 的 requirepass。对不上和真的一样回 NOAUTH
if [ -f "$STATE/pw/$h.$p" ]; then
  if [ "$EAUTH" = 1 ]; then offered=${REDISCLI_AUTH:-}; else offered=$(sed -n 's/^requirepass "\(.*\)"$/\1/p' "$DATA_DIR/${c##*-}/conf/redis.conf" 2>/dev/null | head -n 1); fi
  if [ "$offered" != "$(cat "$STATE/pw/$h.$p")" ]; then echo "NOAUTH Authentication required."; exit 0; fi
fi
# 没有命令、接了标准输入：从标准输入一行一条命令地读（改密码走这条路，密码不上命令行）
if [ "$#" = 0 ] && [ "$EI" = 1 ]; then
  mkdir -p "$STATE/ma" "$STATE/pw"
  while IFS= read -r line; do
    case "$line" in
      'CONFIG SET masterauth "'*) v=${line#*\"}; v=${v%\"}; printf '%s' "$v" >"$STATE/ma/$h.$p"; echo OK ;;
      'CONFIG SET requirepass "'*)
        n=$(cat "$STATE/setpw-count" 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" >"$STATE/setpw-count"
        if { [ -n "${FAKE_SETPW_FAIL_AT:-}" ] && [ "$n" = "$FAKE_SETPW_FAIL_AT" ]; } || { [ -n "${FAKE_SETPW_FAIL_FROM:-}" ] && [ "$n" -ge "$FAKE_SETPW_FAIL_FROM" ]; }; then
          echo "ERR CONFIG SET failed (possibly related to argument 'requirepass') - 模拟的失败"
        else
          v=${line#*\"}; v=${v%\"}; printf '%s' "$v" >"$STATE/pw/$h.$p"; echo OK
        fi ;;
      *) echo "ERR unknown command" ;;
    esac
  done
  exit 0
fi
flags=$(line_of "$hp" | awk '{print $3}')
# -c：集群模式（跟着 MOVED 跳到对的分片）。记一笔，测试要看集群时带没带它
cmode=0
if [ "${1:-}" = -c ]; then cmode=1; shift; fi
case "${1:-}" in
  set | get | del)
    # 只给这三条记一笔（别的命令已经在 docker exec 那一行里了，再记会把别的用例数乱）
    if [ "$cmode" = 1 ]; then echo "CLI -c $*" >>"$CALLS"; else echo "CLI $*" >>"$CALLS"; fi
    # 和真的一样：Cluster 里不带 -c 去别的分片的键会回 MOVED（这里简单处理成：有集群又没带 -c 就回 MOVED）
    if [ -s "$N" ] && [ -z "${FAKE_STANDALONE:-}" ] && [ "$cmode" = 0 ]; then echo "MOVED 866 10.0.0.12:7000"; exit 0; fi
    mkdir -p "$STATE/keys"; kf="$STATE/keys/$(printf '%s' "$2" | tr -c 'A-Za-z0-9_.-' '_')"
    case "$1" in
      set)
        [ -z "${FAKE_SET_FAIL:-}" ] || { echo "READONLY You can't write against a read only replica."; exit 0; }
        n=$(cat "$STATE/set-count" 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" >"$STATE/set-count"
        if [ -n "${FAKE_SET_FAIL_AT:-}" ] && [ "$n" = "$FAKE_SET_FAIL_AT" ]; then echo "CLUSTERDOWN The cluster is down"; exit 0; fi
        printf '%s' "$3" >"$kf"; echo OK ;;
      get) if [ -n "${FAKE_GET_WRONG:-}" ]; then echo "somebody-else"; elif [ -f "$kf" ]; then cat "$kf"; echo; else echo; fi ;;
      del) if [ -n "${FAKE_DEL_FAIL:-}" ]; then echo 0; elif [ -f "$kf" ]; then rm -f "$kf"; echo 1; else echo 0; fi ;;
    esac
    exit 0 ;;
esac
case "$*" in
  ping) echo PONG ;;
  "config get maxclients") if [ -n "${FAKE_NO_CONFIG:-}" ]; then echo "ERR unknown command 'config', with args beginning with: 'get' 'maxclients'"; else printf 'maxclients\n50000\n'; fi ;;
  "cluster info")
    if [ -s "$N" ]; then a=16384; else a=0; fi
    printf 'cluster_state:%s\ncluster_slots_assigned:%s\ncluster_slots_ok:%s\ncluster_slots_pfail:0\ncluster_slots_fail:0\ncluster_known_nodes:%s\ncluster_size:3\n' \
      "$(cat "$STATE/cluster_state" 2>/dev/null || echo ok)" "$a" "$(cat "$STATE/slots_ok" 2>/dev/null || echo "$a")" "$(wc -l <"$N" 2>/dev/null | tr -d ' ')" ;;
  "cluster nodes") [ -z "${FAKE_NODES_FAIL:-}" ] || { echo "ERR 模拟的意外失败" >&2; exit 1; }; cat "$N" 2>/dev/null ;;
  "cluster myid") id_of "$hp" ;;
  "cluster failover")
    # 让这个从节点接管：它变成主（拿走槽位），原来的主变成它的从
    me=$(id_of "$hp"); m=$(line_of "$hp" | awk '{print $4}')
    [ -n "$m" ] && [ "$m" != - ] || { echo "ERR You should send CLUSTER FAILOVER to a replica" >&2; exit 1; }
    [ -z "${FAKE_FAILOVER_STUCK:-}" ] || { echo OK; exit 0; }
    awk -v me="$me" -v m="$m" '
      $1 == m  { slots = ""; for (i = 9; i <= NF; i++) slots = slots " " $i; old = $0 }
      { rows[NR] = $0 }
      END {
        for (i = 1; i <= NR; i++) {
          n = split(rows[i], f, " ")
          if (f[1] == me) print f[1], f[2], "master", "-", f[5], f[6], f[7], f[8] slots
          else if (f[1] == m) print f[1], f[2], "slave", me, f[5], f[6], f[7], f[8]
          else if (f[4] == m) { f[4] = me; print f[1], f[2], f[3], f[4], f[5], f[6], f[7], f[8] }
          else print rows[i]
        }
      }' "$N" >"$N.t" && mv "$N.t" "$N"
    echo OK ;;
  info | "info replication" | "info server")
    if [ -n "${FAKE_STANDALONE:-}" ]; then
      # 单机版：不是 Cluster，自己就是主
      printf 'redis_version:7.4.1\nredis_mode:%s\nrole:master\nloading:%s\nused_memory_human:1.50M\nmaxmemory_human:9.60G\nconnected_clients:3\ninstantaneous_ops_per_sec:12\nrdb_last_bgsave_status:%s\naof_enabled:1\naof_last_write_status:ok\ndb0:keys=42,expires=0,avg_ttl=0\n' "${FAKE_MODE:-standalone}" "${FAKE_LOADING:-0}" "${FAKE_RDB:-ok}"
      exit 0
    fi
    case "$flags" in
      *master*) echo "role:master" ;;
      *) mid=$(line_of "$hp" | awk '{print $4}'); mhp=$(awk -v m="$mid" '$1 == m {split($2, a, "@"); print a[1]}' "$N")
         printf 'role:slave\nmaster_host:%s\nmaster_port:%s\nmaster_link_status:%s\n' "${mhp%:*}" "${mhp#*:}" "${FAKE_LINK:-up}" ;;
    esac
    printf 'loading:0\nused_memory_human:1.50M\nmaxmemory_human:4.00G\nconnected_clients:3\ninstantaneous_ops_per_sec:12\n' ;;
esac
exit 0
EOS2
printf '#!/bin/bash\nexit 0\n' >"$BIN/sleep"
printf '#!/bin/bash\necho "chown $*" >>"$CALLS"\n' >"$BIN/chown"
chmod +x "$BIN"/*
export PATH="$BIN:$PATH"

H3="10.0.0.11 22 redis
10.0.0.12 22 redis
10.0.0.13 22 redis"
H5="$H3
10.0.0.14 22 redis
10.0.0.15 22 redis"
PW=Redis_Pass_1234567

base_env() {
  export CLUSTER_NAME=rc DATA_DIR="$TMP/data" MASTERS=3 REPLICAS_PER_MASTER=1 BASE_PORT=7000 ALLOW_NON_HA=false
  export REDIS_IMAGE=redis:7.4 REDIS_UID=999 REDIS_PASSWORD=$PW DISABLE_COMMANDS="FLUSHALL FLUSHDB KEYS" TZ_NAME=Asia/Shanghai
  export MAXMEMORY_PER_NODE="" MEM_RATIO=0.6 MEM_LIMIT_FACTOR=1.5 MAXMEMORY_POLICY=allkeys-lru PERSISTENCE=both IO_THREADS="" MAXCLIENTS=50000
  export INSTALL_DOCKER=true OS_TUNE=true FIREWALL_MANAGE=true DOCKER_REPO=https://download.docker.com REGISTRY_MIRROR="" ALLOW_CIDR=""
  export QIMEN_NODES="$H3" QIMEN_NODE_HOST=10.0.0.11 QIMEN_NODE_ROLES=redis QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=16384
  export QIMEN_COLLECT_TOPO="10.0.0.11 -
10.0.0.12 -
10.0.0.13 -"
  unset TLS_CERT TLS_KEY TLS_CA TLS_VERIFY_PEER TLS_BASE_PORT FAKE_LISTEN
  unset FAKE_SET_FAIL FAKE_SET_FAIL_AT FAKE_GET_WRONG FAKE_DEL_FAIL
  unset MEM_LIMIT_MB NEW_PASSWORD ACCOUNT FAKE_UPDATE_FAIL FAKE_STATS_FAIL FAKE_INSPECT_MEM_FAIL FAKE_SETPW_FAIL_AT FAKE_SETPW_FAIL_FROM FAKE_NO_CONFIG
  unset STANDALONE FAKE_STANDALONE FAKE_MODE FAKE_LOADING FAKE_RDB IMAGE_TAR FAKE_LOAD_FAIL FAKE_LOAD_OTHER FAKE_NO_IMAGE FAKE_PULL_RC FAKE_CREATE_FAIL FAKE_REBALANCE_FAIL FAKE_CHECK_RC FAKE_NODES_FAIL FAKE_FAILOVER_STUCK FAKE_LINK FAKE_NO_DOCKER_DAEMON PURGE_DATA
  rm -rf "$TMP/data" "$STATE"; mkdir -p "$STATE"; : >"$CALLS"
}
# 标准输入给空的：引擎执行节点脚本时就是这样，脚本不该等着读它
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
at() { grep -n -- "$1" "$CALLS" | head -1 | cut -d: -f1; }
TOPO6="0;master;10.0.0.11;7000,1;master;10.0.0.12;7000,2;master;10.0.0.13;7000,0;replica;10.0.0.12;7001,1;replica;10.0.0.13;7001,2;replica;10.0.0.11;7001"
# 准备好「已经规划过」的状态：拓扑文件在，6 个容器在运行（这台测试机扮演所有主机，容器名只按端口分）
planned() { base_env; run remote/plan.sh >/dev/null 2>&1 || bad "准备拓扑失败"; mkdir -p "$STATE/c"; echo running >"$STATE/c/rc-7000"; echo running >"$STATE/c/rc-7001"; : >"$CALLS"; }
# 准备好「集群已经建好」的状态
built() { planned; run remote/create.sh >/dev/null 2>&1 || bad "准备集群失败"; : >"$CALLS"; }

echo "== 读取和规划拓扑 =="
base_env
expect "没有拓扑文件时输出 -" 0 "-" run remote/topo-read.sh
expect "预览：给出分布，不保存" 0 "只是预览，没有保存任何东西" run remote/plan-preview.sh
[ ! -e "$TMP/data/topology.txt" ] && ok "预览没有写拓扑文件" || bad "预览不该写拓扑文件"
expect "规划 3 主 3 从并保存" 0 "高可用校验通过" run remote/plan.sh
[ "$(run remote/topo-read.sh)" = "$TOPO6" ] && ok "保存下来的拓扑读回来是一行（同一分片的主从不在同一台）" || bad "读回的拓扑不对：$(run remote/topo-read.sh)"
[ "$(stat -f %Lp "$TMP/data/topology.txt" 2>/dev/null || stat -c %a "$TMP/data/topology.txt")" = 600 ] && ok "拓扑文件权限是 600" || bad "拓扑文件权限不对"
cp "$TMP/data/topology.txt" "$TMP/topo.before"
ALL="10.0.0.11 $TOPO6
10.0.0.12 $TOPO6
10.0.0.13 $TOPO6"
expect "再规划一次：没有新增" 0 "共 6 个实例" with "QIMEN_COLLECT_TOPO=$ALL" 'run remote/plan.sh'
cmp -s "$TMP/data/topology.txt" "$TMP/topo.before" && ok "拓扑文件内容不变" || bad "重复规划改动了拓扑"
expect "新主机（本机没有拓扑）用别的主机上的那份" 0 "共 6 个实例" with QIMEN_NODE_HOST=10.0.0.13 DATA_DIR="$TMP/data-new" "QIMEN_COLLECT_TOPO=10.0.0.11 $TOPO6
10.0.0.12 $TOPO6
10.0.0.13 -" 'run remote/plan.sh'
cmp -s "$TMP/data-new/topology.txt" "$TMP/topo.before" && ok "新主机上保存的和别的主机一样" || bad "新主机上的拓扑不一样"
rm -rf "$TMP/data-new"
expect "上次扩容只在一部分主机上保存成功（一份是另一份的开头）：用长的那份" 0 "共 8 个实例" with MASTERS=4 ALLOW_NON_HA=true "QIMEN_COLLECT_TOPO=10.0.0.11 $TOPO6
10.0.0.12 $TOPO6,3;master;10.0.0.11;7002,3;replica;10.0.0.12;7002
10.0.0.13 $TOPO6" 'run remote/plan.sh'
expect "两台主机上的拓扑对不上：拒绝" 1 "保存的拓扑对不上" with "QIMEN_COLLECT_TOPO=10.0.0.11 $TOPO6
10.0.0.12 0;master;10.0.0.12;7000,1;master;10.0.0.11;7000" 'run remote/plan.sh'
expect "已有拓扑里的主机不在清单里：拒绝" 1 "不在这次的主机清单里" with "QIMEN_NODES=10.0.0.11 22 redis
10.0.0.12 22 redis
10.0.0.14 22 redis" "QIMEN_COLLECT_TOPO=10.0.0.11 $TOPO6" 'run remote/plan.sh'
expect "扩容：加 2 台、分片数 5，只追加" 0 "相对现有拓扑新增 4 个实例" with MASTERS=5 "QIMEN_NODES=$H5" "QIMEN_COLLECT_TOPO=$ALL" 'run remote/plan-preview.sh'
expect "没拿到各主机的拓扑（上一步没执行）：拒绝，不当成全新安装" 1 "没有拿到各主机已保存的拓扑" bash -c 'unset QIMEN_COLLECT_TOPO; bash "$0/remote/plan.sh" </dev/null' "$PACK"
base_env
TWO="10.0.0.11 22 redis
10.0.0.12 22 redis"
expect "只有 2 台主机：默认拒绝" 1 "拓扑不满足高可用要求" with "QIMEN_NODES=$TWO" 'run remote/plan.sh'
[ ! -e "$TMP/data/topology.txt" ] && ok "被拒绝时没有保存拓扑" || bad "被拒绝时不该保存拓扑"
expect "只有 2 台主机：明确允许后可以" 0 "参数里已允许" with "QIMEN_NODES=$TWO" ALLOW_NON_HA=true 'run remote/plan.sh'
base_env
expect "分片数小于 3" 1 "分片数至少为 3" with MASTERS=2 'run remote/plan.sh'
expect "密码太短" 1 "至少 6 位" with REDIS_PASSWORD=short 'run remote/plan.sh'
expect "6 位的密码可以用" 0 "" with REDIS_PASSWORD=abc123 'run remote/plan.sh'
expect "密码里有不允许的字符" 1 "至少 6 位" with 'REDIS_PASSWORD=bad pass"12345678' 'run remote/plan.sh'
expect "持久化方式不认识" 1 "持久化方式只能是" with PERSISTENCE=maybe 'run remote/plan.sh'
expect "主机重复" 1 "出现了多次" with "QIMEN_NODES=$H3
10.0.0.11 22 redis" 'run remote/plan.sh'
expect "数据目录是 /" 1 "不能是 /" with DATA_DIR=/ 'run remote/plan.sh'
expect "数据目录是相对路径" 1 "必须是绝对路径" with DATA_DIR=data 'run remote/plan.sh'

echo "== 生成配置、启动实例 =="
base_env; run remote/plan.sh >/dev/null 2>&1
expect "只更新配置：生成 redis.conf，不碰容器" 0 "7000: 已生成 redis.conf" run remote/instances.sh conf
grep -q '^docker ' "$CALLS" && bad "只更新配置时不该调用 docker" || ok "没有调用 docker"
f="$TMP/data/7000/conf/redis.conf"
[ "$(stat -f %Lp "$f" 2>/dev/null || stat -c %a "$f")" = 600 ] && grep -q "^requirepass \"$PW\"$" "$f" && grep -q '^maxmemory 4915mb$' "$f" && ok "redis.conf 权限 600，密码和内存上限（16G × 0.6 ÷ 2 个实例）正确" || bad "redis.conf 不对"
[ ! -e "$TMP/data/7000/conf/redis.conf.tmp" ] && ok "临时文件没有留下" || bad "留下了临时文件"
expect "再来一次：没有变化" 0 "7000: redis.conf 没有变化" run remote/instances.sh conf
: >"$CALLS"
expect "拉不到镜像：说清两个办法（镜像加速 / 离线镜像包）" 1 "在这套部署的「离线镜像包」里选上它" with FAKE_NO_IMAGE=1 FAKE_PULL_RC=1 'run remote/instances.sh up'
check "拉不到时没有去建容器" /bin/bash -c '! grep -q "^docker run" "$1"' _ "$CALLS"
expect "容器建不起来：当场报出来，不等 30 秒" 1 "7000: 容器 rc-7000 没能创建" with FAKE_RUN_FAIL=1 'run remote/instances.sh up'
check "Docker 的原话也在" /bin/bash -c 'out=$(FAKE_RUN_FAIL=1 bash "$1/remote/instances.sh" up </dev/null 2>&1 || true); printf "%s" "$out" | grep -q "driver failed programming"' _ "$PACK"
: >"$CALLS"
expect "安装：新建并启动两个实例" 0 "全部实例就绪: 7000 7001" with FAKE_NO_IMAGE=1 'run remote/instances.sh up'
check "真的建了两个容器（查不到容器时 Docker 往标准输出打空行也认得出「还没有」）" /bin/bash -c '[ "$(grep -c "^docker run " "$1")" = 2 ]' _ "$CALLS"
grep -q '^docker pull -q redis:7.4$' "$CALLS" && ok "本机没有镜像时先拉取" || bad "没有拉镜像"
grep -q "^docker run -d --name rc-7000 --network host --restart unless-stopped --ulimit nofile=100000:100000 --memory 7372m --memory-swap 7372m .* -v $TMP/data/7000/conf:/usr/local/etc/redis:ro -v $TMP/data/7000/data:/data redis:7.4 redis-server /usr/local/etc/redis/redis.conf$" "$CALLS" \
  && ok "容器的名字、网络、内存上限、挂载都对" || bad "docker run 的参数不对：$(grep '^docker run' "$CALLS" | head -1)"
grep -q "^chown 999:999 $TMP/data/7000/conf/redis.conf.tmp$" "$CALLS" && ok "配置文件归容器里的 redis 用户" || bad "没有设置配置文件的属主"
if grep -q "$PW" "$CALLS"; then bad "密码出现在了命令行上"; else ok "密码没有出现在任何命令行上"; fi
( # 离线镜像包（另起一套状态，不影响下面的用例）
  rm -rf "$STATE/c" "$TMP/data/7000" "$TMP/data/7001"; : >"$CALLS"
  export FAKE_NO_IMAGE=1 IMAGE_TAR=redis-7.4.tar
  expect "选了离线镜像包但没传到主机：说明缺哪个文件" 1 "离线镜像包没有传到这台主机：$TMP/data/.images/redis-7.4.tar" run remote/instances.sh up
  mkdir -p "$TMP/data/.images"; echo tar >"$TMP/data/.images/redis-7.4.tar"
  expect "导入失败：如实失败" 1 "导入离线镜像包失败" with FAKE_LOAD_FAIL=1 'run remote/instances.sh up'
  expect "包里不是这个镜像：说明原因" 1 "离线镜像包里没有镜像 redis:7.4" with FAKE_LOAD_OTHER=1 'run remote/instances.sh up'
  grep -q '^docker run' "$CALLS" && bad "镜像没准备好时不该启动容器" || ok "镜像没准备好时没有启动容器"
  : >"$CALLS"
  expect "从离线镜像包导入后启动实例" 0 "从离线镜像包导入 redis-7.4.tar" run remote/instances.sh up
  grep -q "^docker load -i $TMP/data/.images/redis-7.4.tar$" "$CALLS" && ! grep -q '^docker pull' "$CALLS" && ok "用 docker load 导入，没有联网拉取" || bad "离线导入的方式不对"
  : >"$CALLS"
  expect "镜像已经在了：不再导入" 0 "7000: 运行中" run remote/instances.sh up
  grep -q '^docker load' "$CALLS" && bad "镜像已有时不该再导入" || ok "没有重复导入"
  expect "文件名带目录：拒绝" 1 "文件名不对" bash -c 'rm -f "$STATE/image-loaded"; IMAGE_TAR=../x.tar bash "$0/remote/instances.sh" up </dev/null' "$PACK"
  echo "$pass $failn" >"$TMP/sub.count"
)
read -r pass failn <"$TMP/sub.count"
rm -f "$STATE/image-loaded"
run remote/instances.sh up >/dev/null 2>&1   # 把两个实例恢复成在运行，接着测下面的
: >"$CALLS"
expect "再安装一次：在运行的不动" 0 "7000: 运行中" run remote/instances.sh up
grep -q '^docker run\|^docker pull' "$CALLS" && bad "在运行的实例不该重建，也不用再拉镜像" || ok "没有重建容器，也没有再拉镜像"
expect "改了参数：提示要滚动重启" 0 "7001: 运行中，配置已更新，执行「滚动重启」生效" with MAXCLIENTS=20000 'run remote/instances.sh up'
echo stopped >"$STATE/c/rc-7001"
expect "停着的容器：启动它" 0 "7001: 已启动（已存在的容器）" run remote/instances.sh up
: >"$STATE/10.0.0.11.7001.down"
expect "实例起不来：失败并带上日志" 1 "7001 未能在 30 秒内就绪" run remote/instances.sh up
rm -f "$STATE/10.0.0.11.7001.down"
expect "内存不够（实例太多）：拒绝" 1 "主机内存不足或实例过多" with QIMEN_ASSUME_MEM_MB=128 'run remote/instances.sh conf'
expect "缺镜像参数：失败（退出码不能是 0）" 1 "没有 Redis 镜像参数" with REDIS_IMAGE= 'run remote/instances.sh up'
expect "不认识的用法" 1 "只认 up / conf" run remote/instances.sh down
expect "还没规划过" 1 "请先执行「安装」" with DATA_DIR="$TMP/nowhere" 'run remote/instances.sh up'
expect "没有分到实例的主机直接跳过" 0 "没有分到实例" with QIMEN_NODE_HOST=10.0.0.19 "QIMEN_NODES=$H3
10.0.0.19 22 redis" 'run remote/instances.sh up'

echo "== 创建集群 =="
planned
expect "全新：创建集群并挂上从节点" 0 "集群就绪" run remote/create.sh
grep -q -- "--cluster create.* sh 10.0.0.11:7000 10.0.0.12:7000 10.0.0.13:7000$" "$CALLS" && ok "只用 3 个初始主节点建集群" || bad "建集群的参数不对：$(grep -- '--cluster create' "$CALLS" | head -1)"
want="id-10.0.0.11:7000 id-10.0.0.12:7000 id-10.0.0.13:7000"
got=$(awk '$3 == "slave" {split($2, a, "@"); print a[1], $4}' "$STATE/nodes" | sort | tr '\n' ' ')
[ "$got" = "10.0.0.11:7001 id-10.0.0.13:7000 10.0.0.12:7001 id-10.0.0.11:7000 10.0.0.13:7001 id-10.0.0.12:7000 " ] && ok "每个从节点挂在自己分片的主节点下（主从不在同一台主机）" || bad "从节点挂错了：$got"
grep -q -- '--cluster check' "$CALLS" && ok "最后做了 --cluster check" || bad "没有做 --cluster check"
if grep -q "$PW" "$CALLS"; then bad "密码出现在了命令行上"; else ok "密码没有出现在命令行上（在容器里从 redis.conf 读）"; fi
cp "$STATE/nodes" "$TMP/nodes.before"; : >"$CALLS"
expect "再执行一次：集群已存在，什么都不加" 0 "集群已存在" run remote/create.sh
cmp -s "$STATE/nodes" "$TMP/nodes.before" && ! grep -q -- 'add-node\|--cluster create\|rebalance' "$CALLS" && ok "没有重复建集群或加节点" || bad "重复执行改动了集群"
# 扩容：5 台、5 个分片
( export MASTERS=5 QIMEN_NODES="$H5" QIMEN_COLLECT_TOPO="10.0.0.11 $TOPO6"; run remote/plan.sh >/dev/null 2>&1 ); : >"$CALLS"
expect "扩容：加入新主节点和从节点，再迁移槽位" 0 "迁移槽位到新主节点" with MASTERS=5 "QIMEN_NODES=$H5" 'run remote/create.sh'
[ "$(grep -c -- '--cluster add-node' "$CALLS")" = 4 ] && [ "$(grep -c -- '--cluster-slave' "$CALLS")" = 2 ] && [ "$(grep -c -- '--cluster rebalance' "$CALLS")" = 1 ] && ok "加了 2 主 2 从，rebalance 一次" || bad "扩容的命令不对"
a=$(at '--cluster-slave'); b=$(at '--cluster rebalance'); [ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ] && ok "先把节点加齐，再迁移槽位" || bad "扩容的先后顺序不对"
[ "$(wc -l <"$STATE/nodes" | tr -d ' ')" = 10 ] && ok "集群里现在是 10 个节点" || bad "节点数不对"
planned
expect "建集群失败：说明可能的原因" 1 "Node is not empty" with FAKE_CREATE_FAIL=1 'run remote/create.sh'
: >"$STATE/10.0.0.12.7001.down"; : >"$CALLS"
expect "有实例连不上：指出是哪个，不建集群" 1 "10.0.0.12:7001 不可用，请先执行「安装」" run remote/create.sh
grep -q -- '--cluster create' "$CALLS" && bad "实例不齐时不该建集群" || ok "没有执行建集群"
built
expect "迁移槽位失败时如实失败" 1 "rebalance 失败" bash -c 'export MASTERS=4 ALLOW_NON_HA=true QIMEN_COLLECT_TOPO="10.0.0.11 '"$TOPO6"'" FAKE_REBALANCE_FAIL=1; bash "$0/remote/plan.sh" </dev/null >/dev/null 2>&1; bash "$0/remote/create.sh" </dev/null' "$PACK"
built
expect "--cluster check 没过要失败" 1 "--cluster check 未通过" with FAKE_CHECK_RC=1 'run remote/create.sh'
planned; echo stopped >"$STATE/c/rc-7000"; echo stopped >"$STATE/c/rc-7001"
expect "本机容器没在运行：失败，不当成已建好" 1 "不可用，请先执行「安装」" run remote/create.sh

echo "== 状态、健康检查 =="
built
expect "状态：6 个实例的角色和槽位" 0 "10.0.0.12:7001" run remote/status.sh
[ "$(run remote/status.sh 2>&1 | grep -c '10.0.0.1[123]:700[01] ')" -ge 6 ] && ok "6 个实例都列出" || bad "状态里实例不全"
expect "健康检查通过" 0 "健康检查通过" run remote/healthcheck.sh
: >"$STATE/10.0.0.12.7000.down"; sed -i '' 's/^\(id-10.0.0.12:7000 [^ ]* \)master\(.*\) connected/\1master,fail\2 disconnected/' "$STATE/nodes"
expect "有实例宕机：状态里标为不可达，命令本身不失败" 0 "不可达" run remote/status.sh
expect "有实例宕机：健康检查失败并指出是哪个" 1 "10.0.0.12:7000 状态异常" run remote/healthcheck.sh
expect "探测：不健康，给出原因" 1 "10.0.0.12:7000 状态异常" run probe/cluster-ok.sh
built; echo fail >"$STATE/cluster_state"
expect "集群状态不是 ok：健康检查失败" 1 "cluster_state=fail" run remote/healthcheck.sh
built; grep -v '10.0.0.13:7001' "$STATE/nodes" >"$STATE/n2" && mv "$STATE/n2" "$STATE/nodes"
expect "有实例不在集群里：健康检查失败" 1 "10.0.0.13:7001 不在集群中" run remote/healthcheck.sh
built; rm -rf "$STATE/c"
expect "本机容器没了：状态命令失败并说明" 1 "找不到可用的集群节点" run remote/status.sh
built
# 让 10.0.0.12:7001（分片 0 的从）接管：主节点变成 10.0.0.12 上 2 个、10.0.0.13 上 1 个
run_cli() { docker exec rc-7000 sh -c 'x' sh "$@" >/dev/null; }
run_cli 10.0.0.12 7001 cluster failover
expect "主节点过于集中：只是告警，不算失败" 0 "有告警（见上），不影响集群对外服务" run remote/healthcheck.sh
expect "告警里指出哪台主机" 0 "主机 10.0.0.12 当前承载 2/3 个主节点" run remote/healthcheck.sh
expect "探测：告警不拦滚动重启（集群本身是健康的）" 0 "" run probe/cluster-ok.sh

echo "== 主节点归位 =="
: >"$CALLS"
expect "让初始主节点重新接管" 0 "10.0.0.11:7000 已恢复为主节点" run remote/restore-masters.sh
[ "$(grep -c 'sh 10.0.0.11 7000 cluster failover$' "$CALLS")" = 1 ] && [ "$(grep -c 'cluster failover$' "$CALLS")" = 1 ] && ok "只对变成了从节点的那个初始主节点执行切换" || bad "归位执行的切换不对"
awk '$2 ~ /^10.0.0.11:7000@/ && $3 == "master" {f=1} END {exit !f}' "$STATE/nodes" && ok "10.0.0.11:7000 又是主节点了" || bad "没有归位"
: >"$CALLS"
expect "已经归位：什么都不做" 0 "主节点归位完成" run remote/restore-masters.sh
grep -q 'cluster failover$' "$CALLS" && bad "已归位时不该再切换" || ok "没有多余的切换"
built
expect "切换一直不成功：给出提醒" 0 "30 秒内未完成切换" bash -c 'docker exec rc-7000 sh -c x sh 10.0.0.12 7001 cluster failover >/dev/null; FAKE_FAILOVER_STUCK=1 bash "$0/remote/restore-masters.sh" </dev/null' "$PACK"

echo "== 冒烟测试（Cluster） =="
keys_left() { ls "$STATE/keys" 2>/dev/null | wc -l | tr -d ' '; }
built; : >"$CALLS"
expect "写 8 个键、读回一致、删掉" 0 "写入 8 个键、读回一致，测试键已删除" run remote/smoke.sh
[ "$(grep -c '^CLI -c set qimen:smoke:' "$CALLS")" = 8 ] && [ "$(grep -c '^CLI -c get qimen:smoke:' "$CALLS")" = 8 ] && [ "$(grep -c '^CLI -c del qimen:smoke:' "$CALLS")" = 8 ] && ok "集群时每条都带 -c（键不在入口节点上也写得进去）" || bad "集群的冒烟测试没有带 -c，或者条数不对"
grep -q '^CLI -c set qimen:smoke:[0-9]*-[0-9]*:1 qimen-smoke-.* EX 60$' "$CALLS" && ok "键带 qimen:smoke: 前缀和时间戳，60 秒过期" || bad "测试键的写法不对：$(grep '^CLI -c set' "$CALLS" | head -1)"
[ "$(keys_left)" = 0 ] && ok "没有留下测试键" || bad "留下了 $(keys_left) 个测试键"
grep -q "$PW" "$CALLS" && bad "密码出现在命令行上" || ok "密码不在任何命令行上"
built
expect "写不进去：说清是哪一步" 1 "写不进去：SET qimen:smoke:" with FAKE_SET_FAIL=1 'run remote/smoke.sh'
built
expect "写到第 3 个失败：前两个要删掉" 1 "CLUSTERDOWN" with FAKE_SET_FAIL_AT=3 'run remote/smoke.sh'
[ "$(keys_left)" = 0 ] && ok "失败时把已经写进去的键删掉了" || bad "失败时留下了 $(keys_left) 个测试键"
built
expect "读回来不一样" 1 "读回来的和写进去的不一样" with FAKE_GET_WRONG=1 'run remote/smoke.sh'
[ "$(keys_left)" = 0 ] && ok "读回来不一样时也把测试键删掉了" || bad "读回来不一样时留下了测试键"
built
expect "删不掉：算通过，但说清楚" 0 "有 8 个测试键没删掉" with FAKE_DEL_FAIL=1 'run remote/smoke.sh'
planned
expect "集群还没建好：找不到入口" 1 "找不到入口" run remote/smoke.sh
base_env
expect "还没安装（没有拓扑文件）" 1 "还没有拓扑文件" run remote/smoke.sh
grep -q '^id = "smoke"' "$PACK/pack.toml" && awk '/^\[\[step\]\]/{on=0} /^id = "smoke"/{on=1} on && /^single = true/{f=1} on && /^action = /{exit} END{exit !f}' "$PACK/pack.toml" && ok "清单：冒烟测试只在第一台主机上做" || bad "清单里的 smoke 步骤不对"

echo "== 滚动重启（一台主机） =="
built
expect "先从后主，主节点先切走再重启" 0 "10.0.0.11:7000 已重启并完成同步" run remote/restart-host.sh
a=$(at 'docker restart rc-7001'); b=$(at 'sh 10.0.0.12 7001 cluster failover$'); c=$(at 'docker restart rc-7000')
[ -n "$a" ] && [ -n "$b" ] && [ -n "$c" ] && [ "$a" -lt "$b" ] && [ "$b" -lt "$c" ] && ok "顺序：重启从节点（7001）→ 让 10.0.0.12:7001 接管 → 重启原来的主节点（7000）" || bad "顺序不对：$a $b $c"
awk '$2 ~ /^10.0.0.11:7000@/ && $3 == "slave" {f=1} END {exit !f}' "$STATE/nodes" && ok "重启时 10.0.0.11:7000 已经不是主节点" || bad "主节点没有先切走"
built
expect "切换超时：停下来，不重启主节点" 1 "切换超时，已停止滚动重启" with FAKE_FAILOVER_STUCK=1 'run remote/restart-host.sh'
grep -q 'docker restart rc-7000' "$CALLS" && bad "没切走的主节点不该重启" || ok "主节点没有被重启"
built
expect "重启后数据一直没同步完：停下来" 1 "数据同步未完成，已停止滚动重启" with FAKE_LINK=down 'run remote/restart-host.sh'
grep -q 'docker restart rc-7000' "$CALLS" && bad "从节点没同步完时不该接着动主节点" || ok "没有接着重启主节点"
built; grep -v '10.0.0.12:7001' "$STATE/nodes" >"$STATE/n2" && mv "$STATE/n2" "$STATE/nodes"
expect "主节点没有在线的从节点：提醒后照样重启" 0 "没有在线从节点，重启期间该分片不可用" run remote/restart-host.sh
expect "没有分到实例的主机直接跳过" 0 "没有分到实例" with QIMEN_NODE_HOST=10.0.0.19 "QIMEN_NODES=$H3
10.0.0.19 22 redis" 'run remote/restart-host.sh'

echo "== 探测的三种结果 =="
built
expect "集群健康" 0 "" run probe/cluster-ok.sh
expect "集群状态不是 ok = 不健康" 1 "cluster_state=fail" bash -c 'echo fail >"$STATE/cluster_state"; bash "$0/probe/cluster-ok.sh" </dev/null' "$PACK"
built; echo 16000 >"$STATE/slots_ok"
expect "槽位不齐 = 不健康" 1 "正常的只有 16000/16384" run probe/cluster-ok.sh
built
expect "节点列表查不出来 = 查不出来，不当成健康" 2 "查询节点列表失败" with FAKE_NODES_FAIL=1 'run probe/cluster-ok.sh'
echo stopped >"$STATE/c/rc-7000"
expect "本机有一个容器停了：用另一个照样能查" 0 "" run probe/cluster-ok.sh
echo stopped >"$STATE/c/rc-7001"
expect "本机容器都没在运行 = 查不出来" 2 "连不上" run probe/cluster-ok.sh
planned
expect "集群还没创建 = 不健康" 1 "集群还没有创建" run probe/cluster-ok.sh
expect "还没有拓扑文件 = 查不出来" 2 "还没有拓扑文件" with DATA_DIR="$TMP/nowhere" 'run probe/cluster-ok.sh'
expect "没有分到实例的主机算通过" 0 "" with QIMEN_NODE_HOST=10.0.0.19 "QIMEN_NODES=$H3
10.0.0.19 22 redis" 'run probe/cluster-ok.sh'

echo "== 启动、停止、销毁、连接信息 =="
built
expect "停止这台主机上的实例" 0 "10.0.0.11:7001 stop" run remote/ctl.sh stop
[ "$(cat "$STATE/c/rc-7000")" = stopped ] && [ "$(cat "$STATE/c/rc-7001")" = stopped ] && ok "两个容器都停了" || bad "容器没有停"
expect "启动" 0 "10.0.0.11:7000 start" run remote/ctl.sh start
rm -f "$STATE/c/rc-7001"
expect "有容器不存在：如实失败" 1 "10.0.0.11:7001 start 失败" run remote/ctl.sh start
expect "不认识的动作" 1 "只认 start / stop" run remote/ctl.sh restart
built; mkdir -p "$TMP/data/7000/data" "$TMP/data/7001/data"; echo x >"$TMP/data/7000/data/dump.rdb"
expect "销毁：删容器，默认保留数据" 0 "已删除（数据保留在" run remote/destroy.sh
[ ! -e "$STATE/c/rc-7000" ] && [ -f "$TMP/data/7000/data/dump.rdb" ] && [ -f "$TMP/data/topology.txt" ] && ok "容器没了，数据和拓扑文件还在" || bad "默认销毁的结果不对"
expect "销毁并删除数据" 0 "已删除（含数据）" with PURGE_DATA=true 'run remote/destroy.sh'
[ ! -e "$TMP/data/7000" ] && [ ! -e "$TMP/data/topology.txt" ] && ls "$TMP/data" | grep -q '^topology.txt.bak-' && ok "数据目录删了，拓扑文件改名备份（下次重新规划）" || bad "删除数据的结果不对：$(ls "$TMP/data")"
expect "已经销毁过：没有东西可删" 0 "没有东西可删" run remote/destroy.sh
built
expect "连接信息：列出全部节点" 0 "10.0.0.11:7000,10.0.0.12:7000,10.0.0.13:7000,10.0.0.12:7001,10.0.0.13:7001,10.0.0.11:7001" run remote/info.sh
run remote/info.sh 2>&1 | grep -q "$PW" && bad "连接信息里出现了密码" || ok "连接信息里不带密码（在部署页面上复制）"

echo "== 单机版（部署方式「单节点」：一个实例，不开 Cluster） =="
sa_env() {
  base_env
  export STANDALONE=true FAKE_STANDALONE=1 QIMEN_LAYOUT=single QIMEN_NODES="10.0.0.11 22 redis" QIMEN_COLLECT_TOPO="10.0.0.11 -"
}
sa_env
expect "预览：只有一个实例" 0 "单机版 Redis（不是 Cluster）rc：1 个实例" run remote/plan-preview.sh
expect "规划并保存；提醒没有副本" 0 "单机版没有副本" run remote/plan.sh
[ "$(run remote/topo-read.sh)" = "0;master;10.0.0.11;7000" ] && ok "拓扑里只有 10.0.0.11:7000 一个实例" || bad "单机版的拓扑不对：$(run remote/topo-read.sh)"
expect "分片数、从节点数不管填什么都不影响" 0 "1 个实例" with MASTERS=9 REPLICAS_PER_MASTER=0 "QIMEN_COLLECT_TOPO=10.0.0.11 0;master;10.0.0.11;7000" 'run remote/plan.sh'
[ "$(run remote/topo-read.sh)" = "0;master;10.0.0.11;7000" ] && ok "再规划一次：还是那一个实例" || bad "重复规划改动了拓扑"
expect "给了不止一台主机：拒绝" 1 "只用一台主机，现在有 2 台" with "QIMEN_NODES=10.0.0.11 22 redis
10.0.0.12 22 redis" 'run remote/plan.sh'
expect "数据目录里已经是一套 Cluster 的拓扑：拒绝，不去改它" 1 "已经有一套 Redis Cluster 的拓扑（6 个实例）" with "QIMEN_COLLECT_TOPO=10.0.0.11 0;master;10.0.0.11;7000,1;master;10.0.0.11;7001,2;master;10.0.0.11;7002,0;replica;10.0.0.11;7003,1;replica;10.0.0.11;7004,2;replica;10.0.0.11;7005" 'run remote/plan-preview.sh'
expect "密码太短照样拒绝" 1 "至少 6 位" with REDIS_PASSWORD=short 'run remote/plan.sh'
: >"$CALLS"
expect "生成配置" 0 "7000: 已生成 redis.conf" run remote/instances.sh conf
f="$TMP/data/7000/conf/redis.conf"
if grep -q '^cluster-' "$f"; then bad "单机版的 redis.conf 里还有 Cluster 的配置：$(grep '^cluster-' "$f" | head -2 | tr '\n' ' ')"; else ok "redis.conf 里没有任何 cluster- 开头的配置（不开 Cluster）"; fi
grep -q '^port 7000$' "$f" && grep -q "^requirepass \"$PW\"$" "$f" && grep -q '^maxmemory 9830mb$' "$f" && [ "$(stat -f %Lp "$f" 2>/dev/null || stat -c %a "$f")" = 600 ] \
  && ok "端口、密码、内存上限（16G × 0.6，就一个实例）、权限 600 都对" || bad "单机版的 redis.conf 不对"
[ ! -e "$f.sa" ] && [ ! -e "$TMP/data/7000/conf/redis.conf.tmp.sa" ] && ok "没有留下临时文件" || bad "留下了临时文件"
expect "启动实例" 0 "全部实例就绪: 7000" run remote/instances.sh up
[ "$(grep -c '^docker run' "$CALLS")" = 1 ] && ok "只起了一个容器" || bad "容器数量不对"
: >"$CALLS"
expect "「创建集群」那一步：确认是单机模式就结束" 0 "单机版 Redis 就绪：10.0.0.11:7000" run remote/create.sh
grep -q -- '--cluster' "$CALLS" && bad "单机版不该执行任何 redis-cli --cluster 命令" || ok "没有执行任何建集群的命令"
expect "实例其实是按 Cluster 模式起来的（旧配置）：说清楚" 1 "不是单机版（standalone）" with FAKE_MODE=cluster 'run remote/create.sh'
expect "状态" 0 "单机版 Redis  10.0.0.11:7000" run remote/status.sh
expect "状态里有内存和键的数量" 0 "db0:keys=42" run remote/status.sh
expect "健康检查通过" 0 "健康检查通过" run remote/healthcheck.sh
expect "还在加载数据：不通过" 1 "还在加载数据" with FAKE_LOADING=1 'run remote/healthcheck.sh'
expect "最近一次落盘失败：不通过" 1 "最近一次 RDB 落盘失败" with FAKE_RDB=err 'run remote/healthcheck.sh'
expect "探测：健康" 0 "" run probe/cluster-ok.sh
: >"$CALLS"
expect "重启：直接重启并等它起来，提醒会中断" 0 "是单机版，重启期间服务中断" run remote/restart-host.sh
grep -q '^docker restart rc-7000$' "$CALLS" && ! grep -q 'cluster failover\|cluster myid' "$CALLS" && ok "重启了容器，没有去做主从切换" || bad "单机版的重启不对"
expect "主节点归位：没有这回事" 0 "单机版没有主从" run remote/restore-masters.sh
: >"$CALLS"
expect "冒烟测试（单机版）：写 1 个键、读回、删掉" 0 "单机版 10.0.0.11:7000，写入 1 个键、读回一致，测试键已删除" run remote/smoke.sh
grep -q '^CLI set qimen:smoke:' "$CALLS" && ! grep -q '^CLI -c ' "$CALLS" && ok "单机版不带 -c" || bad "单机版的冒烟测试带了 -c"
expect "冒烟测试（单机版）：读回来不一样" 1 "读回来的和写进去的不一样" with FAKE_GET_WRONG=1 'run remote/smoke.sh'
expect "连接信息：一个地址，用非 Cluster 客户端" 0 "用普通（非 Cluster）模式的客户端连接" run remote/info.sh
run remote/info.sh 2>&1 | grep -q "$PW" && bad "连接信息里出现了密码" || ok "连接信息里不带密码"
echo stopped >"$STATE/c/rc-7000"
expect "容器停了：状态命令失败并说明" 1 "连不上" run remote/status.sh
expect "容器停了：健康检查失败" 1 "连不上" run remote/healthcheck.sh
expect "容器停了：冒烟测试失败并说明" 1 "连不上" run remote/smoke.sh
expect "容器停了：探测查不出来（不当成健康）" 2 "连不上" run probe/cluster-ok.sh

echo "== 内存上限（MEM_LIMIT_MB）：每个实例最多用多少 =="
base_env; run remote/plan.sh >/dev/null 2>&1
f="$TMP/data/7000/conf/redis.conf"
run remote/instances.sh conf >/dev/null 2>&1; cp "$f" "$TMP/conf.nolimit"
with MEM_LIMIT_MB=0 'run remote/instances.sh conf' >/dev/null 2>&1
check "填 0：和没有这个参数时生成的 redis.conf 一个字不差" cmp -s "$f" "$TMP/conf.nolimit"
expect "设了 1024：redis.conf 变了" 0 "7000: redis.conf 已更新" with MEM_LIMIT_MB=1024 'run remote/instances.sh conf'
check "maxmemory = 1024 ÷ 1.5 = 682MB（原来按机器算是 4915MB）" grep -q '^maxmemory 682mb$' "$f"
with MEM_LIMIT_MB=1024 MEM_LIMIT_FACTOR=0 'run remote/instances.sh conf' >/dev/null 2>&1
check "容器内存上限系数是 0（原来 = 不限制）：数据按 ÷ 1.5 留余量" grep -q '^maxmemory 682mb$' "$f"
with MEM_LIMIT_MB=1024 MEM_LIMIT_FACTOR=2 'run remote/instances.sh conf' >/dev/null 2>&1
check "系数 2：数据最多用一半" grep -q '^maxmemory 512mb$' "$f"
with MEM_LIMIT_MB=100000 'run remote/instances.sh conf' >/dev/null 2>&1
check "上限比按机器算出来的还大：还是按机器算的（取小的）" grep -q '^maxmemory 4915mb$' "$f"
with MEM_LIMIT_MB=1024 MAXMEMORY_PER_NODE=2gb 'run remote/instances.sh conf' >/dev/null 2>&1
check "单独填了「单实例内存上限」：以它为准" grep -q '^maxmemory 2048mb$' "$f"
expect "上限给得太小（数据连 64MB 都不到）：拒绝并说明" 1 "「内存上限（MB）」给得太小" with MEM_LIMIT_MB=80 'run remote/instances.sh conf'
expect "不是数字：拒绝" 1 "要填数字" with MEM_LIMIT_MB=1g 'run remote/instances.sh conf'
rm -rf "$STATE/c" "$STATE/mem"; : >"$CALLS"
expect "安装：新建的容器带上限" 0 "已创建并启动（maxmemory 682MB，容器内存上限 1023MB）" with MEM_LIMIT_MB=1024 'run remote/instances.sh up'
check "docker run 带 --memory 1023m --memory-swap 1023m" /bin/bash -c '[ "$(grep -c "^docker run .* --memory 1023m --memory-swap 1023m " "$1")" = 2 ]' _ "$CALLS"
rm -rf "$STATE/c" "$STATE/mem"; : >"$CALLS"
expect "系数 0 + 上限 1024：容器上限就是 1024" 0 "容器内存上限 1024MB" with MEM_LIMIT_MB=1024 MEM_LIMIT_FACTOR=0 'run remote/instances.sh up'
rm -rf "$STATE/c" "$STATE/mem"; : >"$CALLS"
with MEM_LIMIT_MB=0 'run remote/instances.sh up' >/dev/null 2>&1
check "填 0：容器上限和原来一样（7372MB）" /bin/bash -c 'grep -q "^docker run .* --memory 7372m --memory-swap 7372m " "$1"' _ "$CALLS"
: >"$CALLS"
expect "已经在运行的实例：不重建，只说滚动重启时换上" 0 "7000: 容器现在的内存上限是 7372MB，按参数应该是 1023MB：执行「滚动重启」时换上" with MEM_LIMIT_MB=1024 'run remote/instances.sh up'
check "没有重建、没有当场改运行中的容器" /bin/bash -c '! grep -q -e "^docker run" -e "^docker rm" -e "^docker update" "$1"' _ "$CALLS"
check "上限和参数一致时不啰嗦" /bin/bash -c 'out=$(MEM_LIMIT_MB=0 bash "$1/remote/instances.sh" up </dev/null 2>&1); ! printf "%s" "$out" | grep -q "滚动重启时换上"' _ "$PACK"
check "查不出容器现在的上限：不说，也不失败" /bin/bash -c 'out=$(MEM_LIMIT_MB=1024 FAKE_INSPECT_MEM_FAIL=1 bash "$1/remote/instances.sh" up </dev/null 2>&1) && ! printf "%s" "$out" | grep -q "滚动重启时换上"' _ "$PACK"
# 滚动重启时换上
built; run remote/instances.sh conf >/dev/null 2>&1; mkdir -p "$STATE/mem"; echo 7372 >"$STATE/mem/rc-7000"; echo 7372 >"$STATE/mem/rc-7001"
with MEM_LIMIT_MB=1024 'run remote/instances.sh conf' >/dev/null 2>&1; : >"$CALLS"
expect "滚动重启：重启前把容器的上限换成新的" 0 "容器的内存上限：7372MB → 1023MB" with MEM_LIMIT_MB=1024 'run remote/restart-host.sh'
a=$(at 'docker update --memory 1023m --memory-swap 1023m rc-7001'); b=$(at 'docker restart rc-7001')
[ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ] && ok "先 docker update 再 docker restart（不重建容器）" || bad "顺序不对：$a $b"
check "两个实例都换了" /bin/bash -c '[ "$(cat "$1/mem/rc-7000")" = 1023 ] && [ "$(cat "$1/mem/rc-7001")" = 1023 ]' _ "$STATE"
built; run remote/instances.sh conf >/dev/null 2>&1; mkdir -p "$STATE/mem"; echo 7372 >"$STATE/mem/rc-7000"; echo 7372 >"$STATE/mem/rc-7001"; : >"$CALLS"
expect "上限没变：滚动重启不碰它" 0 "已重启并完成同步" run remote/restart-host.sh
check "没有调 docker update" /bin/bash -c '! grep -q "^docker update" "$1"' _ "$CALLS"
built; run remote/instances.sh conf >/dev/null 2>&1; : >"$CALLS"
expect "原来没有上限的容器：滚动重启时加上" 0 "容器的内存上限：原来没有 → 7372MB" run remote/restart-host.sh
built; with MEM_LIMIT_MB=1024 'run remote/instances.sh conf' >/dev/null 2>&1; : >"$CALLS"
expect "docker update 不成：告警，照常重启" 0 "容器的内存上限没换上" with MEM_LIMIT_MB=1024 FAKE_UPDATE_FAIL=1 'run remote/restart-host.sh'
check "重启照做了" /bin/bash -c '[ "$(grep -c "^docker restart " "$1")" = 2 ]' _ "$CALLS"
built; mkdir -p "$STATE/mem"; echo 1023 >"$STATE/mem/rc-7000"; echo 1023 >"$STATE/mem/rc-7001"
expect "状态：带上各容器现在用了多少内存 / 上限" 0 "rc-7000                  120.5MiB / 1023MiB（11.77%）" run remote/status.sh
expect "docker stats 用不了：状态照常" 0 "10.0.0.12:7001" with FAKE_STATS_FAIL=1 'run remote/status.sh'
check "那时不显示内存那一段" /bin/bash -c 'out=$(FAKE_STATS_FAIL=1 bash "$1/remote/status.sh" </dev/null 2>&1); ! printf "%s" "$out" | grep -q "容器的内存"' _ "$PACK"

echo "== 修改账号密码（passwd.sh）：每个实例在线改，redis.conf 跟着换 =="
NEWPW=New_Pass_7654321
# 6 个实例都带密码（运行中的密码 = 现在的 $PW），redis.conf 已经生成
pw_ready() {
  built; run remote/instances.sh conf >/dev/null 2>&1 || bad "准备 redis.conf 失败"
  mkdir -p "$STATE/pw"
  for hp in 10.0.0.11.7000 10.0.0.12.7000 10.0.0.13.7000 10.0.0.12.7001 10.0.0.13.7001 10.0.0.11.7001; do printf '%s' "$PW" >"$STATE/pw/$hp"; done
  export ACCOUNT=redis NEW_PASSWORD=$NEWPW; : >"$CALLS"
}
all_pw() { local hp; for hp in 10.0.0.11.7000 10.0.0.12.7000 10.0.0.13.7000 10.0.0.12.7001 10.0.0.13.7001 10.0.0.11.7001; do [ "$(cat "$STATE/pw/$hp")" = "$1" ] || return 1; done; }
pw_ready
expect "假 Redis 认密码：redis.conf 里的密码对，健康检查通过" 0 "健康检查通过" run remote/healthcheck.sh
expect "改密码：6 个实例都改了并用新密码连通" 0 "6 个实例都已经在用新密码" run remote/passwd.sh
check "每个实例运行中的密码都是新的" all_pw "$NEWPW"
check "主从之间的密码（masterauth）也都换了" /bin/bash -c 'for f in "$1"/ma/*; do [ "$(cat "$f")" = "$2" ] || exit 1; done; [ "$(ls "$1/ma" | wc -l | tr -d " ")" = 6 ]' _ "$STATE" "$NEWPW"
if grep -q -e "$NEWPW" -e "$PW" "$CALLS"; then bad "密码出现在了命令行上"; else ok "新旧密码都没有出现在任何命令行上"; fi
check "新密码经标准输入 / 环境变量名进容器（docker exec -i、-e REDISCLI_AUTH）" /bin/bash -c 'grep -q "^docker exec -i rc-700[01] sh -c " "$1" && grep -q "^docker exec -e REDISCLI_AUTH rc-700[01] sh -c " "$1"' _ "$CALLS"
check "这一步没有动 redis.conf（还是原来的密码）" grep -q "^requirepass \"$PW\"$" "$TMP/data/7000/conf/redis.conf"
expect "这时 redis.conf 还是旧密码：核对那一步如实说对不上" 1 "运行中的密码和 redis.conf 里的对不上" run remote/passwd.sh verify
expect "下一步（引擎已经把新密码当成部署的密码）：redis.conf 换成新密码，说明不用重启" 0 "7000: redis.conf 里的密码已换成新的（运行中的实例上一步已经改好，不用重启" with "REDIS_PASSWORD=$NEWPW" 'run remote/instances.sh conf passwd'
check "redis.conf 里 requirepass 和 masterauth 都是新的" /bin/bash -c 'grep -q "^requirepass \"$2\"$" "$1" && grep -q "^masterauth \"$2\"$" "$1"' _ "$TMP/data/7001/conf/redis.conf" "$NEWPW"
expect "最后一步：这台主机上的实例用 redis.conf 里的新密码连得上" 0 "2 个实例都能用 redis.conf 里的新密码连上" with "REDIS_PASSWORD=$NEWPW" 'run remote/passwd.sh verify'
expect "改完之后管理脚本照常能用（健康检查）" 0 "健康检查通过" with "REDIS_PASSWORD=$NEWPW" 'run remote/healthcheck.sh'
expect "核对：没有分到实例的主机跳过" 0 "没有分到实例" with QIMEN_NODE_HOST=10.0.0.19 "QIMEN_NODES=$H3
10.0.0.19 22 redis" 'run remote/passwd.sh verify'
pw_ready
out=$(with FAKE_SETPW_FAIL_AT=3 'run remote/passwd.sh' 2>&1); rc=$?
check "第 3 个实例改不了：停下（失败），已经改了的改回去" /bin/bash -c '[ "$1" = 1 ] && printf "%s" "$2" | grep -q "已经改了的实例都改回了原来的密码"' _ "$rc" "$out"
check "所有实例运行中的还是原来的密码" all_pw "$PW"
check "报出是哪个实例、Redis 说了什么" /bin/bash -c 'printf "%s" "$1" | grep -q "10.0.0.13:7000 改密码失败：ERR CONFIG SET failed"' _ "$out"
check "失败之后管理脚本还能用（密码没乱）" /bin/bash -c 'bash "$1/remote/healthcheck.sh" </dev/null >/dev/null 2>&1' _ "$PACK"
pw_ready
expect "改到一半失败、又改不回去：说清哪几个实例现在是新密码、怎么回到原来的" 1 "这几个实例没能改回去" with FAKE_SETPW_FAIL_FROM=3 'run remote/passwd.sh'
pw_ready
check "列出的正是已经改了的那两个" /bin/bash -c 'out=$(FAKE_SETPW_FAIL_FROM=3 bash "$1/remote/passwd.sh" </dev/null 2>&1 || true); printf "%s" "$out" | grep -q "： 10.0.0.11:7000 10.0.0.12:7000 10.0.0.13:7000。它们的 redis.conf 里还是原来的密码"' _ "$PACK"
pw_ready; : >"$STATE/10.0.0.13.7001.down"
expect "有实例不在线：一个都不改" 1 "10.0.0.13:7001 用现在的密码连不上" run remote/passwd.sh
check "确实一个都没改" /bin/bash -c '! grep -q "^docker exec -i " "$1"' _ "$CALLS"
pw_ready; printf other >"$STATE/pw/10.0.0.12.7001"
expect "有实例的密码已经和 redis.conf 对不上：一个都不改" 1 "10.0.0.12:7001 用现在的密码连不上（NOAUTH" run remote/passwd.sh
pw_ready
expect "CONFIG 命令被禁用：说明原因，一个都不改" 1 "CONFIG 命令用不了" with FAKE_NO_CONFIG=1 'run remote/passwd.sh'
check "确实一个都没改" all_pw "$PW"
expect "没有拿到新密码：不改" 1 "没有拿到新密码" with NEW_PASSWORD= 'run remote/passwd.sh'
expect "新密码里有不能用的字符：不改" 1 "不能用的字符" with 'NEW_PASSWORD=bad pass"1' 'run remote/passwd.sh'
expect "新密码太短：不改" 1 "至少 6 位" with NEW_PASSWORD=abc 'run remote/passwd.sh'
expect "不认识的账号" 1 "不认识的账号" with ACCOUNT=root 'run remote/passwd.sh'
expect "不认识的用法" 1 "只认 verify" run remote/passwd.sh nope
base_env
expect "还没安装（没有拓扑）：拒绝" 1 "还没有拓扑文件" with NEW_PASSWORD=$NEWPW 'run remote/passwd.sh'
# 单机版
sa_env; run remote/plan.sh >/dev/null 2>&1; run remote/instances.sh conf >/dev/null 2>&1; mkdir -p "$STATE/c" "$STATE/pw"; echo running >"$STATE/c/rc-7000"; printf '%s' "$PW" >"$STATE/pw/10.0.0.11.7000"; : >"$CALLS"
expect "单机版：改那一个实例" 0 "10.0.0.11:7000 已经在用新密码" with NEW_PASSWORD=$NEWPW 'run remote/passwd.sh'
check "单机版：运行中的密码是新的" /bin/bash -c '[ "$(cat "$1")" = "$2" ]' _ "$STATE/pw/10.0.0.11.7000" "$NEWPW"
with "REDIS_PASSWORD=$NEWPW" 'run remote/instances.sh conf passwd' >/dev/null 2>&1
expect "单机版：redis.conf 换过之后核对通过，冒烟测试也能用" 0 "冒烟测试通过" with "REDIS_PASSWORD=$NEWPW" 'run remote/passwd.sh verify && run remote/smoke.sh'
# 清单
M="$PACK/pack.toml"
check "清单：命令 passwd 三步——在线改 → 换 redis.conf → 核对，新密码在第一步成功后保存" /bin/bash -c 'awk "/^id = \"passwd\"\$/ && c++ == 1 {f=1} f && /^\\[\\[command\\]\\]/ {exit} f" "$1" | tr "\n" "|" | grep -q "steps = \\[\"passwd\", \"passwd-conf\", \"passwd-verify\"\\]|danger = true|.*\\[command.saves\\]|param = \"NEW_PASSWORD\"|by = \"ACCOUNT\"|after = \"passwd\"||\\[command.saves.to\\]|redis = \"REDIS_PASSWORD\"|"' _ "$M"
check "清单：在线改那一步只在第一台主机上做，换 redis.conf 和核对每台都做" /bin/bash -c 'a=$(awk "/^id = \"passwd\"\$/ {f=1} f && /^\$/ {exit} f" "$1"); b=$(awk "/^id = \"passwd-conf\"\$/ {f=1} f && /^\$/ {exit} f" "$1"); printf "%s" "$a" | grep -q "^single = true\$" && ! printf "%s" "$b" | grep -q "^single" && printf "%s" "$b" | grep -q "args = \\[\"conf\", \"passwd\"\\]"' _ "$M"
check "清单：有 MEM_LIMIT_MB（默认 1024，最小 0）" /bin/bash -c 'awk "/^key = \"MEM_LIMIT_MB\"\$/ {f=1} f && /^\$/ {exit} f" "$1" | tr "\n" "|" | grep -q "group = \"资源\"|type = \"int\"|default = \"1024\"|min = 0|"' _ "$M"

echo "== 安装前的检查 =="
# 这个脚本读 /proc 和 /etc/os-release（Linux 才有）：换成测试用的文件再跑
FX="$TMP/fx"; mkdir -p "$FX"
printf 'MemTotal:       16384000 kB\n' >"$FX/meminfo"; printf 'PRETTY_NAME="Rocky Linux 9.4"\nID=rocky\n' >"$FX/os-release"
echo "always madvise [never]" >"$FX/thp"; echo 1 >"$FX/overcommit"
sed -e "s#/proc/meminfo#$FX/meminfo#g" -e "s#/etc/os-release#$FX/os-release#g" -e "s#/sys/kernel/mm/transparent_hugepage/enabled#$FX/thp#g" \
  -e "s#/proc/sys/vm/overcommit_memory#$FX/overcommit#g" -e "s#\"/proc/\\\${pid}#\"$FX/proc/\\\${pid}#g" "$PACK/remote/check-node.sh" >"$TMP/check-node.sh"
grep -q "$FX/proc/" "$TMP/check-node.sh" && ok "进程的 cgroup 改读测试用的文件" || bad "没换掉 /proc/<pid>/cgroup"
printf '#!/bin/bash\necho 8\n' >"$BIN/nproc"
cat >"$BIN/ss" <<'EOS2'
#!/bin/bash
# ss -Hltn "sport = :端口"：FAKE_BUSY 里列出的端口有人在监听
port=${2##*:}
# FAKE_USERS="端口:进程名:pid …"：这些端口有人在听，并且看得到是哪个进程
for u in ${FAKE_USERS:-}; do
  [ "${u%%:*}" = "$port" ] || continue
  r=${u#*:}; echo "LISTEN 0 511 0.0.0.0:$port 0.0.0.0:* users:((\"${r%%:*}\",pid=${r#*:},fd=6))"; exit 0
done
case " ${FAKE_BUSY:-} " in *" $port "*) echo "LISTEN 0 511 0.0.0.0:$port 0.0.0.0:*" ;; esac
EOS2
printf '#!/bin/bash\necho "${FAKE_NTP:-yes}"\n' >"$BIN/timedatectl"
chmod +x "$BIN"/*
chk() { bash "$TMP/check-node.sh" </dev/null; }
base_env; run remote/plan.sh >/dev/null 2>&1; unset QIMEN_ASSUME_CPU QIMEN_ASSUME_MEM_MB
expect "干净的主机通过，报出系统和实例" 0 "系统 Rocky Linux 9.4 / 内核" chk
expect "列出这台主机的端口" 0 "实例 2 个（端口 7000 7001）" chk
expect "端口被别的进程占用：不通过" 1 "错误: 端口 7001 已被其他进程占用" with FAKE_BUSY=7001 chk
expect "总线端口（端口 + 10000）被占用也算" 1 "错误: 端口 17000 已被其他进程占用" with FAKE_BUSY=17000 chk
mkdir -p "$STATE/c"; echo running >"$STATE/c/rc-7001"
expect "端口是本集群自己的容器在用：不算占用（重复安装）" 0 "预检通过" with FAKE_BUSY=7001 chk
expect "Docker 装了但没在运行：不通过" 1 "守护进程未运行" with FAKE_NO_DOCKER_DAEMON=1 chk
expect "时间没同步只是警告" 0 "警告: 时间未同步" with FAKE_NTP=no chk
expect "还没规划过" 1 "请先执行「安装」" with DATA_DIR="$TMP/nowhere" chk
echo "== 安装前的检查：目标机器可能正被别的业务用着 =="
# 容器 ID 在假 docker 里是 cid-<名字>；/proc/<pid>/cgroup 里要是 64 位十六进制才认得出
cgp() { mkdir -p "$FX/proc/$1"; printf '0::/system.slice/docker-%s.scope\n' "$2" >"$FX/proc/$1/cgroup"; }
id64() { local h; h=$(printf '%s' "$1" | md5); echo "$h$h"; }
cgp 4243 "$(id64 rc-7001)"
expect "端口被别的程序占着：说出是哪个程序" 1 "端口 7001 已被其他进程占用（占用者：nginx）" with FAKE_USERS=7001:nginx:4242 chk
expect "这套部署自己的容器在跑、端口上看到的正是它：不当成别人" 0 "预检通过" with FAKE_USERS=7001:redis-server:4243 chk
mkdir -p "$STATE/label"; echo other-app >"$STATE/label/rc-7001"
expect "已经有一个同名容器、不是这套部署的：拦住" 1 "已经有一个叫 rc-7001 的容器（running），不是这套部署创建的" chk
rm -f "$STATE/label/rc-7001"
expect "同名容器是这套部署的：说明会接着用" 0 "容器 rc-7001 是这套部署之前起的：接着用" chk
echo running >"$STATE/c/web-1"
expect "机器上别的容器在运行：只提醒" 0 "这台机器上还有别的容器在运行：web-1（不影响安装，只是提醒）" chk
expect "端口上看到的是另一个容器（不是这套部署的）：说出容器名" 1 "端口 7001 已被其他进程占用（占用者：容器 web-1）" with FAKE_USERS=7001:redis-server:4244 'cgp 4244 "$(id64 web-1)"; chk'
rm -f "$STATE/c/web-1"
mkdir -p "$TMP/data/7000"; : >"$TMP/data/7000/x"
expect "数据目录里只有这套部署的东西（拓扑、按端口的目录）：通过" 0 "预检通过" chk
: >"$TMP/data/other.db"
expect "数据目录里有别的东西：拦住并列出来" 1 "数据目录 $TMP/data 里已经有别的东西（other.db）" chk
rm -f "$TMP/data/other.db"; mkdir -p "$TMP/data/lost+found"
expect "数据目录里的 lost+found 不算别的东西" 0 "预检通过" chk
rmdir "$TMP/data/lost+found"

echo "== 初始化脚本从参数算出的变量 =="
MARK='# ======== 以下原样取自 cluster/redis-cluster/lib/os_tune.sh ========'
grep -qxF "$MARK" "$PACK/remote/prepare.sh" || bad "prepare.sh 里找不到分界线"
if [ -f "$ROOT/cluster/redis-cluster/lib/os_tune.sh" ]; then
  awk -v m="$MARK" 'f { print } $0 == m { f = 1 }' "$PACK/remote/prepare.sh" | cmp -s - "$ROOT/cluster/redis-cluster/lib/os_tune.sh" \
    && ok "分界线之后和 cluster/redis-cluster/lib/os_tune.sh 一字不差（那份脚本另有离线回归）" || bad "prepare.sh 的后半段和 os_tune.sh 不一样了"
fi
# 只执行分界线之前「算变量」的那一段
prep_vars() { ( eval "$(awk -v m="$MARK" '$0 == m { exit } NR > 1 { print }' "$PACK/remote/prepare.sh")"; echo "ports=[$PORTS] docker=$INSTALL_DOCKER tune=$OS_TUNE fw=$FIREWALL_MANAGE hosts=[$CLUSTER_HOSTS] cidr=[$ALLOW_CIDR]"; printf '%s\n' "$SYSCTL_CONTENT" | grep -c '^[a-z]' ); }
base_env; run remote/plan.sh >/dev/null 2>&1
expect "端口取自拓扑，开关换成 yes / no，集群主机列全" 0 "ports=[7000 7001] docker=yes tune=yes fw=yes hosts=[10.0.0.11 10.0.0.12 10.0.0.13] cidr=[]" prep_vars
expect "关掉的开关是 no" 0 "docker=no tune=no fw=no" with INSTALL_DOCKER=false OS_TUNE=false FIREWALL_MANAGE=false prep_vars
expect "客户端网段原样传下去" 0 "cidr=[10.1.0.0/16 192.168.5.0/24]" with "ALLOW_CIDR=10.1.0.0/16 192.168.5.0/24" prep_vars
[ "$(prep_vars 2>/dev/null | tail -1)" -ge 5 ] 2>/dev/null && ok "内核参数内容带上了（不含注释行）" || bad "内核参数内容是空的"

echo "== TLS 证书（用户自己提供的）：每个实例另开一个加密端口 =="
REPO=$(cd "$(dirname "$0")/../.." && pwd)
cmp -s "$PACK/remote/certs.sh" "$REPO/src-tauri/packs/emqx/remote/certs.sh" && ok "检查证书的脚本和 EMQX 包里的一字不差（它的用例在 pack-emqx-scripts.sh 里）" || bad "remote/certs.sh 和 EMQX 包里的不一样（几个包要一起改）"
awk '/^id = "certs"$/{f=1; next} f && /^id = /{exit} f && /^args = /{print; exit}' "$PACK/pack.toml" | grep -qF 'args = ["${DATA_DIR}/.certs"]' && ok "检查证书时指到数据目录下（Redis 没有部署目录）" || bad "certs 步骤没有指定证书目录"
awk '$0 == "id = \"install\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"check", "tls-check", "cert-upload", "key-upload", "ca-upload", "certs", "prepare", "tls-open", "image-upload", "instances"' && ok "安装：先查加密端口、传证书、检查证书，再动主机" || bad "安装的步骤顺序不对"
awk '$0 == "id = \"reconfigure\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"tls-check", "cert-upload", "key-upload", "ca-upload", "certs", "tls-open", "conf"' && ok "更新配置：同样先传证书、检查（换证书走这条）" || bad "更新配置的步骤里没有证书"

# 证书文件：内容随便（这里不测证书本身，测的是放到哪、配置怎么写）
put_certs() { mkdir -p "$TMP/data/.certs/cert" "$TMP/data/.certs/key" "$TMP/data/.certs/ca"; echo "CERT${1:-}" >"$TMP/data/.certs/cert/我的证书.crt"; echo "KEY${1:-}" >"$TMP/data/.certs/key/我的证书.key"; echo CA >"$TMP/data/.certs/ca/root.pem"; }
TLS="TLS_CERT=我的证书.crt TLS_KEY=我的证书.key"
perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }

planned; put_certs
expect "更新配置：每个实例的 redis.conf 多出 TLS 的几行" 0 "7000: 已生成 redis.conf" with $TLS 'run remote/instances.sh conf'
C="$TMP/data/7000/conf"
grep -qx 'tls-port 8000' "$C/redis.conf" && grep -qx 'tls-cert-file /usr/local/etc/redis/tls/node.crt' "$C/redis.conf" && grep -qx 'tls-key-file /usr/local/etc/redis/tls/node.key' "$C/redis.conf" && grep -qx 'tls-auth-clients no' "$C/redis.conf" \
  && ok "加密端口 8000（实例 7000），证书指到容器里挂载的位置，不要求客户端证书" || bad "redis.conf 里的 TLS 不对：$(grep '^tls' "$C/redis.conf" | tr '\n' ';')"
grep -qx 'tls-port 8001' "$TMP/data/7001/conf/redis.conf" && ok "第二个实例（7001）的加密端口是 8001" || bad "第二个实例的加密端口不对"
grep -qx 'port 7000' "$C/redis.conf" && grep -qx 'cluster-port 17000' "$C/redis.conf" && ! grep -q '^tls-cluster\|^tls-replication\|^tls-ca-cert-file' "$C/redis.conf" \
  && ok "原来的端口和集群总线不动；集群内部不走 TLS；没给 CA 就不写 CA" || bad "不该动的配置被动了"
[ "$(cat "$C/tls/node.crt")" = CERT ] && [ "$(cat "$C/tls/node.key")" = KEY ] && [ ! -e "$C/tls/ca.crt" ] && [ "$(perm "$C/tls/node.key")" = 600 ] && [ "$(perm "$C/tls")" = 700 ] \
  && ok "证书按固定名字放进实例的配置目录（本来就挂进容器了），私钥只有自己能读" || bad "证书没放好或权限不对"
grep -q "^chown -R 999:999 $C/tls.tmp$" "$CALLS" && ok "证书归容器里的 redis 用户" || bad "没有设置证书的属主"
[ "$(perm "$C/redis.conf")" = 600 ] && ok "加了 TLS 之后 redis.conf 的权限还是 600" || bad "redis.conf 的权限变了"
: >"$CALLS"
out=$(with $TLS 'run remote/instances.sh conf' 2>&1)
printf '%s' "$out" | grep -q "7000: redis.conf 没有变化" && ! printf '%s' "$out" | grep -q "证书换成新的了" && ok "再来一次：配置和证书都没变，不提醒" || bad "没变时不该提醒：${out}"
put_certs 2
out=$(with $TLS 'run remote/instances.sh conf' 2>&1)
printf '%s' "$out" | grep -q "证书换成新的了，执行「滚动重启」生效" && [ "$(cat "$C/tls/node.crt")" = CERT2 ] && ok "换了证书（配置一个字没变）：换上去，并提醒要滚动重启" || bad "换证书没有提醒或没有换上去：${out}"
expect "双向认证：要求客户端证书，写上 CA" 0 "" with $TLS TLS_CA=root.pem TLS_VERIFY_PEER=true 'run remote/instances.sh conf'
grep -qx 'tls-auth-clients yes' "$C/redis.conf" && grep -qx 'tls-ca-cert-file /usr/local/etc/redis/tls/ca.crt' "$C/redis.conf" && [ "$(cat "$C/tls/ca.crt")" = CA ] && ok "tls-auth-clients yes + CA 文件" || bad "双向认证的配置不对"
expect "TLS 起始端口可以改" 0 "" with $TLS TLS_BASE_PORT=16379 'run remote/instances.sh conf'
grep -qx 'tls-port 16379' "$C/redis.conf" && grep -qx 'tls-port 16380' "$TMP/data/7001/conf/redis.conf" && ok "按新的起始端口算" || bad "改了起始端口没有生效"
expect "关掉 TLS（不选证书）" 0 "7000: redis.conf 已更新" run remote/instances.sh conf
! grep -q '^tls-' "$C/redis.conf" && [ ! -e "$C/tls" ] && ok "TLS 的几行没了，实例目录里的证书和私钥也清掉了" || bad "关掉 TLS 之后还留着：$(grep '^tls' "$C/redis.conf"; ls "$C/tls" 2>/dev/null)"

planned; put_certs
cp -R "$TMP/data" "$TMP/before"
expect "选了证书没选私钥：什么都不动" 1 "却没有选私钥" with TLS_CERT=我的证书.crt 'run remote/instances.sh conf'
expect "只选了私钥" 1 "却没有选 TLS 证书" with TLS_KEY=我的证书.key 'run remote/instances.sh conf'
expect "要求客户端证书却没有 CA" 1 "就必须选 CA 证书" with $TLS TLS_VERIFY_PEER=true 'run remote/instances.sh conf'
expect "证书没传上来" 1 "找不到传上来的证书或私钥" with TLS_CERT=没有.crt TLS_KEY=我的证书.key 'run remote/instances.sh conf'
expect "加密端口和实例端口撞了" 1 "撞了" with $TLS TLS_BASE_PORT=7001 'run remote/instances.sh conf'
expect "加密端口和集群总线端口撞了" 1 "撞了" with $TLS TLS_BASE_PORT=17000 'run remote/instances.sh conf'
expect "加密端口超出范围" 1 "超出范围" with $TLS TLS_BASE_PORT=65535 'run remote/instances.sh conf'
expect "Cluster 模式、Redis 7.0：拒绝（会把加密客户端引到明文端口）" 1 "要 7.2 以上" with $TLS REDIS_IMAGE=redis:7.0.15 'run remote/instances.sh conf'
expect "Cluster 模式、Redis 6.2：拒绝" 1 "要 7.2 以上" with $TLS REDIS_IMAGE=redis:6.2 'run remote/instances.sh conf'
diff -r "$TMP/before" "$TMP/data" >/dev/null 2>&1 && ok "这些情况下主机上什么都没动" || bad "被拒绝时不该动任何文件：$(diff -r "$TMP/before" "$TMP/data" | head -3)"
rm -rf "$TMP/before"
expect "Redis 7.2 可以" 0 "" with $TLS REDIS_IMAGE=redis:7.2.4 'run remote/instances.sh conf'
expect "Redis 8 可以" 0 "" with $TLS REDIS_IMAGE=redis:8.0 'run remote/instances.sh conf'
expect "镜像名看不出版本：提醒，不拦" 0 "看不出 Redis 的版本" with $TLS REDIS_IMAGE=registry.local/redis:prod 'run remote/instances.sh conf'

base_env; export STANDALONE=true FAKE_STANDALONE=1 QIMEN_LAYOUT=single QIMEN_NODES="10.0.0.11 22 redis" QIMEN_COLLECT_TOPO="10.0.0.11 -"
run remote/plan.sh >/dev/null 2>&1 || bad "准备单机版拓扑失败"; put_certs
expect "单机版、老版本 Redis 也能开 TLS（没有重定向的问题）" 0 "7000: 已生成 redis.conf" with $TLS REDIS_IMAGE=redis:6.2 'run remote/instances.sh conf'
grep -qx 'tls-port 8000' "$TMP/data/7000/conf/redis.conf" && ! grep -q '^cluster-' "$TMP/data/7000/conf/redis.conf" && ok "单机版：加密端口 8000，没有 Cluster 的配置" || bad "单机版的 TLS 配置不对"
out=$(with $TLS 'run remote/info.sh' 2>&1)
printf '%s' "$out" | grep -q "加密地址（TLS）" && printf '%s' "$out" | grep -q "10.0.0.11:8000" && ok "连接信息里带上加密地址" || bad "单机版的连接信息没有加密地址：${out}"
out=$(run remote/info.sh 2>&1)
printf '%s' "$out" | grep -q "加密地址" && bad "没开 TLS 时不该显示加密地址" || ok "没开 TLS：连接信息里没有加密地址"

planned
out=$(with $TLS 'run remote/info.sh' 2>&1)
printf '%s' "$out" | grep -q "10.0.0.11:8000,10.0.0.12:8000,10.0.0.13:8000,10.0.0.12:8001,10.0.0.13:8001,10.0.0.11:8001" && printf '%s' "$out" | grep -q "10.0.0.11:7000,10.0.0.12:7000,10.0.0.13:7000" && ok "集群的连接信息：明文地址和加密地址各列一份" || bad "集群的连接信息不对：${out}"

echo "== 加密端口：占用检查、保留、防火墙（tls-ports.sh） =="
planned
expect "没选证书：检查什么都不做" 0 "不开加密端口" run remote/tls-ports.sh check
expect "没选证书：放行什么都不做" 0 "不开加密端口" run remote/tls-ports.sh open
[ ! -s "$CALLS" ] && ok "没选证书时没有碰任何东西" || bad "没选证书时不该执行任何命令：$(cat "$CALLS")"
# 假 ss：FAKE_LISTEN 里列的端口算有人在听
cp "$BIN/ss" "$TMP/ss.saved" 2>/dev/null || true
printf '#!/bin/bash\nfor p in ${FAKE_LISTEN:-}; do case "$*" in *":$p") echo "LISTEN 0 128 *:$p"; esac; done\n' >"$BIN/ss"; chmod +x "$BIN/ss"
expect "加密端口都空着" 0 "加密端口都空着：8000 8001" with $TLS 'run remote/tls-ports.sh check'
expect "本集群自己的实例在跑：加密端口是它占的（改配置重启的场景），不算" 0 "加密端口都空着" with $TLS FAKE_LISTEN=8001 'run remote/tls-ports.sh check'
rm -f "$STATE/c/rc-7001"
expect "实例没在跑、加密端口却有人在听：是别的程序，拦住" 1 "加密端口已被别的程序占用：8001" with $TLS FAKE_LISTEN=8001 'run remote/tls-ports.sh check'
expect "别的端口有人在听不相干" 0 "加密端口都空着" with $TLS FAKE_LISTEN=8002 'run remote/tls-ports.sh check'
echo running >"$STATE/c/rc-7001"
expect "起始端口改过之后算不出来：说明原因" 1 "算不出它的加密端口" with $TLS BASE_PORT=7500 'run remote/tls-ports.sh check'
expect "超出范围" 1 "超出范围" with $TLS TLS_BASE_PORT=65535 'run remote/tls-ports.sh check'
expect "不认识的用法" 1 "只认 check / open" with $TLS 'run remote/tls-ports.sh nope'
grep -q 'sysctl\|firewall-cmd\|ufw' "$CALLS" && bad "检查不该改任何东西" || ok "检查只读"
if [ -f "$TMP/ss.saved" ]; then cp "$TMP/ss.saved" "$BIN/ss"; else rm -f "$BIN/ss"; fi

# open：保留端口要和文件里已有的、内核当前的合并；防火墙只对集群主机和允许的网段开放
FB="$TMP/fwbin"; mkdir -p "$FB" "$TMP/root/etc/sysctl.d"
printf '#!/bin/bash\necho "sysctl $*" >>"$CALLS"\nif [ "$1" = -n ]; then echo "${FAKE_KERNEL_RESERVED:-}"; fi\nexit 0\n' >"$FB/sysctl"
printf '#!/bin/bash\necho "systemctl $*" >>"$CALLS"\n[ "$1" = is-active ] && [ -n "${FAKE_FIREWALLD:-}" ]\n' >"$FB/systemctl"
printf '#!/bin/bash\necho "firewall-cmd $*" >>"$CALLS"\nexit 0\n' >"$FB/firewall-cmd"
chmod +x "$FB"/*
planned
echo "net.ipv4.ip_local_reserved_ports = 20000-20399,7000" >"$TMP/root/etc/sysctl.d/99-zz-reserved-ports.conf"
expect "保留并放行加密端口" 0 "加密端口已加进保留端口：8000 8001" with $TLS "PATH=$FB:$PATH" QIMEN_TEST_ROOT="$TMP/root" FAKE_KERNEL_RESERVED=9100 FAKE_FIREWALLD=1 ALLOW_CIDR=192.168.0.0/16 'run remote/tls-ports.sh open'
[ "$(sed -n 's/^net.ipv4.ip_local_reserved_ports = //p' "$TMP/root/etc/sysctl.d/99-zz-reserved-ports.conf")" = "20000-20399,7000,8000,8001,9100" ] \
  && ok "保留端口是合并进去的：别的工具写的（20000-20399）、内核当前的（9100）都还在" || bad "保留端口被覆盖了：$(cat "$TMP/root/etc/sysctl.d/99-zz-reserved-ports.conf")"
grep -q 'source address=10.0.0.12 port port=8000 protocol=tcp accept' "$CALLS" && grep -q 'source address=192.168.0.0/16 port port=8001 protocol=tcp accept' "$CALLS" && grep -q 'firewall-cmd -q --reload' "$CALLS" \
  && ok "防火墙：加密端口对集群主机和「允许访问的客户端网段」开放" || bad "防火墙规则不对：$(grep firewall-cmd "$CALLS" | head -3)"
grep -q 'port port=8000 protocol=tcp accept' "$CALLS" && ! grep -q 'firewall-cmd.*--add-port' "$CALLS" && ok "不是对所有来源开放" || bad "加密端口被开给了所有来源"
: >"$CALLS"
expect "防火墙没在运行：只管保留端口" 0 "未检测到启用的 firewalld/ufw" with $TLS "PATH=$FB:$PATH" QIMEN_TEST_ROOT="$TMP/root" 'run remote/tls-ports.sh open'
expect "关了内核调优和防火墙管理：两样都不碰" 0 "" with $TLS "PATH=$FB:$PATH" QIMEN_TEST_ROOT="$TMP/root" OS_TUNE=false FIREWALL_MANAGE=false FAKE_FIREWALLD=1 ': >"$CALLS"; run remote/tls-ports.sh open'
grep -q 'sysctl\|firewall-cmd' "$CALLS" && bad "关了开关还去改：$(cat "$CALLS")" || ok "开关关着时什么都不改"

echo "== 用真的 redis-server 验证：我们生成的 TLS 配置它认不认、加密连接通不通 =="
if command -v redis-server >/dev/null 2>&1 && command -v redis-cli >/dev/null 2>&1 && command -v openssl >/dev/null 2>&1; then
  base_env; export STANDALONE=true FAKE_STANDALONE=1 QIMEN_LAYOUT=single QIMEN_NODES="10.0.0.11 22 redis" QIMEN_COLLECT_TOPO="10.0.0.11 -"
  run remote/plan.sh >/dev/null 2>&1 || bad "准备单机版拓扑失败"
  mkdir -p "$TMP/data/.certs/cert" "$TMP/data/.certs/key"
  # 证书里要写上 127.0.0.1（新版 redis-cli 会核对名字）；用配置文件写 SAN，新老 openssl 都认
  printf '[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=127.0.0.1\n[ext]\nsubjectAltName=IP:127.0.0.1\n' >"$TMP/real.cnf"
  openssl req -x509 -newkey rsa:2048 -nodes -keyout "$TMP/data/.certs/key/real.key" -out "$TMP/data/.certs/cert/real.crt" -days 2 -config "$TMP/real.cnf" >/dev/null 2>&1
  if with TLS_CERT=real.crt TLS_KEY=real.key 'run remote/instances.sh conf' >/dev/null 2>&1; then
    R="$TMP/real"; mkdir -p "$R"
    # 找两个空着的高位端口（进程号取模，避开常用的）
    rp=$((42000 + $$ % 2000)); rtp=$((rp + 1))
    # 只换掉在开发机上没法用的东西：容器里的路径、内网地址、端口；TLS 的几行原样保留
    sed -e "s#/usr/local/etc/redis/tls#$TMP/data/7000/conf/tls#g" -e "s#^bind .*#bind 127.0.0.1#" -e "s#^port 7000\$#port $rp#" -e "s#^tls-port 8000\$#tls-port $rtp#" \
        -e "s#^dir /data\$#dir $R#" -e '/^io-threads/d' -e '/^jemalloc-bg-thread/d' -e '/^activedefrag/d' -e '/^active-defrag/d' "$TMP/data/7000/conf/redis.conf" >"$R/redis.conf"
    printf 'daemonize yes\npidfile %s/redis.pid\nlogfile %s/redis.log\n' "$R" "$R" >>"$R/redis.conf"
    [ "$(grep -c '^tls-' "$R/redis.conf")" = 5 ] && ok "交给真 Redis 的配置里，TLS 的 5 行是我们生成的原样（只换了路径和端口）" || bad "TLS 的行数不对：$(grep '^tls-' "$R/redis.conf" | tr '\n' ';')"
    if redis-server "$R/redis.conf" >/dev/null 2>&1; then
      i=0; while [ $i -lt 30 ] && ! REDISCLI_AUTH=$PW redis-cli -p "$rp" ping >/dev/null 2>&1; do i=$((i + 1)); sleep 0.2; done
      [ "$(REDISCLI_AUTH=$PW redis-cli --tls --cacert "$TMP/data/.certs/cert/real.crt" -p "$rtp" ping 2>&1)" = PONG ] && ok "真 Redis 接受了这份配置；加密端口上 TLS 握手成功、能执行命令" || bad "加密连接不通：$(REDISCLI_AUTH=$PW redis-cli --tls --cacert "$TMP/data/.certs/cert/real.crt" -p "$rtp" ping 2>&1 | head -2)；日志：$(tail -3 "$R/redis.log" 2>/dev/null)"
      [ "$(REDISCLI_AUTH=$PW redis-cli -p "$rp" ping 2>&1)" = PONG ] && ok "原来不加密的端口照常能用" || bad "不加密的端口不通了"
      out=$(REDISCLI_AUTH=$PW redis-cli -p "$rtp" ping 2>&1 | head -1)
      [ "$out" != PONG ] && ok "不开 TLS 的客户端连不上加密端口" || bad "加密端口居然接受了明文连接"
      REDISCLI_AUTH=$PW redis-cli --tls --cacert "$TMP/data/.certs/cert/real.crt" -p "$rtp" set qimen:tls ok >/dev/null 2>&1
      [ "$(REDISCLI_AUTH=$PW redis-cli -p "$rp" get qimen:tls 2>&1)" = ok ] && ok "加密端口写进去的数据，从原来的端口读得到（是同一个实例）" || bad "两个端口读到的不一样"
      # 一定要收干净：按 pid 文件结束它，再确认没有留下
      pid=$(cat "$R/redis.pid" 2>/dev/null)
      REDISCLI_AUTH=$PW redis-cli -p "$rp" shutdown nosave >/dev/null 2>&1 || true
      i=0; while [ $i -lt 50 ] && [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; do i=$((i + 1)); sleep 0.2; done
      if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then kill -9 "$pid" 2>/dev/null; bad "测试用的 redis-server 没有正常退出（已强杀）"; else ok "测试用的 redis-server 已经收干净"; fi
    else
      bad "真的 redis-server 不接受我们生成的配置：$(tail -3 "$R/redis.log" 2>/dev/null)"
    fi
  else
    bad "生成带 TLS 的配置失败"
  fi
else
  echo "  [跳过] 本机没有 redis-server / redis-cli / openssl，真 Redis 的验证没有跑"
fi

echo "== 用真的 redis-server 验证：改密码的做法（CONFIG SET 从标准输入送进 redis-cli）它认不认 =="
if command -v redis-server >/dev/null 2>&1 && command -v redis-cli >/dev/null 2>&1; then
  R="$TMP/realpw"; mkdir -p "$R"; rp=$((44000 + $$ % 2000))
  printf 'bind 127.0.0.1\nport %s\nrequirepass "%s"\nmasterauth "%s"\ndaemonize yes\npidfile %s/redis.pid\nlogfile %s/redis.log\ndir %s\nsave ""\n' "$rp" "$PW" "$PW" "$R" "$R" "$R" >"$R/redis.conf"
  if redis-server "$R/redis.conf" >/dev/null 2>&1; then
    i=0; while [ $i -lt 30 ] && ! REDISCLI_AUTH=$PW redis-cli -p "$rp" ping >/dev/null 2>&1; do i=$((i + 1)); sleep 0.2; done
    # 和 passwd.sh 里一模一样的两行输入、一样的判断（输出恰好是两行 OK）
    out=$(printf 'CONFIG SET masterauth "%s"\nCONFIG SET requirepass "%s"\n' "$NEWPW" "$NEWPW" | REDISCLI_AUTH=$PW redis-cli -h 127.0.0.1 -p "$rp" 2>&1 | tr -d '\r')
    [ "$out" = "OK
OK" ] && ok "真的 redis-cli 从标准输入读两条 CONFIG SET，回的恰好是两行 OK" || bad "真 Redis 回的不是两行 OK：$(printf '%s' "$out" | head -3 | tr '\n' '|')"
    [ "$(REDISCLI_AUTH=$NEWPW redis-cli -p "$rp" ping 2>&1 | tail -n 1)" = PONG ] && ok "真 Redis：新密码立刻能用（没有重启）" || bad "新密码连不上"
    out=$(REDISCLI_AUTH=$PW redis-cli -p "$rp" ping 2>&1 | tail -n 1)
    [ "$out" != PONG ] && ok "真 Redis：旧密码不能用了" || bad "旧密码居然还能用"
    [ "$(REDISCLI_AUTH=$NEWPW redis-cli -p "$rp" config get masterauth 2>&1 | tail -n 1)" = "$NEWPW" ] && ok "真 Redis：masterauth 也换了" || bad "masterauth 没有换"
    out=$(printf 'CONFIG SET masterauth "%s"\nCONFIG SET requirepass "%s"\n' "$PW" "$PW" | REDISCLI_AUTH=wrong-password redis-cli -h 127.0.0.1 -p "$rp" 2>&1 | tr -d '\r')
    [ "$out" != "OK
OK" ] && [ "$(REDISCLI_AUTH=$NEWPW redis-cli -p "$rp" ping 2>&1 | tail -n 1)" = PONG ] && ok "真 Redis：登录密码不对时不是两行 OK（脚本会当成失败），密码也没被改" || bad "密码不对时的表现和脚本想的不一样：$(printf '%s' "$out" | head -3 | tr '\n' '|')"
    pid=$(cat "$R/redis.pid" 2>/dev/null)
    REDISCLI_AUTH=$NEWPW redis-cli -p "$rp" shutdown nosave >/dev/null 2>&1 || true
    i=0; while [ $i -lt 50 ] && [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; do i=$((i + 1)); sleep 0.2; done
    if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then kill -9 "$pid" 2>/dev/null; bad "测试用的 redis-server 没有正常退出（已强杀）"; else ok "测试用的 redis-server 已经收干净"; fi
  else
    bad "真的 redis-server 起不来：$(tail -3 "$R/redis.log" 2>/dev/null)"
  fi
else
  echo "  [跳过] 本机没有 redis-server / redis-cli，改密码做法的真 Redis 验证没有跑"
fi

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
