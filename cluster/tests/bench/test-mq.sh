#!/bin/bash
# MQ 包离线回归：
#   Kafka     默认开启监控时命令行查询要能用；滚动重启前后的「未同步分区」闸门（查询失败 ≠ 0）
#   RabbitMQ  带 VIP 的 push / check / down / restart：keepalived 归属保护、网卡检查、先整体预检再分发、
#             去掉 VIP 后让出、口令派生、Erlang cookie 下发、失败要传到退出码
# 用法：test-mq.sh <包目录> [原件目录]。不连接任何真实主机。原件只用于对照，不给就跳过对照。
set -u
R=${QIMEN_BENCH:?请通过 cluster/tests/run-all.sh 运行}
NEW=$1; ORIG=${2:-}
ORIG_PATH=$PATH
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
OUT=$R/mq-out.txt

mk() { # $1=标签 $2=包目录
  [ -n "${1:-}" ] || exit 1
  S=$R/$1; rm -rf "$S" "$R/nodes-$1" "$R/state-$1"; mkdir -p "$S" "$R/nodes-$1" "$R/state-$1"
  cp -R "$2" "$S/mq-cluster"; cd "$S/mq-cluster" || exit 1
  rm -rf build conf/kafka.conf conf/rabbitmq.conf conf/rocketmq.conf
  export FAKE_PREFIX=$R/NODE FAKE_NODES=$R/nodes-$1 FAKE_STATE=$R/state-$1 FAKE_LOG=$R/$1.log FAKE_FIX=$R/fixtures
  export FAKE_REMOTE_BIN=$R/fake-remote-mq FAKE_KAFKA_BIN=$R/fake-kafka-bin FAKE_RABBIT_BIN=$R/fake-rabbit-bin
  export PATH=$R/fake:$R/stubs:$ORIG_PATH
  : > "$FAKE_LOG"
}
nics() { for h in "$@"; do mkdir -p "$FAKE_NODES/$h/sys/class/net"; : > "$FAKE_NODES/$h/sys/class/net/eth0"; : > "$FAKE_NODES/$h/sys/class/net/lo"; done; }
run() { /bin/bash ./mq.sh "$@" > "$OUT" 2>&1; rc=$?; }
# 全部“节点”上所有文件的指纹：用来确认一次被拒绝的 push 什么都没动
snap() { (cd "$FAKE_NODES" && find . -type f | LC_ALL=C sort | xargs shasum | shasum); }
pulls() { grep -c 'docker compose pull' "$FAKE_LOG" 2>/dev/null || true; }
running() { : > "$FAKE_STATE/$1.active.keepalived"; }      # 这台机器的 keepalived 正在运行
stopped() { rm -f "$FAKE_STATE/$1.active.keepalived"; }
baks() { ls "$1".bak.* 2>/dev/null | wc -l | tr -d ' '; }

kafka_setup() { # $1 = METRICS_ENABLE（1 是示例配置的默认值：broker 带 -javaagent 输出监控指标）
  sed -e "s#^BASE_DIR=.*#BASE_DIR=$FAKE_PREFIX/opt/mq/kafka#" -e "s#^DATA_DIR=.*#DATA_DIR=$FAKE_PREFIX/data/kafka#" \
      -e "s/^METRICS_ENABLE=.*/METRICS_ENABLE=$1/" conf/kafka.conf.example > conf/kafka.conf
  grep -q "^METRICS_ENABLE=$1" conf/kafka.conf || echo "METRICS_ENABLE=$1" >> conf/kafka.conf
  # 监控用的 jar 平时从网上下载；这里放一个占位文件，render 就不会去下载（下载命令也已被拦截）
  mkdir -p cache; echo placeholder > cache/jmx_prometheus_javaagent-1.0.1.jar
  nics 10.0.0.11 10.0.0.12 10.0.0.13 10.0.0.21 10.0.0.22 10.0.0.23
  run kafka render --assume-cpu 16 --assume-mem-gb 32
  [ $rc -eq 0 ] || { echo "kafka render 失败"; tail -5 "$OUT"; exit 1; }
  run kafka push
  [ $rc -eq 0 ] || { echo "kafka push 失败"; tail -5 "$OUT"; exit 1; }
}
kclean() { rm -f "$FAKE_STATE"/urp_* "$FAKE_STATE"/quorum_*; : > "$FAKE_LOG"; }
ups() { grep -c 'docker compose up -d --force-recreate kafka$' "$FAKE_LOG"; }
order() { grep 'docker compose up -d --force-recreate kafka$' "$FAKE_LOG" | awk '{print $1}' | tr '\n' ' '; }

