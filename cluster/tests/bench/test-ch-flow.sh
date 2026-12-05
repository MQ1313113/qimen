#!/bin/bash
# ClickHouse 包离线流程回归：假 ssh + 假 docker，不连任何主机
set -u
R=${QIMEN_BENCH:?请通过 cluster/tests/run-all.sh 运行}
S=$R/ch; rm -rf "$S" "$R/nodes-ch" "$R/state-ch"; mkdir -p "$S" "$R/nodes-ch" "$R/state-ch"
cp -R "$1" "$S/clickhouse-cluster"; cd "$S/clickhouse-cluster"
export FAKE_PREFIX=$R/NODE FAKE_NODES=$R/nodes-ch FAKE_STATE=$R/state-ch FAKE_LOG=$R/ch.log
export FAKE_REMOTE_BIN=$R/fake-remote PATH=$R/fake:$R/stubs:$PATH
sed -e "s#^BASE_DIR=.*#BASE_DIR=$FAKE_PREFIX/opt/chcluster#" cluster.conf.example > cluster.conf
: > "$FAKE_STATE/10.0.0.11.keeper_leader"
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
ino() { stat -f %i "$1"; }
ups() { grep -c "docker compose up" "$FAKE_LOG" 2>/dev/null || true; }
N=$FAKE_NODES/10.0.0.11/opt/chcluster

/bin/bash ./deploy.sh render --assume-cpu 16 --assume-mem-gb 64 >/dev/null 2>&1 || { echo "render 失败"; exit 1; }

echo "== A. 首次 push =="
: > "$FAKE_LOG"
/bin/bash ./deploy.sh push > "$R/out.txt" 2>&1; rc=$?
check "push 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -5 "$R/out.txt"
check "6 台都收到配置" "[ \$(ls -d $FAKE_NODES/*/opt/chcluster/docker-compose.yml | wc -l) -eq 6 ]"
check "节点目录与渲染结果一致（除属主权限外）" "diff -r build/10.0.0.11 $N >/dev/null"
check "没有残留暂存目录" "[ -z \"\$(find $FAKE_NODES -name .incoming)\" ]"
check "每台都拉了镜像" "[ \$(grep -c 'docker compose pull' $FAKE_LOG) -eq 6 ]"
i1=$(ino "$N/clickhouse/config.d")

echo "== B. 集群运行中再次 push（节点上有一个旧版本遗留文件） =="
echo "<legacy/>" > "$N/clickhouse/config.d/zz_legacy.xml"
/bin/bash ./deploy.sh push > "$R/out.txt" 2>&1; rc=$?
check "push 退出码 0" "[ $rc -eq 0 ]"
check "config.d 没有被重建" "[ \"$(ino "$N/clickhouse/config.d")\" = \"$i1\" ]"
check "遗留文件已清理" "[ ! -e $N/clickhouse/config.d/zz_legacy.xml ]"
check "节点目录仍与渲染结果一致" "diff -r build/10.0.0.11 $N >/dev/null"

echo "== C. 全部健康时滚动重启 =="
: > "$FAKE_LOG"
/bin/bash ./deploy.sh restart > "$R/out.txt" 2>&1; rc=$?
check "restart 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -5 "$R/out.txt"
check "Keeper 先 follower 后 leader" "[ \"\$(grep 'compose up -d --force-recreate keeper' $FAKE_LOG | awk '{print \$1}' | tr '\n' ' ')\" = '10.0.0.12 10.0.0.13 10.0.0.11 ' ]"
check "4 台 ClickHouse 依次重启" "[ \"\$(grep 'compose up -d --force-recreate clickhouse' $FAKE_LOG | awk '{print \$1}' | tr '\n' ' ')\" = '10.0.0.11 10.0.0.12 10.0.0.13 10.0.0.14 ' ]"
check "2 台 HAProxy 重启" "[ \$(grep -c 'compose up -d --force-recreate haproxy' $FAKE_LOG) -eq 2 ]"

echo "== D. 有一台 ClickHouse 复制表只读：不应开始 =="
: > "$FAKE_LOG"; : > "$FAKE_STATE/10.0.0.13.readonly"
/bin/bash ./deploy.sh restart > "$R/out.txt" 2>&1; rc=$?
check "restart 被拒绝（退出码非 0）" "[ $rc -ne 0 ]"
check "提示里点名了 10.0.0.13 并说明原因，且只点了它" "grep -q '没有通过检查（括号里是原因）： 10.0.0.13(复制表只读 1 张，最大延迟 0 秒，最大队列 0)。' $R/out.txt"
check "一台都没有重启" "[ \"$(ups)\" = 0 ]"
grep FAIL "$R/out.txt" | cut -c1-200

echo "== E. 有一台 ClickHouse 容器不健康：rolling-upgrade 也不应开始 =="
rm -f "$FAKE_STATE/10.0.0.13.readonly"; : > "$FAKE_STATE/10.0.0.14.unhealthy"; : > "$FAKE_LOG"
/bin/bash ./deploy.sh rolling-upgrade ch clickhouse/clickhouse-server:26.3 > "$R/out.txt" 2>&1; rc=$?
check "rolling-upgrade 被拒绝，原因是容器不健康" "[ $rc -ne 0 ] && grep -q ' 10.0.0.14(容器状态 unhealthy)。' $R/out.txt"
check "一台都没有重启" "[ \"$(ups)\" = 0 ]"
rm -f "$FAKE_STATE/10.0.0.14.unhealthy"

