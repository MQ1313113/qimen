#!/usr/bin/env bash
# 六个 Compose 包（ClickHouse / EMQX / Kafka / MinIO / RabbitMQ / RocketMQ）「安装前检查」（remote/check-node.sh）的离线测试：
# 目标机器不一定是新机器——端口被别的程序 / 别的容器占着、同名容器不是这套部署建的、部署目录 / 数据目录里有别的东西，
# 都要拦住并说清楚；这套部署自己的容器、之前的目录要放行。
# docker / ss / ip 都是假的（带状态），/proc 和 /etc/os-release 换成测试用的文件。不连任何主机，不往仓库里写东西。
# 证明不了真实 Docker / 各产品在真机上的行为。
#
# 用法：/bin/bash cluster/tests/pack-precheck.sh
#       QIMEN_TEST_PACKS=<packs 目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACKS=${QIMEN_TEST_PACKS:-"$ROOT/src-tauri/packs"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-precheck.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
# expect <说明> <期望退出码> <输出里要有的文字（可空）> <命令…>
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | tail -6 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | tail -6 | sed 's/^/        /'; return; fi
  ok "$what"
}

BIN="$TMP/bin"; mkdir -p "$BIN"
STATE="$TMP/state"; FX="$TMP/fx"
export STATE TMP FXPATH="$FX"

# ---------------- 假命令 ----------------
# 假 docker：容器在 $STATE/containers，每行 名字|ID|工作目录|运行中(true/false)|状态|端口映射
cat >"$BIN/docker" <<'EOS'
#!/bin/bash
case "$1" in
  --version) echo "Docker version 29.7.2, build x"; exit 0 ;;
esac
list() { [ -f "$STATE/containers" ] && cat "$STATE/containers"; }
case "$1" in
  ps)
    case "$*" in
      *'{{.Names}} {{.Ports}}'*)
        list | while IFS='|' read -r name id wd run st ports; do [ -n "$name" ] && echo "$name $ports"; done; exit 0 ;;
      *'{{.ID}} {{.Names}}'*)
        list | while IFS='|' read -r name id wd run st ports; do [ "$run" = true ] && echo "$id $name"; done; exit 0 ;;
      *'{{.Names}}'*)
        list | while IFS='|' read -r name id wd run st ports; do [ "$run" = true ] && echo "$name"; done; exit 0 ;;
    esac
    exit 0 ;;
  inspect)
    fmt=""; shift
    while [ $# -gt 0 ]; do case "$1" in -f | --format) fmt=$2; shift 2 ;; *) name=$1; shift ;; esac; done
    hit=""
    while IFS='|' read -r n i wd run st ports; do [ "$n" = "$name" ] && hit=1 && break; done <<EOF
$(list)
EOF
    if [ -z "$hit" ]; then echo; echo "Error response from daemon: No such container: $name" >&2; exit 1; fi
    case "$fmt" in
      '') echo "[{\"Id\":\"$i\"}]"; exit 0 ;;
      *working_dir*) echo "$wd"; exit 0 ;;
      *'.Id'*) echo "$i"; exit 0 ;;
      *State.Running*) echo "$run"; exit 0 ;;
      *State.Status*) echo "$st"; exit 0 ;;
    esac
    exit 0 ;;
