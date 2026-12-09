#!/usr/bin/env bash
# 离线测试 MySQL 部署包的单节点（Docker 里的一个实例）：src-tauri/packs/mysql/remote/docker.sh 和清单里跟它有关的部分。
# docker / ss / firewall-cmd / chown / sleep 都是假的；假 docker 带状态（容器在不在、健康不健康、本机有哪些镜像），
# 而且「查不到容器」那一面和真的一样：标准输出一个空行、标准错误的报错、退出码 1。
# 不连任何主机，不往仓库里写东西。证明不了真实的 Docker 和 MySQL 官方镜像的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-mysql-docker.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/mysql"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-mysql-docker.XXXXXX")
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

BIN="$TMP/bin"; NOD="$TMP/nodocker"; mkdir -p "$BIN" "$NOD"
export STATE="$TMP/state" CALLS="$TMP/calls.log"
mkdir -p "$STATE"; : >"$CALLS"; : >"$STATE/images"

cat >"$BIN/docker" <<'EOS'
#!/bin/bash
echo "docker $*" >>"$CALLS"
missing() { echo; echo "Error response from daemon: No such container: $1" >&2; exit 1; }
case "$1" in
  info) [ -z "${FAKE_DOCKER_DOWN:-}" ]; exit ;;
  compose)
    case "$2" in
      version) [ -z "${FAKE_NO_COMPOSE:-}" ]; exit ;;
      up)
        [ -z "${FAKE_UP_FAIL:-}" ] || { echo "compose up 失败" >&2; exit 1; }
        [ -f docker-compose.yml ] || { echo "no configuration file provided" >&2; exit 1; }
        echo "${FAKE_HEALTH_AFTER_UP:-healthy}" >"$STATE/container"
        echo "${FAKE_RESTARTS:-0}" >"$STATE/restarts"
        mkdir -p data; : >data/ibdata1
        exit 0 ;;
      down) [ -z "${FAKE_DOWN_KEEPS:-}" ] && rm -f "$STATE/container"; exit 0 ;;
    esac
    exit 0 ;;
  inspect)
    name="${@: -1}"
    [ -f "$STATE/container" ] || missing "$name"
    case "$*" in
      *RestartCount*) cat "$STATE/restarts" 2>/dev/null || echo 0 ;;
      *Health*) cat "$STATE/container" ;;
    esac
    exit 0 ;;
  image) grep -qxF -- "${@: -1}" "$STATE/images"; exit ;;
  pull) [ -z "${FAKE_PULL_FAIL:-}" ] || { echo "pull 失败" >&2; exit 1; }; echo "${@: -1}" >>"$STATE/images"; exit 0 ;;
  load) cat "${@: -1}" >>"$STATE/images"; exit 0 ;;
  logs) printf '%s\n' "${FAKE_LOGS:-}"; exit 0 ;;
  ps) echo "  mysql-3306：Up 2 minutes (healthy)（镜像 mysql:8.4）"; exit 0 ;;
  stop) echo exited >"$STATE/container"; exit 0 ;;
  rm) rm -f "$STATE/container"; exit 0 ;;
  exec)
    [ -f "$STATE/container" ] || missing mysql
    echo "PWENV=${MYSQL_PWD:+已传入}" >>"$CALLS"
    cat >"$STATE/sql"
    if [ -f "$STATE/realpw" ] && [ "${MYSQL_PWD:-}" != "$(cat "$STATE/realpw")" ]; then
      echo "ERROR 1045 (28000): Access denied for user 'root'@'localhost' (using password: YES)" >&2; exit 1
    fi
    if grep -q 'CREATE' "$STATE/sql"; then cp "$STATE/sql" "$STATE/sql-accounts"; fi
    if grep -q 'VERSION()' "$STATE/sql"; then echo "8.4.6"; fi
    exit 0 ;;
