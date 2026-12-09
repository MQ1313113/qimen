#!/usr/bin/env bash
# 冒烟测试。在第一台 broker 上以 root 执行：建一个测试 topic，发 10 条消息（要求全部复制到同步副本）再读回来核对，
# 最后删掉测试 topic（SMOKE_KEEP=true 时保留）。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
# ---- 节点清单（每行「内网IP SSH端口 角色 broker组名」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); NODE_COUNT=0
while read -r host _ roles a1 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() { local role=$1 port=$2 sep=${3:-,} i out=""; for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done; echo "$out"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do if [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ]; then SELF=$i; break; fi; done
my_group() { if [ -n "$SELF" ]; then echo "${N_A1[$SELF]}"; fi; }
broker_groups() { local i; for i in $(idx_with_role broker); do echo "${N_A1[$i]}"; done | sort -u; }
group_size() { local i n=0; for i in $(idx_with_role broker); do if [ "${N_A1[$i]}" = "$1" ]; then n=$((n + 1)); fi; done; echo "$n"; }
# ---- mqadmin：在本机的 RocketMQ 容器里以管理员身份执行（凭据是容器里的 tools.yml，不进命令行）----
NS_ADDR=$(hosts_with_role namesrv "${NAMESRV_PORT:-9876}" ";")
# 本机用哪个容器：有 broker 用 broker，其次 namesrv，再次 proxy
# 在哪个容器里跑 mqadmin：本节点担任的角色里**现在在运行的**那个（broker 优先，其次 namesrv、proxy）。
# 只按角色挑不行：单节点部署时这台既是 namesrv 又是 broker，而安装是先起 namesrv、等 Controller 选出 leader、
# 再起 broker——等的时候 broker 的容器还不存在（2026-12-09 用户真机上「No such container: rmq-broker」）
rmq_container() {
  local c want=""
  if my_role broker; then want="$want rmq-broker"; fi
  if my_role namesrv; then want="$want rmq-namesrv"; fi
  want="$want rmq-proxy"
  for c in $want; do
    if [ "$(docker inspect -f '{{.State.Running}}' "$c${QIMEN_SUFFIX:-}" 2>/dev/null | tr -d '[:space:]')" = true ]; then echo "$c${QIMEN_SUFFIX:-}"; return 0; fi
  done
  # 一个都没在运行：还是报出按角色该用的那个，后面的报错才看得懂
  for c in $want; do echo "$c${QIMEN_SUFFIX:-}"; return 0; done
}
# mqadmin 自己的退出码不可靠，调用方一律按输出判断；这里返回非 0 只表示「根本没跑起来」（容器不存在 / 没在运行）
mqadmin() { docker exec "$(rmq_container)" bash -c "cd \$ROCKETMQ_HOME/bin && { ./mqadmin $* 2>&1 | grep -v -e '^OpenJDK' -e 'RocketMQLog:WARN'; true; }"; }
# Controller 的 leader 地址（挨个问每台 namesrv，问到为止）。返回：0 并输出地址；1 还没有选出 leader；2 查不出来
controller_leader() {
  local i out l
  for i in $(idx_with_role namesrv); do
    out=$(mqadmin "getControllerMetaData -a '${N_HOST[$i]}:${CONTROLLER_PORT:-9878}'") || return 2
    l=$(printf '%s\n' "$out" | awk -F'\t' '/#ControllerLeaderAddress/{print $2}' | tr -d ' \r')
    if [ -n "$l" ] && [ "$l" != null ]; then echo "$l"; return 0; fi
  done
  return 1
}
# sync_state <组名>：输出「主地址 同步副本数」（向 Controller leader 查）。返回值同 controller_leader
sync_state() {
  local l out rc=0
  l=$(controller_leader) || rc=$?
  [ $rc -eq 0 ] || return $rc
  out=$(mqadmin "getSyncStateSet -a '$l' -b $1") || return 2
  printf '%s\n' "$out" | awk -F'\t' '/#MasterAddr/{m=$2} /#SyncStateSetNums/{s=$2} END{gsub(/ /,"",m); gsub(/[ \r]/,"",s); print (m==""?"-":m), (s==""?0:s)}'
}
# group_state <组名>：这个 broker 组有主、且同步副本数达到组里的台数。0 是；1 不是（原因）；2 查不出来
group_state() {
  local g=$1 st rc=0 want
  st=$(sync_state "$g") || rc=$?
  if [ $rc -eq 1 ]; then echo "Controller 还没有选出 leader"; return 1; fi
  if [ $rc -ne 0 ]; then echo "查询 broker 组 ${g} 的同步状态失败（容器没在运行？）"; return 2; fi
  want=$(group_size "$g")
  # shellcheck disable=SC2086
  set -- $st
  if [ "${1:--}" = - ] || [ "${1:-}" = null ]; then echo "broker 组 ${g} 还没有选出主"; return 1; fi
  if ! is_uint "${2:-}" || [ "$2" -lt "$want" ]; then echo "broker 组 ${g} 的同步副本 ${2:-0}/${want}（主 $1）"; return 1; fi
  return 0
}
# container_state <容器名>：0 健康；1 不健康；2 容器不存在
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
: "${CLUSTER_NAME:?}"
msgs=10
topic="mq_smoke_$(date +%s)"
token="smoke-$( (LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom 2>/dev/null || true) | head -c 8)"
echo "冒烟测试：创建 ${topic}（每组 4 个读写队列）"
out=$(mqadmin "updateTopic -n '$NS_ADDR' -c $CLUSTER_NAME -t $topic -r 4 -w 4")
printf '%s\n' "$out" | grep -q success || die "创建 topic 失败：$(printf '%s\n' "$out" | tail -2)"
cleanup() {
  if [ "${SMOKE_KEEP:-false}" = true ]; then echo "已保留测试 topic $topic"; return 0; fi
  mqadmin "deleteTopic -n '$NS_ADDR' -c $CLUSTER_NAME -t $topic" >/dev/null 2>&1 || true
  echo "已删除测试 topic $topic"
}
trap cleanup EXIT
sleep 3
sent=0
for ((k = 1; k <= msgs; k++)); do
  out=$(mqadmin "sendMessage -n '$NS_ADDR' -t $topic -p '$token-$k'")
  if printf '%s\n' "$out" | grep -q SEND_OK; then sent=$((sent + 1)); fi
done
[ "$sent" = "$msgs" ] || die "发送成功 ${sent}/${msgs} 条（要求复制到全部同步副本，副本不足时会失败；用「状态」命令看看）"
echo "发送 ${sent} 条全部成功（已复制到同步副本）"
out=$(mqadmin "consumeMessage -n '$NS_ADDR' -t $topic -g mq_smoke_g -c 100")
got=$(printf '%s\n' "$out" | grep -c "BODY: $token-" || true)
[ "$got" -ge "$msgs" ] || die "读回 ${got} 条，期望 ${msgs}"
echo "读回校验一致：${got} 条"
echo "冒烟测试通过：认证、Controller 选主、同步复制与读写正常"