mk mq "$NEW"
kafka_setup 1

echo "== A. Kafka 滚动重启：示例配置的默认值（开启监控），一切正常 =="
check "容器确实带着 -javaagent（命令行工具继承它就会起不来）" "grep -q 'KAFKA_OPTS: \"-javaagent:' $FAKE_NODES/10.0.0.21/opt/mq/kafka/docker-compose.yml"
kclean; run kafka restart
check "restart 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "6 个节点依次重启：非 leader 的 controller → leader → broker" "[ \"\$(order)\" = '10.0.0.12 10.0.0.13 10.0.0.11 10.0.0.21 10.0.0.22 10.0.0.23 ' ]"
echo "  实际顺序：$(order)"
run kafka status
check "status 显示 URP=0" "[ $rc -eq 0 ] && grep -q '未同步分区（URP）：0 ==' $OUT"

echo "== B. 未同步分区查不出来（broker 连不上 / 认证失败）：不能当成 0 =="
kclean; : > "$FAKE_STATE/urp_fail"; run kafka restart
check "restart 失败退出" "[ $rc -ne 0 ]"
check "说明是查询失败，而不是报 URP=0" "grep -q '查询未同步分区失败' $OUT"
check "一个节点都没有重启" "[ \$(ups) -eq 0 ]"
grep 'FAIL' "$OUT" | cut -c1-150
run kafka status
check "status 如实显示「查询失败」" "grep -q '未同步分区（URP）：查询失败 ==' $OUT"

echo "== C. 确实有未同步分区 =="
kclean; echo 2 > "$FAKE_STATE/urp_n"; run kafka restart
check "restart 拒绝并给出数量" "[ $rc -ne 0 ] && grep -q '当前存在未同步分区（URP=2）' $OUT && [ \$(ups) -eq 0 ]"
run kafka status
check "status 显示 URP=2" "grep -q '未同步分区（URP）：2 ==' $OUT"

echo "== D. 重启途中查询短暂失败：等查询恢复再继续，不当成已追平 =="
kclean; echo "2 3" > "$FAKE_STATE/urp_fail_calls"; run kafka restart
check "restart 最终完成" "[ $rc -eq 0 ] && [ \$(ups) -eq 6 ]"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "失败的两次查询都重试了（共查询 6 次，而不是 4 次）" "[ \"\$(cat $FAKE_STATE/urp_calls)\" = 6 ]"

echo "== E. 查不到 KRaft leader =="
kclean; : > "$FAKE_STATE/quorum_status_fail"; run kafka restart
check "restart 失败退出，且没有重启任何节点" "[ $rc -ne 0 ] && [ \$(ups) -eq 0 ]"
check "给出了原因（不是静默退出）" "grep -q '查询 KRaft leader 失败' $OUT"

echo "== F. 清单最后一行是没有 node_id 的节点（单独一台 ui） =="
# 只换节点清单：ui 单独一台、写在最后
ui_last() {
  awk '/^NODES="/{skip=1} !skip{print}' conf/kafka.conf > conf/kafka-ui-last.conf
  printf 'NODES="\n10.0.0.11  22  controller,broker  1\n10.0.0.12  22  controller,broker  2\n10.0.0.13  22  controller,broker  3\n10.0.0.23  22  ui\n"\n' >> conf/kafka-ui-last.conf
}
ui_last; run kafka -c conf/kafka-ui-last.conf render --assume-cpu 8 --assume-mem-gb 16
check "render 成功，4 台都生成了配置" "[ $rc -eq 0 ] && [ -f build/kafka-kafka_prod/10.0.0.23/docker-compose.yml ] && [ -f build/kafka-kafka_prod/10.0.0.11/kafka/server.properties ]"; [ $rc -eq 0 ] || tail -5 "$OUT"
check "ui 节点只有管理界面，没有 kafka 服务" "grep -q 'kafka-ui:' build/kafka-kafka_prod/10.0.0.23/docker-compose.yml && ! grep -q '^  kafka:' build/kafka-kafka_prod/10.0.0.23/docker-compose.yml"

if [ -n "$ORIG" ]; then
  echo "== 对照：原件的 Kafka =="
  mk mq-old "$ORIG"
  kafka_setup 0
  ui_last; run kafka -c conf/kafka-ui-last.conf render --assume-cpu 8 --assume-mem-gb 16
  check "原件：清单最后一行是单独的 ui 节点时，render 不带任何提示直接退出（缺陷存在）" "[ $rc -ne 0 ] && [ ! -s $OUT ]"
  mk mq-old "$ORIG"
  kafka_setup 1
  kclean; run kafka restart
  check "原件：默认配置（开启监控）下容器里的 Kafka 命令行工具全都起不来，restart 不带任何提示直接退出（缺陷存在）" "[ $rc -ne 0 ] && [ \$(ups) -eq 0 ] && [ ! -s $OUT ]"
  mk mq-old "$ORIG"
  kafka_setup 0
  kclean; : > "$FAKE_STATE/urp_fail"; run kafka restart
  check "原件（关掉监控后）：查询失败被当成 0，6 个节点照样全部重启（缺陷存在）" "[ $rc -eq 0 ] && [ \$(ups) -eq 6 ]"
  kclean; : > "$FAKE_STATE/quorum_status_fail"; run kafka restart
  check "原件（关掉监控后）：查不到 leader 时不带任何提示直接退出（缺陷存在）" "[ $rc -ne 0 ] && [ ! -s $OUT ]"

  echo "== 对照：原件单独执行 rabbitmq push =="
  sed -e "s#^BASE_DIR=.*#BASE_DIR=$FAKE_PREFIX/opt/mq/rabbitmq#" -e "s#^DATA_DIR=.*#DATA_DIR=$FAKE_PREFIX/data/rabbitmq#" conf/rabbitmq.conf.example > conf/rabbitmq.conf
  nics 10.0.0.41 10.0.0.42 10.0.0.43 10.0.0.51 10.0.0.52
  run rabbitmq render --assume-cpu 16 --assume-mem-gb 32
  run rabbitmq push
  check "原件：push 成功返回，但写下去的 Erlang cookie 是空文件（缺陷存在）" "[ $rc -eq 0 ] && [ -e $FAKE_NODES/10.0.0.41/data/rabbitmq/data/.erlang.cookie ] && [ ! -s $FAKE_NODES/10.0.0.41/data/rabbitmq/data/.erlang.cookie ]"
else
  echo "== （没有原件压缩包，跳过对照） =="
fi

# ---------------------------------------------------------------- RabbitMQ
mk mq "$NEW"
sed -e "s#^BASE_DIR=.*#BASE_DIR=$FAKE_PREFIX/opt/mq/rabbitmq#" -e "s#^DATA_DIR=.*#DATA_DIR=$FAKE_PREFIX/data/rabbitmq#" \
    -e 's/^VIP=""/VIP="10.0.0.100"/' conf/rabbitmq.conf.example > conf/rabbitmq.conf
nics 10.0.0.41 10.0.0.42 10.0.0.43 10.0.0.51 10.0.0.52
P1=$FAKE_NODES/10.0.0.51; P2=$FAKE_NODES/10.0.0.52
KA1=$P1/etc/keepalived/keepalived.conf; KA2=$P2/etc/keepalived/keepalived.conf
B=build/rabbitmq-rabbit_prod
RA="--assume-cpu 16 --assume-mem-gb 32"
run rabbitmq render $RA
[ $rc -eq 0 ] || { echo "rabbitmq render 失败"; tail -5 "$OUT"; exit 1; }

echo "== J. RabbitMQ 首次 push =="
run rabbitmq check
check "check 通过（两台 proxy 都能配 VIP）" "[ $rc -eq 0 ] && grep -q '所有节点检查通过' $OUT"; [ $rc -eq 0 ] || grep 'WARN\|FAIL\|\[10' "$OUT" | cut -c1-200
run rabbitmq push
check "push 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "两台 proxy 都装上了 keepalived.conf" "[ -f $KA1 ] && [ -f $KA2 ]"
check "第一行是归属标记" "[ \"\$(head -1 $KA1)\" = '# managed-by: mq-cluster/rabbitmq/rabbit_prod' ]"
check "优先级 100 / 90" "grep -q 'priority 100' $KA1 && grep -q 'priority 90' $KA2"
check "两台的 auth_pass 一致" "[ \"\$(grep auth_pass $KA1)\" = \"\$(grep auth_pass $KA2)\" ]"
auth=$(awk '/auth_pass/{print $2}' "$KA1")
stats=$(sed -n 's/^STATS_PASSWORD=//p' "$B/state" | tail -1)
check "auth_pass 是 8 位派生值，不是状态页密码的前 8 位" "echo '$auth' | grep -Eq '^[0-9a-f]{8}\$' && [ -n '$stats' ] && [ '$auth' != '${stats:0:8}' ]"
check "检查脚本权限 700" "[ \"\$(stat -f %Lp $P1/etc/keepalived/check_haproxy.sh)\" = 700 ]"
check "rabbit 节点没有 keepalived.conf" "[ ! -e $FAKE_NODES/10.0.0.41/etc/keepalived/keepalived.conf ]"
C1=$FAKE_NODES/10.0.0.41/data/rabbitmq/data/.erlang.cookie; C2=$FAKE_NODES/10.0.0.42/data/rabbitmq/data/.erlang.cookie; C3=$FAKE_NODES/10.0.0.43/data/rabbitmq/data/.erlang.cookie
check "三台 rabbit 的 Erlang cookie 一致、非空、权限 400" "[ -s $C1 ] && cmp -s $C1 $C2 && cmp -s $C1 $C3 && [ \"\$(stat -f %Lp $C1)\" = 400 ]"
check "cookie 没有出现在任何命令行里（经标准输入下发）" "! grep -qF \"\$(cat $C1)\" $FAKE_LOG"
check "proxy 节点上没有 cookie" "[ ! -e $P1/data/rabbitmq/data/.erlang.cookie ]"

echo "== K. 自己的配置可以重复覆盖（不产生备份） =="
run rabbitmq push
check "再次 push 退出码 0，没有多出备份文件" "[ $rc -eq 0 ] && [ \"\$(baks $KA1)\" = 0 ]"

echo "== L. proxy 上的 keepalived 已属于别的集群 =="
printf '# managed-by: clickhouse-cluster/ck_cluster\nglobal_defs {\n}\n' > "$KA2"; cp "$KA2" "$R/ka.before"
# 改一项配置并重新渲染：这样“有没有分发下去”能从节点文件上看出来
sed -i '' 's/^MEM_WATERMARK=.*//' conf/rabbitmq.conf; echo 'MEM_WATERMARK=55' >> conf/rabbitmq.conf
run rabbitmq render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; }
before=$(snap); : > "$FAKE_LOG"
run rabbitmq push
check "push 失败退出" "[ $rc -ne 0 ]"
check "提示里说明哪台机器、被谁占用，并给了让出的办法" "grep -q '\[10.0.0.52\] 本机的 keepalived 已被 clickhouse-cluster/ck_cluster 使用' $OUT && grep -q 'systemctl disable --now keepalived' $OUT"
check "整体停下：所有节点上一个文件都没动（包括排在前面的 rabbit 节点），也没有拉镜像" "[ \"$before\" = \"\$(snap)\" ] && [ \"\$(pulls)\" = 0 ]"
grep "已被" "$OUT" | head -1 | cut -c1-150
run rabbitmq check
check "check 也能提前发现" "[ $rc -ne 0 ] && grep -q '\[10.0.0.52\] 本机的 keepalived 已被 clickhouse-cluster/ck_cluster 使用' $OUT"
: > "$FAKE_LOG"
run rabbitmq -y down
check "down：自己那台的 keepalived 停了，别人那台没碰" "[ $rc -eq 0 ] && grep -q '^10.0.0.51 systemctl stop keepalived' $FAKE_LOG && ! grep -q '^10.0.0.52 systemctl .*keepalived' $FAKE_LOG && cmp -s $KA2 $R/ka.before"
[ $rc -eq 0 ] || tail -5 "$OUT"
: > "$FAKE_LOG"
run rabbitmq restart
check "restart：轮到别人那台时停下并说明原因，别人的 keepalived 没有被重启" "[ $rc -ne 0 ] && grep -q '属于 clickhouse-cluster/ck_cluster，不是本集群的：本集群的 VIP 还没有配到这台机器上' $OUT && grep -q '^10.0.0.51 systemctl restart keepalived' $FAKE_LOG && ! grep -q '^10.0.0.52 systemctl .*keepalived' $FAKE_LOG"
[ $rc -ne 0 ] || tail -5 "$OUT"
printf '# managed-by: mq-cluster/kafka/rabbit_prod\n' > "$KA2"
run rabbitmq push
check "同一工具的另一个产品 / 集群也算别人" "[ $rc -ne 0 ] && grep -q '已被 mq-cluster/kafka/rabbit_prod 使用' $OUT"
rm -f "$KA2"
run rabbitmq push
check "占用解除后 push 成功，新配置分发到位" "[ $rc -eq 0 ] && diff -r $B/10.0.0.41/rabbitmq $FAKE_NODES/10.0.0.41/opt/mq/rabbitmq/rabbitmq >/dev/null && [ \"\$(head -1 $KA2)\" = '# managed-by: mq-cluster/rabbitmq/rabbit_prod' ]"
[ $rc -eq 0 ] || tail -5 "$OUT"

