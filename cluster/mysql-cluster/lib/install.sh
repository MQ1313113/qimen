#!/usr/bin/env bash
# 节点：安装 MySQL Server / Shell，初始化并启动实例，创建集群管理账号。

PKG_CACHE="$OPT_DIR/packages"
SHELL_LINK=/usr/local/mysql-shell
ROUTER_BASE=/usr/local/mysql-router
CRED_DIR=/root/.mysql-cluster

nologin_shell() {
  local s
  for s in /usr/sbin/nologin /sbin/nologin; do
    [ -x "$s" ] && { echo "$s"; return 0; }
  done
  echo /bin/false
}

ensure_system_user() {
  getent group "$1" >/dev/null 2>&1 || groupadd -r "$1"
  id -u "$1" >/dev/null 2>&1 || useradd -r -g "$1" -s "$(nologin_shell)" -d /nonexistent -M "$1"
}

# install_tarball 安装包文件名 软链接 校验用的可执行文件
install_tarball() {
  local file=$1 link=$2 bin=$3 name dir top cur
  name=${file%.tar.xz}
  name=${name%.tar.gz}
  dir="$OPT_DIR/$name"
  if [ ! -x "$dir/$bin" ]; then
    [ -f "$PKG_CACHE/$file" ] || die "安装包不存在: $PKG_CACHE/$file"
    log_info "解压 $file ..."
    rm -rf "$dir.tmp"
    mkdir -p "$dir.tmp"
    tar -xf "$PKG_CACHE/$file" -C "$dir.tmp" || die "解压失败: $file"
    top=$(ls -1 "$dir.tmp" | head -n 1)
    rm -rf "$dir"
    mv "$dir.tmp/$top" "$dir"
    rm -rf "$dir.tmp"
  fi
  if [ -L "$link" ]; then
    cur=$(readlink "$link")
    if [ "$cur" != "$dir" ]; then
      log_warn "$link 当前指向 ${cur}，未自动切换到 ${dir}（升级请按 README 的滚动升级步骤）"
    fi
  elif [ -e "$link" ]; then
    die "$link 已存在且不是本工具创建的软链接（机器上有别的 MySQL 安装？），请先处理"
  else
    ln -s "$dir" "$link"
  fi
  return 0
}

check_binary() {
  local bin=$1 missing
  missing=$(ldd "$bin" 2>/dev/null | awk '/not found/{print $1}' | tr '\n' ' ')
  [ -z "$missing" ] || die "$bin 缺少动态库: $missing"
}

# install_mysql 服务端安装包 Shell安装包
install_mysql() {
  install_deps
  ensure_system_user mysql
  install_tarball "$1" "$BASE_DIR" bin/mysqld
  install_tarball "$2" "$SHELL_LINK" bin/mysqlsh
  check_binary "$BASE_DIR/bin/mysqld"
  cat >/etc/profile.d/mysql-cluster.sh <<EOF
# 由 mysql-cluster/deploy.sh 生成
export PATH=$BASE_DIR/bin:$SHELL_LINK/bin:$ROUTER_BASE/bin:\$PATH
EOF
  render_tpl "$AGENT_DIR/templates/mysqld@.service" BASE_DIR="$BASE_DIR" DATA_ROOT="$DATA_ROOT" \
    >/etc/systemd/system/mysqld@.service
  systemctl daemon-reload
  log_ok "已安装 $("$BASE_DIR/bin/mysqld" --version 2>/dev/null | sed 's/^.*Ver //')"
}

inst_dir() { echo "$DATA_ROOT/$1"; }
inst_sock() { echo "$DATA_ROOT/$1/run/mysql.sock"; }

# 以 root 通过 socket 执行 SQL（密码放在 600 权限的文件里，不出现在命令行）
mysql_root() {
  local port=$1
  shift
  "$BASE_DIR/bin/mysql" --defaults-extra-file="$CRED_DIR/$port.cnf" -N -B "$@"
}

write_client_cnf() {
  local port=$1
  mkdir -p "$CRED_DIR"
  chmod 700 "$CRED_DIR"
  (umask 077 && cat >"$CRED_DIR/$port.cnf" <<EOF
[client]
user = root
password = "$ROOT_PASSWORD"
socket = $(inst_sock "$port")
EOF
  )
  cat >"/usr/local/bin/mysql-$port" <<EOF
#!/bin/sh
# 由 mysql-cluster/deploy.sh 生成：以 root 登录本机 $port 实例
exec $BASE_DIR/bin/mysql --defaults-extra-file=$CRED_DIR/$port.cnf "\$@"
EOF
  chmod 700 "/usr/local/bin/mysql-$port"
}

wait_mysql_up() {
  local port=$1 timeout=${2:-600} i=0
  while [ "$i" -lt "$timeout" ]; do
    if [ -S "$(inst_sock "$port")" ] && "$BASE_DIR/bin/mysqladmin" --no-defaults -S "$(inst_sock "$port")" ping >/dev/null 2>&1; then
      return 0
    fi
    if systemctl is-failed --quiet "mysqld@$port"; then
      return 1
    fi
    sleep 2
    i=$((i + 2))
  done
  return 1
}

