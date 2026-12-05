#!/usr/bin/env bash
# 中控机：加载 / 校验 cluster.conf，生成密码，计算拓扑。

# 下发到节点的配置项（写入 node.env）
CONF_VARS="CLUSTER_NAME DB_NODES ROUTER_NODES VIP VIP_IFACE VIP_PREFIX VRRP_ROUTER_ID VRRP_PASSWORD
INSTALL_MODE MYSQL_VERSION OPT_DIR BASE_DIR DATA_ROOT ROUTER_DIR
ROOT_PASSWORD CLUSTER_ADMIN_USER CLUSTER_ADMIN_PASSWORD ADMIN_HOST ROUTER_USER ROUTER_PASSWORD
LOWER_CASE_TABLE_NAMES DEFAULT_TIME_ZONE CHARACTER_SET COLLATION TRANSACTION_ISOLATION BINLOG_EXPIRE_DAYS
INSTANCE_MEM_MB DISK_TYPE MAX_CONNECTIONS ROUTER_MAX_CONNECTIONS MYCNF_EXTRA
OS_TUNE FIREWALL_ACTION SELINUX_ACTION"

ROUTER_PORTS="6446 6447 6448 6449 6450 8443"   # 读写 / 只读 / X读写 / X只读 / 读写分离 / REST

set_defaults() {
  : "${CLUSTER_NAME:=prod_cluster}"
  : "${VRRP_ROUTER_ID:=53}"
  : "${SSH_USER:=root}" "${SSH_PORT:=22}"
  : "${INSTALL_MODE:=auto}" "${MYSQL_VERSION:=8.4.6}" "${MYSQL_MIRROR:=https://cdn.mysql.com/Downloads}"
  : "${OPT_DIR:=/opt/mysql}" "${BASE_DIR:=/usr/local/mysql}" "${DATA_ROOT:=/data/mysql}" "${ROUTER_DIR:=/data/mysqlrouter}"
  : "${CLUSTER_ADMIN_USER:=clusteradmin}" "${ADMIN_HOST:=%}" "${ROUTER_USER:=mysqlrouter}" "${APP_HOST:=%}"
  : "${LOWER_CASE_TABLE_NAMES:=0}" "${CHARACTER_SET:=utf8mb4}" "${COLLATION:=utf8mb4_0900_ai_ci}"
  : "${TRANSACTION_ISOLATION:=READ-COMMITTED}" "${BINLOG_EXPIRE_DAYS:=7}" "${ROUTER_MAX_CONNECTIONS:=20000}"
  : "${MGR_CONSISTENCY:=BEFORE_ON_PRIMARY_FAILOVER}" "${MGR_EXPEL_TIMEOUT:=5}" "${MGR_AUTO_REJOIN_TRIES:=3}"
  : "${OS_TUNE:=1}" "${FIREWALL_ACTION:=open}" "${SELINUX_ACTION:=permissive}" "${PARALLEL:=1}"
  DEFAULT_TIME_ZONE=${DEFAULT_TIME_ZONE-+08:00}
  # 统一成单行空格分隔
  DB_NODES=$(echo $DB_NODES)
  ROUTER_NODES=$(echo $ROUTER_NODES)
}

load_config() {
  CONF_FILE=$1
  [ -f "$CONF_FILE" ] || die "找不到配置文件 ${CONF_FILE}（先执行 cp cluster.conf.example cluster.conf 并修改）"
  # shellcheck disable=SC1090
  . "$CONF_FILE"
  set_defaults
  CRED_FILE="$(cd "$(dirname "$CONF_FILE")" && pwd)/credentials.conf"
  load_or_generate_credentials
  validate_config
}

# 配置里留空的密码：优先取 credentials.conf 里已生成的，否则新生成并追加保存
load_or_generate_credentials() {
  local need="ROOT_PASSWORD CLUSTER_ADMIN_PASSWORD ROUTER_PASSWORD VRRP_PASSWORD" var val generated=""
  [ -n "${APP_USER:-}" ] && need="$need APP_PASSWORD"
  for var in $need; do
    eval "val=\${$var:-}"
    if [ -z "$val" ] && [ -f "$CRED_FILE" ]; then
      val=$(sed -n "s/^$var=//p" "$CRED_FILE" | tail -n 1)
    fi
    if [ -z "$val" ]; then
      if [ "$var" = VRRP_PASSWORD ]; then
        val=$(gen_password 4)   # keepalived 的 auth_pass 最多 8 位
      else
        val=$(gen_password 20)
      fi
      (umask 077 && echo "$var=$val" >>"$CRED_FILE")
      generated="$generated $var"
    fi
    eval "$var=\$val"
  done
  if [ -n "$generated" ]; then
    log_warn "已自动生成密码:$generated → ${CRED_FILE}（请妥善保管，丢失后无法登录）"
  fi
}