echo "== M. 没有归属标记的旧文件 =="
HAND='vrrp_instance VI_OTHER {\n    interface eth0\n    virtual_ipaddress {\n        10.0.0.200\n    }\n}\n'
printf "$HAND" > "$KA2"; cp "$KA2" "$R/ka.orig"; stopped 10.0.0.52
run rabbitmq push
check "M1 keepalived 没在运行：换成本集群的配置，原文件先备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: mq-cluster/rabbitmq/rabbit_prod' ] && [ \"\$(baks $KA2)\" = 1 ] && cmp -s \$(ls $KA2.bak.*) $R/ka.orig"
rm -f "$KA2".bak.*
printf "$HAND" > "$KA2"; running 10.0.0.52; before=$(snap); : > "$FAKE_LOG"
run rabbitmq push
check "M2 keepalived 正在用它、里面没有本集群的 VIP：拒绝" "[ $rc -ne 0 ] && grep -q '\[10.0.0.52\] 本机的 keepalived 正在运行，用的是一份没有归属标记的配置' $OUT"
check "M2 对方的配置原样未动，其他节点也没有分发" "[ \"$before\" = \"\$(snap)\" ] && [ \"\$(pulls)\" = 0 ]"
printf 'vrrp_instance VI_rabbitmq_rabbit_prod {\n    virtual_ipaddress {\n        10.0.0.100 dev eth0\n    }\n}\n' > "$KA2"; running 10.0.0.52
run rabbitmq push
check "M3 没有标记、但里面就是本集群的 VIP（本工具旧版本生成的）：照常更新并备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: mq-cluster/rabbitmq/rabbit_prod' ] && [ \"\$(baks $KA2)\" = 1 ]"
rm -f "$KA2".bak.*
printf '! Configuration File for keepalived\n\nglobal_defs {\n   notification_email {\n     acassen@firewall.loc\n   }\n   router_id LVS_DEVEL\n}\n' > "$KA2"; running 10.0.0.52
run rabbitmq push
check "M4 安装包自带的样例（即使 keepalived 已带着它跑起来）：照常替换并备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: mq-cluster/rabbitmq/rabbit_prod' ] && [ \"\$(baks $KA2)\" = 1 ]"
rm -f "$KA2".bak.*; stopped 10.0.0.52

