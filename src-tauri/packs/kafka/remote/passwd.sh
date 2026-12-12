#!/usr/bin/env bash
# 修改账号密码。由 Qimen 的部署引擎经标准输入送到节点上以 root 执行。
#   passwd.sh change   在第一台 broker 上：ACCOUNT=app 时到 Kafka 里把业务账号的 SCRAM 密码改成 NEW_PASSWORD，
#                      并用新密码真的登录一次；账号不存在就新建并授权。ACCOUNT=ui 时这里只做检查。
#   passwd.sh ui       在管理界面节点上（配置已经按新密码重新生成之后）：重建管理界面的容器，用新密码登录验证。
# 这一步成功之后引擎才把新密码存进部署；后面的「生成配置」「同步配置」会把节点上各个文件里的密码换成新的。
# 管理员账号不在这里改：它同时是 broker 之间、controller 之间互相认证用的账号，见 README。
set -euo pipefail
# ---- 节点清单（每行「内网IP SSH端口 角色 node_id 机架」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); N_A2=(); NODE_COUNT=0
while read -r host _ roles a1 a2 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}; N_A2[NODE_COUNT]=${a2:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() { local role=$1 port=$2 sep=${3:-,} i out=""; for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done; echo "$out"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }
# 本节点在清单里的下标和 node_id
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ] && { SELF=$i; break; }; done
my_nid() { [ -n "$SELF" ] && echo "${N_A1[$SELF]}"; }
# ---- Kafka 命令行工具：在本机的 kafka 容器里以管理员身份执行（凭据在容器里挂载的 admin.properties，不进命令行）----
# docker exec 会继承容器的环境变量，而 Kafka 的每个命令行工具都会把这三个变量加到自己的 JVM 上，所以先去掉：
#   KAFKA_OPTS 带着监控用的 -javaagent，工具也会去监听同一个指标端口，端口已被 broker 占着，工具直接起不来；
#   KAFKA_HEAP_OPTS / KAFKA_JVM_PERFORMANCE_OPTS 是给 broker 的堆大小，每查一次都要先占满同样大的内存。
kcli() { docker exec "kafka${QIMEN_SUFFIX:-}" bash -c "unset KAFKA_OPTS KAFKA_HEAP_OPTS KAFKA_JVM_PERFORMANCE_OPTS; cd /opt/kafka/bin && $*"; }
BOOTSTRAP=$(hosts_with_role broker "${BROKER_PORT:-9092}")
ADMIN="--bootstrap-server $BOOTSTRAP --command-config /etc/kafka/mq/admin.properties"
# 未同步分区数。查询本身失败（broker 连不上、认证失败、超时）时返回非 0、不输出数字：
# 不能把「没查到」当成「0 个未同步分区」，否则滚动重启的健康闸门就形同虚设。
urp_count() { local out; out=$(kcli "./kafka-topics.sh $ADMIN --describe --under-replicated-partitions 2>/dev/null") || return 1; printf '%s\n' "$out" | grep -c 'Partition:' || true; }
# 所有 controller 均为 Leader / Follower 且复制延迟 < 1000。返回：0 是；1 不是；2 查不出来
quorum_state() {
  local out n
  out=$(kcli "./kafka-metadata-quorum.sh $ADMIN describe --replication" 2>/dev/null) || return 2
  n=$(printf '%s\n' "$out" | awk 'NR>1 && ($NF=="Leader" || $NF=="Follower") && $4 < 1000' | wc -l | tr -d ' ')
  [ "$n" -eq "$(count_role controller)" ] && return 0
  echo "KRaft 仲裁里状态正常的 controller 只有 ${n}/$(count_role controller) 个"
  return 1
}
# 本节点的 broker 已注册到集群。返回：0 是；1 还没有；2 查不出来
registered_state() {
  local out
  out=$(kcli "./kafka-broker-api-versions.sh $ADMIN 2>/dev/null") || return 2
  printf '%s\n' "$out" | grep -q "(id: $(my_nid) rack" && return 0
  echo "broker $(my_nid) 还没有注册到集群"
  return 1
}
container_state() { # 返回：0 健康；1 不健康；2 容器不存在
  local st
  st=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "kafka${QIMEN_SUFFIX:-}" 2>/dev/null) || { echo "容器 kafka${QIMEN_SUFFIX:-} 不存在"; return 2; }
  case "$st" in healthy|running) return 0 ;; esac
  echo "容器状态 ${st}；日志：docker logs kafka${QIMEN_SUFFIX:-} 或 ${DATA_DIR:-/data/kafka}/logs/"
  return 1
}
die() { echo "$*" >&2; exit 1; }
action=${1:-change}
ACCOUNT=${ACCOUNT:-app}
NEW=${NEW_PASSWORD:-}
C="kafka${QIMEN_SUFFIX:-}"
TRIES=${QIMEN_PASSWD_TRIES:-10}   # 只给离线测试用：新密码最多试几次（密码要一点时间才传到每台 broker）
STEP=${QIMEN_PASSWD_STEP:-2}
UI_WAIT=${QIMEN_UI_WAIT_SECS:-240}
KENV='unset KAFKA_OPTS KAFKA_HEAP_OPTS KAFKA_JVM_PERFORMANCE_OPTS'
safe_name() { case "$2" in '' | *[!A-Za-z0-9_.-]*) die "$1「$2」写法不对（只能含字母、数字和 _ . -）。没有改任何东西" ;; esac; }
safe_password() {
  case "$2" in '' | *[!A-Za-z0-9_@+.:-]*) die "$1 里有不能用的字符（只能含字母、数字和 _ @ + . : -）。没有改任何东西" ;; esac
  if [ "${#2}" -lt 6 ]; then die "$1 至少 6 位。没有改任何东西"; fi
}
tail_of() { printf '%s\n' "$1" | grep -v '^[[:space:]]*$' | tail -n 2 | cut -c1-300 | tr '\n' ' ' || true; }