# setup_instance 端口 server_id 本机实例数 本机是否有Router
setup_instance() {
  local port=$1 sid=$2 ninst=$3 has_router=$4 d cnf sub
  d=$(inst_dir "$port")
  cnf="$d/my.cnf"
  mkdir -p "$d"
  for sub in data binlog relaylog log tmp run; do
    mkdir -p "$d/$sub"
    chown mysql:mysql "$d/$sub"
    chmod 750 "$d/$sub"
  done
  chown mysql:mysql "$d"

  if [ -f "$cnf" ]; then
    render_mycnf "$port" "$sid" "$NODE_HOST" "$ninst" "$has_router" >"$cnf.new"
    if diff -q <(grep -v '^#' "$cnf") <(grep -v '^#' "$cnf.new") >/dev/null; then
      rm -f "$cnf.new"
    else
      log_warn "$cnf 已存在，未覆盖；按当前硬件重新计算的配置在 $cnf.new，可 diff 对比后手动替换并重启"
    fi
  else
    render_mycnf "$port" "$sid" "$NODE_HOST" "$ninst" "$has_router" >"$cnf"
    log_info "已生成 $cnf"
  fi
  chown root:mysql "$cnf"
  chmod 640 "$cnf"

  if [ ! -f "$d/data/mysql.ibd" ]; then
    [ -z "$(ls -A "$d/data")" ] || die "$d/data 非空但不是 MySQL 数据目录，请人工确认后清空"
    log_info "初始化数据目录 $d/data ..."
    if ! "$BASE_DIR/bin/mysqld" --defaults-file="$cnf" --initialize-insecure --user=mysql; then
      tail -n 30 "$d/log/error.log" >&2 2>/dev/null || true
      die "实例 $port 初始化失败"
    fi
  fi

  systemctl enable "mysqld@$port" >/dev/null 2>&1
  systemctl start "mysqld@$port"
  if ! wait_mysql_up "$port" 900; then
    tail -n 50 "$d/log/error.log" >&2 2>/dev/null || true
    die "实例 $port 启动失败，见 $d/log/error.log"
  fi
  log_ok "实例 $port 已启动"

  write_client_cnf "$port"
  secure_instance "$port"
}

secure_instance() {
  local port=$1 sock ro rh au
  sock=$(inst_sock "$port")
  rh=${ROOT_HOST:-%}
  if mysql_root "$port" -e "SELECT 1" >/dev/null 2>&1; then
    :
  elif "$BASE_DIR/bin/mysql" --no-defaults -S "$sock" -uroot --skip-password -e "SELECT 1" >/dev/null 2>&1; then
    log_info "设置 root 密码"
    "$BASE_DIR/bin/mysql" --no-defaults -S "$sock" -uroot --skip-password <<EOF || die "设置 root 密码失败"
SET SESSION sql_log_bin = 0;
ALTER USER 'root'@'localhost' IDENTIFIED BY '$ROOT_PASSWORD';
SET SESSION sql_log_bin = 1;
EOF
  else
    die "实例 $port 的 root 无法登录（密码与 credentials.conf 不一致？可查看 $CRED_DIR/$port.cnf）"
  fi

  # 已加入集群（或曾经加入、现为只读）的实例：账号由集群同步，不再在本地改动，避免数据分叉
  ro=$(mysql_root "$port" -e "SELECT @@super_read_only + (SELECT COUNT(*) FROM performance_schema.replication_group_members WHERE MEMBER_ID = @@server_uuid AND MEMBER_STATE IN ('ONLINE', 'RECOVERING'))")
  if [ "$ro" != 0 ]; then
    log_info "实例 $port 已是集群成员或为只读，跳过账号初始化"
    return 0
  fi
  # 老驱动（mysql-connector-j 8.0.x 且 useSSL=false）连 caching_sha2_password 会报 Public Key Retrieval is not allowed；
  # my.cnf 里打开了 mysql_native_password（loose-mysql_native_password = ON 并已重启）时账号就用它，不然按默认方式
  au="IDENTIFIED BY"
  if [ "$(mysql_root "$port" -e "SELECT COUNT(*) FROM information_schema.PLUGINS WHERE PLUGIN_NAME = 'mysql_native_password' AND PLUGIN_STATUS = 'ACTIVE';" 2>/dev/null | tr -d '[:space:]')" = 1 ]; then
    au="IDENTIFIED WITH mysql_native_password BY"
  else
    log_warn "实例 $port 还没有启用 mysql_native_password（my.cnf 里要有 loose-mysql_native_password = ON 并重启）：账号按默认方式建，不走 SSL 的 JDBC 连接串要加 allowPublicKeyRetrieval=true"
  fi
  # sql_log_bin=0：不产生 GTID，避免加入集群时被判为"多余事务"
  mysql_root "$port" <<EOF || die "创建集群管理账号失败"
SET SESSION sql_log_bin = 0;
ALTER USER 'root'@'localhost' $au '$ROOT_PASSWORD';
CREATE USER IF NOT EXISTS '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' $au '$CLUSTER_ADMIN_PASSWORD';
ALTER USER '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' $au '$CLUSTER_ADMIN_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' WITH GRANT OPTION;
SET SESSION sql_log_bin = 1;
EOF
  if [ "$rh" != localhost ]; then
    mysql_root "$port" <<EOF || die "设置 root 的远程登录失败"
SET SESSION sql_log_bin = 0;
CREATE USER IF NOT EXISTS 'root'@'$rh' $au '$ROOT_PASSWORD';
ALTER USER 'root'@'$rh' $au '$ROOT_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO 'root'@'$rh' WITH GRANT OPTION;
SET SESSION sql_log_bin = 1;
EOF
  fi
  if [ "$rh" = localhost ]; then
    log_ok "实例 $port 账号初始化完成（root 只能在本机登录；集群管理账号 $CLUSTER_ADMIN_USER@'$ADMIN_HOST'）"
  else
    log_ok "实例 $port 账号初始化完成（root 本机和 $rh 都能登录；集群管理账号 $CLUSTER_ADMIN_USER@'$ADMIN_HOST'）"
  fi
}

