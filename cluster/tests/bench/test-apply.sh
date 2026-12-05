#!/bin/bash
# 本机验证 remote/apply-config.sh 的语义（不连任何主机）
set -u
SCRIPT=$1
T=$(mktemp -d "${QIMEN_BENCH:-/tmp}/apply.XXXXXX")
BASE=$T/opt/chcluster
OWN="$(id -u):$(id -g)"
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
ino() { stat -f %i "$1" 2>/dev/null || stat -c %i "$1"; }
stage() { # 生成一份暂存目录：$1=版本号 $2=是否含 keepalived $3=是否含 keeper
  rm -rf "$BASE/.incoming"; mkdir -p "$BASE/.incoming/clickhouse/config.d" "$BASE/.incoming/clickhouse/users.d" "$BASE/.incoming/haproxy"
  echo "CH_IMAGE=v$1" > "$BASE/.incoming/.env"
  echo "compose v$1" > "$BASE/.incoming/docker-compose.yml"
  echo "8 16384" > "$BASE/.incoming/.hardware"
  echo "<cluster v='$1'/>" > "$BASE/.incoming/clickhouse/config.d/cluster.xml"
  echo "<users v='$1'/>" > "$BASE/.incoming/clickhouse/users.d/users.xml"
  echo "client v$1" > "$BASE/.incoming/clickhouse/client.xml"
  echo "haproxy v$1" > "$BASE/.incoming/haproxy/haproxy.cfg"
  if [ "$2" = 1 ]; then mkdir -p "$BASE/.incoming/keepalived"; echo "ka v$1" > "$BASE/.incoming/keepalived/keepalived.conf"; echo "chk" > "$BASE/.incoming/keepalived/check_haproxy.sh"; fi
  if [ "$3" = 1 ]; then mkdir -p "$BASE/.incoming/keeper"; echo "keeper v$1" > "$BASE/.incoming/keeper/keeper_config.xml"; fi
  chmod -R go-rwx "$BASE/.incoming"
}
mkdir -p "$BASE"

echo "== 1. 首次安装 =="
stage 1 1 1
echo "<old/>" > "$BASE/.incoming/clickhouse/config.d/legacy.xml"
bash "$SCRIPT" --base-dir "$BASE" --owner "$OWN"; rc=$?
check "退出码 0" "[ $rc -eq 0 ]"
check "文件就位" "[ -f $BASE/clickhouse/config.d/cluster.xml ] && [ -f $BASE/clickhouse/users.d/users.xml ] && [ -f $BASE/keeper/keeper_config.xml ] && [ -f $BASE/keepalived/keepalived.conf ]"
check "暂存目录已清理" "[ ! -e $BASE/.incoming ]"
check ".env 权限 600" "[ \"\$(stat -f %Lp $BASE/.env 2>/dev/null || stat -c %a $BASE/.env)\" = 600 ]"
check "部署目录权限 700" "[ \"\$(stat -f %Lp $BASE 2>/dev/null || stat -c %a $BASE)\" = 700 ]"
check "config.d 权限 700" "[ \"\$(stat -f %Lp $BASE/clickhouse/config.d 2>/dev/null || stat -c %a $BASE/clickhouse/config.d)\" = 700 ]"
i_cfg=$(ino "$BASE/clickhouse/config.d"); i_usr=$(ino "$BASE/clickhouse/users.d"); i_client=$(ino "$BASE/clickhouse/client.xml")
i_hap=$(ino "$BASE/haproxy/haproxy.cfg")

