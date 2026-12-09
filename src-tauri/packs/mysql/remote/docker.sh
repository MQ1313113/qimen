#!/usr/bin/env bash
# MySQL 单节点（部署方式 single）：Docker 里的一个 MySQL 实例。由 Qimen 的部署引擎经 SSH 标准输入送到服务器上以 root 执行。
# 用法：docker.sh <动作>      动作见文件末尾
#
# 和集群（agent.sh：官方二进制包 + systemd + 组复制 + Router）是两套做法：这里没有组复制、没有 Router，
# 应用直接连「服务器地址:端口」。东西都在 <数据目录>/docker-<端口>/ 下：
#   docker-compose.yml   conf/my.cnf   secrets/root-password（只在第一次初始化时用）   data/   .images/
# 容器名 mysql-<端口>；用宿主机的网络（和别的包一样），所以端口就是 my.cnf 里的 port。
set -euo pipefail

H=$(hostname 2>/dev/null || echo node)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
action=${1:-}
[ -n "$action" ] || die "用法：docker.sh <动作>"
if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then die "需要 root 权限"; fi

: "${MYSQL_IMAGE:=mysql:8.4}" "${MYSQL_PORT:=3306}" "${DATA_ROOT:=/data/mysql}" "${ROOT_PASSWORD:=}"
: "${APP_USER:=}" "${APP_DB:=}" "${APP_PASSWORD:=}" "${APP_HOST:=%}"
: "${LOWER_CASE_TABLE_NAMES:=0}" "${DEFAULT_TIME_ZONE:=}" "${CHARACTER_SET:=utf8mb4}" "${COLLATION:=utf8mb4_0900_ai_ci}"
: "${TRANSACTION_ISOLATION:=READ-COMMITTED}" "${BINLOG_EXPIRE_DAYS:=7}" "${INSTANCE_MEM_MB:=}" "${DISK_TYPE:=}" "${MAX_CONNECTIONS:=}"
: "${MYCNF_EXTRA:=}" "${FIREWALL_ACTION:=open}" "${IMAGE_TAR:=}" "${PURGE:=false}" "${QIMEN_NODE_HOST:=}"

is_uint() { case "$1" in '' | *[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes | y | true | 1) return 0 ;; esac; return 1; }
clamp() { local v=$1; if [ "$v" -lt "$2" ]; then v=$2; fi; if [ "$v" -gt "$3" ]; then v=$3; fi; echo "$v"; }

