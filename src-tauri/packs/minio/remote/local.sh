#!/usr/bin/env bash
# 单机集群（一台服务器上起多个节点）要多做的两件事。在目标服务器上以 root 执行。
# 这个脚本在五个 Compose 部署的包（ClickHouse / EMQX / Kafka / RocketMQ / RabbitMQ）里内容相同，改动时一起改。
#
#   local.sh net                    建好这套集群的内部网络：一个 Docker 网络，每个节点在里面占一个固定地址
#   local.sh compose [角色:端口 …]   把刚生成的 <部署目录>/.incoming/docker-compose.yml 改成单机集群的样子
#
# 做法：每个节点有一个只占着地址、什么都不干的容器（服务名 net），这个节点的其余容器都和它共用网络——
# 于是每个节点像一台独立的机器：有自己的 IP，各节点的端口不用错开，生成配置的脚本一行都不用改。
# 「角色:端口」= 这个节点担任该角色时，把端口映射到服务器上（对外的入口）；也可以写「角色:服务器端口:节点端口」。
# 前面加「?参数名:」= 只有这个参数有值时才映射（如「?TLS_CERT:lb:8883」：选了证书才开 TLS 端口）。
# 没列出的端口只在内部网络里能连，服务器外面连不到。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }

[ "${QIMEN_LAYOUT:-}" = local ] || die "local.sh 只在「单机集群」这种部署方式下用（现在是 ${QIMEN_LAYOUT:-未知}）"
SUBNET=${LOCAL_SUBNET:-}
case "$SUBNET" in
  '' | *[!0-9.]* | .* | *. | *..*) die "内部网段要写成前三段，如 172.30.71（现在是「${SUBNET}」）" ;;
esac
[ "$(echo "$SUBNET" | tr -cd . | wc -c | tr -d ' ')" = 2 ] || die "内部网段要写成前三段，如 172.30.71（现在是「${SUBNET}」）"
NET="qimen-$(echo "$SUBNET" | tr . -)"