echo "== N. proxy 上没有 VIP_IFACE 指定的网卡 =="
rm -f "$P1/sys/class/net/eth0"; : > "$P1/sys/class/net/ens192"
before=$(snap); : > "$FAKE_LOG"
run rabbitmq push
check "push 失败退出" "[ $rc -ne 0 ]"
check "提示哪台机器、网卡不存在，并列出本机网卡" "grep -q '\[10.0.0.51\] 网卡 eth0 不存在（本机网卡：ens192 lo）' $OUT"
check "一个文件都没动，也没有拉镜像" "[ \"$before\" = \"\$(snap)\" ] && [ \"\$(pulls)\" = 0 ]"
grep "网卡" "$OUT" | head -1 | cut -c1-150
run rabbitmq check
check "check 也能提前发现" "[ $rc -ne 0 ] && grep -q '\[10.0.0.51\] 网卡 eth0 不存在（本机网卡：ens192 lo）' $OUT"
check "check 不误报另一台 proxy 和 rabbit 节点" "[ \$(grep -c '网卡 eth0 不存在' $OUT) -eq 1 ]"
rm -f "$P1/sys/class/net/ens192"; : > "$P1/sys/class/net/eth0"
run rabbitmq check
check "网卡恢复后 check 通过" "[ $rc -eq 0 ] && grep -q '所有节点检查通过' $OUT"; [ $rc -eq 0 ] || grep 'WARN\|FAIL\|\[10' "$OUT" | cut -c1-160