# 这些值会拼进路径、compose 文件和 SQL：表单已经校验过，这里再拦一遍
is_uint "$MYSQL_PORT" || die "端口不对：${MYSQL_PORT}"
if [ "$MYSQL_PORT" -lt 1 ] || [ "$MYSQL_PORT" -gt 65535 ]; then die "端口不对：${MYSQL_PORT}"; fi
case "$DATA_ROOT" in /*) ;; *) die "数据目录必须是绝对路径：${DATA_ROOT}" ;; esac
case "$DATA_ROOT" in *[!A-Za-z0-9._/-]* | *//* | */../* | */..) [ -n "${QIMEN_ALLOW_NONROOT:-}" ] || die "数据目录里有不认的字符：${DATA_ROOT}" ;; esac
case "$MYSQL_IMAGE" in '' | *[!A-Za-z0-9._/:@-]*) die "镜像名不对：${MYSQL_IMAGE}" ;; esac
safe_word() { case "$2" in *[!A-Za-z0-9_]*) die "$1 只能含字母、数字和下划线" ;; esac; }
safe_word "业务账号" "$APP_USER"
safe_word "业务库" "$APP_DB"
case "$APP_HOST" in '' | *[!A-Za-z0-9.%_:-]*) die "「业务账号允许的来源」写法不对：${APP_HOST}" ;; esac
safe_password() { case "$2" in *[!A-Za-z0-9_@#%^*+=.,:~!-]*) die "$1 里有不能用的字符（只能含字母、数字和 _@#%^*+=.,:~!-）" ;; esac; }
safe_password "root 密码" "$ROOT_PASSWORD"
safe_password "业务账号密码" "$APP_PASSWORD"
if [ -n "$APP_USER" ] && [ -z "$APP_DB" ]; then die "填了业务账号就要填业务库"; fi
if [ -z "$APP_USER" ] && [ -n "$APP_DB" ]; then die "填了业务库就要填业务账号"; fi

D="${DATA_ROOT%/}/docker-$MYSQL_PORT"
C="mysql-$MYSQL_PORT"
WAIT_SECS=${QIMEN_WAIT_SECS:-300}   # 只给离线测试用：等容器健康最多等多久

# ---------------- 小工具 ----------------
# 容器在不在 / 在不在运行：一律看退出码，不看输出（新版 Docker 查不到容器时会往标准输出打一个空行）
container_exists() { docker inspect "$C" >/dev/null 2>&1; }
container_health() {
  local out
  if out=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$C" 2>/dev/null); then
    printf '%s' "$out" | tr -d '[:space:]'
  else
    echo absent
  fi
}
# 容器起不来时它最后说了什么（一行）：优先挑报错的
container_said() {
  local out said
  out=$(docker logs --tail 80 "$C" 2>&1) || return 0
  said=$(printf '%s\n' "$out" | grep -e '\[ERROR\]' -e 'ERROR' -e 'error' -e 'denied' -e 'cannot' -e 'Cannot' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  if [ -z "$said" ]; then
    said=$(printf '%s\n' "$out" | grep -v '^[[:space:]]*$' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  fi
  if [ -n "$said" ]; then printf '%s' "；它最后的输出：${said}"; fi
  return 0
}
container_restarts() {
  local n
  n=$(docker inspect -f '{{.RestartCount}}' "$C" 2>/dev/null | tr -d '[:space:]') || n=0
  is_uint "$n" || n=0
  echo "$n"
}
wait_healthy() {
  local i=0 st
  while :; do
    st=$(container_health)
    case "$st" in
      healthy) return 0 ;;
      absent) die "容器 ${C} 没有创建出来" ;;
      exited | dead) die "容器 ${C} 启动后退出了$(container_said)" ;;
    esac
    if [ "$(container_restarts)" -ge 3 ]; then die "容器 ${C} 一启动就退出、已经自己重启了 $(container_restarts) 次$(container_said)"; fi
    if [ "$i" -ge "$WAIT_SECS" ]; then die "等了 ${WAIT_SECS} 秒，MySQL 还没有就绪（容器 ${C} 状态 ${st}）$(container_said)"; fi
    sleep "${QIMEN_WAIT_STEP:-3}"
    i=$((i + ${QIMEN_WAIT_STEP:-3}))
  done
}
# 以 root 在容器里执行 SQL（SQL 从标准输入来）。密码经环境变量传进容器，不出现在任何命令行上
sql() { MYSQL_PWD="$ROOT_PASSWORD" docker exec -i -e MYSQL_PWD "$C" mysql -uroot --protocol=socket -N -B "$@"; }
need_docker() {
  command -v docker >/dev/null 2>&1 || die "这台服务器还没有装 Docker。先在「服务器准备」里点「安装 Docker」（不能上网的服务器可以选离线安装包）"
  docker info >/dev/null 2>&1 || die "Docker 没有在运行（docker info 失败）。先启动它：systemctl start docker"
  docker compose version >/dev/null 2>&1 || die "这台服务器的 Docker 没有 Compose 插件（docker compose 用不了）。在「服务器准备」里重新点一次「安装 Docker」会补上"
}
port_holder() {
  # 输出占着端口的进程名；没人占就什么都不输出
  local out
  command -v ss >/dev/null 2>&1 || return 0
  out=$(ss -ltnp 2>/dev/null) || return 0
  printf '%s\n' "$out" | awk -v p="$MYSQL_PORT" '{ n = split($4, a, ":"); if (a[n] == p) { who = "别的程序"; if (match($0, /\(\("[^"]+"/)) who = substr($0, RSTART + 3, RLENGTH - 4); print who; exit } }' || true
}

# ---------------- 配置 ----------------
hw() {
  if [ -n "${QIMEN_ASSUME_MEM_MB:-}" ]; then HW_MEM=$QIMEN_ASSUME_MEM_MB; else HW_MEM=$(awk '/^MemTotal:/{print int($2 / 1024)}' /proc/meminfo 2>/dev/null || echo 4096); fi
  is_uint "$HW_MEM" || HW_MEM=4096
}
tuning() {
  local ratio bp chunk
  hw
  if [ -n "$INSTANCE_MEM_MB" ]; then
    is_uint "$INSTANCE_MEM_MB" || die "「每个实例可用内存」要填数字（MB）"
    T_MEM=$INSTANCE_MEM_MB; T_MEM_HOW="按参数里填的"
  else
    # 单节点通常和别的服务挤在一台机器上：没填就只按一半内存算
    T_MEM=$((HW_MEM / 2)); T_MEM_HOW="没填「每个实例可用内存」，按这台服务器内存（${HW_MEM}MB）的一半算"
  fi
  if [ "$T_MEM" -lt 512 ]; then T_MEM=512; fi
  if [ "$T_MEM" -lt 4096 ]; then ratio=50; elif [ "$T_MEM" -lt 16384 ]; then ratio=65; else ratio=75; fi
  bp=$((T_MEM * ratio / 100))
  T_BP_INST=$(clamp $((bp / 1024)) 1 16)
  chunk=$((128 * T_BP_INST))
  T_BP=$((bp / chunk * chunk))
  if [ "$T_BP" -lt 128 ]; then T_BP=128; fi
  T_REDO=$(clamp $((T_BP / 4)) 256 16384)
  if [ -n "$MAX_CONNECTIONS" ]; then
    is_uint "$MAX_CONNECTIONS" || die "「最大连接数」要填数字"
    T_CONN=$MAX_CONNECTIONS
  else
    T_CONN=$(clamp $((T_MEM / 16)) 300 8000)
  fi
  case "$DISK_TYPE" in
    nvme) T_IO=10000 T_IO_MAX=20000 T_NEIGHBORS=0 ;;
    hdd) T_IO=400 T_IO_MAX=2000 T_NEIGHBORS=1 ;;
    *) T_IO=4000 T_IO_MAX=8000 T_NEIGHBORS=0 ;;
  esac
  is_uint "$BINLOG_EXPIRE_DAYS" || die "「binlog 保留天数」要填数字"
}
render_mycnf() {
  cat <<EOF
# 由 Qimen 生成（MySQL 单节点，Docker）。不要直接改这个文件：改部署的参数，点「重新计算配置」，再点「重启」
[mysqld]
port = $MYSQL_PORT
mysqlx = OFF
character_set_server = $CHARACTER_SET
collation_server = $COLLATION
lower_case_table_names = $LOWER_CASE_TABLE_NAMES
transaction_isolation = $TRANSACTION_ISOLATION
EOF
  if [ -n "$DEFAULT_TIME_ZONE" ]; then echo "default_time_zone = '$DEFAULT_TIME_ZONE'"; fi
  cat <<EOF
max_connections = $T_CONN
binlog_expire_logs_seconds = $((BINLOG_EXPIRE_DAYS * 86400))
innodb_buffer_pool_size = ${T_BP}M
innodb_buffer_pool_instances = $T_BP_INST
innodb_redo_log_capacity = ${T_REDO}M
innodb_io_capacity = $T_IO
innodb_io_capacity_max = $T_IO_MAX
innodb_flush_neighbors = $T_NEIGHBORS
slow_query_log = ON
long_query_time = 1
EOF
  if [ -n "$MYCNF_EXTRA" ]; then
    echo "# ---- 参数里「追加到 my.cnf 的参数」（写在后面的盖过前面的） ----"
    printf '%s\n' "$MYCNF_EXTRA"
  fi
  printf '\n[client]\nport = %s\n' "$MYSQL_PORT"
}
render_compose() {
  cat <<EOF
# 由 Qimen 生成（MySQL 单节点）。改镜像、端口请改部署的参数后再点「安装」
name: $C

services:
  mysql:
    image: "$MYSQL_IMAGE"
    container_name: $C
    network_mode: host
    restart: always
    environment:
      MYSQL_ROOT_PASSWORD_FILE: /run/qimen/root-password
      MYSQL_ROOT_HOST: localhost
    volumes:
      - ./conf:/etc/mysql/conf.d:ro
      - ./secrets:/run/qimen:ro
      - ./data:/var/lib/mysql
    ulimits:
      nofile: { soft: 65535, hard: 65535 }
    stop_grace_period: 3m
    logging:
      driver: json-file
      options: { max-size: "100m", max-file: "5" }
    healthcheck:
      test: ["CMD-SHELL", "mysqladmin ping -h 127.0.0.1 -P $MYSQL_PORT --silent"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 120s
EOF
}
# 镜像里 mysql 用户的编号（官方镜像是 999）：密码文件要它读得了、别人读不了
own_secret() { chown 999:999 "$@" 2>/dev/null || [ -n "${QIMEN_ALLOW_NONROOT:-}" ] || die "改不了 $* 的属主"; }

# ---------------- 动作 ----------------
act_check() {
  [ -n "$ROOT_PASSWORD" ] || die "缺少 root 密码"
  if [ -n "$APP_USER" ] && [ -z "$APP_PASSWORD" ]; then die "缺少业务账号密码"; fi
  need_docker
  tuning
  if container_exists; then
    log "容器 ${C} 已经在这台服务器上了（状态 $(container_health)）：接着做，不会重新初始化数据"
  else
    local who
    who=$(port_holder)
    if [ -n "$who" ]; then
      case "$who" in
        mysqld | mariadbd) die "端口 ${MYSQL_PORT} 被这台服务器上另一个不在 Docker 里的 MySQL 占着（进程 ${who}）。如果它是以前用安装包装的那一套、已经不要了：点「卸载旧的安装包版」把它卸掉再装；还要留着它：把这个部署的端口改成别的" ;;
        *) die "端口 ${MYSQL_PORT} 已经被占用（${who}）。换一个端口，或者先停掉占着它的程序" ;;
      esac
    fi
    if [ -d "$D/data" ] && [ -n "$(ls -A "$D/data" 2>/dev/null)" ]; then
      log "数据目录 ${D}/data 里已经有数据：会接着用它，不重新初始化（root 密码以当时设的为准）"
    fi
  fi
  log "检查通过：Docker 可用，端口 ${MYSQL_PORT}，数据放在 ${D}；${T_MEM_HOW}，缓冲池 ${T_BP}MB、最大连接数 ${T_CONN}"
}

