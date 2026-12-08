#!/usr/bin/env bash
# 离线测试「服务器准备」包的节点脚本 remote/agent.sh：软件源、常用工具、Nginx、防火墙、SSH 端口、改密码、固定 IP。
# 系统命令（sshd、systemctl、firewall-cmd、ufw、nmcli、netplan、apt-get、yum……）全是假的，/etc 挪到临时目录里。
# 不连任何主机。证明不了真实系统上这些命令的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-server-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的包副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/server"}
AGENT="$PACK/remote/agent.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-server.XXXXXX")
TMP=$(cd "$TMP" && pwd -P)
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
# expect 说明 期望退出码 输出里要有的字样 动作
expect() {
  local what=$1 want=$2 text=$3 rc; shift 3
  OUT=$(/bin/bash "$AGENT" "$@" 2>&1 </dev/null); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$OUT" | head -6 | sed 's/^/        /'; return 1; fi
  if [ -n "$text" ] && ! printf '%s' "$OUT" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$OUT" | head -6 | sed 's/^/        /'; return 1; fi
  ok "$what"
}
check() { local what=$1; shift; if "$@"; then ok "$what"; else bad "$what"; fi; }
has() { grep -qF -- "$2" "$1" 2>/dev/null; }
hasnt() { ! grep -qF -- "$2" "$1" 2>/dev/null; }
# 调用记录里 A 出现在 B 之前
before() { local a b; a=$(grep -nF -- "$1" "$CALLS" | head -1 | cut -d: -f1); b=$(grep -nF -- "$2" "$CALLS" | head -1 | cut -d: -f1); [ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ]; }

# ---------------- 假命令 ----------------
BIN="$TMP/bin"; mkdir -p "$BIN"
export FAKE="$TMP/fake" CALLS="$TMP/calls.log" QIMEN_TEST_ROOT="$TMP/root" QIMEN_ALLOW_NONROOT=1
mk() { cat >"$BIN/$1"; chmod +x "$BIN/$1"; }

# sshd：-T 列出配置里的端口（没写就是 22；认 Include 的 sshd_config.d），-t 检查（文件里有 BROKEN、或者 Port 写在 Match 后面就不通过）
mk sshd <<'EOF2'
#!/bin/bash
mode=""; f=""
while [ $# -gt 0 ]; do case "$1" in -T) mode=T ;; -t) mode=t ;; -f) f=$2; shift ;; esac; shift; done
echo "sshd -$mode" >>"$CALLS"
[ -z "${FAKE_SSHD_FAIL:-}" ] || exit 1
[ -f "$f" ] || exit 1
if grep -q BROKEN "$f" || grep -rqs BROKEN "$QIMEN_TEST_ROOT/etc/ssh/sshd_config.d" 2>/dev/null; then exit 255; fi
if awk 'tolower($1)=="match"{m=1} m && tolower($1)=="port"{bad=1} END{exit bad?0:1}' "$f"; then echo "Directive 'Port' is not allowed within a Match block" >&2; exit 255; fi
[ "$mode" = T ] || exit 0
ports=$(awk 'tolower($1)=="port"{print $2}' "$f")
if grep -qi '^Include' "$f"; then ports="$ports $(cat "$QIMEN_TEST_ROOT"/etc/ssh/sshd_config.d/*.conf 2>/dev/null | awk 'tolower($1)=="port"{print $2}')"; fi
[ -n "$(echo $ports)" ] || ports=22
for p in $ports; do echo "port $p"; done
echo "passwordauthentication ${FAKE_PWAUTH:-yes}"
# 其余选项：和真的 sshd 一样以先出现的为准，Include 在哪一行，sshd_config.d 的内容就从哪一行插进来
while IFS= read -r l; do
  case "$l" in [Ii]nclude*) cat "$QIMEN_TEST_ROOT"/etc/ssh/sshd_config.d/*.conf 2>/dev/null ;; *) printf '%s\n' "$l" ;; esac
done <"$f" | awk '!/^[[:space:]]*#/ && NF >= 2 { k = tolower($1); if (k == "port" || k == "passwordauthentication" || k == "include" || k == "match") next; if (!(k in seen)) { seen[k] = 1; print k, $2 } }'
EOF2
# systemctl：$FAKE/active 里是在运行的单元；重新加载 sshd 时把「在听的端口」换成配置里的（FAKE_RELOAD_DEAF 时不换）
mk systemctl <<'EOF2'
#!/bin/bash
echo "systemctl $*" >>"$CALLS"
now=0; args=""
for a in "$@"; do case "$a" in -q) ;; --now) now=1 ;; *) args="$args $a" ;; esac; done
set -- $args
unit=${2:-}; unit=${unit%.service}
case "$1" in
  is-active) grep -qxF -- "$unit" "$FAKE/active" 2>/dev/null; exit $? ;;
  enable) [ "$now" = 1 ] || exit 0; echo "$unit" >>"$FAKE/active"; exit 0 ;;
  start) [ -z "${FAKE_START_FAIL:-}" ] || exit 1; for u in "$@"; do [ "$u" = "$1" ] || echo "${u%.service}" >>"$FAKE/active"; done; exit 0 ;;
  stop) grep -vxF -- "$unit" "$FAKE/active" >"$FAKE/active.new" 2>/dev/null; mv -f "$FAKE/active.new" "$FAKE/active"; exit 0 ;;
  reload | restart)
    case "$unit" in
      sshd | ssh | ssh.socket)
        [ -z "${FAKE_RELOAD_FAIL:-}" ] || exit 1
        if [ -z "${FAKE_RELOAD_DEAF:-}" ]; then
          grep -v '^sshd ' "$FAKE/listen" >"$FAKE/listen.new" 2>/dev/null
          for p in $(awk 'tolower($1)=="port"{print $2}' "$QIMEN_TEST_ROOT/etc/ssh/sshd_config"); do echo "sshd $p" >>"$FAKE/listen.new"; done
          mv -f "$FAKE/listen.new" "$FAKE/listen"
        fi ;;
    esac
    exit 0 ;;
esac
exit 0
EOF2
mk ss <<'EOF2'
#!/bin/bash
echo "State Recv-Q Send-Q Local Address:Port Peer Address:Port"
while read -r who p; do [ -n "$p" ] && echo "LISTEN 0 128 0.0.0.0:$p 0.0.0.0:*"; done <"$FAKE/listen"
exit 0
EOF2
mk firewall-cmd <<'EOF2'
#!/bin/bash
echo "firewall-cmd $*" >>"$CALLS"
[ -z "${FAKE_FW_FAIL:-}" ] || exit 1
for a in "$@"; do
  case "$a" in
    --add-port=*) echo "${a#--add-port=}" >>"$FAKE/fw-ports" ;;
    --remove-port=*) grep -vxF -- "${a#--remove-port=}" "$FAKE/fw-ports" >"$FAKE/fw-ports.new" 2>/dev/null; mv -f "$FAKE/fw-ports.new" "$FAKE/fw-ports" ;;
    --add-rich-rule=*) echo "${a#--add-rich-rule=}" >>"$FAKE/fw-rich" ;;
    --remove-rich-rule=*) r=$(printf '%s' "${a#--remove-rich-rule=}" | tr -d '"'); grep -vxF -- "$r" "$FAKE/fw-rich" >"$FAKE/fw-rich.new" 2>/dev/null; mv -f "$FAKE/fw-rich.new" "$FAKE/fw-rich" ;;
    --query-port=*) grep -qxF -- "${a#--query-port=}" "$FAKE/fw-ports" 2>/dev/null; exit $? ;;
    --list-ports) tr '\n' ' ' <"$FAKE/fw-ports" 2>/dev/null; echo ;;
    # 真的 firewalld 列出来时值带引号
    --list-rich-rules) sed 's/=\([^ ]*\)/="\1"/g' "$FAKE/fw-rich" 2>/dev/null ;;
    --list-services) echo ssh ;;
  esac
done
exit 0
EOF2
mk firewall-offline-cmd <<'EOF2'
#!/bin/bash
echo "firewall-offline-cmd $*" >>"$CALLS"
for a in "$@"; do case "$a" in --add-port=*) echo "${a#--add-port=}" >>"$FAKE/fw-ports" ;; esac; done
exit 0
EOF2
mk ufw <<'EOF2'
#!/bin/bash
echo "ufw $*" >>"$CALLS"
# 规则记在 $FAKE/ufw-rules：每行「端口/协议 来源」（所有来源是 Anywhere），status 照真的格式列出来
rules="$FAKE/ufw-rules"
spec() { if [ "$1" = from ]; then echo "$6/$8 $2"; else echo "$1 Anywhere"; fi; }
case "$1" in
  status)
    if [ -e "$FAKE/ufw-on" ]; then
      echo "Status: active"; echo
      echo "To                         Action      From"
      echo "--                         ------      ----"
      if [ -f "$rules" ]; then while read -r t src; do echo "$t                     ALLOW       $src"; done <"$rules"; fi
    else
      echo "Status: inactive"
    fi ;;
  allow)
    [ "$2" = from ] || echo "$2" >>"$FAKE/fw-ports"
    shift; spec "$@" >>"$rules" ;;
  delete)
    # 和真的一样：规则要一模一样才删得掉（80 删不掉 80/tcp）
    shift 2; r=$(spec "$@")
    grep -vxF -- "$r" "$rules" >"$rules.new" 2>/dev/null; mv -f "$rules.new" "$rules"
    [ "$1" = from ] || { grep -vxF -- "$1" "$FAKE/fw-ports" >"$FAKE/fw-ports.new" 2>/dev/null; mv -f "$FAKE/fw-ports.new" "$FAKE/fw-ports"; } ;;
  --force) touch "$FAKE/ufw-on" ;;
esac
exit 0
EOF2
mk getenforce <<'EOF2'
#!/bin/bash
echo "${FAKE_SELINUX:-Disabled}"
EOF2
mk semanage <<'EOF2'
#!/bin/bash
echo "semanage $*" >>"$CALLS"
case "$*" in "port -l") echo "ssh_port_t                     tcp      22" ;; esac
[ -z "${FAKE_SEMANAGE_FAIL:-}" ] || { [ "$*" = "port -l" ] || exit 1; }
exit 0
EOF2
# 包管理：$FAKE/pkgs 里是已经装了的包；$FAKE/repo 里是软件源里有的包（装 epel-release 后多出 $FAKE/repo-epel 里的）
pkg_fakes() {
for m in apt-get yum dnf; do
  mk $m <<'EOF2'
#!/bin/bash
echo "$(basename "$0") $*" >>"$CALLS"
args=""; skip=0; for a in "$@"; do if [ "$skip" = 1 ]; then skip=0; continue; fi; case "$a" in -o) skip=1 ;; -*) ;; *) args="$args $a" ;; esac; done
set -- $args
case "$1" in
  update | makecache) [ -z "${FAKE_REFRESH_FAIL:-}" ] || exit 1; exit 0 ;;
  clean) exit 0 ;;
  install)
    shift
    for p in "$@"; do
      case "$p" in *.rpm | *.deb) [ -z "${FAKE_LOCAL_FAIL:-}" ] || { echo "Error: nothing provides libfoo needed by $(basename "$p")" >&2; exit 1; }; basename "$p" >>"$FAKE/pkgs"; continue ;; esac
      if grep -qxF -- "$p" "$FAKE/repo" 2>/dev/null || { grep -qxF epel-release "$FAKE/pkgs" 2>/dev/null && grep -qxF -- "$p" "$FAKE/repo-epel" 2>/dev/null; }; then echo "$p" >>"$FAKE/pkgs"; else exit 1; fi
    done
    exit 0 ;;
esac
exit 0
EOF2
done
}
pkg_fakes
for m in dpkg rpm; do
  mk $m <<'EOF2'
#!/bin/bash
echo "$(basename "$0") $*" >>"$CALLS"
grep -qxF -- "$2" "$FAKE/pkgs" 2>/dev/null
EOF2
done
mk nginx <<'EOF2'
#!/bin/bash
echo "nginx $*" >>"$CALLS"
case "$1" in
  -v) echo "nginx version: nginx/${FAKE_NGINX_VER-1.24.0}" >&2 ;;
  -t) if grep -rq BROKEN "$QIMEN_TEST_ROOT/etc/nginx/conf.d" 2>/dev/null; then echo "nginx: [emerg] unknown directive \"BROKEN\"" >&2; exit 1; fi; echo "syntax is ok" >&2 ;;
esac
exit 0
EOF2
mk docker <<'EOF2'
#!/bin/bash
echo "docker $*" >>"$CALLS"
case "$1 ${2:-}" in
  "ps -q") cat "$FAKE/containers" 2>/dev/null ;;
  "version --format") echo 27.3.1 ;;
  "compose version") [ -e "$FAKE/no-compose" ] && exit 1; echo 2.29.7 ;;
  "info --format")
    case "$*" in
      *DockerRootDir*) echo "${FAKE_DOCKER_ROOT:-/var/lib/docker}" ;;
      *Swarm*) echo "${FAKE_SWARM:-inactive}" ;;
      *RegistryConfig.Mirrors*) echo "${FAKE_MIRRORS:-}" ;;
    esac ;;
esac
exit 0
EOF2
# 网络：$FAKE/net 里一行「网卡 地址/前缀 网关 dynamic|static」
mk ip <<'EOF2'
#!/bin/bash
read -r iface addr gw how <"$FAKE/net"
case "$*" in
  "-4 route show default") echo "default via $gw dev $iface proto dhcp metric 100" ;;
  "-4 route show default dev "*) [ "$6" = "$iface" ] && echo "default via $gw proto dhcp metric 100" ;;
  "-4 -o addr show dev "*) [ "$6" = "$iface" ] && echo "2: $iface    inet $addr brd 10.0.0.255 scope global $([ "$how" = dynamic ] && echo dynamic) $iface" ;;
esac
exit 0
EOF2
mk nmcli <<'EOF2'
#!/bin/bash
echo "nmcli $*" >>"$CALLS"
case "$*" in
  "-g GENERAL.CONNECTION device show "*) echo "${FAKE_NM_CON-System eth0}" ;;
  "-g ipv4.method connection show "*) echo auto ;;
  "-g ipv4.addresses connection show "* | "-g ipv4.gateway connection show "* | "-g ipv4.dns connection show "*) echo "" ;;
  "connection modify "*) [ -z "${FAKE_NM_REJECT:-}" ] || { case "$*" in *manual*) exit 1 ;; esac; } ;;
esac
exit 0
EOF2
mk netplan <<'EOF2'
#!/bin/bash
echo "netplan $*" >>"$CALLS"
[ "$1" = generate ] && [ -n "${FAKE_NETPLAN_FAIL:-}" ] && exit 1
exit 0
EOF2
mk systemd-run <<'EOF2'
#!/bin/bash
echo "systemd-run $*" >>"$CALLS"
[ -z "${FAKE_TIMER_FAIL:-}" ] || exit 1
echo qimen-ip-rollback.timer >>"$FAKE/active"
exit 0
EOF2
mk ping <<'EOF2'
#!/bin/bash
[ -n "${FAKE_PING_OK:-}" ]
EOF2
mk chpasswd <<'EOF2'
#!/bin/bash
echo "chpasswd $*" >>"$CALLS"
cat >"$FAKE/chpasswd.stdin"
[ -z "${FAKE_CHPASSWD_FAIL:-}" ]
EOF2
mk sysctl <<'EOF2'
#!/bin/bash
echo "sysctl $*" >>"$CALLS"
[ -z "${FAKE_SYSCTL_FAIL:-}" ] || exit 1
exit 0
EOF2
# 建出来的文件是真文件（测试里只用 64M 这样的大小）
mk fallocate <<'EOF2'
#!/bin/bash
size=$2; f=$3; n=${size%[MmGg]}
case "$size" in *[Gg]) n=$((n * 1024)) ;; esac
head -c $((n * 1048576)) /dev/zero >"$f"
echo fallocate >"$FAKE/made-by"
EOF2
mk dd <<'EOF2'
#!/bin/bash
echo "dd $*" >>"$CALLS"
of=""; count=0
for a in "$@"; do case "$a" in of=*) of=${a#of=} ;; count=*) count=${a#count=} ;; esac; done
head -c $((count * 1048576)) /dev/zero >"$of"
echo dd >"$FAKE/made-by"
EOF2
mk du <<'EOF2'
#!/bin/bash
# 只被 swap 用到：du -m <文件> → 大小（MB）
for last; do :; done
sz=$(wc -c <"$last" 2>/dev/null || echo 0)
echo "$(( (sz + 1048575) / 1048576 ))	$last"
EOF2
mk mkswap <<'EOF2'
#!/bin/bash
echo "mkswap $*" >>"$CALLS"
[ -z "${FAKE_MKSWAP_FAIL:-}" ] || exit 1
exit 0
EOF2
mk swapon <<'EOF2'
#!/bin/bash
echo "swapon $*" >>"$CALLS"
if [ "${1:-}" = -s ]; then
  echo "Filename Type Size Used Priority"
  cat "$FAKE/swaps" 2>/dev/null
  exit 0
fi
# FAKE_XFS：像老内核的 XFS 那样，不认 fallocate 出来的文件
if [ -n "${FAKE_XFS:-}" ] && [ "$(cat "$FAKE/made-by" 2>/dev/null)" = fallocate ]; then echo "swapon: swapon failed: Invalid argument" >&2; exit 1; fi
echo "$1" >>"$FAKE/swaps"
EOF2
mk swapoff <<'EOF2'
#!/bin/bash
echo "swapoff $*" >>"$CALLS"
grep -vxF -- "$1" "$FAKE/swaps" >"$FAKE/swaps.new" 2>/dev/null
mv -f "$FAKE/swaps.new" "$FAKE/swaps"
EOF2
mk curl <<'EOF2'
#!/bin/bash
echo "curl $*" >>"$CALLS"
out=""
while [ $# -gt 0 ]; do case "$1" in -o) out=$2; shift ;; esac; shift; done
[ -z "${FAKE_CURL_FAIL:-}" ] || exit 1
[ -n "$out" ] && printf '#!/bin/sh\nexit 0\n' >"$out"
exit 0
EOF2
mk id <<'EOF2'
#!/bin/bash
[ "$1" = -u ] && { echo 1000; exit 0; }
[ "$1" = -nG ] && { cat "$FAKE/groups-$2" 2>/dev/null || echo "$2"; exit 0; }
grep -qxF -- "$1" "$FAKE/users"
EOF2
mk usermod <<'EOF2'
#!/bin/bash
echo "usermod $*" >>"$CALLS"
[ -z "${FAKE_USERMOD_FAIL:-}" ] || exit 1
# usermod -aG docker deploy
u=${!#}
[ "$1" = -aG ] && [ "$2" = docker ] || exit 1
grep -qxF -- "$u" "$FAKE/users" || exit 1
echo docker >"$FAKE/groups-$u"
EOF2
export PATH="$BIN:$PATH"

R="$QIMEN_TEST_ROOT"
# 一台干净的服务器：给定系统，SSH 默认端口，没有防火墙
fresh() {
  rm -rf "$FAKE" "$R"; mkdir -p "$FAKE" "$R/etc/ssh" "$R/etc/nginx/conf.d" "$R/var/lib/qimen/server/upload"
  : >"$CALLS"; : >"$FAKE/active"; : >"$FAKE/pkgs"; : >"$FAKE/fw-ports"
  echo "sshd 22" >"$FAKE/listen"; echo sshd >>"$FAKE/active"
  echo root >"$FAKE/users"
  echo "eth0 10.0.0.50/24 10.0.0.1 dynamic" >"$FAKE/net"
  printf 'nameserver 127.0.0.53\nnameserver 223.5.5.5\nnameserver 114.114.114.114\n' >"$R/etc/resolv.conf"
  printf '# sshd 配置\nPermitRootLogin yes\n' >"$R/etc/ssh/sshd_config"
  case "$1" in
    ubuntu) printf 'ID=ubuntu\nID_LIKE=debian\nVERSION_ID="%s"\nPRETTY_NAME="Ubuntu %s LTS"\nVERSION_CODENAME=jammy\n' "${2:-22.04}" "${2:-22.04}" >"$R/etc/os-release" ;;
    debian) printf 'ID=debian\nVERSION_ID="12"\nPRETTY_NAME="Debian GNU/Linux 12 (bookworm)"\n' >"$R/etc/os-release" ;;
    centos7) printf 'ID="centos"\nID_LIKE="rhel fedora"\nVERSION_ID="7"\nNAME="CentOS Linux"\nPRETTY_NAME="CentOS Linux 7 (Core)"\n' >"$R/etc/os-release" ;;
    rocky) printf 'ID="rocky"\nID_LIKE="rhel centos fedora"\nVERSION_ID="9.4"\nPRETTY_NAME="Rocky Linux 9.4 (Blue Onyx)"\n' >"$R/etc/os-release" ;;
    weird) printf 'ID=plan9\nPRETTY_NAME="Plan 9"\n' >"$R/etc/os-release" ;;
  esac
  unset REPO_MIRROR TOOLS EPEL NGINX_CONF FIREWALL_PORTS SSH_PORT TARGET_USER NEW_PASSWORD NEW_IP GATEWAY DNS_SERVERS IFACE SSH_CONNECTION QIMEN_NODE_SSH_PORT QIMEN_NODES QIMEN_FIELD_IP QIMEN_FIELD_GATEWAY QIMEN_FIELD_IFACE
  unset FAKE_SSHD_FAIL FAKE_PWAUTH FAKE_START_FAIL FAKE_RELOAD_FAIL FAKE_RELOAD_DEAF FAKE_FW_FAIL FAKE_SELINUX FAKE_SEMANAGE_FAIL FAKE_REFRESH_FAIL FAKE_NM_CON FAKE_NM_REJECT FAKE_NETPLAN_FAIL FAKE_TIMER_FAIL FAKE_PING_OK FAKE_CHPASSWD_FAIL
  unset TOOLS_PRESETS REPO_FILE REPO_FILE_NAME DOCKER_REPO REGISTRY_MIRROR DOCKER_DATA_ROOT DOCKER_LOG_MAX_SIZE DOCKER_LOG_MAX_FILE DOCKER_ADDRESS_POOLS DOCKER_IPTABLES DOCKER_GROUP_USER COMPOSE_STANDALONE_URL
  unset SITE_NAME SITE_DOMAIN SITE_TYPE SITE_ROOT SITE_BACKEND SITE_PORT SITE_TLS SITE_TLS_CERT SITE_TLS_KEY SITE_HTTPS_PORT FIREWALL_SERVICES FIREWALL_FROM
  unset SSH_PERMIT_ROOT_LOGIN SSH_MAX_AUTH_TRIES SSH_LOGIN_GRACE_TIME SSH_CLIENT_ALIVE_INTERVAL SSH_CLIENT_ALIVE_COUNT_MAX SSH_ALLOW_TCP_FORWARDING SSH_EXTRA SWAP_SIZE SYSCTL_EXTRA LIMITS_NOFILE LIMITS_NPROC HOSTS_EXTRA CUSTOM_SCRIPT SSH_PUBKEYS
  unset OFFLINE OFFLINE_ISO OFFLINE_ISO_PATH OFFLINE_PKGS DOCKER_PKG COMPOSE_BIN FAKE_LOCAL_FAIL
  unset FAKE_DOCKER_ROOT FAKE_MIRRORS FAKE_USERMOD_FAIL FAKE_SYSCTL_FAIL FAKE_MKSWAP_FAIL FAKE_CURL_FAIL FAKE_SWARM FAKE_NGINX_VER FAKE_XFS
}
ST="$R/var/lib/qimen/server"

echo "== 清单和脚本 =="
check "安装 Docker 的函数和 Redis 包里的一字不差" /bin/bash -c '
  want=$(awk "/^install_docker\\(\\) \\{/{on=1} /^if ! command -v docker/{on=0} on" "$1/../redis/remote/prepare.sh")
  got=$(awk "/^install_docker\\(\\) \\{/{on=1} /^# ======== 原样部分结束/{on=0} on" "$2")
  [ -n "$want" ] && [ "$want" = "$got" ]' _ "$ROOT/src-tauri/packs/server" "$AGENT"
for a in check repo tools docker nginx fw-open fw-enable ssh-port-add ssh-port-drop passwd ip-static ip-confirm hostname timezone timesync ssh-key ssh-password-off root-login disk-list disk-mount disk-umount disk-choices disk-mounted offline-repo offline-pkgs custom repo-file fw-list fw-close sshd nginx-site swap sysctl-extra limits hosts-extra; do
  grep -q "^args = \\[\"$a\"\\]\$" "$PACK/pack.toml" && grep -q "^  $a) " "$AGENT" || bad "动作 ${a} 在清单和脚本里对不上"
done
ok "清单里的每个动作脚本都认"
check "包没有标成已验证" grep -q '^verified = \[\]$' "$PACK/pack.toml"
fresh ubuntu
expect "不认识的动作报错" 1 "不认识的动作" nonsense

echo "== 检查环境（只看不改） =="
fresh rocky; export TOOLS="nano htop"; echo nano >"$FAKE/pkgs"; export QIMEN_NODE_SSH_PORT=22
expect "Rocky：列出系统、工具、SSH 端口、网络" 0 "Rocky Linux 9.4" check
check "已装和没装的工具分开列" /bin/bash -c 'printf "%s" "$1" | grep -q "已装： nano" && printf "%s" "$1" | grep -q "没装： htop"' _ "$OUT"
check "SSH 端口、网卡地址、网关、DNS（跳过 127.0.0.53）" /bin/bash -c 'printf "%s" "$1" | grep -q "SSH 端口：22" && printf "%s" "$1" | grep -q "地址：10.0.0.50/24　网关：10.0.0.1" && printf "%s" "$1" | grep -q "DNS：223.5.5.5 114.114.114.114"' _ "$OUT"
check "检查不改任何东西" /bin/bash -c '! grep -Eq "install|modify|--add-port|allow|reload|restart|enable" "$1"' _ "$CALLS"
fresh weird
expect "不认识的系统：照样能看，说明哪些做不了" 0 "不认识这个系统" check
FAKE_SSHD_FAIL=1 expect "查不出 SSH 端口时如实说，不当成 22" 0 "查不出 SSH 端口" check

echo "== 软件源 =="
fresh ubuntu; mkdir -p "$R/etc/apt"
printf 'deb http://cn.archive.ubuntu.com/ubuntu jammy main\ndeb http://security.ubuntu.com/ubuntu jammy-security main\ndeb https://ppa.example.com/x jammy main\n' >"$R/etc/apt/sources.list"
cp "$R/etc/apt/sources.list" "$TMP/sources.orig"
expect "keep：不改" 0 "没有动" repo
check "keep 时文件原样" cmp -s "$R/etc/apt/sources.list" "$TMP/sources.orig"
export REPO_MIRROR=aliyun
expect "Ubuntu → 阿里云" 0 "新的源可以用" repo
check "官方源换掉了，协议不变，第三方源不动" /bin/bash -c 'grep -q "^deb http://mirrors.aliyun.com/ubuntu jammy main$" "$1" && grep -q "^deb http://mirrors.aliyun.com/ubuntu jammy-security main$" "$1" && grep -q "ppa.example.com" "$1"' _ "$R/etc/apt/sources.list"
check "原来的有备份" /bin/bash -c 'cmp -s "$1"/repo-backup/*/sources.list "$2"' _ "$ST" "$TMP/sources.orig"
check "换完刷新了索引" has "$CALLS" "apt-get update"
expect "再做一遍：没有要改的" 0 "没有要改的" repo
export REPO_MIRROR=ustc
expect "已经换过的还能再换到别的镜像" 0 "mirrors.ustc.edu.cn" repo
check "换成了中科大" has "$R/etc/apt/sources.list" "http://mirrors.ustc.edu.cn/ubuntu jammy main"
fresh ubuntu; mkdir -p "$R/etc/apt"; cp "$TMP/sources.orig" "$R/etc/apt/sources.list"; export REPO_MIRROR=tsinghua
FAKE_REFRESH_FAIL=1 expect "新的源用不了：改回去并报错" 1 "已经改回原来的" repo
check "文件确实改回去了" cmp -s "$R/etc/apt/sources.list" "$TMP/sources.orig"
fresh debian; mkdir -p "$R/etc/apt"; export REPO_MIRROR=aliyun
printf 'deb http://deb.debian.org/debian bookworm main\ndeb http://deb.debian.org/debian-security bookworm-security main\ndeb http://security.debian.org/ stretch/updates main\n' >"$R/etc/apt/sources.list"
expect "Debian → 阿里云" 0 "新的源可以用" repo
check "debian 和 debian-security 都换了（含老写法）" /bin/bash -c 'grep -q "^deb http://mirrors.aliyun.com/debian bookworm main$" "$1" && grep -q "^deb http://mirrors.aliyun.com/debian-security bookworm-security main$" "$1" && grep -q "^deb http://mirrors.aliyun.com/debian-security stretch/updates main$" "$1"' _ "$R/etc/apt/sources.list"
fresh centos7; mkdir -p "$R/etc/yum.repos.d"; export REPO_MIRROR=aliyun
printf '[base]\nmirrorlist=http://mirrorlist.centos.org/?release=$releasever&arch=$basearch&repo=os\n#baseurl=http://mirror.centos.org/centos/$releasever/os/$basearch/\ngpgcheck=1\n' >"$R/etc/yum.repos.d/CentOS-Base.repo"
expect "CentOS 7 → 阿里云的存档" 0 "已经停止维护" repo
check "mirrorlist 注释掉，baseurl 指到存档" /bin/bash -c 'grep -q "^#mirrorlist=" "$1" && grep -qF "baseurl=https://mirrors.aliyun.com/centos-vault/7.9.2009/os/\$basearch/" "$1"' _ "$R/etc/yum.repos.d/CentOS-Base.repo"
fresh rocky; mkdir -p "$R/etc/yum.repos.d"
printf '[baseos]\nmirrorlist=https://mirrors.rockylinux.org/mirrorlist?arch=$basearch&repo=BaseOS-$releasever\n#baseurl=http://dl.rockylinux.org/$contentdir/$releasever/BaseOS/$basearch/os/\n' >"$R/etc/yum.repos.d/rocky.repo"
cp "$R/etc/yum.repos.d/rocky.repo" "$TMP/rocky.orig"
REPO_MIRROR=tsinghua expect "Rocky 没有清华源：拒绝" 1 "没有 Rocky Linux" repo
check "拒绝时文件没动" cmp -s "$R/etc/yum.repos.d/rocky.repo" "$TMP/rocky.orig"
REPO_MIRROR=ustc expect "Rocky → 中科大" 0 "新的源可以用" repo
check "Rocky 的 baseurl（中科大的目录叫 rocky）" has "$R/etc/yum.repos.d/rocky.repo" 'baseurl=https://mirrors.ustc.edu.cn/rocky/$releasever/BaseOS/$basearch/os/'
fresh weird
REPO_MIRROR=aliyun expect "不认识的系统：拒绝" 1 "不认识这个系统" repo
fresh rocky; printf 'ID="openEuler"\nVERSION_ID="22.03"\nPRETTY_NAME="openEuler 22.03"\n' >"$R/etc/os-release"
REPO_MIRROR=aliyun expect "认识但不会配的系统：如实说，不动" 1 "这里不会配" repo

