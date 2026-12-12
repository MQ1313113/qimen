#!/usr/bin/env bash
# 离线测试 MinIO 部署包的节点脚本（src-tauri/packs/minio）：校验、生成配置、同步、探测、重建、建桶和账号、冒烟测试、状态。
# docker 是假的、带状态：容器在不在、健康接口回什么、mc 的各个子命令；「查不到容器」那一面和真的一样
# （标准输出一个空行、标准错误的报错、退出码 1）。不连任何主机，不往仓库里写东西。
# 证明不了真实的 Docker、MinIO、mc、HAProxy 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-minio-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/minio"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-minio-scripts.XXXXXX")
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
case "$1" in
  inspect) [ -f "$STATE/container" ] || missing "${@: -1}"; exit 0 ;;
  logs) printf '%s\n' "${FAKE_LOGS:-}"; exit 0 ;;
  ps) if [ -f "$STATE/container" ]; then case "${@: -1}" in '{{.Names}}') echo minio ;; *) echo "  minio：Up 3 minutes (healthy)" ;; esac; fi; exit 0 ;;
  compose)
    [ -z "${FAKE_UP_FAIL:-}" ] || { echo "compose 失败" >&2; exit 1; }
    case "$*" in *"up -d"*)
      : >"$STATE/container"; grep '^MINIO_IMAGE=' .env >"$STATE/image-at-up" 2>/dev/null
      # 管理员账号密码是容器启动那一刻 minio.env 里的：之后改文件不重建，服务里还是旧的
      if [ -f ./minio/minio.env ]; then cp ./minio/minio.env "$STATE/env-at-up"; fi ;;
    esac
    exit 0 ;;
  stats)
    [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "stats 失败" >&2; exit 1; }
    for n in "$@"; do case "$n" in minio*) echo "  内存 ${n}：210MiB / 1GiB（20.51%）" ;; esac; done
    exit 0 ;;
  exec) ;;
  *) exit 0 ;;
esac
[ -f "$STATE/container" ] || missing minio
shift
while [ $# -gt 0 ]; do
  case "$1" in -i) shift ;; -e) echo "ENV $2=${!2:+已传入}" >>"$CALLS"; shift 2 ;; *) break ;; esac
done
shift   # 容器名
case "$1" in
  curl)
    # 有的镜像里没有 curl：和真的一样，docker exec 报找不到可执行文件
    [ -z "${FAKE_NO_INNER_CURL:-}" ] || { echo 'OCI runtime exec failed: exec: "curl": executable file not found in $PATH' >&2; exit 126; }
    url="${@: -1}"
    case "$url" in
      *maintenance=true*) code=${FAKE_MAINT:-200} ;;
      */health/cluster*) code=${FAKE_CLUSTER:-200} ;;
      */health/live*) code=${FAKE_LIVE:-200} ;;
      *) code=404 ;;
    esac
    [ "$code" = 000 ] && { printf '000'; exit 7; }
    printf '%s' "$code"; exit 0 ;;
  mc)
    shift
    if [ "$1 ${2:-}" = "ls qimencheck" ]; then
      # 以业务账号的身份连：账号密码要和服务里现在的一样
      [ -z "${FAKE_APP_LOGIN_FAIL:-}" ] || { echo "mc: <ERROR> Unable to list folder. The request signature we calculated does not match the signature you provided." >&2; exit 1; }
      [ -f "$STATE/user" ] || { echo "mc: <ERROR> The Access Key Id you provided does not exist in our records." >&2; exit 1; }
      read -r fu fp <"$STATE/user"
      case "${MC_HOST_qimencheck:-}" in "http://$fu:$fp@127.0.0.1:"*) exit 0 ;; esac
      echo "mc: <ERROR> The request signature we calculated does not match the signature you provided." >&2; exit 1
    fi
    good=${FAKE_GOOD_URL:-}
    if [ -z "$good" ] && [ -f "$STATE/env-at-up" ]; then
      ru=$(sed -n 's/^MINIO_ROOT_USER=//p' "$STATE/env-at-up"); rp=$(sed -n 's/^MINIO_ROOT_PASSWORD=//p' "$STATE/env-at-up")
      good="http://$ru:$rp@${MC_HOST_local##*@}"
    fi
    [ "${MC_HOST_local:-}" = "${good:-${MC_HOST_local:-}}" ] || { echo "mc: <ERROR> Unable to get service info. The Access Key Id you provided does not exist in our records." >&2; exit 1; }
    case "$1 ${2:-}" in
      "admin info") echo "●  127.0.0.1:9000"; echo "   Uptime: 3 minutes"; echo "   Drives: 4/4 OK"; exit 0 ;;
      "admin user")
        case "$3" in
          add)
            pw=$(cat); [ -n "$pw" ] || { echo "mc: <ERROR> empty secret" >&2; exit 1; }
            # FAKE_ADD_FAIL_ON=N：第 N 次设置密码时失败（模拟「改得过去、改不回来」）
            n=$(($(cat "$STATE/add-count" 2>/dev/null || echo 0) + 1)); echo "$n" >"$STATE/add-count"
            [ "${FAKE_ADD_FAIL_ON:-0}" != "$n" ] || { echo "mc: <ERROR> Unable to add new user. Server not initialized." >&2; exit 1; }
            # 一个账号一份记录（真的 MinIO 里别的账号不受影响；这里只留最后设的那个 + 名单）
            echo "$5 $pw" >"$STATE/user"; echo "$5" >>"$STATE/users-ever"; echo "Added user \`$5\` successfully."; exit 0 ;;
          info) { [ -f "$STATE/user" ] && [ "$(cut -d' ' -f1 "$STATE/user")" = "$5" ]; } || { echo "mc: <ERROR> Unable to get user info. The specified user does not exist." >&2; exit 1; }; echo "AccessKey: $5"; echo "Status: enabled"; [ -f "$STATE/policy" ] && echo "PolicyName: readwrite"; exit 0 ;;
          remove) [ -z "${FAKE_REMOVE_FAIL:-}" ] || exit 1; rm -f "$STATE/user" "$STATE/policy"; echo "Removed user \`$5\` successfully."; exit 0 ;;
        esac ;;
      "admin policy")
        [ -z "${FAKE_NO_ATTACH:-}" ] || exit 1
        if [ -f "$STATE/policy" ]; then echo "mc: <ERROR> policy already attached" >&2; exit 1; fi
        : >"$STATE/policy"; exit 0 ;;
    esac
    case "$1" in
      mb) b="${@: -1}"; b=${b#local/}; case " $* " in *" --ignore-existing "*) ;; *) [ ! -e "$STATE/b-$b" ] || { echo "mc: <ERROR> bucket exists" >&2; exit 1; } ;; esac; mkdir -p "$STATE/b-$b"; echo "Bucket created successfully \`local/$b\`."; exit 0 ;;
      pipe) p=${2#local/}; [ -z "${FAKE_PIPE_FAIL:-}" ] || { echo "mc: <ERROR> write failed" >&2; exit 1; }; cat >"$STATE/b-${p%%/*}/obj"; exit 0 ;;
      cat) p=${2#local/}; if [ -n "${FAKE_CORRUPT:-}" ]; then echo garbage; else cat "$STATE/b-${p%%/*}/obj"; fi; exit 0 ;;
      rm) p="${@: -1}"; p=${p#local/}; rm -f "$STATE/b-${p%%/*}/obj"; exit 0 ;;
      rb) [ -z "${FAKE_RB_FAIL:-}" ] || exit 1; b="${@: -1}"; rm -rf "$STATE/b-${b#local/}"; exit 0 ;;
      ls) b="${@: -1}"; [ -d "$STATE/b-${b#local/}" ]; exit ;;
    esac
    exit 1 ;;
