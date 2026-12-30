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
: "${CLUSTER_ADMIN_USER:=clusteradmin}" "${CLUSTER_ADMIN_PASSWORD:=}" "${ADMIN_HOST:=%}" "${ROOT_HOST:=%}"
: "${LOWER_CASE_TABLE_NAMES:=0}" "${DEFAULT_TIME_ZONE:=}" "${CHARACTER_SET:=utf8mb4}" "${COLLATION:=utf8mb4_0900_ai_ci}"
: "${TRANSACTION_ISOLATION:=READ-COMMITTED}" "${BINLOG_EXPIRE_DAYS:=7}" "${INSTANCE_MEM_MB:=}" "${MEM_LIMIT_MB:=}" "${DISK_TYPE:=}" "${MAX_CONNECTIONS:=}"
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
[ -n "$CLUSTER_ADMIN_USER" ] || die "管理账号不能为空"
safe_word "管理账号" "$CLUSTER_ADMIN_USER"
case "$ADMIN_HOST" in '' | *[!A-Za-z0-9.%_:-]*) die "「管理账号允许的来源」写法不对：${ADMIN_HOST}" ;; esac
safe_password "管理账号密码" "$CLUSTER_ADMIN_PASSWORD"
case "$ROOT_HOST" in '' | *[!A-Za-z0-9.%_:-]*) die "「root 允许的来源」写法不对：${ROOT_HOST}" ;; esac
if [ -n "$APP_USER" ] && [ "$APP_USER" = "$CLUSTER_ADMIN_USER" ]; then die "「管理账号」和「业务账号」不能同名（都是 ${APP_USER}）"; fi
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
  # 输出占着端口的进程名；没人占就什么都不输出。进程在别的容器里时输出「容器 <名字>」
  local out line pid pn cid cname
  command -v ss >/dev/null 2>&1 || return 0
  out=$(ss -ltnp 2>/dev/null) || return 0
  line=$(printf '%s\n' "$out" | awk -v p="$MYSQL_PORT" '{ n = split($4, a, ":"); if (a[n] == p) { print; exit } }') || line=""
  [ -n "$line" ] || return 0
  pid=$(printf '%s\n' "$line" | grep -o 'pid=[0-9]*' | head -n 1 | cut -d= -f2) || pid=""
  pn=$(printf '%s\n' "$line" | grep -o 'users:(("[^"]*' | head -n 1 | sed 's/users:(("//') || pn=""
  if [ -n "$pid" ]; then
    cid=$(grep -oE '[0-9a-f]{64}' "/proc/${pid}/cgroup" 2>/dev/null | head -n 1) || cid=""
    if [ -n "$cid" ]; then
      cname=$(docker ps --no-trunc --format '{{.ID}} {{.Names}}' 2>/dev/null | awk -v id="$cid" '$1 == id { print $2; exit }') || cname=""
      echo "容器 ${cname:-${cid:0:12}}"
      return 0
    fi
  fi
  if [ "$pn" = docker-proxy ]; then
    cname=$(docker ps --no-trunc --format '{{.Names}} {{.Ports}}' 2>/dev/null | awk -v p=":${MYSQL_PORT}->" 'index($0, p) { print $1; exit }') || cname=""
    if [ -n "$cname" ]; then echo "容器 ${cname}"; return 0; fi
  fi
  printf '%s\n' "$line" | awk '{ who = "别的程序"; if (match($0, /\(\("[^"]+"/)) who = substr($0, RSTART + 3, RLENGTH - 4); print who }' || true
}
# 容器是不是这套部署建的（compose 的项目目录就是 $D）
container_ours() {
  local d
  d=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$C" 2>/dev/null) || return 1
  d=$(printf '%s' "$d" | tr -d '[:space:]')
  [ -n "$d" ] && [ "${d%/}" = "${D%/}" ]
}

