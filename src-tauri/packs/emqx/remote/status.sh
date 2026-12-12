#!/usr/bin/env bash
# 在每台节点上执行（只读）：容器状态；EMQX 节点再看自己的连接数和版本，种子节点打印集群成员；入口节点看 VIP 和后端。
set -uo pipefail
# ---- 节点清单（每行「内网IP SSH端口 角色 类型」；类型没填按 core）----
N_IP=(); N_ROLES=(); N_TYPE=(); NODE_COUNT=0
while read -r ip _ roles type _; do
  [ -n "${ip:-}" ] || continue
  N_IP[NODE_COUNT]=$ip; N_ROLES[NODE_COUNT]=$roles
  if [ "${type:--}" = - ]; then N_TYPE[NODE_COUNT]=core; else N_TYPE[NODE_COUNT]=$type; fi
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
# 种子节点：清单里第一个 core。集群从它开始组建，初始化账号、冒烟测试也只在它上面做
seed_ip() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" emqx && [ "${N_TYPE[$i]}" = core ]; then echo "${N_IP[$i]}"; return 0; fi; done; }
emqx_ips() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" emqx; then echo "${N_IP[$i]}"; fi; done; }
lb_ips() { local i; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" lb; then echo "${N_IP[$i]}"; fi; done; }
# ---- EMQX 管理接口：在本机的 emqx 容器里调 REST API；凭据和请求体走标准输入，不进命令行 ----
# emqx_api <节点IP> <METHOD> <路径> [JSON]  输出：响应体，最后一行是 HTTP 状态码
emqx_api() {
  local ip=$1 m=$2 p=$3 body=${4:-} cfg
  cfg="user = \"$API_KEY:$API_SECRET\""
  if [ -n "$body" ]; then
    cfg="$cfg
header = \"Content-Type: application/json\"
data-binary = \"$(printf '%s' "$body" | sed 's/\\/\\\\/g; s/"/\\"/g')\""
  fi
  docker exec -i "emqx${QIMEN_SUFFIX:-}" curl -sS -m 15 -K - -X "$m" -w '\n%{http_code}' "http://$ip:${DASHBOARD_PORT:-18083}/api/v5$p" <<<"$cfg"
}
api_code() { printf '%s\n' "$1" | tail -n 1; }
api_body() { printf '%s\n' "$1" | sed '$d'; }
# 从服务器上连本节点的端口：平时节点就是这台服务器（127.0.0.1）；单机集群时每个节点有自己的内部地址
PH=127.0.0.1
if [ "${QIMEN_LAYOUT:-}" = local ]; then PH=${QIMEN_NODE_HOST:-127.0.0.1}; fi
h=${QIMEN_NODE_HOST:?}
echo "== ${h}（${QIMEN_NODE_ROLES:-}）=="
docker ps -a --filter name="^emqx.*${QIMEN_SUFFIX:-}\$" --format '  {{.Names}}：{{.Status}}' 2>/dev/null || echo "  Docker 不可用"
# 每个容器现在用了多少内存 / 上限多少（没设上限时上限是整台机器的内存）。查不出来不影响别的
if mem_out=$(docker stats --no-stream --format '{{.Name}}\t{{.MemUsage}}\t{{.MemPerc}}' 2>/dev/null); then
  printf '%s\n' "$mem_out" | awk -F'\t' -v suf="${QIMEN_SUFFIX:-}" '
    { n = $1; if (suf != "") { if (substr(n, length(n) - length(suf) + 1) != suf) next; n = substr(n, 1, length(n) - length(suf)) }
      if (n == "emqx" || n == "emqx-haproxy") printf "  内存 %s：%s（%s）\n", $1, $2, $3 }'
fi
field() { printf '%s' "$1" | sed -n "s/.*\"$2\" *: *\"\{0,1\}\([^,\"}]*\).*/\1/p" | head -n 1; }
if my_role emqx; then
  if r=$(emqx_api "$h" GET "/nodes/emqx@$h" 2>/dev/null) && [ "$(api_code "$r")" = 200 ]; then
    b=$(api_body "$r")
    echo "  EMQX：$(field "$b" node_status)，连接数 $(field "$b" connections)，在线 $(field "$b" live_connections)，版本 $(field "$b" version)"
  else
    echo "  EMQX：查询失败（节点没有运行，或管理接口不通）"
  fi
  if [ "$(seed_ip)" = "$h" ]; then
    echo "  集群成员（从种子节点看）："
    docker exec "emqx${QIMEN_SUFFIX:-}" emqx ctl cluster status 2>&1 | sed 's/^/    /' || true
  fi
fi
if my_role lb; then
  if [ -n "${VIP:-}" ]; then
    if ip -o -4 addr show | grep -q " $VIP/"; then echo "  VIP：${VIP} 现在在这台机器上"; else echo "  VIP：${VIP} 不在这台机器上（在另一台入口节点上，或还没有生效）"; fi
  fi
  csv=$(curl -s -m 5 -K - "http://$PH:${LB_STATS_PORT:-8405}/stats;csv" <<<"user = \"admin:${HAPROXY_STATS_PASSWORD:-}\"" 2>/dev/null)
  if printf '%s\n' "$csv" | grep -q '^# pxname'; then
    printf '%s\n' "$csv" | awk -F, '
      /^#/ { next }
      $2 == "BACKEND" { be[$1] = $5; next }
      $2 == "FRONTEND" { next }
      $1 != "" { total[$1]++; if ($18 ~ /^UP/) up[$1]++ }
      END { for (b in total) printf "  HAProxy %-14s 后端 UP %d/%d  当前连接 %s\n", b, up[b], total[b], be[b] }' | sort
  else
    echo "  HAProxy：读不到状态页"
  fi
fi
exit 0
