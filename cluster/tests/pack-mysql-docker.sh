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
      *working_dir*) cat "$STATE/workdir" 2>/dev/null || echo "$D" ;;
      *RestartCount*) cat "$STATE/restarts" 2>/dev/null || echo 0 ;;
      *Health*) cat "$STATE/container" ;;
    esac
    exit 0 ;;
  image) grep -qxF -- "${@: -1}" "$STATE/images"; exit ;;
  pull) [ -z "${FAKE_PULL_FAIL:-}" ] || { echo "pull 失败" >&2; exit 1; }; echo "${@: -1}" >>"$STATE/images"; exit 0 ;;
  load) cat "${@: -1}" >>"$STATE/images"; exit 0 ;;
  logs) printf '%s\n' "${FAKE_LOGS:-}"; exit 0 ;;
  ps)
    case "$*" in
      *'{{.ID}} {{.Names}}'*) [ -f "$STATE/container" ] && echo "$(printf '%s' mysql-3306 | md5) mysql-3306"; local n; for n in ${FAKE_PS_NAMES:-}; do echo "$n"; done; exit 0 ;;
      *'{{.Names}} {{.Ports}}'*) printf '%s\n' "${FAKE_PS_PORTS:-}"; exit 0 ;;
      *'{{.Names}}'*) [ -f "$STATE/container" ] && echo mysql-3306; printf '%s\n' ${FAKE_PS_NAMES:-} | sed '/^$/d'; exit 0 ;;
      *) echo "  mysql-3306：Up 2 minutes (healthy)（镜像 mysql:8.4）"; exit 0 ;;
    esac ;;
  stop) echo exited >"$STATE/container"; exit 0 ;;
  rm) rm -f "$STATE/container"; exit 0 ;;
  stats) [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
    printf '120.5MiB / 2560MiB（4.7%%）\n'; exit 0 ;;
  exec)
    [ -f "$STATE/container" ] || missing mysql
    # docker exec 的选项：-i、-e 变量名（值从调用方的环境里取）。去掉之后参数的位置和原来一样
    shift
    while :; do case "${1:-}" in -i) shift ;; -e) shift 2 ;; *) break ;; esac; done
    user=root
    for a in "$@"; do case "$a" in -u*) user=${a#-u} ;; esac; done
    echo "PWENV=${MYSQL_PWD:+已传入} USER=$user" >>"$CALLS"
    cat >"$STATE/sql"
    # 账号：root 的密码在 $STATE/realpw；业务账号在 $STATE/apppw（$STATE/app-user 记着名字，在 = 账号存在）
    if [ "$user" != root ]; then
      if [ -n "${FAKE_APP_LOGIN_BAD:-}" ]; then
        echo "ERROR 1045 (28000): Access denied for user '$user'@'127.0.0.1' (using password: YES)" >&2; exit 1
      fi
      if [ "$user" = "${CLUSTER_ADMIN_USER:-clusteradmin}" ] && [ -f "$STATE/adminpw" ]; then
        if [ -n "${FAKE_ADMIN_LOGIN_BAD:-}" ] || [ "${MYSQL_PWD:-}" != "$(cat "$STATE/adminpw")" ]; then
          echo "ERROR 1045 (28000): Access denied for user '$user'@'127.0.0.1' (using password: YES)" >&2; exit 1
        fi
        echo 1; exit 0
      fi
      if [ ! -f "$STATE/app-user" ] || [ "$user" != "$(cat "$STATE/app-user")" ] || { [ -f "$STATE/apppw" ] && [ "${MYSQL_PWD:-}" != "$(cat "$STATE/apppw")" ]; }; then
        echo "ERROR 1045 (28000): Access denied for user '$user'@'127.0.0.1' (using password: YES)" >&2; exit 1
      fi
      echo 1; exit 0
    fi
    if [ -f "$STATE/realpw" ] && [ "${MYSQL_PWD:-}" != "$(cat "$STATE/realpw")" ]; then
      echo "ERROR 1045 (28000): Access denied for user 'root'@'localhost' (using password: YES)" >&2; exit 1
    fi
    # 模拟「改完第一次登录就是不通」（验证失败）：改过之后第一次登录拒绝一次
    if [ -f "$STATE/alter-done" ] && [ ! -f "$STATE/once" ] && [ -n "${FAKE_LOGIN_FAIL_AFTER_ALTER:-}" ]; then
      : >"$STATE/once"; echo "ERROR 1045 (28000): Access denied for user '$user'@'127.0.0.1' (using password: YES)" >&2; exit 1
    fi
    # 冒烟测试用的临时库：带状态（库在不在记在 $STATE/smoke-db），并且能装成各种失败
    if grep -q 'qimen_smoke_' "$STATE/sql"; then
      cat "$STATE/sql" >>"$STATE/sql-smoke"
      db=$(grep -o 'qimen_smoke_[0-9_]*' "$STATE/sql" | head -1)
      if grep -q 'CREATE DATABASE' "$STATE/sql"; then
        [ -z "${FAKE_SMOKE_WRITE_FAIL:-}" ] || { echo "ERROR 1290 (HY000): The MySQL server is running with the --super-read-only option so it cannot execute this statement" >&2; exit 1; }
        echo "$db" >"$STATE/smoke-db"; exit 0
      fi
      if grep -q 'GROUP_CONCAT' "$STATE/sql"; then
        [ -f "$STATE/smoke-db" ] || { echo "ERROR 1146 (42S02): Table '$db.t' doesn't exist" >&2; exit 1; }
        if [ -n "${FAKE_SMOKE_WRONG:-}" ]; then printf '2\t3\tqimen-smoke-a,qimen-smoke-b\n'; else printf '3\t6\tqimen-smoke-a,qimen-smoke-b,qimen-smoke-c\n'; fi
        exit 0
      fi
      if grep -q 'DROP DATABASE' "$STATE/sql"; then
        [ -z "${FAKE_SMOKE_DROP_FAIL:-}" ] || { echo "ERROR 1010 (HY000): Error dropping database" >&2; exit 1; }
        rm -f "$STATE/smoke-db"; exit 0
      fi
      if grep -q 'information_schema.schemata' "$STATE/sql"; then if [ -f "$STATE/smoke-db" ]; then echo 1; else echo 0; fi; exit 0; fi
      exit 0
    fi
    if grep -q 'VERSION()' "$STATE/sql"; then echo "8.4.6"; exit 0; fi
    if grep -q "PLUGIN_NAME = 'mysql_native_password'" "$STATE/sql"; then if [ -n "${FAKE_NATIVE_OFF:-}" ]; then echo 0; else echo 1; fi; exit 0; fi
    # 记下这次发的改账号 / 建账号语句（改密码的用例要看）
    if grep -q -e '^ALTER USER' -e '^CREATE USER' -e '^DROP USER' "$STATE/sql"; then cp "$STATE/sql" "$STATE/sql-passwd"; fi
    if grep -q 'CREATE DATABASE IF NOT EXISTS' "$STATE/sql"; then cp "$STATE/sql" "$STATE/sql-accounts"; fi
    if grep -q 'GRANT ALL PRIVILEGES ON \*\.\*' "$STATE/sql"; then cp "$STATE/sql" "$STATE/sql-admin"; fi
    if grep -q "^GRANT ALL PRIVILEGES ON \*\.\* TO 'root'@" "$STATE/sql"; then cp "$STATE/sql" "$STATE/sql-root"; fi
    if grep -q "^ALTER USER 'root'@'localhost'" "$STATE/sql"; then cp "$STATE/sql" "$STATE/sql-root-local"; fi
    if grep -q '^DROP USER' "$STATE/sql"; then cat "$STATE/sql" >>"$STATE/sql-drop"; fi
    # 改账号密码（SQL 一条一行，密码已经过了清单校验：没有引号）
    case "$(cat "$STATE/sql")" in
      *"ALTER USER 'root'@'localhost'"*)
        [ -z "${FAKE_ROOT_ALTER_FAIL:-}" ] || { echo "ERROR 1396 (HY000): Operation ALTER USER failed" >&2; exit 1; }
        if [ -n "${FAKE_ROOT_ALTER_LIES:-}" ]; then echo wrong-pw >"$STATE/realpw"
        else sed -n "s/^ALTER USER 'root'@'localhost' .* BY '\(.*\)';$/\1/p" "$STATE/sql" | head -1 >"$STATE/realpw"; fi
        : >"$STATE/alter-done"; exit 0 ;;
      *"SELECT COUNT(*) FROM mysql.user WHERE user"*)
        u=$(sed -n "s/^SELECT COUNT(\*) FROM mysql.user WHERE user = '\([^']*\)' AND host = .*/\1/p" "$STATE/sql" | head -1)
        if [ "$u" = "${CLUSTER_ADMIN_USER:-clusteradmin}" ]; then
          if [ -f "$STATE/adminpw" ]; then echo 1; else echo 0; fi; exit 0
        fi
        if [ "$u" = root ]; then echo 1; exit 0; fi
        if [ -f "$STATE/app-user" ] && [ "$u" = "$(cat "$STATE/app-user")" ]; then echo 1; else echo 0; fi; exit 0 ;;
      *"authentication_string"*)
        u=$(sed -n "s/^SELECT COALESCE(authentication_string, '') FROM mysql.user WHERE user = '\([^']*\)' AND host = .*/\1/p" "$STATE/sql" | head -1)
        if [ "$u" = "${CLUSTER_ADMIN_USER:-clusteradmin}" ]; then
          if [ -f "$STATE/adminpw" ]; then echo "hash-$(cat "$STATE/adminpw")"; fi; exit 0
        fi
        if [ -f "$STATE/apppw" ]; then echo "hash-$(cat "$STATE/apppw")"; fi; exit 0 ;;
      *"CREATE USER"*)
        [ -z "${FAKE_CREATE_USER_FAIL:-}" ] || { echo "ERROR 1396 (HY000): Operation CREATE USER failed" >&2; exit 1; }
        u=$(sed -n -e "s/^CREATE USER '\([^']*\)'@.*/\1/p" -e "s/^CREATE USER IF NOT EXISTS '\([^']*\)'@.*/\1/p" "$STATE/sql" | head -1)
        pw=$(sed -n -e "s/^CREATE USER.* BY '\([^']*\)';$/\1/p" "$STATE/sql" | head -1)
        if grep -q "^ALTER USER '[^']*'@'[^']*' .* BY" "$STATE/sql"; then
          pw=$(sed -n "s/^ALTER USER '[^']*'@'[^']*' .* BY '\(.*\)';$/\1/p" "$STATE/sql" | head -1)
        fi
        if [ "$u" = root ]; then exit 0; fi
        if [ "$u" = "${CLUSTER_ADMIN_USER:-clusteradmin}" ]; then echo "$pw" >"$STATE/adminpw"; exit 0; fi
        echo "$u" >"$STATE/app-user"
        echo "$pw" >"$STATE/apppw"
        : >"$STATE/alter-done"
        exit 0 ;;
      *"ALTER USER '"*" BY"*)
        u=$(sed -n "s/^ALTER USER '\([^']*\)'@.*/\1/p" "$STATE/sql" | head -1)
        if [ "$u" = root ]; then
          sed -n "s/^ALTER USER 'root'@[^ ]* .* BY '\(.*\)';$/\1/p" "$STATE/sql" | head -1 >"$STATE/realpw"
          : >"$STATE/alter-done"; exit 0
        fi
        if [ "$u" = "${CLUSTER_ADMIN_USER:-clusteradmin}" ]; then
          [ -z "${FAKE_ADMIN_ALTER_FAIL:-}" ] || { echo "ERROR 1396 (HY000): Operation ALTER USER failed" >&2; exit 1; }
          sed -n "s/^ALTER USER '[^']*'@'[^']*' .* BY '\(.*\)';$/\1/p" "$STATE/sql" | head -1 >"$STATE/adminpw"
          : >"$STATE/alter-done"; exit 0
        fi
        [ -z "${FAKE_APP_ALTER_FAIL:-}" ] || { echo "ERROR 1396 (HY000): Operation ALTER USER failed" >&2; exit 1; }
        sed -n "s/^ALTER USER '[^']*'@'[^']*' .* BY '\(.*\)';$/\1/p" "$STATE/sql" | head -1 >"$STATE/apppw"
        : >"$STATE/alter-done"; exit 0 ;;
      *"DROP USER"*)
        u=$(sed -n "s/^DROP USER '\([^']*\)'@.*/\1/p" "$STATE/sql" | head -1)
        if [ "$u" = "${CLUSTER_ADMIN_USER:-clusteradmin}" ]; then rm -f "$STATE/adminpw"; exit 0; fi
        rm -f "$STATE/app-user" "$STATE/apppw"; exit 0 ;;
    esac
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