case "${1:-}" in
  net)
    have=$(docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}}{{end}}' "$NET" 2>/dev/null) || have=""
    if [ -n "$have" ]; then
      [ "$have" = "$SUBNET.0/24" ] || die "这台服务器上已经有一个叫 ${NET} 的 Docker 网络，但它的网段是 ${have}，不是 ${SUBNET}.0/24。请在部署参数里换一个内部网段"
      echo "内部网络 ${NET}（${SUBNET}.0/24）已经有了"
      exit 0
    fi
    # 这个网段要是已经在这台服务器的路由表里（别的 Docker 网络、VPN、机房内网），建出来会把那边的流量截走
    routes=$(ip -4 route show 2>/dev/null) || die "查不了这台服务器的路由表（ip route），不敢贸然建网络"
    if printf '%s\n' "$routes" | awk '{print $1}' | grep -q "^$(echo "$SUBNET" | sed 's/\./\\./g')\."; then
      die "网段 ${SUBNET}.0/24 在这台服务器上已经有人在用（路由表里有它）。请在部署参数里换一个内部网段"
    fi
    docker network create --driver bridge --subnet "$SUBNET.0/24" --gateway "$SUBNET.1" "$NET" >/dev/null || die "建不了内部网络 ${NET}"
    echo "已建好内部网络 ${NET}（${SUBNET}.0/24）"
    ;;

  compose)
    shift
    [ -n "${BASE_DIR:-}" ] || die "缺少 BASE_DIR"
    [ -n "${QIMEN_PACK_ID:-}" ] || die "缺少 QIMEN_PACK_ID"
    ip=${QIMEN_NODE_HOST:-}
    sfx=${QIMEN_SUFFIX:-}
    [ -n "$sfx" ] || die "这个节点没有序号（QIMEN_SUFFIX 是空的）：单机集群要靠它把各节点的容器名错开"
    case "$ip" in
      "$SUBNET".*) ;;
      *) die "节点地址 ${ip} 不在内部网段 ${SUBNET}.0/24 里" ;;
    esac
    last=${ip##*.}
    case "$last" in '' | *[!0-9]*) die "节点地址 ${ip} 不是一个 IP" ;; esac
    if [ "$last" -lt 2 ] || [ "$last" -gt 254 ]; then die "节点地址 ${ip} 的最后一段要在 2～254 之间（1 留给网关）"; fi

    f="$BASE_DIR/.incoming/docker-compose.yml"
    [ -f "$f" ] || die "找不到刚生成的 ${f}（「生成配置」那一步没有执行？）"
    if grep -q '^  network_mode: "service:net"$' "$f"; then
      echo "docker-compose.yml 已经是单机集群的样子"
      exit 0
    fi
    # 只认这几个包生成的那种写法；认不出来就停下，不去瞎改
    [ "$(grep -c '^  network_mode: host$' "$f")" = 1 ] || die "${f} 里没有找到预期的那一行 network_mode: host，没法改成单机集群的样子"
    if grep -q '^networks:' "$f"; then die "${f} 里已经有 networks 一节，没法改成单机集群的样子"; fi
    if grep -q '^    depends_on:' "$f"; then die "${f} 里有服务自己写了 depends_on，没法改成单机集群的样子"; fi
    img=$(awk '/^    image: /{print $2; exit}' "$f")
    [ -n "$img" ] || die "${f} 里一个镜像都没有"

    # 要映射到服务器上的端口（这个节点担任对应角色时）
    ports=""
    for t in "$@"; do
      case "$t" in
        \?*)
          cond=${t#\?}
          cond=${cond%%:*}
          case "$cond" in '' | [0-9]* | *[!A-Za-z0-9_]*) die "local.sh compose：「${t}」里的参数名不对" ;; esac
          case "$t" in *:*) ;; *) die "local.sh compose：参数要写成「?参数名:角色:端口」，现在是「${t}」" ;; esac
          t=${t#*:}
          case "${!cond:-}" in '' | false) continue ;; esac
          ;;
      esac
      role=${t%%:*}
      spec=${t#*:}
      { [ -n "$role" ] && [ -n "$spec" ] && [ "$role" != "$t" ]; } || die "local.sh compose：参数要写成「角色:端口」，现在是「${t}」"
      case "$spec" in *[!0-9:]* | *::* | :* | *:) die "local.sh compose：端口写法不对：「${t}」" ;; esac
      case "$spec" in *:*) ;; *) spec="$spec:$spec" ;; esac
      case ",${QIMEN_NODE_ROLES:-}," in
        *,"$role",*)
          case " $ports " in *" $spec "*) ;; *) ports="$ports $spec" ;; esac
          ;;
      esac
    done

    # compose 的项目名只能用小写字母、数字、- 和 _
    project=$(printf '%s-%s%s' "$QIMEN_PACK_ID" "${CLUSTER_NAME:-cluster}" "$sfx" | tr 'A-Z' 'a-z' | tr -c 'a-z0-9_\n-' '-')
    awk -v sfx="$sfx" -v ip="$ip" -v net="$NET" -v img="$img" -v project="$project" -v pack="$QIMEN_PACK_ID" -v ports="$ports" -v has_name="$(grep -c '^name: ' "$f")" '
      # 项目名：文件里已经有就换掉，没有就加在最前面（同一台服务器上每个节点一个项目，名字不能相同）
      BEGIN { if (!has_name) print "name: " project }
      /^name: / { print "name: " project; next }
      /^  network_mode: host$/ {
        print "  network_mode: \"service:net\""
        print "  depends_on: [net]"
        next
      }
      /^    container_name: / { print $0 sfx; next }
      /^services:$/ {
        print
        print "  # 这个节点的「网卡」：只占着内部网络里的地址，什么都不干；同一个节点的其余容器都和它共用网络"
        print "  net:"
        print "    image: " img
        print "    container_name: " pack "-net" sfx
        print "    entrypoint: [\"tail\", \"-f\", \"/dev/null\"]"
        print "    stop_signal: SIGKILL"
        print "    restart: always"
        print "    networks:"
        print "      cluster:"
        print "        ipv4_address: " ip
        n = split(ports, p, " ")
        if (n > 0) {
          print "    ports:"
          for (i = 1; i <= n; i++) print "      - \"" p[i] "\""
        }
        print ""
        next
      }
      { print }
      END {
        print ""
        print "networks:"
        print "  cluster:"
        print "    external: true"
        print "    name: " net
      }
    ' "$f" >"$f.local"
    mv -f "$f.local" "$f"
    if [ -n "$ports" ]; then
      echo "节点 ${ip}：容器名加后缀 ${sfx}；对外的端口（服务器端口:节点端口）：${ports# }"
    else
      echo "节点 ${ip}：容器名加后缀 ${sfx}；不对外开端口（只在内部网络里能连）"
    fi
    ;;

  *) die "local.sh：只认 net / compose" ;;
esac