echo "== 常用工具 =="
fresh rocky; export TOOLS="nano vim htop lrzsz nosuch"; echo nano >"$FAKE/pkgs"
printf 'vim-enhanced\nlrzsz\nepel-release\n' >"$FAKE/repo"; echo htop >"$FAKE/repo-epel"
expect "装得上的装上，装不上的列出来并报错" 1 "没装上：nosuch" tools
check "本来就有的不重装；包名按系统换（vim → vim-enhanced）；htop 靠 EPEL 装上" /bin/bash -c 'printf "%s" "$1" | grep -q "本来就有： nano" && printf "%s" "$1" | grep -q "这次装上： vim htop lrzsz" && grep -qx vim-enhanced "$2" && grep -qx htop "$2" && ! grep -q "install.* nano" "$3"' _ "$OUT" "$FAKE/pkgs" "$CALLS"
fresh rocky; export TOOLS="htop" EPEL=false; echo epel-release >"$FAKE/repo"; echo htop >"$FAKE/repo-epel"
expect "不让加 EPEL 时不加" 1 "没装上：htop" tools
check "没有装 epel-release" hasnt "$FAKE/pkgs" epel-release
fresh ubuntu; export TOOLS="nano"; echo nano >"$FAKE/repo"
FAKE_REFRESH_FAIL=1 expect "软件源用不了：直接说明" 1 "软件源用不了" tools
TOOLS='nano;rm' expect "工具名里有怪字符：拒绝" 1 "不对" tools
TOOLS='-y' expect "工具名以横线开头：拒绝" 1 "不对" tools
check "怪名字没有交给包管理器" hasnt "$CALLS" "install"

echo "== Docker =="
fresh ubuntu; echo docker >>"$FAKE/active"
expect "已经装了：不重装，报版本" 0 "Docker 已经装了" docker
check "没有去装" hasnt "$CALLS" "apt-get install"

echo "== Nginx =="
fresh ubuntu; echo nginx >"$FAKE/repo"; rm "$BIN/nginx.off" 2>/dev/null; mv "$BIN/nginx" "$BIN/nginx.off"
# 没装时 command -v nginx 要找不到：装的时候把假 nginx 放回来
# 这个替身保留到脚本结束（后面的用例还会用到 apt-get），所以行为和上面那个通用的保持一致
mk apt-get <<'EOF2'
#!/bin/bash
echo "apt-get $*" >>"$CALLS"
case " $* " in *" install "*" nginx "*) [ -e "$(dirname "$0")/nginx.off" ] && mv "$(dirname "$0")/nginx.off" "$(dirname "$0")/nginx" ;; esac
args=""; skip=0; for a in "$@"; do if [ "$skip" = 1 ]; then skip=0; continue; fi; case "$a" in -o) skip=1 ;; -*) ;; *) args="$args $a" ;; esac; done
set -- $args
case "$1" in
  update | makecache) [ -z "${FAKE_REFRESH_FAIL:-}" ] || exit 1; exit 0 ;;
  clean) exit 0 ;;
  install)
    shift
    for p in "$@"; do
      case "$p" in *.rpm | *.deb) [ -z "${FAKE_LOCAL_FAIL:-}" ] || { echo "Error: nothing provides libfoo needed by $(basename "$p")" >&2; exit 1; }; basename "$p" >>"$FAKE/pkgs"; continue ;; esac
      if grep -qxF -- "$p" "$FAKE/repo" 2>/dev/null || { grep -qxF epel-release "$FAKE/pkgs" 2>/dev/null && grep -qxF -- "$p" "$FAKE/repo-epel" 2>/dev/null; }; then echo "$p" >>"$FAKE/pkgs"; else exit 1; fi
    done
    exit 0 ;;
esac
exit 0
EOF2
expect "没装：安装并启动" 0 "Nginx 已启动" nginx
check "设了开机启动" has "$CALLS" "systemctl enable nginx"
export NGINX_CONF=site.conf; echo "server { listen 80; }" >"$ST/upload/site.conf"
expect "放配置：检查通过后重新加载" 0 "Nginx 检查通过" nginx
check "配置到位、重新加载了" /bin/bash -c 'cmp -s "$1/etc/nginx/conf.d/site.conf" "$2/upload/site.conf" && grep -q "systemctl reload nginx" "$3"' _ "$R" "$ST" "$CALLS"
expect "一样的配置再放一次：不动" 0 "没有动" nginx
echo "server { BROKEN }" >"$ST/upload/site.conf"; : >"$CALLS"
expect "新配置检查不通过：改回去并报错" 1 "已经改回去" nginx
check "服务器上还是原来那份；没有重新加载" /bin/bash -c 'grep -q "listen 80" "$1/etc/nginx/conf.d/site.conf" && ! grep -q "reload nginx" "$2"' _ "$R" "$CALLS"
check "报了 nginx 的原话" /bin/bash -c 'printf "%s" "$1" | grep -q "unknown directive"' _ "$OUT"
export NGINX_CONF=other.conf; echo "BROKEN" >"$ST/upload/other.conf"
expect "全新的配置不通过：删掉" 1 "已经改回去" nginx
check "没有留下坏文件" test ! -e "$R/etc/nginx/conf.d/other.conf"
export NGINX_CONF=site.txt; echo x >"$ST/upload/site.txt"
expect "名字不以 .conf 结尾：拒绝" 1 ".conf 结尾" nginx
export NGINX_CONF=missing.conf
expect "文件没传上来：报错" 1 "找不到传上来的配置文件" nginx

echo "== 防火墙 =="
fresh rocky; export FIREWALL_PORTS="80 443/tcp 53/udp 8000-8010"
expect "防火墙没开：放行端口什么都不做" 0 "没在运行" fw-open
check "没有碰防火墙" hasnt "$CALLS" "--add-port"
echo firewalld >>"$FAKE/active"
expect "firewalld 开着：放行" 0 "已在 firewalld 里放行" fw-open
check "四个端口都加了并重新加载" /bin/bash -c 'for p in 80/tcp 443/tcp 53/udp 8000-8010/tcp; do grep -qx "$p" "$1" || exit 1; done; grep -q "firewall-cmd -q --reload" "$2"' _ "$FAKE/fw-ports" "$CALLS"
FIREWALL_PORTS="80/icmp" expect "协议不对：拒绝" 1 "只能是 tcp 或 udp" fw-open
FIREWALL_PORTS="99999" expect "端口越界：拒绝" 1 "写得不对" fw-open
FIREWALL_PORTS="9000-8000" expect "范围写反了：拒绝" 1 "写得不对" fw-open
fresh ubuntu; touch "$FAKE/ufw-on"; export FIREWALL_PORTS="8000-8010"
expect "ufw 开着：放行（范围用冒号）" 0 "已在 ufw 里放行" fw-open
check "ufw 收到的是 8000:8010/tcp" has "$CALLS" "ufw allow 8000:8010/tcp"

fresh rocky; export FIREWALL_PORTS="80"; printf 'Port 2222\nPort 22\n' >"$R/etc/ssh/sshd_config"
expect "打开 firewalld" 0 "已打开" fw-enable
check "先放行 SSH 的两个端口和 80，再启动" /bin/bash -c 'for p in 22/tcp 2222/tcp 80/tcp; do grep -qx "$p" "$1" || exit 1; done' _ "$FAKE/fw-ports"
check "放行在启动之前" before "firewall-offline-cmd --add-port=22/tcp" "systemctl enable --now firewalld"
check "放行 2222 也在启动之前" before "firewall-offline-cmd --add-port=2222/tcp" "systemctl enable --now firewalld"
fresh rocky
FAKE_SSHD_FAIL=1 expect "查不出 SSH 端口：不开" 1 "不敢开防火墙" fw-enable
check "什么都没动" /bin/bash -c '! grep -Eq "firewall|enable" "$1"' _ "$CALLS"
fresh rocky; echo abc123 >"$FAKE/containers"
expect "有容器在运行时不开 firewalld" 1 "正在运行的容器" fw-enable
check "没有启动 firewalld" hasnt "$CALLS" "enable --now firewalld"
fresh ubuntu; echo abc123 >"$FAKE/containers"; export SSH_CONNECTION="1.2.3.4 5555 10.0.0.50 2022"
expect "Ubuntu：打开 ufw（有容器也可以）" 0 "已打开" fw-enable
check "先放行 SSH 端口（含这次实际连进来的 2022）再打开" /bin/bash -c 'grep -qx "22/tcp" "$1" && grep -qx "2022/tcp" "$1"' _ "$FAKE/fw-ports"
check "ufw 放行在打开之前" before "ufw allow 22/tcp" "ufw --force enable"
expect "已经开着：只补放行" 0 "本来就开着" fw-enable