esac
exit 0
EOS
cat >"$BIN/curl" <<'EOS'
#!/bin/bash
# 服务器上的 curl（探测先从服务器上问健康接口）。容器不在 = 端口没人听 = 000
echo "hostcurl $*" >>"$CALLS"
if [ -n "${FAKE_HOST_CURL_DOWN:-}" ] || [ ! -f "$STATE/container" ]; then printf '000'; exit 7; fi
url="${@: -1}"
case "$url" in
  *maintenance=true*) code=${FAKE_MAINT:-200} ;;
  */health/cluster*) code=${FAKE_CLUSTER:-200} ;;
  */health/live*) code=${FAKE_LIVE:-200} ;;
  *) code=404 ;;
esac
[ "$code" = 000 ] && { printf '000'; exit 7; }
printf '%s' "$code"
EOS
printf '#!/bin/bash\necho "chown $*" >>"$CALLS"\n' >"$BIN/chown"
printf '#!/bin/bash\nexit 0\n' >"$BIN/sleep"
chmod +x "$BIN"/*
export PATH="$BIN:/usr/bin:/bin:/usr/sbin:/sbin"

PW=Root-Pass.12345; APW=App-Pass.67890; SPW=Stats_Pass_1
H1=10.0.0.11 H2=10.0.0.12 H3=10.0.0.13 H4=10.0.0.14 H5=10.0.0.21
FOUR="$H1 22 minio
$H2 22 minio
$H3 22 minio
$H4 22 minio
$H5 22 proxy"
base_env() {
  export CLUSTER_NAME=minio_prod BASE_DIR="$TMP/node/opt/minio" DATA_DIR="$TMP/node/data/minio" TZ_NAME=Asia/Shanghai DRIVES_PER_NODE=1
  export MINIO_IMAGE=pgsty/minio:RELEASE.2026-08-04T00-00-00Z HAPROXY_IMAGE=haproxy:2.8-alpine
  export ROOT_USER=minioadmin ROOT_PASSWORD=$PW BUCKET="" APP_USER="" APP_PASSWORD=$APW STATS_PASSWORD=$SPW
  export API_PORT=9000 CONSOLE_PORT=9001 PROXY_API_PORT=9000 PROXY_CONSOLE_PORT=9001 PROXY_STATS_PORT=8407
  export QIMEN_NODES="$FOUR" QIMEN_NODE_HOST=$H1 QIMEN_NODE_ROLES=minio QIMEN_LAYOUT=cluster QIMEN_ALLOW_NONROOT=1 QIMEN_PACK_ID=minio
  export QIMEN_WAIT_SECS=2 QIMEN_WAIT_STEP=1
  unset QIMEN_SUFFIX IMAGE SMOKE_KEEP FAKE_HOST_CURL_DOWN FAKE_NO_INNER_CURL FAKE_LIVE FAKE_CLUSTER FAKE_MAINT FAKE_LOGS FAKE_UP_FAIL FAKE_GOOD_URL FAKE_NO_ATTACH FAKE_PIPE_FAIL FAKE_CORRUPT FAKE_RB_FAIL
  unset MEM_LIMIT_MB ACCOUNT NEW_PASSWORD FAKE_STATS_FAIL FAKE_APP_LOGIN_FAIL FAKE_ADD_FAIL_ON FAKE_REMOVE_FAIL LOCAL_SUBNET
}
reset() { rm -rf "$TMP/node" "$STATE"; mkdir -p "$STATE" "$TMP/node"; : >"$CALLS"; }
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
as() { echo "QIMEN_NODE_HOST=$1 QIMEN_NODE_ROLES=$2"; }
ONE="QIMEN_NODES=$H1 22 minio"

for f in "$PACK"/remote/*.sh "$PACK"/probe/*.sh; do bash -n "$f" || bad "语法：$f"; done; ok "脚本语法"

echo "== 校验节点和参数 =="
base_env
expect "4 台 + 1 台入口" 0 "校验通过：MinIO 4 台 × 每台 1 块盘 = 4 块，入口 1 台" run remote/check-inventory.sh
expect "单机" 0 "校验通过：MinIO 单机（1 台，1 块盘），入口 0 台" with "$ONE" 'run remote/check-inventory.sh'
expect "单机多块盘" 0 "MinIO 单机（1 台，4 块盘）" with "$ONE" DRIVES_PER_NODE=4 'run remote/check-inventory.sh'
expect "没有 MinIO 节点" 1 "至少要有一台担任「MinIO 节点」" with "QIMEN_NODES=$H5 22 proxy" 'run remote/check-inventory.sh'
expect "两台各一块盘：不够 4 块" 1 "硬盘总数至少要 4 块（现在 2 台 × 1 块 = 2 块）" with "QIMEN_NODES=$H1 22 minio
$H2 22 minio" 'run remote/check-inventory.sh'
expect "两台各两块盘：够数但提醒坏一台就写不了" 0 "坏一台就可能写不了" with "QIMEN_NODES=$H1 22 minio
$H2 22 minio" DRIVES_PER_NODE=2 'run remote/check-inventory.sh'
SEVENTEEN=$(i=1; while [ $i -le 17 ]; do echo "10.0.1.$i 22 minio"; i=$((i + 1)); done)
expect "17 台各一块盘：17 块分不成组" 1 "硬盘总数 17 块分不成组" with "QIMEN_NODES=$SEVENTEEN" 'run remote/check-inventory.sh'
expect "每台的硬盘数超出范围" 1 "要在 1～16 之间" with DRIVES_PER_NODE=17 'run remote/check-inventory.sh'
expect "集群里节点写了主机名" 1 "地址要写 IP（node-a 不是）" with "QIMEN_NODES=node-a 22 minio
$H2 22 minio
$H3 22 minio
$H4 22 minio" 'run remote/check-inventory.sh'
expect "入口和 MinIO 同机、端口相同" 1 "既是 MinIO 节点又是入口" with "QIMEN_NODES=$H1 22 minio,proxy" 'run remote/check-inventory.sh'
expect "入口和 MinIO 同机、端口错开" 0 "校验通过" with "QIMEN_NODES=$H1 22 minio,proxy" PROXY_API_PORT=19000 PROXY_CONSOLE_PORT=19001 'run remote/check-inventory.sh'
expect "管理员密码不到 8 位（MinIO 自己的要求）" 1 "管理员密码要 8～64 位" with ROOT_PASSWORD=abc123 'run remote/check-inventory.sh'
expect "密码里有 @（会拼进连接地址）" 1 "管理员密码要 8～64 位" with ROOT_PASSWORD=abc@12345 'run remote/check-inventory.sh'
expect "业务账号和管理员同名" 1 "不能和管理员账号同名" with APP_USER=minioadmin 'run remote/check-inventory.sh'
expect "业务账号太短" 1 "业务账号要 3～64 位" with APP_USER=ab 'run remote/check-inventory.sh'
expect "存储桶名有大写" 1 "存储桶的名字要 3～63 位" with BUCKET=MyBucket 'run remote/check-inventory.sh'
expect "存储桶名合规" 0 "校验通过" with BUCKET=app-files.2026 'run remote/check-inventory.sh'
out=$(with ROOT_PASSWORD=abc@12345 APP_USER=app 'APP_PASSWORD=short' 'run remote/check-inventory.sh' 2>&1)
printf '%s' "$out" | grep -q "有 2 处问题" && ok "问题一次列全" || bad "问题没有一次列全：$out"
printf '%s' "$out" | grep -qF -e "abc@12345" -e "short" && bad "校验的输出里有密码" || ok "校验的输出里没有密码"

echo "== 生成配置 =="
base_env; reset
out=$(run remote/render.sh 2>&1); rc=$?
check "MinIO 节点生成成功" [ $rc = 0 ]
printf '%s' "$out" | grep -qF "$PW" && bad "输出里有密码" || ok "输出里没有密码"
I="$BASE_DIR/.incoming"
want="http://$H1:9000/data1
http://$H2:9000/data1
http://$H3:9000/data1
http://$H4:9000/data1"
[ "$(cat "$I/minio/endpoints.txt")" = "$want" ] && ok "硬盘列表：按清单顺序列出全部节点" || bad "硬盘列表不对：$(cat "$I/minio/endpoints.txt")"
cp "$I/minio/endpoints.txt" "$TMP/ep1"
with $(as $H3 minio) 'run remote/render.sh' >/dev/null 2>&1
cmp -s "$TMP/ep1" "$I/minio/endpoints.txt" && ok "另一台节点算出来的列表一模一样（不一样集群起不来）" || bad "两台节点算出来的硬盘列表不一样"
yml="$I/docker-compose.yml"
grep -qF "command: [\"server\", \"--address\", \":9000\", \"--console-address\", \":9001\", \"http://$H1:9000/data1\", \"http://$H2:9000/data1\", \"http://$H3:9000/data1\", \"http://$H4:9000/data1\"]" "$yml" && ok "启动命令里列出全部硬盘" || bad "启动命令不对：$(grep command "$yml")"
grep -q '^  network_mode: host$' "$yml" && [ "$(grep -c 'network_mode' "$yml")" = 1 ] && grep -q '^    container_name: minio$' "$yml" && ! grep -q 'depends_on\|^networks:' "$yml" && ok "compose 的写法是单机集群那个通用脚本认得的" || bad "compose 的写法 local.sh 认不出"
grep -q '^      - ${DATA_DIR}/data1:/data1$' "$yml" && ! grep -q haproxy "$yml" && ok "挂了数据盘；MinIO 节点上没有入口的服务" || bad "compose 的服务不对"
if command -v ruby >/dev/null 2>&1; then ruby -ryaml -e 'begin; YAML.load_file(ARGV[0], aliases: true); rescue ArgumentError; YAML.load_file(ARGV[0]); end' "$yml" 2>/dev/null && ok "compose 文件是合法的 YAML" || bad "compose 文件不是合法的 YAML"; fi
env="$I/minio/minio.env"
grep -q "^MINIO_ROOT_USER=minioadmin$" "$env" && grep -q "^MINIO_ROOT_PASSWORD=$PW$" "$env" && [ "$(perm "$env")" = 600 ] && ok "管理员账号密码在 minio.env 里，只有属主能读" || bad "minio.env 不对"
grep -rqF "$PW" "$yml" "$I/.env" "$I/minio/endpoints.txt" && bad "密码出现在 minio.env 以外的文件里" || ok "别的文件里没有密码"
grep -q "^MINIO_IMAGE=pgsty/minio:RELEASE" "$I/.env" && ok ".env 里是镜像版本" || bad ".env 不对"
with DRIVES_PER_NODE=2 'run remote/render.sh' >/dev/null 2>&1
[ "$(wc -l <"$I/minio/endpoints.txt" | tr -d ' ')" = 8 ] && grep -q '^      - ${DATA_DIR}/data2:/data2$' "$I/docker-compose.yml" && ok "每台两块盘：列表 8 行、两块都挂进容器" || bad "每台多块盘时不对"
with "$ONE" DRIVES_PER_NODE=2 'run remote/render.sh' >/dev/null 2>&1
[ "$(cat "$I/minio/endpoints.txt")" = "/data1
/data2" ] && grep -qF '":9001", "/data1", "/data2"]' "$I/docker-compose.yml" && ok "单机：硬盘就是本机的目录，不带地址" || bad "单机的硬盘列表不对"
out=$(with $(as $H5 proxy) 'run remote/render.sh' 2>&1); rc=$?
check "入口节点生成成功" [ $rc = 0 ]
ha="$I/haproxy/haproxy.cfg"
[ "$(grep -c "server minio[1-4] 10.0.0.1[1-4]:9000 check inter" "$ha")" = 4 ] && [ "$(grep -c "server minio[1-4] 10.0.0.1[1-4]:9001 check port 9000" "$ha")" = 4 ] && ok "入口后面挂着四台：S3 和管理界面各一组，管理界面借 S3 端口做健康检查" || bad "haproxy.cfg 的后端不对"
grep -q "http-check send meth GET uri /minio/health/live" "$ha" && grep -q "stats auth admin:$SPW" "$ha" && ! grep -qF "$PW" "$ha" && [ "$(perm "$ha")" = 600 ] && ok "健康检查走 MinIO 的健康接口；状态页有密码；文件别人读不了；没有管理员密码" || bad "haproxy.cfg 内容或权限不对"
grep -q "container_name: minio-haproxy" "$I/docker-compose.yml" && ! grep -q '^  minio:' "$I/docker-compose.yml" && [ ! -e "$I/minio" ] && ok "入口节点只有 HAProxy，没有 MinIO 的配置" || bad "入口节点的生成结果不对"
expect "缺参数" 1 "缺少参数 ROOT_PASSWORD" with ROOT_PASSWORD= 'run remote/render.sh'

echo "== 同步到部署目录 =="
base_env; reset
expect "没有生成过配置" 1 "找不到暂存目录" run remote/apply.sh
run remote/render.sh >/dev/null 2>&1
expect "同步" 0 "配置已同步到" run remote/apply.sh
[ -f "$BASE_DIR/docker-compose.yml" ] && [ -f "$BASE_DIR/minio/minio.env" ] && [ ! -e "$BASE_DIR/.incoming" ] && [ "$(perm "$BASE_DIR")" = 700 ] && [ "$(perm "$BASE_DIR/.env")" = 600 ] && ok "文件到位、暂存目录清掉、目录别人进不去" || bad "同步的结果不对"
run remote/render.sh >/dev/null 2>&1
expect "配置没变再同步一次" 0 "配置已同步到" run remote/apply.sh
# 装好之后（数据目录里有 MinIO 的数据）改了节点或盘数：拒绝
mkdir -p "$DATA_DIR/data1/.minio.sys"
with DRIVES_PER_NODE=2 'run remote/render.sh' >/dev/null 2>&1
cp "$BASE_DIR/docker-compose.yml" "$TMP/before.yml"
expect "装好之后改了每台的硬盘数：拒绝" 1 "装好之后不能改节点和每台的硬盘数" with DRIVES_PER_NODE=2 'run remote/apply.sh'
cmp -s "$TMP/before.yml" "$BASE_DIR/docker-compose.yml" && ok "拒绝时部署目录一个字没动" || bad "拒绝了却改了部署目录"
rm -rf "$DATA_DIR/data1/.minio.sys"
expect "还没有数据时可以改（装之前调整）" 0 "配置已同步到" with DRIVES_PER_NODE=2 'run remote/apply.sh'
mkdir -p "$DATA_DIR/data1/.minio.sys"
with DRIVES_PER_NODE=2 MINIO_IMAGE=minio/minio:new 'run remote/render.sh' >/dev/null 2>&1
expect "有数据但列表没变（只改了别的参数）：照常同步" 0 "配置已同步到" with DRIVES_PER_NODE=2 'run remote/apply.sh'
check "新镜像写进了 .env" grep -q "^MINIO_IMAGE=minio/minio:new$" "$BASE_DIR/.env"
expect "部署目录是 /" 1 "部署目录不能是 /" with BASE_DIR=/ 'run remote/apply.sh'

echo "== 探测的三种结果 =="
base_env; reset
expect "容器不存在 = 查不出来" 2 "容器 minio 不存在" run probe/minio-healthy.sh
expect "集群探测：容器不存在 = 查不出来（不是健康）" 2 "容器 minio 不存在" run probe/cluster-ok.sh
: >"$STATE/container"
expect "在响应" 0 "" run probe/minio-healthy.sh
expect "还没开始响应：带出它最后的报错" 1 "健康接口返回 000）；它最后的输出：FATAL Unable to initialize backend" with FAKE_LIVE=000 "FAKE_LOGS=INFO: starting
FATAL Unable to initialize backend: drive not found" 'run probe/minio-healthy.sh'
expect "集群可以读写" 0 "" run probe/cluster-ok.sh
expect "在线的硬盘不够数" 1 "在线的硬盘不够数" with FAKE_CLUSTER=503 'run probe/cluster-ok.sh'
expect "没在响应" 1 "还没有开始响应" with FAKE_CLUSTER=000 'run probe/cluster-ok.sh'
: >"$CALLS"
expect "镜像里没有 curl 也查得出来（从服务器上问）" 0 "" with FAKE_NO_INNER_CURL=1 'run probe/cluster-ok.sh'
check "问的是服务器上的 curl，没有进容器" /bin/bash -c 'grep -q "^hostcurl .*http://127.0.0.1:9000/minio/health/cluster" "$1" && ! grep -q "docker exec" "$1"' _ "$CALLS"
: >"$CALLS"
expect "服务器上问不到：退回进容器问" 0 "" with FAKE_HOST_CURL_DOWN=1 'run probe/cluster-ok.sh'
check "进容器问了" grep -q "docker exec minio curl" "$CALLS"
expect "两边都问不到 = 没在响应（不是健康）" 1 "还没有开始响应" with FAKE_HOST_CURL_DOWN=1 FAKE_NO_INNER_CURL=1 'run probe/cluster-ok.sh'
: >"$CALLS"
expect "单机集群：从服务器上问节点自己的内部地址" 0 "" with QIMEN_LAYOUT=local QIMEN_NODE_HOST=172.30.76.12 'run probe/cluster-ok.sh'
check "问的是 172.30.76.12" grep -q "^hostcurl .*http://172.30.76.12:9000/minio/health/cluster" "$CALLS"
expect "单机集群：容器名带节点的后缀" 2 "容器 minio-3 不存在" with QIMEN_SUFFIX=-3 "STATE=$TMP/empty" 'run probe/cluster-ok.sh'

echo "== 重建 =="
base_env; reset
expect "还没安装" 1 ".env 不存在（还没有安装）" run remote/recreate.sh minio
run remote/render.sh >/dev/null 2>&1; run remote/apply.sh >/dev/null 2>&1; : >"$STATE/container"; : >"$CALLS"
expect "重建并等它响应" 0 "MinIO 已重建并开始响应" run remote/recreate.sh minio
grep -q "maintenance=true" "$CALLS" && grep -q "compose up -d --force-recreate minio" "$CALLS" && ok "先问「停掉这台行不行」，再重建" || bad "重建的顺序不对"
: >"$CALLS"
expect "停掉这台就不够数了：不动它" 1 "在线的硬盘就不够数了" with FAKE_MAINT=412 'run remote/recreate.sh minio'
grep -q "force-recreate" "$CALLS" && bad "说了不动却还是重建了" || ok "没有重建"
expect "问不出来：也不动" 1 "问不出「停掉这台行不行」" with FAKE_MAINT=500 'run remote/recreate.sh minio'
: >"$CALLS"
expect "这台自己本来就没在响应：不用问，直接重建" 1 "还没有开始响应" with FAKE_LIVE=000 FAKE_MAINT=412 'run remote/recreate.sh minio'
grep -q "force-recreate minio" "$CALLS" && ok "重建了（它已经不在线，重建不会更糟）；起不来如实报" || bad "没在响应的节点没有重建"
: >"$CALLS"
expect "只有一台：不问，直接重建" 0 "已重建" with "$ONE" FAKE_MAINT=412 'run remote/recreate.sh minio'
grep -q "maintenance" "$CALLS" && bad "只有一台时不该去问" || ok "单机没有去问"
expect "升级：换镜像再重建" 0 "镜像换成 minio/minio:RELEASE.2099" with IMAGE=minio/minio:RELEASE.2099 'run remote/recreate.sh minio'
grep -q "^MINIO_IMAGE=minio/minio:RELEASE.2099$" "$BASE_DIR/.env" && grep -q "RELEASE.2099" "$STATE/image-at-up" && grep -q "^HAPROXY_IMAGE=" "$BASE_DIR/.env" && [ "$(perm "$BASE_DIR/.env")" = 600 ] && ok ".env 里的镜像在重建之前换好了，别的行没动，权限没变" || bad "换镜像不对"
expect "镜像名里有空格" 1 "镜像名不对" with "IMAGE=a b" 'run remote/recreate.sh minio'
expect "compose 失败" 1 "重建 MinIO 失败" with FAKE_UP_FAIL=1 'run remote/recreate.sh minio'
expect "重建入口" 0 "入口已重建" with $(as $H5 proxy) 'run remote/recreate.sh haproxy'
expect "不认识的服务" 1 "用法" run remote/recreate.sh nginx

echo "== 建存储桶和业务账号 =="
base_env; reset; : >"$STATE/container"
expect "不是第一台 MinIO 节点：什么都不做" 0 "" with $(as $H2 minio) 'run remote/post-up.sh'
[ ! -s "$CALLS" ] && ok "别的节点没有碰 docker" || bad "不是第一台也去执行了"
expect "没填存储桶和业务账号：只确认能登录" 0 "没有填业务账号" run remote/post-up.sh
out=$(with BUCKET=app-files APP_USER=app 'run remote/post-up.sh' 2>&1); rc=$?
check "建存储桶和业务账号" [ $rc = 0 ]
[ -d "$STATE/b-app-files" ] && [ "$(cat "$STATE/user")" = "app $APW" ] && [ -f "$STATE/policy" ] && ok "存储桶建了；账号的密码是部署里保存的那个；给了读写权限" || bad "存储桶或账号不对"
printf '%s' "$out" | grep -qF -e "$PW" -e "$APW" && bad "输出里有密码" || ok "输出里没有密码"
grep -qF -e "$PW" -e "$APW" "$CALLS" && bad "密码出现在 docker 的命令行上" || ok "管理员密码和业务账号密码都不在任何命令行上"
check "管理员的连接地址经环境变量传进容器" grep -q "ENV MC_HOST_local=已传入" "$CALLS"
expect "再执行一次（都已经有了）" 0 "业务账号 app 已就绪" with BUCKET=app-files APP_USER=app 'run remote/post-up.sh'
expect "改了密码再执行：同步过去" 0 "已就绪" with BUCKET=app-files APP_USER=app APP_PASSWORD=New-Pass.999 'run remote/post-up.sh'
[ "$(cat "$STATE/user")" = "app New-Pass.999" ] && ok "账号的密码换成了新的" || bad "密码没有同步"
rm -f "$STATE/policy"
expect "权限没给上：如实报，不说就绪" 1 "读写权限没有给上" with APP_USER=app FAKE_NO_ATTACH=1 'run remote/post-up.sh'
expect "数据是以前留下的、管理员密码对不上" 1 "当时的管理员账号密码和现在的不一样" with "FAKE_GOOD_URL=http://minioadmin:other@127.0.0.1:9000" 'run remote/post-up.sh'
rm -f "$STATE/container"
expect "容器不存在" 1 "容器 minio 不存在" run remote/post-up.sh

echo "== 冒烟测试 =="
base_env; reset; : >"$STATE/container"
expect "写入、读回一致，测试桶删掉" 0 "测试用的存储桶已删除" run remote/smoke.sh
[ -z "$(ls "$STATE" | grep '^b-')" ] && ok "没有留下测试用的存储桶" || bad "测试用的存储桶没删"
expect "保留测试桶" 0 "留着没删" with SMOKE_KEEP=true 'run remote/smoke.sh'
[ -n "$(ls "$STATE" | grep '^b-qimen-smoke')" ] && ok "桶确实留着" || bad "说留着却删了"
reset; : >"$STATE/container"
expect "读回来的内容不对：失败，并清理" 1 "读回来的内容和写进去的不一样" with FAKE_CORRUPT=1 'run remote/smoke.sh'
[ -z "$(ls "$STATE" | grep '^b-')" ] && ok "失败时也把测试桶清掉了" || bad "失败时留下了测试桶"
expect "写不进去" 1 "写对象失败" with FAKE_PIPE_FAIL=1 'run remote/smoke.sh'
expect "桶没删掉：通过但说清楚" 0 "没删掉，请手工删" with FAKE_RB_FAIL=1 'run remote/smoke.sh'
expect "不是第一台：不做" 0 "" with $(as $H3 minio) 'run remote/smoke.sh'

echo "== 状态 =="
base_env; reset
expect "还没安装" 0 "容器 minio 不存在" run remote/status.sh
: >"$STATE/container"
out=$(run remote/status.sh 2>&1)
printf '%s' "$out" | grep -q "集群可以正常读写" && printf '%s' "$out" | grep -q "Drives: 4/4 OK" && ok "第一台：这台的情况 + 整个集群的情况" || bad "状态不对：$out"
printf '%s' "$out" | grep -qF "$PW" && bad "状态的输出里有密码" || ok "状态的输出里没有密码"
out=$(with $(as $H2 minio) 'run remote/status.sh' 2>&1)
printf '%s' "$out" | grep -q "== 集群 ==" && bad "不是第一台也打印了集群情况（会重复好几遍）" || ok "别的节点只报自己的"
expect "这台没在响应：带出最后的输出" 0 "没有在响应（健康接口返回 000）；它最后的输出：FATAL disk full" with FAKE_LIVE=000 "FAKE_LOGS=FATAL disk full" 'run remote/status.sh'
expect "在线的硬盘不够数" 0 "集群现在写不了" with FAKE_CLUSTER=503 'run remote/status.sh'
expect "入口节点：只看容器" 0 "（proxy）" with $(as $H5 proxy) 'run remote/status.sh'

echo "== 内存上限 =="
base_env; reset
run remote/render.sh >/dev/null 2>&1
I="$BASE_DIR/.incoming"
cp "$I/docker-compose.yml" "$TMP/nolimit.yml"; cp "$I/minio/minio.env" "$TMP/nolimit.env"
! grep -q 'mem_limit' "$TMP/nolimit.yml" && ! grep -q 'GOMEMLIMIT' "$TMP/nolimit.env" && ok "没设上限：容器没有 mem_limit、minio.env 里没有 GOMEMLIMIT" || bad "没设上限却写了内存限制"
with MEM_LIMIT_MB=0 'run remote/render.sh' >/dev/null 2>&1
cmp -s "$TMP/nolimit.yml" "$I/docker-compose.yml" && cmp -s "$TMP/nolimit.env" "$I/minio/minio.env" && ok "上限填 0 = 不限制：生成的文件和没有这个参数时一字不差" || bad "上限填 0 时生成结果变了"
expect "设了上限：说清两个数" 0 "内存上限 1024 MB：容器超过它会被系统杀掉重启；MinIO 到 870 MB 就开始抓紧回收内存" with MEM_LIMIT_MB=1024 'run remote/render.sh'
yml="$I/docker-compose.yml"
[ "$(awk '/^  minio:/{on=1} on && /mem_limit/{print; exit}' "$yml")" = "    mem_limit: 1024m" ] && [ "$(grep -c mem_limit "$yml")" = 1 ] && ok "MinIO 容器的硬上限 = 参数里填的" || bad "compose 里的 mem_limit 不对：$(grep mem_limit "$yml")"
grep -qx "GOMEMLIMIT=870MiB" "$I/minio/minio.env" && [ "$(perm "$I/minio/minio.env")" = 600 ] && ok "GOMEMLIMIT = 上限的 85%（比容器的上限小，MinIO 自己先收着）；minio.env 权限没变" || bad "GOMEMLIMIT 不对：$(grep GOMEM "$I/minio/minio.env")"
diff <(grep -v 'mem_limit' "$yml") "$TMP/nolimit.yml" >/dev/null && diff <(grep -v GOMEMLIMIT "$I/minio/minio.env") "$TMP/nolimit.env" >/dev/null && ok "除了这两行，别的和不限制时一样" || bad "设上限时动了别的内容"
if command -v ruby >/dev/null 2>&1; then ruby -ryaml -e 'begin; y = YAML.load_file(ARGV[0], aliases: true); rescue ArgumentError; y = YAML.load_file(ARGV[0]); end; exit(y["services"]["minio"]["mem_limit"] == "1024m" ? 0 : 1)' "$yml" 2>/dev/null && ok "带上限的 compose 是合法的 YAML，mem_limit 在 minio 服务下面" || bad "带上限的 compose 不对"; fi
with MEM_LIMIT_MB=1024 QIMEN_LAYOUT=local QIMEN_SUFFIX=-1 QIMEN_NODE_HOST=172.30.76.11 LOCAL_SUBNET=172.30.76 "QIMEN_NODES=172.30.76.11 22 minio
172.30.76.12 22 minio
172.30.76.13 22 minio
172.30.76.14 22 minio
172.30.76.15 22 proxy" 'run remote/render.sh >/dev/null 2>&1 && run remote/local.sh compose proxy:9000 >/dev/null 2>&1'
grep -q '^    mem_limit: 1024m$' "$I/docker-compose.yml" && grep -q 'network_mode: "service:net"' "$I/docker-compose.yml" && ok "单机集群：改成内部网络之后上限还在（每个节点各自 1024MB）" || bad "单机集群时上限丢了或 local.sh 认不出带上限的 compose"
with $(as $H5 proxy) MEM_LIMIT_MB=2048 'run remote/render.sh' >/dev/null 2>&1
[ "$(grep mem_limit "$I/docker-compose.yml")" = "    mem_limit: 512m" ] && ok "入口（HAProxy）固定 512MB，不跟着参数变" || bad "入口的上限不对：$(grep mem_limit "$I/docker-compose.yml")"
with $(as $H5 proxy) 'run remote/render.sh' >/dev/null 2>&1
! grep -q mem_limit "$I/docker-compose.yml" && ok "没设上限时入口也不写" || bad "没设上限却给入口写了 mem_limit"
expect "上限太小：拒绝" 1 "至少要 512" with MEM_LIMIT_MB=300 'run remote/render.sh'
expect "上限不是数字" 1 "要填数字" with MEM_LIMIT_MB=1g 'run remote/render.sh'
reset; : >"$STATE/container"
expect "状态里带出各容器的内存用量" 0 "内存 minio：210MiB / 1GiB" run remote/status.sh
out=$(with FAKE_STATS_FAIL=1 'run remote/status.sh' 2>&1); rc=$?
[ $rc = 0 ] && printf '%s' "$out" | grep -q "集群可以正常读写" && ok "内存用量查不出来不影响状态命令" || bad "docker stats 失败把状态命令带坏了"

echo "== 修改账号密码：业务账号 =="
NPW=New-App.2026
installed() {
  base_env; reset
  run remote/render.sh >/dev/null 2>&1; run remote/apply.sh >/dev/null 2>&1
  ( cd "$BASE_DIR" && docker compose up -d minio ) >/dev/null 2>&1
  with APP_USER=app 'run remote/post-up.sh' >/dev/null 2>&1
  : >"$CALLS"; rm -f "$STATE/add-count"
}
chg() { with ACCOUNT=app APP_USER=app NEW_PASSWORD=$NPW "$@"; }
installed
[ "$(cat "$STATE/user")" = "app $APW" ] && ok "（准备）装好了，业务账号 app 用的是部署里保存的密码" || bad "准备环境不对"
out=$(chg 'run remote/passwd.sh change' 2>&1); rc=$?
[ $rc = 0 ] && printf '%s' "$out" | grep -q "业务账号 app 的密码已经改成新的，并用新密码连接验证过" && ok "改成功" || bad "改密码失败：$out"
[ "$(cat "$STATE/user")" = "app $NPW" ] && ok "服务里的密码确实是新的" || bad "服务里的密码不对：$(cat "$STATE/user")"
grep -q "mc ls qimencheck" "$CALLS" && grep -q "ENV MC_HOST_qimencheck=已传入" "$CALLS" && ok "用新密码真的连了一次（连接地址经环境变量传进容器）" || bad "没有用新密码验证"
grep -qF -e "$NPW" -e "$APW" -e "$PW" "$CALLS" && bad "密码出现在命令行上" || ok "新旧密码、管理员密码都不在任何命令行上"
printf '%s' "$out" | grep -qF -e "$NPW" -e "$APW" -e "$PW" && bad "输出里有密码" || ok "输出里没有密码"
! grep -q "compose" "$CALLS" && ok "业务账号改密码不重启、不重建容器" || bad "改业务账号密码却动了容器"
: >"$CALLS"
expect "别的节点：什么都不做" 0 "" chg $(as $H2 minio) 'run remote/passwd.sh change'
expect "业务账号时「换管理员密码」那一步跳过" 0 "" chg 'run remote/passwd.sh root'
expect "业务账号时最后的验证那一步跳过" 0 "" chg 'run remote/passwd.sh verify'
[ ! -s "$CALLS" ] && ok "这三种情况都没有碰 docker" || bad "该跳过的步骤去执行了：$(cat "$CALLS")"
expect "入口节点：不做" 0 "" chg $(as $H5 proxy) 'run remote/passwd.sh change'

installed
out=$(chg APP_USER=app2 'run remote/passwd.sh change' 2>&1); rc=$?
[ $rc = 0 ] && printf '%s' "$out" | grep -q "业务账号 app2 原来不存在，已经新建" && printf '%s' "$out" | grep -q "原来那个名字的账号还在" && ok "改了账号名：按新名字新建，并说明旧账号没删" || bad "账号不存在时不对：$out"
[ "$(cat "$STATE/user")" = "app2 $NPW" ] && [ -f "$STATE/policy" ] && ok "新账号的密码是新密码，给了读写权限" || bad "新建的账号不对"

installed
expect "新密码连不上：改回去并如实报" 1 "用新密码连不上" chg FAKE_APP_LOGIN_FAIL=1 'run remote/passwd.sh change'
[ "$(cat "$STATE/user")" = "app $APW" ] && ok "服务里的密码改回了原来的（和 Qimen 里保存的一致）" || bad "验证失败后没有改回去：$(cat "$STATE/user")"
installed
expect "改回去的话说清楚" 1 "已经改回原来的密码" chg FAKE_APP_LOGIN_FAIL=1 'run remote/passwd.sh change'
installed
expect "改得过去、改不回来：明说现在服务里是哪个" 1 "没能改回去：现在服务里 app 的密码是这次的新密码" chg FAKE_APP_LOGIN_FAIL=1 FAKE_ADD_FAIL_ON=2 'run remote/passwd.sh change'
installed
expect "新建的账号验证不过：删掉它" 1 "这次新建的账号 app2 已经删掉" chg APP_USER=app2 FAKE_APP_LOGIN_FAIL=1 'run remote/passwd.sh change'
[ ! -f "$STATE/user" ] && ok "没验证过的新账号没有留在服务里" || bad "验证失败的新账号还留着"
installed
expect "权限没给上：改回去" 1 "读写权限没有给上。已经改回原来的密码" chg FAKE_NO_ATTACH=1 'rm -f "$STATE/policy"; run remote/passwd.sh change'
installed
expect "设置密码这一步就失败：没改成" 1 "没有改成，原来的密码照旧" chg FAKE_ADD_FAIL_ON=1 'run remote/passwd.sh change'
[ "$(cat "$STATE/user")" = "app $APW" ] && ok "服务里还是原来的密码" || bad "失败了却改了密码"
expect "管理员密码对不上（改业务账号要靠它）" 1 "用部署里的管理员账号登录不了 MinIO（改业务账号的密码要靠它）。没有改任何东西" chg ROOT_PASSWORD=Wrong-Root.1 'run remote/passwd.sh change'
[ "$(cat "$STATE/user")" = "app $APW" ] && ok "没有动业务账号" || bad "管理员登录不了却改了业务账号"
expect "没填业务账号" 1 "还没有填业务账号" chg APP_USER= 'run remote/passwd.sh change'
expect "新密码里有 @" 1 "只能含字母、数字和 _ . ~ -" chg NEW_PASSWORD=abc@12345 'run remote/passwd.sh change'
expect "新密码不到 8 位" 1 "8～64 位" chg NEW_PASSWORD=abc123 'run remote/passwd.sh change'
expect "没有新密码" 1 "没有收到新密码" chg NEW_PASSWORD= 'run remote/passwd.sh change'
expect "不认识的账号" 1 "不认识的账号：stats" chg ACCOUNT=stats 'run remote/passwd.sh change'
rm -f "$STATE/container"
expect "容器不存在" 1 "容器 minio 不存在（还没有安装，或者已经停止）。没有改任何东西" chg 'run remote/passwd.sh change'

echo "== 修改账号密码：管理员 =="
NRP=New-Root.2026
adm() { with ACCOUNT=admin NEW_PASSWORD=$NRP "$@"; }
installed
cp "$BASE_DIR/minio/minio.env" "$TMP/env.before"
expect "改之前检查：第一台核对现在的密码" 0 "现在的管理员密码核对无误" adm 'run remote/passwd.sh change'
expect "别的节点：只看自己在不在响应" 0 "检查通过" adm $(as $H2 minio) 'run remote/passwd.sh change'
cmp -s "$TMP/env.before" "$BASE_DIR/minio/minio.env" && ! grep -q compose "$CALLS" && ok "检查这一步什么都没改" || bad "检查这一步改了东西"
expect "这台没在响应：不改" 1 "没有在响应（健康接口返回 000）" adm FAKE_LIVE=000 'run remote/passwd.sh change'
expect "集群不能正常读写：不改" 1 "集群现在不能正常读写" adm FAKE_CLUSTER=503 'run remote/passwd.sh change'
expect "Qimen 里保存的管理员密码和服务里的不一样：不改" 1 "用 Qimen 里保存的管理员密码登录不了 MinIO（和服务里的不一样）。没有改任何东西" adm ROOT_PASSWORD=Wrong-Root.1 'run remote/passwd.sh change'
: >"$CALLS"
out=$(adm 'run remote/passwd.sh root' 2>&1); rc=$?
[ $rc = 0 ] && printf '%s' "$out" | grep -q "已经换成新的管理员密码并重建" && ok "换密码并重建" || bad "换管理员密码失败：$out"
env="$BASE_DIR/minio/minio.env"
grep -qx "MINIO_ROOT_PASSWORD=$NRP" "$env" && ! grep -qF "$PW" "$env" && [ "$(perm "$env")" = 600 ] && ok "minio.env 里换成了新密码，旧的不在了，权限 600" || bad "minio.env 不对"
diff <(grep -v '^MINIO_ROOT_PASSWORD=' "$env") <(grep -v '^MINIO_ROOT_PASSWORD=' "$TMP/env.before") >/dev/null && ok "别的行一个字没动" || bad "minio.env 的别的行变了"
grep -q "compose up -d --force-recreate minio" "$CALLS" && grep -qx "MINIO_ROOT_PASSWORD=$NRP" "$STATE/env-at-up" && ok "容器按新的 minio.env 重建了" || bad "没有重建容器"
[ ! -e "$env.qimen-prev" ] && [ ! -e "$env.qimen-new" ] && ok "没有留下带旧密码的备份文件" || bad "留下了临时 / 备份文件"
grep -qF -e "$NRP" -e "$PW" "$CALLS" && bad "密码出现在命令行上" || ok "新旧管理员密码都不在任何命令行上"
printf '%s' "$out" | grep -qF -e "$NRP" -e "$PW" && bad "输出里有密码" || ok "输出里没有密码"
expect "用新密码登录验证" 0 "管理员 minioadmin 的密码已经改成新的，并用新密码登录验证过" adm 'run remote/passwd.sh verify'
expect "旧密码确实登录不了了" 1 "当时的管理员账号密码和现在的不一样" run remote/post-up.sh
expect "新密码不是服务里的那个：验证如实报失败" 1 "用新密码登录验证不了" adm NEW_PASSWORD=Other-Root.9 'run remote/passwd.sh verify'
: >"$CALLS"
expect "别的节点不重复验证" 0 "" adm $(as $H2 minio) 'run remote/passwd.sh verify'
[ ! -s "$CALLS" ] && ok "别的节点没有碰 docker" || bad "别的节点也去验证了"
installed
expect "重建容器失败：说清运行着的还是旧密码、Qimen 里没变" 1 "这台现在运行着的还是旧密码。Qimen 里保存的密码没有变" adm FAKE_UP_FAIL=1 'run remote/passwd.sh root'
expect "（接上）旧密码还能登录" 0 "管理员账号可以登录" run remote/post-up.sh
installed
expect "重建后一直不响应：如实报" 1 "还没有开始响应" adm FAKE_LIVE=000 'run remote/passwd.sh root'
installed; rm -f "$BASE_DIR/minio/minio.env"
expect "minio.env 不在" 1 "找不到" adm 'run remote/passwd.sh root'
expect "不认识的步骤" 1 "用法" adm 'run remote/passwd.sh nothing'

echo "== 修改账号密码：清单 =="
T="$PACK/pack.toml"
cmd=$(awk '/^\[\[command\]\]/{on=0} /^id = "passwd"$/{on=1} on' "$T" | awk '/^\[\[command\]\]/{exit} {print}')
printf '%s\n' "$cmd" | grep -q '^steps = \["passwd", "passwd-root", "wait-cluster", "passwd-verify"\]$' && ok "步骤：改 / 检查 → 管理员换密码重建 → 等集群可以读写 → 验证" || bad "passwd 命令的步骤不对"
printf '%s\n' "$cmd" | grep -q '^after = "passwd-root"$' && printf '%s\n' "$cmd" | grep -q '^danger = true$' && ok "服务里真的换完之后才保存新密码；是危险命令（要确认）" || bad "passwd 命令的 saves / danger 不对"
opts=$(printf '%s\n' "$cmd" | sed -n 's/^options = //p' | tr -d '[]" ' | tr ',' ' ')
miss=""; for o in $opts; do printf '%s\n' "$cmd" | grep -q "^$o = \"[A-Z_]*PASSWORD\"$" || miss="$miss $o"; done
[ -n "$opts" ] && [ -z "$miss" ] && ok "每个可选的账号都对到了一个密码参数（${opts}）" || bad "有账号没有对应的密码参数：$miss"
for st in passwd passwd-root passwd-verify; do
  blk=$(awk -v id="$st" '/^\[\[step\]\]/{on=0} $0 == "id = \"" id "\""{on=1} on' "$T" | awk '/^\[\[/{exit} {print}')
  printf '%s\n' "$blk" | grep -q '^on = \["minio"\]$' && ! printf '%s\n' "$blk" | grep -q '^single' || bad "步骤 ${st} 要在每台 MinIO 节点上执行（不能写 single）"
done
ok "三个步骤都在每台 MinIO 节点上执行（管理员密码每台各存一份）"
C6="$TMP/common"; mkdir -p "$C6"
for sc in post-up status recreate smoke passwd; do sed -n '/^# ---- 节点清单/,/^mc_() /p' "$PACK/remote/$sc.sh" >"$C6/$sc"; done
cmp -s "$C6/passwd" "$C6/post-up" && cmp -s "$C6/passwd" "$C6/recreate" && cmp -s "$C6/passwd" "$C6/status" && cmp -s "$C6/passwd" "$C6/smoke" && [ -s "$C6/passwd" ] && ok "passwd.sh 里的公共片段和别的脚本一字不差" || bad "passwd.sh 的公共片段和别的脚本不一样了"

echo "== 初始化节点：目录和端口按角色算 =="
P="$PACK/remote/node-prepare.sh"
grep -q 'DIRS="$DIRS ${DATA_DIR:?}/data$_i:0"' "$P" && grep -q 'PORTS="$PORTS ${API_PORT:-9002} ${CONSOLE_PORT:-9001}"' "$P" && ok "MinIO 节点：每块盘一个目录；放行 S3 和管理界面端口" || bad "node-prepare.sh 开头那一段不对"
# 默认端口要避开 ClickHouse 的官方 TCP 端口 9000
awk '/^key = "API_PORT"/{on=1} on && /^default = /{print; exit}' "$PACK/pack.toml" | grep -q '^default = "9002"$' && awk '/^key = "PROXY_API_PORT"/{on=1} on && /^default = /{print; exit}' "$PACK/pack.toml" | grep -q '^default = "9002"$' && ok "S3 端口和入口的 S3 端口默认 9002（9000 和 ClickHouse 的官方 TCP 端口撞）" || bad "MinIO 的默认端口没有改开 9000"
R="$ROOT/src-tauri/packs/rabbitmq/remote/node-prepare.sh"
if [ -f "$R" ]; then
  diff <(awk '/^while \[ \$# -gt 0 \]; do/{on=1} on' "$P") <(awk '/^while \[ \$# -gt 0 \]; do/{on=1} on' "$R") >/dev/null && ok "开头那一段之后，和 RabbitMQ 包里的 node-prepare.sh 一字不差" || bad "node-prepare.sh 的主体和 RabbitMQ 包里的不一样了（要改两边一起改）"
fi

echo "== 默认镜像 =="
# Docker Hub 上的 minio/minio 已经撤掉了（2026-12-09 用户真机：error from registry: denied）
img=$(awk '/^key = "MINIO_IMAGE"/{on=1} on && /^default = /{print; exit}' "$PACK/pack.toml")
case "$img" in *'"minio/minio:'*) bad "默认镜像还是已经撤掉的 minio/minio：$img" ;; *'"pgsty/minio:RELEASE.'*) ok "默认镜像是 pgsty/minio（官方的 minio/minio 已经从 Docker Hub 撤掉）" ;; *) bad "默认镜像不对：$img" ;; esac
grep -q "bash -c 'exec 3<>/dev/tcp/127.0.0.1/" "$PACK/remote/render.sh" && ok "compose 的健康检查：镜像里没有 curl 时退回看端口" || bad "compose 的健康检查还是只靠镜像里的 curl"

echo "== 清单 =="
T="$PACK/pack.toml"
inst=$(awk '/^\[\[command\]\]/{on=0} /^id = "install"/{on=1} on && /^steps = /{print; exit}' "$T")
case "$inst" in *'"render", "localize", "apply", "image-upload", "pull", "up-minio", "wait-cluster", "post-up", "up-proxy"'*) ok "安装：先生成配置，各台一起启动，等集群可以读写，再建账号、起入口" ;; *) bad "安装的步骤顺序不对：$inst" ;; esac
roll=$(awk '/^\[\[step\]\]/{on=0} /^id = "roll-minio"/{on=1} on' "$T")
printf '%s' "$roll" | grep -q 'mode = "rolling"' && printf '%s' "$roll" | grep -q 'precheck = "cluster-ok"' && printf '%s' "$roll" | grep -q 'gate = "cluster-ok"' && ok "滚动重启：开始前和每台之后都要集群可以读写" || bad "滚动重启的检查不对"
grep -q '^verified = \[\]$' "$T" && ok "没有标成已验证" || bad "verified 不是空的"
[ "$(grep -c 'address = "${LOCAL_SUBNET}.1[1-5]"' "$T")" = 5 ] && ok "单机集群：4 个 MinIO 节点 + 1 个入口" || bad "单机集群的预设不对"

echo
if [ "$failn" -gt 0 ]; then echo "有 ${failn} 项没通过（通过 ${pass} 项）"; exit 1; fi
echo "全部通过：${pass} 项"
