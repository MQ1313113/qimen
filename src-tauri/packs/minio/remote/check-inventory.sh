#!/usr/bin/env bash
# 在第一台节点上执行（只读）：校验服务器清单和参数。有问题一次列全，一台都不会动。
set -uo pipefail
N_HOST=(); N_ROLES=(); NODE_COUNT=0
while read -r host _ roles _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
is_uint() { case "$1" in '' | *[!0-9]*) return 1 ;; esac; return 0; }
is_ipv4() { echo "$1" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; }

errs=0
bad() { echo "$*" >&2; errs=$((errs + 1)); }
warn() { echo "[提醒] $*"; }

m=$(count_role minio); p=$(count_role proxy)
drives=${DRIVES_PER_NODE:-1}
[ "$m" -ge 1 ] || bad "至少要有一台担任「MinIO 节点」的服务器"
if ! is_uint "$drives" || [ "$drives" -lt 1 ] || [ "$drives" -gt 16 ]; then bad "「每台的硬盘数」要在 1～16 之间"; drives=1; fi
total=$((m * drives))

# 硬盘总数：MinIO 把硬盘分成每组 2～16 块的纠删组，总数要能被其中一个数整除
if [ "$m" -gt 1 ]; then
  [ "$total" -ge 4 ] || bad "多台服务器组集群时硬盘总数至少要 4 块（现在 ${m} 台 × ${drives} 块 = ${total} 块）。可以加服务器，或者调大「每台的硬盘数」"
  for ((i = 0; i < NODE_COUNT; i++)); do
    if has_role "$i" minio && ! is_ipv4 "${N_HOST[$i]}"; then bad "MinIO 节点的地址要写 IP（${N_HOST[$i]} 不是）：各节点靠这个地址认出哪块盘是自己的"; fi
  done
  if [ "$m" -lt 4 ]; then warn "MinIO 节点只有 ${m} 台：坏一台就可能写不了。要「坏一台照常用」至少 4 台"; fi
fi
if [ "$total" -gt 1 ]; then
  ok=0
  for ((d = 16; d >= 2; d--)); do if [ $((total % d)) -eq 0 ]; then ok=$d; break; fi; done
  if [ "$ok" = 0 ]; then
    bad "硬盘总数 ${total} 块分不成组（要能被 2～16 中的某个数整除）。请调整服务器台数或「每台的硬盘数」"
  elif [ "$ok" -lt 4 ] && [ "$m" -gt 1 ]; then
    warn "硬盘总数 ${total} 块只能分成每组 ${ok} 块，容错很差。建议总数是 4 的倍数"
  fi
fi

# 入口和 MinIO 在同一台服务器上：两边默认用同样的端口，要错开（单机集群里各节点有各自的地址，不会撞）
if [ "${QIMEN_LAYOUT:-}" != local ]; then
  for ((i = 0; i < NODE_COUNT; i++)); do
    if has_role "$i" minio && has_role "$i" proxy; then
      if [ "${PROXY_API_PORT:-9002}" = "${API_PORT:-9002}" ] || [ "${PROXY_API_PORT:-9002}" = "${CONSOLE_PORT:-9001}" ] ||
        [ "${PROXY_CONSOLE_PORT:-9001}" = "${API_PORT:-9002}" ] || [ "${PROXY_CONSOLE_PORT:-9001}" = "${CONSOLE_PORT:-9001}" ]; then
        bad "${N_HOST[$i]} 既是 MinIO 节点又是入口：入口的端口（${PROXY_API_PORT:-9002} / ${PROXY_CONSOLE_PORT:-9001}）要和 MinIO 自己的端口（${API_PORT:-9002} / ${CONSOLE_PORT:-9001}）不一样"
      fi
    fi
  done
fi
[ "${API_PORT:-9002}" != "${CONSOLE_PORT:-9001}" ] || bad "S3 端口和管理界面端口不能相同"
[ "${PROXY_API_PORT:-9002}" != "${PROXY_CONSOLE_PORT:-9001}" ] || bad "入口的 S3 端口和管理界面端口不能相同"

# 账号：MinIO 自己的要求是用户名至少 3 位、密码至少 8 位。密码会放进连接地址里，所以只收字母、数字和 _ . ~ -
ok_user() { case "$1" in *[!A-Za-z0-9_.-]*) return 1 ;; esac; [ "${#1}" -ge 3 ] && [ "${#1}" -le 64 ]; }
ok_pass() { case "$1" in *[!A-Za-z0-9_.~-]*) return 1 ;; esac; [ "${#1}" -ge 8 ] && [ "${#1}" -le 64 ]; }
ok_user "${ROOT_USER:-}" || bad "管理员账号要 3～64 位，只能含字母、数字和 _ . -"
ok_pass "${ROOT_PASSWORD:-}" || bad "管理员密码要 8～64 位（MinIO 自己的要求），只能含字母、数字和 _ . ~ -"
if [ -n "${APP_USER:-}" ]; then
  ok_user "$APP_USER" || bad "业务账号要 3～64 位，只能含字母、数字和 _ . -"
  [ "$APP_USER" != "${ROOT_USER:-}" ] || bad "业务账号不能和管理员账号同名"
  ok_pass "${APP_PASSWORD:-}" || bad "业务账号密码要 8～64 位（MinIO 自己的要求），只能含字母、数字和 _ . ~ -"
fi
if [ -n "${BUCKET:-}" ]; then
  if ! echo "$BUCKET" | grep -Eq '^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$' || echo "$BUCKET" | grep -q '\.\.'; then
    bad "存储桶的名字要 3～63 位，只能含小写字母、数字、- 和 .，开头结尾是字母或数字（现在是「${BUCKET}」）"
  fi
fi

if [ "$errs" -gt 0 ]; then echo "服务器清单或参数有 ${errs} 处问题，没有执行任何操作" >&2; exit 1; fi
if [ "$m" -eq 1 ]; then
  echo "校验通过：MinIO 单机（1 台，${drives} 块盘），入口 ${p} 台"
else
  echo "校验通过：MinIO ${m} 台 × 每台 ${drives} 块盘 = ${total} 块，入口 ${p} 台"
fi
