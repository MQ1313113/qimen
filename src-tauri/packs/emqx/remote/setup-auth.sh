#!/usr/bin/env bash
# 在每台 EMQX 节点上执行，但只有种子节点真的动手：启用内置数据库密码认证，并建好参数里填的 MQTT 账号。
# 可以重复执行：认证器已存在就不重建，账号已存在就更新密码。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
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
if [ "$(seed_ip)" != "$h" ]; then echo "不是种子节点，这一步跳过（账号在集群内自动同步）"; exit 0; fi

if is_yes "${ALLOW_ANONYMOUS:-false}"; then
  echo "[WARN] 已允许匿名接入：不启用认证，任何客户端都能连接（仅限测试环境）" >&2
  [ -z "${MQTT_USERS:-}" ] || echo "[WARN] 匿名模式下填写的 MQTT 账号不生效" >&2
  exit 0
fi

AUTHN_PATH=/authentication/password_based:built_in_database
r=$(emqx_api "$h" GET /authentication)
if api_body "$r" | grep -q '"password_based:built_in_database"'; then
  echo "内置数据库认证已存在"
else
  r=$(emqx_api "$h" POST /authentication \
    '{"mechanism":"password_based","backend":"built_in_database","user_id_type":"username","password_hash_algorithm":{"name":"sha256","salt_position":"suffix"}}')
  code=$(api_code "$r")
  { [ "$code" = 200 ] || [ "$code" = 201 ]; } || die "创建认证器失败（HTTP ${code}）：$(api_body "$r")"
  echo "已启用内置数据库密码认证（sha256 加盐），未知账号与匿名连接将被拒绝"
fi
# 连接账号（业务系统、设备用的那一个）。「更多 MQTT 账号」里也写了同名的：这次以那里的为准，不悄悄把它的密码换掉
# （升级前就在用的部署，业务系统里配的是那里的密码）
main=${MQTT_USER:-}
dup=0
for u in ${MQTT_USERS:-}; do if [ "${u%%:*}" = "$main" ]; then dup=1; fi; done
if [ -n "$main" ] && [ "$dup" = 1 ]; then
  echo "[WARN] 「更多 MQTT 账号」里也写了连接账号 ${main}：这次按那里的密码来。要让「MQTT 连接密码」生效，在「编辑部署」里把它从「更多 MQTT 账号」里去掉，再点「修改账号密码」" >&2
elif [ -n "$main" ]; then
  [ -n "${MQTT_PASSWORD:-}" ] || die "缺少「MQTT 连接密码」"
  r=$(emqx_api "$h" POST "$AUTHN_PATH/users" "{\"user_id\":\"$main\",\"password\":\"$MQTT_PASSWORD\",\"is_superuser\":false}")
  code=$(api_code "$r")
  if [ "$code" = 409 ]; then
    r=$(emqx_api "$h" PUT "$AUTHN_PATH/users/$main" "{\"password\":\"$MQTT_PASSWORD\"}")
    code=$(api_code "$r")
  fi
  case $code in
    200|201) echo "MQTT 连接账号 ${main} 已就绪（密码和这个部署里保存的一致）" ;;
    *) die "创建 MQTT 连接账号 ${main} 失败（HTTP ${code}）" ;;
  esac
fi
for u in ${MQTT_USERS:-}; do
  name=${u%%:*}; pw=${u#*:}; super=false
  case $pw in *:super) pw=${pw%:super}; super=true ;; esac
  r=$(emqx_api "$h" POST "$AUTHN_PATH/users" "{\"user_id\":\"$name\",\"password\":\"$pw\",\"is_superuser\":$super}")
  code=$(api_code "$r")
  if [ "$code" = 409 ]; then
    r=$(emqx_api "$h" PUT "$AUTHN_PATH/users/$name" "{\"password\":\"$pw\",\"is_superuser\":$super}")
    code=$(api_code "$r")
  fi
  case $code in
    200|201) echo "MQTT 账号 $name 已就绪$([ "$super" = true ] && echo "（超级用户，不受 ACL 限制）")" ;;
    *) die "创建 MQTT 账号 $name 失败（HTTP ${code}）" ;;
  esac
done