echo "== SSH 加新端口 =="
fresh rocky; export SSH_PORT=2222
cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
expect "原来没写 Port（默认 22）：加上 2222，22 也补上" 0 "SSH 现在同时听着：22 2222" ssh-port-add
check "配置里两个端口都有，原内容还在" /bin/bash -c 'grep -qx "Port 22" "$1" && grep -qx "Port 2222" "$1" && grep -q "PermitRootLogin yes" "$1"' _ "$R/etc/ssh/sshd_config"
check "真的在听 2222 了" grep -qx "sshd 2222" "$FAKE/listen"
check "原配置有备份" /bin/bash -c 'cmp -s "$1"/sshd_config.2* "$2"' _ "$ST" "$TMP/sshd.orig"
check "没留下临时文件" test ! -e "$ST/sshd_config.new"
check "提示了后面三步" /bin/bash -c 'printf "%s" "$1" | grep -q "安全组" && printf "%s" "$1" | grep -q "关掉旧 SSH 端口"' _ "$OUT"
: >"$CALLS"
expect "再做一遍：已经在听，不动" 0 "已经在听端口 2222" ssh-port-add
check "没有重新加载" hasnt "$CALLS" "reload"
fresh rocky; export SSH_PORT=8080; echo "nginx 8080" >>"$FAKE/listen"; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
expect "端口被别的程序占着：拒绝" 1 "被别的程序占着" ssh-port-add
check "配置没动" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
fresh rocky; export SSH_PORT=2222; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_RELOAD_DEAF=1 expect "重新加载后没在听新端口：改回去" 1 "配置已经改回去" ssh-port-add
check "配置改回去了" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_RELOAD_FAIL=1 expect "重新加载失败：改回去" 1 "配置已经改回去" ssh-port-add
check "配置改回去了（重新加载失败）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_SSHD_FAIL=1 expect "查不出现在的端口：不动" 1 "查不出 SSH 现在用哪个端口" ssh-port-add
SSH_PORT=70000 expect "端口越界：拒绝" 1 "1～65535" ssh-port-add
SSH_PORT="22; reboot" expect "端口不是数字：拒绝" 1 "1～65535" ssh-port-add
check "这几种情况配置都没动" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
fresh rocky; export SSH_PORT=2222; printf 'Port 22\nMatch User git\n  ForceCommand /bin/true\n' >"$R/etc/ssh/sshd_config"
expect "配置末尾有 Match 块：新端口不能落进去" 0 "同时听着：22 2222" ssh-port-add
check "Port 写在 Match 之前" /bin/bash -c 'a=$(grep -n "^Port 2222" "$1" | cut -d: -f1); b=$(grep -n "^Match" "$1" | cut -d: -f1); [ "$a" -lt "$b" ]' _ "$R/etc/ssh/sshd_config"
fresh rocky; export SSH_PORT=2222 FAKE_SELINUX=Enforcing; echo firewalld >>"$FAKE/active"
expect "SELinux 和防火墙都开着：先铺路再改配置" 0 "已在 SELinux 里允许" ssh-port-add
check "SELinux 放行在重新加载 sshd 之前" before "semanage port -a -t ssh_port_t -p tcp 2222" "systemctl reload sshd"
check "防火墙放行在重新加载 sshd 之前" before "firewall-cmd -q --permanent --add-port=2222/tcp" "systemctl reload sshd"
fresh rocky; export SSH_PORT=2222 FAKE_SELINUX=Enforcing FAKE_SEMANAGE_FAIL=1; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
expect "SELinux 放行不了：不改配置" 1 "SELinux 不让" ssh-port-add
check "配置没动（SELinux）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
fresh ubuntu; export SSH_PORT=2222; grep -v '^sshd$' "$FAKE/active" >"$FAKE/a"; mv "$FAKE/a" "$FAKE/active"; echo ssh.socket >>"$FAKE/active"
expect "新版 Ubuntu（ssh.socket）：重启 socket" 0 "同时听着：22 2222" ssh-port-add
check "daemon-reload 后重启 ssh.socket" before "systemctl daemon-reload" "systemctl restart ssh.socket"

echo "== 关掉旧 SSH 端口 =="
fresh rocky; export SSH_PORT=2222; printf 'Port 22\nPort 2222\nPermitRootLogin yes\n' >"$R/etc/ssh/sshd_config"; printf 'sshd 22\nsshd 2222\n' >"$FAKE/listen"
cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
export QIMEN_NODE_SSH_PORT=22
expect "Qimen 还是从旧端口连的：拒绝" 1 "还是从端口 22 连进来的" ssh-port-drop
check "配置没动（还在旧端口）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
unset QIMEN_NODE_SSH_PORT
expect "查不出从哪个端口连的：拒绝" 1 "查不出来" ssh-port-drop
export QIMEN_NODE_SSH_PORT=2222 SSH_CONNECTION="1.2.3.4 5555 10.0.0.50 22"
expect "Qimen 里填的是新端口，但服务器看到的是旧端口：以服务器看到的为准，拒绝" 1 "还是从端口 22 连进来的" ssh-port-drop
check "配置没动（服务器看到旧端口）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
export SSH_CONNECTION="1.2.3.4 5555 10.0.0.50 2222"
expect "从新端口连进来的：关掉旧的" 0 "SSH 现在只听端口 2222" ssh-port-drop
check "配置里只剩新端口，别的内容还在" /bin/bash -c '[ "$(grep -ci "^port" "$1")" = 1 ] && grep -qx "Port 2222" "$1" && grep -q "PermitRootLogin yes" "$1"' _ "$R/etc/ssh/sshd_config"
check "不再听 22" /bin/bash -c '! grep -qx "sshd 22" "$1" && grep -qx "sshd 2222" "$1"' _ "$FAKE/listen"
expect "再做一遍：没有要关的" 0 "没有要关的" ssh-port-drop
fresh rocky; export SSH_PORT=2222 QIMEN_NODE_SSH_PORT=2222
expect "新端口还没加：拒绝" 1 "还没有在听端口 2222" ssh-port-drop
fresh rocky; export SSH_PORT=2222 QIMEN_NODE_SSH_PORT=2222; mkdir -p "$R/etc/ssh/sshd_config.d"
printf 'Include /etc/ssh/sshd_config.d/*.conf\nPort 2222\n' >"$R/etc/ssh/sshd_config"; echo "Port 22" >"$R/etc/ssh/sshd_config.d/50-cloud.conf"; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
expect "别的配置文件里也写了 Port：说明原因，不动" 1 "sshd_config.d" ssh-port-drop
check "配置没动（drop-in）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
fresh rocky; export SSH_PORT=2222 QIMEN_NODE_SSH_PORT=2222; printf 'Port 22\nPort 2222\n' >"$R/etc/ssh/sshd_config"; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_RELOAD_FAIL=1 expect "重新加载失败：改回去" 1 "配置已经改回去" ssh-port-drop
check "配置改回去了（关旧端口）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"

echo "== 修改登录密码 =="
fresh rocky; export TARGET_USER=root NEW_PASSWORD='S3cret:pa ss!word'
expect "改密码" 0 "密码已经改了" passwd
check "密码从标准输入给 chpasswd（含冒号和空格也原样）" /bin/bash -c '[ "$(cat "$1")" = "root:S3cret:pa ss!word" ]' _ "$FAKE/chpasswd.stdin"
check "密码不在命令行上、不在输出里" /bin/bash -c '! grep -q "S3cret" "$1" && ! printf "%s" "$2" | grep -q "S3cret"' _ "$CALLS" "$OUT"
check "提醒去更新 Qimen 里保存的密码" /bin/bash -c 'printf "%s" "$1" | grep -q "连接设置里改成新密码"' _ "$OUT"
FAKE_PWAUTH=no expect "SSH 不允许密码登录时提示一句" 0 "不允许密码登录" passwd
rm -f "$FAKE/chpasswd.stdin"
NEW_PASSWORD=short expect "密码太短：拒绝" 1 "至少 8 位" passwd
TARGET_USER=nobody1 expect "用户不存在：拒绝" 1 "没有用户 nobody1" passwd
TARGET_USER='root;id' expect "用户名里有怪字符：拒绝" 1 "不对" passwd
check "这几种情况都没有调 chpasswd" test ! -e "$FAKE/chpasswd.stdin"
FAKE_CHPASSWD_FAIL=1 expect "系统拒绝新密码：报错" 1 "改密码失败" passwd

echo "== 改成固定 IP（NetworkManager） =="
fresh rocky; echo NetworkManager >>"$FAKE/active"
expect "不填地址：把现在的地址固定下来" 0 "10.0.0.50/24 → 10.0.0.50/24" ip-static
check "用现在的网关和 DNS" has "$CALLS" "nmcli connection modify System eth0 ipv4.method manual ipv4.addresses 10.0.0.50/24 ipv4.gateway 10.0.0.1 ipv4.dns 223.5.5.5,114.114.114.114"
check "定了 5 分钟后自动改回去" has "$CALLS" "systemd-run --unit=qimen-ip-rollback --on-active=300 /bin/bash $ST/ip-rollback.sh"
check "改回去的脚本会恢复成自动获取、清掉等待标记" /bin/bash -c 'grep -q "nmcli connection modify System\\\\ eth0 ipv4.method auto" "$1" && grep -q "nmcli connection up System\\\\ eth0" "$1" && grep -q "ip-pending" "$1" && [ -x "$1" ]' _ "$ST/ip-rollback.sh"
check "记下了在等确认" /bin/bash -c 'read -r i a t <"$1"; [ "$i" = eth0 ] && [ "$a" = 10.0.0.50 ]' _ "$ST/ip-pending"
check "生效的动作是重新激活这个连接" /bin/bash -c '[ "$(cat "$1")" = "nmcli connection up System\\ eth0" ]' _ "$ST/ip-apply.cmd"
check "地址没变时提示直接去确认" /bin/bash -c 'printf "%s" "$1" | grep -q "地址没变"' _ "$OUT"
expect "上一次还在等确认：不许再改" 1 "还在等确认" ip-static
expect "确认：取消自动改回" 0 "已确认" ip-confirm
check "定时器停了，等待标记和改回脚本清掉了" /bin/bash -c 'grep -q "systemctl stop qimen-ip-rollback.timer" "$1" && [ ! -e "$2/ip-pending" ] && [ ! -e "$2/ip-rollback.sh" ]' _ "$CALLS" "$ST"
expect "没有在等确认的：说明一下" 0 "没有在等确认的改动" ip-confirm

fresh rocky; echo NetworkManager >>"$FAKE/active"; export NEW_IP=10.0.0.88 GATEWAY=10.0.0.254 DNS_SERVERS="8.8.8.8 1.1.1.1"
expect "换成别的地址（没写前缀就沿用现在的）" 0 "10.0.0.50/24 → 10.0.0.88/24" ip-static
check "用填的网关和 DNS" has "$CALLS" "ipv4.addresses 10.0.0.88/24 ipv4.gateway 10.0.0.254 ipv4.dns 8.8.8.8,1.1.1.1"
check "先定自动改回去，后记等待标记" before "nmcli connection modify System eth0 ipv4.method manual" "systemd-run"
check "提示连接会断、要改连接地址" /bin/bash -c 'printf "%s" "$1" | grep -q "把这台服务器的连接地址改成 10.0.0.88"' _ "$OUT"
expect "新地址还没生效时确认：拒绝" 1 "新设置还没生效" ip-confirm
check "拒绝时定时器没停" /bin/bash -c '! grep -q "stop qimen-ip-rollback.timer" <(sed -n "/ip-confirm/,\$p" "$1") && [ -e "$2/ip-pending" ]' _ "$CALLS" "$ST"
echo "eth0 10.0.0.88/24 10.0.0.254 static" >"$FAKE/net"
expect "新地址生效后确认" 0 "固定用 10.0.0.88/24" ip-confirm

fresh rocky; echo NetworkManager >>"$FAKE/active"; export NEW_IP=10.0.0.88/24
FAKE_PING_OK=1 expect "新地址已经有机器在用：拒绝" 1 "已经有别的机器在用" ip-static
QIMEN_NODES=$'10.0.0.50 22 host\n10.0.0.51 22 host' expect "多台服务器时不能填同一个新地址" 1 "不能给它们填同一个新地址" ip-static
NEW_IP=10.0.0.300/24 expect "地址不合法：拒绝" 1 "要写成 10.0.0.11/24" ip-static
NEW_IP=10.0.0.88/33 expect "前缀不合法：拒绝" 1 "要写成 10.0.0.11/24" ip-static
GATEWAY=abc expect "网关不合法：拒绝" 1 "不是一个 IP" ip-static
DNS_SERVERS="8.8.8.8 x" expect "DNS 不合法：拒绝" 1 "不是一个 IP" ip-static
IFACE='eth0;x' expect "网卡名有怪字符：拒绝" 1 "不对" ip-static
FAKE_NM_CON=-- expect "NetworkManager 没管这块网卡：拒绝" 1 "没有在管网卡" ip-static
check "这些情况都没改设置、没定定时器、没留等待标记" /bin/bash -c '! grep -Eq "connection modify|systemd-run" "$1" && [ ! -e "$2/ip-pending" ]' _ "$CALLS" "$ST"
FAKE_TIMER_FAIL=1 expect "定不了自动改回去：不改，撤掉刚写的" 1 "刚写的配置已经撤掉" ip-static
check "设置恢复成原来的（自动获取），没留等待标记" /bin/bash -c 'tail -1 "$1" | grep -q "nmcli connection modify System eth0 ipv4.method auto" && [ ! -e "$2/ip-pending" ] && [ ! -e "$2/ip-apply.cmd" ]' _ "$CALLS" "$ST"
: >"$CALLS"
FAKE_NM_REJECT=1 expect "NetworkManager 不接受：改回去" 1 "不接受这组设置" ip-static
check "没定定时器、没留等待标记" /bin/bash -c '! grep -q systemd-run "$1" && [ ! -e "$2/ip-pending" ]' _ "$CALLS" "$ST"
fresh rocky; echo NetworkManager >>"$FAKE/active"; export QIMEN_FIELD_IP=10.0.0.61/24 QIMEN_FIELD_GATEWAY=10.0.0.2 QIMEN_NODES=$'10.0.0.50 22 host\n10.0.0.51 22 host'
expect "多台时用服务器表里各自填的地址" 0 "→ 10.0.0.61/24，网关 10.0.0.2" ip-static
fresh rocky
expect "认不出网络由谁管：拒绝" 1 "认不出这台服务器的网络是谁在管" ip-static
fresh rocky; echo NetworkManager >>"$FAKE/active"; mv "$BIN/systemd-run" "$BIN/systemd-run.off"
expect "没有 systemd-run：不改" 1 "没有 systemd-run" ip-static
mv "$BIN/systemd-run.off" "$BIN/systemd-run"

echo "== 改成固定 IP（netplan） =="
fresh ubuntu 22.04; mkdir -p "$R/etc/netplan"; echo "network: {version: 2}" >"$R/etc/netplan/50-cloud-init.yaml"; export NEW_IP=10.0.0.77/24
expect "Ubuntu 22.04：写 netplan 配置" 0 "由 netplan 管" ip-static
Y="$R/etc/netplan/99-qimen-static.yaml"
check "配置内容（新写法的默认路由）" /bin/bash -c 'grep -q "^    eth0:$" "$1" && grep -q "dhcp4: false" "$1" && grep -q "addresses: \[10.0.0.77/24\]" "$1" && grep -q "to: default" "$1" && grep -q "via: 10.0.0.1" "$1" && grep -q "addresses: \[223.5.5.5, 114.114.114.114\]" "$1" && ! grep -q gateway4 "$1"' _ "$Y"
check "先检查配置、再定自动改回去" before "netplan generate" "systemd-run"
check "改回去 = 删掉这个文件再 netplan apply" /bin/bash -c 'grep -q "rm -f .*99-qimen-static.yaml" "$1" && grep -qx "netplan apply" "$1"' _ "$ST/ip-rollback.sh"
check "原有的 netplan 文件没动" /bin/bash -c '[ "$(cat "$1")" = "network: {version: 2}" ]' _ "$R/etc/netplan/50-cloud-init.yaml"
check "生效的动作是 netplan apply" /bin/bash -c '[ "$(cat "$1")" = "netplan apply" ]' _ "$ST/ip-apply.cmd"
fresh ubuntu 20.04; mkdir -p "$R/etc/netplan"; echo "network: {version: 2}" >"$R/etc/netplan/50-cloud-init.yaml"
expect "Ubuntu 20.04：用老写法" 0 "由 netplan 管" ip-static
check "老版本用 gateway4" /bin/bash -c 'grep -q "gateway4: 10.0.0.1" "$1" && ! grep -q "to: default" "$1"' _ "$Y"
fresh ubuntu 22.04; mkdir -p "$R/etc/netplan"; echo "network: {version: 2}" >"$R/etc/netplan/50-cloud-init.yaml"
FAKE_NETPLAN_FAIL=1 expect "netplan 不接受：撤掉" 1 "netplan 不接受这份配置" ip-static
check "没留下文件、没定定时器、没留等待标记" /bin/bash -c '[ ! -e "$1" ] && ! grep -q systemd-run "$2" && [ ! -e "$3/ip-pending" ]' _ "$Y" "$CALLS" "$ST"
echo "# 以前的" >"$Y"
FAKE_TIMER_FAIL=1 expect "定不了自动改回去：恢复以前那份" 1 "刚写的配置已经撤掉" ip-static
check "以前那份还在" /bin/bash -c '[ "$(cat "$1")" = "# 以前的" ]' _ "$Y"
expect "以前改过一次的：改回去 = 恢复以前那份" 0 "由 netplan 管" ip-static
check "改回脚本里是恢复而不是删除" /bin/bash -c 'grep -q "netplan-prev.yaml" "$1" && ! grep -q "^rm -f .*99-qimen" "$1"' _ "$ST/ip-rollback.sh"

# ---------------- 主机名 / 时区 / 对时 / 公钥 / 禁止密码登录 用到的假命令 ----------------
mk hostname <<'EOF2'
#!/bin/bash
cat "$FAKE/hostname" 2>/dev/null
EOF2
mk hostnamectl <<'EOF2'
#!/bin/bash
echo "hostnamectl $*" >>"$CALLS"
[ -z "${FAKE_HOSTNAMECTL_FAIL:-}" ] || exit 1
[ "$1" = set-hostname ] && echo "$2" >"$FAKE/hostname"
exit 0
EOF2
mk timedatectl <<'EOF2'
#!/bin/bash
echo "timedatectl $*" >>"$CALLS"
case "$1" in
  show) cat "$FAKE/tz" 2>/dev/null ;;
  set-timezone) echo "$2" >"$FAKE/tz" ;;