# 账号在不在（有没有 SCRAM-SHA-512 的凭据）。返回：0 在；1 不在；2 查不出来（原因在 SCRAM_SAID 里）
scram_exists() {
  SCRAM_SAID=""
  if ! SCRAM_SAID=$(kcli "./kafka-configs.sh $ADMIN --describe --entity-type users --entity-name $1" 2>&1); then return 2; fi
  case "$SCRAM_SAID" in *"user-principal '$1'"*SCRAM-SHA-512*) return 0 ;; esac
  return 1
}
# scram_set <账号> <密码>：密码从标准输入进容器，在容器里落成一个只有自己能读的临时文件交给 kafka-configs（--add-config-file），
# 用完就删。它不出现在服务器上 docker 的命令行里，也不出现在容器里 kafka-configs 的命令行里。
# 文件里写的是「SCRAM-SHA-512=password=…」：走文件时 kafka-configs 不去方括号（方括号是 --add-config 那种写法才有的）。
scram_set() {
  printf 'SCRAM-SHA-512=password=%s\n' "$2" | docker exec -i "$C" bash -c "$KENV; umask 077; f=\$(mktemp /tmp/.qimen-scram.XXXXXX) || exit 97; trap 'rm -f \"\$f\"' EXIT; cat >\"\$f\"; cd /opt/kafka/bin && ./kafka-configs.sh $ADMIN --alter --add-config-file \"\$f\" --entity-type users --entity-name $1" 2>&1
}
scram_delete() { kcli "./kafka-configs.sh $ADMIN --alter --delete-config SCRAM-SHA-512 --entity-type users --entity-name $1" >/dev/null 2>&1; }
# login_ok <账号> <密码>：真的用这个账号密码连一次集群（列 topic）。客户端配置照管理员那份抄（协议、TLS 都一样），只换登录那一行
login_once() {
  printf 'sasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required username="%s" password="%s";\n' "$1" "$2" \
    | docker exec -i "$C" bash -c "$KENV; umask 077; f=\$(mktemp /tmp/.qimen-login.XXXXXX) || exit 97; trap 'rm -f \"\$f\"' EXIT; grep -v '^sasl.jaas.config=' /etc/kafka/mq/admin.properties >\"\$f\" || exit 97; cat >>\"\$f\"; cd /opt/kafka/bin && ./kafka-topics.sh --bootstrap-server $BOOTSTRAP --command-config \"\$f\" --list" >/dev/null 2>&1
}
login_ok() {
  local n=0
  while :; do
    if login_once "$1" "$2"; then return 0; fi
    n=$((n + 1))
    if [ "$n" -ge "$TRIES" ]; then return 1; fi
    sleep "$STEP"
  done
}
grant_app() {
  kcli "./kafka-acls.sh $ADMIN --add --allow-principal User:$APP_USER --operation All --topic '*' --group '*' --transactional-id '*' >/dev/null" || return 1
  kcli "./kafka-acls.sh $ADMIN --add --allow-principal User:$APP_USER --operation IdempotentWrite --operation Describe --cluster >/dev/null" || return 1
}

