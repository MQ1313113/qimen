#!/bin/bash
# EMQX 包离线流程回归：push 的失败要如实报出来；keepalived 归属保护、网卡检查、先整体预检再分发、去掉 VIP 后让出
# 用法：test-emqx-flow.sh <包目录> [原件目录]。不连接任何真实主机。原件只用于对照，不给就跳过对照。
set -u
R=${QIMEN_BENCH:?请通过 cluster/tests/run-all.sh 运行}
NEW=$1; ORIG=${2:-}
ORIG_PATH=$PATH
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
OUT=$R/out.txt
RA="--assume-cpu 16 --assume-mem-gb 32"
run() { /bin/bash ./deploy.sh "$@" > "$OUT" 2>&1; rc=$?; }
setup() { # $1=标签 $2=包目录
  S=$R/$1; rm -rf "$S" "$R/nodes-$1" "$R/state-$1"; mkdir -p "$S" "$R/nodes-$1" "$R/state-$1"
  cp -R "$2" "$S/emqx-cluster"; cd "$S/emqx-cluster" || exit 1
  export FAKE_PREFIX=$R/NODE FAKE_NODES=$R/nodes-$1 FAKE_STATE=$R/state-$1 FAKE_LOG=$R/$1.log FAKE_FIX=$R/fixtures
  export FAKE_REMOTE_BIN=$R/fake-remote PATH=$R/fake:$R/stubs:$ORIG_PATH
  sed -e "s#^BASE_DIR=.*#BASE_DIR=$FAKE_PREFIX/opt/emqxcluster#" -e "s#^DATA_DIR=.*#DATA_DIR=$FAKE_PREFIX/data/emqx#" cluster.conf.example > cluster.conf
  grep -q '^BASE_DIR=' cluster.conf || echo "BASE_DIR=$FAKE_PREFIX/opt/emqxcluster" >> cluster.conf
  for h in 10.0.0.11 10.0.0.12 10.0.0.13 10.0.0.21 10.0.0.22; do mkdir -p "$FAKE_NODES/$h/sys/class/net"; : > "$FAKE_NODES/$h/sys/class/net/eth0"; : > "$FAKE_NODES/$h/sys/class/net/lo"; done
  : > "$FAKE_LOG"
  run render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; exit 1; }
}
# 全部“节点”上所有文件的指纹：用来确认一次被拒绝的 push 什么都没动
snap() { (cd "$FAKE_NODES" && find . -type f | LC_ALL=C sort | xargs shasum | shasum); }
pulls() { grep -c 'docker compose pull' "$FAKE_LOG" 2>/dev/null || true; }
running() { : > "$FAKE_STATE/$1.active.keepalived"; }      # 这台机器的 keepalived 正在运行
stopped() { rm -f "$FAKE_STATE/$1.active.keepalived"; }
baks() { ls "$1".bak.* 2>/dev/null | wc -l | tr -d ' '; }

if [ -n "$ORIG" ]; then
  echo "== 对照：修改前的脚本，10.0.0.12 传文件失败 =="
  setup emqx-old "$ORIG"
  run push || true   # 先正常 push 一次，节点上有旧配置
  echo "tar -C" > "$FAKE_STATE/10.0.0.12.fail_match"
  echo "# changed" >> build/10.0.0.12/emqx/emqx.conf
  run push
  echo "  修改前：push 退出码=${rc}；10.0.0.12 一行：$(grep '10.0.0.12\]' "$OUT" | head -1 | sed 's/\x1b\[[0-9;]*m//g')"
  check "（对照）修改前确实把失败报成了完成" "[ $rc -eq 0 ] && grep -q '10.0.0.12\] 完成' $OUT"
  check "（对照）而节点上的配置其实没更新" "! grep -q '# changed' $FAKE_NODES/10.0.0.12/opt/emqxcluster/emqx/emqx.conf"
else
  echo "== （没有原件压缩包，跳过对照） =="
fi