# ---------------- 配置 ----------------
hw() {
  if [ -n "${QIMEN_ASSUME_MEM_MB:-}" ]; then HW_MEM=$QIMEN_ASSUME_MEM_MB; else HW_MEM=$(awk '/^MemTotal:/{print int($2 / 1024)}' /proc/meminfo 2>/dev/null || echo 4096); fi
  is_uint "$HW_MEM" || HW_MEM=4096
}
tuning() {
  local ratio bp chunk
  hw
  # 「内存上限（MB）」（Qimen 新加的）：没填或 0 = 不限制，和原来完全一样（按机器算、容器不设上限）
  local capped=0
  if [ -n "$MEM_LIMIT_MB" ]; then
    is_uint "$MEM_LIMIT_MB" || die "「内存上限（MB）」要填数字"
    if [ "$MEM_LIMIT_MB" -gt 0 ]; then
      if [ "$MEM_LIMIT_MB" -lt 512 ]; then die "「内存上限（MB）」至少要 512（MySQL 本身就要这么多内存）；要是不限制就填 0"; fi
      capped=1
    fi
  fi
  if [ -n "$INSTANCE_MEM_MB" ]; then
    is_uint "$INSTANCE_MEM_MB" || die "「每个实例可用内存」要填数字（MB）"
    T_MEM=$INSTANCE_MEM_MB; T_MEM_HOW="按参数里填的"
  elif [ "$capped" = 1 ]; then
    # 没单独填「每个实例可用内存」时，「内存上限（MB）」就是每实例可用内存
    T_MEM=$MEM_LIMIT_MB; T_MEM_HOW="按「内存上限（MB）」"
  else
    # 单节点通常和别的服务挤在一台机器上：没填就只按一半内存算
    T_MEM=$((HW_MEM / 2)); T_MEM_HOW="没填「每个实例可用内存」，按这台服务器内存（${HW_MEM}MB）的一半算"
  fi
  if [ "$T_MEM" -lt 512 ]; then T_MEM=512; fi
  # 容器的硬上限 = 每实例可用内存 × 1.25（缓冲池之外还有连接缓冲、临时表）：超了会被系统杀掉重启，不会拖垮整台机器。
  # 只在设了「内存上限（MB）」时才有；0 = 不设上限
  T_MEM_CAP=0; T_CAP_SAID="容器不设内存上限"
  if [ "$capped" = 1 ]; then T_MEM_CAP=$((T_MEM * 125 / 100)); T_CAP_SAID="容器内存上限 ${T_MEM_CAP}MB"; fi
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
# 打开老的认证方式 mysql_native_password：老驱动（如 Connector/J 用 useSSL=false）不用 allowPublicKeyRetrieval 也能连。
# 8.4 默认关着、8.0 本来就有；loose- 前缀让不认这一项的版本（9.x 已删掉这个插件）只打警告、照常启动
loose-mysql_native_password = ON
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
EOF
  if [ "${T_MEM_CAP:-0}" -gt 0 ]; then
    echo "    # 内存硬上限（每实例可用内存 × 1.25）：容器真超了会被系统杀掉重启，不会拖垮整台机器"
    echo "    mem_limit: ${T_MEM_CAP}m"
    echo "    memswap_limit: ${T_MEM_CAP}m"
  fi
  cat <<EOF
    environment:
      MYSQL_ROOT_PASSWORD_FILE: /run/qimen/root-password
      MYSQL_ROOT_HOST: "$ROOT_HOST"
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
  [ -n "$CLUSTER_ADMIN_PASSWORD" ] || die "缺少管理账号密码"
  if [ -n "$APP_USER" ] && [ -z "$APP_PASSWORD" ]; then die "缺少业务账号密码"; fi
  need_docker
  tuning
  if container_exists; then
    container_ours || die "这台服务器上已经有一个叫 ${C} 的容器（状态 $(container_health)），不是这套部署创建的：会挡住安装。请先把它删掉（docker rm -f ${C}），或者把这个部署的端口改成别的"
    log "容器 ${C} 已经在这台服务器上了（状态 $(container_health)）：接着做，不会重新初始化数据"
  else
    local who
    who=$(port_holder)
    if [ -n "$who" ]; then
      case "$who" in
        容器\ *) die "端口 ${MYSQL_PORT} 已经被这台服务器上的${who} 占着（不是这套部署的）。换一个端口，或者先停掉那个容器" ;;
        mysqld | mariadbd) die "端口 ${MYSQL_PORT} 被这台服务器上另一个不在 Docker 里的 MySQL 占着（进程 ${who}）。如果它是以前用安装包装的那一套、已经不要了：点「卸载旧的安装包版」把它卸掉再装；还要留着它：把这个部署的端口改成别的" ;;
        *) die "端口 ${MYSQL_PORT} 已经被占用（${who}）。换一个端口，或者先停掉占着它的程序" ;;
      esac
    fi
    # 目标机器可能不是新机器：$D 里有别的东西、又没有这套部署的痕迹，就拦住
    if [ -d "$D" ]; then
      local e foreign=""
      if [ ! -e "$D/docker-compose.yml" ] && [ ! -d "$D/conf" ] && [ ! -d "$D/secrets" ]; then
        while IFS= read -r e; do
          [ -n "$e" ] || continue
          case "$e" in lost+found | data | .images) ;; *) foreign="${foreign:+$foreign }$e" ;; esac
        done <<EOF
