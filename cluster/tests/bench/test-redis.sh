#!/bin/bash
# Redis 包离线回归：
#   第一部分  节点脚本 lib/os_tune.sh（防火墙来源、daemon.json 生效方式、保留端口合并）——按真实下发方式从标准输入喂给 bash -s
#   第二部分  deploy.sh status / check / create 的报错行为（不再误报「执行失败」，真正的意外退出只报一次）
# 用法：test-redis.sh <包目录> [原件目录]。不连接任何真实主机。原件只用于对照，不给就跳过对照。
set -u
R=${QIMEN_BENCH:?请通过 cluster/tests/run-all.sh 运行}
NEW=$1; ORIG=${2:-}
ORIG_PATH=$PATH
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
OUT=$R/redis-out.txt
T=$R/redis-ot            # 第一部分：每个场景一个节点根目录
rm -rf "$T"; mkdir -p "$T"

node() { # 新建一个干净的节点根目录，路径放在 N
  N=$T/$1; mkdir -p "$N/etc/docker" "$N/etc/sysctl.d" "$N/etc/systemd/system"; : > "$N/log"
}
MIRROR=""; CIDR=""
ot() { # ot <包目录>：按 nodes.sh 的方式拼出脚本，从标准输入交给 bash -s 执行（节点根目录 = $N）
  {
    echo "set -euo pipefail"
    echo "export PORTS='7000 7001' INSTALL_DOCKER=yes DOCKER_REPO=https://download.docker.com"
    echo "export REGISTRY_MIRROR=$(printf '%q' "$MIRROR") OS_TUNE=yes FIREWALL_MANAGE=yes"
    echo "export ALLOW_CIDR=$(printf '%q' "$CIDR") CLUSTER_HOSTS=$(printf '%q' "10.0.0.11 10.0.0.12 10.0.0.13")"
    echo "export SYSCTL_CONTENT='vm.overcommit_memory = 1'"
    sed -e "s#/etc/os-release#$R/fixtures/os-release#g" -e "s#/etc/docker#$N/etc/docker#g" \
        -e "s#/etc/sysctl\.d#$N/etc/sysctl.d#g" -e "s#/etc/systemd/system#$N/etc/systemd/system#g" "$1/lib/os_tune.sh"
  } | FAKE_ROOT=$N FAKE_LOG=$N/log PATH=$R/fake-remote-redis:$ORIG_PATH /bin/bash -s > "$OUT" 2>&1
  rc=$?
}
n() { grep -c -- "$1" "$N/log"; }

echo "== A. 防火墙（firewalld）：配了 ALLOW_CIDR 时，数据端口仍然对集群主机开放 =="
node fw; : > "$N/firewalld_running"; : > "$N/docker_running"; MIRROR=""; CIDR="10.1.0.0/16 192.168.5.0/24"
ot "$NEW"
check "脚本退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -5 "$OUT"
check "数据端口对 3 台集群主机开放（7000、7001 各 3 条）" "[ \$(n 'source address=10.0.0.1[123] port port=700[01] ') -eq 6 ]"
check "数据端口对 2 个客户端网段开放（各 2 条）" "[ \$(n 'source address=10.1.0.0/16 port port=700[01] ') -eq 2 ] && [ \$(n 'source address=192.168.5.0/24 port port=700[01] ') -eq 2 ]"
check "总线端口只对集群主机开放（6 条）" "[ \$(n 'port port=1700[01] ') -eq 6 ] && [ \$(n 'source address=10.0.0.1[123] port port=1700[01] ') -eq 6 ]"
check "规则写完后 reload" "[ \$(n 'firewall-cmd -q --reload') -eq 1 ]"
node fw0; : > "$N/firewalld_running"; : > "$N/docker_running"; CIDR=""
ot "$NEW"
check "不配 ALLOW_CIDR：数据端口对所有来源开放（--add-port），总线端口仍只对集群主机（6 条）" "[ $rc -eq 0 ] && [ \$(n 'add-port=700[01]/tcp') -eq 2 ] && [ \$(n 'add-rich-rule') -eq 6 ] && [ \$(n 'add-rich-rule.*port port=700[01] ') -eq 0 ]"
node ufw0; : > "$N/ufw_active"; : > "$N/docker_running"; CIDR=""
ot "$NEW"
check "ufw 不配 ALLOW_CIDR：数据端口对所有来源开放，总线端口仍只对集群主机" "[ $rc -eq 0 ] && [ \$(n 'ufw allow 700[01]/tcp') -eq 2 ] && [ \$(n 'ufw allow from .* to any port 700[01] ') -eq 0 ] && [ \$(n 'to any port 1700[01] ') -eq 6 ]"
node fw; : > "$N/firewalld_running"; : > "$N/docker_running"; CIDR="10.1.0.0/16 192.168.5.0/24"
ot "$NEW"
check "配了 ALLOW_CIDR：不再对所有来源开放数据端口" "[ \$(n 'add-port=') -eq 0 ]"

