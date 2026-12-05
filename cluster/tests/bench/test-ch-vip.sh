#!/bin/bash
# ClickHouse 包带 VIP 的离线回归：keepalived 归属保护、网卡检查、先整体预检再分发、不是自己的 keepalived 不碰、去掉 VIP 后让出
# 用法：test-ch-vip.sh <包目录>。不连接任何真实主机。
set -u
R=${QIMEN_BENCH:?请通过 cluster/tests/run-all.sh 运行}
S=$R/chvip; rm -rf "$S" "$R/nodes-chvip" "$R/state-chvip"; mkdir -p "$S" "$R/nodes-chvip" "$R/state-chvip"
cp -R "$1" "$S/clickhouse-cluster"; cd "$S/clickhouse-cluster" || exit 1
export FAKE_PREFIX=$R/NODE FAKE_NODES=$R/nodes-chvip FAKE_STATE=$R/state-chvip FAKE_LOG=$R/chvip.log FAKE_FIX=$R/fixtures
export FAKE_REMOTE_BIN=$R/fake-remote PATH=$R/fake:$R/stubs:$PATH
sed -e "s#^BASE_DIR=.*#BASE_DIR=$FAKE_PREFIX/opt/chcluster#" -e 's/^VIP=""/VIP="10.0.0.100"/' cluster.conf.example > cluster.conf
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
OUT=$R/out.txt
RA="--assume-cpu 16 --assume-mem-gb 64"
run() { /bin/bash ./deploy.sh "$@" > "$OUT" 2>&1; rc=$?; }
# 全部“节点”上所有文件的指纹：用来确认一次被拒绝的 push 什么都没动
snap() { (cd "$FAKE_NODES" && find . -type f | LC_ALL=C sort | xargs shasum | shasum); }
P1=$FAKE_NODES/10.0.0.21; P2=$FAKE_NODES/10.0.0.22
KA1=$P1/etc/keepalived/keepalived.conf; KA2=$P2/etc/keepalived/keepalived.conf
running() { : > "$FAKE_STATE/$1.active.keepalived"; }      # 这台机器的 keepalived 正在运行
stopped() { rm -f "$FAKE_STATE/$1.active.keepalived"; }
baks() { ls "$1".bak.* 2>/dev/null | wc -l | tr -d ' '; }
for h in 10.0.0.11 10.0.0.12 10.0.0.13 10.0.0.14 10.0.0.21 10.0.0.22; do mkdir -p "$FAKE_NODES/$h/sys/class/net"; : > "$FAKE_NODES/$h/sys/class/net/eth0"; : > "$FAKE_NODES/$h/sys/class/net/lo"; done
: > "$FAKE_STATE/10.0.0.11.keeper_leader"
: > "$FAKE_LOG"
run render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; exit 1; }

echo "== J. 首次 push：安装 keepalived 配置 =="
run check
check "check 通过（两台 proxy 都能配 VIP）" "[ $rc -eq 0 ] && grep -q '所有节点检查通过' $OUT"; [ $rc -eq 0 ] || grep 'WARN\|FAIL\|\[10' "$OUT" | cut -c1-200
run push
check "push 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -5 "$OUT"
check "两台 proxy 都装上了 keepalived.conf" "[ -f $KA1 ] && [ -f $KA2 ]"
check "第一行是归属标记" "[ \"\$(head -1 $KA1)\" = '# managed-by: clickhouse-cluster/ck_cluster' ]"
check "检查脚本权限 700" "[ \"\$(stat -f %Lp $P1/etc/keepalived/check_haproxy.sh)\" = 700 ]"
check "非 proxy 节点没有 keepalived.conf" "[ ! -e $FAKE_NODES/10.0.0.11/etc/keepalived/keepalived.conf ]"

echo "== K. 自己的配置可以重复覆盖（不产生备份） =="
run push
check "再次 push 退出码 0" "[ $rc -eq 0 ]"
check "没有多出备份文件" "[ \"\$(baks $KA1)\" = 0 ] && [ \"\$(baks $KA2)\" = 0 ]"