act_prepare() {
  mkdir -p "$D/conf" "$D/secrets" "$D/data" "$D/.images"
  chmod 755 "$D" "$D/conf"
  chmod 700 "$D/secrets" "$D/.images"
  own_secret "$D/secrets"
  if [ "$FIREWALL_ACTION" != open ]; then log "防火墙：按参数不动"; return 0; fi
  local out
  if command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd -q --permanent --add-port="$MYSQL_PORT/tcp" || die "firewalld 放行端口 ${MYSQL_PORT} 失败"
    firewall-cmd -q --reload || die "firewalld 重新加载失败"
    log "firewalld 已放行端口 ${MYSQL_PORT}"
  elif command -v ufw >/dev/null 2>&1 && out=$(ufw status 2>/dev/null) && case "$out" in *"Status: active"*) true ;; *) false ;; esac; then
    ufw allow "$MYSQL_PORT/tcp" >/dev/null || die "ufw 放行端口 ${MYSQL_PORT} 失败"
    log "ufw 已放行端口 ${MYSQL_PORT}"
  else
    log "没有发现在运行的 firewalld / ufw，防火墙没有动"
  fi
}

act_render() {
  local tmp changed=0
  tuning
  mkdir -p "$D/conf" "$D/secrets"
  chmod 755 "$D" "$D/conf"; chmod 700 "$D/secrets"
  tmp="$D/conf/.my.cnf.new"
  render_mycnf >"$tmp"
  chmod 644 "$tmp"
  if [ -f "$D/conf/my.cnf" ]; then
    if cmp -s "$tmp" "$D/conf/my.cnf"; then rm -f "$tmp"; else changed=1; cp -p "$D/conf/my.cnf" "$D/my.cnf.qimen-prev"; mv -f "$tmp" "$D/conf/my.cnf"; fi
  else
    mv -f "$tmp" "$D/conf/my.cnf"
  fi
  render_compose >"$D/docker-compose.yml"
  chmod 644 "$D/docker-compose.yml"
  if [ -n "$ROOT_PASSWORD" ]; then
    ( umask 077; printf '%s\n' "$ROOT_PASSWORD" >"$D/secrets/.root-password.new" )
    chmod 400 "$D/secrets/.root-password.new"
    own_secret "$D/secrets" "$D/secrets/.root-password.new"
    mv -f "$D/secrets/.root-password.new" "$D/secrets/root-password"
  fi
  log "配置已生成到 ${D}（${T_MEM_HOW}：缓冲池 ${T_BP}MB、redo ${T_REDO}MB、最大连接数 ${T_CONN}）"
  if [ "$changed" = 1 ]; then
    : >"$D/.restart-needed"
    log "my.cnf 和原来的不一样（原来的留在 ${D}/my.cnf.qimen-prev）：点「重启」之后才生效"
  fi
}