echo "== B. 防火墙（ufw）=="
node ufw; : > "$N/ufw_active"; : > "$N/docker_running"; CIDR="10.1.0.0/16"
ot "$NEW"
check "数据端口：集群主机 + 客户端网段" "[ $rc -eq 0 ] && [ \$(n 'ufw allow from 10.0.0.1[123] to any port 700[01] ') -eq 6 ] && [ \$(n 'ufw allow from 10.1.0.0/16 to any port 700[01] ') -eq 2 ]"
check "总线端口不对客户端网段开放" "[ \$(n 'ufw allow from 10.1.0.0/16 to any port 1700') -eq 0 ] && [ \$(n 'to any port 1700[01] ') -eq 6 ]"

echo "== C. daemon.json 新写入后让运行中的 Docker 生效 =="
CIDR=""; MIRROR="https://mirror.example.com https://m2.example.com/"
node d1; : > "$N/docker_running"
ot "$NEW"
check "写入了 daemon.json（两个镜像地址 + live-restore）" "[ $rc -eq 0 ] && grep -q '\"registry-mirrors\": \[\"https://mirror.example.com\",\"https://m2.example.com/\"\]' $N/etc/docker/daemon.json && grep -q '\"live-restore\": true' $N/etc/docker/daemon.json"
check "Docker 在运行：只 reload，不重启" "[ \$(n 'systemctl reload docker') -eq 1 ] && [ \$(n 'systemctl restart docker') -eq 0 ]"
check "提示未重启" "grep -q '未重启，运行中的容器不受影响' $OUT"
node d2; : > "$N/docker_running"; : > "$N/reload_noop"
ot "$NEW"
check "reload 后镜像加速没生效：退回重启" "[ $rc -eq 0 ] && [ \$(n 'systemctl reload docker') -eq 1 ] && [ \$(n 'systemctl restart docker') -eq 1 ] && grep -q '改为重启 Docker' $OUT"
node d2b; : > "$N/docker_running"; : > "$N/reload_unsupported"
ot "$NEW"
check "单元不支持 reload：退回重启" "[ $rc -eq 0 ] && [ \$(n 'systemctl restart docker') -eq 1 ]"
node d3; : > "$N/docker_running"; echo '{"log-driver":"json-file"}' > "$N/etc/docker/daemon.json"; cp "$N/etc/docker/daemon.json" "$R/dj.before"
ot "$NEW"
check "daemon.json 已存在：不改、不 reload、不重启" "[ $rc -eq 0 ] && cmp -s $N/etc/docker/daemon.json $R/dj.before && [ \$(n 'reload docker') -eq 0 ] && [ \$(n 'restart docker') -eq 0 ] && grep -q '已存在，未改动' $OUT"
node d4
ot "$NEW"
check "Docker 没在运行：启动它，不 reload" "[ $rc -eq 0 ] && [ \$(n 'systemctl start docker') -eq 1 ] && [ \$(n 'reload docker') -eq 0 ] && [ \$(n 'restart docker') -eq 0 ]"
node d5; : > "$N/docker_running"; MIRROR=""
ot "$NEW"
check "没配镜像加速：不写 daemon.json、不动 Docker" "[ $rc -eq 0 ] && [ ! -e $N/etc/docker/daemon.json ] && [ \$(n 'reload docker') -eq 0 ] && [ \$(n 'restart docker') -eq 0 ] && [ \$(n 'start docker') -eq 0 ]"