esac
exit 0
EOS
cat >"$BIN/ss" <<'EOS'
#!/bin/bash
echo "State  Recv-Q Send-Q Local Address:Port Peer Address:Port Process"
[ -z "${FAKE_SS:-}" ] || printf '%s\n' "$FAKE_SS"
EOS
cat >"$BIN/firewall-cmd" <<'EOS'
#!/bin/bash
echo "firewall-cmd $*" >>"$CALLS"
case "$*" in *--state*) [ -n "${FAKE_FW:-}" ]; exit ;; esac
exit 0
EOS
printf '#!/bin/bash\necho "chown $*" >>"$CALLS"\n' >"$BIN/chown"
printf '#!/bin/bash\nexit 0\n' >"$BIN/sleep"
cp "$BIN/ss" "$BIN/chown" "$BIN/sleep" "$NOD/"
chmod +x "$BIN"/* "$NOD"/*
export PATH="$BIN:/usr/bin:/bin:/usr/sbin:/sbin"

PW=Root_pw_12345; APW=App_pw_67890
base_env() {
  export MYSQL_IMAGE=mysql:8.4 MYSQL_PORT=3306 DATA_ROOT="$TMP/node/data/mysql" ROOT_PASSWORD=$PW
  export APP_USER="" APP_DB="" APP_PASSWORD=$APW APP_HOST=%
  export LOWER_CASE_TABLE_NAMES=0 DEFAULT_TIME_ZONE=+08:00 CHARACTER_SET=utf8mb4 COLLATION=utf8mb4_0900_ai_ci TRANSACTION_ISOLATION=READ-COMMITTED BINLOG_EXPIRE_DAYS=7
  export INSTANCE_MEM_MB="" DISK_TYPE="" MAX_CONNECTIONS="" MYCNF_EXTRA="" FIREWALL_ACTION=open IMAGE_TAR="" PURGE=false
  export QIMEN_NODE_HOST=10.0.0.11 QIMEN_ALLOW_NONROOT=1 QIMEN_ASSUME_MEM_MB=16384 QIMEN_WAIT_SECS=2 QIMEN_WAIT_STEP=1 QIMEN_LAYOUT=single
  unset FAKE_SS FAKE_FW FAKE_LOGS FAKE_RESTARTS FAKE_HEALTH_AFTER_UP FAKE_PULL_FAIL FAKE_DOCKER_DOWN FAKE_NO_COMPOSE FAKE_UP_FAIL FAKE_DOWN_KEEPS
}
reset() { rm -rf "$TMP/node" "$STATE"; mkdir -p "$STATE"; : >"$STATE/images"; : >"$CALLS"; }
run() { bash "$PACK/remote/docker.sh" "$@" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
D="$TMP/node/data/mysql/docker-3306"

bash -n "$PACK/remote/docker.sh" && ok "脚本语法" || bad "脚本语法"

echo "== 检查 =="
base_env; reset
expect "干净的服务器通过；16GB 没填内存 = 按一半算" 0 "按这台服务器内存（16384MB）的一半算，缓冲池 5120MB、最大连接数 512" run check
expect "填了内存就按填的" 0 "按参数里填的，缓冲池 1024MB" with INSTANCE_MEM_MB=2048 'run check'
expect "没装 Docker：指到「服务器准备」" 1 "先在「服务器准备」里点「安装 Docker」" with "PATH=$NOD:/usr/bin:/bin" 'run check'
expect "Docker 没在运行" 1 "Docker 没有在运行" with FAKE_DOCKER_DOWN=1 'run check'
expect "没有 Compose 插件" 1 "没有 Compose 插件" with FAKE_NO_COMPOSE=1 'run check'
expect "没有 root 密码" 1 "缺少 root 密码" with ROOT_PASSWORD= 'run check'
expect "填了业务账号没填业务库" 1 "填了业务账号就要填业务库" with APP_USER=app 'run check'
expect "业务账号里有引号" 1 "业务账号 只能含字母、数字和下划线" with "APP_USER=a'b" APP_DB=x 'run check'
expect "密码里有引号（会拼进 SQL）" 1 "业务账号密码 里有不能用的字符" with "APP_PASSWORD=a'b" 'run check'
expect "来源写法不对" 1 "「业务账号允许的来源」写法不对" with "APP_HOST=1.2.3.4 or" 'run check'
expect "端口被以前安装包装的 MySQL 占着：让用户去卸旧的" 1 "点「卸载旧的安装包版」" with 'FAKE_SS=LISTEN 0 151 *:3306 *:* users:(("mysqld",pid=812,fd=22))' 'run check'
expect "端口被别的程序占着：说出是谁" 1 "端口 3306 已经被占用（nginx）" with 'FAKE_SS=LISTEN 0 511 0.0.0.0:3306 0.0.0.0:* users:(("nginx",pid=9,fd=6))' 'run check'
expect "别的端口有人听（33060）不算" 0 "检查通过" with 'FAKE_SS=LISTEN 0 70 *:33060 *:* users:(("mysqld",pid=812,fd=20))' 'run check'
echo healthy >"$STATE/container"
expect "容器已经在：接着做，端口被它自己占着不算冲突" 0 "已经在这台服务器上了（状态 healthy）" with 'FAKE_SS=LISTEN 0 151 *:3306 *:* users:(("mysqld",pid=812,fd=22))' 'run check'
rm -f "$STATE/container"
out=$(run check 2>&1); printf '%s' "$out" | grep -q "已经在这台服务器上" && bad "查不到容器时（Docker 往标准输出打了个空行）被当成了「已经在」" || ok "查不到容器 = 不在（看退出码，不看输出）"
printf '%s' "$out" | grep -qF "$PW" && bad "检查的输出里有密码" || ok "检查的输出里没有密码"

echo "== 建目录、放行端口 =="
base_env; reset
expect "没有防火墙在运行" 0 "防火墙没有动" run prepare
check "目录建好了，放密码的目录别人进不去" [ "$(perm "$D/secrets")" = 700 ]
: >"$CALLS"
expect "firewalld 在运行：放行端口" 0 "firewalld 已放行端口 3306" with FAKE_FW=1 'run prepare'
check "放行的是这个端口" grep -q -- "--permanent --add-port=3306/tcp" "$CALLS"
: >"$CALLS"
expect "参数说不动防火墙" 0 "防火墙：按参数不动" with FAKE_FW=1 FIREWALL_ACTION=skip 'run prepare'
grep -q "add-port" "$CALLS" && bad "说了不动防火墙还是去放行了" || ok "没有去动防火墙"

echo "== 生成配置 =="
base_env; reset
out=$(with "MYCNF_EXTRA=long_query_time = 0.5" 'run render' 2>&1); rc=$?
check "生成成功" [ $rc = 0 ]
printf '%s' "$out" | grep -qF "$PW" && bad "输出里有密码" || ok "输出里没有密码"
cnf="$D/conf/my.cnf"
check "my.cnf：端口、字符集、缓冲池、时区带引号" grep -q "^port = 3306$" "$cnf"
grep -q "^innodb_buffer_pool_size = 5120M$" "$cnf" && grep -q "^default_time_zone = '+08:00'$" "$cnf" && grep -q "^character_set_server = utf8mb4$" "$cnf" && grep -q "^binlog_expire_logs_seconds = 604800$" "$cnf" && ok "缓冲池、时区、字符集、binlog 保留都对" || bad "my.cnf 内容不对"
[ "$(grep -n 'long_query_time' "$cnf" | tail -1 | cut -d: -f2-)" = "long_query_time = 0.5" ] && ok "追加的参数写在最后（盖过前面的）" || bad "追加的参数不在最后"
check "my.cnf 容器里的 mysql 用户读得了" [ "$(perm "$cnf")" = 644 ]
grep -qF "$PW" "$cnf" "$D/docker-compose.yml" && bad "my.cnf 或 compose 文件里有密码" || ok "my.cnf 和 compose 文件里没有密码"
yml="$D/docker-compose.yml"
grep -q '^name: mysql-3306$' "$yml" && grep -q 'container_name: mysql-3306' "$yml" && grep -q 'image: "mysql:8.4"' "$yml" && grep -q 'MYSQL_ROOT_HOST: localhost' "$yml" && grep -q 'mysqladmin ping -h 127.0.0.1 -P 3306' "$yml" && ok "compose：容器名、镜像、root 只限本机、健康检查走端口" || bad "compose 文件不对"
check "挂的是目录不是单个文件（换了 my.cnf 重启就生效）" grep -q -- '- ./conf:/etc/mysql/conf.d:ro' "$yml"
if command -v ruby >/dev/null 2>&1; then ruby -ryaml -e 'YAML.load_file(ARGV[0])' "$yml" 2>/dev/null && ok "compose 文件是合法的 YAML" || bad "compose 文件不是合法的 YAML"; fi
[ "$(cat "$D/secrets/root-password")" = "$PW" ] && [ "$(perm "$D/secrets/root-password")" = 400 ] && ok "root 密码文件：内容对、只有属主能读" || bad "root 密码文件不对"
check "密码文件交给了镜像里的 mysql 用户（999）" grep -q "chown 999:999 .*root-password" "$CALLS"
[ ! -e "$D/.restart-needed" ] && ok "第一次生成：不提「要重启」" || bad "第一次生成就说要重启"
expect "参数没变再生成一次：不提重启" 0 "" with "MYCNF_EXTRA=long_query_time = 0.5" 'run render'
[ ! -e "$D/.restart-needed" ] && [ ! -e "$D/my.cnf.qimen-prev" ] && ok "没变就不留标记、不留旧文件" || bad "配置没变却留了「要重启」的标记"
expect "参数变了：说清要重启才生效" 0 "点「重启」之后才生效" with MAX_CONNECTIONS=900 'run render'
[ -e "$D/.restart-needed" ] && grep -q "long_query_time = 0.5" "$D/my.cnf.qimen-prev" && grep -q "^max_connections = 900$" "$cnf" && ok "新配置换上了，原来的留了一份，留了「要重启」的标记" || bad "配置变了之后的处理不对"
expect "不填时区就不写这一行" 0 "" with DEFAULT_TIME_ZONE= 'run render'
grep -q default_time_zone "$cnf" && bad "没填时区还是写了" || ok "没填时区：没有这一行"
expect "硬盘是 nvme：IO 能力调高" 0 "" with DISK_TYPE=nvme 'run render'
check "innodb_io_capacity = 10000" grep -q "^innodb_io_capacity = 10000$" "$cnf"

echo "== 准备镜像 =="
base_env; reset; mkdir -p "$D/.images"
expect "本机没有：在线拉取" 0 "镜像已拉取" run pull
echo > "$CALLS"
expect "本机已经有了：不拉" 0 "本机已经有了" run pull
grep -q "docker pull" "$CALLS" && bad "镜像已经有了还去拉" || ok "没有再去拉"
: >"$STATE/images"
expect "拉不到：给出两条出路" 1 "在这个部署的「离线镜像包」里选它" with FAKE_PULL_FAIL=1 'run pull'
: >"$CALLS"
expect "选了离线镜像包但没传上来" 1 "离线镜像包没有传到这台服务器" with IMAGE_TAR=mysql.tar 'run pull'
echo "mysql:8.4" >"$D/.images/mysql.tar"
expect "从离线镜像包导入" 0 "镜像已从离线镜像包导入" with IMAGE_TAR=mysql.tar 'run pull'
grep -q "docker pull" "$CALLS" && bad "选了离线镜像包还去联网拉" || ok "选了离线镜像包：绝不联网"
: >"$STATE/images"; echo "mysql:8.0" >"$D/.images/mysql.tar"
expect "包里的镜像版本对不上" 1 "离线镜像包里没有 mysql:8.4" with IMAGE_TAR=mysql.tar 'run pull'
expect "文件名带路径" 1 "离线镜像包的文件名不对" with IMAGE_TAR=../x.tar 'run pull'

echo "== 启动 =="
base_env; reset
expect "还没生成配置" 1 "还没有生成配置" run up
run render >/dev/null 2>&1
expect "第一次启动：说明在初始化；就绪" 0 "MySQL 已就绪（容器 mysql-3306，端口 3306）" run up
out=$(run up 2>&1); printf '%s' "$out" | grep -q "第一次启动" && bad "已经有数据了还说第一次启动" || ok "再启动一次：不说「第一次」"
expect "compose 起不来" 1 "启动容器失败" with FAKE_UP_FAIL=1 'run up'
expect "容器一启动就退出、反复重启：带出它最后的报错" 1 "已经自己重启了 5 次；它最后的输出：[ERROR] [MY-010457] --initialize specified but the data directory has files in it" with FAKE_HEALTH_AFTER_UP=starting FAKE_RESTARTS=5 "FAKE_LOGS=[Note] starting
[ERROR] [MY-010457] --initialize specified but the data directory has files in it" 'run up'
expect "一直没就绪：到时间就报，不会一直等" 1 "等了 2 秒，MySQL 还没有就绪（容器 mysql-3306 状态 starting）" with FAKE_HEALTH_AFTER_UP=starting 'run up'
expect "容器退出了" 1 "启动后退出了" with FAKE_HEALTH_AFTER_UP=exited 'run up'

echo "== 业务库和账号 =="
base_env; reset; run render >/dev/null 2>&1; run up >/dev/null 2>&1; : >"$CALLS"
expect "没填业务账号：只核对能登录" 0 "没有填业务账号" run accounts
[ ! -e "$STATE/sql-accounts" ] && ok "没有去建账号" || bad "没填业务账号还是建了"
out=$(with APP_USER=app APP_DB=shop 'run accounts' 2>&1); rc=$?
check "建业务库和账号" [ $rc = 0 ]
printf '%s' "$out" | grep -qF -e "$PW" -e "$APW" && bad "输出里有密码" || ok "输出里没有密码"
grep -qF -e "$PW" -e "$APW" "$CALLS" && bad "密码出现在 docker 的命令行上" || ok "密码不在任何命令行上"
check "root 密码经环境变量传进容器" grep -q "PWENV=已传入" "$CALLS"
grep -q 'CREATE DATABASE IF NOT EXISTS `shop`;' "$STATE/sql-accounts" && grep -qF "CREATE USER IF NOT EXISTS 'app'@'%' IDENTIFIED BY '$APW';" "$STATE/sql-accounts" && grep -qF "ALTER USER 'app'@'%' IDENTIFIED BY '$APW';" "$STATE/sql-accounts" && grep -qF 'GRANT ALL PRIVILEGES ON `shop`.* TO '"'app'@'%';" "$STATE/sql-accounts" && ok "SQL：建库、建账号（已有就把密码对齐）、只授这个库" || bad "建账号的 SQL 不对"
echo other_pw >"$STATE/realpw"
expect "数据是以前留下的、root 密码对不上：说清原因和两条出路" 1 "当时的 root 密码和现在的不一样" with APP_USER=app APP_DB=shop 'run accounts'
rm -f "$STATE/realpw"

echo "== 状态、连接信息 =="
expect "运行中：版本和连接数" 0 "8.4.6" run status
: >"$D/.restart-needed"
expect "配置改过没重启：提醒" 0 "配置改过、还没有重启" run status
echo starting >"$STATE/container"; echo 4 >"$STATE/restarts"
expect "不健康：重启次数和最后的输出" 0 "已经自己重启了 4 次；它最后的输出：[ERROR] 磁盘满了" with "FAKE_LOGS=[ERROR] 磁盘满了" 'run status'
rm -f "$STATE/container"
expect "容器不在" 0 "容器 mysql-3306 不存在" run status
expect "连接信息：没有业务账号时说怎么加" 0 "再点一次「安装」" run access
out=$(with APP_USER=app APP_DB=shop 'run access' 2>&1)
printf '%s' "$out" | grep -q "10.0.0.11 端口 3306" && printf '%s' "$out" | grep -q "app → 库 shop" && ok "连接信息：地址、端口、业务账号" || bad "连接信息不对"
printf '%s' "$out" | grep -qF -e "$PW" -e "$APW" && bad "连接信息里有密码" || ok "连接信息里没有密码"

echo "== 重启、停止、卸载 =="
base_env; reset
expect "没装过就点重启" 1 "先点「安装」" run restart
run render >/dev/null 2>&1; run up >/dev/null 2>&1; : >"$D/.restart-needed"; : >"$CALLS"
expect "重启并等就绪" 0 "MySQL 已重启并就绪" run restart
grep -q "compose up -d --force-recreate" "$CALLS" && [ ! -e "$D/.restart-needed" ] && ok "容器重建了（新配置、新镜像都用上），「要重启」的标记清了" || bad "重启的做法不对"
expect "重启后起不来：标记留着" 1 "还没有就绪" with FAKE_HEALTH_AFTER_UP=starting 'run restart'
check "重启没成功时不动数据" [ -f "$D/data/ibdata1" ]
expect "停止" 0 "MySQL 已停止" run stop
expect "卸载：默认留着数据" 0 "数据和配置留在" run uninstall
[ ! -e "$STATE/container" ] && [ -f "$D/data/ibdata1" ] && [ -f "$D/conf/my.cnf" ] && ok "容器没了，数据和配置都在" || bad "默认卸载删了不该删的"
expect "卸载过了再点一次" 0 "已卸载" run uninstall
run up >/dev/null 2>&1
expect "容器移不掉：如实报" 1 "没有卸载干净" with FAKE_DOWN_KEEPS=1 'run uninstall'
[ -f "$D/data/ibdata1" ] && ok "没卸干净时不删数据" || bad "容器还在就把数据删了"
expect "勾了同时删除数据" 0 "数据和配置（${D}）已删除" with PURGE=true 'run uninstall'
[ ! -e "$D" ] && [ -d "$TMP/node/data/mysql" ] && ok "只删了这个实例自己的目录" || bad "删除数据删得不对"
expect "换一个端口：目录和容器名跟着变" 0 "数据放在 $TMP/node/data/mysql/docker-3307" with MYSQL_PORT=3307 'run check'
expect "端口不是数字" 1 "端口不对" with MYSQL_PORT=33o6 'run check'
expect "镜像名里有空格" 1 "镜像名不对" with "MYSQL_IMAGE=mysql:8.4 --privileged" 'run check'

echo "== 清单 =="
T="$PACK/pack.toml"
single=$(awk '/^\[\[layout\]\]/{on=0} /^id = "single"/{on=1} on' "$T")
printf '%s' "$single" | grep -q 'roles = \["db"\]' && ok "单节点的预设只有数据库这一个角色（没有 Router）" || bad "单节点的预设角色不对"
# 集群那一套（agent.sh）的步骤在单节点下都不做；Docker 的步骤只在单节点下做
wrong=$(awk '/^\[\[step\]\]/{id=""; lay=""; scr=""} /^id = /{id=$3} /^layouts = /{lay=$0} /^script = /{scr=$3}
  /^timeout = /{ if (scr ~ /docker.sh/ && lay !~ /"single"\]/) print id; if (scr ~ /agent.sh/ && id !~ /uninstall-legacy/ && lay !~ /"local", "cluster"\]/) print id; scr="" }' "$T")
[ -z "$wrong" ] && ok "每个步骤都标了在哪种部署方式下做" || bad "这些步骤没标对部署方式：$wrong"
inst=$(awk '/^\[\[command\]\]/{on=0} /^id = "install"/{on=1} on && /^steps = /{print; exit}' "$T")
case "$inst" in *'"d-check", "d-prepare", "d-render", "d-image-upload", "d-pull", "d-up", "d-accounts"'*) ok "安装（单节点）：检查 → 生成配置 → 镜像 → 启动 → 账号" ;; *) bad "安装的步骤顺序不对：$inst" ;; esac
for c in switchover recover remove-node tls preview; do
  awk -v c="$c" '/^\[\[command\]\]/{on=0} $0 == "id = \"" c "\""{on=1} on && /^layouts = \["local", "cluster"\]/{f=1} END{exit !f}' "$T" && ok "「${c}」只在集群下有" || bad "「${c}」在单节点下也会出现"
done
for c in restart stop uninstall-legacy; do
  awk -v c="$c" '/^\[\[command\]\]/{on=0} $0 == "id = \"" c "\""{on=1} on && /^layouts = \["single"\]/{f=1} END{exit !f}' "$T" && ok "「${c}」只在单节点下有" || bad "「${c}」没有限定在单节点"
done

echo
if [ "$failn" -gt 0 ]; then echo "有 ${failn} 项没通过（通过 ${pass} 项）"; exit 1; fi
echo "全部通过：${pass} 项"