validate_config() {
  local hp h p n=0 sids="" sid hosts_seen="" errs=0
  err() { log_error "配置错误: $*"; errs=$((errs + 1)); }

  [[ $CLUSTER_NAME =~ ^[A-Za-z0-9_][A-Za-z0-9_.-]{0,62}$ ]] || err "CLUSTER_NAME 只能包含字母数字 _ . -"
  case $INSTALL_MODE in auto | offline | online) ;; *) err "INSTALL_MODE 只能是 auto/offline/online" ;; esac
  [[ $MYSQL_VERSION =~ ^8\.[0-9]+\.[0-9]+$ ]] || err "MYSQL_VERSION 格式应为 8.4.x"

  [ -n "$DB_NODES" ] || err "DB_NODES 不能为空"
  for hp in $DB_NODES; do
    n=$((n + 1))
    h=$(hp_host "$hp") p=$(hp_port "$hp")
    if [ "$h:$p" != "$hp" ] || ! is_ipv4 "$h" || ! is_uint "$p"; then
      err "DB_NODES 中的 '$hp' 格式应为 IP:端口"
      continue
    fi
    if [ "$p" -lt 1025 ] || [ "$p" -gt 35535 ]; then err "$hp 端口需在 1025-35535 之间"; fi
    if in_list "$p" $ROUTER_PORTS; then err "$hp 端口与 Router 端口（${ROUTER_PORTS}）冲突"; fi
    if in_list "$hp" $hosts_seen; then err "DB_NODES 中 $hp 重复"; fi
    hosts_seen="$hosts_seen $hp"
    sid=$(server_id_of "$h" "$p")
    if in_list "$sid" $sids; then err "$hp 计算出的 server_id 与其他实例冲突，请调整端口"; fi
    sids="$sids $sid"
  done
  if [ "$n" -gt 9 ]; then err "组复制最多 9 个成员，当前 $n 个"; fi
  if [ "$n" -lt 3 ] && [ "${ALLOW_SMALL_CLUSTER:-0}" != 1 ]; then
    err "至少需要 3 个实例才能容忍 1 个故障（测试环境可设置 ALLOW_SMALL_CLUSTER=1）"
  fi
  if [ $((n % 2)) -eq 0 ]; then
    log_warn "实例数为偶数（${n}），容错能力与 $((n - 1)) 个相同，建议用奇数"
  fi
  local nhosts
  nhosts=$(count_words $(db_hosts))
  if [ "$nhosts" -eq 1 ] && [ "$n" -gt 1 ]; then
    log_warn "所有实例都在同一台机器上：只能防实例故障，不能防机器故障"
  elif [ "$nhosts" -gt 1 ]; then
    for h in $(db_hosts); do
      if [ $(( $(count_words $(host_ports "$h")) * 2 )) -ge "$n" ]; then
        log_warn "$h 上的实例数占了一半或以上，这台机器宕机会导致集群失去多数派、无法写入"
      fi
    done
  fi

  for h in $ROUTER_NODES; do
    is_ipv4 "$h" || err "ROUTER_NODES 中的 '$h' 不是合法 IP"
  done
  if [ -n "$VIP" ]; then
    is_ipv4 "$VIP" || err "VIP '$VIP' 不是合法 IP"
    if [ "$(count_words $ROUTER_NODES)" -lt 2 ]; then err "配置 VIP 至少需要 2 个 ROUTER_NODES"; fi
    if ! is_uint "$VRRP_ROUTER_ID" || [ "$VRRP_ROUTER_ID" -lt 1 ] || [ "$VRRP_ROUTER_ID" -gt 255 ]; then
      err "VRRP_ROUTER_ID 需在 1-255 之间"
    fi
  fi

  for var in ROOT_PASSWORD CLUSTER_ADMIN_PASSWORD ROUTER_PASSWORD; do
    eval "val=\$$var"
    is_safe_password "$val" || err "$var 长度需 8-64，且只能包含字母数字和 _@#%^*+=.,:~!-"
  done
  [[ $VRRP_PASSWORD =~ ^[A-Za-z0-9_]{1,8}$ ]] || err "VRRP_PASSWORD 只能是 1-8 位字母数字"
  [[ $CLUSTER_ADMIN_USER =~ ^[A-Za-z0-9_]{1,32}$ ]] || err "CLUSTER_ADMIN_USER 只能包含字母数字下划线"
  [[ $ROUTER_USER =~ ^[A-Za-z0-9_]{1,32}$ ]] || err "ROUTER_USER 只能包含字母数字下划线"
  [[ $ADMIN_HOST =~ ^[A-Za-z0-9.%_:-]+$ ]] || err "ADMIN_HOST 格式不合法"
  if [ -n "${APP_USER:-}" ]; then
    [[ $APP_USER =~ ^[A-Za-z0-9_]{1,32}$ ]] || err "APP_USER 只能包含字母数字下划线"
    [[ ${APP_DB:-} =~ ^[A-Za-z0-9_]{1,64}$ ]] || err "设置了 APP_USER 时 APP_DB 也必须设置（字母数字下划线）"
    [[ $APP_HOST =~ ^[A-Za-z0-9.%_:-]+$ ]] || err "APP_HOST 格式不合法"
    is_safe_password "$APP_PASSWORD" || err "APP_PASSWORD 长度需 8-64，且只能包含字母数字和 _@#%^*+=.,:~!-"
  fi

  case $LOWER_CASE_TABLE_NAMES in 0 | 1) ;; *) err "LOWER_CASE_TABLE_NAMES 只能是 0 或 1" ;; esac
  case $MGR_CONSISTENCY in
    EVENTUAL | BEFORE_ON_PRIMARY_FAILOVER | BEFORE | AFTER | BEFORE_AND_AFTER) ;;
    *) err "MGR_CONSISTENCY 取值不合法" ;;
  esac
  case $TRANSACTION_ISOLATION in READ-COMMITTED | REPEATABLE-READ) ;; *) err "TRANSACTION_ISOLATION 只能是 READ-COMMITTED / REPEATABLE-READ" ;; esac
  case ${DISK_TYPE:-} in '' | nvme | ssd | hdd) ;; *) err "DISK_TYPE 只能是 nvme/ssd/hdd 或留空" ;; esac
  local v
  for v in SSH_PORT BINLOG_EXPIRE_DAYS ROUTER_MAX_CONNECTIONS MGR_EXPEL_TIMEOUT MGR_AUTO_REJOIN_TRIES; do
    eval "is_uint \"\$$v\"" || err "$v 必须是整数"
  done
  for v in INSTANCE_MEM_MB MAX_CONNECTIONS; do
    eval "val=\${$v:-}"
    if [ -n "$val" ] && ! is_uint "$val"; then err "$v 必须是整数或留空"; fi
  done
  for v in OPT_DIR BASE_DIR DATA_ROOT ROUTER_DIR; do
    eval "val=\$$v"
    [[ $val =~ ^/[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*$ ]] || err "$v 必须是绝对路径且不能是 /（不能含空格）"
  done

  unset -f err
  [ "$errs" -eq 0 ] || die "cluster.conf 有 $errs 处错误"
}

