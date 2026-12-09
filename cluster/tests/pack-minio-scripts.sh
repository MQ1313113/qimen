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
  ps) [ -f "$STATE/container" ] && echo "  minio：Up 3 minutes (healthy)"; exit 0 ;;
  compose)
    [ -z "${FAKE_UP_FAIL:-}" ] || { echo "compose 失败" >&2; exit 1; }
    case "$*" in *"up -d"*) : >"$STATE/container"; grep '^MINIO_IMAGE=' .env >"$STATE/image-at-up" 2>/dev/null ;; esac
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
    [ "${MC_HOST_local:-}" = "${FAKE_GOOD_URL:-$MC_HOST_local}" ] || { echo "mc: <ERROR> Unable to get service info. The Access Key Id you provided does not exist in our records." >&2; exit 1; }
    case "$1 ${2:-}" in
      "admin info") echo "●  127.0.0.1:9000"; echo "   Uptime: 3 minutes"; echo "   Drives: 4/4 OK"; exit 0 ;;
      "admin user")
        case "$3" in
          add) pw=$(cat); [ -n "$pw" ] || { echo "mc: <ERROR> empty secret" >&2; exit 1; }; echo "$5 $pw" >"$STATE/user"; echo "Added user \`$5\` successfully."; exit 0 ;;
          info) [ -f "$STATE/user" ] || { echo "mc: <ERROR> user not found" >&2; exit 1; }; echo "AccessKey: $5"; echo "Status: enabled"; [ -f "$STATE/policy" ] && echo "PolicyName: readwrite"; exit 0 ;;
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
  export MINIO_IMAGE=minio/minio:RELEASE.2025-09-07T16-13-09Z HAPROXY_IMAGE=haproxy:2.8-alpine
  export ROOT_USER=minioadmin ROOT_PASSWORD=$PW BUCKET="" APP_USER="" APP_PASSWORD=$APW STATS_PASSWORD=$SPW
  export API_PORT=9000 CONSOLE_PORT=9001 PROXY_API_PORT=9000 PROXY_CONSOLE_PORT=9001 PROXY_STATS_PORT=8407
  export QIMEN_NODES="$FOUR" QIMEN_NODE_HOST=$H1 QIMEN_NODE_ROLES=minio QIMEN_LAYOUT=cluster QIMEN_ALLOW_NONROOT=1 QIMEN_PACK_ID=minio
  export QIMEN_WAIT_SECS=2 QIMEN_WAIT_STEP=1
  unset QIMEN_SUFFIX IMAGE SMOKE_KEEP FAKE_LIVE FAKE_CLUSTER FAKE_MAINT FAKE_LOGS FAKE_UP_FAIL FAKE_GOOD_URL FAKE_NO_ATTACH FAKE_PIPE_FAIL FAKE_CORRUPT FAKE_RB_FAIL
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
grep -q "^MINIO_IMAGE=minio/minio:RELEASE" "$I/.env" && ok ".env 里是镜像版本" || bad ".env 不对"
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

echo "== 初始化节点：目录和端口按角色算 =="
P="$PACK/remote/node-prepare.sh"
grep -q 'DIRS="$DIRS ${DATA_DIR:?}/data$_i:0"' "$P" && grep -q 'PORTS="$PORTS ${API_PORT:-9002} ${CONSOLE_PORT:-9001}"' "$P" && ok "MinIO 节点：每块盘一个目录；放行 S3 和管理界面端口" || bad "node-prepare.sh 开头那一段不对"
# 默认端口要避开 ClickHouse 的官方 TCP 端口 9000
awk '/^key = "API_PORT"/{on=1} on && /^default = /{print; exit}' "$PACK/pack.toml" | grep -q '^default = "9002"$' && awk '/^key = "PROXY_API_PORT"/{on=1} on && /^default = /{print; exit}' "$PACK/pack.toml" | grep -q '^default = "9002"$' && ok "S3 端口和入口的 S3 端口默认 9002（9000 和 ClickHouse 的官方 TCP 端口撞）" || bad "MinIO 的默认端口没有改开 9000"
R="$ROOT/src-tauri/packs/rabbitmq/remote/node-prepare.sh"
if [ -f "$R" ]; then
  diff <(awk '/^while \[ \$# -gt 0 \]; do/{on=1} on' "$P") <(awk '/^while \[ \$# -gt 0 \]; do/{on=1} on' "$R") >/dev/null && ok "开头那一段之后，和 RabbitMQ 包里的 node-prepare.sh 一字不差" || bad "node-prepare.sh 的主体和 RabbitMQ 包里的不一样了（要改两边一起改）"
fi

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
