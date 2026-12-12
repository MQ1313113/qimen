#!/bin/bash
# 「卸载」的离线测试（不连任何主机）：六个 Compose 包共用的 remote/uninstall.sh + 每个服务包都有停止和卸载。
# 假 docker 带状态：$FAKE/containers 里列着还在的容器，compose down 把它清空（FAKE_DOWN_FAIL 时失败，FAKE_DOWN_LEAVES 时留一个）。
# QIMEN_TEST_PACK=<ClickHouse 包的副本> 可以指到改过的副本上做反向验证。
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd -P)
PACKS="$ROOT/src-tauri/packs"
PACK=${QIMEN_TEST_PACK:-$PACKS/clickhouse}
TMP=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "$TMP"' EXIT
pass=0; fail=0
ok() { pass=$((pass + 1)); echo "  [ OK ] $*"; }
bad() { fail=$((fail + 1)); echo "  [FAIL] $*"; }
FAKE="$TMP/fake"; BIN="$TMP/bin"; mkdir -p "$FAKE" "$BIN"
cat >"$BIN/docker" <<'EOS'
#!/bin/bash
echo "docker $*" >>"$FAKE/calls"
case "$1 $2" in
  "compose down")
    [ -z "${FAKE_DOWN_FAIL:-}" ] || { echo "Error response from daemon: cannot stop container" >&2; exit 1; }
    if [ -n "${FAKE_DOWN_LEAVES:-}" ]; then echo abc123 >"$FAKE/containers"; else : >"$FAKE/containers"; fi
    exit 0 ;;
  "compose ps") cat "$FAKE/containers" 2>/dev/null; exit 0 ;;
  "network inspect") [ -f "$FAKE/net-$3" ] && exit 0; echo; echo "Error: No such network: $3" >&2; exit 1 ;;
  "network rm")
    [ -z "${FAKE_NET_BUSY:-}" ] || { echo "Error response from daemon: network $3 has active endpoints" >&2; exit 1; }
    rm -f "$FAKE/net-$3"; exit 0 ;;
esac
exit 0
EOS
chmod +x "$BIN/docker"
export FAKE QIMEN_ALLOW_NONROOT=1
fresh() {
  rm -rf "$TMP/opt" "$TMP/data"; mkdir -p "$TMP/opt/ch/clickhouse" "$TMP/data/ch/data" "$TMP/data/keeper/data"
  echo "services: {}" >"$TMP/opt/ch/docker-compose.yml"; echo x >"$TMP/data/ch/data/part"; echo y >"$TMP/data/keeper/data/log"
  echo c1 >"$FAKE/containers"; : >"$FAKE/calls"; rm -f "$FAKE"/net-*
  export BASE_DIR="$TMP/opt/ch"; unset PURGE QIMEN_LAYOUT LOCAL_SUBNET QIMEN_INSTANCE FAKE_DOWN_FAIL FAKE_DOWN_LEAVES FAKE_NET_BUSY
}
run() { PATH="$BIN:/usr/bin:/bin" /bin/bash "$PACK/remote/uninstall.sh" "$@" </dev/null 2>&1; }
# expect <说明> <退出码> <输出里要有的话> <命令…>
expect() {
  local what=$1 code=$2 want=$3 out rc; shift 3
  out=$("$@"); rc=$?
  if [ "$rc" != "$code" ]; then bad "${what}：退出码 ${rc}，期望 ${code}"; printf '%s\n' "$out" | tail -n 3 | sed 's/^/        /'; return; fi
  if printf '%s' "$out" | grep -qF -- "$want"; then ok "$what"; else bad "${what}：输出里没有「${want}」"; printf '%s\n' "$out" | tail -n 3 | sed 's/^/        /'; fi
}

echo "== 六个包里的 uninstall.sh 一字不差 =="
for p in emqx kafka rocketmq rabbitmq minio; do
  cmp -s "$PACKS/clickhouse/remote/uninstall.sh" "$PACKS/$p/remote/uninstall.sh" && ok "$p 和 ClickHouse 包里的相同" || bad "$p 的 remote/uninstall.sh 和 ClickHouse 包里的不一样（要一起改）"
done

