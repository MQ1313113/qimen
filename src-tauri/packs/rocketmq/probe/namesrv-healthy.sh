#!/usr/bin/env bash
# 本机的 rmq-namesrv 容器健康吗？0 = 是；1 = 还没有（原因）；2 = 容器不存在（查不出来）
set -uo pipefail
container_state() {
  local st
  st=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$1" 2>/dev/null) || { echo "容器 $1 不存在"; return 2; }
  st=$(printf '%s' "$st" | tr -d '[:space:]')
  case "$st" in healthy|running) return 0 ;; esac
  echo "容器 $1 状态 ${st}$(container_why "$1")；日志在 ${DATA_DIR:-/data/rocketmq}/ 下的 logs-* 目录"
  return 1
}
# container_why <容器名>：容器不健康时，把「为什么」接在状态后面（一行）：有没有在反复重启、是不是内存不够被系统杀掉、
# 进程退出前最后说了什么。只读；什么都查不出来就什么都不说。
# （2026-12-09 用户真机上 rmq-proxy 一直是 starting：只说状态看不出原因，要用户自己上服务器翻日志）
container_why() {
  local info n oom said
  info=$(docker inspect -f '{{.RestartCount}} {{.State.OOMKilled}} {{.State.ExitCode}}' "$1" 2>/dev/null) || return 0
  # shellcheck disable=SC2086
  set -- "$1" $info
  n=${2:-0}; oom=${3:-false}
  case "$n" in ''|*[!0-9]*) n=0 ;; esac
  if [ "$oom" = true ]; then
    printf '%s' "，内存不够、被系统杀掉了（这台服务器上别的服务占的内存太多，或者给它的堆太大）"
  elif [ "$n" -gt 0 ]; then
    printf '%s' "，进程一启动就退出、已经自己重启了 ${n} 次（上次退出码 ${4:-?}）"
  fi
  # 进程最后的输出：优先挑报错的那几行（Java 的异常栈很长，最后几行通常只是调用位置）
  said=$(docker logs --tail 80 "$1" 2>&1 | grep -v -e '^OpenJDK' -e '^[[:space:]]*$' -e '^[[:space:]]*at ' | grep -i -e exception -e error -e 'caused by' -e fail -e 'cannot' -e 'denied' -e 'in use' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  if [ -z "$said" ]; then
    said=$(docker logs --tail 80 "$1" 2>&1 | grep -v -e '^OpenJDK' -e '^[[:space:]]*$' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  fi
  if [ -n "$said" ]; then printf '%s' "；它最后的输出：${said}"; fi
  return 0
}
container_state "rmq-namesrv${QIMEN_SUFFIX:-}"