echo "== O. VRRP_PASS 校验 =="
cp conf/rabbitmq.conf conf/rabbitmq.conf.bak
echo 'VRRP_PASS="abc 123"' >> conf/rabbitmq.conf; run rabbitmq render $RA
check "含空格被拒绝" "[ $rc -ne 0 ] && grep -q 'VRRP_PASS 只能包含' $OUT"
cp conf/rabbitmq.conf.bak conf/rabbitmq.conf; echo 'VRRP_PASS="123456789"' >> conf/rabbitmq.conf; run rabbitmq render $RA
check "超过 8 位被拒绝" "[ $rc -ne 0 ] && grep -q 'VRRP_PASS 最多 8 位' $OUT"
cp conf/rabbitmq.conf.bak conf/rabbitmq.conf; echo 'VRRP_PASS="Ab_12345"' >> conf/rabbitmq.conf; run rabbitmq render $RA
check "显式配置生效" "[ $rc -eq 0 ] && grep -q 'auth_pass Ab_12345' $B/10.0.0.51/keepalived/keepalived.conf"
cp conf/rabbitmq.conf.bak conf/rabbitmq.conf; run rabbitmq render $RA
check "去掉后回到派生值，且与之前一致" "[ $rc -eq 0 ] && grep -q \"auth_pass $auth\" $B/10.0.0.51/keepalived/keepalived.conf"