echo "== D. 保留端口：合并进共用文件，旧文件并入后删除 =="
node rp; : > "$N/docker_running"
RP=$N/etc/sysctl.d/99-zz-reserved-ports.conf
printf '# 别的工具写的\nnet.ipv4.ip_local_reserved_ports = 1883,4370,20000-20399\n' > "$RP"
echo 'net.ipv4.ip_local_reserved_ports = 6379,16379' > "$N/etc/sysctl.d/99-redis-ports.conf"
echo "1883,4370,6379,16379,20000-20399" > "$N/kernel_reserved_ports"
ot "$NEW"
val=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$RP")
echo "  合并结果：$val"
check "脚本退出码 0，且只有一行取值" "[ $rc -eq 0 ] && [ \$(grep -c '^net.ipv4.ip_local_reserved_ports' $RP) -eq 1 ]"
for p in 1883 4370 20000-20399 6379 16379 7000 17000 7001 17001; do
  check "  保留了 $p" "echo ',$val,' | grep -q ',$p,'"
done
check "没有重复项" "[ \"\$(echo $val | tr ',' '\n' | sort | uniq -d | wc -l | tr -d ' ')\" = 0 ]"
check "旧文件 99-redis-ports.conf 已删除" "[ ! -e $N/etc/sysctl.d/99-redis-ports.conf ]"
check "内核里生效的就是合并后的值" "[ \"\$(cat $N/kernel_reserved_ports)\" = \"$val\" ]"
ot "$NEW"
check "重复执行结果不变" "[ $rc -eq 0 ] && [ \"\$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' $RP)\" = \"$val\" ]"

if [ -n "$ORIG" ]; then
  echo "== 对照：原件的节点脚本 =="
  node o-fw; : > "$N/firewalld_running"; : > "$N/docker_running"; MIRROR=""; CIDR="10.1.0.0/16"
  ot "$ORIG"
  check "原件：配了 ALLOW_CIDR 后数据端口不再对集群主机开放（缺陷存在）" "[ \$(n 'source address=10.0.0.1[123] port port=700[01] ') -eq 0 ]"
  node o-d1; : > "$N/docker_running"; CIDR=""; MIRROR="https://mirror.example.com"
  ot "$ORIG"
  check "原件：写了 daemon.json 却既不 reload 也不重启（缺陷存在）" "[ -s $N/etc/docker/daemon.json ] && [ \$(n 'reload docker') -eq 0 ] && [ \$(n 'restart docker') -eq 0 ]"
  node o-rp; : > "$N/docker_running"; MIRROR=""
  echo "1883,4370,20000-20399" > "$N/kernel_reserved_ports"
  ot "$ORIG"
  check "原件：别的集群保留的端口被冲掉（缺陷存在）" "! grep -q 1883 $N/kernel_reserved_ports"
  echo "  原件执行后内核里的值：$(cat "$N/kernel_reserved_ports")"
else
  echo "== （没有原件压缩包，跳过对照） =="
fi