echo "== 2. 再次 push：内容变了、legacy.xml 不再生成、新增 extra.xml =="
# 模拟运行中的容器：一直开着 config.d 目录本身
exec 9<"$BASE/clickhouse/config.d"
stage 2 1 1
echo "<extra/>" > "$BASE/.incoming/clickhouse/config.d/extra.xml"
out=$(bash "$SCRIPT" --base-dir "$BASE" --owner "$OWN"); rc=$?
check "退出码 0" "[ $rc -eq 0 ]"
check "config.d 目录没有被重建（inode 不变）" "[ \"$(ino "$BASE/clickhouse/config.d")\" = \"$i_cfg\" ]"
check "users.d 目录没有被重建（inode 不变）" "[ \"$(ino "$BASE/clickhouse/users.d")\" = \"$i_usr\" ]"
check "内容已更新" "grep -q \"v='2'\" $BASE/clickhouse/config.d/cluster.xml && grep -q \"v='2'\" $BASE/clickhouse/users.d/users.xml && grep -q 'v2' $BASE/.env"
check "旧文件 legacy.xml 已删除" "[ ! -e $BASE/clickhouse/config.d/legacy.xml ]"
check "删除有提示" "echo \"$out\" | grep -q 'clickhouse/config.d/legacy.xml'"
check "新文件 extra.xml 已出现" "[ -f $BASE/clickhouse/config.d/extra.xml ]"
check "client.xml 是原地改写（inode 不变）：按单文件挂载的容器里立刻看到新密码，和服务端热加载的账号对得上" "[ \"$(ino "$BASE/clickhouse/client.xml")\" = \"$i_client\" ] && grep -q 'client v2' $BASE/clickhouse/client.xml"
check "client.xml 的属主权限保持 600" "[ \"\$(stat -f %Lp $BASE/clickhouse/client.xml 2>/dev/null || stat -c %a $BASE/clickhouse/client.xml)\" = 600 ]"
check "其余单文件是整体替换（inode 变了，运行中的容器继续用旧内容直到重建）" "[ \"$(ino "$BASE/haproxy/haproxy.cfg")\" != \"$i_hap\" ] && grep -q 'haproxy v2' $BASE/haproxy/haproxy.cfg"
check "从“容器”一侧看：目录里是新文件" "[ \"\$(ls /dev/fd/9 2>/dev/null | tr '\n' ' ')\" = 'cluster.xml extra.xml ' ] || ls $BASE/clickhouse/config.d | tr '\n' ' ' | grep -q 'cluster.xml extra.xml'"
exec 9<&-

echo "== 3. 对照：旧做法（rm -rf 后重新解包）目录会被重建 =="
D=$T/old; mkdir -p "$D/config.d"; echo x > "$D/config.d/a.xml"; i_old=$(ino "$D/config.d")
exec 8<"$D/config.d"; rm -rf "$D/config.d"; mkdir -p "$D/config.d"; echo y > "$D/config.d/a.xml"
check "旧做法 inode 改变（容器仍挂着被清空的旧目录）" "[ \"$(ino "$D/config.d")\" != \"$i_old\" ]"
exec 8<&-

echo "== 4. 取消 VIP：keepalived 目录被移除；去掉 keeper 角色：keeper 目录保留 =="
stage 3 0 0
bash "$SCRIPT" --base-dir "$BASE" --owner "$OWN"; rc=$?
check "退出码 0" "[ $rc -eq 0 ]"
check "keepalived 目录已移除" "[ ! -e $BASE/keepalived ]"
check "keeper 目录原样保留" "[ -f $BASE/keeper/keeper_config.xml ] && grep -q 'v2' $BASE/keeper/keeper_config.xml"

echo "== 5. 传输中断（暂存目录不完整）：拒绝执行且不改动部署目录 =="
before=$(cd "$BASE" && find . -type f | LC_ALL=C sort | xargs shasum | shasum)
rm -rf "$BASE/.incoming"; mkdir -p "$BASE/.incoming/clickhouse/config.d"; echo "<half/>" > "$BASE/.incoming/clickhouse/config.d/cluster.xml"
bash "$SCRIPT" --base-dir "$BASE" --owner "$OWN" 2>"$T/err"; rc=$?
rm -rf "$BASE/.incoming"
after=$(cd "$BASE" && find . -type f | LC_ALL=C sort | xargs shasum | shasum)
check "退出码非 0" "[ $rc -ne 0 ]"
check "提示不完整" "grep -q '不完整' $T/err"
check "部署目录未改动" "[ \"$before\" = \"$after\" ]"

echo "== 6. 参数保护 =="
bash "$SCRIPT" --base-dir / --owner "$OWN" 2>/dev/null; check "拒绝 /" "[ $? -ne 0 ]"
bash "$SCRIPT" --base-dir relative/dir --owner "$OWN" 2>/dev/null; check "拒绝相对路径" "[ $? -ne 0 ]"
bash "$SCRIPT" --base-dir "$T/nope" --owner "$OWN" 2>/dev/null; check "暂存目录不存在时报错" "[ $? -ne 0 ]"

echo "结果：$pass 通过，$fail 失败"
rm -rf "$T"
[ $fail -eq 0 ]
