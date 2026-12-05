#!/usr/bin/env bash
# 节点：识别发行版 / 架构 / glibc，安装运行依赖（在线优先，失败时用离线包）。

version_ge() { [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" = "$2" ]; }

detect_os() {
  OS_ID=unknown OS_NAME=unknown
  if [ -r /etc/os-release ]; then
    OS_ID=$(. /etc/os-release && echo "${ID:-unknown}")
    OS_NAME=$(. /etc/os-release && echo "${PRETTY_NAME:-$OS_ID}")
  fi
  if command -v dnf >/dev/null 2>&1; then PKG_MGR=dnf OS_FAMILY=rhel
  elif command -v yum >/dev/null 2>&1; then PKG_MGR=yum OS_FAMILY=rhel
  elif command -v apt-get >/dev/null 2>&1; then PKG_MGR=apt OS_FAMILY=debian
  else PKG_MGR=none OS_FAMILY=unknown
  fi
  ARCH=$(uname -m)
  [ "$ARCH" = arm64 ] && ARCH=aarch64
  GLIBC_VER=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')
  [ -n "$GLIBC_VER" ] || GLIBC_VER=$(ldd --version 2>/dev/null | head -n 1 | grep -oE '[0-9]+\.[0-9]+$' || true)
  if [ -z "$GLIBC_VER" ]; then GLIBC_FLAVOR=""
  elif version_ge "$GLIBC_VER" 2.28; then GLIBC_FLAVOR=2.28
  elif version_ge "$GLIBC_VER" 2.17; then GLIBC_FLAVOR=2.17
  else GLIBC_FLAVOR=""
  fi
  return 0
}

ldconfig_cmd() { if command -v ldconfig >/dev/null 2>&1; then echo ldconfig; else echo /sbin/ldconfig; fi; }
has_lib() { "$(ldconfig_cmd)" -p 2>/dev/null | grep -q "[[:space:]]$1 "; }

# 在线安装（逐个装，单个包名不存在不影响其他包）。仓库不可达时超时返回失败
pkg_install() {
  local p rc=0
  for p in "$@"; do
    case $PKG_MGR in
      dnf | yum) timeout 300 "$PKG_MGR" -y -q install "$p" >/dev/null 2>&1 || rc=1 ;;
      apt)
        if ! DEBIAN_FRONTEND=noninteractive timeout 300 apt-get -y -q -o Acquire::http::Timeout=15 install "$p" >/dev/null 2>&1; then
          if [ -z "${APT_UPDATED:-}" ]; then
            timeout 300 apt-get -q -o Acquire::http::Timeout=15 update >/dev/null 2>&1 || true
            APT_UPDATED=1
          fi
          DEBIAN_FRONTEND=noninteractive timeout 300 apt-get -y -q install "$p" >/dev/null 2>&1 || rc=1
        fi
        ;;
      *) rc=1 ;;
    esac
  done
  return $rc
}

# 安装离线目录里的 rpm / deb：pkg_install_offline <目录>（目录下有 rpm/ 或 deb/ 子目录）
pkg_install_offline() {
  local dir=$1
  case $OS_FAMILY in
    rhel)
      ls "$dir"/rpm/*.rpm >/dev/null 2>&1 || return 1
      log_info "从 $dir/rpm 离线安装"
      if [ "$PKG_MGR" = dnf ]; then dnf -y -q --disablerepo='*' install "$dir"/rpm/*.rpm
      else yum -y -q --disablerepo='*' localinstall "$dir"/rpm/*.rpm
      fi
      ;;
    debian)
      ls "$dir"/deb/*.deb >/dev/null 2>&1 || return 1
      log_info "从 $dir/deb 离线安装"
      dpkg -i "$dir"/deb/*.deb
      ;;
    *) return 1 ;;
  esac
}

# MySQL 通用二进制包需要 libaio、libnuma、xz（解压）
install_deps() {
  detect_os
  local missing="" pkgs="" lib
  has_lib libaio.so.1 || missing="$missing aio"
  has_lib libnuma.so.1 || missing="$missing numa"
  command -v xz >/dev/null 2>&1 || missing="$missing xz"
  if [ -z "$missing" ]; then
    log_info "运行依赖已满足"
    return 0
  fi
  case $OS_FAMILY in
    rhel)
      case $missing in *aio*) pkgs="$pkgs libaio" ;; esac
      case $missing in *numa*) pkgs="$pkgs numactl-libs" ;; esac
      case $missing in *xz*) pkgs="$pkgs xz" ;; esac
      ;;
    debian)
      # Ubuntu 24.04 起 libaio1 改名为 libaio1t64
      case $missing in *aio*) pkgs="$pkgs libaio1t64 libaio1" ;; esac
      case $missing in *numa*) pkgs="$pkgs libnuma1" ;; esac
      case $missing in *xz*) pkgs="$pkgs xz-utils" ;; esac
      ;;
  esac
  log_info "安装依赖:$pkgs"
  # shellcheck disable=SC2086
  pkg_install $pkgs || true
  fix_libaio_t64
  if ! has_lib libaio.so.1 || ! has_lib libnuma.so.1 || ! command -v xz >/dev/null 2>&1; then
    log_warn "在线安装依赖失败，尝试离线包 $OPT_DIR/packages/deps"
    pkg_install_offline "$OPT_DIR/packages/deps" || true
    fix_libaio_t64
  fi
  for lib in libaio.so.1 libnuma.so.1; do
    has_lib "$lib" || die "缺少 ${lib}，且无法自动安装。请把对应 rpm/deb 放到中控机 packages/deps/ 后重试（见 packages/README.md）"
  done
  command -v xz >/dev/null 2>&1 || die "缺少 xz 命令，无法解压安装包"
  log_ok "运行依赖安装完成"
}

# Ubuntu 24.04 的 libaio1t64 只提供 libaio.so.1t64，mysqld 需要 libaio.so.1
fix_libaio_t64() {
  local ldc t64
  has_lib libaio.so.1 && return 0
  ldc=$(ldconfig_cmd)
  t64=$("$ldc" -p 2>/dev/null | awk '/libaio\.so\.1t64 /{print $NF; exit}')
  if [ -n "$t64" ]; then
    ln -sf "$t64" "$(dirname "$t64")/libaio.so.1"
    "$ldc"
    log_info "已创建 libaio.so.1 → $t64 兼容链接"
  fi
  return 0
}