echo "== 默认：只移除容器，数据和配置都留着 =="
fresh
expect "卸载" 0 "已卸载（只移除了容器）" run "$TMP/data/ch" "$TMP/data/keeper"
grep -q "^docker compose down -t 60 --remove-orphans$" "$FAKE/calls" && ok "用 compose down 移除（连同清单里已经没有的容器）" || bad "没有 compose down：$(cat "$FAKE/calls")"
[ -f "$TMP/data/ch/data/part" ] && [ -f "$TMP/data/keeper/data/log" ] && [ -f "$TMP/opt/ch/docker-compose.yml" ] && ok "数据目录、部署目录都还在" || bad "没勾删除数据却删了东西"
expect "说清东西留在哪、怎么彻底删" 0 "勾「同时删除数据」" run "$TMP/data/ch"
fresh; rm -f "$TMP/opt/ch/docker-compose.yml"
expect "没装过 / 已经卸载：不报错，说明白" 0 "没有装过，或者已经卸载了" run "$TMP/data/ch"
grep -q "compose down" "$FAKE/calls" && bad "没有容器配置还去 compose down" || ok "没有去碰 docker"

echo "== 勾了同时删除数据 =="
fresh; export PURGE=true
expect "卸载并删除数据" 0 "数据和配置都删掉了" run "$TMP/data/ch" "$TMP/data/keeper"
[ ! -e "$TMP/data/ch" ] && [ ! -e "$TMP/data/keeper" ] && [ ! -e "$TMP/opt/ch" ] && ok "数据目录（两个）和部署目录都删了" || bad "还有残留"
[ -d "$TMP/data" ] && [ -d "$TMP/opt" ] && ok "上一层目录没有动" || bad "把上一层也删了"
expect "再点一次：没有东西可删也不报错" 0 "已卸载" run "$TMP/data/ch" "$TMP/data/keeper"

echo "== 不敢删的目录：一个都不删、容器也不动 =="
for d in / /data /etc/clickhouse /usr/local/../lib "relative/dir" "/var/lib/docker/volumes" "/data//ch" "/home"; do
  fresh; export PURGE=true
  expect "数据目录是「${d}」：拒绝" 1 "什么都没有动" run "$TMP/data/ch" "$d"
  [ -f "$TMP/data/ch/data/part" ] && [ "$(cat "$FAKE/containers")" = c1 ] && ! grep -q "compose down" "$FAKE/calls" && ok "  别的目录没删、容器没动" || bad "  拒绝之前已经动了东西"
done
fresh
expect "没勾删除数据时，目录写得再怪也不碰它（照常卸容器）" 0 "已卸载（只移除了容器）" run /data
fresh; export BASE_DIR=/etc
expect "部署目录是系统目录：拒绝" 1 "部署目录不对，不敢动" run "$TMP/data/ch"
fresh; export BASE_DIR=/opt
expect "部署目录只有一层：拒绝" 1 "部署目录不对，不敢动" run "$TMP/data/ch"

echo "== 容器移除不掉：数据不动 =="
fresh; export PURGE=true FAKE_DOWN_FAIL=1
expect "compose down 失败" 1 "移除容器失败" run "$TMP/data/ch"
[ -f "$TMP/data/ch/data/part" ] && [ -f "$TMP/opt/ch/docker-compose.yml" ] && ok "数据和配置都没删" || bad "容器没移除掉却删了数据"
fresh; export PURGE=true FAKE_DOWN_LEAVES=1
expect "down 说成功但容器还在：如实失败" 1 "还有容器没有移除掉" run "$TMP/data/ch"
[ -f "$TMP/data/ch/data/part" ] && ok "数据没删" || bad "容器还在却删了数据"
fresh; export PURGE=true
out=$(PATH="/usr/bin:/bin" QIMEN_NO_DOCKER=1 /bin/bash -c 'PATH=/usr/bin:/bin; command -v docker >/dev/null 2>&1 && exit 9; /bin/bash "$0" "$1" </dev/null 2>&1' "$PACK/remote/uninstall.sh" "$TMP/data/ch"); rc=$?
if [ "$rc" = 9 ]; then ok "（本机装着真的 docker，跳过「没有 docker」这一项）"; else
  [ "$rc" = 1 ] && printf '%s' "$out" | grep -q "找不到 docker 命令" && [ -f "$TMP/data/ch/data/part" ] && ok "服务器上没有 docker：拒绝，数据不动" || bad "没有 docker 时的处理不对：$out"
fi

