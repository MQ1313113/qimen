#!/usr/bin/env bash
# 离线测试 Nginx 部署包的节点脚本（src-tauri/packs/nginx/remote/agent.sh）：校验、生成站点配置、检查不过改回去、
# 生效（第一次建容器、之后重新加载）、证书 / HTTP/2 写法 / 访问密码、默认站点冲突、端口被占、停用、卸载、发布网站文件、VIP。
# docker 是假的、带状态（容器在不在、在不在跑、nginx -t 过不过）；「查不到容器」那一面和真的一样
# （标准输出一个空行、标准错误的报错、退出码 1）。openssl 用本机真的。不连任何主机，不往仓库里写东西。
# 证明不了真实的 Docker、Nginx 的行为——尤其是生成的配置 Nginx 认不认（节点上每次生效前都会先 nginx -t，不认就改回去）。
#
# 用法：/bin/bash cluster/tests/pack-nginx-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACKS="$ROOT/src-tauri/packs"
export PACK=${QIMEN_TEST_PACK:-"$PACKS/nginx"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-nginx-scripts.XXXXXX")
TMP=$(cd "$TMP" && pwd -P)
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
check() { local what=$1; shift; if "$@"; then ok "$what"; else bad "$what"; fi; }
# expect <说明> <期望退出码> <输出里要有的文字（可空）> <命令…>
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | tail -6 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | tail -6 | sed 's/^/        /'; return; fi
  ok "$what"
}
perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
has() { grep -qF -- "$2" "$1"; }
hasnt() { ! grep -qF -- "$2" "$1"; }

BIN="$TMP/bin"; mkdir -p "$BIN"
export STATE="$TMP/state" CALLS="$TMP/calls.log"
mkdir -p "$STATE"; : >"$CALLS"

# ---------------- 假命令 ----------------
cat >"$BIN/docker" <<'EOS'
#!/bin/bash
echo "docker $*" >>"$CALLS"
missing() { echo; echo "Error: No such object: $1" >&2; exit 1; }
case "$1" in
  inspect)
    [ -f "$STATE/container" ] || missing "${@: -1}"
    case "$3" in
      '{{.State.Running}}') cat "$STATE/running" ;;
      *working_dir*) cat "$STATE/workdir" ;;
      '{{.State.Pid}}') echo "${FAKE_PID:-4242}" ;;
      '{{.RestartCount}}') cat "$STATE/restarts" 2>/dev/null || echo 0 ;;
    esac
    exit 0 ;;
  image)
    [ -z "${FAKE_NO_IMAGE:-}" ] || [ -f "$STATE/pulled" ] || { echo "No such image" >&2; exit 1; }
    exit 0 ;;
  pull) [ -z "${FAKE_PULL_FAIL:-}" ] || { echo "pull access denied" >&2; exit 1; }; : >"$STATE/pulled"; exit 0 ;;
  run)
    shift
    mounts=""
    while [ $# -gt 0 ]; do
      case "$1" in --rm) shift ;; --network | --entrypoint) shift 2 ;; -v) mounts="$mounts $2"; shift 2 ;; *) break ;; esac
    done
    img=$1; shift
    echo "RUN image=$img mounts=[${mounts# }] args=[$*]" >>"$CALLS"
    case "$*" in
      -v) echo "nginx version: nginx/${FAKE_NGVER:-1.30.0}" >&2; exit 0 ;;
      *-t*)
        # 把这次要检查的配置留一份，测试里看「检查的就是新的那份」
        cp "${@: -1}" "$STATE/tested-nginx.conf" 2>/dev/null
        if [ -n "${FAKE_TEST_FAIL:-}" ]; then echo "nginx: [emerg] unknown directive \"bogus\" in /x/sites/site.conf:12" >&2; echo "nginx: configuration file test failed" >&2; exit 1; fi
        [ -z "${FAKE_TEST_WARN:-}" ] || echo "nginx: [warn] conflicting server name \"a.com\" on 0.0.0.0:80, ignored" >&2
        echo "nginx: configuration file test is successful" >&2; exit 0 ;;
    esac
    exit 0 ;;
  compose)
    case "$*" in
      *down*) rm -f "$STATE/container"; echo "COMPOSE down" >>"$CALLS"; exit 0 ;;
      *"up -d"*)
        [ -z "${FAKE_UP_FAIL:-}" ] || { echo "compose 失败" >&2; exit 1; }
        : >"$STATE/container"; pwd >"$STATE/workdir"
        if [ -n "${FAKE_CRASH:-}" ]; then echo false >"$STATE/running"; else echo true >"$STATE/running"; fi
        cp docker-compose.yml "$STATE/compose-at-up"
        echo "COMPOSE up" >>"$CALLS"; exit 0 ;;
    esac
    exit 0 ;;
  exec)
    [ -f "$STATE/container" ] || missing qimen-nginx
    case "$*" in
      *" -t "*) [ -z "${FAKE_EXEC_TEST_FAIL:-}" ] || { echo "nginx: [emerg] bad thing in /x/conf.d/mine.conf:3" >&2; exit 1; }; echo "nginx: configuration file test is successful" >&2; exit 0 ;;
      *"-s reload"*) echo "RELOAD" >>"$CALLS"; exit 0 ;;
      *" -v"*) echo "nginx version: nginx/1.30.0" >&2; exit 0 ;;
    esac
    exit 0 ;;
  rm) rm -f "$STATE/container"; echo "RM" >>"$CALLS"; exit 0 ;;
  logs) printf '%s\n' "${FAKE_LOGS:-}"; exit 0 ;;
  ps)
    names() { [ -f "$STATE/container" ] && echo qimen-nginx; local n; for n in ${FAKE_PS_NAMES:-}; do echo "$n"; done; }
    case "$*" in
      *'{{.ID}} {{.Names}}'*) names | while IFS= read -r n; do echo "${FAKE_CONTAINER_ID:-1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef} $n"; done; exit 0 ;;
      *'{{.Names}} {{.Ports}}'*) printf '%s\n' "${FAKE_PS_PORTS:-}"; exit 0 ;;
      *'{{.Names}}'*) names; exit 0 ;;
      *) [ -f "$STATE/container" ] && echo "  qimen-nginx：Up 3 minutes（nginx:1.30-alpine）"; exit 0 ;;
    esac ;;
  stats) echo "  内存：12MiB / 512MiB（2.3%）"; exit 0 ;;
  --version) echo "Docker version 29.7.2, build x"; exit 0 ;;