echo "== A. 修改后：正常 push =="
setup emqx-new "$NEW"
L1=$FAKE_NODES/10.0.0.21; L2=$FAKE_NODES/10.0.0.22
KA1=$L1/etc/keepalived/keepalived.conf; KA2=$L2/etc/keepalived/keepalived.conf
run push
check "push 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "5 台都收到配置" "[ \$(ls -d $FAKE_NODES/*/opt/emqxcluster/docker-compose.yml | wc -l) -eq 5 ]"
check "两台 lb 装上了带归属标记的 keepalived.conf" "[ \"\$(head -1 $KA1)\" = '# managed-by: emqx-cluster/emqxcl' ] && [ \"\$(head -1 $KA2)\" = '# managed-by: emqx-cluster/emqxcl' ]"
check "检查脚本权限 700；emqx 节点没有 keepalived.conf" "[ \"\$(stat -f %Lp $L1/etc/keepalived/check_haproxy.sh)\" = 700 ] && [ ! -e $FAKE_NODES/10.0.0.11/etc/keepalived/keepalived.conf ]"
run push
check "自己的配置可以重复覆盖（不产生备份）" "[ $rc -eq 0 ] && [ \"\$(baks $KA1)\" = 0 ]"

echo "== B. 修改后：10.0.0.12 传文件失败 =="
echo "tar -C" > "$FAKE_STATE/10.0.0.12.fail_match"
echo "# changed" >> build/10.0.0.12/emqx/emqx.conf
run push
check "push 失败退出" "[ $rc -ne 0 ]"
check "点名失败的节点" "grep -q '10.0.0.12\] 失败' $OUT && grep -q '失败的节点: 10.0.0.12' $OUT"
check "其余节点照常完成" "[ \$(grep -c '\] 完成' $OUT) -eq 4 ]"
rm -f "$FAKE_STATE/10.0.0.12.fail_match"

echo "== C. 修改后：拉镜像失败也能报出来（原有行为，确认没改坏） =="
printf "%s" "compose\\ pull" > "$FAKE_STATE/10.0.0.13.fail_match"
run push
check "push 失败退出并点名 10.0.0.13" "[ $rc -ne 0 ] && grep -q '10.0.0.13\] 失败' $OUT"
rm -f "$FAKE_STATE/10.0.0.13.fail_match"

echo "== D. lb 上的 keepalived 已属于别的集群 =="
printf '# managed-by: clickhouse-cluster/ck_cluster\nglobal_defs {\n}\n' > "$KA2"; cp "$KA2" "$R/ka.orig"
# 改一项配置并重新渲染：这样“有没有分发下去”能从节点文件上看出来
sed -i '' 's/^LB_IDLE_TIMEOUT=.*//' cluster.conf; echo 'LB_IDLE_TIMEOUT=7m' >> cluster.conf
run render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; }
before=$(snap); : > "$FAKE_LOG"
run push
check "push 失败退出" "[ $rc -ne 0 ]"
check "提示里说明哪台机器、被谁占用，并给了让出的办法" "grep -q '\[10.0.0.22\] 本机的 keepalived 已被 clickhouse-cluster/ck_cluster 使用' $OUT && grep -q 'systemctl disable --now keepalived' $OUT"
check "整体停下：所有节点上一个文件都没动，也没有拉镜像" "[ \"$before\" = \"\$(snap)\" ] && [ \"\$(pulls)\" = 0 ]"
grep "已被" "$OUT" | cut -c1-150
run check
check "check 也能提前发现" "[ $rc -ne 0 ] && grep -q '\[10.0.0.22\] 本机的 keepalived 已被 clickhouse-cluster/ck_cluster 使用' $OUT"
: > "$FAKE_LOG"
run -y down
check "down：自己那台的 keepalived 停了，别人那台没碰" "[ $rc -eq 0 ] && grep -q '^10.0.0.21 systemctl stop keepalived' $FAKE_LOG && ! grep -q '^10.0.0.22 systemctl .*keepalived' $FAKE_LOG && cmp -s $KA2 $R/ka.orig"
[ $rc -eq 0 ] || tail -5 "$OUT"
rm -f "$KA2"
run push
check "占用解除后 push 成功，新配置分发到位" "[ $rc -eq 0 ] && grep -q 'timeout client *7m' $L1/opt/emqxcluster/haproxy/haproxy.cfg && [ \"\$(head -1 $KA2)\" = '# managed-by: emqx-cluster/emqxcl' ]"
[ $rc -eq 0 ] || tail -5 "$OUT"

echo "== M. 没有归属标记的旧文件 =="
HAND='vrrp_instance VI_OTHER {\n    interface eth0\n    virtual_ipaddress {\n        10.0.0.200\n    }\n}\n'
printf "$HAND" > "$KA2"; cp "$KA2" "$R/ka.orig"; stopped 10.0.0.22
run push
check "M1 keepalived 没在运行：换成本集群的配置，原文件先备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: emqx-cluster/emqxcl' ] && [ \"\$(baks $KA2)\" = 1 ] && cmp -s \$(ls $KA2.bak.*) $R/ka.orig"
rm -f "$KA2".bak.*
printf "$HAND" > "$KA2"; running 10.0.0.22; before=$(snap); : > "$FAKE_LOG"
run push
check "M2 keepalived 正在用它、里面没有本集群的 VIP：拒绝" "[ $rc -ne 0 ] && grep -q '\[10.0.0.22\] 本机的 keepalived 正在运行，用的是一份没有归属标记的配置' $OUT"
check "M2 对方的配置原样未动，其他节点也没有分发" "[ \"$before\" = \"\$(snap)\" ] && [ \"\$(pulls)\" = 0 ]"
VIPADDR=$(sed -n 's/^VIP="\{0,1\}\([0-9.]*\)"\{0,1\}.*/\1/p' cluster.conf | head -1)
printf 'vrrp_instance VI_EMQX {\n    virtual_ipaddress {\n        %s dev eth0\n    }\n}\n' "$VIPADDR" > "$KA2"; running 10.0.0.22
run push
check "M3 没有标记、但里面就是本集群的 VIP（${VIPADDR}，本工具旧版本生成的）：照常更新并备份" "[ -n '$VIPADDR' ] && [ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: emqx-cluster/emqxcl' ] && [ \"\$(baks $KA2)\" = 1 ]"
rm -f "$KA2".bak.*
printf '! Configuration File for keepalived\n\nglobal_defs {\n   notification_email {\n     acassen@firewall.loc\n   }\n   router_id LVS_DEVEL\n}\n' > "$KA2"; running 10.0.0.22
run push
check "M4 安装包自带的样例（即使 keepalived 已带着它跑起来）：照常替换并备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: emqx-cluster/emqxcl' ] && [ \"\$(baks $KA2)\" = 1 ]"
rm -f "$KA2".bak.*; stopped 10.0.0.22

echo "== E. check：正常通过；lb 缺网卡时报错 =="
run check
check "check 通过" "[ $rc -eq 0 ] && grep -q '所有节点检查通过' $OUT"; [ $rc -eq 0 ] || grep "WARN\|FAIL\|\[10" "$OUT" | cut -c1-200
rm -f "$L1/sys/class/net/eth0"; : > "$L1/sys/class/net/bond0"
run check
check "check 发现 10.0.0.21 缺网卡，且只报这一台" "[ $rc -ne 0 ] && grep -q '\[10.0.0.21\] 网卡 eth0 不存在（本机网卡：bond0 lo）' $OUT && [ \$(grep -c '网卡 eth0 不存在' $OUT) -eq 1 ]"
before=$(snap); : > "$FAKE_LOG"
run push
check "push 也拒绝并说明原因，一个文件都没动" "[ $rc -ne 0 ] && grep -q '\[10.0.0.21\] 网卡 eth0 不存在（本机网卡：bond0 lo）' $OUT && [ \"$before\" = \"\$(snap)\" ] && [ \"\$(pulls)\" = 0 ]"
rm -f "$L1/sys/class/net/bond0"; : > "$L1/sys/class/net/eth0"

echo "== S. 改了 VIP 设置却没有重新 render =="
cp cluster.conf cluster.conf.vip
sed -i '' 's/^VIP=.*/VIP=""/' cluster.conf
before=$(snap)
run push
check "配置里去掉了 VIP、build 还是旧的：要求先 render，什么都没动" "[ $rc -ne 0 ] && grep -q '与当前配置里的 VIP 设置对不上' $OUT && [ \"$before\" = \"\$(snap)\" ]"

echo "== R. 去掉 VIP：自己名下的 keepalived 停掉并让出，别人的不碰 =="
run render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; }
run push
check "去掉 VIP 后 push 成功；push 本身不动正在提供 VIP 的 keepalived" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA1)\" = '# managed-by: emqx-cluster/emqxcl' ]"; [ $rc -eq 0 ] || tail -5 "$OUT"
printf '# managed-by: mq-cluster/rabbitmq/rabbit_prod\nglobal_defs {\n}\n' > "$KA2"; cp "$KA2" "$R/ka.orig"
running 10.0.0.21; running 10.0.0.22
: > "$FAKE_LOG"
run restart
check "restart 完成" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "自己名下那台：keepalived 已停，配置改名让出" "grep -q '^10.0.0.21 systemctl disable --now keepalived' $FAKE_LOG && [ ! -e $KA1 ] && [ \"\$(ls $KA1.released.* | wc -l | tr -d ' ')\" = 1 ]"
check "别人名下那台：没有停、文件原样" "! grep -q '^10.0.0.22 systemctl .*keepalived' $FAKE_LOG && cmp -s $KA2 $R/ka.orig"

echo "结果：$pass 通过，$fail 失败"
[ $fail -eq 0 ]
