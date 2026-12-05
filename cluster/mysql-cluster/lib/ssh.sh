#!/usr/bin/env bash
# 中控机：在节点上执行命令 / 传文件 / 运行节点 agent。节点是中控机本身时不走 SSH。

detect_local_ips() {
  LOCAL_IPS="127.0.0.1"
  if command -v ip >/dev/null 2>&1; then
    LOCAL_IPS="$LOCAL_IPS $(ip -o -4 addr show 2>/dev/null | awk '{split($4, a, "/"); print a[1]}' | tr '\n' ' ')"
  elif command -v ifconfig >/dev/null 2>&1; then
    LOCAL_IPS="$LOCAL_IPS $(ifconfig 2>/dev/null | awk '/inet /{sub("addr:", "", $2); print $2}' | tr '\n' ' ')"
  fi
}

is_local_host() { in_list "$1" $LOCAL_IPS; }

init_ssh() {
  local hostkey=accept-new
  # OpenSSH < 7.6 不支持 accept-new
  ssh -G -o StrictHostKeyChecking=accept-new 127.0.0.1 >/dev/null 2>&1 || hostkey=no
  SSH_OPTS="-o StrictHostKeyChecking=$hostkey -o ConnectTimeout=10 -o ServerAliveInterval=30 -o ServerAliveCountMax=10"
  # 不用 ControlPersist：后台 master 进程会继承 $(...) 的管道，导致命令替换卡住
  SSH_OPTS="$SSH_OPTS -o LogLevel=ERROR -p $SSH_PORT"
  [ -n "${SSH_KEY:-}" ] && SSH_OPTS="$SSH_OPTS -i $SSH_KEY"
  if [ -n "${SSH_PASSWORD:-}" ]; then
    command -v sshpass >/dev/null 2>&1 || die "配置了 SSH_PASSWORD 但没有安装 sshpass（推荐改用 ssh-copy-id 免密登录）"
    export SSHPASS=$SSH_PASSWORD
    SSH_CMD="sshpass -e ssh"
  else
    SSH_CMD="ssh"
    SSH_OPTS="$SSH_OPTS -o BatchMode=yes"
  fi
  if [ "$SSH_USER" = root ]; then REMOTE_SUDO=""; else REMOTE_SUDO="sudo -n "; fi
  if [ "$(id -u)" = 0 ]; then LOCAL_SUDO=""; else LOCAL_SUDO="sudo -n "; fi
}

# node_exec 主机 命令：以 root 身份在节点上用 bash 执行一行命令；标准输入透传
node_exec() {
  local host=$1 cmd=$2
  if is_local_host "$host"; then
    ${LOCAL_SUDO}bash -c "$cmd"
  else
    # shellcheck disable=SC2086
    $SSH_CMD $SSH_OPTS "$SSH_USER@$host" "${REMOTE_SUDO}bash -c $(printf '%q' "$cmd")"
  fi
}

# 打包下发给节点的脚本（lib/ templates/ node.env，以及 mgr 操作时的 job.js）
bundle_stream() {
  local extra=""
  [ "$(tar --version 2>/dev/null | head -n 1 | grep -c bsdtar)" = 1 ] && extra="--no-xattrs --no-mac-metadata"
  # shellcheck disable=SC2086
  (cd "$STAGE_DIR" && COPYFILE_DISABLE=1 tar $extra -czf - .)
}

# run_agent 主机 动作 [参数...]：把脚本包流式传到节点临时目录执行，结束后删除（含密码的 node.env 不落盘残留）
run_agent() {
  local host=$1 args="" a
  shift
  for a in "$@"; do args="$args $(printf '%q' "$a")"; done
  local cmd="d=\$(mktemp -d /tmp/mysql-cluster.XXXXXX) || exit 1; trap 'rm -rf \"\$d\"' EXIT; chmod 700 \"\$d\"; tar -xzf - -C \"\$d\" 2>/dev/null || { echo '脚本包解压失败' >&2; exit 1; }; NODE_HOST=$host NO_COLOR=${NO_COLOR:-} bash \"\$d/lib/agent.sh\"$args"
  bundle_stream | node_exec "$host" "$cmd"
}

# push_file 主机 本地文件 远端目录：大小一致则跳过
push_file() {
  local host=$1 src=$2 dir=$3 name size rsize qd qf
  name=$(basename "$src")
  size=$(wc -c <"$src" | tr -d ' ')
  qd=$(printf '%q' "$dir") qf=$(printf '%q' "$dir/$name")
  rsize=$(node_exec "$host" "stat -c %s $qf 2>/dev/null || echo 0" </dev/null)
  if [ "$rsize" = "$size" ]; then
    log_info "$host 已有 ${name}，跳过传输"
    return 0
  fi
  log_info "传输 $name → $host:${dir}（$((size / 1024 / 1024)) MB）"
  node_exec "$host" "mkdir -p $qd && cat > $qf.part && mv -f $qf.part $qf" <"$src"
}

# push_dir 主机 本地目录 远端目录：目录下的文件逐个传（离线依赖包用）
push_dir() {
  local host=$1 src=$2 dst=$3 f
  [ -d "$src" ] || return 0
  for f in "$src"/*; do
    [ -f "$f" ] || continue
    push_file "$host" "$f" "$dst" || return 1
  done
}

host_reachable() { node_exec "$1" "true" </dev/null >/dev/null 2>&1; }

# run_parallel 函数 主机...：每台主机执行一次函数，日志写到 $LOG_DIR/<主机>.<函数>.log
run_parallel() {
  local func=$1 host item pid failed="" logf rc
  shift
  if [ "$PARALLEL" != 1 ] || [ $# -le 1 ]; then
    for host in "$@"; do
      logf="$LOG_DIR/$host.$func.log"
      set +e
      (set -e -o pipefail; LOG_PREFIX="[$host]" "$func" "$host" 2>&1 | tee -a "$logf")
      rc=$?
      set -e
      [ $rc -eq 0 ] || failed="$failed $host"
    done
  else
    local pids=""
    for host in "$@"; do
      (set -e; LOG_PREFIX="[$host]" "$func" "$host") >"$LOG_DIR/$host.$func.log" 2>&1 &
      pids="$pids $!:$host"
    done
    log_info "并行执行 ${func}（$# 台），实时日志: tail -f $LOG_DIR/*.$func.log"
    for item in $pids; do
      pid=${item%%:*} host=${item#*:}
      if wait "$pid"; then
        log_ok "$host 完成"
      else
        failed="$failed $host"
        log_error "$host 失败，日志最后 30 行（完整日志 $LOG_DIR/$host.$func.log）："
        tail -n 30 "$LOG_DIR/$host.$func.log" >&2
      fi
    done
  fi
  [ -z "$failed" ] || die "以下节点执行失败:$failed"
}