change_app() {
  local existed=0 rc=0 out why
  safe_name "业务账号" "${APP_USER:-}"
  if why=$(container_state); then :; else die "这台 broker 上的 Kafka 没有在正常运行（${why}）。没有改任何东西"; fi
  scram_exists "$APP_USER" || rc=$?
  case "$rc" in
    0) existed=1; echo "业务账号 ${APP_USER}：改密码" ;;
    1) echo "Kafka 里没有业务账号 ${APP_USER}（在「编辑部署」里改过账号名？）：新建它，并授和原来一样的权限" ;;
    *) die "查不了 Kafka 里的账号（用管理员登录不了？部署里保存的管理员密码和集群里的不一样时就会这样）：$(tail_of "$SCRAM_SAID")。没有改任何东西" ;;
  esac
  if ! out=$(scram_set "$APP_USER" "$NEW"); then
    if [ "$existed" = 1 ]; then die "改密码没有成功：$(tail_of "$out")。业务账号 ${APP_USER} 的密码还是原来的"; fi
    die "新建账号没有成功：$(tail_of "$out")。没有改任何东西"
  fi
  if ! login_ok "$APP_USER" "$NEW"; then
    if [ "$existed" = 1 ]; then
      if [ -n "${APP_PASSWORD:-}" ] && scram_set "$APP_USER" "$APP_PASSWORD" >/dev/null 2>&1 && login_ok "$APP_USER" "$APP_PASSWORD"; then
        die "新密码设进去了，但用它登录不了 Kafka。已经改回 Qimen 里保存的那个密码（核对过能登录），等于没有改"
      fi
      die "新密码设进去了，但用它登录不了 Kafka，改回原来的密码也没有成功：现在 Kafka 里业务账号 ${APP_USER} 的密码可能是刚才的新密码，而 Qimen 里保存的还是旧的。先点「状态」看集群是不是正常，再点一次「修改账号密码」（填一个新密码）把两边对齐"
    fi
    if scram_delete "$APP_USER"; then die "账号 ${APP_USER} 建出来了，但用它登录不了 Kafka。已经把它删掉，等于没有改"; fi
    die "账号 ${APP_USER} 建出来了，但用它登录不了 Kafka，删也没删掉：它现在留在 Kafka 里（密码是刚才的新密码，Qimen 里没有保存）。再点一次「修改账号密码」会把它的密码重设"
  fi
  if [ "$existed" = 0 ]; then
    if ! grant_app; then
      if scram_delete "$APP_USER"; then die "账号 ${APP_USER} 建出来了，但授权没有成功。已经把它删掉，等于没有改"; fi
      die "账号 ${APP_USER} 建出来了，但授权没有成功，删也没删掉：它现在留在 Kafka 里、什么权限都没有。再点一次「修改账号密码」会重新授权"
    fi
    echo "已新建业务账号 ${APP_USER} 并授权（全部 topic / 消费组 / 事务 ID）。原来那个名字的账号还在 Kafka 里、密码没变：不用了的话要手工删（kafka-configs.sh --alter --delete-config SCRAM-SHA-512 --entity-type users --entity-name <旧账号>，并用 kafka-acls.sh 去掉它的权限）"
  fi
  echo "业务账号 ${APP_USER} 的密码已经改好，用新密码登录验证通过。马上生效，不用重启；正在用旧密码的业务系统下次连接（或重新认证）时会被拒绝，要跟着改"
}

