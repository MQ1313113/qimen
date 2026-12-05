#!/usr/bin/env bash
# 中控机：安装包命名 / 下载 / 分发。统一使用官方通用二进制 tarball，RPM 系和 DEB 系同一套流程。

# pkg_file 产品(server|shell|router) 架构(x86_64|aarch64) glibc(2.28|2.17)
pkg_file() {
  local p=$1 arch=$2 g=$3 v=$MYSQL_VERSION sa
  case $p in
    server) echo "mysql-$v-linux-glibc$g-$arch.tar.xz" ;;
    router) echo "mysql-router-$v-linux-glibc$g-$arch.tar.xz" ;;
    shell)
      if [ "$arch" = aarch64 ]; then sa=arm-64bit; else sa=x86-64bit; fi
      echo "mysql-shell-$v-linux-glibc$g-$sa.tar.gz"
      ;;
  esac
}

# 下载地址候选（依次尝试）：镜像 → 官方 CDN（只有最新小版本）→ 官方归档（所有历史版本）
pkg_urls() {
  local p=$1 f=$2 sub pid
  case $p in
    server) sub="MySQL-${MYSQL_VERSION%.*}" pid=23 ;;
    shell) sub="MySQL-Shell" pid=43 ;;
    router) sub="MySQL-Router" pid=41 ;;
  esac
  echo "${MYSQL_MIRROR%/}/$sub/$f"
  [ "${MYSQL_MIRROR%/}" = "https://cdn.mysql.com/Downloads" ] || echo "https://cdn.mysql.com/Downloads/$sub/$f"
  echo "https://downloads.mysql.com/archives/get/p/$pid/file/$f"
}

download_url() {
  local url=$1 out=$2
  if command -v curl >/dev/null 2>&1; then
    curl -fL --connect-timeout 15 --retry 2 --progress-bar -o "$out" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -nv -T 15 -t 2 -O "$out" "$url"
  else
    log_error "中控机没有 curl / wget"
    return 1
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}'; else shasum -a 256 "$1" | awk '{print $1}'; fi
}

# 完整性校验：packages/SHA256SUMS 里有记录就核对哈希，否则至少确认压缩包能完整读出
verify_tarball() {
  local f=$1 name=$2 want
  if [ -f "$PKG_DIR/SHA256SUMS" ]; then
    want=$(awk -v n="$name" '$2 == n || $2 == "*"n {print $1}' "$PKG_DIR/SHA256SUMS")
    if [ -n "$want" ]; then
      [ "$(sha256_of "$f")" = "$want" ] || { log_error "$name SHA256 不匹配"; return 1; }
      return 0
    fi
  fi
  tar -tf "$f" >/dev/null 2>&1 || { log_error "$name 压缩包不完整"; return 1; }
}

# ensure_pkg 产品 文件名：确保 packages/ 中有这个包。返回 1 表示中控机拿不到
ensure_pkg() {
  local p=$1 f=$2 path="$PKG_DIR/$2" url
  [ -f "$path" ] && return 0
  if [ "$INSTALL_MODE" = offline ]; then
    log_error "离线模式缺少安装包: packages/${f}（下载地址见 packages/README.md）"
    return 1
  fi
  for url in $(pkg_urls "$p" "$f"); do
    log_info "下载 $url"
    if download_url "$url" "$path.part" && verify_tarball "$path.part" "$f"; then
      mv -f "$path.part" "$path"
      log_ok "已下载 $f"
      return 0
    fi
    rm -f "$path.part"
  done
  return 1
}

# 读取节点的架构和 glibc（precheck 时缓存到 .state/facts/<主机>）
# 缓存也每次校验：precheck 失败时可能留下 GLIBC= 空行，不能只校验新抓取的结果
host_fact() {
  local host=$1 key=$2 f="$STATE_DIR/facts/$1"
  if [ ! -s "$f" ] || ! grep -q '^GLIBC=2' "$f"; then
    run_agent "$host" facts </dev/null | grep -E '^(ARCH|GLIBC)=' >"$f.tmp" || true
    if ! grep -q '^GLIBC=2' "$f.tmp"; then
      rm -f "$f.tmp" "$f"
      die "$host 无法获取系统信息（SSH 不通，或 glibc 低于 2.17）"
    fi
    mv -f "$f.tmp" "$f"
  fi
  sed -n "s/^$key=//p" "$f"
}

# 注意：host_fact 里的 die 在 $(...) 子 shell 中只结束子 shell，本函数必须自己检查返回值，
# 否则空值会被拼成 mysql-8.4.6-linux-glibc-.tar.xz 继续下载、部署
host_pkg_file() {
  local host=$1 p=$2 arch glibc
  arch=$(host_fact "$host" ARCH) || return 1
  glibc=$(host_fact "$host" GLIBC) || return 1
  [ -n "$arch" ] && [ -n "$glibc" ] || return 1
  pkg_file "$p" "$arch" "$glibc"
}

# prefetch_packages 主机列表 产品...：中控机预先下载所有需要的包；拿不到的记入 NODE_FETCH，由节点自己下载
prefetch_packages() {
  local hosts=$1 h p f done_list=""
  shift
  for h in $hosts; do
    for p in "$@"; do
      f=$(host_pkg_file "$h" "$p") || die "$h 的系统信息不完整，无法确定安装包（先执行 ./deploy.sh precheck）"
      in_list "$f" $done_list && continue
      done_list="$done_list $f"
      if ! ensure_pkg "$p" "$f"; then
        [ "$INSTALL_MODE" = offline ] && die "缺少离线安装包，终止"
        log_warn "中控机无法下载 ${f}，将尝试由各节点直接联网下载"
      fi
    done
  done
}

# deliver_pkg 主机 产品：把安装包放到节点的 $OPT_DIR/packages/
deliver_pkg() {
  local host=$1 p=$2 f
  f=$(host_pkg_file "$host" "$p") || return 1
  if [ -f "$PKG_DIR/$f" ]; then
    push_file "$host" "$PKG_DIR/$f" "$OPT_DIR/packages"
  else
    # shellcheck disable=SC2046
    run_agent "$host" download "$f" $(pkg_urls "$p" "$f") </dev/null
  fi
}

# 离线依赖（libaio / numactl / keepalived 的 rpm、deb）按需推送
push_offline_deps() {
  local host=$1
  push_dir "$host" "$PKG_DIR/deps/rpm" "$OPT_DIR/packages/deps/rpm" &&
    push_dir "$host" "$PKG_DIR/deps/deb" "$OPT_DIR/packages/deps/deb" || return 1
  if [ -n "$VIP" ] && is_router_host "$host"; then
    push_dir "$host" "$PKG_DIR/keepalived/rpm" "$OPT_DIR/packages/keepalived/rpm" &&
      push_dir "$host" "$PKG_DIR/keepalived/deb" "$OPT_DIR/packages/keepalived/deb" || return 1
  fi
  return 0
}
