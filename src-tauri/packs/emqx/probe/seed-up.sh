#!/usr/bin/env bash
# 种子节点起来了吗？只有种子节点（清单里第一个 core）真的检查，别的节点直接算通过。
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
[ "$(seed_ip)" = "${QIMEN_NODE_HOST:?}" ] || exit 0
docker inspect "emqx${QIMEN_SUFFIX:-}" >/dev/null 2>&1 || { echo "容器 emqx${QIMEN_SUFFIX:-} 不存在"; exit 2; }
docker exec "emqx${QIMEN_SUFFIX:-}" curl -sf -m 3 "http://$QIMEN_NODE_HOST:${DASHBOARD_PORT:-18083}/status" >/dev/null 2>&1 && exit 0
echo "种子节点的 EMQX 还没有就绪；日志：docker logs emqx${QIMEN_SUFFIX:-} 或 ${DATA_DIR:-/data/emqx}/log/"
exit 1
