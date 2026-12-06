#!/usr/bin/env bash
# 在目标节点上以 root 执行：把 push 传来的暂存目录（<BASE_DIR>/.incoming）原地同步进部署目录。
# 由 deploy.sh push 通过 ssh stdin 调用，可重复执行。
#
# 为什么不能“先删目录再解包”：clickhouse/config.d 和 clickhouse/users.d 是按目录挂进容器的。
# 目录被删除重建后，运行中的容器仍然指向旧目录（已被清空），ClickHouse 几秒后热加载到“空配置”：
# 业务账号消失、集群定义消失，直到容器重建才恢复。所以这里保证三件事：
#   1. 已有目录不删除、不重建（容器看到的始终是同一个目录）；
#   2. 每个文件先在暂存区设好属主和权限，再用 rename 原子替换（读不到半个文件，也不会短暂消失）；
#      只有容器内客户端用的 clickhouse/client.xml 是原地改写内容，好让它和服务端热加载的密码保持一致；
#   3. 新文件全部就位之后，才删除这次不再生成的旧文件。
# 最终结果与“清空后重新解包”相同：受管目录里只剩这次渲染出的文件。
#
# 参数：
#   --base-dir DIR      部署目录（绝对路径）
#   --owner UID:GID     clickhouse / keeper 配置的属主，默认 101:101（官方镜像内的 clickhouse 用户）
set -euo pipefail

BASE_DIR="" OWNER="101:101"
MANAGED_DIRS="clickhouse keeper haproxy keepalived"   # 本工具独占的子目录
INPLACE_FILES="./clickhouse/client.xml"               # 原地改写内容的文件（原因见下面第 3 步）
while [ $# -gt 0 ]; do
  case $1 in
    --base-dir) BASE_DIR=$2 ;;
    --owner) OWNER=$2 ;;
    *) echo "apply-config: 未知参数 $1" >&2; exit 2 ;;
  esac
  shift 2
done

die() { echo "apply-config: $*" >&2; exit 1; }

case $BASE_DIR in
  /) die "--base-dir 不能是 /" ;;
  /*) ;;
  *) die "--base-dir 必须是绝对路径" ;;
esac
BASE_DIR=${BASE_DIR%/}
STAGE="$BASE_DIR/.incoming"
[ -d "$STAGE" ] || die "找不到暂存目录 $STAGE"
# 传输中断时暂存目录不完整，此时什么都不动（尤其不能据此删除旧文件）
[ -f "$STAGE/docker-compose.yml" ] && [ -f "$STAGE/.env" ] \
  || die "暂存目录不完整（缺 docker-compose.yml 或 .env），部署目录未改动"

manifest=$(mktemp)
trap 'rm -f "$manifest"' EXIT
(cd "$STAGE" && find . ! -type d | LC_ALL=C sort) >"$manifest"

# 1) 属主与权限先在暂存区设好，文件一就位就是最终状态
chmod 700 "$BASE_DIR"
chmod 600 "$STAGE/.env"
for d in clickhouse keeper; do
  if [ -d "$STAGE/$d" ]; then
    chown -R "$OWNER" "$STAGE/$d"
    chmod -R u=rwX,go= "$STAGE/$d"
  fi
done

# 2) 目录：缺的补上（父目录先建），已有的保持原样
(cd "$STAGE" && find . -mindepth 1 -type d | LC_ALL=C sort) | while IFS= read -r d; do
  [ -d "$BASE_DIR/$d" ] || mkdir -m 700 "$BASE_DIR/$d"
done

# 3) 文件：逐个 rename 进位（暂存目录与部署目录在同一文件系统，rename 是原子的）。
#    例外是 INPLACE_FILES：它们是按“单个文件”挂进容器的，rename 之后运行中的容器看到的仍是旧文件，
#    而服务端那一半（users.d，按目录挂载）已经热加载成新的了。clickhouse/client.xml 里是容器内
#    clickhouse-client 用的账号密码和端口：密码一改，status / smoke / 滚动重启前的检查就全都认证失败。
#    所以这类文件已存在时原地改写内容（inode 不变，容器里立刻可见）。
while IFS= read -r f; do
  [ ! -d "$BASE_DIR/$f" ] || die "$BASE_DIR/${f#./} 是目录，与本次渲染结果冲突，请手工处理后重试"
  if [ -f "$BASE_DIR/$f" ] && case " $INPLACE_FILES " in *" $f "*) true ;; *) false ;; esac; then
    cat "$STAGE/$f" >"$BASE_DIR/$f"
    rm -f "$STAGE/$f"
  else
    mv -f "$STAGE/$f" "$BASE_DIR/$f"
  fi
done <"$manifest"

# 4) 新文件全部就位后，清理不再生成的旧文件
for d in $MANAGED_DIRS; do
  [ -d "$BASE_DIR/$d" ] || continue
  if grep -q "^\./$d/" "$manifest"; then
    (cd "$BASE_DIR" && find "./$d" ! -type d) | while IFS= read -r f; do
      if ! grep -qxF -- "$f" "$manifest"; then
        rm -f "$BASE_DIR/$f"
        echo "已删除不再生成的旧文件 ${f#./}"
      fi
    done
  elif [ "$d" = keepalived ]; then
    # 这次没有生成 keepalived 配置（VIP 已从配置中去掉）：目录不挂进任何容器，直接删除
    rm -rf "${BASE_DIR:?}/$d"
  fi
  # 其余情况（该角色已从本节点移除）：保留原样，避免清空仍在运行的容器所挂载的目录
done

for d in clickhouse keeper; do
  if [ -d "$BASE_DIR/$d" ]; then
    chown -R "$OWNER" "$BASE_DIR/$d"
    chmod -R u=rwX,go= "$BASE_DIR/$d"
  fi
done

rm -rf "$STAGE"