stop_instance() {
  local port=$1
  systemctl disable --now "mysqld@$port" >/dev/null 2>&1 || true
  log_ok "实例 $port 已停止并取消开机自启（数据保留在 $(inst_dir "$port")）"
}

run_shell_js() {
  local js="$AGENT_DIR/job.js"
  [ -f "$js" ] || die "缺少 job.js"
  [ -x "$SHELL_LINK/bin/mysqlsh" ] || die "本机没有安装 MySQL Shell"
  "$SHELL_LINK/bin/mysqlsh" --no-wizard --js --file "$js"
}

agent_download() {
  local file=$1 url dest
  shift
  dest="$PKG_CACHE/$file"
  mkdir -p "$PKG_CACHE"
  if [ -f "$dest" ]; then
    log_info "本机已有 $file"
    return 0
  fi
  for url in "$@"; do
    log_info "节点直接下载 $url"
    if command -v curl >/dev/null 2>&1; then
      curl -fsSL --connect-timeout 15 --retry 2 -o "$dest.part" "$url" || { rm -f "$dest.part"; continue; }
    else
      wget -q -T 15 -t 2 -O "$dest.part" "$url" || { rm -f "$dest.part"; continue; }
    fi
    if tar -tf "$dest.part" >/dev/null 2>&1; then
      mv -f "$dest.part" "$dest"
      log_ok "已下载 $file"
      return 0
    fi
    rm -f "$dest.part"
  done
  die "无法下载 ${file}。请在能上网的机器下载后放到中控机 packages/ 目录（见 packages/README.md）"
}

safe_rm_rf() {
  local p=$1
  case $p in
    / | /data | /opt | /usr | /usr/local | /root | /etc | /var | '') die "拒绝删除危险路径: '$p'" ;;
  esac
  rm -rf "$p"
}

# agent_uninstall 是否清除数据(0/1) 是否Router(0/1) 端口...
agent_uninstall() {
  local purge=$1 has_router=$2 port
  shift 2
  for port in "$@"; do
    systemctl disable --now "mysqld@$port" >/dev/null 2>&1 || true
    rm -f "/usr/local/bin/mysql-$port"
    if [ "$purge" = 1 ]; then
      is_uint "$port" || die "端口不合法: $port"
      safe_rm_rf "$(inst_dir "$port")"
      rm -f "$CRED_DIR/$port.cnf"
      log_info "实例 $port 已停止并删除数据"
    else
      log_info "实例 $port 已停止（数据保留）"
    fi
  done
  if [ "$has_router" = 1 ]; then
    systemctl disable --now mysqlrouter >/dev/null 2>&1 || true
    rm -f /etc/systemd/system/mysqlrouter.service
    [ "$purge" = 1 ] && safe_rm_rf "$ROUTER_DIR"
    log_info "Router 已停止"
  fi
  # 只停掉、移走本集群自己的 keepalived 配置：同机别的集群（包括另一套 MySQL 集群）的 VIP 不能动
  if [ "$(keepalived_conf_owner)" = "$(keepalived_owner)" ]; then
    systemctl disable --now keepalived >/dev/null 2>&1 || true
    mv -f /etc/keepalived/keepalived.conf "/etc/keepalived/keepalived.conf.removed.$(date +%s)"
    log_info "keepalived 已停止"
  fi
  if [ "$purge" = 1 ]; then
    local l
    for l in "$BASE_DIR" "$SHELL_LINK" "$ROUTER_BASE"; do
      [ -L "$l" ] && rm -f "$l"
    done
    rm -rf "$OPT_DIR"/mysql-[0-9]* "$OPT_DIR"/mysql-shell-* "$OPT_DIR"/mysql-router-*
    if ! ls "$DATA_ROOT"/*/my.cnf >/dev/null 2>&1; then
      rm -f /etc/systemd/system/mysqld@.service /etc/profile.d/mysql-cluster.sh
    fi
  fi
  systemctl daemon-reload
  log_ok "卸载完成"
}