echo "== L. proxy 上的 keepalived 已属于别的集群 =="
printf '# managed-by: emqx-cluster/emqx-prod\nglobal_defs {\n}\n' > "$KA2"
# 改一项配置并重新渲染：这样“有没有分发下去”能从节点文件上看出来
sed -i '' 's/^APP_PASSWORD=.*/APP_PASSWORD="NewApp_Pass_456"/' cluster.conf
run render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; exit 1; }
before=$(snap)
run push
check "push 失败退出" "[ $rc -ne 0 ]"
check "提示里说明哪台机器、被谁占用" "grep -q '\[10.0.0.22\] 本机的 keepalived 已被 emqx-cluster/emqx-prod 使用' $OUT"
check "提示里给了让出的办法" "grep -q 'systemctl disable --now keepalived' $OUT"
check "整体停下：所有节点上一个文件都没动（包括排在前面的 ClickHouse 节点）" "[ \"$before\" = \"\$(snap)\" ]"
grep "已被" "$OUT" | cut -c1-150
run check
check "check 也能提前发现" "[ $rc -ne 0 ] && grep -q '\[10.0.0.22\] 本机的 keepalived 已被 emqx-cluster/emqx-prod 使用' $OUT"
: > "$FAKE_LOG"
run -y down
check "down：自己那台的 keepalived 停了，别人那台没碰" "[ $rc -eq 0 ] && grep -q '^10.0.0.21 systemctl stop keepalived' $FAKE_LOG && ! grep -q '^10.0.0.22 systemctl .*keepalived' $FAKE_LOG"
check "down 说明了为什么没停" "grep -q '属于 emqx-cluster/emqx-prod，不是本集群的，没有停它' $OUT"
: > "$FAKE_LOG"
run restart
check "restart：轮到别人那台时停下并说明原因" "[ $rc -ne 0 ] && grep -q '属于 emqx-cluster/emqx-prod，不是本集群的：本集群的 VIP 还没有配到这台机器上' $OUT"
check "restart：别人的 keepalived 没有被重启" "grep -q '^10.0.0.21 systemctl restart keepalived' $FAKE_LOG && ! grep -q '^10.0.0.22 systemctl .*keepalived' $FAKE_LOG"
rm -f "$KA2"
run push
check "占用解除后 push 成功，新配置分发到位" "[ $rc -eq 0 ] && diff -r build/10.0.0.11 $FAKE_NODES/10.0.0.11/opt/chcluster >/dev/null && [ \"\$(head -1 $KA2)\" = '# managed-by: clickhouse-cluster/ck_cluster' ]"

echo "== M. 没有归属标记的旧文件 =="
HAND='vrrp_instance VI_OTHER {\n    interface eth0\n    virtual_ipaddress {\n        10.0.0.200\n    }\n}\n'
printf "$HAND" > "$KA2"; cp "$KA2" "$R/ka.orig"; stopped 10.0.0.22
run push
check "M1 keepalived 没在运行：换成本集群的配置" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: clickhouse-cluster/ck_cluster' ]"
check "M1 原文件先备份了，内容原样" "[ \"\$(baks $KA2)\" = 1 ] && cmp -s \$(ls $KA2.bak.*) $R/ka.orig && grep -q '已备份为' $OUT"
rm -f "$KA2".bak.*
printf "$HAND" > "$KA2"; running 10.0.0.22; before=$(snap)
run push
check "M2 keepalived 正在用它、里面没有本集群的 VIP：拒绝" "[ $rc -ne 0 ] && grep -q '\[10.0.0.22\] 本机的 keepalived 正在运行，用的是一份没有归属标记的配置' $OUT"
check "M2 对方的配置原样未动，其他节点也没有分发" "[ \"$before\" = \"\$(snap)\" ]"
grep "没有归属标记" "$OUT" | cut -c1-150
printf 'vrrp_instance VI_CLICKHOUSE {\n    virtual_ipaddress {\n        10.0.0.100 dev eth0\n    }\n}\n' > "$KA2"; running 10.0.0.22
run push
check "M3 没有标记、但里面就是本集群的 VIP（本工具旧版本生成的）：照常更新并备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: clickhouse-cluster/ck_cluster' ] && [ \"\$(baks $KA2)\" = 1 ]"
rm -f "$KA2".bak.*
printf '! Configuration File for keepalived\n\nglobal_defs {\n   notification_email {\n     acassen@firewall.loc\n   }\n   router_id LVS_DEVEL\n}\n\nvrrp_instance VI_1 {\n    virtual_ipaddress {\n        192.168.200.16\n    }\n}\n' > "$KA2"; running 10.0.0.22
run push
check "M4 安装包自带的样例（即使 keepalived 已带着它跑起来）：照常替换并备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $KA2)\" = '# managed-by: clickhouse-cluster/ck_cluster' ] && [ \"\$(baks $KA2)\" = 1 ]"
rm -f "$KA2".bak.*; stopped 10.0.0.22

