#!/usr/bin/env bash
# 从本机看，集群里的 EMQX 节点是不是都在运行（滚动重启每台之后要过这一关）。
# 0 = 都在；1 = 不齐（标准输出原因）；2 = 查不出来（容器没了 / 接口调不通）——查不出来不会被当成「都在」。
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
h=${QIMEN_NODE_HOST:?}
docker inspect "emqx${QIMEN_SUFFIX:-}" >/dev/null 2>&1 || { echo "容器 emqx${QIMEN_SUFFIX:-} 不存在"; exit 2; }
docker exec "emqx${QIMEN_SUFFIX:-}" curl -sf -m 3 "http://$h:${DASHBOARD_PORT:-18083}/status" >/dev/null 2>&1 || { echo "EMQX 还没有就绪"; exit 1; }
expect=$(emqx_ips | wc -l | tr -d ' ')
r=$(emqx_api "$h" GET /nodes 2>/dev/null) || { echo "管理接口调不通"; exit 2; }
[ "$(api_code "$r")" = 200 ] || { echo "管理接口返回 HTTP $(api_code "$r")（API key 还没生效，或节点刚启动）"; exit 2; }
n=$(api_body "$r" | grep -o '"node_status" *: *"running"' | wc -l | tr -d ' ')
[ "$n" = "$expect" ] && exit 0
echo "只看到 ${n}/${expect} 个节点在运行（检查节点间 ${DIST_PORT:-4370} / ${RPC_PORT:-5369} 端口和节点间认证 Cookie）"
exit 1
