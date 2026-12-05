#!/bin/bash
# 同一台机器上的多套工具共用一份 /etc/docker/daemon.json：只能有一个工具负责它，其余的不改、也不重启 Docker。
# 做法：从 ClickHouse / EMQX / MQ 三个包的 remote/node-prepare.sh 里取出 configure_docker 这一个函数，
#       把 /etc/docker 换成临时目录后直接执行；systemctl 和 docker 用函数顶替（只记日志）。
#       不连接任何真实主机，也不碰本机的 Docker。
# 用法：test-docker-marker.sh <cluster 目录> [原件 clickhouse 包目录] [原件 mq 包目录]。原件只用于对照，不给就跳过对照。
set -u
R=${QIMEN_BENCH:?请通过 cluster/tests/run-all.sh 运行}
C=$1; O_CH=${2:-}; O_MQ=${3:-}
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
T=$R/docker-marker; D=$T/etc/docker; LOG=$T/calls.log; OUT=$T/out.txt
case $D in *[\ \#]*) echo "临时目录路径里有空格或 #，这组测试跑不了：$D"; exit 1 ;; esac
CH=$C/clickhouse-cluster; EMQX=$C/emqx-cluster; MQ=$C/mq-cluster

# 取出一个函数的完整定义。函数体里有 here-doc（daemon.json 的内容），里面顶格的 "}" 不算函数结尾
extract_fn() { # $1=脚本 $2=函数名
  awk -v fn="$2" '
    !p && index($0, fn "() {") == 1 { p = 1 }
    !p { next }
    { print }
    !h && /<<EOF/ { h = 1; next }
    h && /^EOF$/ { h = 0; next }
    !h && /^}$/ { exit }
  ' "$1"
}

# prep <包目录>：执行这个包的 configure_docker。MIRROR 相当于配置里的 REGISTRY_MIRROR
prep() {
  local src
  src=$(extract_fn "$1/remote/node-prepare.sh" configure_docker | sed "s#/etc/docker#$D#g")
  case $src in *"$D/daemon.json"*) ;; *) echo "从 $1 取不到 configure_docker"; return 99 ;; esac
  (
    set -euo pipefail
    systemctl() { echo "systemctl $*" >> "$LOG"; return 0; }
    docker() { echo "Docker Compose version v2.29.7"; }
    log() { echo "$*" >> "$OUT"; }
    warn() { echo "WARN $*" >> "$OUT"; }
    REGISTRY_MIRROR=${MIRROR:-}
    eval "$src"
    configure_docker
  )
}
reset() { rm -rf "$T"; mkdir -p "$D"; : > "$LOG"; : > "$OUT"; }
clear_log() { : > "$LOG"; : > "$OUT"; }
restarts() { grep -c '^systemctl restart docker$' "$LOG" 2>/dev/null || true; }
markers() { (cd "$D" && ls -a | grep -- '-managed$' | tr '\n' ' '); }

echo "== A. 全新机器：先来的工具负责这份文件 =="
for t in "ClickHouse:$CH:.chcluster-managed" "EMQX:$EMQX:.emqxcluster-managed" "MQ:$MQ:.mq-managed"; do
  name=${t%%:*}; rest=${t#*:}; pkg=${rest%%:*}; mk=${rest#*:}
  reset; prep "$pkg"; rc=$?
  check "${name}：写入 daemon.json、留下自己的标记、重启一次 Docker" "[ $rc -eq 0 ] && [ -s $D/daemon.json ] && [ \"\$(markers)\" = '$mk ' ] && [ \"\$(restarts)\" = 1 ]"
  clear_log; prep "$pkg"; rc=$?
  check "${name}：再执行一次，内容没变就不重启 Docker" "[ $rc -eq 0 ] && [ \"\$(restarts)\" = 0 ]"
done

echo "== B. 已经有别的工具负责：不改、不重启，也不留自己的标记 =="
reset; prep "$MQ"; cp "$D/daemon.json" "$T/before.json"; clear_log
prep "$CH"; rc=$?
check "MQ 先来、ClickHouse 后来：文件原样，没有重启 Docker" "[ $rc -eq 0 ] && cmp -s $D/daemon.json $T/before.json && [ \"\$(restarts)\" = 0 ]"
check "只有 MQ 的标记，并说明了这份文件归谁管" "[ \"\$(markers)\" = '.mq-managed ' ] && grep -q '由本机的其他集群工具负责（.*/\.mq-managed）' $OUT"
clear_log; prep "$EMQX"; prep "$MQ"; prep "$CH"; prep "$EMQX"
check "三套工具再各执行一遍：文件仍然原样，一次都没有重启 Docker" "cmp -s $D/daemon.json $T/before.json && [ \"\$(restarts)\" = 0 ] && [ \"\$(markers)\" = '.mq-managed ' ]"
clear_log; MIRROR="https://mirror.example.com" prep "$CH"
check "不负责的工具改了镜像加速：不生效（文件不变、不重启）" "cmp -s $D/daemon.json $T/before.json && [ \"\$(restarts)\" = 0 ]"
clear_log; MIRROR="https://mirror.example.com" prep "$MQ"
check "负责的工具改了镜像加速：写入并重启一次" "grep -q '\"https://mirror.example.com\"' $D/daemon.json && [ \"\$(restarts)\" = 1 ]"

echo "== C. 旧版本互相改写后留下好几个标记：按名字排在最前的那个负责，之后稳定下来 =="
reset; prep "$MQ"; touch "$D/.chcluster-managed" "$D/.emqxcluster-managed"; clear_log
prep "$MQ"; prep "$EMQX"; prep "$CH"
check "各执行一遍之后只剩一个标记（ClickHouse 的），Docker 最多再重启一次" "[ \"\$(markers)\" = '.chcluster-managed ' ] && [ \"\$(restarts)\" -le 1 ]"
cp "$D/daemon.json" "$T/before.json"; clear_log
prep "$MQ"; prep "$EMQX"; prep "$CH"; prep "$MQ"; prep "$CH"
check "之后无论谁再执行：内容不变，Docker 不再被重启" "cmp -s $D/daemon.json $T/before.json && [ \"\$(restarts)\" = 0 ] && [ \"\$(markers)\" = '.chcluster-managed ' ]"

echo "== D. 手工写的 daemon.json（没有任何标记）：三套工具都不动它 =="
reset; printf '{ "data-root": "/data/docker" }\n' > "$D/daemon.json"; cp "$D/daemon.json" "$T/before.json"
prep "$CH"; prep "$EMQX"; prep "$MQ"
check "文件原样、没有重启 Docker、没有留下标记" "cmp -s $D/daemon.json $T/before.json && [ \"\$(restarts)\" = 0 ] && [ -z \"\$(markers)\" ]"
check "三套工具都提示了「已存在且非本工具生成」" "[ \"\$(grep -c '已存在且非本' $OUT)\" = 3 ]"

if [ -n "$O_CH" ] && [ -n "$O_MQ" ]; then
  echo "== 对照：原件的 ClickHouse 与 MQ 装在同一台机器上 =="
  reset; prep "$O_CH"; prep "$O_MQ"; prep "$O_CH"; prep "$O_MQ"
  check "原件：两套工具每次 prepare 都改写对方写的内容并重启 Docker（执行 4 次重启 4 次，缺陷存在）" "[ \"\$(restarts)\" = 4 ]"
else
  echo "== （没有原件压缩包，跳过对照） =="
fi

echo "结果：$pass 通过，$fail 失败"
[ $fail -eq 0 ]
