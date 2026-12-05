#!/bin/bash
# 五个部署包的离线回归。不连接任何真实主机：全部在临时目录里跑，ssh / docker / systemctl 等都换成了 bench/ 下的假命令，
# 没有被接管、又可能连到外部的命令（curl、scp、rsync…）一律拦截。
#
# 用法：cluster/tests/run-all.sh [套件...]        不带参数 = 全部
#       套件：syntax apply ch-flow ch-vip emqx mq mysql redis docker
#       KEEP=1 cluster/tests/run-all.sh ...       跑完保留临时目录（默认只在有失败时保留，便于查看输出）
#
# 能测到的：控制机侧的流程和判断、节点侧脚本的分支逻辑、退出码、报错文案。
# 测不到的：真实的 Docker / systemd / keepalived / 各产品本身的行为——那些要在真实 Linux 节点上验证。
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
CLUSTER=$(cd "$HERE/.." && pwd)
TMP=${TMPDIR:-/tmp}
W=$(mktemp -d "${TMP%/}/qimen-cluster-test.XXXXXX") || exit 1
cp -R "$HERE/bench/." "$W/"
chmod +x "$W"/fake/* "$W"/fake-remote*/* "$W"/fake-kafka-bin/* "$W"/stubs/*
export QIMEN_BENCH=$W NO_COLOR=1

# 原件（改动前的脚本，cluster/ 下的五个压缩包）只用来做“对照”：证明每个缺陷在原件里确实存在。
# 压缩包不在时，各套件自动跳过对照部分。
orig() { # orig <压缩包名前缀> <包目录名>：解包到临时目录并输出路径；没有压缩包时输出空
  local tgz
  tgz=$(ls "$CLUSTER"/"$1"*.tar.gz 2>/dev/null | head -n 1)
  [ -n "$tgz" ] || return 0
  mkdir -p "$W/orig/$1" && tar -xzf "$tgz" -C "$W/orig/$1" 2>/dev/null || return 0
  [ -d "$W/orig/$1/$2" ] && echo "$W/orig/$1/$2"
  return 0
}

syntax() {
  local f n=0 bad=0
  echo "== 语法检查（/bin/bash -n，$(/bin/bash -c 'echo $BASH_VERSION')） =="
  while IFS= read -r f; do
    n=$((n + 1))
    /bin/bash -n "$f" 2>"$W/syntax.err" || { bad=$((bad + 1)); echo "  FAIL ${f#$CLUSTER/}"; sed 's/^/    /' "$W/syntax.err"; }
  done < <(find "$CLUSTER" -type f -name '*.sh' ! -path "$CLUSTER/tests/*" | LC_ALL=C sort)
  echo "结果：$((n - bad)) 通过，$bad 失败"
  [ "$bad" -eq 0 ]
}

suite() { # suite <名字>
  case $1 in
    syntax) syntax ;;
    apply) /bin/bash "$W/test-apply.sh" "$CLUSTER/clickhouse-cluster/remote/apply-config.sh" ;;
    ch-flow) /bin/bash "$W/test-ch-flow.sh" "$CLUSTER/clickhouse-cluster" ;;
    ch-vip) /bin/bash "$W/test-ch-vip.sh" "$CLUSTER/clickhouse-cluster" ;;
    emqx) /bin/bash "$W/test-emqx-flow.sh" "$CLUSTER/emqx-cluster" "$(orig emqx-cluster emqx-cluster)" ;;
    mq) /bin/bash "$W/test-mq.sh" "$CLUSTER/mq-cluster" "$(orig mq-cluster mq-cluster)" ;;
    mysql) /bin/bash "$W/test-mysql.sh" "$CLUSTER/mysql-cluster" "$(orig mysql-cluster mysql-cluster)" ;;
    redis) /bin/bash "$W/test-redis.sh" "$CLUSTER/redis-cluster" "$(orig redis-cluster redis-cluster)" ;;
    docker) /bin/bash "$W/test-docker-marker.sh" "$CLUSTER" "$(orig clickhouse-cluster clickhouse-cluster)" "$(orig mq-cluster mq-cluster)" ;;
    *) echo "未知套件 $1（可选：syntax apply ch-flow ch-vip emqx mq mysql redis docker）"; return 2 ;;
  esac
}

[ $# -gt 0 ] || set -- syntax apply ch-flow ch-vip emqx mq mysql redis docker
summary="" failed=0
for s in "$@"; do
  echo
  echo "################ $s ################"
  suite "$s" > "$W/suite-$s.out" 2>&1; rc=$?
  cat "$W/suite-$s.out"
  line=$(grep '^结果：' "$W/suite-$s.out" | tail -n 1)
  if [ $rc -eq 0 ]; then summary="$summary
  通过  $s  ${line#结果：}"
  else failed=$((failed + 1)); summary="$summary
  失败  $s  ${line:-结果：没有跑完，退出码 ${rc}}"
    summary=${summary/结果：/}
  fi
done
echo
echo "################ 汇总 ################$summary"
if [ "$failed" -eq 0 ] && [ "${KEEP:-0}" != 1 ]; then
  rm -rf "$W"
else
  echo "临时目录保留在 $W"
fi
[ "$failed" -eq 0 ]