# ---------------- 拓扑查询（全部返回空格分隔的列表） ----------------
db_hosts() {
  local hp h out=""
  for hp in $DB_NODES; do
    h=$(hp_host "$hp")
    in_list "$h" $out || out="$out $h"
  done
  echo $out
}

all_hosts() {
  local h out
  out=$(db_hosts)
  for h in $ROUTER_NODES; do
    in_list "$h" $out || out="$out $h"
  done
  echo $out
}

host_ports() {
  local hp out=""
  for hp in $DB_NODES; do
    [ "$(hp_host "$hp")" = "$1" ] && out="$out $(hp_port "$hp")"
  done
  echo $out
}

is_db_host() { in_list "$1" $(db_hosts); }
is_router_host() { in_list "$1" $ROUTER_NODES; }
router_flag() { if is_router_host "$1"; then echo 1; else echo 0; fi; }
vrrp_flag() { if [ -n "$VIP" ] && is_router_host "$1"; then echo 1; else echo 0; fi; }

host_roles() {
  local r=""
  is_db_host "$1" && r="MySQL×$(count_words $(host_ports "$1"))"
  is_router_host "$1" && r="${r:+$r + }Router"
  echo "$r"
}

# server_id 由 IP 后两段 + 端口确定：重排 DB_NODES 不会改变已有实例的 server_id
server_id_of() {
  local ip=$1 port=$2 o3 o4
  o3=$(echo "$ip" | cut -d. -f3)
  o4=$(echo "$ip" | cut -d. -f4)
  echo $(( (o3 * 256 + o4) * 1000 + port % 1000 + 1 ))
}

# 需要在内核里保留（不被当作随机源端口）的端口，逗号分隔
host_reserved_ports() {
  local p out=""
  for p in $(host_ports "$1"); do
    out="$out,$p,$((p + 20000)),$((p + 30000))"
  done
  is_router_host "$1" && out="$out,6446-6450,8443"
  echo "${out#,}"
}

# 需要在防火墙放行的 TCP 端口（管理端口只监听 127.0.0.1，不放行）
host_tcp_ports() {
  local p out=""
  for p in $(host_ports "$1"); do
    out="$out $p $((p + 30000))"
  done
  is_router_host "$1" && out="$out 6446-6450"
  echo $out
}

# 把值包成单引号字符串，内部的单引号转义为 '\''。
# 不能用 printf %q：%q 不会给 ~ 加引号，而 bash 在对 node.env 求值（. node.env）时，
# 赋值语句里「行首或 : 之后」的 ~ 会被展开，Adm1n:~:2024 会静默变成 Adm1n:/root:2024，
# 于是数据库里的密码和集群管理连接用的密码不一致。单引号内不做任何展开。
shell_quote() {
  local s=$1 sq="'"
  s=${s//"$sq"/"${sq}\\${sq}${sq}"}
  printf "'%s'" "$s"
}

write_node_env() {
  local v val
  echo "# 由 deploy.sh 生成，含密码，用完即删"
  for v in $CONF_VARS; do
    eval "val=\${$v:-}"
    printf '%s=%s\n' "$v" "$(shell_quote "$val")"
  done
}