esac
exit 0
EOF2
mk chronyc <<'EOF2'
#!/bin/bash
echo "Reference ID    : CB6B0658 (ntp.aliyun.com)"
echo "System time     : 0.000012345 seconds fast of NTP time"
EOF2
# passwd -S root：第二栏是状态（P 有密码 / L 锁着）
mk passwd <<'EOF2'
#!/bin/bash
echo "passwd $*" >>"$CALLS"
[ "$1" = -S ] && echo "$2 ${FAKE_ROOT_ST:-P} 2026-01-01 0 99999 7 -1"
exit 0
EOF2
mk groupadd <<'EOF2'
#!/bin/bash
echo "groupadd $*" >>"$CALLS"
EOF2
mk getent <<'EOF2'
#!/bin/bash
[ "$1" = passwd ] && grep "^$2:" "$FAKE/passwd"
EOF2
mk chown <<'EOF2'
#!/bin/bash
echo "chown $*" >>"$CALLS"
EOF2
# sshd -T 里的「允不允许密码登录」：以配置里先出现的为准
cat >"$TMP/sshd.patch" <<'EOF2'
pw=$(awk 'tolower($1)=="passwordauthentication"{print $2; exit}' "$f")
[ -n "$pw" ] || pw=$(cat "$QIMEN_TEST_ROOT"/etc/ssh/sshd_config.d/*.conf 2>/dev/null | awk 'tolower($1)=="passwordauthentication"{print $2; exit}')
echo "passwordauthentication ${pw:-${FAKE_PWAUTH:-yes}}"
EOF2
grep -v '^echo "passwordauthentication' "$BIN/sshd" >"$BIN/sshd.new"; cat "$TMP/sshd.patch" >>"$BIN/sshd.new"; mv -f "$BIN/sshd.new" "$BIN/sshd"; chmod +x "$BIN/sshd"
more_env() {
  unset NEW_HOSTNAME TZ_NAME NTP_SERVERS SSH_PUBKEY QIMEN_NODE_AUTH QIMEN_FIELD_HOSTNAME FAKE_HOSTNAMECTL_FAIL
  echo old-name >"$FAKE/hostname"; echo UTC >"$FAKE/tz"
  printf 'root:x:0:0:root:/root:/bin/bash\ndeploy:x:1000:1000::/home/deploy:/bin/bash\n' >"$FAKE/passwd"; printf 'root\ndeploy\n' >"$FAKE/users"
  mkdir -p "$R/usr/share/zoneinfo/Asia" "$R/root" "$R/home/deploy"; : >"$R/usr/share/zoneinfo/Asia/Shanghai"
  printf '127.0.0.1 localhost\n' >"$R/etc/hosts"
}

echo "== 修改主机名 =="
fresh rocky; more_env; export NEW_HOSTNAME=db-prod-01
expect "改主机名" 0 "old-name → db-prod-01" hostname
check "调了 hostnamectl，/etc/hosts 里加了自己" /bin/bash -c 'grep -q "hostnamectl set-hostname db-prod-01" "$1" && grep -qx "127.0.1.1 db-prod-01" "$2"' _ "$CALLS" "$R/etc/hosts"
: >"$CALLS"
expect "再做一遍：已经是了" 0 "主机名已经是 db-prod-01" hostname
check "没有重复改、/etc/hosts 没有重复加" /bin/bash -c '! grep -q set-hostname "$1" && [ "$(grep -c db-prod-01 "$2")" = 1 ]' _ "$CALLS" "$R/etc/hosts"
for bad in '-abc' 'a_b' 'a b' 'a..b' 'abc-' 'a;reboot'; do
  NEW_HOSTNAME="$bad" expect "主机名「${bad}」：拒绝" 1 "不对" hostname
done
check "不合法的名字没有交给 hostnamectl" hasnt "$CALLS" set-hostname
QIMEN_NODES=$'10.0.0.50 22 host\n10.0.0.51 22 host' expect "多台服务器时不能起同一个名字" 1 "不能给它们起同一个主机名" hostname
unset NEW_HOSTNAME
expect "没填：不动" 0 "没有填主机名" hostname
QIMEN_FIELD_HOSTNAME=web-02 QIMEN_NODES=$'10.0.0.50 22 host\n10.0.0.51 22 host' expect "多台时用服务器表里各自填的" 0 "→ web-02" hostname
NEW_HOSTNAME=x1 FAKE_HOSTNAMECTL_FAIL=1 expect "系统拒绝：报错" 1 "改主机名失败" hostname

echo "== 设置时区 =="
fresh rocky; more_env
expect "默认改成 Asia/Shanghai" 0 "UTC → Asia/Shanghai" timezone
check "调了 timedatectl set-timezone" has "$CALLS" "timedatectl set-timezone Asia/Shanghai"
: >"$CALLS"
expect "再做一遍：已经是了" 0 "时区已经是 Asia/Shanghai" timezone
check "没有重复改" hasnt "$CALLS" set-timezone
TZ_NAME=Mars/Olympus expect "不认识的时区：拒绝" 1 "不认识时区" timezone
TZ_NAME=../../etc/passwd expect "时区里有 ..：拒绝" 1 "不对" timezone
TZ_NAME='Asia/Shanghai;id' expect "时区里有怪字符：拒绝" 1 "不对" timezone
check "这几种情况都没改" hasnt "$CALLS" set-timezone

echo "== 对时 =="
fresh rocky; more_env; export NTP_SERVERS="ntp.aliyun.com 10.0.0.1"; echo chrony >"$FAKE/repo"
# 没装时 command -v chronyd 找不到；装的时候放出来
mk yum <<'EOF2'
#!/bin/bash
echo "yum $*" >>"$CALLS"
case " $* " in *" install "*" chrony "*) printf '#!/bin/bash\nexit 0\n' >"$(dirname "$0")/chronyd"; chmod +x "$(dirname "$0")/chronyd" ;; esac
exit 0
EOF2
cp "$BIN/yum" "$BIN/dnf"; rm -f "$BIN/chronyd"
printf '# 系统自带\npool 2.rocky.pool.ntp.org iburst\nserver old.example.com\ndriftfile /var/lib/chrony/drift\n' >"$R/etc/chrony.conf"; cp "$R/etc/chrony.conf" "$TMP/chrony.orig"
expect "没装：安装、写配置、启动" 0 "chrony 已启动" timesync
check "原来的对时服务器注释掉，换成填的；别的配置不动" /bin/bash -c 'grep -qx "#pool 2.rocky.pool.ntp.org iburst" "$1" && grep -qx "#server old.example.com" "$1" && grep -qx "server ntp.aliyun.com iburst" "$1" && grep -qx "server 10.0.0.1 iburst" "$1" && grep -qx "driftfile /var/lib/chrony/drift" "$1"' _ "$R/etc/chrony.conf"
check "原配置有备份；设了开机启动" /bin/bash -c 'cmp -s "$1"/chrony.conf.2* "$2" && grep -q "systemctl enable chronyd" "$3"' _ "$ST" "$TMP/chrony.orig" "$CALLS"
: >"$CALLS"; cp "$R/etc/chrony.conf" "$TMP/chrony.1"
expect "再做一遍：配置没变，不重启" 0 "配置没有变化" timesync
check "文件一字没变、没有重启" /bin/bash -c 'cmp -s "$1" "$2" && ! grep -q restart "$3"' _ "$R/etc/chrony.conf" "$TMP/chrony.1" "$CALLS"
export NTP_SERVERS="time.example.org"
expect "换对时服务器：整段替换并重启" 0 "已按新配置重启" timesync
check "只剩新的那一个，没有越堆越多" /bin/bash -c '[ "$(grep -c "^server " "$1")" = 1 ] && grep -qx "server time.example.org iburst" "$1" && [ "$(grep -c ">>> qimen" "$1")" = 1 ]' _ "$R/etc/chrony.conf"
cp "$R/etc/chrony.conf" "$TMP/chrony.2"; unset NTP_SERVERS; : >"$CALLS"
expect "对时服务器留空：不改配置" 0 "配置没有变化" timesync
check "配置没动（留空）" cmp -s "$R/etc/chrony.conf" "$TMP/chrony.2"
NTP_SERVERS='a.com;id' expect "对时服务器有怪字符：拒绝" 1 "不对" timesync
fresh ubuntu; more_env; export NTP_SERVERS="ntp.aliyun.com"; printf '#!/bin/bash\nexit 0\n' >"$BIN/chronyd"; chmod +x "$BIN/chronyd"; mkdir -p "$R/etc/chrony"; echo "pool ntp.ubuntu.com iburst" >"$R/etc/chrony/chrony.conf"
expect "Ubuntu：配置在 /etc/chrony/，服务叫 chrony" 0 "chrony 已启动" timesync
check "Ubuntu 的路径和服务名" /bin/bash -c 'grep -qx "server ntp.aliyun.com iburst" "$1" && grep -q "systemctl start chrony$" "$2"' _ "$R/etc/chrony/chrony.conf" "$CALLS"

echo "== 下发 SSH 公钥 =="
fresh rocky; more_env; export TARGET_USER=deploy SSH_PUBKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= me@laptop"
AK="$R/home/deploy/.ssh/authorized_keys"
expect "加公钥" 0 "已把 1 把公钥加给用户 deploy" ssh-key
check "写进 authorized_keys，属主改给这个用户" /bin/bash -c '[ "$(cat "$1")" = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= me@laptop" ] && grep -q "chown -R deploy" "$2"' _ "$AK" "$CALLS"
check "目录 700、文件 600" /bin/bash -c '[ "$(stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1")" = 700 ] && [ "$(stat -f %Lp "$2" 2>/dev/null || stat -c %a "$2")" = 600 ]' _ "$R/home/deploy/.ssh" "$AK"
expect "再加一遍：已经有了" 0 "已经有这把公钥了" ssh-key
SSH_PUBKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= 换了个备注" expect "同一把钥匙换了备注：也算已经有" 0 "已经有这把公钥了" ssh-key
check "没有重复加" /bin/bash -c '[ "$(wc -l <"$1" | tr -d " ")" = 1 ]' _ "$AK"
printf 'ssh-rsa AAAAold old' >"$AK"
expect "原文件末尾没有换行：不和上一把连成一行" 0 "已把 1 把公钥加给用户" ssh-key
check "两把各占一行" /bin/bash -c '[ "$(sed -n 1p "$1")" = "ssh-rsa AAAAold old" ] && [ "$(sed -n 2p "$1")" = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= me@laptop" ]' _ "$AK"
cp "$AK" "$TMP/ak.orig"
SSH_PUBKEY="-----BEGIN OPENSSH PRIVATE KEY-----" expect "填的是私钥：拒绝并提醒" 1 "不是私钥" ssh-key
SSH_PUBKEY="ssh-ed25519 not*base64" expect "内容不对：拒绝" 1 "公钥的内容不对" ssh-key
SSH_PUBKEY="ssh-ed25519 BBBBabc" expect "不以 AAAA 开头：拒绝" 1 "AAAA" ssh-key
SSH_PUBKEYS=$'ssh-ed25519 AAAAnew1 k1\nssh-bogus AAAAnew4' expect "多行里有一把不对：一把都不加" 1 "第 2 把公钥开头不认识" ssh-key
TARGET_USER=ghost expect "用户不存在：拒绝" 1 "没有用户 ghost" ssh-key
check "这几种情况文件都没动" cmp -s "$AK" "$TMP/ak.orig"
SSH_PUBKEYS=$'ssh-ed25519 AAAAnew1 k1\nssh-rsa AAAAnew2 k2' expect "一次贴多行：都加上" 0 "已把 2 把公钥加给用户 deploy" ssh-key
check "两把各占一行、都在" /bin/bash -c 'grep -qxF "ssh-ed25519 AAAAnew1 k1" "$1" && grep -qxF "ssh-rsa AAAAnew2 k2" "$1"' _ "$AK"

echo "== 禁止密码登录 =="
fresh rocky; more_env; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
export QIMEN_NODE_AUTH=password
expect "Qimen 是用密码登录的：拒绝" 1 "是用密码登录这台服务器的" ssh-password-off
export QIMEN_NODE_AUTH=interactive
expect "键盘交互也算密码：拒绝" 1 "是用密码登录这台服务器的" ssh-password-off
unset QIMEN_NODE_AUTH
expect "不知道怎么登录的：拒绝" 1 "是用密码登录这台服务器的" ssh-password-off
check "拒绝时配置没动、没有重新加载" /bin/bash -c 'cmp -s "$1" "$2" && ! grep -q reload "$3"' _ "$R/etc/ssh/sshd_config" "$TMP/sshd.orig" "$CALLS"
export QIMEN_NODE_AUTH=key
expect "用私钥登录的：关掉密码登录" 0 "已经不允许密码登录" ssh-password-off
check "写在配置最前面，原内容还在，重新加载了" /bin/bash -c '[ "$(sed -n 1p "$1")" = "PasswordAuthentication no" ] && grep -q "PermitRootLogin yes" "$1" && grep -q "systemctl reload sshd" "$2"' _ "$R/etc/ssh/sshd_config" "$CALLS"
check "原配置有备份" /bin/bash -c 'cmp -s "$1"/sshd_config.2* "$2"' _ "$ST" "$TMP/sshd.orig"
: >"$CALLS"
expect "再做一遍：已经关了" 0 "已经不允许密码登录了" ssh-password-off
check "没有再改" hasnt "$CALLS" reload
fresh rocky; more_env; export QIMEN_NODE_AUTH=agent; mkdir -p "$R/etc/ssh/sshd_config.d"
printf 'Include /etc/ssh/sshd_config.d/*.conf\nPasswordAuthentication yes\n' >"$R/etc/ssh/sshd_config"; echo "PasswordAuthentication yes" >"$R/etc/ssh/sshd_config.d/50-cloud-init.conf"
expect "云厂商在 sshd_config.d 里写了允许：照样关得掉" 0 "已经不允许密码登录" ssh-password-off
check "我们的那一行排在 Include 前面" /bin/bash -c '[ "$(sed -n 1p "$1")" = "PasswordAuthentication no" ]' _ "$R/etc/ssh/sshd_config"
fresh rocky; more_env; export QIMEN_NODE_AUTH=key; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_RELOAD_FAIL=1 expect "重新加载失败：改回去" 1 "配置已经改回去" ssh-password-off
check "配置改回去了（禁止密码登录）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_SSHD_FAIL=1 expect "查不出现在的设置：不动" 1 "查不出 SSH 现在允不允许密码登录" ssh-password-off
check "配置没动（查不出）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"

echo "== 工具组 =="
fresh ubuntu
printf 'curl\nwget\nvim\ntar\nunzip\nzip\nrsync\nextra\n' >"$FAKE/repo"
TOOLS_PRESETS="basic" TOOLS="curl extra" expect "预设 basic + 自定义：合起来装，重复的只装一次" 0 "这次装上： curl wget vim tar unzip zip rsync extra" tools
check "curl 只装了一次（去重了）" /bin/bash -c '[ "$(grep -c "^apt-get install .* curl$" "$1")" = 1 ]' _ "$CALLS"
TOOLS_PRESETS=weird expect "不认识的工具组：拒绝" 1 "不认识的工具组" tools
fresh ubuntu
expect "没有工具组也没有自定义：不动" 0 "没有选工具组" tools

echo "== Docker 选项（daemon.json） =="
fresh ubuntu
export REGISTRY_MIRROR="https://a.example https://b.example" DOCKER_LOG_MAX_SIZE=100m DOCKER_LOG_MAX_FILE=3 DOCKER_ADDRESS_POOLS="172.30.0.0/16/24" DOCKER_IPTABLES=false
expect "把镜像加速、日志轮转、地址池、iptables 写进 daemon.json" 0 "已写入" docker
DJ="$R/etc/docker/daemon.json"
check "daemon.json 是合法 JSON" python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$DJ"
check "各项都在" /bin/bash -c '
  grep -q "\"registry-mirrors\": \[\"https://a.example\", \"https://b.example\"\]" "$1" &&
  grep -q "\"live-restore\": true" "$1" &&
  grep -q "\"max-size\": \"100m\", \"max-file\": \"3\"" "$1" &&
  grep -q "\"base\": \"172.30.0.0/16\", \"size\": 24" "$1" &&
  grep -q "\"iptables\": false" "$1"' _ "$DJ"
fresh ubuntu
FAKE_DOCKER_ROOT=/var/lib/docker DOCKER_DATA_ROOT=/data/docker expect "已经装过 Docker：不改数据目录并说明" 0 "没有改成 /data/docker" docker
check "daemon.json 里没有 data-root" hasnt "$R/etc/docker/daemon.json" data-root
fresh ubuntu
FAKE_DOCKER_ROOT=/data/docker DOCKER_DATA_ROOT=/data/docker expect "数据目录本来就是它：写进去" 0 "已写入" docker
check "有 data-root" has "$R/etc/docker/daemon.json" '"data-root": "/data/docker"'
fresh ubuntu; mkdir -p "$R/etc/docker"; printf '{"x":1}\n' >"$R/etc/docker/daemon.json"
REGISTRY_MIRROR=https://m.example expect "已经有 daemon.json：不动" 0 "没有改动" docker
check "文件没动" /bin/bash -c '[ "$(cat "$1")" = "{\"x\":1}" ]' _ "$R/etc/docker/daemon.json"
DOCKER_ADDRESS_POOLS=172.30.0.0/16 expect "地址池少写一段：拒绝" 1 "地址池写成" docker
DOCKER_LOG_MAX_SIZE=100 expect "日志大小没写单位：拒绝" 1 "单位" docker
DOCKER_IPTABLES=maybe expect "iptables 选项不对：拒绝" 1 "只能是" docker
fresh ubuntu; echo deploy >>"$FAKE/users"
DOCKER_GROUP_USER=deploy expect "把用户加进 docker 组" 0 "已把 deploy 加进 docker 组" docker
check "usermod 调了" /bin/bash -c 'grep -q "usermod -aG docker deploy" "$1"' _ "$CALLS"
DOCKER_GROUP_USER=deploy expect "已经在组里：不再加" 0 "已经在 docker 组里" docker
DOCKER_GROUP_USER=ghost expect "用户不存在：拒绝" 1 "没有用户 ghost" docker
fresh ubuntu; touch "$FAKE/no-compose"
COMPOSE_STANDALONE_URL=https://example.com/docker-compose expect "Compose 插件装不上：下载独立版放进插件目录" 0 "已放到" docker
check "可执行" test -x "$R/usr/local/lib/docker/cli-plugins/docker-compose"
fresh ubuntu; touch "$FAKE/no-compose"
FAKE_CURL_FAIL=1 COMPOSE_STANDALONE_URL=https://example.com/docker-compose expect "下载失败：说明、不当作成功" 0 "没下载下来" docker

echo "== 防火墙：按服务、限来源、列出、关闭 =="
fresh rocky; echo firewalld >>"$FAKE/active"
FIREWALL_SERVICES="https mysql" expect "按服务放行：换成端口" 0 "443/tcp 3306/tcp" fw-open
check "firewalld 加了端口" /bin/bash -c 'grep -qx "443/tcp" "$1" && grep -qx "3306/tcp" "$1"' _ "$FAKE/fw-ports"
fresh rocky; echo firewalld >>"$FAKE/active"
FIREWALL_PORTS=80/tcp FIREWALL_FROM="10.0.0.0/8 192.168.1.10" expect "限来源：走 rich rule" 0 "只让 10.0.0.0/8 192.168.1.10 访问" fw-open
check "没有直接放行所有来源" hasnt "$FAKE/fw-ports" 80/tcp
check "rich rule 两条都对" /bin/bash -c '[ "$(wc -l <"$1" | tr -d " ")" = 2 ] && grep -qF "source address=10.0.0.0/8 port port=80 protocol=tcp" "$1" && grep -qF "source address=192.168.1.10 port port=80 protocol=tcp" "$1"' _ "$FAKE/fw-rich"
fresh ubuntu; touch "$FAKE/ufw-on"
FIREWALL_SERVICES=mqtt FIREWALL_FROM=10.1.0.0/16 expect "ufw：限来源放行" 0 "只让 10.1.0.0/16 访问" fw-open
check "ufw 的写法" /bin/bash -c 'grep -q "allow from 10.1.0.0/16 to any port 1883 proto tcp" "$1"' _ "$CALLS"
FIREWALL_SERVICES=telnet expect "不认识的服务名：拒绝" 1 "不认识的预设服务" fw-open
fresh rocky; echo firewalld >>"$FAKE/active"; printf '80/tcp\n443/tcp\n' >"$FAKE/fw-ports"
FIREWALL_PORTS="80/tcp 443/tcp" expect "关闭端口" 0 "已在 firewalld 里移除" fw-close
check "两个都移掉了（参数里写的都是要关的）" /bin/bash -c '! grep -qx "80/tcp" "$1" && ! grep -qx "443/tcp" "$1"' _ "$FAKE/fw-ports"
fresh rocky; echo firewalld >>"$FAKE/active"; echo 80/tcp >"$FAKE/fw-ports"; echo "rule family=ipv4 source address=10.0.0.0/8 port port=80 protocol=tcp accept" >"$FAKE/fw-rich"
expect "列出防火墙规则" 0 "限来源的规则：" fw-list
check "端口和 rich rule 都列出来了" /bin/bash -c 'printf "%s" "$1" | grep -q "80/tcp" && printf "%s" "$1" | grep -q "source address=\"10.0.0.0/8\""' _ "$OUT"

echo "== SSH 选项（drop-in） =="
fresh rocky; mkdir -p "$R/etc/ssh/sshd_config.d"
printf 'Include /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin yes\n' >"$R/etc/ssh/sshd_config"
export SSH_PERMIT_ROOT_LOGIN=prohibit-password SSH_MAX_AUTH_TRIES=3 SSH_CLIENT_ALIVE_INTERVAL=60 SSH_EXTRA=$'AllowUsers deploy\nX11Forwarding no'
D="$R/etc/ssh/sshd_config.d/10-qimen.conf"
expect "写 SSH 选项并生效" 0 "SSH 选项已生效" sshd
check "内容对" /bin/bash -c 'grep -qx "PermitRootLogin prohibit-password" "$1" && grep -qx "MaxAuthTries 3" "$1" && grep -qx "ClientAliveInterval 60" "$1" && grep -qx "AllowUsers deploy" "$1" && grep -qx "X11Forwarding no" "$1"' _ "$D"
check "先检查后重新加载了" /bin/bash -c 'grep -q "sshd -t" "$1" && grep -q "systemctl reload sshd" "$1"' _ "$CALLS"
cp "$D" "$TMP/dropin.good"
SSH_EXTRA="Port 2222" expect "自定义里写 Port：拒绝" 1 "不要写 Port" sshd
SSH_EXTRA="Match User x" expect "自定义里写 Match：拒绝" 1 "Match / Include" sshd
SSH_MAX_AUTH_TRIES=abc expect "要数字的地方填了字母：拒绝" 1 "要填数字" sshd
SSH_EXTRA="BROKEN" expect "sshd 不接受：改回去" 1 "已经改回去了" sshd
check "改回了好的那份" cmp -s "$D" "$TMP/dropin.good"
unset SSH_PERMIT_ROOT_LOGIN SSH_MAX_AUTH_TRIES SSH_CLIENT_ALIVE_INTERVAL SSH_EXTRA
expect "全部清空：删掉 drop-in、恢复默认" 0 "恢复默认" sshd
check "文件删了" test ! -f "$D"

echo "== Nginx 站点 =="
fresh ubuntu
export SITE_NAME=web SITE_DOMAIN=www.example.com SITE_TYPE=static SITE_ROOT=/srv/web SITE_PORT=80
F="$R/etc/nginx/conf.d/web.conf"
expect "生成静态站点" 0 "站点 web 已生效" nginx-site
check "server_name / root / try_files" /bin/bash -c 'grep -q "server_name www.example.com;" "$1" && grep -q "root /srv/web;" "$1" && grep -q "try_files" "$1"' _ "$F"
fresh ubuntu
printf -- '-----BEGIN CERTIFICATE-----\nx\n-----END CERTIFICATE-----\n' >"$ST/upload/web.crt"
printf -- '-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----\n' >"$ST/upload/web.key"
SITE_NAME=web SITE_TYPE=proxy SITE_BACKEND=127.0.0.1:8080 SITE_TLS=true SITE_TLS_CERT=web.crt SITE_TLS_KEY=web.key expect "HTTPS 站点：跳转、证书、反代" 0 "HTTPS 端口 443" nginx-site
check "配置内容对" /bin/bash -c 'grep -q "return 301 https://\$host\$request_uri;" "$1" && grep -q "ssl_certificate /etc/nginx/qimen-certs/web.crt;" "$1" && grep -q "proxy_pass http://127.0.0.1:8080;" "$1"' _ "$F"
check "证书和私钥复制到 qimen-certs（证书 644、私钥 600）" /bin/bash -c '[ "$(stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1")" = 644 ] && [ "$(stat -f %Lp "$2" 2>/dev/null || stat -c %a "$2")" = 600 ]' _ "$R/etc/nginx/qimen-certs/web.crt" "$R/etc/nginx/qimen-certs/web.key"
SITE_NAME=p SITE_TYPE=proxy SITE_BACKEND= expect "反向代理没填后端：拒绝" 1 "要填后端地址" nginx-site
SITE_NAME="../etc" expect "站点名字不合法：拒绝" 1 "只能用字母" nginx-site
SITE_NAME=web SITE_TLS=true SITE_TLS_CERT=same.pem SITE_TLS_KEY=same.pem expect "证书和私钥同名：拒绝" 1 "文件名不能一样" nginx-site
fresh ubuntu; echo "BROKEN" >"$R/etc/nginx/conf.d/broken.conf"
SITE_NAME=web expect "Nginx 检查不过：改回去" 1 "已经改回去了" nginx-site
check "站点文件没留下" test ! -f "$R/etc/nginx/conf.d/web.conf"
unset SITE_NAME SITE_DOMAIN SITE_TYPE SITE_ROOT SITE_BACKEND SITE_PORT SITE_TLS SITE_TLS_CERT SITE_TLS_KEY

echo "== swap =="
fresh ubuntu
export SWAP_SIZE=64M
expect "建 64M swap" 0 "swap 已启用：64M" swap
check "写进 fstab（带标记）" has "$R/etc/fstab" "# qimen-swap"
check "文件权限 600" /bin/bash -c '[ "$(stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1")" = 600 ]' _ "$R/swapfile_qimen"
expect "再执行：大小没变，不动" 0 "已经是 64M" swap
SWAP_SIZE=128M expect "改大小" 0 "swap 已启用：128M" swap
SWAP_SIZE=0 expect "关掉" 0 "swap 已关闭" swap
check "文件删了、fstab 里没有标记了" /bin/bash -c '[ ! -f "$1/swapfile_qimen" ] && ! grep -q qimen-swap "$1/etc/fstab"' _ "$R"
SWAP_SIZE=32M expect "太小：拒绝" 1 "至少 64M" swap
SWAP_SIZE=big expect "写法不对：拒绝" 1 "写法不对" swap

echo "== 内核参数 / 资源上限 / hosts / 自定义脚本 =="
fresh ubuntu
SYSCTL_EXTRA=$'vm.swappiness=10\nnet.ipv4.tcp_tw_reuse=1' expect "写内核参数并当场生效" 0 "自定义内核参数已生效" sysctl-extra
SY="$R/etc/sysctl.d/99-qimen-extra.conf"
check "文件内容对" /bin/bash -c 'grep -qx "vm.swappiness=10" "$1" && grep -qx "net.ipv4.tcp_tw_reuse=1" "$1"' _ "$SY"
check "调用了 sysctl -e -p" /bin/bash -c 'grep -q "sysctl -q -e -p" "$1"' _ "$CALLS"
SYSCTL_EXTRA="vm.swappiness 10" expect "缺等号：拒绝，不留下坏文件" 1 "缺等号" sysctl-extra
check "原来的文件没被写坏" has "$SY" "vm.swappiness=10"
SYSCTL_EXTRA="" expect "清空：删掉文件" 0 "已清空" sysctl-extra
check "文件删了" test ! -f "$SY"
fresh ubuntu
LIMITS_NOFILE=1048576 LIMITS_NPROC=65535 expect "写资源上限" 0 "资源上限已写入" limits
LI="$R/etc/security/limits.d/99-qimen.conf"
check "四行都在" /bin/bash -c 'grep -qx "\* soft nofile 1048576" "$1" && grep -qx "\* hard nofile 1048576" "$1" && grep -qx "\* soft nproc 65535" "$1" && grep -qx "\* hard nproc 65535" "$1"' _ "$LI"
LIMITS_NOFILE="" LIMITS_NPROC="" expect "清空：恢复默认" 0 "已恢复默认" limits
check "文件删了" test ! -f "$LI"
fresh ubuntu; printf '127.0.0.1 localhost\n' >"$R/etc/hosts"
HOSTS_EXTRA=$'10.0.0.11 db01 db01.internal\n10.0.0.12 db02' expect "写 hosts 段" 0 "自定义解析已写进" hosts-extra
check "原有行还在、段里有两条" /bin/bash -c 'grep -qx "127.0.0.1 localhost" "$1" && grep -qx "10.0.0.11 db01 db01.internal" "$1" && grep -qx "# >>> qimen hosts" "$1"' _ "$R/etc/hosts"
HOSTS_EXTRA=$'10.0.0.13 db03' expect "再写：整段替换" 0 "自定义解析已写进" hosts-extra
check "旧的没了、新的在" /bin/bash -c '! grep -q db01 "$1" && grep -qx "10.0.0.13 db03" "$1" && grep -qx "127.0.0.1 localhost" "$1"' _ "$R/etc/hosts"
HOSTS_EXTRA="badline" expect "写得不对：拒绝" 1 "每行「IP 名字" hosts-extra
HOSTS_EXTRA="" expect "清空：段去掉了" 0 "已清空" hosts-extra
check "段和内容都没了，原行还在" /bin/bash -c '! grep -q "qimen hosts" "$1" && ! grep -q db03 "$1" && grep -qx "127.0.0.1 localhost" "$1"' _ "$R/etc/hosts"
fresh ubuntu
CUSTOM_SCRIPT="touch $R/etc/custom-ran" expect "自定义脚本：跑" 0 "自定义脚本执行完毕" custom
check "真的执行了" test -f "$R/etc/custom-ran"
check "临时脚本删掉了" test ! -f "$ST/custom.sh"
CUSTOM_SCRIPT="exit 3" expect "脚本失败：如实报出来" 1 "自定义脚本失败（退出码 3）" custom
CUSTOM_SCRIPT="" expect "没填：拒绝" 1 "没有填要执行的脚本" custom

echo "== 自定义软件源文件 =="
fresh ubuntu
printf 'deb http://mirror.example/x jammy main\n' >"$ST/upload/mine.list"
REPO_FILE=mine.list expect "放自定义源、刷新索引" 0 "已放好自定义源" repo-file
check "文件在 sources.list.d" /bin/bash -c 'grep -q "mirror.example/x" "$1"' _ "$R/etc/apt/sources.list.d/qimen-custom.list"
REPO_FILE=mine.list REPO_FILE_NAME=my.list expect "按给定名字放" 0 "已放好" repo-file
check "my.list 在" test -f "$R/etc/apt/sources.list.d/my.list"
fresh ubuntu; printf 'x\n' >"$ST/upload/mine.list"
FAKE_REFRESH_FAIL=1 REPO_FILE=mine.list expect "源用不了：删掉并说清楚" 1 "已经改回去了" repo-file
check "没留下文件" test ! -f "$R/etc/apt/sources.list.d/qimen-custom.list"
REPO_FILE="" expect "没选文件：不动" 0 "没有选自定义源文件" repo-file
REPO_FILE_NAME="../x" REPO_FILE=mine.list expect "名字不合法：拒绝" 1 "只能用字母" repo-file

echo "== 检查：新加的那几项 =="
fresh rocky
mkdir -p "$R/etc/docker"; printf '{"live-restore": true}\n' >"$R/etc/docker/daemon.json"
expect "检查里列出 Qimen 写过的设置" 0 "== 系统设置（Qimen 写过的那几项） ==" check
check "列出 daemon.json 的内容" /bin/bash -c 'printf "%s" "$1" | grep -q "live-restore"' _ "$OUT"
fresh rocky
expect "没有 daemon.json 时说明用的是默认设置" 0 "daemon.json：没有" check


echo "== 复查出来的十处（回归） =="
# 1. ufw 上关闭端口：规则要对得上才删得掉；限来源的规则也要去掉；说「已移除」之前查过
fresh ubuntu; touch "$FAKE/ufw-on"
FIREWALL_PORTS=80 expect "ufw：先放行 80" 0 "已在 ufw 里放行" fw-open
FIREWALL_PORTS=80 expect "ufw：关闭 80" 0 "已在 ufw 里移除：80/tcp" fw-close
check "ufw 里真的没有 80/tcp 了" /bin/bash -c '! grep -q "^80/tcp " "$1"' _ "$FAKE/ufw-rules"
FIREWALL_PORTS=80 expect "ufw：再关一次：本来就没有" 0 "本来就没有放行：80/tcp" fw-close
FIREWALL_PORTS=3306 FIREWALL_FROM=10.0.0.0/8 expect "ufw：限来源放行 3306" 0 "只让 10.0.0.0/8 访问" fw-open
FIREWALL_PORTS=3306 expect "ufw：关闭 3306 时连限来源的规则一起去掉" 0 "已在 ufw 里移除：3306/tcp" fw-close
check "ufw 里没有 3306 的任何规则了" /bin/bash -c '! grep -q "^3306/tcp " "$1"' _ "$FAKE/ufw-rules"
fresh rocky; echo firewalld >>"$FAKE/active"
FIREWALL_PORTS=3306 FIREWALL_FROM="10.0.0.0/8 192.168.1.10" expect "firewalld：限来源放行两个来源" 0 "只让" fw-open
FIREWALL_PORTS=3306 FIREWALL_FROM=192.168.1.10 expect "firewalld：只去掉一个来源" 0 "只移除了来源 192.168.1.10 的规则" fw-close
check "另一个来源的规则还在" /bin/bash -c '[ "$(wc -l <"$1" | tr -d " ")" = 1 ] && grep -q "source address=10.0.0.0/8" "$1"' _ "$FAKE/fw-rich"
FIREWALL_PORTS=3306 expect "firewalld：不填来源 = 这个端口的限来源规则全去掉" 0 "已在 firewalld 里移除：3306/tcp" fw-close
check "限来源的规则一条不剩" /bin/bash -c '! grep -q . "$1"' _ "$FAKE/fw-rich"

# 2. 限来源放行：原来对所有来源开着的要收回；SSH 的端口不收；来源先全部校验
fresh rocky; echo firewalld >>"$FAKE/active"
FIREWALL_PORTS=3306 expect "先对所有来源放行 3306" 0 "所有来源" fw-open
FIREWALL_PORTS=3306 FIREWALL_FROM=10.0.0.0/8 expect "再限来源：收回原来的" 0 "已经收回：3306/tcp" fw-open
check "3306 不再对所有来源开着" /bin/bash -c '! grep -qx "3306/tcp" "$1"' _ "$FAKE/fw-ports"
check "限来源的规则加上了" has "$FAKE/fw-rich" "source address=10.0.0.0/8 port port=3306 protocol=tcp"
echo 22/tcp >>"$FAKE/fw-ports"
FIREWALL_SERVICES=ssh FIREWALL_FROM=10.0.0.0/8 expect "SSH 的端口：不收回，如实说明" 0 "仍然对所有来源开放" fw-open
check "22 还对所有来源开着" /bin/bash -c 'grep -qx "22/tcp" "$1"' _ "$FAKE/fw-ports"
fresh rocky; echo firewalld >>"$FAKE/active"
FIREWALL_PORTS=3306 FIREWALL_FROM="10.0.0.0/8 bad;addr" expect "第二个来源写错：一条都不加" 1 "限来源的写法不对" fw-open
check "没有加任何规则" /bin/bash -c '! grep -qs . "$1"' _ "$FAKE/fw-rich"
fresh ubuntu; touch "$FAKE/ufw-on"
FIREWALL_PORTS=6379 expect "ufw：先对所有来源放行 6379" 0 "所有来源" fw-open
FIREWALL_PORTS=6379 FIREWALL_FROM=10.0.0.0/8 expect "ufw：再限来源也收回" 0 "已经收回：6379/tcp" fw-open
check "ufw 里只剩限来源的那条" /bin/bash -c '[ "$(grep -c "^6379/tcp " "$1")" = 1 ] && grep -qx "6379/tcp 10.0.0.0/8" "$1"' _ "$FAKE/ufw-rules"

# 8. 关闭端口不能把 SSH 关在外面
fresh rocky; echo firewalld >>"$FAKE/active"; printf '22/tcp\n80/tcp\n' >"$FAKE/fw-ports"; cp "$FAKE/fw-ports" "$TMP/fw.orig"
FIREWALL_PORTS=22 expect "关 SSH 的端口：拒绝" 1 "SSH 正在用的端口 22" fw-close
FIREWALL_PORTS="80 20-30" expect "范围里包着 SSH 的端口：拒绝" 1 "SSH 正在用的端口 22" fw-close
FIREWALL_SERVICES=ssh expect "按服务名关 ssh：拒绝" 1 "SSH 正在用的端口" fw-close
echo 2222/tcp >>"$FAKE/fw-ports"; cp "$FAKE/fw-ports" "$TMP/fw.orig"
QIMEN_NODE_SSH_PORT=2222 FIREWALL_PORTS=2222 expect "Qimen 连进来的端口：拒绝" 1 "SSH 正在用的端口 2222" fw-close
SSH_CONNECTION="1.2.3.4 5555 10.0.0.50 2222" FIREWALL_PORTS=2222 expect "服务器看到的连接端口：拒绝" 1 "SSH 正在用的端口 2222" fw-close
FAKE_SSHD_FAIL=1 FIREWALL_PORTS=80 expect "查不出 SSH 端口：不动" 1 "查不出 SSH 现在用的端口" fw-close
check "这几次防火墙都没动" cmp -s "$FAKE/fw-ports" "$TMP/fw.orig"
FIREWALL_PORTS=2222 expect "没人在用的 2222：可以关" 0 "已在 firewalld 里移除：2222/tcp" fw-close
fresh rocky; echo firewalld >>"$FAKE/active"; printf 'Port 2222\n' >"$R/etc/ssh/sshd_config"
FIREWALL_SERVICES=ssh expect "改过 SSH 端口：服务名 ssh 指的是实际的端口" 0 "2222/tcp" fw-open
check "放行的是 2222 不是 22" /bin/bash -c 'grep -qx "2222/tcp" "$1" && ! grep -qx "22/tcp" "$1"' _ "$FAKE/fw-ports"

# 3. SSH 选项：主配置不读 sshd_config.d 的老系统、被更靠前的设置盖住、Port=2222 这种写法
# 主配置不读 sshd_config.d 的老系统（CentOS 7 / 8……）：写进主配置最前面 Qimen 自己的一段里
fresh rocky; printf '# sshd 配置\nPermitRootLogin yes\nX11Forwarding yes\n' >"$R/etc/ssh/sshd_config"; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
MAIN="$R/etc/ssh/sshd_config"
strip_block() { awk '/^# >>> qimen ssh/ { s = 1; next } /^# <<< qimen ssh/ { s = 0; next } !s' "$1"; }
SSH_PERMIT_ROOT_LOGIN=no SSH_MAX_AUTH_TRIES=3 SSH_EXTRA="AllowUsers deploy" expect "老系统：写进主配置里 Qimen 的那一段" 0 "写在主配置 /etc/ssh/sshd_config 最前面" sshd
check "那一段在最前面、内容对" /bin/bash -c '[ "$(sed -n 1p "$1")" = "# >>> qimen ssh" ] && [ "$(sed -n 3p "$1")" = "PermitRootLogin no" ] && [ "$(sed -n 4p "$1")" = "MaxAuthTries 3" ] && [ "$(sed -n 5p "$1")" = "AllowUsers deploy" ] && [ "$(sed -n 6p "$1")" = "# <<< qimen ssh" ]' _ "$MAIN"
check "原来的行一行没动" /bin/bash -c 'cmp -s <(awk "/^# >>> qimen ssh/{s=1;next} /^# <<< qimen ssh/{s=0;next} !s" "$1") "$2"' _ "$MAIN" "$TMP/sshd.orig"
check "没有去写用不上的 sshd_config.d、检查后重新加载了、有备份" /bin/bash -c '[ ! -e "$1/etc/ssh/sshd_config.d/10-qimen.conf" ] && grep -q "sshd -t" "$2" && grep -q "systemctl reload sshd" "$2" && cmp -s "$3"/sshd-options.2* "$4"' _ "$R" "$CALLS" "$ST" "$TMP/sshd.orig"
check "输出里列出了生效的几项" /bin/bash -c 'printf "%s" "$1" | grep -q "  PermitRootLogin no" && printf "%s" "$1" | grep -q "  AllowUsers deploy"' _ "$OUT"
: >"$CALLS"; cp "$MAIN" "$TMP/sshd.one"
SSH_PERMIT_ROOT_LOGIN=no SSH_MAX_AUTH_TRIES=3 SSH_EXTRA="AllowUsers deploy" expect "老系统：一样的再做一遍，不动" 0 "和现在的一样，没有动" sshd
check "没改、没重新加载" /bin/bash -c 'cmp -s "$1" "$2" && ! grep -q reload "$3"' _ "$MAIN" "$TMP/sshd.one" "$CALLS"
SSH_MAX_AUTH_TRIES=5 expect "老系统：改参数 = 整段替换" 0 "SSH 选项已生效" sshd
check "只有一段、是新的内容、原来的行还在" /bin/bash -c '[ "$(grep -c "^# >>> qimen ssh" "$1")" = 1 ] && grep -qx "MaxAuthTries 5" "$1" && ! grep -q "AllowUsers" "$1" && ! grep -qx "PermitRootLogin no" "$1" && grep -qx "X11Forwarding yes" "$1"' _ "$MAIN"
cp "$MAIN" "$TMP/sshd.good"
SSH_EXTRA="BROKEN" expect "老系统：sshd 不接受，主配置改回去" 1 "已经改回去了" sshd
check "主配置还是上一份好的" cmp -s "$MAIN" "$TMP/sshd.good"
FAKE_RELOAD_FAIL=1 SSH_MAX_AUTH_TRIES=6 expect "老系统：重新加载失败，主配置改回去" 1 "已经改回去了" sshd
check "主配置还是上一份好的（重新加载失败）" cmp -s "$MAIN" "$TMP/sshd.good"
expect "老系统：全部清空 = 去掉那一段" 0 "去掉了主配置里 Qimen 写的那一段" sshd
check "主配置回到原样" cmp -s "$MAIN" "$TMP/sshd.orig"
expect "老系统：本来就没有那一段，清空时不动" 0 "没有填 SSH 选项，没有动" sshd
SSH_PERMIT_ROOT_LOGIN=no expect "老系统：再设一次" 0 "SSH 选项已生效" sshd
expect "检查环境里看得到主配置里的那一段" 0 "主配置 /etc/ssh/sshd_config 里 Qimen 写的那一段" check
fresh rocky; mkdir -p "$R/etc/ssh/sshd_config.d"
printf 'PermitRootLogin yes\nInclude /etc/ssh/sshd_config.d/*.conf\n' >"$R/etc/ssh/sshd_config"
SSH_PERMIT_ROOT_LOGIN=no expect "主配置里更靠前的设置盖住了：改回去并说明" 1 "没有生效" sshd
check "没留下文件、没有重新加载" /bin/bash -c '[ ! -f "$1/etc/ssh/sshd_config.d/10-qimen.conf" ] && ! grep -q reload "$2"' _ "$R" "$CALLS"
printf 'Include /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin yes\n' >"$R/etc/ssh/sshd_config"
SSH_PERMIT_ROOT_LOGIN=no SSH_MAX_AUTH_TRIES=3 expect "Include 在前面：生效" 0 "SSH 选项已生效" sshd
SSH_EXTRA="Port=2222" expect "Port=2222 的写法：也拦" 1 "不要写 Port" sshd
SSH_EXTRA="  port	2222" expect "Port 后面是制表符：也拦" 1 "不要写 Port" sshd
SSH_EXTRA="Match=User x" expect "Match= 的写法：也拦" 1 "Match / Include" sshd
SSH_EXTRA=$(printf 'Port 2222\n'; i=0; while [ $i -lt 3000 ]; do echo "# 凑数的一行 $i"; i=$((i + 1)); done) expect "Port 在很长的一段的第一行：照样拦" 1 "不要写 Port" sshd
SSH_EXTRA="PortForwardX yes" expect "只是以 Port 开头的别的选项：不误拦" 0 "SSH 选项已生效" sshd

# 4 / 9. Docker：要重启才生效的几项；什么都没填不写 daemon.json；Swarm
fresh ubuntu; echo docker >>"$FAKE/active"; printf 'c1\nc2\n' >"$FAKE/containers"
DOCKER_LOG_MAX_SIZE=100m expect "有容器在运行：不替用户重启，如实说还没生效" 0 "还没生效" docker
check "写了 daemon.json、没有重启 Docker" /bin/bash -c 'grep -q max-size "$1" && ! grep -q "systemctl restart docker" "$2"' _ "$R/etc/docker/daemon.json" "$CALLS"
check "没有说成「已重新加载」" /bin/bash -c '! printf "%s" "$1" | grep -q "已让 Docker 重新加载"' _ "$OUT"
fresh ubuntu; echo docker >>"$FAKE/active"
DOCKER_ADDRESS_POOLS=172.30.0.0/16/24 expect "没有容器在运行：直接重启让它生效" 0 "直接重启" docker
check "重启了 Docker" has "$CALLS" "systemctl restart docker"
fresh ubuntu; echo docker >>"$FAKE/active"
expect "一项 Docker 选项都没填：不写 daemon.json" 0 "Docker 已经装了" docker
check "没有 daemon.json、没有 reload / restart" /bin/bash -c '[ ! -e "$1/etc/docker/daemon.json" ] && ! grep -Eq "systemctl (reload|restart) docker" "$2"' _ "$R" "$CALLS"
fresh ubuntu
FAKE_SWARM=active REGISTRY_MIRROR=https://m.example expect "Swarm 节点：不写 live-restore" 0 "不写 live-restore" docker
check "daemon.json 合法、有镜像加速、没有 live-restore" /bin/bash -c 'python3 -c "import json,sys; json.load(open(sys.argv[1]))" "$1" && grep -q registry-mirrors "$1" && ! grep -q live-restore "$1"' _ "$R/etc/docker/daemon.json"
fresh ubuntu
REGISTRY_MIRROR=https://m.example expect "不是 Swarm：照旧带 live-restore" 0 "已写入" docker
check "有 live-restore" has "$R/etc/docker/daemon.json" '"live-restore": true'

# 6. HTTPS 站点的 HTTP/2 写法跟着 Nginx 版本走
site_tls() { printf -- '-----BEGIN CERTIFICATE-----\n%s\n-----END CERTIFICATE-----\n' "${1:-x}" >"$ST/upload/web.crt"; printf -- '-----BEGIN PRIVATE KEY-----\n%s\n-----END PRIVATE KEY-----\n' "${1:-x}" >"$ST/upload/web.key"; }
fresh ubuntu; site_tls; export SITE_NAME=web SITE_TLS=true SITE_TLS_CERT=web.crt SITE_TLS_KEY=web.key
F="$R/etc/nginx/conf.d/web.conf"
expect "Nginx 1.24：HTTP/2 写在 listen 后面" 0 "站点 web 已生效" nginx-site
check "没有 1.25 才认的 http2 on" /bin/bash -c 'grep -q "listen 443 ssl http2;" "$1" && ! grep -q "http2 on" "$1"' _ "$F"
fresh ubuntu; site_tls; export SITE_NAME=web SITE_TLS=true SITE_TLS_CERT=web.crt SITE_TLS_KEY=web.key
FAKE_NGINX_VER=1.26.2 expect "Nginx 1.26：单独一行 http2 on" 0 "站点 web 已生效" nginx-site
check "listen 后面不带 http2" /bin/bash -c 'grep -q "listen 443 ssl;" "$1" && grep -q "http2 on;" "$1"' _ "$F"
fresh ubuntu; site_tls; export SITE_NAME=web SITE_TLS=true SITE_TLS_CERT=web.crt SITE_TLS_KEY=web.key
FAKE_NGINX_VER=1.25.0 expect "Nginx 1.25.0：还是老写法" 0 "站点 web 已生效" nginx-site
check "1.25.0 用老写法" has "$F" "listen 443 ssl http2;"
fresh ubuntu; site_tls; export SITE_NAME=web SITE_TLS=true SITE_TLS_CERT=web.crt SITE_TLS_KEY=web.key
FAKE_NGINX_VER="" expect "版本认不出来：不开 HTTP/2" 0 "站点 web 已生效" nginx-site
check "两种写法都没有" /bin/bash -c 'grep -q "listen 443 ssl;" "$1" && ! grep -q http2 "$1"' _ "$F"

# 5. 只换证书也要让 Nginx 重新加载；不通过时证书放回去
fresh ubuntu; site_tls old; export SITE_NAME=web SITE_TLS=true SITE_TLS_CERT=web.crt SITE_TLS_KEY=web.key
C="$R/etc/nginx/qimen-certs"
expect "先建好 HTTPS 站点" 0 "证书已换上" nginx-site
echo nginx >>"$FAKE/active"; : >"$CALLS"
expect "什么都没变：不动" 0 "都没有变化" nginx-site
check "没有重新加载" hasnt "$CALLS" "systemctl reload nginx"
site_tls new; : >"$CALLS"
expect "只换了证书：重新加载" 0 "证书已换上，Nginx 已重新加载" nginx-site
check "先检查、再重新加载" before "nginx -t" "systemctl reload nginx"
check "新证书和私钥到位，没有留下临时的那份" /bin/bash -c 'cmp -s "$1/web.crt" "$2/upload/web.crt" && cmp -s "$1/web.key" "$2/upload/web.key" && [ ! -e "$1/web.crt.qimen-prev" ] && [ ! -e "$1/web.key.qimen-prev" ]' _ "$C" "$ST"
cp "$C/web.crt" "$TMP/crt.good"; cp "$C/web.key" "$TMP/key.good"
site_tls broken; echo BROKEN >"$R/etc/nginx/conf.d/other.conf"
expect "换证书后 Nginx 检查不过：放回原来的" 1 "已经改回去了" nginx-site
check "证书和私钥还是原来那对" /bin/bash -c 'cmp -s "$1/web.crt" "$2" && cmp -s "$1/web.key" "$3" && [ ! -e "$1/web.crt.qimen-prev" ]' _ "$C" "$TMP/crt.good" "$TMP/key.good"
unset SITE_NAME SITE_TLS SITE_TLS_CERT SITE_TLS_KEY

# 7. 老内核的 XFS 不认 fallocate 出来的 swap 文件
fresh ubuntu; export SWAP_SIZE=64M
FAKE_XFS=1 expect "XFS：改用 dd 重建后挂上" 0 "swap 已启用：64M" swap
check "说明了原因、最后是 dd 建的、挂上了" /bin/bash -c 'printf "%s" "$1" | grep -q "改用 dd" && [ "$(cat "$2/made-by")" = dd ] && grep -q swapfile_qimen "$2/swaps"' _ "$OUT" "$FAKE"
fresh ubuntu; export SWAP_SIZE=64M
head -c 67108864 /dev/zero >"$R/swapfile_qimen"; echo fallocate >"$FAKE/made-by"
FAKE_XFS=1 expect "上次失败留下的文件：不会卡住" 0 "swap 已启用：64M" swap
check "重建后挂上了" /bin/bash -c '[ "$(cat "$1/made-by")" = dd ] && grep -q swapfile_qimen "$1/swaps"' _ "$FAKE"
check "fstab 里写的是服务器上的真实路径" /bin/bash -c 'grep -q "^/swapfile_qimen none swap" "$1"' _ "$R/etc/fstab"
unset SWAP_SIZE

# 10. 检查环境：没有 swap 就说没有（swapon -s 和 /proc/swaps 都只有表头）
fresh rocky; mkdir -p "$R/proc"; echo "Filename Type Size Used Priority" >"$R/proc/swaps"
expect "没有 swap：显示没有" 0 "swap：没有" check
echo "/swapfile file 1048576 0 -2" >>"$R/proc/swaps"
expect "有 swap：显示已启用" 0 "swap：已启用" check

echo "== 开启 / 关闭 root 登录 =="
KEY1="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIroot1 me@laptop"
KEY2="ssh-rsa AAAAB3NzaC1yc2Eroot2 other"
RK="$R/root/.ssh/authorized_keys"
root_fresh() { # 一台不让 root 登录的服务器；Qimen 用普通账号 deploy 进来（它有一把公钥）
  fresh ubuntu; more_env; unset ROOT_LOGIN_MODE ROOT_PUBKEYS ROOT_PASSWORD FAKE_ROOT_ST
  printf '# sshd 配置\nPermitRootLogin %s\n' "${1:-no}" >"$R/etc/ssh/sshd_config"; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
  mkdir -p "$R/home/deploy/.ssh"; printf '# 注释\n%s\n' "$KEY1" >"$R/home/deploy/.ssh/authorized_keys"
  export SUDO_USER=deploy
}
top() { sed -n 1p "$R/etc/ssh/sshd_config"; }

# 密钥方式
root_fresh
expect "密钥方式、没填公钥：把登录账号的公钥给 root 也放一份" 0 "把账号 deploy 的公钥给 root 也放一份" root-login
check "root 的 authorized_keys 里是那把公钥（注释行不带）" /bin/bash -c '[ "$(cat "$1")" = "$2" ]' _ "$RK" "$KEY1"
check "SSH 改成只许密钥，写在最前面，原内容还在，重新加载了" /bin/bash -c '[ "$(sed -n 1p "$1")" = "PermitRootLogin prohibit-password" ] && grep -qx "PermitRootLogin no" "$1" && grep -q "systemctl reload sshd" "$2"' _ "$R/etc/ssh/sshd_config" "$CALLS"
check "原配置有备份" /bin/bash -c 'cmp -s "$1"/sshd_config.2* "$2"' _ "$ST" "$TMP/sshd.orig"
check "告诉用户下一步" /bin/bash -c 'printf "%s" "$1" | grep -q "用户名改成 root"' _ "$OUT"
: >"$CALLS"; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.after"
expect "再做一遍：配置不动、公钥不重复" 0 "SSH 本来就允许 root 登录，配置没有动" root-login
check "没有再改、没有重新加载、公钥还是一把" /bin/bash -c 'cmp -s "$1" "$2" && ! grep -q reload "$3" && [ "$(wc -l <"$4" | tr -d " ")" = 1 ]' _ "$R/etc/ssh/sshd_config" "$TMP/sshd.after" "$CALLS" "$RK"
ROOT_PUBKEYS="$KEY2" expect "填了公钥：用填的" 0 "公钥已经放进 root 的 authorized_keys" root-login
check "两把都在" /bin/bash -c 'grep -qxF "$2" "$1" && grep -qxF "$3" "$1"' _ "$RK" "$KEY1" "$KEY2"
root_fresh yes
expect "现在连密码都允许：不收紧成只许密钥" 0 "SSH 本来就允许 root 登录，配置没有动" root-login
check "配置没动（yes 的时候）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
root_fresh; : >"$R/home/deploy/.ssh/authorized_keys"
expect "没填公钥、登录账号也没有公钥：说清楚，不动" 1 "它是用密码登录的" root-login
root_fresh; unset SUDO_USER
expect "没填公钥、认不出登录账号：不动" 1 "认不出 Qimen 现在是用哪个账号登录的" root-login
root_fresh
ROOT_PUBKEYS="-----BEGIN OPENSSH PRIVATE KEY-----" expect "填的是私钥：不动" 1 "不是私钥" root-login
ROOT_PUBKEYS=$(printf '%s\nssh-bogus AAAAxx' "$KEY2") expect "有一把不对：一把都不加" 1 "公钥开头不认识" root-login
check "这几次 SSH 配置没动、root 没有多出公钥" /bin/bash -c 'cmp -s "$1" "$2" && [ ! -s "$3" ]' _ "$R/etc/ssh/sshd_config" "$TMP/sshd.orig" "$RK"
root_fresh; echo "UsePAM no" >>"$R/etc/ssh/sshd_config"; cp "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_ROOT_ST=L expect "root 锁着、SSH 又没开 PAM：密钥登不进来，建议用密码方式" 1 "请改用「密码」方式" root-login
check "什么都没动（锁着的 root）" /bin/bash -c 'cmp -s "$1" "$2" && [ ! -e "$3" ]' _ "$R/etc/ssh/sshd_config" "$TMP/sshd.orig" "$RK"
FAKE_ROOT_ST=L sed -i.bak '/UsePAM no/d' "$R/etc/ssh/sshd_config"
FAKE_ROOT_ST=L expect "root 锁着但开着 PAM（Ubuntu 默认）：密钥方式可以" 0 "SSH 已经允许 root 用密钥登录" root-login
root_fresh
FAKE_RELOAD_FAIL=1 expect "重新加载失败：SSH 配置改回去" 1 "SSH 的配置已经改回去" root-login
check "配置改回去了（root 登录）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
FAKE_SSHD_FAIL=1 expect "查不出现在的设置：SSH 配置不动" 1 "查不出 SSH 现在让不让 root 登录" root-login
check "配置没动（查不出）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
root_fresh; echo "AllowUsers deploy" >>"$R/etc/ssh/sshd_config"
expect "AllowUsers 里没有 root：提醒" 0 "里面没有 root" root-login

# 密码方式
root_fresh; export ROOT_LOGIN_MODE=password
ROOT_PASSWORD=short expect "密码太短：不动" 1 "至少 8 位" root-login
FAKE_PWAUTH=no ROOT_PASSWORD='R00t:pa ss!word' expect "SSH 不允许密码登录：设了也白设，不动" 1 "请改用「密钥」方式" root-login
FAKE_CHPASSWD_FAIL=1 ROOT_PASSWORD='R00t:pa ss!word' expect "设密码失败：SSH 配置不动" 1 "SSH 的配置没有动" root-login
check "这几次配置都没动" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
rm -f "$FAKE/chpasswd.stdin"
ROOT_PASSWORD='R00t:pa ss!word' expect "密码方式：设密码、允许 root 用密码登录" 0 "SSH 已经允许 root 用密码登录" root-login
check "密码从标准输入给 chpasswd，不在命令行上" /bin/bash -c '[ "$(cat "$1")" = "root:R00t:pa ss!word" ] && ! grep -q "R00t" "$2"' _ "$FAKE/chpasswd.stdin" "$CALLS"
check "SSH 改成 yes" /bin/bash -c '[ "$(sed -n 1p "$1")" = "PermitRootLogin yes" ]' _ "$R/etc/ssh/sshd_config"
check "提醒会有人猜密码、输出里没有密码" /bin/bash -c 'printf "%s" "$1" | grep -q "猜密码" && ! printf "%s" "$1" | grep -q "R00t"' _ "$OUT"
root_fresh prohibit-password; export ROOT_LOGIN_MODE=password
ROOT_PASSWORD='R00t-passw0rd' expect "原来只许密钥：密码方式要改成 yes" 0 "SSH 已经允许 root 用密码登录" root-login
check "改成了 yes" /bin/bash -c '[ "$(sed -n 1p "$1")" = "PermitRootLogin yes" ]' _ "$R/etc/ssh/sshd_config"

# 关闭
root_fresh yes; export ROOT_LOGIN_MODE=off; unset SUDO_USER
expect "Qimen 就是用 root 连的：不关" 1 "Qimen 自己就再也进不来了" root-login
SUDO_USER=root expect "sudo 的发起人就是 root：也不关" 1 "Qimen 自己就再也进不来了" root-login
check "配置没动（不关）" cmp -s "$R/etc/ssh/sshd_config" "$TMP/sshd.orig"
export SUDO_USER=deploy
expect "用普通账号连的：关掉 root 登录" 0 "SSH 已经不让 root 登录" root-login
check "改成了 no" /bin/bash -c '[ "$(sed -n 1p "$1")" = "PermitRootLogin no" ]' _ "$R/etc/ssh/sshd_config"
expect "再关一遍：没有动" 0 "本来就不让 root 登录" root-login
ROOT_LOGIN_MODE=maybe expect "方式不认识：拒绝" 1 "只能是 key" root-login
unset SUDO_USER ROOT_LOGIN_MODE

echo "== 数据盘：查看 / 挂载 / 卸载 =="
# 磁盘的替身：$FAKE/disks 每行「设备 类型 文件系统 UUID」（没有的写 -）；挂载情况在 $R/proc/mounts（和真的同一个格式）
mk lsblk <<'EOF2'
#!/bin/bash
echo "lsblk $*" >>"$CALLS"
flags=""; cols=""; dev=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) cols=$2; shift ;;
    -*o) flags="$flags${1%o}"; cols=$2; shift ;;
    -*) flags="$flags$1" ;;
    *) dev=$1 ;;
  esac
  shift
done
T="$FAKE/disks"; M="$QIMEN_TEST_ROOT/proc/mounts"
if [ -z "$dev" ] && [ "$cols" = NAME,TYPE ]; then
  awk '{ print $1, $2 }' "$T"
  exit 0
fi
if [ -z "$dev" ]; then
  echo "NAME SIZE TYPE FSTYPE MOUNTPOINT UUID"
  while read -r d t f u; do echo "${d#/dev/} 100G $t $([ "$f" = - ] || echo "$f") $(awk -v d="$d" '$1 == d { print $2 }' "$M" 2>/dev/null | head -1) $([ "$u" = - ] || echo "$u")"; done <"$T"
  exit 0
fi
grep -q "^$dev " "$T" || { echo "lsblk: $dev: not a block device" >&2; exit 32; }
# 这块设备和它下面的（名字以它开头的）
rows() { awk -v d="$dev" '$1 == d || index($1, d) == 1' "$T"; }
case "$flags" in *d*) rows() { awk -v d="$dev" '$1 == d' "$T"; } ;; esac
case "$cols" in
  TYPE) rows | awk '{ print $2 }' ;;
  SIZE) rows | awk '{ print "100G" }' ;;
  NAME) rows | awk '{ sub("/dev/", "", $1); print $1 }' ;;
  MOUNTPOINT) rows | while read -r d t f u; do if [ "$f" = swap ]; then echo "[SWAP]"; else awk -v d="$d" '$1 == d { print $2 }' "$M" 2>/dev/null; fi; done ;;
esac
exit 0
EOF2
mk blkid <<'EOF2'
#!/bin/bash
# blkid -s TYPE|UUID -o value <设备>
what=$2; dev=$5
v=$(awk -v d="$dev" -v w="$what" '$1 == d { print (w == "TYPE" ? $3 : $4) }' "$FAKE/disks")
[ -n "$v" ] && [ "$v" != - ] || exit 2
echo "$v"
EOF2
for fs in ext4 xfs; do
  mk mkfs.$fs <<'EOF2'
#!/bin/bash
echo "$(basename "$0") $*" >>"$CALLS"
dev=${!#}; fs=${0##*.}
[ -z "${FAKE_MKFS_FAIL:-}" ] || { echo "mkfs: 写不进去" >&2; exit 1; }
# 和真的一样：上面已经有文件系统时不带强制选项就拒绝
cur=$(awk -v d="$dev" '$1 == d { print $3 }' "$FAKE/disks")
[ "$cur" = - ] || { echo "mkfs: $dev contains a $cur file system" >&2; exit 1; }
awk -v d="$dev" -v fs="$fs" '$1 == d { $3 = fs; $4 = "uuid-new-" fs } { print }' "$FAKE/disks" >"$FAKE/disks.new" && mv "$FAKE/disks.new" "$FAKE/disks"
EOF2
done
mk mount <<'EOF2'
#!/bin/bash
echo "mount $*" >>"$CALLS"
[ -z "${FAKE_MOUNT_FAIL:-}" ] || { echo "mount: wrong fs type, bad option, bad superblock" >&2; exit 32; }
M="$QIMEN_TEST_ROOT/proc/mounts"; opts=rw
if [ "$1" = -o ]; then opts=$2; shift 2; fi
if [ $# -eq 2 ]; then dev=$1; mp=$2
else
  # 只给了挂载点：照 /etc/fstab 来（真的 mount 也是这样）
  mp=$1
  line=$(awk -v m="$mp" '!/^[[:space:]]*#/ && $2 == m' "$QIMEN_TEST_ROOT/etc/fstab" | head -1)
  [ -n "$line" ] || { echo "mount: $mp: can't find in /etc/fstab." >&2; exit 1; }
  spec=${line%% *}; opts=$(echo "$line" | awk '{ print $4 }')
  case "$spec" in UUID=*) dev=$(awk -v u="${spec#UUID=}" '$4 == u { print $1 }' "$FAKE/disks") ;; *) dev=$spec ;; esac
  [ -n "$dev" ] || { echo "mount: $mp: can't find $spec." >&2; exit 1; }
fi
fs=$(awk -v d="$dev" '$1 == d { print $3 }' "$FAKE/disks")
echo "$dev $mp $fs $opts 0 0" >>"$M"
EOF2
mk umount <<'EOF2'
#!/bin/bash
echo "umount $*" >>"$CALLS"
M="$QIMEN_TEST_ROOT/proc/mounts"
[ -z "${FAKE_UMOUNT_BUSY:-}" ] || { echo "umount: $1: target is busy." >&2; exit 32; }
awk -v m="$1" '$2 == m { f = 1 } END { exit f ? 0 : 1 }' "$M" || { echo "umount: $1: not mounted." >&2; exit 32; }
awk -v m="$1" '$2 != m' "$M" >"$M.new"; mv "$M.new" "$M"
EOF2
mk df <<'EOF2'
#!/bin/bash
echo "Filesystem Size Used Avail Use% Mounted on"
EOF2
FSTAB="$R/etc/fstab"; MOUNTS="$R/proc/mounts"
disk_fresh() {
  fresh rocky; mkdir -p "$R/proc"
  unset DISK_DEVICE DISK_MOUNT_POINT DISK_PERSIST DISK_FORMAT DISK_OPTIONS FAKE_MOUNT_FAIL FAKE_UMOUNT_BUSY FAKE_MKFS_FAIL
  cat >"$FAKE/disks" <<'EOF3'
/dev/sda disk - -
/dev/sda1 part xfs uuid-boot
/dev/sda2 part xfs uuid-root
/dev/sda3 part swap uuid-swap
/dev/sdb disk - -
/dev/sdb1 part ext4 uuid-b1
/dev/sdc disk - -
/dev/sdd disk xfs uuid-d
/dev/sde disk LVM2_member uuid-e
/dev/sdf disk ext4 -
EOF3
  printf '/dev/sda2 / xfs rw 0 0\n/dev/sda1 /boot xfs rw 0 0\n' >"$MOUNTS"
  printf 'UUID=uuid-root / xfs defaults 0 0\nUUID=uuid-boot /boot xfs defaults 0 0\n' >"$FSTAB"
  cp "$FSTAB" "$TMP/fstab.orig"; cp "$MOUNTS" "$TMP/mounts.orig"
}
untouched() { cmp -s "$FSTAB" "$TMP/fstab.orig" && cmp -s "$MOUNTS" "$TMP/mounts.orig" && ! grep -Eq '^(mount|umount|mkfs)' "$CALLS"; }

disk_fresh
expect "查看磁盘：列出磁盘、挂载、fstab" 0 "== 开机自动挂载（/etc/fstab）==" disk-list
check "看得到数据盘、不改任何东西" /bin/bash -c 'printf "%s" "$1" | grep -q "sdb1 100G part ext4" && printf "%s" "$1" | grep -q "UUID=uuid-root / xfs"' _ "$OUT"
check "查看是只读的" untouched

# 给界面下拉框用的两个列表
TAB=$(printf '\t')
expect "能挂的盘：只列点了就能挂的" 0 "/dev/sdb1${TAB}/dev/sdb1　100G　ext4（已有文件系统" disk-choices
check "空盘标出来要格式化；整块已格式化的盘也列" /bin/bash -c 'printf "%s\n" "$1" | grep -q "^/dev/sdc	.*空盘" && printf "%s\n" "$1" | grep -q "^/dev/sdd	.*xfs" && printf "%s\n" "$1" | grep -q "^/dev/sdf	"' _ "$OUT"
check "系统盘、swap、有分区的整块盘、LVM 成员都不列；每行都是「设备<TAB>说明」" /bin/bash -c '! printf "%s\n" "$1" | grep -Eq "^/dev/(sda|sda1|sda2|sda3|sdb|sde)	" && [ "$(printf "%s\n" "$1" | grep -c .)" = 4 ] && [ "$(printf "%s\n" "$1" | grep -c "^/dev/[a-z0-9]*	")" = 4 ]' _ "$OUT"
check "列选项是只读的" untouched
expect "挂着的数据盘：现在一块都没有" 0 "" disk-mounted
check "系统目录不列" /bin/bash -c '[ -z "$1" ]' _ "$OUT"

# 永久挂载
export DISK_DEVICE=/dev/sdb1 DISK_MOUNT_POINT=/data
expect "永久挂载：挂上并写进 fstab" 0 "已把 /dev/sdb1（ext4）挂到 /data" disk-mount
check "真的挂上了" grep -qx "/dev/sdb1 /data ext4 defaults,nofail 0 0" "$MOUNTS"
check "fstab 加了一行：UUID、nofail、带标记；原来的行没动" /bin/bash -c '[ "$(tail -1 "$1")" = "UUID=uuid-b1 /data ext4 defaults,nofail 0 0 # qimen-disk" ] && cmp -s <(sed "\$d" "$1") "$2"' _ "$FSTAB" "$TMP/fstab.orig"
check "fstab 改之前有备份、挂载点建好了、是照 fstab 挂的（等于验证了那一行）" /bin/bash -c 'cmp -s "$1"/fstab.2* "$2" && [ -d "$3/data" ] && grep -qx "mount /data" "$4"' _ "$ST" "$TMP/fstab.orig" "$R" "$CALLS"
: >"$CALLS"; cp "$FSTAB" "$TMP/fstab.one"
expect "再挂一遍：本来就挂着，不重复写" 0 "本来就挂在 /data 上" disk-mount
check "fstab 没变、没有再 mount" /bin/bash -c 'cmp -s "$1" "$2" && ! grep -q "^mount" "$3"' _ "$FSTAB" "$TMP/fstab.one" "$CALLS"
expect "挂着的数据盘：列出 /data" 0 "/data${TAB}/data　← /dev/sdb1（ext4）" disk-mounted
check "只有这一行" /bin/bash -c '[ "$(printf "%s\n" "$1" | grep -c .)" = 1 ]' _ "$OUT"
expect "已经挂上的盘不再出现在「能挂的盘」里" 0 "/dev/sdc" disk-choices
check "sdb1 不在了" /bin/bash -c '! printf "%s\n" "$1" | grep -q "^/dev/sdb1	"' _ "$OUT"
DISK_OPTIONS=defaults,noatime expect "改挂载选项再执行：fstab 里那一行换掉，不多出一行" 0 "已写进 /etc/fstab" disk-mount
check "只有一行、是新选项" /bin/bash -c '[ "$(grep -c "qimen-disk" "$1")" = 1 ] && grep -q "defaults,noatime,nofail" "$1"' _ "$FSTAB"

# 永久卸载
expect "永久卸载：卸掉并从 fstab 里去掉" 0 "已从 /etc/fstab 里去掉" disk-umount
check "卸掉了、fstab 回到原样、目录留着" /bin/bash -c 'cmp -s "$1" "$2" && cmp -s "$3" "$4" && [ -d "$5/data" ]' _ "$MOUNTS" "$TMP/mounts.orig" "$FSTAB" "$TMP/fstab.orig" "$R"
expect "再卸一遍：没有挂着、fstab 里也没有" 0 "/etc/fstab 里本来就没有它" disk-umount

# 临时挂载 / 临时卸载
disk_fresh; export DISK_DEVICE=/dev/sdb1 DISK_MOUNT_POINT=/data
DISK_PERSIST=false expect "临时挂载：只挂这一次" 0 "没有写 /etc/fstab，重启之后要重新挂" disk-mount
check "挂上了、fstab 没动、带着选项直接挂的" /bin/bash -c 'grep -q "^/dev/sdb1 /data " "$1" && cmp -s "$2" "$3" && grep -qx "mount -o defaults /dev/sdb1 /data" "$4"' _ "$MOUNTS" "$FSTAB" "$TMP/fstab.orig" "$CALLS"
expect "临时挂着的再改成永久：只补 fstab" 0 "已写进 /etc/fstab" disk-mount
cp "$FSTAB" "$TMP/fstab.one"
DISK_PERSIST=false expect "临时卸载：fstab 留着，重启还会挂上" 0 "重启之后会自动再挂上" disk-umount
check "卸掉了、fstab 没动" /bin/bash -c 'cmp -s "$1" "$2" && cmp -s "$3" "$4"' _ "$MOUNTS" "$TMP/mounts.orig" "$FSTAB" "$TMP/fstab.one"

# 格式化：只格式化空盘
disk_fresh; export DISK_DEVICE=/dev/sdc DISK_MOUNT_POINT=/data
expect "空盘、没选格式化：说清楚，不动" 1 "还没有文件系统" disk-mount
check "什么都没动（空盘）" untouched
DISK_FORMAT=xfs expect "空盘、选了 xfs：格式化后挂上" 0 "已格式化成 xfs" disk-mount
check "调了 mkfs.xfs（不带强制选项）、fstab 里是 xfs 和新的 UUID" /bin/bash -c 'grep -qx "mkfs.xfs -q /dev/sdc" "$1" && grep -q "^UUID=uuid-new-xfs /data xfs " "$2"' _ "$CALLS" "$FSTAB"
disk_fresh; export DISK_DEVICE=/dev/sdb1 DISK_MOUNT_POINT=/data
DISK_FORMAT=xfs expect "盘上已有文件系统、却选了格式化：不格式化，直接挂" 0 "不格式化，直接挂" disk-mount
check "没有调 mkfs、文件系统还是原来的" /bin/bash -c '! grep -q "^mkfs" "$1" && grep -q "^/dev/sdb1 part ext4 " "$2"' _ "$CALLS" "$FAKE/disks"
disk_fresh; export DISK_DEVICE=/dev/sdc DISK_MOUNT_POINT=/data
FAKE_MKFS_FAIL=1 DISK_FORMAT=ext4 expect "格式化失败：不挂" 1 "格式化 /dev/sdc 失败" disk-mount
check "没挂、fstab 没动" /bin/bash -c 'cmp -s "$1" "$2" && cmp -s "$3" "$4"' _ "$MOUNTS" "$TMP/mounts.orig" "$FSTAB" "$TMP/fstab.orig"

# 不该碰的
disk_fresh; export DISK_MOUNT_POINT=/data
DISK_DEVICE=/dev/sda2 expect "系统盘的分区：不碰" 1 "系统在用的盘" disk-mount
DISK_DEVICE=/dev/sda DISK_FORMAT=ext4 expect "整块系统盘：不碰" 1 "系统在用的盘" disk-mount
DISK_DEVICE=/dev/sda3 expect "swap 分区：不碰" 1 "系统在用的盘" disk-mount
DISK_DEVICE=/dev/sdb DISK_FORMAT=ext4 expect "盘下面有分区：让用户填分区，不格式化整块" 1 "下面还有分区" disk-mount
DISK_DEVICE=/dev/sde expect "LVM 的成员盘：挂不了" 1 "LVM2_member" disk-mount
DISK_DEVICE=/dev/sdz expect "没有这块设备" 1 "没有 /dev/sdz 这块设备" disk-mount
DISK_DEVICE=sdb1 expect "设备写法不对" 1 "要写成 /dev/sdb1 这样" disk-mount
DISK_DEVICE='/dev/sdb1;reboot' expect "设备里有怪字符" 1 "要写成 /dev/sdb1 这样" disk-mount
export DISK_DEVICE=/dev/sdb1
DISK_MOUNT_POINT=/etc expect "挂到系统目录：拒绝" 1 "不能挂到系统目录" disk-mount
DISK_MOUNT_POINT=/usr/local expect "挂到 /usr 下面：拒绝" 1 "不能挂到系统目录" disk-mount
DISK_MOUNT_POINT=data expect "挂载点不是绝对路径：拒绝" 1 "规整的绝对路径" disk-mount
DISK_MOUNT_POINT=/data/../etc expect "挂载点里有 ..：拒绝" 1 "规整的绝对路径" disk-mount
DISK_MOUNT_POINT=/ expect "挂到根目录：拒绝" 1 "规整的绝对路径" disk-mount
DISK_FORMAT=ntfs expect "不认识的文件系统：拒绝" 1 "只能是 none" disk-mount
DISK_OPTIONS='defaults;x' expect "挂载选项里有怪字符：拒绝" 1 "挂载选项写法不对" disk-mount
mkdir -p "$R/data"; echo x >"$R/data/keep.txt"
expect "挂载点里已经有东西：不挂" 1 "里面已经有东西了" disk-mount
rm -f "$R/data/keep.txt"; : >"$R/datafile"
DISK_MOUNT_POINT=/datafile expect "挂载点是个文件：不挂" 1 "是个文件，不是目录" disk-mount
DISK_DEVICE=/dev/sdf expect "查不出 UUID 又要永久挂载：不写 fstab" 1 "查不出 /dev/sdf 的 UUID" disk-mount
check "以上这些情况都什么也没动" untouched
DISK_DEVICE=/dev/sdf DISK_PERSIST=false expect "查不出 UUID：临时挂载可以" 0 "已把 /dev/sdf（ext4）挂到 /data" disk-mount
DISK_DEVICE=/dev/sdb1 expect "挂载点上已经挂着别的盘：拒绝" 1 "已经挂着别的设备（/dev/sdf）" disk-mount
DISK_DEVICE=/dev/sdf DISK_MOUNT_POINT=/data2 expect "这块盘已经挂在别处：拒绝" 1 "已经挂在 /data 上了" disk-mount

# 挂不上：fstab 改回去
disk_fresh; export DISK_DEVICE=/dev/sdb1 DISK_MOUNT_POINT=/data
FAKE_MOUNT_FAIL=1 expect "永久挂载时挂不上：fstab 改回去" 1 "/etc/fstab 已经改回去" disk-mount
check "fstab 回到原样、没挂上" /bin/bash -c 'cmp -s "$1" "$2" && cmp -s "$3" "$4"' _ "$FSTAB" "$TMP/fstab.orig" "$MOUNTS" "$TMP/mounts.orig"
FAKE_MOUNT_FAIL=1 DISK_PERSIST=false expect "临时挂载时挂不上：如实报" 1 "挂载 /dev/sdb1 到 /data 失败" disk-mount

# fstab 里别人写的行
disk_fresh; echo "/dev/sdd /mnt/old xfs defaults 0 0" >>"$FSTAB"; cp "$FSTAB" "$TMP/fstab.orig"
DISK_DEVICE=/dev/sdd DISK_MOUNT_POINT=/mnt/old expect "fstab 里已有别人写的一行：照它挂，不改它" 0 "不是 Qimen 写的，没有动它" disk-mount
check "fstab 没变、挂上了" /bin/bash -c 'cmp -s "$1" "$2" && grep -q "^/dev/sdd /mnt/old " "$3"' _ "$FSTAB" "$TMP/fstab.orig" "$MOUNTS"
DISK_MOUNT_POINT=/mnt/old expect "永久卸载别人写的那一行：注释掉而不是删" 0 "改成了注释" disk-umount
check "那一行变成了注释、别的行没动、卸掉了" /bin/bash -c 'grep -qx "# qimen-off: /dev/sdd /mnt/old xfs defaults 0 0" "$1" && grep -qx "UUID=uuid-root / xfs defaults 0 0" "$1" && ! grep -q "/mnt/old" "$2"' _ "$FSTAB" "$MOUNTS"

# 卸载的保护
disk_fresh; export DISK_DEVICE=/dev/sdb1 DISK_MOUNT_POINT=/data
expect "先挂上" 0 "已把 /dev/sdb1" disk-mount
cp "$FSTAB" "$TMP/fstab.one"; cp "$MOUNTS" "$TMP/mounts.one"
FAKE_UMOUNT_BUSY=1 expect "正在被使用：不强制卸载，说明原因" 1 "正在被使用，卸不下来" disk-umount
check "还挂着、fstab 没动、没有用强制选项" /bin/bash -c 'cmp -s "$1" "$2" && cmp -s "$3" "$4" && ! grep -Eq "umount .*-(f|l)" "$5"' _ "$MOUNTS" "$TMP/mounts.one" "$FSTAB" "$TMP/fstab.one" "$CALLS"
DISK_MOUNT_POINT=/boot expect "卸载 /boot：拒绝" 1 "系统在用的目录" disk-umount
DISK_MOUNT_POINT=/ expect "卸载根目录：拒绝" 1 "规整的绝对路径" disk-umount
DISK_MOUNT_POINT=/var expect "卸载 /var：拒绝" 1 "系统在用的目录" disk-umount
check "这几次都没动" /bin/bash -c 'cmp -s "$1" "$2" && cmp -s "$3" "$4"' _ "$MOUNTS" "$TMP/mounts.one" "$FSTAB" "$TMP/fstab.one"
unset DISK_DEVICE DISK_MOUNT_POINT

echo "== 不能上网：离线软件源、离线软件包、Docker 离线安装包 =="
# 前面有几个用例把 apt-get / yum / dnf 的替身换成了简化版（怎么调都算成功）：这里换回通用的那一套；对时程序也当作还没装
pkg_fakes; rm -f "$BIN/chronyd"
# 这台电脑上可能真的装着 docker：要测「还没装 Docker」时，PATH 里只留替身和系统目录
NODOCKER="$BIN:/usr/bin:/bin:/usr/sbin:/sbin"
ISO="$R/mnt/qimen-iso"
off_fresh() { # 一台不能上网的服务器：有 /proc/mounts、/etc/fstab，参数里勾了「不能上网」
  fresh "$1"; mkdir -p "$R/proc" "$R/root" "$ST/offline"
  printf '/dev/sda2 / xfs rw 0 0\n' >"$MOUNTS"; printf 'UUID=uuid-root / xfs defaults 0 0\n' >"$FSTAB"
  : >"$FAKE/disks"; : >"$R/root/dvd.iso"
  export OFFLINE=true
}
# 还没有离线软件源
off_fresh rocky; export TOOLS="nano htop"; printf 'nano\nhtop\n' >"$FAKE/pkgs"
expect "要的工具都已经有了：不去碰软件源" 0 "本来就有： nano htop" tools
check "没有刷新索引、没有安装" /bin/bash -c '! grep -Eq "makecache|update|install" "$1"' _ "$CALLS"
echo nano >"$FAKE/pkgs"
expect "缺工具、又没有离线软件源：告诉用户该怎么办" 1 "还没有离线软件源。先点「配置离线软件源」" tools
check "没有去连网上的源" /bin/bash -c '! grep -Eq "makecache|install" "$1"' _ "$CALLS"
expect "对时要装 chrony：同样的提示" 1 "还没有离线软件源" timesync
REPO_MIRROR=aliyun expect "不能上网时不去换国内镜像" 0 "国内镜像也连不上，软件源没有改" repo
expect "检查环境：说明现在是离线、还缺离线软件源" 0 "还没有离线软件源：点「配置离线软件源」" check
expect "没有选光盘：不动" 0 "没有选系统安装光盘" offline-repo

# 配置离线软件源：CentOS 8 / Rocky 这类（BaseOS + AppStream）
mkdir -p "$ISO/BaseOS/repodata" "$ISO/AppStream/repodata"
export OFFLINE_ISO_PATH=/root/dvd.iso
expect "用服务器上的 ISO 配置离线软件源" 0 "离线软件源已配好：/root/dvd.iso 挂在 /mnt/qimen-iso" offline-repo
check "只读、按回环设备挂上" grep -qx "mount -o loop,ro $R/root/dvd.iso /mnt/qimen-iso" "$CALLS"
check "两个仓库都写进去了，平时不参与（enabled=0）" /bin/bash -c 'grep -qx "\[qimen-iso-baseos\]" "$1" && grep -qx "baseurl=file:///mnt/qimen-iso/BaseOS" "$1" && grep -qx "\[qimen-iso-appstream\]" "$1" && grep -qx "baseurl=file:///mnt/qimen-iso/AppStream" "$1" && [ "$(grep -c "^enabled=0$" "$1")" = 2 ] && ! grep -q "^enabled=1" "$1"' _ "$R/etc/yum.repos.d/qimen-iso.repo"
check "当场验证：只用这个源刷新了索引" grep -q -- "dnf makecache -q --disablerepo=\* --enablerepo=qimen-iso\*" "$CALLS"
check "开机自动挂上：只读、nofail、带标记；原来的行没动" /bin/bash -c 'grep -qx "/root/dvd.iso /mnt/qimen-iso iso9660 loop,ro,nofail 0 0 # qimen-iso" "$1" && grep -qx "UUID=uuid-root / xfs defaults 0 0" "$1"' _ "$FSTAB"
# 之后装软件只走离线源
printf 'htop\n' >"$FAKE/repo"; : >"$CALLS"
expect "有了离线软件源：缺的工具从它这里装" 0 "这次装上： htop" tools
check "装的时候别的源一律不碰" /bin/bash -c 'grep -q -- "dnf install -y -q --disablerepo=\* --enablerepo=qimen-iso\* htop" "$1" && ! grep "^dnf " "$1" | grep -v "clean" | grep -vq -- "--disablerepo=\*"' _ "$CALLS"
expect "检查环境：离线软件源已配好" 0 "离线软件源：已配好（$R/root/dvd.iso 挂在 /mnt/qimen-iso）" check
unset OFFLINE_ISO_PATH
expect "已经配好、这次没选光盘：不动" 0 "离线软件源已经配好了" offline-repo
# 换一张光盘：先卸掉原来的；fstab 里那一行是替换不是多写
: >"$R/root/other.iso"; : >"$CALLS"
OFFLINE_ISO_PATH=/root/other.iso expect "换一张光盘" 0 "/root/other.iso 挂在" offline-repo
check "先卸后挂、fstab 里只有一行" /bin/bash -c 'before() { a=$(grep -n -- "$1" "$3" | head -1 | cut -d: -f1); b=$(grep -n -- "$2" "$3" | head -1 | cut -d: -f1); [ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ]; }; before "^umount /mnt/qimen-iso" "^mount -o loop,ro" "$1" && [ "$(grep -c "qimen-iso$" "$2")" = 1 ] && grep -q "^/root/other.iso " "$2"' _ "$CALLS" "$FSTAB"
# 没勾「不能上网」时提醒要勾
OFFLINE=false OFFLINE_ISO_PATH=/root/dvd.iso expect "配好了但没勾「不能上网」：提醒" 0 "还要在参数里勾上「这台服务器不能上网」" offline-repo

# 不是完整光盘 / 用不了 / 写错
off_fresh rocky; mkdir -p "$ISO"; export OFFLINE_ISO_PATH=/root/dvd.iso
expect "光盘里没有软件仓库：撤掉并说明" 1 "这张光盘里没有软件仓库" offline-repo
check "没留下源文件、光盘卸掉了、fstab 没动" /bin/bash -c '[ ! -e "$1/etc/yum.repos.d/qimen-iso.repo" ] && ! grep -q qimen-iso "$2" && ! grep -q qimen-iso "$3"' _ "$R" "$MOUNTS" "$FSTAB"
mkdir -p "$ISO/repodata"
FAKE_REFRESH_FAIL=1 expect "挂上了但当软件源用不了：撤掉" 1 "当软件源用不了（刷新索引失败），已经撤掉" offline-repo
check "撤干净了" /bin/bash -c '[ ! -e "$1/etc/yum.repos.d/qimen-iso.repo" ] && ! grep -q qimen-iso "$2" && ! grep -q qimen-iso "$3"' _ "$R" "$MOUNTS" "$FSTAB"
FAKE_MOUNT_FAIL=1 expect "挂不上：说明" 1 "挂不上 /root/dvd.iso" offline-repo
expect "老式光盘（CentOS 7：仓库在根目录）" 0 "可用的仓库：整张光盘" offline-repo
check "一个仓库，指到光盘根目录" /bin/bash -c 'grep -qx "\[qimen-iso\]" "$1" && grep -qx "baseurl=file:///mnt/qimen-iso" "$1"' _ "$R/etc/yum.repos.d/qimen-iso.repo"
OFFLINE_ISO_PATH=/root/nope.iso expect "服务器上没有这个文件" 1 "服务器上找不到 /root/nope.iso" offline-repo
OFFLINE_ISO_PATH=root/dvd.iso expect "不是绝对路径" 1 "要是绝对路径" offline-repo
OFFLINE_ISO_PATH='/root/a;b.iso' expect "路径里有怪字符" 1 "写法不对" offline-repo
# 传上来的 ISO（参数里选的文件）优先
off_fresh rocky; mkdir -p "$ISO/BaseOS/repodata"; : >"$ST/offline/CentOS-8.5.2111-x86_64-dvd1.iso"
OFFLINE_ISO=CentOS-8.5.2111-x86_64-dvd1.iso OFFLINE_ISO_PATH=/root/dvd.iso expect "选了文件就用传上来的那个" 0 "/var/lib/qimen/server/offline/CentOS-8.5.2111-x86_64-dvd1.iso 挂在" offline-repo

# Ubuntu / Debian 的光盘
off_fresh ubuntu; mkdir -p "$ISO/dists/jammy/main" "$ISO/dists/jammy/restricted"; ln -s jammy "$ISO/dists/stable"; export OFFLINE_ISO_PATH=/root/dvd.iso
expect "Ubuntu 光盘" 0 "可用的仓库：jammy：main restricted" offline-repo
check "源文件：本机路径、代号是真的那个（不是 stable 这个链接）" grep -qx "deb \[trusted=yes\] file:///mnt/qimen-iso jammy main restricted" "$R/etc/apt/sources.list.d/qimen-iso.list"
check "刷新时只用这一个源" grep -q -- "apt-get update -q -o Dir::Etc::sourcelist=$R/etc/apt/sources.list.d/qimen-iso.list -o Dir::Etc::sourceparts=-" "$CALLS"
export TOOLS=nano; echo nano >"$FAKE/repo"; : >"$CALLS"
expect "Ubuntu：从离线源装" 0 "这次装上： nano" tools
check "apt 装的时候也只用这一个源" grep -q -- "apt-get install -y -q -o Dir::Etc::sourcelist=$R/etc/apt/sources.list.d/qimen-iso.list -o Dir::Etc::sourceparts=- nano" "$CALLS"
off_fresh debian; mkdir -p "$ISO/dists"; export OFFLINE_ISO_PATH=/root/dvd.iso
expect "不是 Debian / Ubuntu 的安装光盘" 1 "没有 dists/…/main" offline-repo

# 离线软件包
off_fresh rocky; mkdir -p "$TMP/bundle/sub"; : >"$TMP/bundle/htop-3.rpm"; : >"$TMP/bundle/sub/libx-1.rpm"; : >"$TMP/bundle/readme.txt"
tar -czf "$ST/offline/tools.tar.gz" -C "$TMP/bundle" .
expect "没选离线软件包：不动" 0 "没有选离线软件包" offline-pkgs
export OFFLINE_PKGS=tools.tar.gz
expect "离线软件包：里面的 rpm 全部装上" 0 "已安装离线软件包里的 2 个包" offline-pkgs
check "不碰任何软件源；两个都装了；解开的临时目录清掉了" /bin/bash -c 'grep -q -- "dnf install -y --disablerepo=\* .*htop-3.rpm" "$1" && grep -qx "htop-3.rpm" "$2" && grep -qx "libx-1.rpm" "$2" && [ ! -e "$3/offline-pkgs" ]' _ "$CALLS" "$FAKE/pkgs" "$ST"
FAKE_LOCAL_FAIL=1 expect "缺依赖装不上：把原话带出来、说常见原因" 1 "常见原因：包里缺依赖" offline-pkgs
check "原话在输出里" /bin/bash -c 'printf "%s" "$1" | grep -q "nothing provides libfoo"' _ "$OUT"
echo rpm >"$ST/offline/one.rpm"
OFFLINE_PKGS=one.rpm expect "单个 rpm 也可以" 0 "已安装离线软件包里的 1 个包" offline-pkgs
mkdir -p "$TMP/empty"; echo deb >"$TMP/empty/a.deb"; tar -cf "$ST/offline/debs.tar" -C "$TMP/empty" .
OFFLINE_PKGS=debs.tar expect "包里是 deb、服务器是 rpm 系：说明" 1 "这个包里没有 .rpm 文件" offline-pkgs
echo 不是压缩包 >"$ST/offline/bad.tar.gz"
OFFLINE_PKGS=bad.tar.gz expect "解不开：说明" 1 "解不开 bad.tar.gz" offline-pkgs
echo zip >"$ST/offline/x.zip"
OFFLINE_PKGS=x.zip expect "不认识的格式：说明" 1 "离线软件包要是 .tar / .tar.gz / .tgz" offline-pkgs
OFFLINE_PKGS=nope.tar expect "文件没传上来" 1 "找不到传上来的离线软件包" offline-pkgs
off_fresh ubuntu; cp "$TMP/empty/a.deb" "$ST/offline/a.deb"
OFFLINE_PKGS=a.deb expect "Ubuntu：装 deb，同样不碰软件源" 0 "已安装离线软件包里的 1 个包" offline-pkgs
check "apt 没有用任何源" grep -q -- "apt-get install -y -o Dir::Etc::sourcelist=/dev/null -o Dir::Etc::sourceparts=- .*a.deb" "$CALLS"

# Docker 离线安装包
mkstatic() { # 做一个「官方静态包」的替身：$1 = 包名，$2 = docker 这个程序的内容
  rm -rf "$TMP/static"; mkdir -p "$TMP/static/docker"
  for x in dockerd containerd runc docker-proxy; do printf '#!/bin/sh\nexit 0\n' >"$TMP/static/docker/$x"; done
  printf '%s\n' "${2:-#!/bin/sh
echo 'Docker version 27.3.1'}" >"$TMP/static/docker/docker"
  tar -czf "$ST/upload/$1" -C "$TMP/static" docker
}
off_fresh rocky; mv "$BIN/docker" "$BIN/docker.off"
PATH="$NODOCKER" expect "不能上网、没选离线安装包：说明要什么" 1 "装 Docker 要用离线安装包" docker
check "没有去连 Docker 的安装源" /bin/bash -c '! grep -Eq "dnf|yum|curl" "$1"' _ "$CALLS"
mkstatic docker-27.3.1.tgz; export DOCKER_PKG=docker-27.3.1.tgz
PATH="$NODOCKER" expect "用离线安装包装 Docker" 0 "已把 5 个程序放进 /usr/bin，并配好了 docker 服务" docker
check "程序到位、可执行" /bin/bash -c 'for x in docker dockerd containerd runc docker-proxy; do [ -x "$1/usr/bin/$x" ] || exit 1; done' _ "$R"
check "写了 systemd 单元、重新加载并启动了服务、建了 docker 组" /bin/bash -c 'grep -qx "ExecStart=/usr/bin/dockerd" "$1/etc/systemd/system/docker.service" && grep -q "systemctl daemon-reload" "$2" && grep -q "systemctl start docker" "$2" && grep -q "groupadd docker" "$2"' _ "$R" "$CALLS"
check "没有走软件源、临时目录清掉了" /bin/bash -c '! grep -Eq "^(dnf|yum|curl) " "$1" && [ ! -e "$2/docker-static" ]' _ "$CALLS" "$ST"
check "提醒 Compose 还缺、怎么补" /bin/bash -c 'printf "%s" "$1" | grep -q "docker-compose-linux-<架构>"' _ "$OUT"
printf '#!/bin/sh\nexit 0\n' >"$ST/upload/docker-compose-linux-x86_64"
PATH="$NODOCKER" COMPOSE_BIN=docker-compose-linux-x86_64 expect "带上 Compose 离线文件" 0 "已把 Compose 放到 /usr/local/lib/docker/cli-plugins/docker-compose" docker
check "Compose 到位、可执行" test -x "$R/usr/local/lib/docker/cli-plugins/docker-compose"
off_fresh rocky
mkstatic arm.tgz '#!/bin/sh
echo "cannot execute binary file: Exec format error" >&2; exit 126'
PATH="$NODOCKER" DOCKER_PKG=arm.tgz expect "架构不对：装之前就拦下" 1 "包多半是给别的架构的" docker
echo 不是压缩包 >"$ST/upload/bad.tgz"
PATH="$NODOCKER" DOCKER_PKG=bad.tgz expect "不是压缩包：说明" 1 "解不开这个 Docker 离线安装包" docker
mkdir -p "$TMP/wrong/docker"; : >"$TMP/wrong/docker/readme"; tar -czf "$ST/upload/wrong.tgz" -C "$TMP/wrong" docker
PATH="$NODOCKER" DOCKER_PKG=wrong.tgz expect "包里没有 dockerd：说明" 1 "这个包里没有 dockerd / docker" docker
PATH="$NODOCKER" DOCKER_PKG=nope.tgz expect "文件没传上来" 1 "找不到传上来的 Docker 离线安装包" docker
check "这几次都没有往 /usr/bin 里放东西、没有写服务" /bin/bash -c '[ ! -e "$1/usr/bin/dockerd" ] && [ ! -e "$1/etc/systemd/system/docker.service" ]' _ "$R"
mv "$BIN/docker.off" "$BIN/docker"
# 能上网的服务器也可以用离线安装包（选了就用它）；已经装了 Docker 的不重装
fresh rocky; mkstatic docker-27.3.1.tgz
DOCKER_PKG=docker-27.3.1.tgz expect "已经装了 Docker：选了离线安装包也不重装" 0 "Docker 已经装了，不重装" docker
check "没有动 /usr/bin" test ! -e "$R/usr/bin/dockerd"
unset OFFLINE

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