echo "== P. 某台节点分发失败：必须体现在退出码上 =="
echo "tar -C" > "$FAKE_STATE/10.0.0.42.fail_match"
run rabbitmq push
check "push 失败退出" "[ $rc -ne 0 ]"
check "排在它后面的节点没有继续分发" "! grep -q '10.0.0.43 分发完成' $OUT"
rm -f "$FAKE_STATE/10.0.0.42.fail_match"
run rabbitmq push
check "排除故障后 push 恢复正常" "[ $rc -eq 0 ] && grep -q '10.0.0.52 分发完成' $OUT"

echo "== Q. 没有 render 过（或 build/ 丢了）就 push =="
mv build build.keep
run rabbitmq push
check "明确要求先 render，而不是下发空密钥" "[ $rc -ne 0 ] && grep -q '请先执行 render' $OUT"
tail -1 "$OUT" | cut -c1-170
mv build.keep build

echo "== S. 改了 VIP 设置却没有重新 render =="
cp conf/rabbitmq.conf conf/rabbitmq.conf.vip
sed -i '' 's/^VIP=.*/VIP=""/' conf/rabbitmq.conf
before=$(snap)
run rabbitmq push
check "配置里去掉了 VIP、build 还是旧的：要求先 render，什么都没动" "[ $rc -ne 0 ] && grep -q '与当前配置里的 VIP 设置对不上' $OUT && [ \"$before\" = \"\$(snap)\" ]"

echo "== R. 去掉 VIP：自己名下的 keepalived 停掉并让出，别人的不碰 =="
run rabbitmq render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; }
run rabbitmq push
check "去掉 VIP 后 push 成功（以前配过 VIP 的机器不再因为残留目录被拦）；push 本身不动正在提供 VIP 的 keepalived" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA1)\" = '# managed-by: mq-cluster/rabbitmq/rabbit_prod' ]"; [ $rc -eq 0 ] || tail -5 "$OUT"
printf '# managed-by: emqx-cluster/emqxcl\nglobal_defs {\n}\n' > "$KA2"; cp "$KA2" "$R/ka.orig"
running 10.0.0.51; running 10.0.0.52
: > "$FAKE_LOG"
run rabbitmq restart
check "restart 完成" "[ $rc -eq 0 ] && grep -q '滚动重启完成' $OUT"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "自己名下那台：keepalived 已停，配置改名让出" "grep -q '^10.0.0.51 systemctl disable --now keepalived' $FAKE_LOG && [ ! -e $KA1 ] && [ \"\$(ls $KA1.released.* | wc -l | tr -d ' ')\" = 1 ]"
check "别人名下那台：没有停、文件原样" "! grep -q '^10.0.0.52 systemctl .*keepalived' $FAKE_LOG && cmp -s $KA2 $R/ka.orig"

echo "结果：$pass 通过，$fail 失败"
[ $fail -eq 0 ]