PW=Root_pw_12345; APW=App_pw_67890; ADMPW=Admin_pw_24680
base_env() {
  export MYSQL_IMAGE=mysql:8.4 MYSQL_PORT=3306 DATA_ROOT="$TMP/node/data/mysql" ROOT_PASSWORD=$PW
  export CLUSTER_ADMIN_USER=clusteradmin CLUSTER_ADMIN_PASSWORD=$ADMPW ADMIN_HOST=% ROOT_HOST=%
  export APP_USER="" APP_DB="" APP_PASSWORD=$APW APP_HOST=%
  export LOWER_CASE_TABLE_NAMES=0 DEFAULT_TIME_ZONE=+08:00 CHARACTER_SET=utf8mb4 COLLATION=utf8mb4_0900_ai_ci TRANSACTION_ISOLATION=READ-COMMITTED BINLOG_EXPIRE_DAYS=7
  export INSTANCE_MEM_MB="" MEM_LIMIT_MB="" DISK_TYPE="" MAX_CONNECTIONS="" MYCNF_EXTRA="" FIREWALL_ACTION=open IMAGE_TAR="" PURGE=false
  export QIMEN_NODE_HOST=10.0.0.11 QIMEN_ALLOW_NONROOT=1 QIMEN_ASSUME_MEM_MB=16384 QIMEN_WAIT_SECS=2 QIMEN_WAIT_STEP=1 QIMEN_LAYOUT=single
  unset FAKE_SMOKE_WRITE_FAIL FAKE_SMOKE_WRONG FAKE_SMOKE_DROP_FAIL
  unset FAKE_SS FAKE_FW FAKE_LOGS FAKE_RESTARTS FAKE_HEALTH_AFTER_UP FAKE_PULL_FAIL FAKE_DOCKER_DOWN FAKE_NO_COMPOSE FAKE_UP_FAIL FAKE_DOWN_KEEPS
  unset FAKE_STATS_FAIL FAKE_ROOT_ALTER_FAIL FAKE_ROOT_ALTER_LIES FAKE_LOGIN_FAIL_AFTER_ALTER FAKE_CREATE_USER_FAIL FAKE_APP_ALTER_FAIL FAKE_APP_LOGIN_BAD
  unset FAKE_ADMIN_ALTER_FAIL FAKE_ADMIN_LOGIN_BAD FAKE_NATIVE_OFF
  unset NEW_PASSWORD ACCOUNT FAKE_PS_NAMES FAKE_WORKDIR
}
reset() { rm -rf "$TMP/node" "$STATE"; mkdir -p "$STATE"; : >"$STATE/images"; : >"$CALLS"; rm -f "$STATE/workdir"; }
# 装好、能登录的状态：容器健康、root 密码是参数里的；业务账号在不在按最后的参数
up_ready() { run render >/dev/null 2>&1; run up >/dev/null 2>&1; echo "$PW" >"$STATE/realpw"; : >"$CALLS"; }
with_app() { echo app >"$STATE/app-user"; echo "$APW" >"$STATE/apppw"; }
with_admin() { echo "$ADMPW" >"$STATE/adminpw"; }
run() { bash "$PACK/remote/docker.sh" "$@" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
D="$TMP/node/data/mysql/docker-3306"; export D

bash -n "$PACK/remote/docker.sh" && ok "脚本语法" || bad "脚本语法"

echo "== 检查 =="
base_env; reset
expect "干净的服务器通过；16GB 没填内存 = 按一半算" 0 "按这台服务器内存（16384MB）的一半算，缓冲池 5120MB、最大连接数 512" run check
expect "填了内存就按填的" 0 "按参数里填的，缓冲池 1024MB" with INSTANCE_MEM_MB=2048 'run check'
expect "没装 Docker：指到「服务器准备」" 1 "先在「服务器准备」里点「安装 Docker」" with "PATH=$NOD:/usr/bin:/bin" 'run check'
expect "Docker 没在运行" 1 "Docker 没有在运行" with FAKE_DOCKER_DOWN=1 'run check'
expect "没有 Compose 插件" 1 "没有 Compose 插件" with FAKE_NO_COMPOSE=1 'run check'
expect "没有 root 密码" 1 "缺少 root 密码" with ROOT_PASSWORD= 'run check'
expect "没有管理账号密码" 1 "缺少管理账号密码" with CLUSTER_ADMIN_PASSWORD= 'run check'
expect "管理账号和业务账号同名：拦住" 1 "不能同名" with APP_USER=clusteradmin APP_DB=shop 'run check'
expect "管理账号里有引号" 1 "管理账号 只能含字母、数字和下划线" with "CLUSTER_ADMIN_USER=a'b" 'run check'
expect "管理账号密码里有引号" 1 "管理账号密码 里有不能用的字符" with "CLUSTER_ADMIN_PASSWORD=a'b" 'run check'
expect "管理账号允许的来源写法不对" 1 "「管理账号允许的来源」写法不对" with "ADMIN_HOST=1.2.3.4 or" 'run check'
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
echo "== 目标机器可能不是新机器 =="
base_env; reset
mkdir -p "$D"; : >"$D/other.db"
expect "部署目录里有别的东西、又没有这套部署的痕迹：检查不过" 1 "目录 $D 里已经有别的东西（other.db），不是这套部署放的" run check
rm -f "$D/other.db"; mkdir -p "$D/data"; : >"$D/data/ibdata1"
expect "目录里只有 data/（以前建的、还没初始化）：放行并说明会接着用" 0 "数据目录 $D/data 里已经有数据：会接着用它" run check
rm -rf "$D"; mkdir -p "$D/data"; : >"$D/docker-compose.yml"
expect "有 docker-compose.yml（之前装过）：放行" 0 "检查通过" run check
reset; echo healthy >"$STATE/container"; echo "$TMP/elsewhere/mysql" >"$STATE/workdir"
expect "同名容器不是这套部署建的：拦住" 1 "已经有一个叫 mysql-3306 的容器（状态 healthy），不是这套部署创建的" run check
rm -f "$STATE/container"
expect "别的容器占着端口（docker-proxy 映射的）：说出是哪个容器" 1 "已经被这台服务器上的容器 other-db 占着（不是这套部署的）" with 'FAKE_SS=LISTEN 0 151 *:3306 *:* users:(("docker-proxy",pid=9,fd=6))' 'FAKE_PS_PORTS=other-db 0.0.0.0:3306->3306/tcp' 'run check'
expect "机器上还有别的容器在跑：只提醒" 0 "这台服务器上还有别的容器在运行：other-db（不影响安装，只是提醒）" with 'FAKE_PS_NAMES=other-db' 'run check' 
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
grep -q '^name: mysql-3306$' "$yml" && grep -q 'container_name: mysql-3306' "$yml" && grep -q 'image: "mysql:8.4"' "$yml" && grep -q 'MYSQL_ROOT_HOST: "%"' "$yml" && grep -q 'mysqladmin ping -h 127.0.0.1 -P 3306' "$yml" && ok "compose：容器名、镜像、root 默认任意来源、健康检查走端口" || bad "compose 文件不对"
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
out=$(run accounts 2>&1); rc=$?
check "没填业务账号：照样建管理账号，并说明没建业务账号" [ $rc = 0 ]
printf '%s' "$out" | grep -q "没有填业务账号" && printf '%s' "$out" | grep -q "管理账号 clusteradmin（来源 %，能建库、管理所有库）已就绪" && ok "输出里说清了管理账号和业务账号" || bad "输出不对：$out"
[ ! -e "$STATE/sql-accounts" ] && ok "没有去建业务库和业务账号" || bad "没填业务账号还是建了业务账号"
grep -qF "CREATE USER IF NOT EXISTS 'clusteradmin'@'%' IDENTIFIED WITH mysql_native_password BY '$ADMPW';" "$STATE/sql-admin" && grep -qF "ALTER USER 'clusteradmin'@'%' IDENTIFIED WITH mysql_native_password BY '$ADMPW';" "$STATE/sql-admin" && grep -qF "GRANT ALL PRIVILEGES ON *.* TO 'clusteradmin'@'%' WITH GRANT OPTION;" "$STATE/sql-admin" && ok "SQL：建管理账号（已有就把密码对齐）、授全部权限、允许建库" || bad "建管理账号的 SQL 不对：$(cat "$STATE/sql-admin" 2>/dev/null)"
printf '%s' "$out" | grep -qF -e "$ADMPW" -e "$PW" && bad "输出里有管理账号密码" || ok "输出里没有管理账号密码"
grep -qF -e "$ADMPW" -e "$PW" "$CALLS" && bad "管理账号密码出现在 docker 的命令行上" || ok "管理账号密码不在任何命令行上"
out=$(with APP_USER=app APP_DB=shop 'run accounts' 2>&1); rc=$?
check "建业务库和账号" [ $rc = 0 ]
printf '%s' "$out" | grep -qF -e "$PW" -e "$APW" && bad "输出里有密码" || ok "输出里没有密码"
grep -qF -e "$PW" -e "$APW" "$CALLS" && bad "密码出现在 docker 的命令行上" || ok "密码不在任何命令行上"
check "root 密码经环境变量传进容器" grep -q "PWENV=已传入" "$CALLS"
grep -q 'CREATE DATABASE IF NOT EXISTS `shop`;' "$STATE/sql-accounts" && grep -qF "CREATE USER IF NOT EXISTS 'app'@'%' IDENTIFIED WITH mysql_native_password BY '$APW';" "$STATE/sql-accounts" && grep -qF "ALTER USER 'app'@'%' IDENTIFIED WITH mysql_native_password BY '$APW';" "$STATE/sql-accounts" && grep -qF 'GRANT ALL PRIVILEGES ON `shop`.* TO '"'app'@'%';" "$STATE/sql-accounts" && ok "SQL：建库、建账号（已有就把密码对齐）、只授这个库" || bad "建账号的 SQL 不对"
grep -qF "GRANT ALL PRIVILEGES ON *.* TO 'clusteradmin'@'%' WITH GRANT OPTION;" "$STATE/sql-admin" && grep -q 'CREATE DATABASE IF NOT EXISTS `shop`;' "$STATE/sql-accounts" && ok "填了业务账号：管理账号和业务账号都建了" || bad "填了业务账号时管理账号没建"
echo other_pw >"$STATE/realpw"
expect "数据是以前留下的、root 密码对不上：说清原因和两条出路" 1 "当时的 root 密码和现在的不一样" with APP_USER=app APP_DB=shop 'run accounts'
rm -f "$STATE/realpw"

echo "== root 允许远程、老认证方式 =="
base_env; reset; up_ready; rm -f "$STATE/sql-root" "$STATE/sql-drop"
out=$(with APP_USER=app APP_DB=shop 'run accounts' 2>&1); rc=$?
check "默认：root 也对别的电脑开放，账号用 mysql_native_password" [ $rc = 0 ]
printf '%s' "$out" | grep -q "账号用 mysql_native_password 认证" && ok "说清账号用的是老认证方式（老驱动不用另配）" || bad "没有说明认证方式：$out"
printf '%s' "$out" | grep -q "root 允许从 % 登录（和本机 root 同一个密码）" && ok "说清 root 允许从 % 登录" || bad "没有说 root 放开了：$out"
grep -qF "ALTER USER 'root'@'localhost' IDENTIFIED WITH mysql_native_password BY '$PW';" "$STATE/sql-root-local" && ok "SQL：本机 root 也换成老认证方式" || bad "本机 root 的 SQL 不对：$(cat "$STATE/sql-root-local" 2>/dev/null)"
grep -qF "CREATE USER IF NOT EXISTS 'root'@'%' IDENTIFIED WITH mysql_native_password BY '$PW';" "$STATE/sql-root" && grep -qF "ALTER USER 'root'@'%' IDENTIFIED WITH mysql_native_password BY '$PW';" "$STATE/sql-root" && grep -qF "GRANT ALL PRIVILEGES ON *.* TO 'root'@'%' WITH GRANT OPTION;" "$STATE/sql-root" && ok "SQL：建 root@'%'（和老 root 同密码、同权限）" || bad "root@'%' 的 SQL 不对：$(cat "$STATE/sql-root" 2>/dev/null)"
printf '%s' "$out" | grep -qF "$PW" && bad "输出里有 root 密码" || ok "输出里没有密码"
[ "$(cat "$D/.root-host" 2>/dev/null)" = % ] && [ "$(cat "$D/.admin-host" 2>/dev/null)" = % ] && ok "记下了 root 和管理账号上次建在哪个来源上" || bad "来源没记下来"
out=$(with APP_USER=app APP_DB=shop 'run access' 2>&1)
printf '%s' "$out" | grep -q "root                         来源 %（别的电脑也能用 root 连" && ok "连接信息：root 写着来源 %（别的电脑也能连）" || bad "连接信息里的 root 不对：$out"
base_env; reset; up_ready; rm -f "$STATE/sql-root"
out=$(with ROOT_HOST=localhost 'run accounts' 2>&1); rc=$?
check "root 允许的来源填 localhost：只能在服务器本机登录" [ $rc = 0 ]
printf '%s' "$out" | grep -q "root 只能在服务器本机登录" && ok "说清 root 只限本机" || bad "没有说清：$out"
[ ! -e "$STATE/sql-root" ] && ok "没有去建 root@'%'" || bad "填了 localhost 还是建了 root@'%'"
with ROOT_HOST=localhost 'run render' >/dev/null 2>&1
grep -q 'MYSQL_ROOT_HOST: "localhost"' "$D/docker-compose.yml" && ok "compose：MYSQL_ROOT_HOST 跟着填的来源" || bad "compose 里 MYSQL_ROOT_HOST 不对"
printf '%s' "$(with ROOT_HOST=localhost 'run access' 2>&1)" | grep -q "root                         只能在这台服务器上登录" && ok "连接信息：root 只能在这台服务器上登录" || bad "连接信息里 root 没写本机"
base_env; reset
expect "root 允许的来源写法不对：拦住" 1 "「root 允许的来源」写法不对" with "ROOT_HOST=1.2.3.4 or" 'run check'
expect "compose 里的 root 来源跟着参数走" 0 "" with ROOT_HOST=10.0.0.% 'run render'
grep -q 'MYSQL_ROOT_HOST: "10.0.0.%"' "$D/docker-compose.yml" && ok "ROOT_HOST=10.0.0.%：compose 里也是它" || bad "compose 里的 root 来源不对"
# 老认证方式用不了（老版本 / 没重启还没打开）：退回默认方式并说清
base_env; reset; up_ready; rm -f "$STATE/sql-root"
out=$(with FAKE_NATIVE_OFF=1 'run accounts' 2>&1); rc=$?
check "插件用不了：账号照旧按默认方式建，不失败" [ $rc = 0 ]
printf '%s' "$out" | grep -q "这个版本的 MySQL 用不了老的认证方式 mysql_native_password" && printf '%s' "$out" | grep -q "allowPublicKeyRetrieval=true" && ok "说清原因和老驱动的解决办法" || bad "没有说清：$out"
grep -q "IDENTIFIED WITH mysql_native_password" "$STATE/sql-admin" "$STATE/sql-root" && bad "插件用不了还是发了 WITH mysql_native_password" || ok "SQL 里没有 WITH mysql_native_password"
grep -qF "ALTER USER 'clusteradmin'@'%' IDENTIFIED BY '$ADMPW';" "$STATE/sql-admin" && ok "按默认方式（IDENTIFIED BY）建账号" || bad "SQL 不对"
: >"$D/.restart-needed"
out=$(with FAKE_NATIVE_OFF=1 'run accounts' 2>&1)
printf '%s' "$out" | grep -q "配置改过、还没重启，老的认证方式还没打开" && ok "配置改过没重启：提醒点重启后再点安装" || bad "没提醒：$out"
# 来源改窄：把上次建的宽的删掉
base_env; reset; up_ready; rm -f "$STATE/sql-drop"
with APP_USER=app APP_DB=shop 'run accounts' >/dev/null 2>&1
out=$(with ROOT_HOST=10.0.0.% ADMIN_HOST=10.0.0.% APP_USER=app APP_DB=shop APP_HOST=10.0.0.% 'run accounts' 2>&1)
printf '%s' "$out" | grep -q "来源从 % 改成了 10.0.0.%：已删掉原来的 clusteradmin@'%'" && ok "管理账号来源改窄：删掉上次建的 clusteradmin@'%'" || bad "没有删旧的：$out"
grep -qF "DROP USER IF EXISTS 'clusteradmin'@'%';" "$STATE/sql-drop" && grep -qF "DROP USER IF EXISTS 'root'@'%';" "$STATE/sql-drop" && grep -qF "DROP USER IF EXISTS 'app'@'%';" "$STATE/sql-drop" && ok "SQL：三个账号上次建的宽来源都删了" || bad "删旧来源的 SQL 不对：$(cat "$STATE/sql-drop" 2>/dev/null)"
[ "$(cat "$D/.root-host")" = 10.0.0.% ] && [ "$(cat "$D/.admin-host")" = 10.0.0.% ] && [ "$(cat "$D/.app-host")" = 10.0.0.% ] && ok "记下了新的来源" || bad "来源没记对"
# 配置改过（要重启）时再点安装：自动重建容器让新 my.cnf 生效
base_env; reset; up_ready; : >"$D/.restart-needed"; : >"$CALLS"
out=$(run up 2>&1); rc=$?
check "有「要重启」的标记时再点安装：自动重建容器" [ $rc = 0 ]
printf '%s' "$out" | grep -q "配置改过" && grep -q "compose up -d --force-recreate" "$CALLS" && [ ! -e "$D/.restart-needed" ] && ok "重建了容器、标记清了" || bad "没有重建：$(cat "$CALLS")"
: >"$CALLS"; out=$(run up 2>&1)
grep -q "force-recreate" "$CALLS" && bad "没有标记时不该重建" || ok "没有标记：照常 up，不重建"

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
printf '%s' "$out" | grep -q "管理账号                     clusteradmin（来源 %，能建库、管理所有库；别的电脑用它连" && ok "连接信息里有管理账号（别的电脑用它连）" || bad "连接信息里没有管理账号"
printf '%s' "$out" | grep -qF -e "$PW" -e "$APW" && bad "连接信息里有密码" || ok "连接信息里没有密码"

echo "== 冒烟测试 =="
base_env; reset
expect "还没安装" 1 "容器 mysql-3306 不存在" run smoke
run render >/dev/null 2>&1; run up >/dev/null 2>&1; : >"$CALLS"; rm -f "$STATE/sql-smoke"
out=$(run smoke 2>&1); rc=$?
check "建临时库、写入、读回、删掉" [ $rc = 0 ]
printf '%s' "$out" | grep -q "写入 3 行、读回一致，临时库已删除" && ok "说清做了什么" || bad "冒烟测试的输出不对：$out"
[ ! -e "$STATE/smoke-db" ] && ok "临时库删掉了" || bad "临时库没删"
grep -q 'CREATE DATABASE `qimen_smoke_[0-9]*_[0-9]*`;' "$STATE/sql-smoke" && grep -q "INSERT INTO \`qimen_smoke_[0-9_]*\`.t (id, v) VALUES (1, 'qimen-smoke-a'), (2, 'qimen-smoke-b'), (3, 'qimen-smoke-c');" "$STATE/sql-smoke" && grep -q 'DROP DATABASE `qimen_smoke_' "$STATE/sql-smoke" && ok "SQL：只动自己建的临时库（qimen_smoke_<时间戳>_<进程号>）" || bad "冒烟测试的 SQL 不对"
grep -v 'qimen_smoke_' "$STATE/sql-smoke" | grep -qi 'drop\|delete\|truncate' && bad "冒烟测试里有不针对临时库的删除语句" || ok "没有任何不针对临时库的删除语句"
printf '%s' "$out" | grep -qF "$PW" && bad "输出里有密码" || ok "输出里没有密码"
grep -qF "$PW" "$CALLS" && bad "密码出现在 docker 的命令行上" || ok "密码不在命令行上（经环境变量传进容器）"
expect "写不进去：说清原因，并把临时库清掉" 1 "写不进去（建临时库 / 建表 / 插入失败）" with FAKE_SMOKE_WRITE_FAIL=1 'run smoke'
expect "读回来的不一样：失败" 1 "读回来的和写进去的不一样" with FAKE_SMOKE_WRONG=1 'run smoke'
[ ! -e "$STATE/smoke-db" ] && ok "读回来不一样时也把临时库删掉了" || bad "失败时留下了临时库"
expect "临时库删不掉：算通过，但让用户手工删" 0 "请手工删：DROP DATABASE qimen_smoke_" with FAKE_SMOKE_DROP_FAIL=1 'run smoke'
rm -f "$STATE/smoke-db"; echo other_pw >"$STATE/realpw"
expect "root 密码对不上：说清楚，没有做" 1 "用参数里的 root 密码登录不了 MySQL" run smoke
rm -f "$STATE/realpw"

echo "== 内存上限（MEM_LIMIT_MB） =="
base_env; reset
expect "什么都没填：照旧按机器一半算，容器不设上限" 0 "按这台服务器内存（16384MB）的一半算，缓冲池 5120MB、最大连接数 512，容器不设内存上限" run check
expect "填了「内存上限」（没填「每个实例可用内存」）：按它算" 0 "按「内存上限（MB）」，缓冲池 1024MB、最大连接数 300，容器内存上限 2560MB" with MEM_LIMIT_MB=2048 'run check'
expect "填了「每个实例可用内存」：按它算内存，容器上限仍由「内存上限」管" 0 "按参数里填的，缓冲池 1024MB、最大连接数 300，容器内存上限 2560MB" with MEM_LIMIT_MB=4096 INSTANCE_MEM_MB=2048 'run check'
expect "填 0：不限制，照旧按一半算" 0 "按这台服务器内存（16384MB）的一半算" with MEM_LIMIT_MB=0 'run check'
expect "给得太小（MySQL 本身都不够）：拒绝并说明" 1 "至少要 512" with MEM_LIMIT_MB=300 'run check'
expect "不是数字：拒绝" 1 "「内存上限（MB）」要填数字" with MEM_LIMIT_MB=2g 'run check'
run render >/dev/null 2>&1
grep -q 'mem_limit' "$D/docker-compose.yml" && bad "没设上限时 compose 里不该有 mem_limit" || ok "没设上限：compose 里没有 mem_limit"
with MEM_LIMIT_MB=2048 'run render' >/dev/null 2>&1
grep -q '^    mem_limit: 2560m$' "$D/docker-compose.yml" && grep -q '^    memswap_limit: 2560m$' "$D/docker-compose.yml" && ok "设了上限：compose 里有 mem_limit 和 memswap_limit（每实例可用内存 × 1.25）" || bad "compose 里的内存上限不对：$(grep -n 'mem' "$D/docker-compose.yml")"
grep -q '^innodb_buffer_pool_size = 1024M$' "$D/conf/my.cnf" && ok "缓冲池按「内存上限」算（2048MB 的一半）" || bad "缓冲池没有按内存上限算"
if command -v ruby >/dev/null 2>&1; then ruby -ryaml -e 'YAML.load_file(ARGV[0])' "$D/docker-compose.yml" 2>/dev/null && ok "带上限的 compose 文件仍是合法的 YAML" || bad "带上限的 compose 不合法"; fi
: >"$D/.restart-needed"; up_ready
out=$(with MEM_LIMIT_MB=2048 'run render' 2>&1)
[ -e "$D/.restart-needed" ] && ok "换内存上限（compose 变了）：留「要重启」的标记" || bad "compose 变了却没说要重启"
printf '%s' "$out" | grep -q "docker-compose.yml 和原来的不一样" && ok "说清是 compose 变了、重启才生效" || bad "没有提示 compose 变了"
: >"$CALLS"
expect "换上限之后重启：compose 重建容器" 0 "MySQL 已重启并就绪" with MEM_LIMIT_MB=2048 'run restart'
grep -q "compose up -d --force-recreate" "$CALLS" && ok "重启时重建容器（新的内存上限才生效）" || bad "重启没有重建容器"
expect "参数没变再生成：不提重启" 0 "" with MEM_LIMIT_MB=2048 'run render'
expect "状态：带上容器内存（已用 / 上限）" 0 "容器内存（已用 / 上限）120.5MiB / 2560MiB（4.7%）" with MEM_LIMIT_MB=2048 'run status'
expect "docker stats 用不了：状态照常" 0 "8.4.6" with FAKE_STATS_FAIL=1 'run status'
out=$(with FAKE_STATS_FAIL=1 'run status' 2>&1)
printf '%s' "$out" | grep -q "容器内存" && bad "查不到内存还显示那一行" || ok "查不到内存就不显示那一行"

echo "== 修改账号密码（单节点）：业务账号和 root =="
NEWPW=New_Root_pw_98765
base_env; reset; up_ready; with_app
export APP_USER=app APP_DB=shop ACCOUNT=app NEW_PASSWORD=$NEWPW
out=$(run passwd 2>&1); rc=$?
check "改业务账号：成功" [ $rc = 0 ]
printf '%s' "$out" | grep -q "业务账号 app 的密码已改，并用新密码登进去验证过" && ok "说清改了什么、验证过" || bad "改密码的输出不对：$(printf '%s' "$out" | tail -3)"
[ "$(cat "$STATE/apppw")" = "$NEWPW" ] && ok "业务账号运行中的密码是新的" || bad "业务账号密码没改"
grep -qF "ALTER USER 'app'@'%' IDENTIFIED WITH mysql_native_password BY '$NEWPW';" "$STATE/sql-passwd" && ok "SQL：ALTER USER（已有的账号只改密码）" || bad "改业务账号的 SQL 不对"
grep -q 'GRANT' "$STATE/sql-passwd" && bad "账号已经在了还去重复授权" || ok "账号已经在了：不重复授权"
[ "$(cat "$STATE/sql-passwd")" = "ALTER USER 'app'@'%' IDENTIFIED WITH mysql_native_password BY '$NEWPW';" ] && ok "一次只发一条改密码的语句" || bad "发的语句不止一条"
grep -q "USER=app" "$CALLS" && ok "验证时用业务账号真登了一次" || bad "没有用业务账号登录验证"
if grep -q -e "$NEWPW" -e "$APW" "$CALLS"; then bad "密码出现在命令行上"; else ok "新旧密码都不在命令行上（SQL 走标准输入、密码经环境变量）"; fi
printf '%s' "$out" | grep -qF -e "$NEWPW" -e "$APW" && bad "输出里有密码" || ok "输出里没有密码"
# 部署里改了账号名（旧名字的账号还在，新名字的还不存在）：按原来的权限新建
base_env; reset; up_ready; with_app
out=$(with APP_USER=shop2 APP_DB=shop ACCOUNT=app NEW_PASSWORD=$NEWPW 'run passwd' 2>&1)
grep -qF "CREATE USER 'shop2'@'%' IDENTIFIED WITH mysql_native_password BY '$NEWPW';" "$STATE/sql-passwd" && grep -qF 'GRANT ALL PRIVILEGES ON `shop`.* TO '"'shop2'@'%';" "$STATE/sql-passwd" && ok "新名字的账号不存在：建它并授同一个库的权限" || bad "新建账号的 SQL 不对：$(cat "$STATE/sql-passwd")"
[ "$(cat "$STATE/app-user")" = shop2 ] && ok "新账号建好了" || bad "新账号没建"
printf '%s' "$out" | grep -q "原来还不存在（部署里改过账号名？）" && ok "说清新账号是新建的、旧账号没删" || bad "没有说清旧账号的事"
base_env; reset; up_ready; with_app
expect "账号允许的来源不包括本机：核对密码字段确实变了" 0 "只允许从 10.0.0.% 连过来，在本机试不了登录" with APP_USER=app APP_DB=shop APP_HOST=10.0.0.% ACCOUNT=app NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/apppw")" = "$NEWPW" ] && ok "密码确实改了" || bad "密码没改"
base_env; reset; up_ready; with_app
expect "改业务账号失败：如实报错，密码没变" 1 "原来的密码没变" with APP_USER=app APP_DB=shop FAKE_APP_ALTER_FAIL=1 ACCOUNT=app NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/apppw")" = "$APW" ] && ok "失败时密码还是原来的" || bad "失败时密码被改了"
base_env; reset; up_ready; with_app
expect "改完验证不过：把原来的密码改回去" 1 "已经改回原来的密码" with APP_USER=app APP_DB=shop FAKE_APP_LOGIN_BAD=1 ACCOUNT=app NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/apppw")" = "$APW" ] && ok "确实改回去了" || bad "没有改回去：$(cat "$STATE/apppw")"
base_env; reset; up_ready; with_app
expect "新建的账号验证不过：把刚建的删掉" 1 "已经删掉了刚建的账号" with APP_USER=shop2 APP_DB=shop FAKE_APP_LOGIN_BAD=1 ACCOUNT=app NEW_PASSWORD=$NEWPW 'run passwd'
[ ! -e "$STATE/app-user" ] && ok "刚建的账号删掉了" || bad "刚建的账号留下了"
base_env; reset; up_ready
expect "没配置业务账号：说清怎么办" 1 "没有配置业务账号" with ACCOUNT=app NEW_PASSWORD=$NEWPW 'run passwd'
base_env; reset; up_ready
expect "业务库是空的：不改" 1 "业务库" with APP_USER=app APP_DB= APP_PASSWORD=$APW ACCOUNT=app NEW_PASSWORD=$NEWPW 'run passwd'
# root
base_env; reset; up_ready
out=$(with ACCOUNT=root NEW_PASSWORD=$NEWPW 'run passwd' 2>&1); rc=$?
check "改 root：成功" [ $rc = 0 ]
[ "$(cat "$STATE/realpw")" = "$NEWPW" ] && ok "root 运行中的密码是新的" || bad "root 密码没改"
[ "$(cat "$D/secrets/root-password")" = "$NEWPW" ] && [ "$(perm "$D/secrets/root-password")" = 400 ] && ok "root 密码文件也换成了新的（还是 400、属主 999）" || bad "root 密码文件不对"
grep -q "SELECT 1;" "$STATE/sql" && grep -q "USER=root" "$CALLS" && ok "改完用新密码登进去验证过" || bad "没有验证"
grep -qF "ALTER USER 'root'@'localhost' IDENTIFIED WITH mysql_native_password BY '$NEWPW';" "$STATE/sql-passwd" && grep -qF "ALTER USER 'root'@'%' IDENTIFIED WITH mysql_native_password BY '$NEWPW';" "$STATE/sql-passwd" && ok "SQL：ALTER USER root@localhost 和 root@'%' 一起改" || bad "改 root 的 SQL 不对：$(cat "$STATE/sql-passwd")"
if grep -q -e "$NEWPW" -e "$PW" "$CALLS"; then bad "密码出现在命令行上"; else ok "新旧密码都不在命令行上"; fi
base_env; reset; up_ready
expect "改 root 失败：如实报错，密码没变" 1 "原来的密码没变" with FAKE_ROOT_ALTER_FAIL=1 ACCOUNT=root NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/realpw")" = "$PW" ] && ok "失败时 root 密码还是原来的" || bad "失败时 root 密码被改了"
[ "$(cat "$D/secrets/root-password")" = "$PW" ] && ok "失败时密码文件没动" || bad "失败时密码文件被改了"
base_env; reset; up_ready
expect "改完验证不过：改回原来的密码" 1 "已经改回原来的密码" with FAKE_LOGIN_FAIL_AFTER_ALTER=1 ACCOUNT=root NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/realpw")" = "$PW" ] && ok "确实改回去了" || bad "没有改回去：$(cat "$STATE/realpw")"
base_env; reset; up_ready
expect "改完验证不过又改不回：说清用新密码检查，别先改保存的" 1 "用新密码登进去看" with FAKE_ROOT_ALTER_LIES=1 ACCOUNT=root NEW_PASSWORD=$NEWPW 'run passwd'
base_env; reset
expect "容器不在：先安装" 1 "容器 mysql-3306 不存在" with ACCOUNT=root NEW_PASSWORD=$NEWPW 'run passwd'
base_env; reset; up_ready; echo other >"$STATE/realpw"
expect "用参数里的 root 密码登不了：说清原因，没有改" 1 "用参数里的 root 密码登录不了 MySQL" with ACCOUNT=root NEW_PASSWORD=$NEWPW 'run passwd'
base_env; reset; up_ready
expect "没有拿到新密码：不改" 1 "没有拿到新密码" with ACCOUNT=root NEW_PASSWORD= 'run passwd'
expect "新密码里有引号（会拼进 SQL）：不改" 1 "不能用的字符" with ACCOUNT=root "NEW_PASSWORD=a'b12345" 'run passwd'
expect "新密码太短：不改" 1 "至少 6 位" with ACCOUNT=root NEW_PASSWORD=abc 'run passwd'
expect "不认识的账号" 1 "不认识的账号" with ACCOUNT=nobody NEW_PASSWORD=$NEWPW 'run passwd'