echo "== 单机集群：内部网络、每个节点自己的目录 =="
fresh; export QIMEN_LAYOUT=local LOCAL_SUBNET=172.30.71 QIMEN_INSTANCE=1 FAKE_NET_BUSY=1; : >"$FAKE/net-qimen-172-30-71"
mkdir -p "$TMP/opt/ch/n1" "$TMP/opt/ch/n2" "$TMP/data/ch/n1" "$TMP/data/ch/n2"; echo "services: {}" >"$TMP/opt/ch/n1/docker-compose.yml"; echo "services: {}" >"$TMP/opt/ch/n2/docker-compose.yml"
export BASE_DIR="$TMP/opt/ch/n1" PURGE=true
expect "第一个节点：别的节点还连着网络，删不掉不算错" 0 "数据和配置都删掉了" run "$TMP/data/ch/n1"
[ -f "$FAKE/net-qimen-172-30-71" ] && [ ! -e "$TMP/opt/ch/n1" ] && [ -d "$TMP/opt/ch/n2" ] && ok "网络还在，只删了自己的目录，别的节点的没动" || bad "单机集群第一个节点卸得不对"
unset FAKE_NET_BUSY; export BASE_DIR="$TMP/opt/ch/n2" QIMEN_INSTANCE=2; echo c2 >"$FAKE/containers"
expect "最后一个节点：网络一起删" 0 "内部网络 qimen-172-30-71 已删除" run "$TMP/data/ch/n2"
[ ! -e "$FAKE/net-qimen-172-30-71" ] && ok "网络没了" || bad "网络没删"
[ ! -e "$TMP/data/ch/n2" ] && ok "这个节点的数据目录删了" || bad "数据目录还在"
fresh; export LOCAL_SUBNET=172.30.71; : >"$FAKE/net-qimen-172-30-71"
expect "不是单机集群：不碰任何网络（哪怕参数里有网段、服务器上有同名网络）" 0 "已卸载" run "$TMP/data/ch"
[ -f "$FAKE/net-qimen-172-30-71" ] && ok "别人的网络还在" || bad "多机集群把同名网络删了"
grep -q "network" "$FAKE/calls" && bad "多机集群去动了 Docker 网络" || ok "没有动 Docker 网络"

echo "== 清单：每个服务包都有停止和卸载 =="
cmds() { awk '/^\[\[command\]\]/{c=1; next} c && /^id = /{id=$3; gsub(/"/, "", id)} c && /^label = /{sub(/^label = /, ""); gsub(/"/, ""); print id "=" $0; c=0}' "$1"; }
for p in clickhouse emqx kafka minio mysql rabbitmq redis rocketmq; do
  list=$(cmds "$PACKS/$p/pack.toml")
  printf '%s\n' "$list" | grep -q '=停止' && ok "$p 有「停止」" || bad "$p 没有停止"
  printf '%s\n' "$list" | grep -qx '[a-z-]*=卸载' && ok "$p 有「卸载」" || bad "$p 没有卸载"
done
for p in clickhouse emqx kafka minio rabbitmq rocketmq; do
  t="$PACKS/$p/pack.toml"
  awk '/^\[\[command\]\]/{c=0} /^id = "uninstall"$/{c=1} c && /^danger = true/{d=1} c && /^key = "PURGE"/{k=1} c && /^default = "false"/{f=1} END{exit !(d && k && f)}' "$t" && ok "$p 的卸载是危险命令，「同时删除数据」默认不勾" || bad "$p 的卸载命令写得不对"
  awk '/^\[\[step\]\]/{s=0} /^id = "uninstall"$/{s=1} s && /^mode = "serial"/{m=1} s && /^args = /{a=$0} END{exit !(m && a ~ /DATA_DIR/)}' "$t" && ok "$p 的卸载逐台做，数据目录交给了脚本" || bad "$p 的卸载步骤写得不对"
done
awk '/^\[\[step\]\]/{s=0} /^id = "uninstall"$/{s=1} s && /^args = /{print; exit}' "$PACKS/clickhouse/pack.toml" | grep -q 'KEEPER_DIR' && ok "ClickHouse 的 Keeper 数据目录也在卸载范围里" || bad "ClickHouse 卸载漏了 Keeper 的数据目录"
for p in clickhouse emqx rabbitmq; do
  awk '/^\[\[command\]\]/{c=0} /^id = "uninstall"$/{c=1} c && /^steps = /{print; exit}' "$PACKS/$p/pack.toml" | grep -q '^steps = \["vip-drop", "uninstall"\]' && ok "$p 卸载前先让出 VIP" || bad "$p 卸载没有先让出 VIP"
  awk '/^\[\[step\]\]/{s=0} /^id = "vip-drop"$/{s=1} s && /^when = |^unless = /{w=1} s && /^args = \["release", "--owner"/{a=1} END{exit !(a && !w)}' "$PACKS/$p/pack.toml" && ok "$p 让出 VIP 不看参数里还填没填 VIP（只动挂在本集群名下的 keepalived）" || bad "$p 的 vip-drop 步骤写得不对"
done

echo
if [ "$fail" = 0 ]; then echo "全部通过：${pass} 项"; else echo "失败 ${fail} 项"; exit 1; fi
