#!/usr/bin/env bash
# 公共函数：日志 / 校验 / 数值小工具。
# 中控机和数据库节点共用；中控机可能是 macOS（bash 3.2），不要用关联数组、mapfile、${var,,} 等 bash4 语法。

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  C_RED=$'\033[31m' C_GREEN=$'\033[32m' C_YELLOW=$'\033[33m' C_BLUE=$'\033[36m' C_RESET=$'\033[0m'
else
  C_RED='' C_GREEN='' C_YELLOW='' C_BLUE='' C_RESET=''
fi
LOG_PREFIX=${LOG_PREFIX:-}

_log() {
  local level=$1 color=$2
  shift 2
  printf '%s%s [%s]%s %s%s\n' "$color" "$(date '+%F %T')" "$level" "${LOG_PREFIX:+ $LOG_PREFIX}" "$*" "$C_RESET"
}
log_info()  { _log INFO  "$C_BLUE" "$@"; }
log_ok()    { _log OK    "$C_GREEN" "$@"; }
log_warn()  { _log WARN  "$C_YELLOW" "$@" >&2; }
log_error() { _log ERROR "$C_RED" "$@" >&2; }
DIED=""
die() { log_error "$@"; DIED=1; exit 1; }

# set -e 触发的退出默认没有任何提示：ERR 只记录最后失败的命令（在 $(...) 子 shell 里记录不影响主进程），
# 退出时若不是 die 主动退出，再把它打印出来。ON_EXIT_CLEANUP 为退出时要执行的清理命令。
_on_exit() {
  local rc=$?
  [ -n "${ON_EXIT_CLEANUP:-}" ] && eval "$ON_EXIT_CLEANUP"
  if [ "$rc" -ne 0 ] && [ -z "$DIED" ] && [ -n "${ERR_INFO:-}" ]; then
    log_error "意外退出（${ERR_INFO}，退出码 ${rc}）"
  fi
  exit "$rc"
}
install_err_trap() {
  set -E
  trap 'ERR_INFO="${FUNCNAME[0]:-main}: $BASH_COMMAND"' ERR
  trap _on_exit EXIT
}

is_uint() { case $1 in '' | *[!0-9]*) return 1 ;; *) return 0 ;; esac; }

is_ipv4() {
  local ip=$1 o
  [[ $ip =~ ^[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}$ ]] || return 1
  for o in ${ip//./ }; do
    [ "$o" -le 255 ] || return 1
  done
  return 0
}

# in_list 值 列表...
in_list() {
  local needle=$1 x
  shift
  for x in "$@"; do
    [ "$x" = "$needle" ] && return 0
  done
  return 1
}

count_words() { echo $#; }

min() { if [ "$1" -lt "$2" ]; then echo "$1"; else echo "$2"; fi; }
max() { if [ "$1" -gt "$2" ]; then echo "$1"; else echo "$2"; fi; }
# clamp 值 下限 上限
clamp() { min "$(max "$1" "$2")" "$3"; }

# 生成只含字母数字的随机密码（前缀保证满足常见密码策略：大小写 + 数字 + 符号）
gen_password() {
  local len=${1:-20} p
  p=$(LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom 2>/dev/null | head -c "$len")
  printf 'Aa1_%s' "$p"
}

# 密码允许的字符：避开引号、反斜杠、$、空格等在 SQL / shell / 配置文件中需要转义的字符
is_safe_password() { [[ $1 =~ ^[A-Za-z0-9_@#%^*+=.,:~!-]{8,64}$ ]]; }

# ip:port 拆分
hp_host() { echo "${1%:*}"; }
hp_port() { echo "${1##*:}"; }

# 用 @KEY@ 占位符渲染模板：render_tpl 模板 KEY=VALUE...
render_tpl() {
  local tpl=$1 kv expr=""
  shift
  for kv in "$@"; do
    expr="${expr}s|@${kv%%=*}@|${kv#*=}|g;"
  done
  sed "$expr" "$tpl"
}