echo "== 修改账号密码（单节点）：管理账号 =="
base_env; reset; up_ready; with_app; with_admin
out=$(with ACCOUNT=admin NEW_PASSWORD=$NEWPW 'run passwd' 2>&1); rc=$?
check "改管理账号：成功" [ $rc = 0 ]
printf '%s' "$out" | grep -q "管理账号 clusteradmin 的密码已改，并用新密码登进去验证过（能建库、管理所有库，来源 %）" && ok "说清改了什么、验证过" || bad "改管理账号的输出不对：$(printf '%s' "$out" | tail -3)"
[ "$(cat "$STATE/adminpw")" = "$NEWPW" ] && ok "管理账号运行中的密码是新的" || bad "管理账号密码没改"
[ "$(cat "$STATE/apppw")" = "$APW" ] && ok "业务账号的密码没动" || bad "改管理账号时业务账号被改了"
grep -qF "ALTER USER 'clusteradmin'@'%' IDENTIFIED WITH mysql_native_password BY '$NEWPW';" "$STATE/sql-passwd" && ok "SQL：ALTER USER 'clusteradmin'@'%'" || bad "改管理账号的 SQL 不对：$(cat "$STATE/sql-passwd")"
grep -q 'GRANT' "$STATE/sql-passwd" && bad "账号已经在了还去重复授权" || ok "账号已经在了：不重复授权"
grep -q "USER=clusteradmin" "$CALLS" && ok "验证时用管理账号真登了一次" || bad "没有用管理账号登录验证"
if grep -q -e "$NEWPW" -e "$ADMPW" "$CALLS"; then bad "密码出现在命令行上"; else ok "新旧密码都不在命令行上"; fi
printf '%s' "$out" | grep -qF -e "$NEWPW" -e "$ADMPW" && bad "输出里有密码" || ok "输出里没有密码"
base_env; reset; up_ready
out=$(with ACCOUNT=admin NEW_PASSWORD=$NEWPW 'run passwd' 2>&1)
grep -qF "CREATE USER 'clusteradmin'@'%' IDENTIFIED WITH mysql_native_password BY '$NEWPW';" "$STATE/sql-passwd" && grep -qF "GRANT ALL PRIVILEGES ON *.* TO 'clusteradmin'@'%' WITH GRANT OPTION;" "$STATE/sql-passwd" && ok "管理账号不存在：新建并授全部权限（能建库）" || bad "新建管理账号的 SQL 不对：$(cat "$STATE/sql-passwd")"
printf '%s' "$out" | grep -q "管理账号 clusteradmin 原来还不存在，已经新建" && ok "说清是新建的" || bad "没有说清新建：$out"
base_env; reset; up_ready
expect "管理账号不存在（没有业务账号的部署）：新建成功" 0 "管理账号 clusteradmin 原来还不存在，已经新建" with ACCOUNT=admin NEW_PASSWORD=$NEWPW 'run passwd'
base_env; reset; up_ready; with_admin
expect "管理账号允许的来源不包括本机：核对密码字段确实变了" 0 "只允许从 10.0.0.% 连过来，在本机试不了登录" with ACCOUNT=admin ADMIN_HOST=10.0.0.% NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/adminpw")" = "$NEWPW" ] && ok "密码确实改了" || bad "密码没改"
base_env; reset; up_ready; with_admin
expect "改管理账号失败：如实报错，密码没变" 1 "原来的密码没变" with FAKE_ADMIN_ALTER_FAIL=1 ACCOUNT=admin NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/adminpw")" = "$ADMPW" ] && ok "失败时密码还是原来的" || bad "失败时密码被改了"
base_env; reset; up_ready; with_admin
expect "改完验证不过：把原来的密码改回去" 1 "已经改回原来的密码" with FAKE_ADMIN_LOGIN_BAD=1 ACCOUNT=admin NEW_PASSWORD=$NEWPW 'run passwd'
[ "$(cat "$STATE/adminpw")" = "$ADMPW" ] && ok "确实改回去了" || bad "没有改回去：$(cat "$STATE/adminpw")"
base_env; reset; up_ready
expect "新建的管理账号验证不过：把刚建的删掉" 1 "已经删掉了刚建的账号" with FAKE_ADMIN_LOGIN_BAD=1 ACCOUNT=admin NEW_PASSWORD=$NEWPW 'run passwd'
[ ! -e "$STATE/adminpw" ] && ok "刚建的管理账号删掉了" || bad "刚建的管理账号留下了"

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
smk=$(awk '/^\[\[command\]\]/{on=0} /^id = "smoke"/{on=1} on && /^steps = /{print; exit}' "$T")
[ "$smk" = 'steps = ["d-smoke", "smoke"]' ] && ok "冒烟测试：一条命令，单节点和集群各走各的步骤" || bad "冒烟测试的步骤不对：$smk"