change_ui() {
  if [ "$(count_role ui)" -lt 1 ]; then die "这个部署没有「管理界面」节点，没有管理界面账号可改。没有改任何东西"; fi
  echo "管理界面的账号密码写在它的启动配置里：后面的步骤重新生成配置，再重建管理界面的容器，然后用新密码登录验证"
}

# 管理界面：0 新密码能登录；1 密码不对；2 连不上
ui_login() {
  local host=127.0.0.1 hdr code loc
  if [ "${QIMEN_LAYOUT:-}" = local ]; then host=${QIMEN_NODE_HOST:-127.0.0.1}; fi
  # 账号密码经标准输入交给 curl（-K -），不上命令行
  hdr=$(printf 'url = "http://%s:%s/login"\ndata-urlencode = "username=%s"\ndata-urlencode = "password=%s"\n' "$host" "${UI_PORT:-8080}" "$1" "$2" \
    | curl -sS -m 10 -o /dev/null -D - -K - 2>/dev/null) || return 2
  code=$(printf '%s\n' "$hdr" | awk 'NR == 1 { print $2 }')
  loc=$(printf '%s\n' "$hdr" | tr -d '\r' | awk 'tolower($1) == "location:" { print $2 }' | tail -n 1)
  case "$code" in
    30[1-8]) case "$loc" in *error*) return 1 ;; esac; return 0 ;;
  esac
  return 2
}
apply_ui() {
  if [ "$ACCOUNT" != ui ]; then echo "这次改的不是管理界面账号，这一步不用做"; return 0; fi
  safe_name "管理界面账号" "${UI_USER:-}"
  [ -n "${BASE_DIR:-}" ] || die "缺少 BASE_DIR"
  [ -f "$BASE_DIR/docker-compose.yml" ] || die "${BASE_DIR}/docker-compose.yml 不在（这台节点还没有安装）。新密码已经保存在 Qimen 里，装好之后就是它"
  ( cd "$BASE_DIR" && docker compose up -d --force-recreate kafka-ui ) >/dev/null || die "重建管理界面的容器没有成功（docker compose up）。配置里已经是新密码：再点一次「滚动重启」，起来之后就是新密码"
  if ! command -v curl >/dev/null 2>&1; then
    echo "管理界面已经按新密码重建。这台服务器上没有 curl，没法替你登录验证：请自己用新密码登录一次"
    return 0
  fi
  local i=0 rc
  while :; do
    rc=0; ui_login "$UI_USER" "$NEW" || rc=$?
    case "$rc" in
      0) echo "管理界面账号 ${UI_USER} 的密码已经改好：容器已重建，用新密码登录验证通过"; return 0 ;;
      1) die "管理界面已经按新配置重建，但用新密码登录不了（配置里和 Qimen 里保存的都已经是新密码）。点「更新配置」再点「滚动重启」重新生成一遍；还不行看容器的输出：docker logs kafka-ui${QIMEN_SUFFIX:-}" ;;
    esac
    if [ "$i" -ge "$UI_WAIT" ]; then die "管理界面重建后等了 ${UI_WAIT} 秒还连不上，没法验证新密码（配置里和 Qimen 里保存的都已经是新密码；它起来之后就是新密码）。看容器的输出：docker logs kafka-ui${QIMEN_SUFFIX:-}"; fi
    sleep "$STEP"; i=$((i + STEP))
  done
}

case "$action" in
  change)
    safe_password "新密码" "$NEW"
    case "$ACCOUNT" in
      app) change_app ;;
      ui) change_ui ;;
      *) die "不认识的账号：${ACCOUNT}（只支持 app / ui）。没有改任何东西" ;;
    esac
    ;;
  ui) safe_password "新密码" "$NEW"; apply_ui ;;
  *) die "passwd.sh：只认 change / ui" ;;
esac