echo "== N. proxy 上没有 VIP_IFACE 指定的网卡 =="
rm -f "$P1/sys/class/net/eth0"; : > "$P1/sys/class/net/ens192"
before=$(snap)
run push
check "push 失败退出" "[ $rc -ne 0 ]"
check "提示哪台机器、网卡不存在，并列出本机网卡" "grep -q '\[10.0.0.21\] 网卡 eth0 不存在（本机网卡：ens192 lo）' $OUT"
check "一个文件都没动" "[ \"$before\" = \"\$(snap)\" ]"
grep "网卡" "$OUT" | cut -c1-150
run check
check "check 也能提前发现" "[ $rc -ne 0 ] && grep -q '\[10.0.0.21\] 网卡 eth0 不存在（本机网卡：ens192 lo）' $OUT"
check "check 不误报另一台 proxy 和非 proxy 节点" "[ \$(grep -c '网卡 eth0 不存在' $OUT) -eq 1 ]"
rm -f "$P1/sys/class/net/ens192"; : > "$P1/sys/class/net/eth0"

echo "== O. VRRP_PASS 校验 =="
cp cluster.conf cluster.conf.bak
echo 'VRRP_PASS="abc 123"' >> cluster.conf; run render $RA
check "含空格被拒绝" "[ $rc -ne 0 ] && grep -q 'VRRP_PASS 只能包含' $OUT"
cp cluster.conf.bak cluster.conf; echo 'VRRP_PASS="123456789"' >> cluster.conf; run render $RA
check "超过 8 位被拒绝" "[ $rc -ne 0 ] && grep -q 'VRRP_PASS 最多 8 位' $OUT"
cp cluster.conf.bak cluster.conf; echo 'VRRP_PASS="Ab_12345"' >> cluster.conf; run render $RA
check "显式配置生效" "[ $rc -eq 0 ] && grep -q 'auth_pass Ab_12345' build/10.0.0.21/keepalived/keepalived.conf"
grep -v '^VRRP_PASS=' cluster.conf.bak > cluster.conf; run render $RA
check "旧配置文件（没有 VRRP_PASS 这一项）照常工作" "[ $rc -eq 0 ] && grep -Eq 'auth_pass [0-9a-f]{8}$' build/10.0.0.21/keepalived/keepalived.conf"

echo "== S. 改了 VIP 设置却没有重新 render =="
run push; [ $rc -eq 0 ] || { echo "准备步骤 push 失败"; tail -5 "$OUT"; }
cp cluster.conf cluster.conf.vip
sed -i '' 's/^VIP=.*/VIP=""/' cluster.conf
before=$(snap)
run push
check "配置里去掉了 VIP、build 还是旧的：要求先 render，什么都没动" "[ $rc -ne 0 ] && grep -q '与当前配置里的 VIP 设置对不上' $OUT && [ \"$before\" = \"\$(snap)\" ]"

echo "== R. 去掉 VIP：自己名下的 keepalived 停掉并让出，别人的不碰 =="
run render $RA; [ $rc -eq 0 ] || { echo "render 失败"; tail -5 "$OUT"; }
run push
check "去掉 VIP 后 push 成功，节点部署目录里的 keepalived 子目录已清掉" "[ $rc -eq 0 ] && [ ! -e $P1/opt/chcluster/keepalived ]"
check "push 本身不动正在提供 VIP 的 keepalived" "[ \"\$(head -1 $KA1)\" = '# managed-by: clickhouse-cluster/ck_cluster' ]"
printf '# managed-by: mq-cluster/rabbitmq/rabbit_prod\nglobal_defs {\n}\n' > "$KA2"; cp "$KA2" "$R/ka.orig"
running 10.0.0.21; running 10.0.0.22
: > "$FAKE_LOG"
run restart
check "restart 完成" "[ $rc -eq 0 ] && grep -q '滚动重启完成' $OUT"; [ $rc -eq 0 ] || tail -5 "$OUT"
check "自己名下那台：keepalived 已停，配置改名让出" "grep -q '^10.0.0.21 systemctl disable --now keepalived' $FAKE_LOG && [ ! -e $KA1 ] && [ \"\$(ls $KA1.released.* | wc -l | tr -d ' ')\" = 1 ]"
check "输出里说明了让出这件事" "grep -q '本集群已不使用 VIP：已停止本机的 keepalived' $OUT"
check "别人名下那台：没有停、文件原样" "! grep -q '^10.0.0.22 systemctl .*keepalived' $FAKE_LOG && cmp -s $KA2 $R/ka.orig"
cp cluster.conf.vip cluster.conf
run push
check "（反过来）配置里加回了 VIP、build 里没有：同样要求先 render" "[ $rc -ne 0 ] && grep -q '与当前配置里的 VIP 设置对不上' $OUT"

echo "结果：$pass 通过，$fail 失败"
[ $fail -eq 0 ]