check "清单：有「内存上限（MB）」（默认 2048，最小 0，不限定部署方式）" /bin/bash -c 'awk "/^key = \"MEM_LIMIT_MB\"\$/ {f=1; next} f && /^\$/ {exit} f" "$1" | tr "\n" "|" | grep -q "label = \"内存上限（MB）\"|group = \"资源\"|type = \"int\"|default = \"2048\"|min = 0|"' _ "$T"
check "清单：单节点改密码一条命令（业务账号 / 管理账号 / root），第一步成功后保存新密码" /bin/bash -c 'b=$(awk "/^id = \"passwd\"\$/ && c++ == 1 {f=1} f && /^\\[\\[command\\]\\]/ {exit} f" "$1"); for l in "label = \"修改账号密码\"" "layouts = [\"single\"]" "steps = [\"d-passwd\"]" "danger = true" "[command.saves]" "param = \"NEW_PASSWORD\"" "by = \"ACCOUNT\"" "after = \"d-passwd\"" "app = \"APP_PASSWORD\"" "admin = \"CLUSTER_ADMIN_PASSWORD\"" "root = \"ROOT_PASSWORD\""; do printf "%s\n" "$b" | grep -qxF "$l" || { echo "缺 $l"; exit 1; }; done' _ "$T"
check "清单：集群改密码一条命令（业务账号 / 集群管理账号 / root），先改再各台核对" /bin/bash -c 'b=$(awk "/^id = \"passwd-cluster\"\$/ {f=1} f && /^\\[\\[command\\]\\]/ {exit} f" "$1"); for l in "label = \"修改账号密码\"" "layouts = [\"local\", \"cluster\"]" "steps = [\"passwd\", \"passwd-files\"]" "after = \"passwd\"" "app = \"APP_PASSWORD\"" "admin = \"CLUSTER_ADMIN_PASSWORD\"" "root = \"ROOT_PASSWORD\""; do printf "%s\n" "$b" | grep -qxF "$l" || { echo "缺 $l"; exit 1; }; done' _ "$T"
check "清单：改密码那一步给「业务账号」「管理账号」「root」三个选项" /bin/bash -c 'awk "/^id = \"passwd\"\$/ && c++ == 1 {f=1} f && /^\\[\\[command\\]\\]/ {exit} f" "$1" | grep -q "^options = \\[\"app\", \"admin\", \"root\"\\]$"' _ "$T"
check "清单：管理账号的三个参数在单节点下也出现（没有限定部署方式）" /bin/bash -c 'for k in CLUSTER_ADMIN_USER CLUSTER_ADMIN_PASSWORD ADMIN_HOST; do b=$(grep -A12 "^key = \"$k\"$" "$1" | sed "/^$/q"); if printf "%s\n" "$b" | grep -q "^layouts = "; then echo "$k 还限定着部署方式"; exit 1; fi; done' _ "$T"
check "清单：单节点连接信息里有管理账号（管理连接，账号 ${CLUSTER_ADMIN_USER}，密码 CLUSTER_ADMIN_PASSWORD）" /bin/bash -c 'b=$(grep -B5 -A10 "label = \"管理连接（建库等管理操作）\"" "$1"); printf "%s" "$b" | grep -q "layouts = \[\"single\"\]" && printf "%s" "$b" | grep -qF "user = \"\${CLUSTER_ADMIN_USER}\"" && printf "%s" "$b" | grep -qF "password = \"CLUSTER_ADMIN_PASSWORD\""' _ "$T"
for c in restart stop uninstall-legacy; do
  awk -v c="$c" '/^\[\[command\]\]/{on=0} $0 == "id = \"" c "\""{on=1} on && /^layouts = \["single"\]/{f=1} END{exit !f}' "$T" && ok "「${c}」只在单节点下有" || bad "「${c}」没有限定在单节点"
done

echo
if [ "$failn" -gt 0 ]; then echo "有 ${failn} 项没通过（通过 ${pass} 项）"; exit 1; fi
echo "全部通过：${pass} 项"