$(ls -A "$D" 2>/dev/null | head -n 5 || true)
EOF
      fi
      [ -z "$foreign" ] || die "目录 ${D} 里已经有别的东西（${foreign}），不是这套部署放的。请换一个数据目录或端口，或者先把里面的东西移走"
    fi
    if [ -d "$D/data" ] && [ -n "$(ls -A "$D/data" 2>/dev/null)" ]; then
      log "数据目录 ${D}/data 里已经有数据：会接着用它，不重新初始化（root 密码以当时设的为准）"
    fi
  fi
  # 这台机器上别的容器：只提醒
  local cn others=""
  while IFS= read -r cn; do
    [ -n "$cn" ] || continue
    [ "$cn" = "$C" ] && continue
    others="${others:+$others }$cn"
  done <<EOF
$(docker ps --format '{{.Names}}' 2>/dev/null | head -n 8 || true)
EOF
  [ -z "$others" ] || log "这台服务器上还有别的容器在运行：${others}（不影响安装，只是提醒）"
  log "检查通过：Docker 可用，端口 ${MYSQL_PORT}，数据放在 ${D}；${T_MEM_HOW}，缓冲池 ${T_BP}MB、最大连接数 ${T_CONN}，${T_CAP_SAID}"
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
  local yml_changed=0
  render_compose >"$D/.docker-compose.yml.new"
  if [ -f "$D/docker-compose.yml" ] && ! cmp -s "$D/.docker-compose.yml.new" "$D/docker-compose.yml"; then yml_changed=1; fi
  mv -f "$D/.docker-compose.yml.new" "$D/docker-compose.yml"
  chmod 644 "$D/docker-compose.yml"
  if [ -n "$ROOT_PASSWORD" ]; then
    ( umask 077; printf '%s\n' "$ROOT_PASSWORD" >"$D/secrets/.root-password.new" )
    chmod 400 "$D/secrets/.root-password.new"
    own_secret "$D/secrets" "$D/secrets/.root-password.new"
    mv -f "$D/secrets/.root-password.new" "$D/secrets/root-password"
  fi
  log "配置已生成到 ${D}（${T_MEM_HOW}：缓冲池 ${T_BP}MB、redo ${T_REDO}MB、最大连接数 ${T_CONN}、${T_CAP_SAID}）"
  if [ "$changed" = 1 ]; then
    : >"$D/.restart-needed"
    log "my.cnf 和原来的不一样（原来的留在 ${D}/my.cnf.qimen-prev）：点「重启」之后才生效"
  fi
  if [ "$yml_changed" = 1 ] && container_exists; then
    : >"$D/.restart-needed"
    log "docker-compose.yml 和原来的不一样（比如内存上限、镜像变了）：点「重启」之后才生效（重启时重建容器，数据不动）"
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
  if [ "$first" = 0 ] && [ -e "$D/.restart-needed" ] && container_exists; then
    log "配置改过（${D}/.restart-needed）：重建容器让新配置生效，数据不动"
    ( cd "$D" && docker compose up -d --force-recreate ) || die "重建容器失败（docker compose up）"
    rm -f "$D/.restart-needed"
  else
    ( cd "$D" && docker compose up -d ) || die "启动容器失败（docker compose up）"
  fi
  if [ "$first" = 1 ]; then log "第一次启动：正在初始化数据目录，要等一会儿..."; fi
  wait_healthy
  log "MySQL 已就绪（容器 ${C}，端口 ${MYSQL_PORT}）"
}