echo "== F. 有一台 Keeper 没响应：不应开始 =="
: > "$FAKE_STATE/10.0.0.12.keeper_down"; : > "$FAKE_LOG"
/bin/bash ./deploy.sh restart > "$R/out.txt" 2>&1; rc=$?
check "restart 被拒绝" "[ $rc -ne 0 ] && grep -q 'Keeper 未全部就绪.*10.0.0.12(无响应)' $R/out.txt"
check "一台都没有重启" "[ \"$(ups)\" = 0 ]"
rm -f "$FAKE_STATE/10.0.0.12.keeper_down"

echo "== G. --force 跳过检查（写在命令后面；该节点重启后恢复） =="
: > "$FAKE_STATE/10.0.0.13.unhealthy"; : > "$FAKE_STATE/10.0.0.13.heal_on_restart"; : > "$FAKE_LOG"
/bin/bash ./deploy.sh restart --force > "$R/out.txt" 2>&1; rc=$?
check "restart --force 完成" "[ $rc -eq 0 ] && grep -q '滚动重启完成' $R/out.txt"; [ $rc -eq 0 ] || tail -5 "$R/out.txt"
check "给出了跳过检查的警告" "[ \$(grep -c '已指定 --force' $R/out.txt) -eq 2 ]"

echo "== H. --force 写在命令前面同样生效 =="
: > "$FAKE_STATE/10.0.0.13.unhealthy"; : > "$FAKE_LOG"
/bin/bash ./deploy.sh --force rolling-upgrade ch clickhouse/clickhouse-server:26.3 > "$R/out.txt" 2>&1; rc=$?
check "带 --force 的 rolling-upgrade 完成" "[ $rc -eq 0 ] && grep -q '滚动升级完成' $R/out.txt"; [ $rc -eq 0 ] || tail -5 "$R/out.txt"
check ".env 里的镜像已更新" "grep -q '^CH_IMAGE=clickhouse/clickhouse-server:26.3' $N/.env"

echo "== I. 传输中途 ssh 断开：部署目录不被改动 =="
before=$(cd "$N" && find . -type f | LC_ALL=C sort | xargs shasum | shasum)
: > "$FAKE_STATE/10.0.0.11.ssh_down"
/bin/bash ./deploy.sh push > "$R/out.txt" 2>&1; rc=$?
rm -f "$FAKE_STATE/10.0.0.11.ssh_down"
after=$(cd "$N" && find . -type f | LC_ALL=C sort | xargs shasum | shasum)
check "push 失败退出" "[ $rc -ne 0 ]"
check "部署目录未改动" "[ \"$before\" = \"$after\" ]"

echo "== P. 集群运行中改了 default 密码：render → push → restart（标准流程）要走得通 =="
# 假 docker 模拟了挂载方式：users.d 按目录挂载（服务端热加载到新密码），client.xml 按单个文件挂载
i_client=$(ino "$N/clickhouse/client.xml")
sed -i '' 's/^DEFAULT_PASSWORD=.*/DEFAULT_PASSWORD="Rotated_Admin_789"/' cluster.conf
/bin/bash ./deploy.sh render --assume-cpu 16 --assume-mem-gb 64 > "$R/out.txt" 2>&1 || { echo "render 失败"; tail -5 "$R/out.txt"; }
/bin/bash ./deploy.sh push > "$R/out.txt" 2>&1; rc=$?
check "push 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -5 "$R/out.txt"
check "容器内客户端用的 client.xml 原地换成了新密码（文件本身没换，容器里立刻可见）" "[ \"$(ino "$N/clickhouse/client.xml")\" = \"$i_client\" ] && grep -q 'Rotated_Admin_789' $N/clickhouse/client.xml"
: > "$FAKE_LOG"
/bin/bash ./deploy.sh restart > "$R/out.txt" 2>&1; rc=$?
check "restart 不需要 --force 就能完成" "[ $rc -eq 0 ] && grep -q '滚动重启完成' $R/out.txt && ! grep -q '已指定 --force' $R/out.txt"; [ $rc -eq 0 ] || tail -5 "$R/out.txt"
check "4 台 ClickHouse 都重启了" "[ \$(grep -c 'compose up -d --force-recreate clickhouse' $FAKE_LOG) -eq 4 ]"

echo "== 对照：如果 client.xml 也按“整体替换文件”处理（上一版的做法） =="
sed -i '' 's/^INPLACE_FILES=.*/INPLACE_FILES=""/' remote/apply-config.sh
sed -i '' 's/^DEFAULT_PASSWORD=.*/DEFAULT_PASSWORD="Rotated_Again_000"/' cluster.conf
/bin/bash ./deploy.sh render --assume-cpu 16 --assume-mem-gb 64 > "$R/out.txt" 2>&1 || { echo "render 失败"; tail -5 "$R/out.txt"; }
/bin/bash ./deploy.sh push > "$R/out.txt" 2>&1
: > "$FAKE_LOG"
/bin/bash ./deploy.sh restart > "$R/out.txt" 2>&1; rc=$?
check "（对照）容器里的客户端还拿着旧密码，restart 的检查过不去（缺陷存在）" "[ $rc -ne 0 ] && [ \"$(ups)\" = 0 ]"
check "（对照）即便如此，提示说的是“查询执行不了”，没有把节点说成不健康" "grep -q '10.0.0.11(容器健康，但查询执行不了：账号密码或端口对不上？)' $R/out.txt"

echo "结果：$pass 通过，$fail 失败"
[ $fail -eq 0 ]
