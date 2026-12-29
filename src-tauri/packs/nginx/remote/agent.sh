#!/usr/bin/env bash
# Nginx 部署包的节点脚本。在目标服务器上以 root 执行，参数都来自环境变量（部署参数原样 + QIMEN_*）。
#
#   agent.sh validate        只读：校验参数和服务器清单（在第一台上做一次）
#   agent.sh check           只读：这台服务器能不能装（端口有没有被别的程序占着、Nginx 装在别的目录…）
#   agent.sh apply           生成这个站点的配置 → 用新配置跑一遍 nginx -t → 通过才生效（不通过原样改回去）
#   agent.sh vip-render      生成 keepalived 的配置（交给 vip.sh install 放好）
#   agent.sh reload          你手动改了配置之后：nginx -t 通过才重新加载
#   agent.sh status          只读：容器、版本、配置检查、站点、证书到期、本机访问一下
#   agent.sh publish-check   只读：这个站点是不是静态网站（是不是用得上网站文件）
#   agent.sh publish         把传上来的网站压缩包解开、整个换上去（上一版留着）
#   agent.sh rollback-files  网站文件换回上一版
#   agent.sh restart         重建 Nginx 容器
#   agent.sh disable         把这个站点从 Nginx 里拿掉（配置留着）
#   agent.sh uninstall       删掉这个站点；服务器上一个站点都不剩了就把 Nginx 容器也移除
#
# 同一台服务器上的所有站点共用一个 Nginx 容器（qimen-nginx，网络用 host），部署目录（默认 /opt/qimen-nginx）原样挂进容器：
#   nginx.conf / docker-compose.yml     Qimen 生成，共用
#   sites/<站点>.conf                   Qimen 按参数生成（会被重写）
#   site-extra/<站点>.inc / .file.inc   参数里「追加到站点里的配置」
#   conf.d/*.conf                       用户自己写的：Qimen 不碰，主配置会 include
#   certs/<站点>/  auth/<站点>.htpasswd  html/<站点>/  state/
# 改动之前先把要动的文件备份一份；新配置检查不过、或者生效时出了问题，全部放回去，不影响这台服务器上别的站点。
set -euo pipefail

H=$(hostname 2>/dev/null || echo node)
log() { echo "[$H] $*"; }
warn() { echo "[$H] 提醒：$*"; }
die() { echo "[$H] $*" >&2; exit 1; }
is_yes() { case "${1:-}" in yes | y | true | 1) return 0 ;; esac; return 1; }
ACTION=${1:-}

C=qimen-nginx
S=${SITE_NAME:-}
B=${BASE_DIR:-}
B=${B%/}
IMG=${NGINX_IMAGE:-nginx:1.30-alpine}
HTTP_PORT=${HTTP_PORT:-80}
HTTPS_PORT=${HTTPS_PORT:-443}
TLS=0
if [ -n "${TLS_CERT:-}" ]; then TLS=1; fi
NGINX_UID=101 # 官方镜像里 nginx 用户的 uid（工作进程用它读网页和认证文件）

# ---------------- 参数校验 ----------------

errs=0
bad() { echo "$*" >&2; errs=$((errs + 1)); }

is_port() { case "$1" in '' | *[!0-9]*) return 1 ;; esac; [ "$1" -ge 1 ] && [ "$1" -le 65535 ]; }
is_uint() { case "$1" in '' | *[!0-9]*) return 1 ;; esac; return 0; }

# 规整的绝对路径、至少两层、不是系统目录
safe_dir() {
  local d=$1
  case "$d" in /*) ;; *) return 1 ;; esac
  case "$d" in *//* | */./* | */../* | */. | */.. | *" "*) return 1 ;; esac
  d=${d%/}
  case "$d" in
    '' | /bin* | /boot* | /dev* | /etc* | /lib* | /proc* | /root | /run* | /sbin* | /sys* | /usr | /usr/bin* | /usr/lib* | /usr/sbin* | /usr/share | /var | /var/lib | /var/log | /var/lib/docker* | /home | /tmp) return 1 ;;
  esac
  case "${d#/}" in */*) return 0 ;; esac
  return 1
}

# 一行后端：地址[:端口] [权重] [backup]。输出规整后的「地址:端口 权重 backup(0/1)」；不对返回 1 并在标准错误说原因
backend_line() {
  local line=$1 addr w=1 bk=0 t
  # shellcheck disable=SC2086
  set -- $line
  addr=$1
  shift
  case "$addr" in http://* | https://*) addr=${addr#*://} ;; esac
  addr=${addr%/}
  case "$addr" in */*) echo "「${line}」：地址里不能带路径（只写 地址:端口）" >&2; return 1 ;; esac
  if ! printf '%s\n' "$addr" | grep -Eq '^(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?)(:[0-9]{1,5})?$'; then
    echo "「${line}」：地址要写成 IP:端口 或 域名:端口" >&2
    return 1
  fi
  case "$addr" in
    *\]:* | [!\[]*:*) is_port "${addr##*:}" || { echo "「${line}」：端口要在 1～65535 之间" >&2; return 1; } ;;
  esac
  for t in "$@"; do
    case "$t" in
      backup | BACKUP | 备用) bk=1 ;;
      weight=*) t=${t#weight=}; is_uint "$t" && [ "$t" -ge 1 ] && [ "$t" -le 1000 ] || { echo "「${line}」：权重要是 1～1000" >&2; return 1; }; w=$t ;;
      *) is_uint "$t" && [ "$t" -ge 1 ] && [ "$t" -le 1000 ] || { echo "「${line}」：后面只能跟权重（1～1000 的数）或 backup，「${t}」不认识" >&2; return 1; }; w=$t ;;
    esac
  done
  echo "$addr $w $bk"
}

# 后端清单：一行一个，空行和 # 开头的跳过。输出规整后的各行
backends() {
  local line
  printf '%s\n' "${BACKENDS:-}" | tr -d '\r' | while IFS= read -r line; do
    line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
    case "$line" in '' | \#*) continue ;; esac
    backend_line "$line" || return 1
  done
}

# 后端地址是不是这台服务器自己对外提供网站的端口：是的话 Nginx 把请求转给自己，来回转发、请求头越加越大，
# 浏览器打开就是 400 Request Header Or Cookie Too Large
self_web_backend() { # $1=地址（不带端口） $2=端口
  local h=$1 p=$2 x i
  h=${h#[}
  h=${h%]}
  if [ "$p" = "$HTTP_PORT" ]; then :
  elif [ "$TLS" = 1 ] && [ "$p" = "$HTTPS_PORT" ]; then :
  else return 1; fi
  case "$h" in localhost | localhost.* | 127.* | ::1 | 0.0.0.0 | ::) return 0 ;; esac
  for x in "${QIMEN_NODE_HOST:-}" "${QIMEN_PUBLIC_HOST:-}"; do
    if [ -n "$x" ] && [ "$h" = "$x" ]; then return 0; fi
  done
  i=0
  while [ "$i" -lt "$NODE_COUNT" ]; do
    x=${N_HOST[$i]}
    if [ -n "$x" ] && [ "$h" = "$x" ]; then return 0; fi
    i=$((i + 1))
  done
  return 1
}

api_path() {
  local p=${API_PATH:-}
  [ -n "$p" ] || return 0
  case "$p" in */) ;; *) p="$p/" ;; esac
  echo "$p"
}

site_root() {
  if [ -n "${SITE_ROOT:-}" ]; then echo "${SITE_ROOT%/}"; else echo "$B/html/$S"; fi
}

# 站点是哪种，按填了什么来定（没有「站点类型」这一项了）：
#   填了「跳转到」                          → redirect
#   填了「后端地址」、「接口路径」留空        → proxy（整个网站转给后端；网站目录里发布了文件的话，有文件的路径直接发文件）
#   别的情况（有后端 + 接口路径，或者没有后端）→ static（网页文件由 Nginx 自己发；有接口路径时那个路径转给后端）
has_backends() { [ -n "$(backends 2>/dev/null || true)" ]; }
site_mode() {
  if [ -n "${REDIRECT_URL:-}" ]; then echo redirect
  elif has_backends && [ -z "${API_PATH:-}" ]; then echo proxy
  else echo static
  fi
}
# 用不上网站文件时说清楚为什么、怎么改
not_static_reason() {
  case "$1" in
    redirect) echo "这个站点现在是跳转（填了「跳转到」），用不上网站文件。要发布前端打包的文件：在「编辑部署」里清空「跳转到」，保存后再点「更新配置」" ;;
    *) echo "这个站点现在用不上网站文件" ;;
  esac
}

