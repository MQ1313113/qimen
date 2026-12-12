#!/usr/bin/env bash
# 离线测试 ClickHouse 部署包里新写的部分（src-tauri/packs/clickhouse）：内存上限（生成配置）、修改账号密码、状态里的内存用量。
# 新旧渲染的逐字节比对在 pack-ch-render.sh，单机集群和 Keeper 探测在 pack-local.sh，这里不重复。
# docker 是假的、带状态：「服务」认哪个密码 = 部署目录里 users.d/users.xml 现在的内容（模拟 ClickHouse 自动重新加载；
# FAKE_NO_RELOAD 时停在安装那一刻的内容）；容器里自带的客户端读 client.xml；查不到容器时和真的一样
# （标准输出一个空行、标准错误的报错、退出码 1）。不连任何主机，不往仓库里写东西。
# 证明不了真实的 Docker / ClickHouse 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-ch-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/clickhouse"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-ch-scripts.XXXXXX")
TMP=$(cd "$TMP" && pwd -P)
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
check() { local what=$1; shift; if "$@"; then ok "$what"; else bad "$what"; fi; }
# expect <说明> <期望退出码> <输出里要有的文字（可空）> <命令…>
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | tail -5 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | tail -5 | sed 's/^/        /'; return; fi
  ok "$what"
}
perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }

BIN="$TMP/bin"; mkdir -p "$BIN"
export STATE="$TMP/state" CALLS="$TMP/calls.log"
mkdir -p "$STATE"; : >"$CALLS"

cat >"$BIN/docker" <<'EOS'
#!/bin/bash
echo "docker $*" >>"$CALLS"
missing() { echo; echo "Error response from daemon: No such container: $1" >&2; exit 1; }
sha() { if command -v sha256sum >/dev/null 2>&1; then printf '%s' "$1" | sha256sum | awk '{print $1}'; else printf '%s' "$1" | shasum -a 256 | awk '{print $1}'; fi; }
xml() { sed -n "s:.*<$1>\(.*\)</$1>.*:\1:p" "$2" | head -n 1; }
# 「服务」现在认的账号配置：平时就是部署目录里的 users.xml（自动重新加载）；FAKE_NO_RELOAD 时是安装那一刻的
server_users() { if [ -n "${FAKE_NO_RELOAD:-}" ]; then echo "$STATE/users.snapshot"; else echo "$BASE_DIR/clickhouse/users.d/users.xml"; fi; }
auth() { # auth <账号> <密码>
  local want
  [ -z "${FAKE_DOWN:-}" ] || { echo "Code: 210. DB::NetException: Connection refused (localhost:9000). (NETWORK_ERROR)" >&2; exit 210; }
  want=$(awk -v u="<$1>" '/<users>/{on=1} on && index($0, u){hit=1} hit && /password_sha256_hex/{gsub(/.*<password_sha256_hex>|<\/password_sha256_hex>.*/, ""); print; exit}' "$(server_users)" 2>/dev/null)
  if [ -n "$want" ] && [ "$want" = "$(sha "$2")" ]; then return 0; fi
  echo "Code: 516. DB::Exception: $1: Authentication failed: password is incorrect, or there is no user with such name. (AUTHENTICATION_FAILED)" >&2
  exit 4
}
case "$1" in
  inspect) [ -f "$STATE/container" ] || missing "${@: -1}"; exit 0 ;;
  ps) if [ -f "$STATE/container" ]; then case "${@: -1}" in '{{.Names}}') echo ch-server; echo ch-keeper ;; *) echo "  ch-server：Up 3 minutes (healthy)" ;; esac; fi; exit 0 ;;
  stats)
    [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "stats 失败" >&2; exit 1; }
    shift; for n in "$@"; do case "$n" in ch-*) echo "  内存 ${n}：1.2GiB / 4GiB（30.00%）" ;; esac; done
    exit 0 ;;
  exec) ;;
  *) exit 0 ;;