# 老的认证方式能不能用（插件在不在、开没开）。能用就给账号用它，老驱动不用另配公钥也连得上
native_ok() {
  local n
  n=$(echo "SELECT COUNT(*) FROM information_schema.PLUGINS WHERE PLUGIN_NAME = 'mysql_native_password' AND PLUGIN_STATUS = 'ACTIVE';" | sql 2>/dev/null | tr -d '[:space:]') || n=""
  [ "$n" = 1 ]
}
auth_clause() { if [ "${NATIVE:-0}" = 1 ]; then echo "IDENTIFIED WITH mysql_native_password BY"; else echo "IDENTIFIED BY"; fi; }
# 上次建在哪个来源上：来源改窄了，把上次那个宽的删掉（只删 Qimen 自己建过的那一个）
forget_old_host() { # forget_old_host <账号> <新来源> <记录文件>
  local u=$1 h=$2 f=$3 prev=""
  [ -f "$f" ] && prev=$(tr -d '[:space:]' <"$f")
  case "$prev" in '' | *[!A-Za-z0-9.%_:-]*) prev="" ;; esac
  if [ -n "$prev" ] && [ "$prev" != "$h" ] && [ "$prev" != localhost ]; then
    if echo "DROP USER IF EXISTS '$u'@'$prev';" | sql >/dev/null 2>&1; then
      log "来源从 ${prev} 改成了 ${h}：已删掉原来的 ${u}@'${prev}'"
    else
      log "来源从 ${prev} 改成了 ${h}，但原来的 ${u}@'${prev}' 没删掉，请手工执行：DROP USER '${u}'@'${prev}';"
    fi
  fi
  printf '%s\n' "$h" >"$f" 2>/dev/null || true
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
  [ -n "$CLUSTER_ADMIN_PASSWORD" ] || die "缺少管理账号密码"
  local au
  NATIVE=0
  if native_ok; then
    NATIVE=1
    log "账号用 mysql_native_password 认证：老驱动（useSSL=false）不用另加 allowPublicKeyRetrieval 也能连"
  elif [ -e "$D/.restart-needed" ]; then
    log "提醒：配置改过、还没重启，老的认证方式还没打开；点「重启」后再点一次「安装」，账号才会换成老驱动也能直接连的方式"
  else
    log "提醒：这个版本的 MySQL 用不了老的认证方式 mysql_native_password，账号按默认方式（caching_sha2_password）建；不走 SSL 的 JDBC 连接串要加 allowPublicKeyRetrieval=true"
  fi
  au=$(auth_clause)
  # root：本机的 root@localhost 照旧在；另建 root@<来源>（默认 % = 任何电脑），权限和本机的一样
  sql <<EOF || die "设置 root 失败"
ALTER USER 'root'@'localhost' $au '$ROOT_PASSWORD';
EOF
  if [ "$ROOT_HOST" != localhost ]; then
    sql <<EOF || die "创建允许别的电脑登录的 root（来源 ${ROOT_HOST}）失败"
CREATE USER IF NOT EXISTS 'root'@'$ROOT_HOST' $au '$ROOT_PASSWORD';
ALTER USER 'root'@'$ROOT_HOST' $au '$ROOT_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO 'root'@'$ROOT_HOST' WITH GRANT OPTION;
EOF
    log "root 允许从 ${ROOT_HOST} 登录（和本机 root 同一个密码）"
  else
    log "root 只能在服务器本机登录（「root 允许的来源」填的是 localhost）"
  fi
  forget_old_host root "$ROOT_HOST" "$D/.root-host"
  # 管理账号：和集群一样拥有全部权限（能建库、管理所有库），默认允许任意来源；每次安装都把密码同步成部署里保存的
  sql <<EOF || die "创建管理账号失败"
CREATE USER IF NOT EXISTS '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' $au '$CLUSTER_ADMIN_PASSWORD';
ALTER USER '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' $au '$CLUSTER_ADMIN_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' WITH GRANT OPTION;
EOF
  log "管理账号 ${CLUSTER_ADMIN_USER}（来源 ${ADMIN_HOST}，能建库、管理所有库）已就绪，密码和这个部署里保存的一致"
  forget_old_host "$CLUSTER_ADMIN_USER" "$ADMIN_HOST" "$D/.admin-host"
  if [ -z "$APP_USER" ]; then log "没有填业务账号：不创建业务库和业务账号"; return 0; fi
  [ -n "$APP_PASSWORD" ] || die "缺少业务账号密码"
  sql <<EOF || die "创建业务库和账号失败"