# ---------------------------------------------------------------- 第二部分
mkr() { # $1=标签 $2=包目录
  [ -n "${1:-}" ] || exit 1
  S=$R/$1; rm -rf "$S" "$R/nodes-$1" "$R/state-$1"; mkdir -p "$S" "$R/nodes-$1" "$R/state-$1"
  cp -R "$2" "$S/redis-cluster"; cd "$S/redis-cluster" || exit 1
  rm -rf output cluster.conf
  export FAKE_PREFIX=$R/NODE FAKE_NODES=$R/nodes-$1 FAKE_STATE=$R/state-$1 FAKE_LOG=$R/$1.log FAKE_FIX=$R/fixtures
  export FAKE_REMOTE_BIN=$R/fake-remote-redis PATH=$R/fake:$R/stubs:$ORIG_PATH
  sed -e "s#^DATA_DIR=.*#DATA_DIR=$R/NODE/data/redis-cluster#" cluster.conf.example > cluster.conf
  mkdir -p output/redis-cluster
  printf '0 master 10.0.0.11 7000\n1 master 10.0.0.12 7000\n2 master 10.0.0.13 7000\n0 replica 10.0.0.12 7001\n1 replica 10.0.0.13 7001\n2 replica 10.0.0.11 7001\n' > output/redis-cluster/topology.txt
  healthy
  : > "$FAKE_LOG"
}
healthy() {
  rm -f "$FAKE_STATE"/*.down "$FAKE_STATE/cluster_nodes_fail"
  cat > "$FAKE_STATE/cluster-nodes" <<'EOF'
id-m0 10.0.0.11:7000@17000 myself,master - 0 0 1 connected 0-5460
id-m1 10.0.0.12:7000@17000 master - 0 0 2 connected 5461-10922
id-m2 10.0.0.13:7000@17000 master - 0 0 3 connected 10923-16383
id-r0 10.0.0.12:7001@17001 slave id-m0 0 0 1 connected
id-r1 10.0.0.13:7001@17001 slave id-m1 0 0 2 connected
id-r2 10.0.0.11:7001@17001 slave id-m2 0 0 3 connected
EOF
}
one_down() { # 10.0.0.11:7000 宕机
  healthy; : > "$FAKE_STATE/10.0.0.11.7000.down"
  sed -i '' 's/^id-m0 10.0.0.11:7000@17000 myself,master - 0 0 1 connected/id-m0 10.0.0.11:7000@17000 master,fail - 0 0 1 disconnected/' "$FAKE_STATE/cluster-nodes"
}
run() { /bin/bash ./deploy.sh "$@" > "$OUT" 2>&1; rc=$?; sleep 1; }

mkr redis "$NEW"
echo "== E. 全部正常 =="
run status
check "status 退出码 0，6 个实例都列出" "[ $rc -eq 0 ] && [ \$(grep -c '10.0.0.1[123]:700[01]' $OUT) -ge 6 ]"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "没有任何 FAIL 行" "! grep -q 'FAIL' $OUT"
run check
check "check 退出码 0，健康检查通过" "[ $rc -eq 0 ] && grep -q '健康检查通过' $OUT"

echo "== F. 一个实例宕机：正常报告，不误报「执行失败」 =="
one_down
run status
check "status 退出码 0，宕机的实例标为不可达" "[ $rc -eq 0 ] && grep '10.0.0.11:7000' $OUT | grep -q '不可达'"
check "没有「执行失败」「意外退出」" "! grep -q '执行失败\|意外退出' $OUT"
run check
check "check 退出码 1，并指出是哪个实例" "[ $rc -eq 1 ] && grep -q '10.0.0.11:7000 状态异常' $OUT"
check "check 没有「意外退出」" "! grep -q '执行失败\|意外退出' $OUT"
run create
check "create 明确说明哪个实例不可用" "[ $rc -ne 0 ] && grep -q '10.0.0.11:7000 不可用，请先执行 install' $OUT"
check "create 只有这一条 FAIL，没有刷屏" "[ \$(grep -c 'FAIL' $OUT) -eq 1 ]"

echo "== G. 全部宕机 =="
for hp in 10.0.0.11.7000 10.0.0.12.7000 10.0.0.13.7000 10.0.0.12.7001 10.0.0.13.7001 10.0.0.11.7001; do : > "$FAKE_STATE/$hp.down"; done
run status
check "status 失败并说明原因" "[ $rc -ne 0 ] && grep -q '找不到可用的集群节点' $OUT"
check "只有这一条 FAIL" "[ \$(grep -c 'FAIL' $OUT) -eq 1 ]"

echo "== H. 真正的意外失败：报一次，带上出错的位置 =="
healthy; : > "$FAKE_STATE/cluster_nodes_fail"
run status
check "status 非 0 退出" "[ $rc -ne 0 ]"
check "「意外退出」恰好一条，指出 cluster_status" "[ \$(grep -c '意外退出' $OUT) -eq 1 ] && grep '意外退出' $OUT | grep -q 'cluster_status'"
grep '意外退出' "$OUT" | cut -c1-160

if [ -n "$ORIG" ]; then
  echo "== 对照：原件 =="
  mkr redis-old "$ORIG"
  one_down
  run status
  check "原件：实例宕机时 status 误报「执行失败」（缺陷存在）" "grep -q '执行失败' $OUT"
  echo "  原件误报条数（status）：$(grep -c '执行失败' "$OUT")"
  run create
  check "原件：create 等待期间刷出多条「执行失败」（缺陷存在）" "[ \$(grep -c '执行失败' $OUT) -ge 5 ]"
  echo "  原件误报条数（create）：$(grep -c '执行失败' "$OUT")"
else
  echo "== （没有原件压缩包，跳过对照） =="
fi

echo "结果：$pass 通过，$fail 失败"
[ $fail -eq 0 ]