check_params() {
  case "$S" in '' | *[!a-z0-9_-]* | [_-]*) bad "站点名字只能用小写字母、数字、_ 和 -，以字母或数字开头（现在是「${S}」）" ;; esac
  safe_dir "$B" || bad "部署目录「${B}」不对：要是至少两层的绝对路径（如 /opt/qimen-nginx），不能是系统目录"
  is_port "$HTTP_PORT" || bad "HTTP 端口要在 1～65535 之间"
  if [ "$TLS" = 1 ]; then
    is_port "$HTTPS_PORT" || bad "HTTPS 端口要在 1～65535 之间"
    [ "$HTTP_PORT" != "$HTTPS_PORT" ] || bad "HTTP 和 HTTPS 不能用同一个端口（${HTTP_PORT}）"
    [ -n "${TLS_KEY:-}" ] || bad "选了证书却没有选私钥：证书和私钥要一起选"
  elif [ -n "${TLS_KEY:-}" ]; then
    bad "选了私钥却没有选证书：证书和私钥要一起选"
  fi
  if [ -n "${REDIRECT_URL:-}" ]; then
    # 跳转：整个站点跳走，不再用后端和网站文件（填了会互相矛盾，直接说明）
    if [ -n "${BACKENDS:-}" ]; then bad "填了「跳转到」就不能再填「后端地址」：跳转和反向代理只能选一样（要反向代理就把「跳转到」清空）"; fi
    if [ -n "${API_PATH:-}" ]; then bad "填了「跳转到」就不能再填「接口路径」（要反向代理就把「跳转到」清空）"; fi
    if [ -n "${SITE_ROOT:-}" ] || is_yes "${SPA:-false}"; then bad "填了「跳转到」就用不上「网站目录」「单页应用」：要静态网站就把「跳转到」清空"; fi
  else
    if [ -n "${SITE_ROOT:-}" ]; then
      safe_dir "${SITE_ROOT%/}" || bad "网站目录「${SITE_ROOT}」不对：要是至少两层的绝对路径，不能是系统目录"
    fi
    if [ -n "${API_PATH:-}" ]; then
      case "${API_PATH}" in
        /) bad "「接口路径」不能只写 /：整个网站都转给后端的话，把「接口路径」留空（填了后端地址、接口路径留空 = 整个网站反向代理）；只转某个路径就写 /api 这样" ;;
        *//*) bad "「接口路径」里不能连着写两个 /（现在是「${API_PATH}」）" ;;
      esac
      [ -n "$(backends 2>/dev/null || true)" ] || bad "填了「接口路径」，就要在「后端地址」里写接口转给谁"
    fi
  fi
  local out
  if [ -n "${BACKENDS:-}" ]; then
    if ! out=$(backends 2>&1 >/dev/null); then bad "后端地址有问题：${out}"; elif [ -n "$out" ]; then bad "后端地址有问题：${out}"; fi
    if [ "${LB_METHOD:-round_robin}" = ip_hash ] && backends 2>/dev/null | awk '$3 == 1 {f = 1} END {exit !f}'; then
      bad "分配方式是「同一个 IP 固定到同一台」时不能有备用（backup）后端（Nginx 不支持这两样一起用）"
    fi
    local bh bp b
    while read -r b _ _; do
      [ -n "$b" ] || continue
      case "$b" in
        *\]:*) bh=${b%:*}; bp=${b##*:} ;;
        \[*\]) bh=$b; bp="" ;;
        *:*) bh=${b%:*}; bp=${b##*:} ;;
        *) bh=$b; bp="" ;;
      esac
      if [ -z "$bp" ]; then
        bp=80
        if is_yes "${BACKEND_HTTPS:-false}"; then bp=443; fi
      fi
      if self_web_backend "$bh" "$bp"; then
        bad "后端地址「${b}」填的是这台服务器自己对外提供网站的端口（${bp}）：Nginx 会把请求转发给自己，来回转发、请求头越来越大，浏览器打开就是 400 Request Header Or Cookie Too Large。要放前端静态文件就把「后端地址」清空；接口在别的机器上就填那台的 地址:端口"
      fi
    done <<EOF_BACKENDS