esac
exit 0
EOS
cat >"$BIN/ss" <<'EOS'
#!/bin/bash
echo "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process"
[ -z "${FAKE_SS:-}" ] || printf '%s\n' "$FAKE_SS"
EOS
cat >"$BIN/curl" <<'EOS'
#!/bin/bash
echo "curl $*" >>"$CALLS"
printf '%s' "${FAKE_CURL:-200}"
EOS
cat >"$BIN/systemctl" <<'EOS'
#!/bin/bash
case "$*" in "is-active --quiet nginx") [ -n "${FAKE_HOST_NGINX:-}" ] ;; *) exit 3 ;; esac
EOS
cat >"$BIN/chown" <<'EOS'
#!/bin/bash
echo "chown $*" >>"$CALLS"
EOS
chmod +x "$BIN"/*
export PATH="$BIN:$PATH"

export B="$TMP/opt/qimen-nginx"
UP="$B/.upload/site"
# 每个用例从干净的状态开始
fresh() {
  rm -rf "$TMP/opt" "$STATE"; mkdir -p "$STATE"; : >"$CALLS"
  unset FAKE_TEST_FAIL FAKE_TEST_WARN FAKE_CRASH FAKE_UP_FAIL FAKE_NO_IMAGE FAKE_PULL_FAIL FAKE_SS FAKE_CURL FAKE_NGVER FAKE_EXEC_TEST_FAIL FAKE_HOST_NGINX FAKE_PID FAKE_PS_NAMES FAKE_PS_PORTS FAKE_CONTAINER_ID
}
# 跑节点脚本：带上一组默认参数，后面的「变量=值」覆盖它们
agent() {
  local act=$1; shift
  env QIMEN_ALLOW_NONROOT=1 QIMEN_WAIT_SECS=0 QIMEN_NODE_HOST=10.0.0.11 QIMEN_NODES="10.0.0.11 22 web" QIMEN_NODE_ROLES=web \
    SITE_NAME=site BACKENDS="10.0.0.21:8080" LB_METHOD=round_robin HTTP_PORT=80 HTTPS_PORT=443 BASE_DIR="$B" \
    NGINX_IMAGE=nginx:1.30-alpine MEM_LIMIT_MB=512 WORKER_CONNECTIONS=10240 TZ_NAME=Asia/Shanghai MAX_FAILS=3 FAIL_TIMEOUT=30 \
    PROXY_TIMEOUT=60 MAX_BODY_MB=100 GZIP=true WEBSOCKET=true PASS_HOST=true FORCE_HTTPS=true HTTP2=true \
    TLS_PROTOCOLS="TLSv1.2 TLSv1.3" AUTH_PASSWORD=Secret123 RATE_LIMIT=0 \
    "$@" bash "$PACK/remote/agent.sh" "$act" </dev/null
}
SITE="$B/sites/site.conf"

# 测试证书（带域名 a.example.com、*.b.example.com）
mkdir -p "$TMP/cert"
cat >"$TMP/cert/req.cnf" <<'EOF'
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = a.example.com
[ext]
subjectAltName = DNS:a.example.com, DNS:*.b.example.com
EOF
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -keyout "$TMP/cert/key.pem" -out "$TMP/cert/cert.pem" -config "$TMP/cert/req.cnf" >/dev/null 2>&1 || { echo "本机 openssl 签不出测试证书" >&2; exit 1; }
put_certs() {
  mkdir -p "$UP/cert" "$UP/key"
  cp "$TMP/cert/cert.pem" "$UP/cert/fullchain.pem"
  cp "$TMP/cert/key.pem" "$UP/key/privkey.pem"
}

echo "== 和别的包共用的脚本一字不差 =="
cmp -s "$PACKS/clickhouse/remote/pull.sh" "$PACK/remote/pull.sh" && ok "pull.sh 和 ClickHouse 包里的相同" || bad "pull.sh 和 ClickHouse 包里的不一样（要一起改）"
cmp -s "$PACKS/rabbitmq/remote/vip.sh" "$PACK/remote/vip.sh" && ok "vip.sh 和 RabbitMQ 包里的相同" || bad "vip.sh 和 RabbitMQ 包里的不一样（要一起改）"
cmp -s "$PACKS/rabbitmq/remote/certs.sh" "$PACK/remote/certs.sh" && ok "certs.sh 和 RabbitMQ 包里的相同" || bad "certs.sh 和 RabbitMQ 包里的不一样（要一起改）"
body() { sed -n '/^while \[ \$# -gt 0 \]/,$p' "$1"; }
[ "$(body "$PACKS/rabbitmq/remote/node-prepare.sh")" = "$(body "$PACK/remote/node-prepare.sh")" ] && ok "node-prepare.sh 除了开头算端口那一段，和 RabbitMQ 包里的相同" || bad "node-prepare.sh 的主体和 RabbitMQ 包里的不一样"
ports_of() { ( eval "$(awk '/^PRODUCT=""/{f=1} /^while \[ \$# -gt 0 \]/{exit} f' "$PACK/remote/node-prepare.sh")"; echo "[$PORTS] ka=$KEEPALIVED" ); }
[ "$(HTTP_PORT=8080 TLS_CERT= VIP= ports_of)" = "[8080 ] ka=0" ] && ok "放行端口：只有 HTTP 端口" || bad "放行端口不对：$(HTTP_PORT=8080 TLS_CERT= VIP= ports_of)"
[ "$(HTTP_PORT=80 HTTPS_PORT=8443 TLS_CERT=x.pem VIP=10.0.0.100 ports_of)" = "[80 8443 ] ka=1" ] && ok "放行端口：选了证书加 HTTPS 端口；填了 VIP 装 keepalived" || bad "放行端口不对：$(HTTP_PORT=80 HTTPS_PORT=8443 TLS_CERT=x.pem VIP=10.0.0.100 ports_of)"

echo "== 校验参数 =="
fresh
expect "只填后端地址、接口路径留空：整个网站反向代理" 0 "反向代理到 1 台后端" agent validate
expect "后端地址 + 接口路径：静态网站，接口转给后端" 0 "静态网站" agent validate API_PATH=/api
expect "后端地址 + 接口路径：说清接口转给几台" 0 "/api/ 转给 2 台后端" agent validate API_PATH=/api BACKENDS="10.0.0.21:8080
10.0.0.22:8080"
expect "后端地址留空：静态网站" 0 "静态网站" agent validate BACKENDS=""
expect "接口路径写 /：拒绝（整个网站转给后端应该把接口路径留空）" 1 "不能只写 /" agent validate API_PATH=/
expect "接口路径里连着两个 /：拒绝" 1 "不能连着写两个 /" agent validate API_PATH=/a//b
expect "只有注释、没有真的后端：当作静态网站" 0 "静态网站" agent validate BACKENDS="# 还没填"
expect "后端地址带路径：拒绝并说清" 1 "不能带路径" agent validate BACKENDS="10.0.0.21:8080/api"
expect "后端端口超范围" 1 "1～65535" agent validate BACKENDS="10.0.0.21:99999"
expect "后端后面跟了不认识的词" 1 "不认识" agent validate BACKENDS="10.0.0.21:8080 fast"
expect "ip_hash 不能带备用后端" 1 "不能有备用" agent validate LB_METHOD=ip_hash BACKENDS="10.0.0.21:8080
10.0.0.22:8080 backup"
expect "后端写成 http://…/ 也认（去掉协议）" 0 "反向代理到 2 台后端" agent validate BACKENDS="http://10.0.0.21:8080/
# 注释行
backend.internal:9000 3"
expect "后端地址填成这台服务器自己的 HTTP 端口：拒绝（转发给自己会死循环）" 1 "转发给自己" agent validate BACKENDS="10.0.0.11:80"
expect "后端地址填 localhost 的 HTTP 端口：拒绝" 1 "转发给自己" agent validate BACKENDS="localhost:80"
expect "后端地址填 127.0.0.1 的 HTTP 端口：拒绝" 1 "转发给自己" agent validate BACKENDS="http://127.0.0.1:80/"
expect "后端地址填 [::1] 的 HTTP 端口：拒绝" 1 "转发给自己" agent validate BACKENDS="[::1]:80"
expect "后端地址没写端口（默认 80）指向自己：拒绝" 1 "转发给自己" agent validate BACKENDS="10.0.0.11"
expect "后端地址填同一集群另一台节点的 80 端口：也拒绝" 1 "转发给自己" agent validate QIMEN_NODES="10.0.0.11 22 web
10.0.0.12 22 web" BACKENDS="10.0.0.12:80"
expect "后端地址是自己的地址、别的端口：可以" 0 "反向代理到 1 台后端" agent validate BACKENDS="10.0.0.11:8080"
expect "后端地址是别的机器的 80 端口：可以" 0 "反向代理到 1 台后端" agent validate BACKENDS="10.0.0.21:80"
expect "后端地址指向自己的 443，但没开 HTTPS：可以" 0 "反向代理到 1 台后端" agent validate BACKENDS="10.0.0.11:443"
expect "后端地址指向自己的 HTTPS 端口（开了 HTTPS）：拒绝" 1 "转发给自己" agent validate TLS_CERT=a.pem TLS_KEY=b.pem BACKENDS="10.0.0.11:443"
expect "本机探测回 400：提醒里说清原因" 0 "回的是 400" agent apply FAKE_CURL=400
expect "选了证书没选私钥" 1 "要一起选" agent validate TLS_CERT=a.pem
expect "HTTP 和 HTTPS 同一个端口" 1 "不能用同一个端口" agent validate TLS_CERT=a.pem TLS_KEY=b.pem HTTPS_PORT=80
expect "域名里有分号：拒绝（会把配置截断）" 1 "不能放进 Nginx 配置" agent validate SERVER_NAMES="a.com;b"
expect "跳转（清空了后端）：可以" 0 "跳转到 https://new.example.com" agent validate BACKENDS="" REDIRECT_URL="https://new.example.com"
expect "跳转和后端地址一起填：拒绝" 1 "不能再填「后端地址」" agent validate REDIRECT_URL="https://new.example.com"
expect "跳转和接口路径一起填：拒绝" 1 "不能再填「接口路径」" agent validate BACKENDS="" API_PATH=/api REDIRECT_URL="https://new.example.com"
expect "跳转和网站目录一起填：拒绝" 1 "用不上「网站目录」" agent validate BACKENDS="" SITE_ROOT="$B/www" REDIRECT_URL="https://new.example.com"
expect "静态网站的目录是系统目录：拒绝" 1 "网站目录" agent validate SITE_ROOT=/etc/nginx
expect "填了接口路径却没写后端" 1 "接口转给谁" agent validate API_PATH=/api BACKENDS=""
expect "VIP 只有一台：拒绝" 1 "至少要两台" agent validate VIP=10.0.0.100 VIP_IFACE=eth0
expect "VIP 没填网卡" 1 "VIP 网卡" agent validate VIP=10.0.0.100 QIMEN_NODES="10.0.0.11 22 web
10.0.0.12 22 web"
expect "部署目录太浅：拒绝" 1 "部署目录" agent validate BASE_DIR=/opt

echo "== 第一次安装：反向代理 + 负载均衡 =="
fresh
expect "生效" 0 "站点「site」已生效" agent apply SERVER_NAMES="a.example.com www.a.example.com" LB_METHOD=least_conn BACKENDS="10.0.0.21:8080 3
10.0.0.22:8080
10.0.0.23:8080 backup"
check "站点配置生成了" test -f "$SITE"
check "upstream 里三台：权重、失败几次暂停、备用" bash -c "grep -q 'server 10.0.0.21:8080 weight=3 max_fails=3 fail_timeout=30s;' '$SITE' && grep -q 'server 10.0.0.22:8080 max_fails=3 fail_timeout=30s;' '$SITE' && grep -q 'server 10.0.0.23:8080 max_fails=3 fail_timeout=30s backup;' '$SITE'"
check "分配方式：最少连接" has "$SITE" "least_conn;"
check "域名" has "$SITE" "server_name a.example.com www.a.example.com;"
check "转发到 upstream，带真实 IP 和协议" bash -c "grep -q 'proxy_pass http://qimen_site;' '$SITE' && grep -q 'X-Real-IP' '$SITE' && grep -q 'X-Forwarded-Proto' '$SITE'"
check "WebSocket" has "$SITE" 'proxy_set_header Connection $qimen_connection;'
check "主配置 include 站点和用户自己的 conf.d" bash -c "grep -q 'include $B/sites/\*.conf;' '$B/nginx.conf' && grep -q 'include $B/conf.d/\*.conf;' '$B/nginx.conf'"
check "检查的是新生成的那份主配置" cmp -s "$STATE/tested-nginx.conf" "$B/nginx.conf"
check "第一次：按 compose 建容器" grep -q "COMPOSE up" "$CALLS"
check "compose：host 网络、部署目录只读挂进去、内存上限" bash -c "grep -q 'network_mode: host' '$B/docker-compose.yml' && grep -q -- '- $B:$B:ro,z' '$B/docker-compose.yml' && grep -q 'mem_limit: 512m' '$B/docker-compose.yml'"
check "容器名固定 qimen-nginx" has "$B/docker-compose.yml" "container_name: qimen-nginx"
check "本机访问了一下站点（带域名）" grep -q -- "--resolve a.example.com:80:127.0.0.1" "$CALLS"
check "用户自己的配置目录建好了" test -d "$B/conf.d"
check "上传的临时目录收掉了" test ! -e "$UP/cert"
: >"$CALLS"
expect "再点一次：配置检查过了就重新加载" 0 "已重新加载" agent apply SERVER_NAMES="a.example.com" BACKENDS="10.0.0.21:8080"
check "没有重建容器" bash -c "! grep -q 'COMPOSE up' '$CALLS' && grep -q RELOAD '$CALLS'"
check "权重是 1 的不写 weight" bash -c "grep -q 'server 10.0.0.21:8080 max_fails' '$SITE' && ! grep -q 'weight=' '$SITE'"
: >"$CALLS"
expect "换了内存上限：compose 变了，重建容器" 0 "重建容器" agent apply BACKENDS="10.0.0.21:8080" MEM_LIMIT_MB=0
check "重建了" grep -q "COMPOSE up" "$CALLS"
check "不限内存时不写 mem_limit" hasnt "$B/docker-compose.yml" "mem_limit"

echo "== 检查不过：原样改回去 =="
cp "$SITE" "$TMP/site-before"; cp "$B/nginx.conf" "$TMP/main-before"
: >"$CALLS"
expect "nginx -t 不过：报原话、说改回去了" 1 "已经改回去了" env FAKE_TEST_FAIL=1 bash -c "$(declare -f agent); agent apply BACKENDS='10.0.0.99:8080' EXTRA_CONF='bogus on;'"
check "站点配置是原来的" cmp -s "$SITE" "$TMP/site-before"
check "主配置是原来的" cmp -s "$B/nginx.conf" "$TMP/main-before"
check "追加的配置也撤掉了" test ! -e "$B/site-extra/site.inc"
check "没有重新加载、没有重建" bash -c "! grep -q RELOAD '$CALLS' && ! grep -q 'COMPOSE up' '$CALLS'"
check "备份目录收掉了" bash -c "[ -z \"\$(ls -A '$B/state' | grep backup)\" ]"
expect "Nginx 的提醒（同一个域名配在两个站点）原样说出来" 0 "conflicting server name" env FAKE_TEST_WARN=1 bash -c "$(declare -f agent); agent apply"

echo "== 第一次装、容器起不来：不留一个反复重启的容器 =="
fresh
expect "容器起来就退出：报错并改回去" 1 "已经改回原来的配置" env FAKE_CRASH=1 FAKE_LOGS='nginx: [emerg] bind() to 0.0.0.0:80 failed (98: Address in use)' bash -c "$(declare -f agent); agent apply"
check "容器删掉了" test ! -f "$STATE/container"
check "原来没有的文件都不留" bash -c "[ ! -e '$SITE' ] && [ ! -e '$B/docker-compose.yml' ] && [ ! -e '$B/nginx.conf' ]"

echo "== 镜像 =="
fresh
expect "本机没有镜像：拉" 0 "已生效" env FAKE_NO_IMAGE=1 bash -c "$(declare -f agent); agent apply"
check "拉的是参数里的镜像" grep -q "docker pull -q nginx:1.30-alpine" "$CALLS"
fresh
expect "拉不到：说清两条出路" 1 "离线镜像包" env FAKE_NO_IMAGE=1 FAKE_PULL_FAIL=1 bash -c "$(declare -f agent); agent apply"
check "拉不到时什么都没写" test ! -e "$SITE"

echo "== HTTPS =="
fresh; put_certs
expect "开 HTTPS" 0 "已生效" agent apply TLS_CERT=fullchain.pem TLS_KEY=privkey.pem SERVER_NAMES="a.example.com x.b.example.com"
check "证书放好了，私钥 600" bash -c "[ -f '$B/certs/site/fullchain.pem' ] && [ \"\$(stat -f %Lp '$B/certs/site/privkey.pem' 2>/dev/null || stat -c %a '$B/certs/site/privkey.pem')\" = 600 ]"
check "HTTP 跳到 HTTPS" has "$SITE" 'return 301 https://$host$request_uri;'
check "443 ssl，新版本的 HTTP/2 写法" bash -c "grep -q '    listen 443 ssl;' '$SITE' && grep -q 'http2 on;' '$SITE'"
check "TLS 版本" has "$SITE" "ssl_protocols TLSv1.2 TLSv1.3;"
check "默认不开 HSTS" hasnt "$SITE" "Strict-Transport-Security"
check "本机访问走 HTTPS" grep -q "https://a.example.com:443/" "$CALLS"
put_certs
expect "域名不在证书里：提醒" 0 "证书里没有这些域名：c.example.com" agent apply TLS_CERT=fullchain.pem TLS_KEY=privkey.pem SERVER_NAMES="a.example.com c.example.com"
put_certs
out=$(agent apply TLS_CERT=fullchain.pem TLS_KEY=privkey.pem SERVER_NAMES="x.b.example.com" 2>&1)
printf '%s' "$out" | grep -q "证书里没有" && bad "通配符证书覆盖的域名被说成不在证书里" || ok "通配符 *.b.example.com 覆盖 x.b.example.com"
put_certs
out=$(agent apply TLS_CERT=fullchain.pem TLS_KEY=privkey.pem SERVER_NAMES="y.x.b.example.com" 2>&1)
printf '%s' "$out" | grep -q "证书里没有这些域名：y.x.b.example.com" && ok "通配符只管一层" || bad "通配符被当成管多层"
fresh; put_certs
expect "老版本 Nginx：HTTP/2 写在 listen 后面" 0 "已生效" env FAKE_NGVER=1.24.0 bash -c "$(declare -f agent); agent apply TLS_CERT=fullchain.pem TLS_KEY=privkey.pem HTTPS_PORT=8443 FORCE_HTTPS=false HSTS=true"
check "listen 8443 ssl http2" has "$SITE" "listen 8443 ssl http2;"
check "没有 http2 on" hasnt "$SITE" "http2 on;"
check "不跳转：同一个 server 里两个端口" bash -c "[ \"\$(grep -c '^server {' '$SITE')\" = 1 ] && grep -q '    listen 80;' '$SITE'"
check "HSTS" has "$SITE" "Strict-Transport-Security"
put_certs
expect "HTTPS 不是 443：跳转带上端口" 0 "已生效" agent apply TLS_CERT=fullchain.pem TLS_KEY=privkey.pem HTTPS_PORT=8443
check "跳到 :8443" has "$SITE" 'https://$host:8443$request_uri'
expect "去掉证书：HTTPS 关掉、证书删掉" 0 "已生效" agent apply
check "证书目录删了" test ! -e "$B/certs/site"
check "不再 listen ssl" hasnt "$SITE" "ssl"

echo "== 静态网站 / 跳转 =="
fresh
expect "静态网站（单页应用）+ 接口转发（去掉前缀）" 0 "已生效" agent apply SPA=true API_PATH=/api API_STRIP=true BACKENDS="10.0.0.21:8080"
check "接口转发时也有 upstream（同样负载均衡）" bash -c "grep -q 'upstream qimen_site {' '$SITE' && grep -q 'server 10.0.0.21:8080 max_fails' '$SITE'"
check "访问日志 / 静态文件：根目录还是网站目录" has "$SITE" "root $B/html/site;"
check "默认网站目录 + 占位页" bash -c "grep -q 'root $B/html/site;' '$SITE' && [ -f '$B/html/site/index.html' ]"
check "单页应用：找不到的都给 index.html" has "$SITE" 'try_files $uri $uri/ /index.html;'
check "/api/ 转给后端、去掉前缀" bash -c "grep -q 'location /api/ {' '$SITE' && grep -q 'proxy_pass http://qimen_site/;' '$SITE'"
fresh; mkdir -p "$TMP/www/shop"; echo hi >"$TMP/www/shop/index.html"
expect "只填网站目录、不填后端：纯静态网站" 0 "已生效" agent apply SITE_ROOT="$TMP/www/shop" BACKENDS=""
check "compose 里挂了它（只读）" grep -q -- "- $TMP/www/shop:$TMP/www/shop:ro,z" "$B/docker-compose.yml"
check "纯静态网站没有 upstream" hasnt "$SITE" "upstream"
check "nginx -t 的临时容器也挂了它" grep -q "mounts=\[.*$TMP/www/shop:$TMP/www/shop:ro,z" "$CALLS"
check "原来的网页没被占位页盖掉" bash -c "[ \"\$(cat '$TMP/www/shop/index.html')\" = hi ]"
check "不是单页应用：=404" has "$SITE" 'try_files $uri $uri/ =404;'
expect "改成反向代理：不再挂那个目录" 0 "重建容器" agent apply
check "compose 里没有它了" hasnt "$B/docker-compose.yml" "$TMP/www/shop"
expect "跳转（保留路径、临时）" 0 "已生效" agent apply BACKENDS="" REDIRECT_URL="https://new.example.com/" REDIRECT_PERMANENT=false
check "return 302 带路径" has "$SITE" 'return 302 https://new.example.com$request_uri;'
check "跳转站点不生成 upstream" hasnt "$SITE" "upstream"

echo "== 访问控制 / 其它 =="
fresh
expect "白名单、黑名单、访问密码、限流、上传上限、追加配置" 0 "已生效" agent apply ALLOW_IPS="10.0.0.0/8 192.168.1.20" DENY_IPS="10.0.0.66" AUTH_USER=boss RATE_LIMIT=20 MAX_BODY_MB=0 EXTRA_CONF="add_header X-Frame-Options SAMEORIGIN;"
check "先拒黑名单、再放白名单、其余拒绝" bash -c "awk '/deny 10.0.0.66;/{a=NR} /allow 10.0.0.0\/8;/{b=NR} /deny all;/{c=NR} END{exit !(a && b && c && a < b && b < c)}' '$SITE'"
check "限流：每秒 20、突发 40" bash -c "grep -q 'rate=20r/s;' '$SITE' && grep -q 'burst=40 nodelay;' '$SITE'"
check "上传不限：client_max_body_size 0" has "$SITE" "client_max_body_size 0;"
check "追加的配置 include 进站点" bash -c "grep -q 'include $B/site-extra/site.inc;' '$SITE' && grep -q 'X-Frame-Options' '$B/site-extra/site.inc'"
H="$B/auth/site.htpasswd"
check "访问密码文件 640" bash -c "[ \"\$(stat -f %Lp '$H' 2>/dev/null || stat -c %a '$H')\" = 640 ]"
# {SSHA}：base64(sha1(密码 + 盐) + 盐)，用同一个盐重算一遍对得上
v=$(sed 's/^boss:{SSHA}//' "$H"); printf '%s' "$v" | openssl base64 -d -A >"$TMP/ssha"
tail -c 8 "$TMP/ssha" >"$TMP/salt"; head -c 20 "$TMP/ssha" >"$TMP/digest"
{ printf '%s' Secret123; cat "$TMP/salt"; } | openssl dgst -sha1 -binary >"$TMP/digest2"
cmp -s "$TMP/digest" "$TMP/digest2" && ok "访问密码按 {SSHA} 存，算得对" || bad "访问密码的哈希不对"
hasnt "$H" "Secret123" && ok "文件里没有明文密码" || bad "文件里有明文密码"
grep -q "Secret123" "$CALLS" && bad "密码出现在命令行上" || ok "密码没有上任何命令行"
expect "去掉账号：密码文件删掉" 0 "已生效" agent apply
check "删了" test ! -e "$H"

echo "== 一台服务器上几个站点 =="
fresh
expect "站点 a：默认站点" 0 "已生效" agent apply SITE_NAME=a DEFAULT_SITE=true
expect "站点 b 也要当 80 的默认站点：拒绝" 1 "已经是端口 80 的默认站点" agent apply SITE_NAME=b DEFAULT_SITE=true
check "b 没有留下文件" test ! -e "$B/sites/b.conf"
expect "站点 b 不当默认：可以" 0 "已生效" agent apply SITE_NAME=b
check "两个站点各一个文件" bash -c "[ -f '$B/sites/a.conf' ] && [ -f '$B/sites/b.conf' ]"
check "upstream 名字按站点分开" bash -c "grep -q 'upstream qimen_a' '$B/sites/a.conf' && grep -q 'upstream qimen_b' '$B/sites/b.conf'"
expect "部署目录填得不一样：拒绝并说该填哪个" 1 "「部署目录」要填 $B" agent check SITE_NAME=c BASE_DIR="$TMP/opt/other-nginx"

echo "== 端口被别的程序占着 =="
fresh
expect "80 被别的进程占着：检查不过、说是谁" 1 "端口 80 已经被别的程序占着（httpd）" env FAKE_SS='LISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:(("httpd",pid=777,fd=4))' bash -c "$(declare -f agent); agent check"
expect "不在 Docker 里的 Nginx 占着：说怎么办" 1 "systemctl disable --now nginx" env FAKE_HOST_NGINX=1 FAKE_SS='LISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:(("nginx",pid=777,fd=4))' bash -c "$(declare -f agent); agent check"
expect "安装时也拦：什么都不改" 1 "没有改动任何东西" env FAKE_SS='LISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:(("httpd",pid=777,fd=4))' bash -c "$(declare -f agent); agent apply"
check "没写任何站点文件" test ! -e "$SITE"
agent apply >/dev/null 2>&1
expect "占着的是我们自己的 Nginx：可以" 0 "检查通过" env FAKE_PID=4242 FAKE_SS='LISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:(("nginx",pid=4242,fd=6))' bash -c "$(declare -f agent); agent check"
expect "8080 上的不算 80" 0 "检查通过" env FAKE_SS='LISTEN 0 511 0.0.0.0:8080 0.0.0.0:* users:(("java",pid=9,fd=6))' bash -c "$(declare -f agent); agent check"

echo "== 目标机器可能不是新机器 =="
fresh; mkdir -p "$B"; echo x >"$B/other.txt"
expect "部署目录里有别的东西、又没有这套部署的痕迹：检查不过并列出来" 1 "部署目录 $B 里已经有别的东西（other.txt），不是这套部署放的" agent check
check "安装也拦：什么都不改" bash -c "[ ! -e '$B/sites' ]"
echo x >"$B/nginx.conf"
expect "部署目录里有这套部署的配置（之前装过）：放行" 0 "检查通过" agent check
fresh; mkdir -p "$B/state"; echo x >"$B/other.txt"
expect "卸载后剩下的 state 加上别人的文件：只把别人的列出来（state 不算）" 1 "部署目录 $B 里已经有别的东西（other.txt），不是这套部署放的" agent check
fresh; mkdir -p "$B/state"; echo x >"$B/state/.lock"
expect "只有卸载后剩下的 state（这套部署自己的）：放行" 0 "检查通过" agent check
fresh; mkdir -p "$B/html/old-site"; echo x >"$B/html/old-site/index.html"
expect "只有没勾删除留下的 html/<站点>：放行" 0 "检查通过" agent check
fresh
expect "别的容器占着端口（docker-proxy 映射的）：说出是哪个容器" 1 "端口 80 已经被别的程序占着（容器 other-web）" env FAKE_SS='LISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:(("docker-proxy",pid=777,fd=4))' FAKE_PS_PORTS='other-web 0.0.0.0:80->80/tcp' bash -c "$(declare -f agent); agent check"
expect "机器上还有别的容器在跑：只提醒" 0 "这台服务器上还有别的容器在运行：other-web（不影响安装，只是提醒）" env FAKE_PS_NAMES=other-web bash -c "$(declare -f agent); agent check"

echo "== 重新加载（手动改过配置之后） =="
fresh; agent apply >/dev/null 2>&1; : >"$CALLS"
expect "检查过了才重新加载" 0 "已重新加载" agent reload
check "重新加载了" grep -q RELOAD "$CALLS"
: >"$CALLS"
expect "检查不过：不重新加载，原话报出来" 1 "conf.d/mine.conf" env FAKE_EXEC_TEST_FAIL=1 bash -c "$(declare -f agent); agent reload"
check "没有重新加载" bash -c "! grep -q RELOAD '$CALLS'"

echo "== 状态 =="
fresh; put_certs; agent apply TLS_CERT=fullchain.pem TLS_KEY=privkey.pem >/dev/null 2>&1
expect "列出站点、证书到期天数" 0 "证书还有" agent status
expect "证书快到期要提醒（30 天以内）" 0 "该换了" agent status

echo "== 停用 / 卸载 =="
fresh; agent apply SITE_NAME=a >/dev/null 2>&1; agent apply SITE_NAME=b BACKENDS="" >/dev/null 2>&1; : >"$CALLS"
expect "停用 a" 0 "已停用" agent disable SITE_NAME=a
check "a 的配置挪开了、b 还在" bash -c "[ ! -e '$B/sites/a.conf' ] && [ -f '$B/state/a.conf.disabled' ] && [ -f '$B/sites/b.conf' ]"
check "重新加载了" grep -q RELOAD "$CALLS"
expect "再安装就恢复" 0 "已生效" agent apply SITE_NAME=a
check "恢复了" bash -c "[ -f '$B/sites/a.conf' ] && [ ! -e '$B/state/a.conf.disabled' ]"
expect "停用时配置检查不过（conf.d 里用到了它）：放回去" 1 "已经放回去了" env FAKE_EXEC_TEST_FAIL=1 bash -c "$(declare -f agent); agent disable SITE_NAME=a"
check "a 还在" test -f "$B/sites/a.conf"
expect "卸载 a：b 还在，Nginx 照常" 0 "还有 1 个别的站点" agent uninstall SITE_NAME=a
check "a 的东西都没了" bash -c "[ ! -e '$B/sites/a.conf' ] && [ -f '$STATE/container' ]"
echo "<p>b</p>" >"$B/html/b/index.html"
expect "卸载 b（不删网站文件）：最后一个，Nginx 容器一起移除" 0 "Nginx 容器已移除" agent uninstall SITE_NAME=b BACKENDS=""
check "容器没了" test ! -f "$STATE/container"
check "网站文件留着" test -f "$B/html/b/index.html"
expect "卸载之后再检查（准备重新安装）：通过，不会被自己的残留拦住" 0 "检查通过" agent check
check "state 收掉了（不留空壳）" test ! -e "$B/state"
expect "再卸载一次：不报错" 0 "" agent uninstall SITE_NAME=b
fresh; agent apply >/dev/null 2>&1
expect "反向代理站点：卸载（勾了删除）" 0 "已卸载" agent uninstall PURGE=true
check "卸载后部署目录里什么都不剩（state 也收掉了）" bash -c "[ -z \"\$(ls -A '$B')\" ]"
expect "卸载后再安装：检查通过" 0 "检查通过" agent check
expect "卸载后再安装：装得上" 0 "已生效" agent apply
mkdir -p "$TMP/flockbin"; printf '#!/bin/bash\nexit 0\n' >"$TMP/flockbin/flock"; chmod +x "$TMP/flockbin/flock"
fresh; env PATH="$TMP/flockbin:$PATH" bash -c "$(declare -f agent); agent apply PURGE=true" >/dev/null 2>&1
check "有 flock 的机器：装完留下 state/.lock" test -f "$B/state/.lock"
expect "有 flock 的机器：卸载最后一个站点，state 连同 .lock 一起收掉" 0 "已卸载" env PATH="$TMP/flockbin:$PATH" bash -c "$(declare -f agent); agent uninstall PURGE=true"
check "state 没了" test ! -e "$B/state"
expect "有 flock 的机器：卸载后再检查也通过" 0 "检查通过" env PATH="$TMP/flockbin:$PATH" bash -c "$(declare -f agent); agent check"
fresh; agent apply BACKENDS="" >/dev/null 2>&1; mkdir -p "$B/conf.d"; echo "server { listen 81; }" >"$B/conf.d/mine.conf"
expect "最后一个站点，但 conf.d 里有自己写的配置：Nginx 留着" 0 "你自己写的配置" agent uninstall BACKENDS="" PURGE=true
check "容器还在" test -f "$STATE/container"
check "勾了删除：默认网站目录删了" test ! -e "$B/html/site"
check "自己写的配置没动" test -f "$B/conf.d/mine.conf"
fresh; mkdir -p "$TMP/www/keep"; echo x >"$TMP/www/keep/index.html"; agent apply SITE_ROOT="$TMP/www/keep" BACKENDS="" >/dev/null 2>&1
expect "自己指定的网站目录：勾了删除也不删" 0 "是自己指定的，没有删" agent uninstall SITE_ROOT="$TMP/www/keep" BACKENDS="" PURGE=true
check "还在" test -f "$TMP/www/keep/index.html"

echo "== 发布网站文件 / 换回上一版 =="
fresh; agent apply BACKENDS="" >/dev/null 2>&1
mkdir -p "$TMP/pkg/dist/assets" "$UP/package"; echo v1 >"$TMP/pkg/dist/index.html"; echo js >"$TMP/pkg/dist/assets/app.js"
(cd "$TMP/pkg" && zip -qr "$UP/package/web.zip" dist)
expect "发布前检查：静态网站，可以发布" 0 "可以发布网站文件" agent publish-check BACKENDS=""
expect "发布 zip（里面是一个 dist 文件夹）" 0 "网站文件已换成 web.zip" agent publish BACKENDS="" PACKAGE=web.zip
check "用的是 dist 里面的" bash -c "[ \"\$(cat '$B/html/site/index.html')\" = v1 ] && [ -f '$B/html/site/assets/app.js' ]"
check "上一版（占位页）留着" test -f "$B/html/site.prev/index.html"
check "传上来的包删了" test ! -e "$UP/package"
mkdir -p "$TMP/pkg2" "$UP/package"; echo v2 >"$TMP/pkg2/index.html"; tar -czf "$UP/package/web.tar.gz" -C "$TMP/pkg2" .
expect "发布 tar.gz（直接是文件）" 0 "已换成" agent publish BACKENDS="" PACKAGE=web.tar.gz
check "现在是 v2，上一版是 v1" bash -c "[ \"\$(cat '$B/html/site/index.html')\" = v2 ] && [ \"\$(cat '$B/html/site.prev/index.html')\" = v1 ]"
expect "换回上一版" 0 "已换回上一版" agent rollback-files
check "现在是 v1，上一版是 v2（可以再换回来）" bash -c "[ \"\$(cat '$B/html/site/index.html')\" = v1 ] && [ \"\$(cat '$B/html/site.prev/index.html')\" = v2 ]"
mkdir -p "$UP/package"; echo nope >"$UP/package/bad.zip"
expect "坏的压缩包：拒绝，网站不动" 1 "解不开" agent publish BACKENDS="" PACKAGE=bad.zip
check "网站还是 v1" bash -c "[ \"\$(cat '$B/html/site/index.html')\" = v1 ] && [ ! -e '$B/html/site.qimen-new' ]"
mkdir -p "$TMP/pkg3" "$UP/package"; echo v3 >"$TMP/pkg3/index.html"; (cd "$TMP/pkg3" && zip -q "$UP/package/web.zip" index.html)
expect "反向代理（只填了后端）。发布前检查：可以发布，说清先找文件、找不到的转给后端" 0 "找不到的转给后端" agent publish-check
expect "反向代理（只填了后端）。发布：换上了" 0 "网站文件已换成 web.zip" agent publish PACKAGE=web.zip
check "网站目录里是新的文件" bash -c "[ \"\$(cat '$B/html/site/index.html')\" = v3 ]"
expect "跳转站点。发布前检查：拒绝并说怎么改" 1 "清空「跳转到」" agent publish-check BACKENDS="" REDIRECT_URL="https://new.example.com"
expect "静态网站 + 接口转发：也算静态网站，可以发布" 0 "可以发布网站文件" agent publish-check API_PATH=/api
fresh
expect "反向代理站点：安装" 0 "已生效" agent apply
check "没发布过网站文件：网站目录不建、不放占位页（请求都转给后端）" test ! -e "$B/html/site"
has "$SITE" 'location @qimen_backend {' && ok "命名 location 里转给后端（保留原路径）" || bad "命名 location 没写"
has "$SITE" 'try_files $uri @qimen_backend;' && ok "网站目录里有这个文件就直接发，找不到的转给后端" || bad "location / 的 try_files 不对"
has "$SITE" 'try_files /index.html /index.htm @qimen_backend;' && ok "首页：优先 index.html / index.htm，没有就转给后端" || bad "首页的 try_files 不对"
grep -A3 'location @qimen_backend {' "$SITE" | grep -q 'proxy_pass http://qimen_site;' && ok "转给后端的 proxy_pass 还是原来的 upstream" || bad "命名 location 里没有 proxy_pass"
mkdir -p "$UP/package"; (cd "$TMP/pkg3" && zip -q "$UP/package/web.zip" index.html)
expect "反向代理：发布网站文件（不改配置也直接生效）" 0 "网站文件已换成 web.zip" agent publish PACKAGE=web.zip
check "文件在网站目录里" bash -c "[ \"\$(cat '$B/html/site/index.html')\" = v3 ]"
expect "卸载（不删网站文件）：反向代理站点也说网站文件留着" 0 "网站文件留着" agent uninstall
fresh; agent apply BACKENDS="" >/dev/null 2>&1
expect "没发布过：换回上一版说清楚" 1 "没有上一版" agent rollback-files

echo "== VIP =="
fresh
expect "生成 keepalived 配置" 0 "优先级 90" agent vip-render VIP=10.0.0.100 VIP_IFACE=eth0 VIP_ROUTER_ID=63 VRRP_PASS=abc12345 QIMEN_NODE_HOST=10.0.0.12 QIMEN_NODES="10.0.0.11 22 web
10.0.0.12 22 web
10.0.0.13 22 web"
K="$B/.keepalived/site/keepalived.conf"
check "归属标记" bash -c "head -n 1 '$K' | grep -qx '# managed-by: qimen-nginx/site'"
check "单播通告给另外两台" bash -c "grep -q '        10.0.0.11' '$K' && grep -q '        10.0.0.13' '$K' && ! grep -q '        10.0.0.12$' '$K'"
check "VIP 和网卡" has "$K" "10.0.0.100 dev eth0"
check "检查脚本看 Nginx 容器和端口" bash -c "grep -q 'qimen-nginx' '$B/.keepalived/site/check_haproxy.sh' && grep -q '127.0.0.1/80' '$B/.keepalived/site/check_haproxy.sh'"

echo "== 清单 =="
T="$PACK/pack.toml"
awk '/^\[\[command\]\]/{c=0} /^id = "uninstall"$/{c=1} c && /^danger = true/{d=1} c && /^key = "PURGE"/{k=1} c && /^default = "false"/{f=1} END{exit !(d && k && f)}' "$T" && ok "卸载是危险命令，删网站文件默认不勾" || bad "卸载命令写得不对"
awk '/^\[\[step\]\]/{s=0} /^id = "apply"$/{s=1} s && /^mode = "serial"/{m=1} END{exit !m}' "$T" && ok "生效逐台做（一台检查不过后面的不动）" || bad "apply 步骤不是逐台做的"
for k in install reconfigure; do
  awk -v k="$k" '/^\[\[command\]\]/{c=0} $0 == "id = \"" k "\"" {c=1} c && /^steps = /{print; exit}' "$T" | grep -q '"cert-upload", "key-upload", "certs", "extra-upload", "image-upload", "image-load", "apply"' && ok "${k}：先传证书、检查证书，再生效" || bad "$k 的步骤顺序不对"
done
S="$PACKS/server"
grep -q 'nginx' "$S/pack.toml" && bad "「服务器准备」里还有 Nginx" || ok "「服务器准备」里已经没有 Nginx 了"
grep -qE 'do_nginx|nginx-site' "$S/remote/agent.sh" && bad "「服务器准备」的脚本里还有 Nginx 的动作" || ok "「服务器准备」的脚本里也没有了"

echo
if [ "$failn" -eq 0 ]; then echo "全部通过（${pass} 项）"; exit 0; fi
echo "失败 ${failn} 项，通过 ${pass} 项" >&2
exit 1