CREATE DATABASE IF NOT EXISTS \`$APP_DB\`;
CREATE USER IF NOT EXISTS '$APP_USER'@'$APP_HOST' $au '$APP_PASSWORD';
ALTER USER '$APP_USER'@'$APP_HOST' $au '$APP_PASSWORD';
GRANT ALL PRIVILEGES ON \`$APP_DB\`.* TO '$APP_USER'@'$APP_HOST';
EOF
  log "业务库 ${APP_DB}、业务账号 ${APP_USER}（来源 ${APP_HOST}）已就绪，密码和这个部署里保存的一致"
  forget_old_host "$APP_USER" "$APP_HOST" "$D/.app-host"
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
  if out=$(docker stats --no-stream --format '{{.MemUsage}}（{{.MemPerc}}）' "$C" 2>/dev/null) && [ -n "$out" ]; then
    echo "  容器内存（已用 / 上限）${out}"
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
  echo "  管理账号                     ${CLUSTER_ADMIN_USER}（来源 ${ADMIN_HOST}，能建库、管理所有库；别的电脑用它连，密码在部署页面上复制）"
  local ROOT_ACCESS_NOTE="来源 ${ROOT_HOST}（别的电脑也能用 root 连；密码在部署页面上复制）"
  if [ "$ROOT_HOST" = localhost ]; then ROOT_ACCESS_NOTE="只能在这台服务器上登录（密码在部署页面上复制）：docker exec -it ${C} mysql -uroot -p"; fi
  cat <<EOF
  root                         ${ROOT_ACCESS_NOTE:-只能在这台服务器上登录（密码在部署页面上复制）：docker exec -it ${C} mysql -uroot -p}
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

# ---- 修改账号密码（「修改账号密码」命令的单节点部分）----
# ACCOUNT：app（业务账号）/ root。SQL 从标准输入给容器里的 mysql，密码经环境变量 MYSQL_PWD 传进去——哪个都不上命令行。
# 业务账号改的是 APP_USER 这个名字：部署里把它改成了新名字（账号还不存在）时按原来的权限新建，旧名字的账号不删。
# 改完立刻用新密码登一次；验证不过就把原来的密码改回去，并说清楚现在是什么状况。
sql_pw() { local pw=$1; shift; MYSQL_PWD="$pw" docker exec -i -e MYSQL_PWD "$C" mysql -uroot --protocol=socket -N -B "$@"; }
pw_login() { # pw_login <账号> <密码>：以这个账号走 TCP 登本机实例，成功才算密码对
  local u=$1 pw=$2 out
  out=$(echo "SELECT 1;" | MYSQL_PWD="$pw" docker exec -i -e MYSQL_PWD "$C" mysql -u"$u" --protocol=tcp -h 127.0.0.1 -P "$MYSQL_PORT" -N -B 2>&1) || return 1
  [ "$(printf '%s' "$out" | tr -d '[:space:]')" = 1 ]
}
root_secret() { # 把 root 密码文件换成新的（只在第一次初始化时用，仍然保持和部署里保存的一致）
  mkdir -p "$D/secrets"; chmod 700 "$D/secrets"
  ( umask 077; printf '%s\n' "$1" >"$D/secrets/.root-password.new" )
  chmod 400 "$D/secrets/.root-password.new"
  own_secret "$D/secrets" "$D/secrets/.root-password.new"
  mv -f "$D/secrets/.root-password.new" "$D/secrets/root-password"
}
act_passwd() {
  need_docker
  [ -n "$ROOT_PASSWORD" ] || die "缺少 root 密码"
  local new=$NEW_PASSWORD old="" user host db made=0 before after out how=login
  case "$ACCOUNT" in app | admin | root) ;; *) die "不认识的账号：${ACCOUNT}（这个部署能改的是 app、admin 和 root）" ;; esac
  [ -n "$new" ] || die "没有拿到新密码。没有改"
  safe_password "新密码" "$new"
  [ ${#new} -ge 6 ] || die "新密码至少 6 位。没有改"
  container_exists || die "容器 ${C} 不存在（还没有安装？先点「安装」）"
  if ! out=$(echo "SELECT 1;" | sql 2>&1); then
    case "$out" in
      *"Access denied"*) die "用参数里的 root 密码登录不了 MySQL（数据目录是以前留下的、当时的密码和现在的不一样？）。没有改" ;;
      *) die "连不上容器里的 MySQL：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。没有改" ;;
    esac
  fi

  NATIVE=0; if native_ok; then NATIVE=1; fi
  local au; au=$(auth_clause)
  if [ "$ACCOUNT" = root ]; then
    old=$ROOT_PASSWORD
    # root@localhost 和 root@<来源>（如果有）用同一个密码，一起改
    local rh="" rsql
    if [ "$ROOT_HOST" != localhost ]; then
      out=$(echo "SELECT COUNT(*) FROM mysql.user WHERE user = 'root' AND host = '$ROOT_HOST';" | sql 2>/dev/null | tr -d '[:space:]') || out=""
      [ "$out" = 0 ] || [ -z "$out" ] || rh=$ROOT_HOST
    fi
    rsql=$(printf "ALTER USER 'root'@'localhost' %s '%s';\n" "$au" "$new"; if [ -n "$rh" ]; then printf "ALTER USER 'root'@'%s' %s '%s';\n" "$rh" "$au" "$new"; fi)
    if ! out=$(printf '%s\n' "$rsql" | sql 2>&1); then
      die "改 root 密码失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。原来的密码没变"
    fi
    if ! echo "SELECT 1;" | sql_pw "$new" >/dev/null 2>&1; then
      if { printf "ALTER USER 'root'@'localhost' %s '%s';\n" "$au" "$old"; if [ -n "$rh" ]; then printf "ALTER USER 'root'@'%s' %s '%s';\n" "$rh" "$au" "$old"; fi; } | sql_pw "$new" >/dev/null 2>&1; then
        die "改完之后用新密码登不进去，已经改回原来的密码。没有改"
      fi
      die "改完之后用新密码登不进去，也没能改回去：在服务器上 docker exec -it ${C} mysql -uroot -p 用新密码登进去看（Qimen 里先不要改保存的密码）"
    fi
    if root_secret "$new" 2>/dev/null; then
      if [ -n "$rh" ]; then log "root 的密码已改，并用新密码登进去验证过（本机和来源 ${rh} 的 root 一起改了）"; else log "root 的密码已改，并用新密码登进去验证过（只在服务器本机能登录）"; fi
    else
      log "root 的密码已改，并用新密码登进去验证过。但 ${D}/secrets/root-password 没能更新（它只在第一次初始化时用，不影响已经装好的；下次点「安装」会按部署里的新密码重写）"
    fi
    return 0
  fi

  if [ "$ACCOUNT" = admin ]; then
    user=$CLUSTER_ADMIN_USER; host=$ADMIN_HOST; old=$CLUSTER_ADMIN_PASSWORD
    if ! out=$(echo "SELECT COUNT(*) FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>&1); then
      die "查不了管理账号在不在：$(printf '%s' "$out" | tail -n 1)。没有改"
    fi
    if [ "$(printf '%s' "$out" | tr -d '[:space:]')" = 0 ]; then made=1; else
      # 账号在：先记下现在的密码字段，来源里没有本机地址时用它核对确实变了
      before=$(echo "SELECT COALESCE(authentication_string, '') FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>/dev/null | tr -d '[:space:]') || before=""
    fi
    if [ "$made" = 1 ]; then
      if ! out=$(printf "CREATE USER '%s'@'%s' $au '%s';\nGRANT ALL PRIVILEGES ON *.* TO '%s'@'%s' WITH GRANT OPTION;\n" "$user" "$host" "$new" "$user" "$host" | sql 2>&1); then
        after=$(echo "SELECT COUNT(*) FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>/dev/null | tr -d '[:space:]') || after=""
        if [ "$after" = 0 ]; then die "新建管理账号失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。没有改"; fi
        die "管理账号 ${user} 已经建好、密码是新的，但授权失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。用新密码登进去后手工执行：GRANT ALL PRIVILEGES ON *.* TO '${user}'@'${host}' WITH GRANT OPTION;"
      fi
    else
      if ! out=$(printf "ALTER USER '%s'@'%s' $au '%s';\n" "$user" "$host" "$new" | sql 2>&1); then
        die "改管理账号密码失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。原来的密码没变"
      fi
    fi
    # 验证：账号允许的来源包括本机（% / 127.0.0.1 / ::1）就用新密码真登一次；否则只能核对密码字段变了
    case "$host" in
      % | 127.0.0.1 | ::1)
        if ! pw_login "$user" "$new"; then
          if [ "$made" = 1 ]; then
            printf "DROP USER '%s'@'%s';\n" "$user" "$host" | sql >/dev/null 2>&1 || true
            die "新建的管理账号用新密码登不进去，已经删掉了刚建的账号。没有改"
          fi
          if [ -n "$old" ] && printf "ALTER USER '%s'@'%s' $au '%s';\n" "$user" "$host" "$old" | sql >/dev/null 2>&1; then
            die "改完之后用新密码登不进去，已经改回原来的密码。没有改"
          fi
          die "改完之后用新密码登不进去，也没能改回去：用新密码（Qimen 里还没保存，先不要关这个页面）登进去检查"
        fi
        ;;
      *)
        how=hash
        after=$(echo "SELECT COALESCE(authentication_string, '') FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>/dev/null | tr -d '[:space:]') || after=""
        if [ "$made" = 1 ] || { [ -n "$after" ] && [ "$after" != "$before" ]; }; then
          log "管理账号 ${user} 的密码已经换了（核对过密码字段确实变了）；这个账号只允许从 ${host} 连过来，在本机试不了登录"
        else
          die "改完之后核对，管理账号的密码字段没有变化。没有改"
        fi
        ;;
    esac
    if [ "$made" = 1 ]; then
      log "管理账号 ${user} 原来还不存在，已经新建（能建库、管理所有库，来源 ${host}），密码是新的"
    elif [ "$how" = hash ]; then
      log "管理账号 ${user} 的密码已改（来源 ${host}；来源里没有本机地址，密码是对着账号的密码字段核对换掉的）"
    else
      log "管理账号 ${user} 的密码已改，并用新密码登进去验证过（能建库、管理所有库，来源 ${host}）"
    fi
    return 0
  fi

  [ -n "$APP_USER" ] || die "这个部署没有配置业务账号：先在「编辑部署」里填「业务账号」「业务库」，点一次「安装」，再来改密码。没有改"
  [ -n "$APP_DB" ] || die "业务账号没有对应的库（「业务库」是空的）。没有改"
  user=$APP_USER; host=$APP_HOST; db=$APP_DB; old=$APP_PASSWORD
  if ! out=$(echo "SELECT COUNT(*) FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>&1); then
    die "查不了账号在不在：$(printf '%s' "$out" | tail -n 1)。没有改"
  fi
  if [ "$(printf '%s' "$out" | tr -d '[:space:]')" = 0 ]; then made=1; else
    # 账号在：先记下现在的密码字段，来源里没有本机地址时用它核对确实变了
    before=$(echo "SELECT COALESCE(authentication_string, '') FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>/dev/null | tr -d '[:space:]') || before=""
  fi
  if [ "$made" = 1 ]; then
    if ! out=$(printf "CREATE USER '%s'@'%s' $au '%s';\nGRANT ALL PRIVILEGES ON \`%s\`.* TO '%s'@'%s';\n" "$user" "$host" "$new" "$db" "$user" "$host" | sql 2>&1); then
      after=$(echo "SELECT COUNT(*) FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>/dev/null | tr -d '[:space:]') || after=""
      if [ "$after" = 0 ]; then die "新建业务账号失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。没有改"; fi
      die "业务账号 ${user} 已经建好、密码是新的，但授权失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。用新密码登进去后手工执行：GRANT ALL PRIVILEGES ON \`${db}\`.* TO '${user}'@'${host}';"
    fi
  else
    if ! out=$(printf "ALTER USER '%s'@'%s' $au '%s';\n" "$user" "$host" "$new" | sql 2>&1); then
      die "改业务账号密码失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。原来的密码没变"
    fi
  fi
  # 验证：账号允许的来源包括本机（% / 127.0.0.1 / ::1）就用新密码真登一次；否则只能核对密码字段变了
  case "$host" in
    % | 127.0.0.1 | ::1)
      if ! pw_login "$user" "$new"; then
        if [ "$made" = 1 ]; then
          printf "DROP USER '%s'@'%s';\n" "$user" "$host" | sql >/dev/null 2>&1 || true
          die "新建的账号用新密码登不进去，已经删掉了刚建的账号。没有改"
        fi
        if [ -n "$old" ] && printf "ALTER USER '%s'@'%s' $au '%s';\n" "$user" "$host" "$old" | sql >/dev/null 2>&1; then
          die "改完之后用新密码登不进去，已经改回原来的密码。没有改"
        fi
        die "改完之后用新密码登不进去，也没能改回去：用新密码（Qimen 里还没保存，先不要关这个页面）登进去检查"
      fi
      ;;
    *)
      how=hash
      after=$(echo "SELECT COALESCE(authentication_string, '') FROM mysql.user WHERE user = '$user' AND host = '$host';" | sql 2>/dev/null | tr -d '[:space:]') || after=""
      if [ "$made" = 1 ] || { [ -n "$after" ] && [ "$after" != "$before" ]; }; then
        log "业务账号 ${user} 的密码已经换了（核对过密码字段确实变了）；这个账号只允许从 ${host} 连过来，在本机试不了登录"
      else
        die "改完之后核对，业务账号的密码字段没有变化。没有改"
      fi
      ;;
  esac
  if [ "$made" = 1 ]; then
    log "业务账号 ${user} 原来还不存在（部署里改过账号名？），已经按原来的权限新建：库 ${db}，来源 ${host}，密码是新的。旧名字的账号没有动，要删的话在数据库里手工 DROP USER"
  elif [ "$how" = hash ]; then
    log "业务账号 ${user} 的密码已改（库 ${db}，来源 ${host}；来源里没有本机地址，密码是对着账号的密码字段核对换掉的）"
  else
    log "业务账号 ${user} 的密码已改，并用新密码登进去验证过（库 ${db}，来源 ${host}）"
  fi
}

# 冒烟测试：建一个临时库 → 建表 → 插 3 行 → 读回来核对 → 删库。只动自己建的那个库（qimen_smoke_<时间戳>_<进程号>）。
# 用 root 走容器里的 socket，密码照旧经环境变量传进容器。哪一步失败都先把临时库删掉再报错。
act_smoke() {
  need_docker
  [ -n "$ROOT_PASSWORD" ] || die "缺少 root 密码"
  container_exists || die "容器 ${C} 不存在（还没有安装？先点「安装」）"
  local db out want left
  db="qimen_smoke_$(date +%s)_$$"
  case "$db" in *[!A-Za-z0-9_]*) die "临时库的名字不对：${db}" ;; esac
  smoke_drop() { echo "DROP DATABASE IF EXISTS \`$db\`;" | sql >/dev/null 2>&1 || true; }
  if ! out=$(sql 2>&1 <<EOF
CREATE DATABASE \`$db\`;
CREATE TABLE \`$db\`.t (id INT PRIMARY KEY, v VARCHAR(64) NOT NULL) ENGINE=InnoDB;
INSERT INTO \`$db\`.t (id, v) VALUES (1, 'qimen-smoke-a'), (2, 'qimen-smoke-b'), (3, 'qimen-smoke-c');
EOF
  ); then
    smoke_drop
    case "$out" in
      *"Access denied"*) die "用参数里的 root 密码登录不了 MySQL（数据目录是以前留下的、当时的密码和现在的不一样？）。没有做冒烟测试" ;;
      *) die "写不进去（建临时库 / 建表 / 插入失败）：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')" ;;
    esac
  fi
  want=$(printf '3\t6\tqimen-smoke-a,qimen-smoke-b,qimen-smoke-c')
  if ! out=$(echo "SELECT COUNT(*), COALESCE(SUM(id), 0), GROUP_CONCAT(v ORDER BY id SEPARATOR ',') FROM \`$db\`.t;" | sql 2>&1); then
    smoke_drop
    die "读不回来：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')"
  fi
  out=$(printf '%s' "$out" | tr -d '\r')
  if [ "$out" != "$want" ]; then
    smoke_drop
    die "读回来的和写进去的不一样：应该是 3 行（qimen-smoke-a,b,c），读到「$(printf '%s' "$out" | tr '\t' ' ' | head -n 2 | tr '\n' ' ')」"
  fi
  if ! out=$(echo "DROP DATABASE \`$db\`;" | sql 2>&1); then
    log "冒烟测试通过：写入 3 行、读回一致。但临时库 ${db} 没删掉（$(printf '%s' "$out" | tail -n 1)），请手工删：DROP DATABASE ${db};"
    return 0
  fi
  left=$(echo "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = '$db';" | sql 2>/dev/null | tr -d '[:space:]') || left=""
  if [ "$left" = 0 ]; then
    log "冒烟测试通过：建临时库、建表、写入 3 行、读回一致，临时库已删除（容器 ${C}，端口 ${MYSQL_PORT}）"
  else
    log "冒烟测试通过：写入 3 行、读回一致。但临时库 ${db} 好像还在，请手工删：DROP DATABASE ${db};"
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
  smoke) act_smoke ;;          # 冒烟测试：临时库里写入、读回、删掉
  passwd) act_passwd ;;        # 修改账号密码（app / admin / root）
  restart) act_restart ;;
  stop) act_stop ;;
  uninstall) act_uninstall ;;
  *) die "未知动作：${action}" ;;
esac