esac
shift
while [ $# -gt 0 ]; do case "$1" in -i) shift ;; -e) shift 2 ;; *) break ;; esac; done
[ -f "$STATE/container" ] || missing "$1"
shift   # 容器名
case "$1" in
  sh)
    # sh -c "umask 077; cat >/tmp/….xml"：把标准输入存成容器里的临时文件
    [ -z "${FAKE_NO_TMP:-}" ] || { echo "sh: can't create: Read-only file system" >&2; exit 1; }
    f=${3##*>}; cat >"$STATE/tmp-$(basename "$f")"; echo "$f" >>"$STATE/tmp-written"; exit 0 ;;
  rm) f="${@: -1}"; rm -f "$STATE/tmp-$(basename "$f")"; exit 0 ;;
  clickhouse-client)
    shift; cfg=""
    while [ $# -gt 0 ]; do case "$1" in --config-file) cfg=$2; shift 2 ;; --query) q=$2; shift 2 ;; *) shift ;; esac; done
    if [ -n "$cfg" ]; then
      file="$STATE/tmp-$(basename "$cfg")"
      [ -f "$file" ] || { echo "Code: 107. DB::Exception: File $cfg doesn't exist. (FILE_DOESNT_EXIST)" >&2; exit 107; }
    else
      file="$BASE_DIR/clickhouse/client.xml"   # 按单个文件挂进容器的那份
    fi
    u=$(xml user "$file"); p=$(xml password "$file")
    auth "$u" "$p"
    case "$q" in *currentUser*) echo "${FAKE_WHOAMI:-$u}" ;; *) echo 1 ;; esac
    exit 0 ;;