esac
exit 0
EOS
# 假 ss：FAKE_USERS="端口:进程名:pid …" 有人在听、看得到进程；FAKE_BUSY="端口 …" 有人在听、看不到进程
cat >"$BIN/ss" <<'EOS'
#!/bin/bash
echo "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process"
for u in ${FAKE_USERS:-}; do
  p=${u%%:*}; r=${u#*:}
  echo "LISTEN 0 511 0.0.0.0:$p 0.0.0.0:* users:((\"${r%%:*}\",pid=${r#*:},fd=6))"
done
for p in ${FAKE_BUSY:-}; do echo "LISTEN 0 511 0.0.0.0:$p 0.0.0.0:*"; done
EOS
# 假 ip：本机的地址（默认 10.0.0.11）
cat >"$BIN/ip" <<'EOS'
#!/bin/bash
for a in ${FAKE_ADDRS:-10.0.0.11}; do echo "2: eth0    inet $a/24 brd 10.0.0.255 scope global eth0"; done
EOS
printf '#!/bin/bash\necho 8\n' >"$BIN/nproc"
printf '#!/bin/bash\nexit 0\n' >"$BIN/ping"
printf '#!/bin/bash\nexit 0\n' >"$BIN/timeout"
printf '#!/bin/bash\nexit 0\n' >"$BIN/systemctl"
printf '#!/bin/bash\nexit 0\n' >"$BIN/timedatectl"
chmod +x "$BIN"/*
export PATH="$BIN:$PATH"

mkdir -p "$FX"
printf 'MemTotal:       65536000 kB\n' >"$FX/meminfo"
printf 'PRETTY_NAME="Rocky Linux 9.4"\nID=rocky\n' >"$FX/os-release"

# 假容器 ID：64 位十六进制（名字算出来，同一个名字每次都一样）
id64() { local h; h=$(printf '%s' "$1" | md5); echo "$h$h"; }
# add_c <名字> <工作目录> [运行中(true/false)] [状态] [ID] [端口映射]
add_c() { echo "${1}|${5:-$(id64 "$1")}|${2:-}|${3:-true}|${4:-running}|${6:-}" >>"$STATE/containers"; }
# 进程 $1 在容器 $2 里（/proc/<pid>/cgroup）
cg() { mkdir -p "$FX/proc/$1"; printf '0::/system.slice/docker-%s.scope\n' "$2" >"$FX/proc/$1/cgroup"; }

pkg_check() { bash "$TMP/$PKG-check.sh" </dev/null; }
export PKG

fresh() {
  rm -rf "$TMP/opt" "$TMP/data" "$STATE" "$FX/proc"
  mkdir -p "$STATE"; : >"$STATE/containers"
  unset FAKE_USERS FAKE_BUSY FAKE_ADDRS
}

# 每个包：角色、要占的端口、这个角色在这台机器上的容器名、数据目录里这套部署的子目录、放行时那句话
cfg() {
  PKG=$1
  case "$PKG" in
    clickhouse) ROLES="ch,keeper"; PORT=8123; OURS=ch-server; SUB=data ;;
    emqx) ROLES="emqx"; PORT=1883; OURS=emqx; SUB=data ;;
    kafka) ROLES="broker,controller"; PORT=9092; OURS=kafka; SUB=data ;;
    minio) ROLES="minio"; PORT=9002; OURS=minio; SUB=data1 ;;
    rabbitmq) ROLES="rabbit"; PORT=5672; OURS=rabbitmq; SUB=data ;;
    rocketmq) ROLES="namesrv,broker"; PORT=10911; OURS=rmq-broker; SUB=store ;;
  esac
  BASE="$TMP/opt/$PKG"; DATA="$TMP/data/$PKG"; KEEPER="$TMP/data/$PKG-keeper"
  sed -e "s#/proc/meminfo#$FX/meminfo#g" -e "s#/etc/os-release#$FX/os-release#g" \
    -e "s#\"/proc/\${pid}#\"$FX/proc/\${pid}#g" "$PACKS/$PKG/remote/check-node.sh" >"$TMP/$PKG-check.sh"
  if ! grep -q "$FX/proc/" "$TMP/$PKG-check.sh"; then bad "$PKG：/proc/<pid>/cgroup 没换成测试用的文件"; fi
  export QIMEN_NODE_HOST=10.0.0.11 QIMEN_NODE_ROLES="$ROLES" QIMEN_LAYOUT=cluster QIMEN_SUFFIX="" QIMEN_PACK_ID="$PKG"
  export QIMEN_NODES="10.0.0.11 22 $ROLES -
10.0.0.12 22 $ROLES -
10.0.0.13 22 $ROLES -"
  export BASE_DIR="$BASE" DATA_DIR="$DATA" KEEPER_DIR="$KEEPER"
  export ROLES PORT OURS SUB
  unset QIMEN_NOW TLS_CERT
  fresh
}

for PKG in clickhouse emqx kafka minio rabbitmq rocketmq; do
  echo "== $PKG =="
  bash -n "$PACKS/$PKG/remote/check-node.sh" && ok "脚本语法" || bad "脚本语法"
  cfg "$PKG"

  expect "干净的主机（什么容器都没有）：检查通过" 0 "检查通过" pkg_check

  expect "端口被别的程序占着：拦住并说出是哪个程序" 1 "（占用者：${PORT}（nginx）" env FAKE_USERS="$PORT:nginx:4242" bash -c "$(declare -f pkg_check); pkg_check"

  # 这套部署自己的容器在跑、端口上看到的正是它：放行（重复安装 / 改配置重启）
  fresh
  add_c "$OURS" "$BASE" true running
  cg 5001 "$(id64 "$OURS")"
  OUR_LINE="端口已被本集群的容器占用（重启场景，正常）： $PORT"
  [ "$PKG" = minio ] && OUR_LINE="端口已被这套部署的容器占用（重复安装，正常）： $PORT"
  expect "端口是这套部署自己的容器在用（之前起的）：放行" 0 "$OUR_LINE" env FAKE_USERS="$PORT:redis-server:5001" bash -c "$(declare -f pkg_check); pkg_check"
  expect "同名容器是这套部署的：说明会接着用" 0 "容器 $OURS 是这套部署之前起的：接着用" pkg_check

  # 端口被别的容器占着：说出是哪个容器
  fresh
  add_c other-app "" true running
  cg 5002 "$(id64 other-app)"
  expect "端口被别的容器占着：说出容器名" 1 "（占用者：${PORT}（容器 other-app）" env FAKE_USERS="$PORT:redis-server:5002" bash -c "$(declare -f pkg_check); pkg_check"

  # 同名容器不是这套部署建的
  fresh
  add_c "$OURS" "$TMP/somewhere-else" true running
  expect "已经有一个同名容器、不是这套部署的：拦住" 1 "已经有一个叫 $OURS 的容器（running），不是这套部署创建的" pkg_check

  # 别的容器只提醒
  fresh
  add_c web-1 "" true running
  expect "机器上别的容器在运行：只提醒" 0 "这台机器上还有别的容器在运行：web-1（不影响安装，只是提醒）" pkg_check

  # 部署目录
  fresh; mkdir -p "$BASE"; : >"$BASE/other.txt"
  expect "部署目录里有别的东西：拦住并列出来" 1 "部署目录 $BASE 里已经有别的东西（other.txt）" pkg_check
  : >"$BASE/.incoming"
  expect "部署目录里有这套部署之前放的东西：放行并说明" 0 "部署目录 $BASE 里有这套部署之前放的东西（.incoming）：会接着用" pkg_check

  # 数据目录
  fresh; mkdir -p "$DATA"; : >"$DATA/other.db"
  expect "数据目录里有别的东西：拦住并列出来" 1 "数据目录 $DATA 里已经有别的东西（other.db）" pkg_check
  rm -f "$DATA/other.db"; mkdir -p "$DATA/$SUB"
  expect "数据目录里是这套部署的目录（${SUB}）：放行" 0 "检查通过" pkg_check
  rm -rf "$DATA/$SUB"; mkdir -p "$DATA/lost+found"
  expect "数据目录里只有 lost+found：不算别的东西" 0 "检查通过" pkg_check
done

echo
if [ "$failn" -eq 0 ]; then echo "全部通过（$pass 项）"; else echo "失败 $failn 项（通过 $pass 项）"; exit 1; fi
