#!/usr/bin/env bash
# 离线测试五个 Compose 部署的包（ClickHouse / EMQX / Kafka / RocketMQ / RabbitMQ）共用的 remote/pull.sh：
# 在线时照旧拉取；选了离线镜像包时绝不联网，缺镜像从包里导入，导入后还缺就报出来。docker 是假的。
# 不连任何主机。证明不了真实 Docker 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-images.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的包副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACKS="$ROOT/src-tauri/packs"
PACK=${QIMEN_TEST_PACK:-"$PACKS/clickhouse"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-images.XXXXXX")
TMP=$(cd "$TMP" && pwd -P)
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  ok "$what"
}

echo "== 五个包里的 pull.sh 内容相同 =="
for p in emqx kafka rocketmq rabbitmq minio; do
  cmp -s "$PACKS/clickhouse/remote/pull.sh" "$PACKS/$p/remote/pull.sh" && ok "$p 和 clickhouse 的一字不差" || bad "$p 的 pull.sh 和 clickhouse 的不一样"
done
for p in clickhouse emqx kafka rocketmq rabbitmq minio; do
  f="$PACKS/$p/pack.toml"
  grep -q '^key = "IMAGE_TAR"$' "$f" && grep -q '^dest = "${BASE_DIR}/.images"$' "$f" && awk '/^id = "install"$/{f=1} f && /^steps = /{print; exit}' "$f" | grep -q '"image-upload", "pull"' \
    && ok "$p 的安装：先上传离线镜像包，再准备镜像" || bad "$p 的清单没有接好离线镜像包"
  n=$(grep -c '^steps = \["image-upload", "image-load", ' "$f"); want=1; [ "$p" = clickhouse ] && want=2
  [ "$n" = "$want" ] && ok "$p 的升级：先上传并导入新镜像（${n} 条升级命令）" || bad "$p 的升级命令没有接好（${n} 条）"
done

# ---------------- 假 docker ----------------
BIN="$TMP/bin"; mkdir -p "$BIN"
export STATE="$TMP/state" CALLS="$TMP/calls.log"
cat >"$BIN/docker" <<'EOF'
#!/bin/bash
# 本机有哪些镜像：$STATE/have（每行一个）；离线包里有哪些：包文件的内容（每行一个）
echo "docker $*" >>"$CALLS"
case "$1 ${2:-}" in
  "compose pull") exit "${FAKE_PULL_RC:-0}" ;;
  "compose config") [ -z "${FAKE_CONFIG_FAIL:-}" ] || exit 1; printf '%s\n' ${FAKE_IMAGES-clickhouse/clickhouse-server:25.3 haproxy:2.8-alpine}; exit 0 ;;
  "image inspect") grep -qxF -- "$3" "$STATE/have" 2>/dev/null; exit $? ;;
  "load -i") [ -z "${FAKE_LOAD_FAIL:-}" ] || exit 1; cat "$3" >>"$STATE/have"; echo "Loaded image: x"; exit 0 ;;
esac
exit 0
EOF
chmod +x "$BIN/docker"
export PATH="$BIN:$PATH"

base_env() {
  export BASE_DIR="$TMP/base"
  unset IMAGE_TAR FAKE_PULL_RC FAKE_CONFIG_FAIL FAKE_IMAGES FAKE_LOAD_FAIL
  rm -rf "$TMP/base" "$STATE"; mkdir -p "$TMP/base/.images" "$STATE"; : >"$CALLS"; : >"$STATE/have"
}
run() { bash "$PACK/remote/pull.sh" "$@" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
CH=clickhouse/clickhouse-server:25.3 HA=haproxy:2.8-alpine

echo "== 没选离线镜像包（在线） =="
base_env
expect "安装：照旧 docker compose pull" 0 "" run
[ "$(cat "$CALLS")" = "docker compose pull -q" ] && ok "只执行了 compose pull" || bad "在线安装的行为变了：$(tr '\n' ';' <"$CALLS")"
expect "拉取失败：如实失败" 1 "" with FAKE_PULL_RC=1 'run'
: >"$CALLS"
expect "升级（带镜像名）：什么都不做，留给重建容器的脚本去拉" 0 "" run "$CH"
[ ! -s "$CALLS" ] && ok "没有调用 docker" || bad "在线升级时不该在这里动 docker"
expect "没有部署目录参数" 1 "缺少 BASE_DIR" bash -c 'unset BASE_DIR; bash "$0/remote/pull.sh" </dev/null' "$PACK"

echo "== 选了离线镜像包 =="
base_env; export IMAGE_TAR=images.tar
expect "包没传到节点：说明缺哪个文件" 1 "离线镜像包没有传到这台节点：$TMP/base/.images/images.tar" run
printf '%s\n%s\n' "$CH" "$HA" >"$TMP/base/.images/images.tar"
: >"$CALLS"
expect "安装：从包里导入" 0 "镜像已从离线镜像包导入" run
grep -q "^docker load -i $TMP/base/.images/images.tar$" "$CALLS" && ok "用 docker load 导入" || bad "没有 docker load"
grep -q 'pull' "$CALLS" && bad "选了离线镜像包还去联网拉取了" || ok "没有联网拉取"
: >"$CALLS"
expect "再执行一次：镜像都在，不重复导入" 0 "不用导入" run
grep -q '^docker load' "$CALLS" && bad "镜像都在时不该再导入" || ok "没有再 docker load"
base_env; export IMAGE_TAR=images.tar; echo "$CH" >"$TMP/base/.images/images.tar"
expect "包里少一个镜像：报出缺的那个" 1 "离线镜像包里没有这些镜像：${HA}。" run
base_env; export IMAGE_TAR=images.tar; echo "$CH" >"$STATE/have"; echo "$HA" >"$TMP/base/.images/images.tar"
expect "本机已有一部分：只说缺的那个，导入后齐了" 0 "本机缺：${HA}）" run
base_env; export IMAGE_TAR=images.tar; printf '%s\n' "$CH" >"$TMP/base/.images/images.tar"
expect "导入失败：如实失败" 1 "导入离线镜像包失败" with FAKE_LOAD_FAIL=1 'run'
expect "读不出 compose 用了哪些镜像：失败，不当成「都有了」" 1 "读不出本节点要用哪些镜像" with FAKE_CONFIG_FAIL=1 'run'
expect "compose 里一个镜像都没有：失败" 1 "没有任何镜像" with FAKE_IMAGES= 'run'
expect "文件名带目录：拒绝" 1 "文件名不对" with IMAGE_TAR=../x.tar 'run'

echo "== 离线升级（指定新镜像） =="
NEW=clickhouse/clickhouse-server:25.8
base_env; export IMAGE_TAR=new.tar; printf '%s\n%s\n' "$CH" "$HA" >"$STATE/have"; echo "$NEW" >"$TMP/base/.images/new.tar"
: >"$CALLS"
expect "新镜像不在本机：从包里导入" 0 "镜像已从离线镜像包导入" run "$NEW"
grep -q 'compose config' "$CALLS" && bad "指定了镜像就不该再去读 compose 文件" || ok "只看指定的那个镜像"
: >"$CALLS"
expect "新镜像已经在了：不导入" 0 "不用导入" run "$NEW"
base_env; export IMAGE_TAR=old.tar; echo "$CH" >"$TMP/base/.images/old.tar"
expect "参数里的包还是旧版本的：报出缺新镜像，不会去联网" 1 "离线镜像包里没有这些镜像：${NEW}。" run "$NEW"
grep -q 'pull' "$CALLS" && bad "离线升级不该联网" || ok "没有联网拉取"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