esac
exit 0
EOS
printf '#!/bin/bash\necho "chown $*" >>"$CALLS"\n' >"$BIN/chown"
printf '#!/bin/bash\nexit 0\n' >"$BIN/sleep"
printf '#!/bin/bash\nshift; exec "$@"\n' >"$BIN/timeout"
chmod +x "$BIN"/*
export PATH="$BIN:/usr/bin:/bin:/usr/sbin:/sbin"

DPW=Default-Pass-111; APW=App-Pass-222; RPW=Reader-Pass-333
H1=10.0.0.11 H2=10.0.0.12 H3=10.0.0.13 H4=10.0.0.14
NODES="$H1 22 ch,keeper 1 1 1
$H2 22 ch,keeper 1 2 2
$H3 22 keeper - - 3
$H4 22 proxy - - -"
base_env() {
  export CLUSTER_NAME=ch_prod BASE_DIR="$TMP/node/opt/clickhouse" DATA_DIR=/data/clickhouse KEEPER_DIR=/data/keeper
  export DEFAULT_PASSWORD=$DPW APP_USER=app APP_PASSWORD=$APW RO_USER=reader RO_PASSWORD=$RPW
  export INTERSERVER_PASSWORD=Inter-444 CLUSTER_SECRET=0123456789abcdef HAPROXY_STATS_PASSWORD=Stats-555 ALLOW_NETWORKS="10.0.0.0/8"
  export CH_IMAGE=clickhouse/clickhouse-server:25.3 KEEPER_IMAGE=clickhouse/clickhouse-keeper:25.3 HAPROXY_IMAGE=haproxy:2.8-alpine
  export CH_HTTP_PORT=8123 CH_TCP_PORT=9000 CH_INTERSERVER_PORT=9009 CH_METRICS_PORT=9363 KEEPER_PORT=9181 KEEPER_RAFT_PORT=9234 KEEPER_METRICS_PORT=9364
  export PROXY_HTTP_PORT=8123 PROXY_TCP_PORT=9000 PROXY_STATS_PORT=8404 PROXY_SERVER_MAXCONN=500 PROXY_TIMEOUT=600 MAX_EXECUTION_TIME=600 SYSTEM_LOG_TTL_DAYS=30
  export QIMEN_NODES="$NODES" QIMEN_NODE_HOST=$H1 QIMEN_NODE_ROLES=ch,keeper QIMEN_NODE_INDEX=0 QIMEN_LAYOUT=cluster QIMEN_PACK_ID=clickhouse
  export QIMEN_FIELD_SHARD=1 QIMEN_FIELD_REPLICA=1 QIMEN_FIELD_KEEPER_ID=1
  export QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=16384 QIMEN_ALLOW_NONROOT=1 QIMEN_WAIT_SECS=2 QIMEN_WAIT_STEP=1
  unset QIMEN_SUFFIX MEM_LIMIT_MB ACCOUNT NEW_PASSWORD VIP TLS_CERT TLS_KEY TLS_CA LOCAL_SUBNET
  unset FAKE_NO_RELOAD FAKE_DOWN FAKE_STATS_FAIL FAKE_NO_TMP FAKE_WHOAMI
}
reset() { rm -rf "$TMP/node" "$STATE"; mkdir -p "$STATE" "$TMP/node"; : >"$CALLS"; }
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
as() { echo "QIMEN_NODE_HOST=$1 QIMEN_NODE_ROLES=$2"; }
val() { sed -n "s:.*<$1>\(.*\)</$1>.*:\1:p" "$2" | head -n 1; }
sha() { if command -v sha256sum >/dev/null 2>&1; then printf '%s' "$1" | sha256sum | awk '{print $1}'; else printf '%s' "$1" | shasum -a 256 | awk '{print $1}'; fi; }

for f in "$PACK"/remote/*.sh "$PACK"/probe/*.sh; do bash -n "$f" || bad "语法：$f"; done; ok "脚本语法"

echo "== 内存上限：生成配置 =="
base_env; reset
I="$BASE_DIR/.incoming"
run remote/render.sh >/dev/null 2>&1 || bad "不设上限时生成配置失败"
cp -R "$I" "$TMP/nolimit"
! grep -rq 'mem_limit\|<max_server_memory_usage>' "$TMP/nolimit" && ok "没设上限：容器没有 mem_limit，ClickHouse 没有写死的总内存上限" || bad "没设上限却写了内存限制"
with MEM_LIMIT_MB=0 'run remote/render.sh' >/dev/null 2>&1
diff -r "$TMP/nolimit" "$I" >/dev/null && ok "上限填 0 = 不限制：生成的每个文件和没有这个参数时一字不差" || bad "上限填 0 时生成结果变了"
MIB=1048576
expect "设了上限（4096，机器 16384）：说清按多少调优" 0 "内存上限 4096 MB：ClickHouse 按 4096 MB 调优" with MEM_LIMIT_MB=4096 'run remote/render.sh'
yml="$I/docker-compose.yml"; perf="$I/clickhouse/config.d/performance.xml"; users="$I/clickhouse/users.d/users.xml"
[ "$(awk '/^  clickhouse:/{on=1} on && /mem_limit/{print; exit}' "$yml")" = "    mem_limit: 4096m" ] && ok "ClickHouse 容器的硬上限 = 参数里填的" || bad "ClickHouse 的 mem_limit 不对：$(grep -n mem_limit "$yml")"
[ "$(awk '/^  keeper:/{on=1} /^  clickhouse:/{on=0} on && /mem_limit/{print}' "$yml")" = "    mem_limit: 1024m" ] && [ "$(grep -c mem_limit "$yml")" = 2 ] && ok "同机的 Keeper 容器固定 1024MB" || bad "Keeper 的 mem_limit 不对"
smax=$(val max_server_memory_usage "$perf"); mark=$(val mark_cache_size "$perf"); unc=$(val uncompressed_cache_size "$perf"); qmax=$(val max_memory_usage "$users"); spill=$(val max_bytes_before_external_group_by "$users")
[ "$smax" = $((4096 * MIB * 80 / 100)) ] && ok "ClickHouse 自己的总内存上限 = 容器上限的 80%（留 20% 给统计不到的内存）" || bad "max_server_memory_usage 不对：${smax}"
[ "$qmax" = $((4096 * MIB * 40 / 100)) ] && [ "$spill" = $((4096 * MIB * 20 / 100)) ] && ok "单查询内存和落盘阈值按上限算（40% / 20%）" || bad "单查询内存不对：${qmax} / ${spill}"
[ "$mark" = $((4096 * MIB * 8 / 100)) ] && [ "$unc" = $((4096 * MIB / 8)) ] && ok "两个缓存跟着变小（8% 和 1/8）" || bad "缓存大小不对：${mark} / ${unc}"
[ $((mark + unc + qmax)) -lt "$smax" ] && [ "$smax" -lt $((4096 * MIB)) ] && ok "缓存 + 一个最大的查询 < ClickHouse 的总上限 < 容器的上限" || bad "各项加起来超过了上限"
omark=$(val mark_cache_size "$TMP/nolimit/clickhouse/config.d/performance.xml"); ounc=$(val uncompressed_cache_size "$TMP/nolimit/clickhouse/config.d/performance.xml"); oq=$(val max_memory_usage "$TMP/nolimit/clickhouse/users.d/users.xml")
[ "$mark" -lt "$omark" ] && [ "$unc" -lt "$ounc" ] && [ "$qmax" -lt "$oq" ] && ok "都比不限制时（按整台机器 16GB 算）小" || bad "设了上限却没有变小"
grep -q '<max_server_memory_usage_to_ram_ratio>0.8</max_server_memory_usage_to_ram_ratio>' "$perf" && ok "原来按比例的那一项还在（两项同时写时取小的）" || bad "按比例的那一项丢了"
if command -v xmllint >/dev/null 2>&1; then xmllint --noout "$perf" "$users" 2>/dev/null && ok "带上限的 performance.xml / users.xml 是合法的 XML" || bad "带上限的 XML 不合法"; fi
if command -v ruby >/dev/null 2>&1; then ruby -ryaml -e 'begin; y = YAML.load_file(ARGV[0], aliases: true); rescue ArgumentError; y = YAML.load_file(ARGV[0]); end; s = y["services"]; exit(s["clickhouse"]["mem_limit"] == "4096m" && s["keeper"]["mem_limit"] == "1024m" ? 0 : 1)' "$yml" 2>/dev/null && ok "带上限的 compose 是合法的 YAML，mem_limit 在各自的服务下面" || bad "带上限的 compose 不对"; fi
( cd "$I" && for f in $(find . -type f | sort); do case "$f" in ./docker-compose.yml | ./clickhouse/config.d/performance.xml | ./clickhouse/users.d/users.xml | ./.hardware) ;; *) cmp -s "$f" "$TMP/nolimit/$f" || exit 1 ;; esac; done ) && ok "别的文件（网络、集群、Keeper、账号以外的）和不限制时一样" || bad "设上限时动了不该动的文件"
with MEM_LIMIT_MB=32768 'run remote/render.sh' >/dev/null 2>&1
[ "$(val max_memory_usage "$users")" = "$oq" ] && grep -q '^    mem_limit: 32768m$' "$yml" && ok "上限比机器内存还大：调优仍按机器内存（取小的），容器上限照填的写" || bad "上限大于机器内存时不对"
[ "$(val max_server_memory_usage "$perf")" = $((16384 * MIB * 80 / 100)) ] && ok "这时总内存上限按机器内存的 80%" || bad "上限大于机器内存时 max_server_memory_usage 不对"
with MEM_LIMIT_MB=1024 'run remote/render.sh' >/dev/null 2>&1
[ "$(val mark_cache_size "$perf")" = $((1024 * MIB * 8 / 100)) ] && [ "$(val uncompressed_cache_size "$perf")" = $((1024 * MIB / 8)) ] && ok "上限很小（1024）：缓存不再有「至少 512MB / 固定 2GB」的下限" || bad "小上限时缓存还是大的：$(val mark_cache_size "$perf") / $(val uncompressed_cache_size "$perf")"
LOCALN="172.30.71.11 22 ch,keeper 1 1 1
172.30.71.12 22 ch,keeper 1 2 2
172.30.71.13 22 keeper - - 3
172.30.71.14 22 proxy - - -"
with MEM_LIMIT_MB=12000 QIMEN_LAYOUT=local QIMEN_SUFFIX=-1 QIMEN_NODE_HOST=172.30.71.11 "QIMEN_NODES=$LOCALN" 'run remote/render.sh' >/dev/null 2>&1
[ "$(val max_memory_usage "$users")" = $((8192 * MIB * 40 / 100)) ] && ok "单机集群：先按节点数平分（16384 / 2 = 8192），再和上限 12000 取小 = 8192" || bad "单机集群 + 上限时调优不对：$(val max_memory_usage "$users")"
with MEM_LIMIT_MB=4096 QIMEN_LAYOUT=local QIMEN_SUFFIX=-1 QIMEN_NODE_HOST=172.30.71.11 LOCAL_SUBNET=172.30.71 "QIMEN_NODES=$LOCALN" 'run remote/render.sh >/dev/null 2>&1 && run remote/local.sh compose proxy:8123 >/dev/null 2>&1'
[ "$(val max_memory_usage "$users")" = $((4096 * MIB * 40 / 100)) ] && grep -q '^    mem_limit: 4096m$' "$yml" && grep -q 'network_mode: "service:net"' "$yml" && ok "单机集群 + 上限 4096：按 4096 调优；改成内部网络之后上限还在" || bad "单机集群时上限丢了，或 local.sh 认不出带上限的 compose"
with $(as $H4 proxy) MEM_LIMIT_MB=8192 'run remote/render.sh' >/dev/null 2>&1
[ "$(grep mem_limit "$yml")" = "    mem_limit: 512m" ] && ok "入口（HAProxy）固定 512MB，不跟着参数变" || bad "入口的上限不对：$(grep mem_limit "$yml")"
with $(as $H3 keeper) QIMEN_FIELD_KEEPER_ID=3 MEM_LIMIT_MB=8192 'run remote/render.sh' >/dev/null 2>&1
[ "$(grep mem_limit "$yml")" = "    mem_limit: 1024m" ] && ok "单独的 Keeper 节点：1024MB" || bad "单独 Keeper 的上限不对：$(grep mem_limit "$yml")"
with $(as $H4 proxy) 'run remote/render.sh' >/dev/null 2>&1
! grep -q mem_limit "$yml" && ok "没设上限时入口也不写" || bad "没设上限却给入口写了 mem_limit"
expect "上限太小：拒绝" 1 "至少要 1024" with MEM_LIMIT_MB=512 'run remote/render.sh'
expect "上限不是数字" 1 "要填数字" with MEM_LIMIT_MB=4g 'run remote/render.sh'
awk '/^key = "MEM_LIMIT_MB"/{on=1} on && /^default = /{print; exit}' "$PACK/pack.toml" | grep -q '^default = "4096"$' && ok "清单里默认 4096" || bad "清单里 MEM_LIMIT_MB 的默认值不对"

echo "== 状态里的内存用量 =="
base_env; reset; : >"$STATE/container"
expect "带出各容器的内存用量" 0 "内存 ch-server：1.2GiB / 4GiB" run remote/status.sh
out=$(with FAKE_STATS_FAIL=1 'run remote/status.sh' 2>&1); rc=$?
[ $rc = 0 ] && printf '%s' "$out" | grep -q "ch-server：Up" && ! printf '%s' "$out" | grep -q "stats 失败" && ok "内存用量查不出来不影响状态命令" || bad "docker stats 失败把状态命令带坏了：$out"

echo "== 修改账号密码 =="
NPW=New-Pass-2026
installed() {
  base_env; reset
  run remote/render.sh >/dev/null 2>&1 && run remote/apply-config.sh --base-dir "$BASE_DIR" >/dev/null 2>&1 || bad "（准备）装不上"
  : >"$STATE/container"; cp "$BASE_DIR/clickhouse/users.d/users.xml" "$STATE/users.snapshot"; : >"$CALLS"
}
# 引擎做的事：check 通过后把新密码存成部署的那个参数，后面的步骤拿到的就是新值
engine_apply() { # engine_apply <参数名> [别的环境变量…]
  with "$1=$NPW" "${@:2}" 'run remote/render.sh >/dev/null 2>&1 && run remote/apply-config.sh --base-dir "$BASE_DIR" >/dev/null 2>&1'
}
pw() { with ACCOUNT=${ACC:-app} NEW_PASSWORD=$NPW "$@"; }
UX() { echo "$BASE_DIR/clickhouse/users.d/users.xml"; }

installed
expect "（准备）装好之后业务账号用保存的密码能登录" 0 "现在的密码和 Qimen 里保存的一致" pw 'run remote/passwd.sh check'
cp "$(UX)" "$TMP/users.before"; cp "$BASE_DIR/clickhouse/client.xml" "$TMP/client.before"
out=$(pw 'run remote/passwd.sh check' 2>&1)
cmp -s "$TMP/users.before" "$(UX)" && cmp -s "$TMP/client.before" "$BASE_DIR/clickhouse/client.xml" && ok "检查这一步什么都没改" || bad "检查这一步改了配置"
[ -s "$STATE/tmp-written" ] && [ -z "$(ls "$STATE" | grep '^tmp-\.qimen')" ] && ok "容器里的临时凭据文件用完就删了" || bad "容器里留下了带密码的临时文件"
expect "还没分发新配置时，新密码登录不了（验证这一步不是摆设）" 1 "ClickHouse 还不认新密码" pw 'run remote/passwd.sh verify'
engine_apply APP_PASSWORD
grep -q "<password_sha256_hex>$(sha "$NPW")</password_sha256_hex>" "$(UX)" && ! grep -q "$(sha "$APW")" "$(UX)" && ok "配置文件里业务账号的密码换成了新的（存的是 SHA-256，不是明文）" || bad "users.xml 里没有换"
grep -q "$(sha "$DPW")" "$(UX)" && grep -q "$(sha "$RPW")" "$(UX)" && cmp -s "$TMP/client.before" "$BASE_DIR/clickhouse/client.xml" && ok "别的账号和容器里的客户端凭据没动" || bad "改业务账号时动了别的账号"
out=$(pw APP_PASSWORD=$NPW 'run remote/passwd.sh verify' 2>&1); rc=$?
[ $rc = 0 ] && printf '%s' "$out" | grep -q "业务账号 app 的密码已经改成新的，并用新密码登录验证过" && ok "用新密码登录验证通过" || bad "验证失败：$out"
grep -qF -e "$NPW" -e "$APW" -e "$DPW" "$CALLS" && bad "密码出现在 docker 的命令行上" || ok "新旧密码都不在任何命令行上（经标准输入写进容器里的临时文件）"
printf '%s' "$out" | grep -qF -e "$NPW" -e "$APW" && bad "输出里有密码" || ok "输出里没有密码"
[ -z "$(ls "$STATE" | grep '^tmp-\.qimen')" ] && [ -s "$STATE/tmp-written" ] && ok "临时凭据文件写过、也都删了" || bad "临时凭据文件没有清理"
! grep -q "compose\|restart" "$CALLS" && ok "没有重启、没有重建容器" || bad "改密码却动了容器"
expect "旧密码确实不能用了" 0 "现在在服务里的密码和 Qimen 里保存的不一样" pw 'run remote/passwd.sh check'

installed
engine_apply APP_PASSWORD
expect "ClickHouse 没有重新加载：如实报，并说清两边现在各是什么" 1 "配置文件已经换成新密码、Qimen 里保存的也是新密码，但等了 2 秒 ClickHouse 还不认新密码" pw FAKE_NO_RELOAD=1 'run remote/passwd.sh verify'
expect "这时指了出路" 1 "点「滚动重启」让它重新读配置" pw FAKE_NO_RELOAD=1 'run remote/passwd.sh verify'
expect "验证时服务连不上：不说成密码不对" 1 "用新密码登录验证不了" pw FAKE_DOWN=1 'run remote/passwd.sh verify'

installed
ACC=ro
expect "只读账号：检查" 0 "只读账号 reader：现在的密码和 Qimen 里保存的一致" pw 'run remote/passwd.sh check'
engine_apply RO_PASSWORD
expect "只读账号：验证" 0 "只读账号 reader 的密码已经改成新的" pw 'run remote/passwd.sh verify'
grep -q "$(sha "$APW")" "$(UX)" && ok "业务账号没受影响" || bad "改只读账号时动了业务账号"

installed
ACC=default
expect "管理员：检查" 0 "管理员账号 default：现在的密码和 Qimen 里保存的一致" pw 'run remote/passwd.sh check'
engine_apply DEFAULT_PASSWORD
[ "$(val password "$BASE_DIR/clickhouse/client.xml")" = "$NPW" ] && ok "容器里客户端的凭据（client.xml）跟着换了" || bad "client.xml 没有跟着换"
expect "管理员：验证（新密码能登录，容器里自带的客户端也能用）" 0 "管理员账号 default 的密码已经改成新的" pw 'run remote/passwd.sh verify'
expect "（接上）状态命令照常查得出来" 0 "ch-server：Up" with DEFAULT_PASSWORD=$NPW 'run remote/status.sh'
cp "$TMP/client.before" "$BASE_DIR/clickhouse/client.xml"
expect "管理员改了但 client.xml 还是旧的：报出来" 1 "容器里自带的客户端凭据（client.xml）还是旧的" pw 'run remote/passwd.sh verify'
ACC=app

installed
expect "改了账号名：检查时说明会按新名字建、旧名字的会消失" 0 "这台的配置里还没有账号 app2" pw APP_USER=app2 'run remote/passwd.sh check'
engine_apply APP_PASSWORD APP_USER=app2
expect "新名字的账号用新密码能登录" 0 "业务账号 app2 的密码已经改成新的" pw APP_USER=app2 'run remote/passwd.sh verify'
expect "原来那个名字的账号没有了" 1 "还不认新密码" pw 'run remote/passwd.sh verify'
installed
expect "配置里没有的账号名：说明会新建" 0 "这台的配置里还没有账号 quota_x" pw APP_USER=quota_x 'run remote/passwd.sh check'

installed
with APP_USER=svc 'run remote/render.sh >/dev/null 2>&1 && run remote/apply-config.sh --base-dir "$BASE_DIR" >/dev/null 2>&1'
expect "账号名和 <profiles> 里的节同名（app）但 <users> 里没有：不算已有" 0 "这台的配置里还没有账号 app" pw 'run remote/passwd.sh check'

installed
expect "有人手工改过配置（旧密码对不上）：提醒，照样能改" 0 "和 Qimen 里保存的不一样（有人手工改过配置？）。这次会按新密码覆盖" pw APP_PASSWORD=Not-The-Real-One 'run remote/passwd.sh check'
: >"$CALLS"
expect "容器里的管理员凭据登录不了：不改" 1 "容器里的管理员凭据登录不了（先点「状态」看看）。没有改任何东西" pw 'printf "<config><user>default</user><password>wrong</password></config>" >"$BASE_DIR/clickhouse/client.xml"; run remote/passwd.sh check'
installed
expect "服务连不上：不改" 1 "没有改任何东西" pw FAKE_DOWN=1 'run remote/passwd.sh check'
expect "容器里写不了临时文件：不改，也不说成密码不对" 1 "核对不了业务账号 app 现在的密码：在容器 ch-server 里写不了临时文件。没有改任何东西" pw FAKE_NO_TMP=1 'run remote/passwd.sh check'
expect "登录上了却不是这个账号：不算通过" 1 "不是 app" pw FAKE_WHOAMI=default 'run remote/passwd.sh check'
expect "新密码里有 <" 1 "不能包含空白或 < > &" pw 'NEW_PASSWORD=abc<def1' 'run remote/passwd.sh check'
expect "新密码里有空格" 1 "不能包含空白" pw 'NEW_PASSWORD=abc def1' 'run remote/passwd.sh check'
expect "新密码不到 6 位" 1 "至少 6 位" pw NEW_PASSWORD=abc12 'run remote/passwd.sh check'
expect "没有新密码" 1 "没有收到新密码" pw NEW_PASSWORD= 'run remote/passwd.sh check'
expect "不认识的账号" 1 "不认识的账号：stats" pw ACCOUNT=stats 'run remote/passwd.sh check'
expect "不认识的步骤" 1 "用法" pw 'run remote/passwd.sh change'
: >"$CALLS"
expect "不是 ClickHouse 节点：什么都不做" 0 "" pw $(as $H4 proxy) 'run remote/passwd.sh check'
[ ! -s "$CALLS" ] && ok "入口节点没有碰 docker" || bad "入口节点也去执行了"
expect "单机集群：容器名带节点的后缀" 1 "容器 ch-server-2 不存在" pw QIMEN_SUFFIX=-2 "STATE=$TMP/empty" 'run remote/passwd.sh check'
rm -f "$STATE/container"
expect "容器不存在" 1 "容器 ch-server 不存在（还没有安装，或者已经停止）。没有改任何东西" pw 'run remote/passwd.sh check'

echo "== 修改账号密码：清单 =="
T="$PACK/pack.toml"
cmd=$(awk '/^\[\[command\]\]/{on=0} /^id = "passwd"$/{on=1} on' "$T" | awk '/^\[\[command\]\]/{exit} {print}')
printf '%s\n' "$cmd" | grep -q '^steps = \["passwd", "render", "localize", "apply", "passwd-verify"\]$' && ok "步骤：检查 → 生成配置 →（单机集群）安排网络 → 同步配置 → 用新密码验证" || bad "passwd 命令的步骤不对"
printf '%s\n' "$cmd" | grep -q '^after = "passwd"$' && printf '%s\n' "$cmd" | grep -q '^danger = true$' && ok "检查通过后保存新密码（后面生成配置用的就是新值）；是危险命令（要确认）" || bad "passwd 命令的 saves / danger 不对"
opts=$(printf '%s\n' "$cmd" | sed -n 's/^options = //p' | tr -d '[]" ' | tr ',' ' ')
miss=""; for o in $opts; do printf '%s\n' "$cmd" | grep -q "^$o = \"[A-Z_]*PASSWORD\"$" || miss="$miss $o"; done
[ "$opts" = "app ro default" ] && [ -z "$miss" ] && ok "每个可选的账号都对到了一个密码参数（${opts}）" || bad "有账号没有对应的密码参数：${opts} /$miss"
printf '%s\n' "$cmd" | grep -q 'CLUSTER_SECRET\|INTERSERVER' && bad "节点间的密钥不该出现在可改的账号里" || ok "节点间的密钥（CLUSTER_SECRET / 副本间复制密码）不在可改的账号里"
for st in passwd passwd-verify; do
  blk=$(awk -v id="$st" '/^\[\[step\]\]/{on=0} $0 == "id = \"" id "\""{on=1} on' "$T" | awk '/^\[\[/{exit} {print}')
  printf '%s\n' "$blk" | grep -q '^on = \["ch"\]$' && ! printf '%s\n' "$blk" | grep -q '^single' || bad "步骤 ${st} 要在每台 ClickHouse 节点上执行（不能写 single）"
done
ok "检查和验证都在每台 ClickHouse 节点上执行（账号配置每台各存一份）"

echo
if [ "$failn" = 0 ]; then echo "全部通过：${pass} 项"; else echo "有 ${failn} 项没通过（通过 ${pass} 项）"; exit 1; fi