$(backends 2>/dev/null || true)
EOF_BACKENDS
  fi
  case "${LB_METHOD:-round_robin}" in round_robin | least_conn | ip_hash) ;; *) bad "分配方式只能是 round_robin / least_conn / ip_hash" ;; esac
  if [ -n "${AUTH_USER:-}" ] && [ -z "${AUTH_PASSWORD:-}" ]; then bad "填了访问账号，密码不能是空的"; fi
  case "${TLS_PROTOCOLS:-TLSv1.2 TLSv1.3}" in "TLSv1.2 TLSv1.3" | TLSv1.3 | "TLSv1 TLSv1.1 TLSv1.2 TLSv1.3") ;; *) bad "允许的 TLS 版本不认识：${TLS_PROTOCOLS}" ;; esac
  # 参数里会原样拼进配置的几样：不许带会把配置截断的字符
  local v
  for v in "${SERVER_NAMES:-}" "${REDIRECT_URL:-}" "${API_PATH:-}" "${ALLOW_IPS:-}" "${DENY_IPS:-}"; do
    case "$v" in *\;* | *\{* | *\}* | *\"* | *\'* | *\$*) bad "「${v}」里有 ; { } 引号或 \$ 这类字符，不能放进 Nginx 配置" ;; esac
  done
  case "${EXTRA_FILE:-}" in */* | .*) bad "追加的配置文件名字不对：${EXTRA_FILE}" ;; esac
}

# ---------------- 节点清单 ----------------

N_HOST=() N_ROLES=() NODE_COUNT=0
while read -r host _ roles _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host
  N_ROLES[NODE_COUNT]=$roles
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF_NODES
${QIMEN_NODES:-}
EOF_NODES
web_idx() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do case ",${N_ROLES[$i]}," in *,web,*) out="$out $i" ;; esac; done; echo "$out"; }

need_root() {
  if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then die "需要 root 权限"; fi # QIMEN_ALLOW_NONROOT 只给离线测试用
}

# ---------------- Docker / 容器 ----------------

container_exists() { docker inspect "$C" >/dev/null 2>&1; }
container_running() {
  local out
  out=$(docker inspect -f '{{.State.Running}}' "$C" 2>/dev/null) || return 1
  [ "$(printf '%s' "$out" | tr -d '[:space:]')" = true ]
}
# 这台服务器上的 Nginx 装在哪个目录（容器是谁建的）。没有容器时为空
container_dir() {
  local out
  out=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$C" 2>/dev/null) || return 0
  printf '%s' "$out" | tr -d '[:space:]'
}
container_said() {
  local out said
  out=$(docker logs --tail 40 "$C" 2>&1) || return 0
  said=$(printf '%s\n' "$out" | grep -i -e emerg -e error -e fatal | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  if [ -n "$said" ]; then printf '%s' "；它最后的报错：${said}"; fi
  return 0
}

# 挂进容器的目录：部署目录 + 各站点自己指定的、不在部署目录里的网站目录（全部只读）
mounts() {
  {
    echo "$B"
    if [ -d "$B/state" ]; then cat "$B"/state/*.mounts 2>/dev/null || true; fi
  } | awk 'NF' | sort -u | while IFS= read -r d; do
    [ -d "$d" ] || continue
    case "$d/" in "$B/"?*) continue ;; esac
    echo "$d"
  done
}

render_compose() {
  local d
  {
    cat <<EOF
# 由 Qimen 生成（Nginx 部署包）：这台服务器上所有站点共用这一个 Nginx。会被重写，不要改
name: qimen-nginx
services:
  nginx:
    image: $IMG
    container_name: $C
    network_mode: host
    restart: always
    command: ["nginx", "-c", "$B/nginx.conf", "-g", "daemon off;"]
    environment:
      TZ: "${TZ_NAME:-Asia/Shanghai}"
      NGINX_ENTRYPOINT_QUIET_LOGS: "1"
    ulimits:
      nofile: { soft: 65535, hard: 65535 }
    logging:
      driver: json-file
      options: { max-size: "50m", max-file: "5" }
    volumes:
EOF
    mounts | while IFS= read -r d; do echo "      - $d:$d:ro,z"; done
    if [ "${MEM_LIMIT_MB:-0}" -gt 0 ] 2>/dev/null; then echo "    mem_limit: ${MEM_LIMIT_MB}m"; fi
  } >"$B/docker-compose.yml"
}

render_main_conf() {
  local wc=${WORKER_CONNECTIONS:-10240}
  cat >"$B/nginx.conf" <<EOF
# 由 Qimen 生成（Nginx 部署包）：这台服务器上所有站点共用。会被重写，不要改。
# 自己要加的配置写在 $B/conf.d/ 下的 .conf 文件里（Qimen 不碰），改完在部署页面点「重新加载」。
user nginx;
worker_processes auto;
worker_rlimit_nofile 65535;
pid /var/run/nginx.pid;
error_log /var/log/nginx/error.log warn;

events {
    worker_connections $wc;
    multi_accept on;
}

http {
    include /etc/nginx/mime.types;
    default_type application/octet-stream;
    server_tokens off;
    sendfile on;
    tcp_nopush on;
    keepalive_timeout 65;
    server_names_hash_bucket_size 128;
    # 访问日志进容器的标准输出（docker logs qimen-nginx 看），每行开头是访问的域名
    log_format qimen '\$host \$remote_addr - \$remote_user [\$time_local] "\$request" \$status \$body_bytes_sent '
                     '"\$http_referer" "\$http_user_agent" rt=\$request_time ut=\$upstream_response_time ua=\$upstream_addr';
    access_log /var/log/nginx/access.log qimen;
    ssl_session_cache shared:SSL:20m;
    ssl_session_timeout 1d;
    ssl_prefer_server_ciphers off;
    # 反向代理：WebSocket 要带 Upgrade；普通请求不带 Connection，和后端的长连接才能复用
    map \$http_upgrade \$qimen_connection {
        default upgrade;
        ''      '';
    }

    include $B/sites/*.conf;
    include $B/conf.d/*.conf;
}
EOF
}

# 这个镜像的 Nginx 版本（如 1.30.0）。问不出来是空
NG_VER=""
ng_version() {
  if [ -z "$NG_VER" ]; then
    NG_VER=$(docker run --rm --entrypoint nginx "$IMG" -v 2>&1 | sed -n 's#.*nginx/\([0-9][0-9.]*\).*#\1#p' | head -n 1) || NG_VER=""
  fi
  echo "$NG_VER"
}
# HTTP/2 的写法：1.25.1 起是单独一行 http2 on;，更老的写在 listen 后面
http2_new_style() {
  local v a b c
  v=$(ng_version)
  [ -n "$v" ] || return 0
  IFS=. read -r a b c <<EOF
$v
EOF
  a=${a:-0} b=${b:-0} c=${c:-0}
  [ "$a" -gt 1 ] && return 0
  [ "$a" -lt 1 ] && return 1
  [ "$b" -gt 25 ] && return 0
  [ "$b" -lt 25 ] && return 1
  [ "$c" -ge 1 ]
}

ensure_image() {
  if docker image inspect "$IMG" >/dev/null 2>&1; then return 0; fi
  [ -z "${IMAGE_TAR:-}" ] || die "离线镜像包里没有 ${IMG}（镜像名和版本要和参数里写的一模一样）"
  log "拉取镜像 ${IMG}..."
  docker pull -q "$IMG" >/dev/null || die "拉不到镜像 ${IMG}。服务器连不上 Docker Hub 时：在参数里填「镜像加速地址」后重新点「安装」，或者在能上网的机器上 docker pull + docker save，在参数里选「离线镜像包」"
}

# 用这份配置（和要挂的目录）起一个临时的容器跑 nginx -t。输出检查结果；不通过返回 1
ng_test() {
  local args=() d
  while IFS= read -r d; do args+=(-v "$d:$d:ro,z"); done <<EOF
$(mounts)
EOF
  docker run --rm --network host --entrypoint nginx "${args[@]}" "$IMG" -t -c "$B/nginx.conf" 2>&1
}

# 让容器用上现在的配置：容器在跑而且 compose 文件没变 = 重新加载；否则按 compose 文件（重新）建
activate() {
  if container_running && cmp -s "$B/docker-compose.yml" "$B/state/compose.applied" 2>/dev/null; then
    docker exec "$C" nginx -c "$B/nginx.conf" -s reload >/dev/null 2>&1 || return 1
    log "Nginx 已重新加载配置（没有重启，连接不断）"
  else
    if container_exists && container_running; then log "Nginx 的镜像 / 挂载的目录 / 内存上限变了，重建容器（这台服务器上的站点会断开一两秒）"; fi
    (cd "$B" && docker compose up -d --remove-orphans) >/dev/null 2>&1 || return 1
    local n=0 r0 r1
    r0=$(docker inspect -f '{{.RestartCount}}' "$C" 2>/dev/null) || r0=0
    while [ "$n" -lt "${QIMEN_WAIT_SECS:-6}" ]; do sleep 1; n=$((n + 1)); done
    container_running || return 1
    r1=$(docker inspect -f '{{.RestartCount}}' "$C" 2>/dev/null) || r1=0
    [ "$r0" = "$r1" ] || return 1
    log "Nginx 容器已启动"
  fi
  cp -f "$B/docker-compose.yml" "$B/state/compose.applied"
}

# ---------------- 备份与恢复（只管这个站点的文件和共用的那两个） ----------------

BK=""
backup_paths() {
  echo nginx.conf docker-compose.yml state/compose.applied "sites/$S.conf" "site-extra/$S.inc" "site-extra/$S.file.inc" \
    "auth/$S.htpasswd" "state/$S.mounts" "state/$S.conf.disabled" "certs/$S"
}
backup() {
  local p
  BK=$(mktemp -d "$B/state/.backup.XXXXXX")
  # 从这里起中途退出（die、出错）都自动放回去；做完了 drop_backup 撤掉
  trap undo EXIT
  for p in $(backup_paths); do
    if [ -e "$B/$p" ]; then
      mkdir -p "$BK/$(dirname "$p")"
      cp -pR "$B/$p" "$BK/$p"
    fi
  done
}
restore() {
  local p
  [ -n "$BK" ] && [ -d "$BK" ] || return 0
  for p in $(backup_paths); do
    rm -rf "${B:?}/$p"
    if [ -e "$BK/$p" ]; then
      mkdir -p "$B/$(dirname "$p")"
      cp -pR "$BK/$p" "$B/$p"
    fi
  done
}
drop_backup() { trap - EXIT; if [ -n "$BK" ]; then rm -rf "$BK"; BK=""; fi; }

# 改到一半出问题：放回去，让 Nginx 回到原来的样子
undo() {
  [ -n "$BK" ] || return 0
  restore
  if [ -f "$B/docker-compose.yml" ]; then
    if container_exists; then activate >/dev/null 2>&1 || true; fi
  elif container_exists && [ "$(container_dir)" = "$B" ]; then
    # 第一次装、新建的容器又没起来：原来没有容器，就不留一个反复重启的
    docker rm -f "$C" >/dev/null 2>&1 || true
  fi
  drop_backup
}

lock() {
  mkdir -p "$B/state"
  if command -v flock >/dev/null 2>&1; then
    exec 9>"$B/state/.lock"
    flock -w 300 9 || die "这台服务器上另一个 Nginx 站点正在改配置，等了 5 分钟还没完，稍后再试"
  fi
}

layout_dirs() {
  mkdir -p "$B"/sites "$B"/site-extra "$B"/conf.d "$B"/certs "$B"/auth "$B"/html "$B"/state
  chmod 755 "$B" "$B"/sites "$B"/site-extra "$B"/conf.d "$B"/html
  chmod 700 "$B"/certs "$B"/state
  chmod 750 "$B"/auth
  chown "0:$NGINX_UID" "$B"/auth 2>/dev/null || true
}

# ---------------- 生成站点配置 ----------------

listen_line() { # listen_line 端口 ssl(0/1)
  local l="    listen $1"
  if [ "$2" = 1 ]; then
    l="$l ssl"
    if is_yes "${HTTP2:-true}" && ! http2_new_style; then l="$l http2"; fi
  fi
  if is_yes "${DEFAULT_SITE:-false}"; then l="$l default_server"; fi
  echo "$l;"
}

common_block() { # 两种端口都有的：域名、访问控制、上传上限、压缩、HSTS、追加的配置
  local ip
  if [ -n "${SERVER_NAMES:-}" ]; then echo "    server_name ${SERVER_NAMES};"; else echo "    server_name _;"; fi
  for ip in ${DENY_IPS:-}; do echo "    deny $ip;"; done
  if [ -n "${ALLOW_IPS:-}" ]; then
    for ip in $ALLOW_IPS; do echo "    allow $ip;"; done
    echo "    deny all;"
  fi
  if [ -n "${AUTH_USER:-}" ]; then
    echo "    auth_basic \"Restricted\";"
    echo "    auth_basic_user_file $B/auth/$S.htpasswd;"
  fi
  if [ "${RATE_LIMIT:-0}" -gt 0 ] 2>/dev/null; then
    echo "    limit_req zone=qimen_$S burst=$((RATE_LIMIT * 2)) nodelay;"
    echo "    limit_req_status 503;"
  fi
  if [ "${MAX_BODY_MB:-100}" = 0 ]; then echo "    client_max_body_size 0;"; else echo "    client_max_body_size ${MAX_BODY_MB:-100}m;"; fi
  if is_yes "${GZIP:-true}"; then
    echo "    gzip on;"
    echo "    gzip_comp_level 5;"
    echo "    gzip_min_length 1024;"
    echo "    gzip_proxied any;"
    echo "    gzip_vary on;"
    echo "    gzip_types text/plain text/css text/xml application/json application/javascript application/xml application/rss+xml image/svg+xml;"
  fi
  if [ -n "${EXTRA_CONF:-}" ]; then echo "    include $B/site-extra/$S.inc;"; fi
  if [ -n "${EXTRA_FILE:-}" ]; then echo "    include $B/site-extra/$S.file.inc;"; fi
}

proxy_location() { # proxy_location 路径 去掉前缀(0/1)
  local scheme=http target
  if is_yes "${BACKEND_HTTPS:-false}"; then scheme=https; fi
  target="$scheme://qimen_$S"
  if [ "$2" = 1 ]; then target="$target/"; fi
  cat <<EOF
    location $1 {
        proxy_pass $target;
        proxy_http_version 1.1;
EOF
  if is_yes "${PASS_HOST:-true}"; then echo "        proxy_set_header Host \$host;"; fi
  cat <<EOF
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_set_header X-Forwarded-Host \$host;
EOF
  if is_yes "${WEBSOCKET:-true}"; then
    echo "        proxy_set_header Upgrade \$http_upgrade;"
    echo "        proxy_set_header Connection \$qimen_connection;"
  else
    echo "        proxy_set_header Connection \"\";"
  fi
  cat <<EOF
        proxy_connect_timeout 10s;
        proxy_send_timeout ${PROXY_TIMEOUT:-60}s;
        proxy_read_timeout ${PROXY_TIMEOUT:-60}s;
        proxy_next_upstream error timeout http_502 http_503 http_504;
EOF
  if [ "$scheme" = https ]; then
    echo "        proxy_ssl_server_name on;"
    echo "        proxy_ssl_verify off;"
  fi
  echo "    }"
}

content_block() {
  local root api url status=301
  case "$(site_mode)" in
    proxy)
      # 整个网站反向代理；「发布网站文件」放进去的文件直接由 Nginx 发（有这个文件的路径发文件，找不到的转给后端）。
      # 没发布过时网站目录不存在 / 是空的，所有请求照样转给后端。
      root=$(site_root)
      proxy_location "@qimen_backend" 0
      echo "    root $root;"
      echo "    location = / {"
      echo "        try_files /index.html /index.htm @qimen_backend;"
      echo "    }"
      echo "    location / {"
      echo "        try_files \$uri @qimen_backend;"
      echo "    }"
      ;;
    static)
      root=$(site_root)
      api=$(api_path)
      if [ -n "$api" ]; then
        if is_yes "${API_STRIP:-false}"; then proxy_location "$api" 1; else proxy_location "$api" 0; fi
      fi
      echo "    root $root;"
      echo "    index index.html index.htm;"
      echo "    location / {"
      if is_yes "${SPA:-false}"; then echo "        try_files \$uri \$uri/ /index.html;"; else echo "        try_files \$uri \$uri/ =404;"; fi
      echo "    }"
      ;;
    redirect)
      url=${REDIRECT_URL%/}
      is_yes "${REDIRECT_PERMANENT:-true}" || status=302
      if is_yes "${REDIRECT_KEEP_PATH:-true}"; then echo "    return $status $url\$request_uri;"; else echo "    return $status ${REDIRECT_URL};"; fi
      ;;
  esac
}

render_site() {
  local f="$B/sites/$S.conf" b w bk to
  {
    echo "# 由 Qimen 生成：Nginx 站点「${S}」。会被「更新配置」重写，不要改；要加东西用参数里的「追加到站点里的配置」"
    echo "# 或者在 $B/conf.d/ 下自己写 .conf 文件"
    if has_backends && [ "$(site_mode)" != redirect ]; then
      echo "upstream qimen_$S {"
      case "${LB_METHOD:-round_robin}" in
        least_conn) echo "    least_conn;" ;;
        ip_hash) echo "    ip_hash;" ;;
      esac
      backends | while read -r b w bk; do
        to="    server $b"
        if [ "$w" != 1 ]; then to="$to weight=$w"; fi
        to="$to max_fails=${MAX_FAILS:-3} fail_timeout=${FAIL_TIMEOUT:-30}s"
        if [ "$bk" = 1 ]; then to="$to backup"; fi
        echo "$to;"
      done
      echo "    keepalive 32;"
      echo "}"
    fi
    if [ "${RATE_LIMIT:-0}" -gt 0 ] 2>/dev/null; then
      echo "limit_req_zone \$binary_remote_addr zone=qimen_$S:10m rate=${RATE_LIMIT}r/s;"
    fi
    echo
    if [ "$TLS" = 1 ] && is_yes "${FORCE_HTTPS:-true}"; then
      local dest='https://$host'
      if [ "$HTTPS_PORT" != 443 ]; then dest="https://\$host:$HTTPS_PORT"; fi
      echo "server {"
      listen_line "$HTTP_PORT" 0
      if [ -n "${SERVER_NAMES:-}" ]; then echo "    server_name ${SERVER_NAMES};"; else echo "    server_name _;"; fi
      echo "    return 301 $dest\$request_uri;"
      echo "}"
      echo
      echo "server {"
      listen_line "$HTTPS_PORT" 1
    else
      echo "server {"
      listen_line "$HTTP_PORT" 0
      if [ "$TLS" = 1 ]; then listen_line "$HTTPS_PORT" 1; fi
    fi
    if [ "$TLS" = 1 ]; then
      if is_yes "${HTTP2:-true}" && http2_new_style; then echo "    http2 on;"; fi
      echo "    ssl_certificate $B/certs/$S/fullchain.pem;"
      echo "    ssl_certificate_key $B/certs/$S/privkey.pem;"
      echo "    ssl_protocols ${TLS_PROTOCOLS:-TLSv1.2 TLSv1.3};"
      if is_yes "${HSTS:-false}"; then echo "    add_header Strict-Transport-Security \"max-age=31536000\" always;"; fi
    fi
    common_block
    content_block
    echo "}"
  } >"$f.tmp"
  mv -f "$f.tmp" "$f"
  chmod 644 "$f"
}

# {SSHA} 写法：base64(sha1(密码 + 盐) + 盐)。密码经管道交给 openssl，不上命令行
write_htpasswd() {
  local f="$B/auth/$S.htpasswd" t
  if [ -z "${AUTH_USER:-}" ]; then rm -f "$f"; return 0; fi
  command -v openssl >/dev/null 2>&1 || die "这台服务器上没有 openssl，生成不了访问密码（装一下 openssl 再试，或者去掉「访问要输入的账号」）"
  t=$(mktemp -d)
  head -c 8 /dev/urandom >"$t/salt"
  { printf '%s' "$AUTH_PASSWORD"; cat "$t/salt"; } | openssl dgst -sha1 -binary >"$t/hash"
  printf '%s:{SSHA}%s\n' "$AUTH_USER" "$(cat "$t/hash" "$t/salt" | openssl base64 -A)" >"$t/out"
  install -m 640 -o 0 -g "$NGINX_UID" "$t/out" "$f" 2>/dev/null || { cp -f "$t/out" "$f"; chmod 640 "$f"; }
  rm -rf "$t"
}

write_extra() {
  local up="$B/.upload/$S/extra"
  if [ -n "${EXTRA_CONF:-}" ]; then
    printf '%s\n' "$EXTRA_CONF" | tr -d '\r' >"$B/site-extra/$S.inc"
    chmod 644 "$B/site-extra/$S.inc"
  else
    rm -f "$B/site-extra/$S.inc"
  fi
  if [ -n "${EXTRA_FILE:-}" ]; then
    [ -f "$up/$EXTRA_FILE" ] || die "找不到传上来的配置文件 ${up}/${EXTRA_FILE}（上传那一步没有成功？）"
    tr -d '\r' <"$up/$EXTRA_FILE" >"$B/site-extra/$S.file.inc"
    chmod 644 "$B/site-extra/$S.file.inc"
  else
    rm -f "$B/site-extra/$S.file.inc"
  fi
}

write_certs() {
  local up="$B/.upload/$S" d="$B/certs/$S"
  if [ "$TLS" = 0 ]; then rm -rf "$d"; return 0; fi
  [ -s "$up/cert/$TLS_CERT" ] || die "找不到传上来的证书 ${up}/cert/${TLS_CERT}（上传那一步没有成功？）"
  [ -s "$up/key/$TLS_KEY" ] || die "找不到传上来的私钥 ${up}/key/${TLS_KEY}（上传那一步没有成功？）"
  mkdir -p "$d"
  chmod 700 "$d"
  install -m 644 "$up/cert/$TLS_CERT" "$d/fullchain.pem"
  install -m 600 "$up/key/$TLS_KEY" "$d/privkey.pem"
}

# 证书里写的域名（适用名单）对不对得上站点的域名：只提醒，不拦
cert_names_note() {
  local text names n ok miss=""
  [ "$TLS" = 1 ] && [ -n "${SERVER_NAMES:-}" ] && command -v openssl >/dev/null 2>&1 || return 0
  text=$(openssl x509 -in "$B/certs/$S/fullchain.pem" -noout -text 2>/dev/null) || return 0
  names=$(printf '%s\n' "$text" | grep -o 'DNS:[^,]*' | sed 's/^DNS://' | tr -d ' ')
  for n in $SERVER_NAMES; do
    ok=0
    while IFS= read -r c; do
      [ -n "$c" ] || continue
      if [ "$c" = "$n" ]; then ok=1; break; fi
      case "$c" in \*.*) case "$n" in *."${c#\*.}") [ "${n%%.*}.${c#\*.}" = "$n" ] && { ok=1; break; } ;; esac ;; esac
    done <<EOF
$names
EOF
    [ "$ok" = 1 ] || miss="$miss $n"
  done
  if [ -n "$miss" ]; then warn "证书里没有这些域名：${miss# }。用它们访问 HTTPS 时浏览器会报「证书和网站不符」。证书适用于：$(echo $names)"; fi
  return 0
}

write_mounts() {
  local root
  rm -f "$B/state/$S.mounts"
  [ "$(site_mode)" != redirect ] || return 0
  root=$(site_root)
  case "$root/" in "$B/"?*) ;; *) echo "$root" >"$B/state/$S.mounts" ;; esac
  # 反向代理站点的网站目录：没发布过文件时不建、也不放占位页（不然会把请求都挡在后端前面）
  [ "$(site_mode)" = static ] || return 0
  if [ ! -d "$root" ]; then
    mkdir -p "$root"
    chmod 755 "$root"
  fi
  if [ -z "$(ls -A "$root" 2>/dev/null)" ]; then
    cat >"$root/index.html" <<EOF
<!doctype html><meta charset="utf-8"><title>$S</title>
<p>站点「${S}」已经可以访问了。这是 Qimen 放的占位页：在部署页面点「发布网站文件」，换成你自己的网页。</p>
EOF
    chmod 644 "$root/index.html"
  fi
}

# 占着端口的别的程序：进程名；在容器里的话说出是哪个容器（这台机器上可能还跑着别的服务）
holder_text() { # $1 = 端口，$2 = 进程名，$3 = pid
  local port=$1 pn=$2 pid=$3 cid cname
  cid=$(grep -oE '[0-9a-f]{64}' "/proc/${pid}/cgroup" 2>/dev/null | head -n 1) || cid=""
  if [ -n "$cid" ]; then
    cname=$(docker ps --no-trunc --format '{{.ID}} {{.Names}}' 2>/dev/null | awk -v id="$cid" '$1 == id { print $2; exit }') || cname=""
    if [ -n "$cname" ]; then echo "容器 ${cname}"; else echo "容器 ${cid:0:12}"; fi
    return 0
  fi
  if [ "$pn" = docker-proxy ]; then
    cname=$(docker ps --no-trunc --format '{{.Names}} {{.Ports}}' 2>/dev/null | awk -v p=":${port}->" 'index($0, p) { print $1; exit }') || cname=""
    if [ -n "$cname" ]; then echo "容器 ${cname}"; return 0; fi
  fi
  [ -n "$pn" ] || pn="进程 ${pid}"
  echo "$pn"
}

# 端口有没有被别的程序（不是这台服务器上的 qimen-nginx）占着。占着就在标准错误说是谁，返回 1
port_free_or_ours() {
  local port=$1 lines pids mpid p pp
  lines=$(ss -ltnp 2>/dev/null | awk -v p=":$port" 'NR > 1 && $4 ~ p"$"') || lines=""
  [ -n "$lines" ] || return 0
  mpid=$(docker inspect -f '{{.State.Pid}}' "$C" 2>/dev/null | tr -d '[:space:]') || mpid=""
  pids=$(printf '%s\n' "$lines" | grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -u)
  if [ -z "$pids" ]; then
    # 看不到是哪个进程（ss 太老）：我们的容器在跑就当是它
    container_running && return 0
    echo "端口 ${port} 已经有程序在用" >&2
    return 1
  fi
  for p in $pids; do
    [ -n "$mpid" ] && [ "$mpid" != 0 ] || break
    if [ "$p" = "$mpid" ]; then return 0; fi
    pp=$(awk '{print $4}' "/proc/$p/stat" 2>/dev/null) || pp=""
    if [ "$pp" = "$mpid" ]; then return 0; fi
  done
  local first pfirst
  first=$(printf '%s\n' "$lines" | grep -o 'users:(("[^"]*' | head -n 1 | sed 's/users:(("//') || first=""
  pfirst=$(printf '%s\n' "$pids" | head -n 1)
  echo "端口 ${port} 已经被别的程序占着（$(holder_text "$port" "$first" "$pfirst")）" >&2
  return 1
}

check_ports() {
  local out ok=0 p ports=$HTTP_PORT
  if [ "$TLS" = 1 ]; then ports="$ports $HTTPS_PORT"; fi
  for p in $ports; do
    if ! out=$(port_free_or_ours "$p" 2>&1); then
      echo "$out" >&2
      ok=1
    fi
  done
  if [ "$ok" = 1 ]; then
    if systemctl is-active --quiet nginx 2>/dev/null; then
      echo "这台服务器上有一个不在 Docker 里的 Nginx 在运行（可能是以前用「服务器准备」装的）。要换成这里的，先把它的站点配置挪过来，再 systemctl disable --now nginx" >&2
    fi
    return 1
  fi
}

check_dir_conflict() {
  local d
  d=$(container_dir)
  if [ -n "$d" ] && [ "$d" != "$B" ]; then
    die "这台服务器上的 Nginx（容器 ${C}）是按部署目录 ${d} 装的。同一台服务器上的站点共用一个 Nginx，「部署目录」要填 ${d}"
  fi
}

# 部署目录 $B 里有没有不是这套部署放的东西（目标机器可能不是新机器）。
# 有这套部署的痕迹（nginx.conf / docker-compose.yml / sites）就是之前装过：接着用。
# 卸载之后还会剩下这套部署自己的目录（state、没勾删除的 html/<站点> 等），这些不算「别的东西」——
# 不然「卸载后再安装」会被自己的残留拦住。
check_dir_foreign() {
  local dir=$1 e foreign="" n=0
  [ -d "$dir" ] || return 0
  if [ -e "$dir/nginx.conf" ] || [ -e "$dir/docker-compose.yml" ] || [ -d "$dir/sites" ]; then return 0; fi
  while IFS= read -r e; do
    [ -n "$e" ] || continue
    case "$e" in
      lost+found|state|html|site-extra|certs|auth|conf.d|.upload|.keepalived) continue ;; # 这套部署自己会建的
    esac
    n=$((n + 1))
    if [ "$n" -le 5 ]; then foreign="${foreign:+$foreign }$e"; fi
  done <<EOF
$(ls -A "$dir" 2>/dev/null || true)
EOF
  if [ -n "$foreign" ]; then
    die "部署目录 ${dir} 里已经有别的东西（${foreign}），不是这套部署放的。请换一个部署目录，或者先把里面的东西移走"
  fi
  return 0
}

# 同一个端口上别的站点已经是默认站点
check_default_conflict() {
  local f p
  is_yes "${DEFAULT_SITE:-false}" || return 0
  for f in "$B"/sites/*.conf; do
    [ -f "$f" ] || continue
    [ "$f" != "$B/sites/$S.conf" ] || continue
    for p in "$HTTP_PORT" "$HTTPS_PORT"; do
      if grep -Eq "^ *listen $p( [a-z0-9]+)* default_server;" "$f"; then
        die "站点「$(basename "$f" .conf)」已经是端口 ${p} 的默认站点了，一个端口只能有一个。把这里的「作为这个端口的默认站点」去掉，或者先改那个站点"
      fi
    done
  done
}

# nginx -t 的提醒（同一个域名配在两个站点上之类）原样转出来
show_warnings() {
  printf '%s\n' "$1" | grep -E '\[warn\]' | sed 's/^nginx: //' | while IFS= read -r l; do warn "Nginx：$l"; done || true
  return 0
}

# ---------------- 动作 ----------------

do_validate() {
  check_params
  local w
  w=$(web_idx)
  # shellcheck disable=SC2086
  set -- $w
  [ $# -ge 1 ] || bad "至少要有一台担任「Nginx 节点」的服务器"
  if [ -n "${VIP:-}" ]; then
    [ $# -ge 2 ] || bad "VIP 是在几台服务器之间漂移的，至少要两台 Nginx 节点（单节点不用填 VIP）"
    [ -n "${VIP_IFACE:-}" ] || bad "填了 VIP，就要填「VIP 网卡」（如 eth0）"
  fi
  if [ "$errs" -gt 0 ]; then echo "参数有 ${errs} 处问题，没有执行任何操作" >&2; exit 1; fi
  local what
  case "$(site_mode)" in
    proxy) what="反向代理到 $(backends | wc -l | tr -d ' ') 台后端" ;;
    static)
      if [ -n "${API_PATH:-}" ]; then what="静态网站 $(site_root)，$(api_path) 转给 $(backends | wc -l | tr -d ' ') 台后端"; else what="静态网站 $(site_root)"; fi
      ;;
    redirect) what="跳转到 ${REDIRECT_URL}" ;;
  esac
  echo "校验通过：站点「${S}」，${what}；$# 台服务器$([ "$TLS" = 1 ] && echo "，HTTPS")"
}

do_check() {
  check_params
  if [ "$errs" -gt 0 ]; then echo "参数有 ${errs} 处问题" >&2; exit 1; fi
  local fail=0
  [ -r /etc/os-release ] && . /etc/os-release
  echo "系统：${PRETTY_NAME:-未知}；Docker $(docker --version 2>/dev/null | awk '{print $3}' | tr -d , || true)"
  if command -v docker >/dev/null 2>&1; then
    check_dir_conflict
    if container_exists; then
      if [ -z "$(container_dir)" ]; then
        die "这台服务器上已经有一个叫 ${C} 的容器，不是这套部署创建的：会挡住安装。请先把它删掉（docker rm -f ${C}），或者换一台机器"
      fi
    else
      check_dir_foreign "$B"
    fi
    # 这台机器上别的容器：只提醒（端口被它们占着的话，下面会拦住）
    local cn others=""
    while IFS= read -r cn; do
      [ -n "$cn" ] || continue
      [ "$cn" = "$C" ] && continue
      others="${others:+$others }$cn"
    done <<EOF
$(docker ps --format '{{.Names}}' 2>/dev/null || true)
EOF
    [ -z "$others" ] || echo "这台服务器上还有别的容器在运行：${others}（不影响安装，只是提醒）"
    if [ -d "$B/sites" ]; then check_default_conflict; fi
    check_ports || fail=1
  else
    echo "还没有 Docker（下一步会装）"
    check_dir_foreign "$B"
    check_ports || fail=1
  fi
  if [ -d "$B/sites" ]; then
    local n
    n=$(find "$B/sites" -name '*.conf' ! -name "$S.conf" 2>/dev/null | wc -l | tr -d ' ') || true
    if [ "$n" -gt 0 ]; then echo "这台服务器上已经有 ${n} 个别的站点，这个站点会加进同一个 Nginx 里"; fi
  fi
  [ "$fail" = 0 ] || { echo "这台服务器的检查没有通过" >&2; exit 1; }
  echo "检查通过"
}

do_apply() {
  need_root
  check_params
  if [ "$errs" -gt 0 ]; then echo "参数有 ${errs} 处问题，没有改动任何东西" >&2; exit 1; fi
  command -v docker >/dev/null 2>&1 || die "这台服务器上还没有 Docker：先点「安装」"
  check_dir_conflict
  layout_dirs
  lock
  check_default_conflict
  check_ports || die "端口被占着，没有改动任何东西"
  ensure_image
  backup
  rm -f "$B/state/$S.conf.disabled"
  write_certs
  write_extra
  write_htpasswd
  write_mounts
  render_main_conf
  render_site
  render_compose
  local out
  if ! out=$(ng_test); then
    # 运行中的 Nginx 还没碰过：只把文件放回去，不用重新加载
    restore
    drop_backup
    printf '%s\n' "$out" | sed 's/^/  /' >&2
    die "这份配置 Nginx 检查不通过（上面是它的原话），已经改回去了，这台服务器上的 Nginx 没有动"
  fi
  show_warnings "$out"
  if ! activate; then
    local why
    why=$(container_said)
    undo
    die "新配置检查通过了，但 Nginx 没能用上它${why}。已经改回原来的配置"
  fi
  drop_backup
  cert_names_note
  rm -rf "${B:?}/.upload/$S/key" "${B:?}/.upload/$S/cert" "${B:?}/.upload/$S/extra"
  # 本机访问一下（只是看看，不算失败）
  local code port=$HTTP_PORT scheme=http host=${SERVER_NAMES%% *}
  [ -n "$host" ] && [ "${host#\*}" = "$host" ] || host=localhost
  if [ "$TLS" = 1 ] && is_yes "${FORCE_HTTPS:-true}"; then port=$HTTPS_PORT scheme=https; fi
  if command -v curl >/dev/null 2>&1; then
    code=$(curl -sk -o /dev/null -m 5 -w '%{http_code}' --resolve "$host:$port:127.0.0.1" "$scheme://$host:$port/" 2>/dev/null) || code=""
    case "$code" in
      '' | 000) warn "在本机访问 ${scheme}://${host}:${port}/ 没有回应" ;;
      400) warn "在本机访问 ${scheme}://${host}:${port}/ 回的是 400：请求被 Nginx 拒了（看看 $B/conf.d 里自己写的配置，或者请求头限制设得太小）" ;;
      502 | 504) warn "在本机访问 ${scheme}://${host}:${port}/ 回的是 ${code}：Nginx 好的，后端连不上或没回应（后端起来了吗？防火墙放行了吗？）" ;;
      *) log "在本机访问 ${scheme}://${host}:${port}/ → ${code}" ;;
    esac
  fi
  log "站点「${S}」已生效"
}

do_vip_render() {
  local i k=0 me=-1 prio peers="" out="$B/.keepalived/$S"
  for i in $(web_idx); do
    if [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ]; then me=$k; else peers="$peers ${N_HOST[$i]}"; fi
    k=$((k + 1))
  done
  [ "$me" -ge 0 ] || die "在服务器清单里找不到自己（${QIMEN_NODE_HOST:-}）"
  prio=$((100 - me * 10))
  [ "$prio" -ge 10 ] || prio=10
  mkdir -p "$out"
  chmod 700 "$out"
  # 文件名是 vip.sh 约定的 check_haproxy.sh（几个包共用那个脚本）；这里检查的是 Nginx 容器在跑、端口能连
  cat >"$out/check_haproxy.sh" <<EOF
#!/bin/bash
# 由 Qimen 生成（Nginx 站点 ${S}）：Nginx 容器在跑、HTTP 端口连得上就算活着
[ "\$(docker inspect -f '{{.State.Running}}' $C 2>/dev/null)" = true ] || exit 1
timeout 2 bash -c 'exec 3<>/dev/tcp/127.0.0.1/$HTTP_PORT' 2>/dev/null
EOF
  {
    cat <<EOF
# managed-by: qimen-nginx/$S
global_defs {
    router_id qimen_nginx_${QIMEN_NODE_HOST}
    script_user root
    enable_script_security
}

vrrp_script chk_nginx {
    script "/etc/keepalived/check_haproxy.sh"
    interval 2
    timeout 3
    fall 3
    rise 2
}

vrrp_instance VI_nginx_$S {
    state BACKUP
    nopreempt
    interface $VIP_IFACE
    virtual_router_id $VIP_ROUTER_ID
    priority $prio
    advert_int 1
    # 单播通告，兼容禁用组播的云环境
    unicast_src_ip $QIMEN_NODE_HOST
    unicast_peer {
EOF
    for i in $peers; do echo "        $i"; done
    cat <<EOF
    }
    authentication {
        auth_type PASS
        auth_pass $VRRP_PASS
    }
    virtual_ipaddress {
        $VIP dev $VIP_IFACE
    }
    track_script {
        chk_nginx
    }
}
EOF
  } >"$out/keepalived.conf"
  echo "keepalived 配置已生成（优先级 ${prio}）"
}

do_reload() {
  need_root
  [ -f "$B/nginx.conf" ] || die "这台服务器上还没有装这里的 Nginx（${B}/nginx.conf 不在）"
  container_running || die "Nginx 容器 ${C} 没有在运行$(container_said)。点「重启 Nginx」，或者点「状态」看原因"
  local out
  if ! out=$(docker exec "$C" nginx -t -c "$B/nginx.conf" 2>&1); then
    printf '%s\n' "$out" | sed 's/^/  /' >&2
    die "配置检查不通过（上面是 Nginx 的原话），没有重新加载，Nginx 还在用原来的配置。改好之后再点一次"
  fi
  show_warnings "$out"
  docker exec "$C" nginx -c "$B/nginx.conf" -s reload >/dev/null || die "重新加载失败"
  log "配置检查通过，已重新加载（没有重启，连接不断）"
}

cert_days() { # 证书还有几天到期（问不出来为空）
  local end e now
  end=$(openssl x509 -in "$1" -noout -enddate 2>/dev/null | cut -d= -f2) || return 0
  [ -n "$end" ] || return 0
  if e=$(date -d "$end" +%s 2>/dev/null); then :; else e=$(date -j -f "%b %d %H:%M:%S %Y %Z" "$end" +%s 2>/dev/null) || return 0; fi
  now=$(date +%s)
  echo $(((e - now) / 86400))
}

do_status() {
  set +e
  echo "== ${QIMEN_NODE_HOST:-$H} =="
  if ! command -v docker >/dev/null 2>&1; then echo "  还没有 Docker（没有安装过）"; exit 0; fi
  if ! container_exists; then echo "  Nginx 容器 ${C} 不存在（还没有安装，或者已经卸载）"; exit 0; fi
  docker ps -a --filter "name=^${C}\$" --format '  {{.Names}}：{{.Status}}（{{.Image}}）' 2>/dev/null || true
  docker stats --no-stream --format '  内存：{{.MemUsage}}（{{.MemPerc}}）' "$C" 2>/dev/null || true
  if container_running; then
    echo "  版本：$(docker exec "$C" nginx -v 2>&1 | sed 's#.*/##')"
    local out
    if out=$(docker exec "$C" nginx -t -c "$B/nginx.conf" 2>&1); then
      echo "  配置检查：通过"
      show_warnings "$out"
    else
      echo "  配置检查：不通过——"
      printf '%s\n' "$out" | sed 's/^/    /'
    fi
  else
    echo "  没有在运行$(container_said)"
    docker logs --tail 20 "$C" 2>&1 | cut -c1-300 | sed 's/^/    /' || true
  fi
  echo "  站点："
  local f n days line
  for f in "$B"/sites/*.conf; do
    [ -f "$f" ] || continue
    n=$(basename "$f" .conf)
    line="    ${n}：$(grep -m1 '^ *server_name' "$f" | sed 's/^ *server_name //; s/;$//')"
    if [ -f "$B/certs/$n/fullchain.pem" ]; then
      days=$(cert_days "$B/certs/$n/fullchain.pem")
      if [ -n "$days" ]; then
        if [ "$days" -lt 0 ]; then line="${line}；证书已经过期 $((-days)) 天！"; elif [ "$days" -le 30 ]; then line="${line}；证书还有 ${days} 天到期，该换了"; else line="${line}；证书还有 ${days} 天到期"; fi
      fi
    fi
    if [ "$n" = "$S" ]; then line="$line （这个部署）"; fi
    echo "$line"
  done
  if [ -f "$B/state/$S.conf.disabled" ]; then echo "    ${S}：已停用（点「安装」或「更新配置」恢复）"; fi
  local own
  own=$(find "$B/conf.d" -name '*.conf' 2>/dev/null | wc -l | tr -d ' ')
  if [ "$own" -gt 0 ]; then echo "  你自己写的配置：${B}/conf.d/ 下 ${own} 个文件"; fi
  exit 0
}

do_restart() {
  need_root
  [ -f "$B/docker-compose.yml" ] || die "这台服务器上还没有装这里的 Nginx"
  (cd "$B" && docker compose up -d --force-recreate) >/dev/null 2>&1 || die "重建 Nginx 容器失败$(container_said)"
  sleep "${QIMEN_WAIT_SECS:-3}"
  container_running || die "Nginx 容器重建之后没有跑起来$(container_said)"
  cp -f "$B/docker-compose.yml" "$B/state/compose.applied"
  log "Nginx 容器已重建"
}

do_disable() {
  need_root
  [ -f "$B/sites/$S.conf" ] || { log "站点「${S}」不在这台服务器的 Nginx 里（没装过，或者已经停用）"; exit 0; }
  lock
  backup
  mv -f "$B/sites/$S.conf" "$B/state/$S.conf.disabled"
  if container_running; then
    local out
    if ! out=$(docker exec "$C" nginx -t -c "$B/nginx.conf" 2>&1) || ! docker exec "$C" nginx -c "$B/nginx.conf" -s reload >/dev/null 2>&1; then
      undo
      printf '%s\n' "$out" | sed 's/^/  /' >&2
      die "拿掉这个站点之后配置检查不通过（多半是你在 conf.d/ 里自己写的配置用到了它），已经放回去了"
    fi
  fi
  drop_backup
  log "站点「${S}」已停用（配置留着，点「安装」或「更新配置」就恢复）"
}

do_uninstall() {
  need_root
  if [ ! -d "$B/sites" ] && [ ! -f "$B/state/$S.conf.disabled" ]; then
    log "这台服务器上没有这里的 Nginx（${B} 不在）：没装过，或者已经卸载了"
    exit 0
  fi
  lock
  local root
  root=$(site_root)
  backup
  rm -f "$B/sites/$S.conf" "$B/state/$S.conf.disabled" "$B/site-extra/$S.inc" "$B/site-extra/$S.file.inc" "$B/auth/$S.htpasswd" "$B/state/$S.mounts"
  rm -rf "${B:?}/certs/$S" "${B:?}/.upload/$S" "${B:?}/.keepalived/$S"
  local left own
  left=$(find "$B/sites" -name '*.conf' 2>/dev/null | wc -l | tr -d ' ') || true
  own=$(find "$B/conf.d" -name '*.conf' 2>/dev/null | wc -l | tr -d ' ') || true
  if [ "$left" = 0 ] && [ "$own" = 0 ]; then
    if [ -f "$B/docker-compose.yml" ] && command -v docker >/dev/null 2>&1; then
      (cd "$B" && docker compose down -t 30 --remove-orphans) >/dev/null 2>&1 || { undo; die "移除 Nginx 容器失败（docker compose down），已经恢复原样"; }
    fi
    rm -f "$B/docker-compose.yml" "$B/nginx.conf" "$B/state/compose.applied"
    log "这台服务器上没有别的站点了，Nginx 容器已移除（镜像没有删）"
  else
    render_compose
    if container_exists; then
      if ! activate; then undo; die "删掉这个站点之后 Nginx 没能用上新配置，已经恢复原样"; fi
    fi
    log "这台服务器上还有 ${left} 个别的站点$([ "$own" -gt 0 ] && echo "、${own} 个你自己写的配置")，Nginx 照常运行"
  fi
  drop_backup
  if is_yes "${PURGE:-false}"; then
    if [ -z "${SITE_ROOT:-}" ]; then
      rm -rf "${B:?}/html/$S" "${B:?}/html/$S.prev"
      log "网站文件 ${root} 已删除"
    else
      log "网站目录 ${root} 是自己指定的，没有删"
    fi
  else
    if [ "$(site_mode)" != redirect ] && [ -d "$root" ]; then log "网站文件留着：${root}"; fi
  fi
  rmdir "$B/html" "$B/site-extra" "$B/certs" "$B/auth" "$B/sites" "$B/conf.d" "$B/.upload" "$B/.keepalived" 2>/dev/null || true
  # Nginx 也移除了、state 里只剩 .lock（有 flock 的机器）：一并收掉，卸载之后不留空壳
  if [ "$left" = 0 ] && [ "$own" = 0 ] && [ -z "$(ls -A "$B/state" 2>/dev/null | grep -vFx -e '.lock' -e 'compose.applied')" ]; then
    rm -f "$B/state/.lock" "$B/state/compose.applied"
    rmdir "$B/state" 2>/dev/null || true
  fi
  log "站点「${S}」已卸载"
}

extract_to() { # extract_to 压缩包 目录
  local f=$1 d=$2
  case "$f" in
    *.zip | *.ZIP)
      if command -v unzip >/dev/null 2>&1; then
        unzip -q -o "$f" -d "$d" || return 1
      elif command -v python3 >/dev/null 2>&1; then
        python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$f" "$d" || return 1
      else
        docker run --rm -v "$(dirname "$f"):/in:ro" -v "$d:/out" --entrypoint unzip "$IMG" -q -o "/in/$(basename "$f")" -d /out || return 1
      fi
      ;;
    *.tar.gz | *.tgz) tar -xzf "$f" -C "$d" --no-same-owner || return 1 ;;
    *.tar) tar -xf "$f" -C "$d" --no-same-owner || return 1 ;;
    *) echo "只认 .zip / .tar.gz / .tgz / .tar 的压缩包" >&2; return 1 ;;
  esac
}

# 发布之前先看一眼这个站点用不用得上网站文件（before 上传压缩包，跳转站点就不白传）
do_publish_check() {
  check_params
  if [ "$errs" -gt 0 ]; then echo "参数有 ${errs} 处问题" >&2; exit 1; fi
  local mode
  mode=$(site_mode)
  [ "$mode" != redirect ] || die "$(not_static_reason "$mode")"
  if [ "$mode" = proxy ]; then
    log "站点「${S}」是反向代理，也可以发布网站文件（放在 $(site_root)）：有文件的路径发文件，找不到的转给后端"
  else
    log "站点「${S}」是静态网站（$(site_root)），可以发布网站文件"
  fi
}

do_publish() {
  need_root
  local mode
  mode=$(site_mode)
  [ "$mode" != redirect ] || die "$(not_static_reason "$mode")"
  [ -n "${PACKAGE:-}" ] || die "没有选网站文件压缩包"
  case "$PACKAGE" in */* | .*) die "压缩包的文件名不对：${PACKAGE}" ;; esac
  local f="$B/.upload/$S/package/$PACKAGE" root new top
  [ -s "$f" ] || die "找不到传上来的压缩包 ${f}（上传那一步没有成功？）"
  root=$(site_root)
  mkdir -p "$(dirname "$root")"
  new="$root.qimen-new"
  rm -rf "$new"
  mkdir -p "$new"
  if ! extract_to "$f" "$new"; then rm -rf "$new"; die "解不开压缩包 ${PACKAGE}（文件坏了，或者不是它的后缀说的那种格式）"; fi
  # 压缩包里只有一个文件夹（dist/ 这种）：用那个文件夹里面的
  if [ "$(find "$new" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" = 1 ]; then
    top=$(find "$new" -mindepth 1 -maxdepth 1 -type d)
    if [ -n "$top" ]; then
      mv "$top" "$new.inner"
      rmdir "$new"
      mv "$new.inner" "$new"
    fi
  fi
  [ -n "$(ls -A "$new")" ] || { rm -rf "$new"; die "压缩包是空的"; }
  [ -f "$new/index.html" ] || [ -f "$new/index.htm" ] || warn "压缩包最上层没有 index.html，打开网站首页可能是 403 / 404"
  chown -R 0:0 "$new"
  chmod -R u=rwX,go=rX "$new"
  rm -rf "$root.prev"
  if [ -d "$root" ]; then mv "$root" "$root.prev"; fi
  mv "$new" "$root"
  if command -v getenforce >/dev/null 2>&1 && [ "$(getenforce 2>/dev/null)" = Enforcing ]; then chcon -R -t container_file_t "$root" 2>/dev/null || true; fi
  rm -rf "${B:?}/.upload/$S/package"
  log "网站文件已换成 ${PACKAGE} 里的（$(find "$root" -type f | wc -l | tr -d ' ') 个文件，放在 ${root}）。上一版在 ${root}.prev，可以「换回上一版」"
  if [ -n "${SITE_ROOT:-}" ] && ! grep -qxF "$root" "$B/state/$S.mounts" 2>/dev/null; then
    warn "这个网站目录还没有挂进 Nginx：先点「安装」或「更新配置」"
  fi
}

do_rollback_files() {
  need_root
  local root
  root=$(site_root)
  [ -d "$root.prev" ] || die "没有上一版（${root}.prev 不在）：只有发布过一次之后才能换回去"
  rm -rf "$root.qimen-swap"
  if [ -d "$root" ]; then mv "$root" "$root.qimen-swap"; fi
  mv "$root.prev" "$root"
  if [ -d "$root.qimen-swap" ]; then mv "$root.qimen-swap" "$root.prev"; fi
  log "网站文件已换回上一版（刚才那版现在是 ${root}.prev，可以再换回来）"
}

case "$ACTION" in
  validate) do_validate ;;
  check) do_check ;;
  apply) do_apply ;;
  vip-render) do_vip_render ;;
  reload) do_reload ;;
  status) do_status ;;
  publish-check) do_publish_check ;;
  publish) do_publish ;;
  rollback-files) do_rollback_files ;;
  restart) do_restart ;;
  disable) do_disable ;;
  uninstall) do_uninstall ;;
  *) die "agent.sh：不认识的动作「${ACTION}」" ;;
esac