act_pull() {
  need_docker
  if [ -z "$IMAGE_TAR" ]; then
    if docker image inspect "$MYSQL_IMAGE" >/dev/null 2>&1; then log "镜像 ${MYSQL_IMAGE} 本机已经有了"; return 0; fi
    log "拉取镜像 ${MYSQL_IMAGE}..."
    docker pull -q "$MYSQL_IMAGE" >/dev/null || die "拉取镜像 ${MYSQL_IMAGE} 失败。两条出路：① 这台服务器能连镜像加速站的话，在「服务器准备」的「安装 Docker」里填镜像加速地址；② 在能上网的机器上 docker pull ${MYSQL_IMAGE} && docker save ${MYSQL_IMAGE} -o mysql.tar，在这个部署的「离线镜像包」里选它"
    log "镜像已拉取"
    return 0
  fi
  case "$IMAGE_TAR" in */* | .* | -*) die "离线镜像包的文件名不对：${IMAGE_TAR}" ;; esac
  if docker image inspect "$MYSQL_IMAGE" >/dev/null 2>&1; then log "镜像 ${MYSQL_IMAGE} 本机已经有了，不用导入"; return 0; fi
  [ -f "$D/.images/$IMAGE_TAR" ] || die "离线镜像包没有传到这台服务器：${D}/.images/${IMAGE_TAR}"
  log "从离线镜像包 ${IMAGE_TAR} 导入..."
  docker load -i "$D/.images/$IMAGE_TAR" >/dev/null || die "导入离线镜像包失败：${D}/.images/${IMAGE_TAR}"
  docker image inspect "$MYSQL_IMAGE" >/dev/null 2>&1 || die "离线镜像包里没有 ${MYSQL_IMAGE}（镜像名和版本要和参数里写的一模一样）"
  log "镜像已从离线镜像包导入"
}

act_up() {
  need_docker
  [ -f "$D/docker-compose.yml" ] || die "还没有生成配置（${D}/docker-compose.yml 不在）"
  local first=1
  if [ -n "$(ls -A "$D/data" 2>/dev/null)" ]; then first=0; fi
  ( cd "$D" && docker compose up -d ) || die "启动容器失败（docker compose up）"
  if [ "$first" = 1 ]; then log "第一次启动：正在初始化数据目录，要等一会儿..."; fi
  wait_healthy
  log "MySQL 已就绪（容器 ${C}，端口 ${MYSQL_PORT}）"
}

act_accounts() {
  need_docker
  [ -n "$ROOT_PASSWORD" ] || die "缺少 root 密码"
  local out
  if ! out=$(echo "SELECT VERSION();" | sql 2>&1); then
    case "$out" in
      *"Access denied"*) die "用参数里的 root 密码登录不了 MySQL。多半是数据目录 ${D}/data 是以前留下的、当时的 root 密码和现在的不一样：要么把参数里的 root 密码改回当时的，要么（数据不要了）点「卸载」并勾「同时删除数据」再重新安装" ;;
      *) die "连不上容器里的 MySQL：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')" ;;
    esac
  fi
  log "MySQL 版本 ${out}"
  if [ -z "$APP_USER" ]; then log "没有填业务账号：不创建业务库和账号（root 只能在这台服务器上登录）"; return 0; fi
  [ -n "$APP_PASSWORD" ] || die "缺少业务账号密码"
  sql <<EOF || die "创建业务库和账号失败"
CREATE DATABASE IF NOT EXISTS \`$APP_DB\`;
CREATE USER IF NOT EXISTS '$APP_USER'@'$APP_HOST' IDENTIFIED BY '$APP_PASSWORD';
ALTER USER '$APP_USER'@'$APP_HOST' IDENTIFIED BY '$APP_PASSWORD';
GRANT ALL PRIVILEGES ON \`$APP_DB\`.* TO '$APP_USER'@'$APP_HOST';
EOF
  log "业务库 ${APP_DB}、业务账号 ${APP_USER}（来源 ${APP_HOST}）已就绪，密码和这个部署里保存的一致"
}

act_status() {
  need_docker
  echo "== ${QIMEN_NODE_HOST:-$H}：MySQL 单节点（Docker）=="
  if ! container_exists; then echo "  容器 ${C} 不存在（还没有安装，或者已经卸载）"; return 0; fi
  docker ps -a --filter "name=^${C}\$" --format '  {{.Names}}：{{.Status}}（镜像 {{.Image}}）' 2>/dev/null || true
  local st out
  st=$(container_health)
  if [ "$st" != healthy ]; then
    echo "  状态 ${st}，已经自己重启了 $(container_restarts) 次$(container_said)"
    echo "  —— 最后 30 行输出 ——"
    docker logs --tail 30 "$C" 2>&1 | cut -c1-400 | sed 's/^/    /' || true
    return 0
  fi
  if out=$(echo "SELECT CONCAT('版本 ', VERSION(), '；已运行 ', (SELECT VARIABLE_VALUE FROM performance_schema.global_status WHERE VARIABLE_NAME='Uptime'), ' 秒；当前连接 ', (SELECT VARIABLE_VALUE FROM performance_schema.global_status WHERE VARIABLE_NAME='Threads_connected'), ' / 上限 ', @@max_connections, '；缓冲池 ', ROUND(@@innodb_buffer_pool_size/1048576), 'MB');" | sql 2>&1); then
    echo "  ${out}"
  else
    echo "  查不出运行情况（用参数里的 root 密码登录不了？）：$(printf '%s' "$out" | tail -n 1)"
  fi
  out=$(du -sh "$D/data" 2>/dev/null | awk '{print $1}') || out=""
  echo "  数据目录 ${D}/data${out:+（${out}）}"
  if [ -e "$D/.restart-needed" ]; then echo "  配置改过、还没有重启：点「重启」之后才生效"; fi
}

act_access() {
  cat <<EOF
  应用连接                     ${QIMEN_NODE_HOST:-<服务器地址>} 端口 ${MYSQL_PORT}
EOF
  if [ -n "$APP_USER" ]; then
    echo "  业务账号                     ${APP_USER} → 库 ${APP_DB}（密码在 Qimen 的部署页面上复制）"
  else
    echo "  业务账号                     还没有（在部署的参数里填「业务账号」「业务库」，再点一次「安装」）"
  fi
  cat <<EOF
  root                         只能在这台服务器上登录（密码在部署页面上复制）：docker exec -it ${C} mysql -uroot -p
  数据和配置                   ${D}
EOF
}

act_restart() {
  need_docker
  [ -f "$D/docker-compose.yml" ] || die "这台服务器上没有这个部署的 MySQL（${D}/docker-compose.yml 不在）：先点「安装」"
  ( cd "$D" && docker compose up -d --force-recreate ) || die "重启失败（docker compose up）"
  wait_healthy
  rm -f "$D/.restart-needed"
  log "MySQL 已重启并就绪"
}

act_stop() {
  need_docker
  if ! container_exists; then log "容器 ${C} 不存在，不用停"; return 0; fi
  docker stop -t 180 "$C" >/dev/null || die "停止容器 ${C} 失败"
  log "MySQL 已停止（数据都在；点「安装」或「重启」再启动）"
}

act_uninstall() {
  need_docker
  if [ -f "$D/docker-compose.yml" ]; then
    ( cd "$D" && docker compose down -t 180 ) || die "停止并移除容器失败（docker compose down）"
  elif container_exists; then
    docker rm -f "$C" >/dev/null || die "移除容器 ${C} 失败"
  fi
  if container_exists; then die "容器 ${C} 还在，没有卸载干净"; fi
  if is_yes "$PURGE"; then
    case "$D" in */docker-[0-9]*) ;; *) die "目录不对，不删：${D}" ;; esac
    rm -rf "$D"
    log "已卸载，数据和配置（${D}）已删除"
  else
    log "已卸载（容器已移除）。数据和配置留在 ${D}：再点「安装」会接着用它"
  fi
}

case "$action" in
  check) act_check ;;          # 只读：参数、Docker、端口
  prepare) act_prepare ;;      # 建目录、放行端口
  render) act_render ;;        # 生成 my.cnf、docker-compose.yml、root 密码文件
  pull) act_pull ;;            # 准备镜像（在线拉取 / 离线镜像包）
  up) act_up ;;                # 启动并等就绪
  accounts) act_accounts ;;    # 业务库和账号
  status) act_status ;;
  access) act_access ;;
  restart) act_restart ;;
  stop) act_stop ;;
  uninstall) act_uninstall ;;
  *) die "未知动作：${action}" ;;
esac
