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
if grep -q BROKEN "$f"; then exit 255; fi
if awk 'tolower($1)=="match"{m=1} m && tolower($1)=="port"{bad=1} END{exit bad?0:1}' "$f"; then echo "Directive 'Port' is not allowed within a Match block" >&2; exit 255; fi
[ "$mode" = T ] || exit 0
ports=$(awk 'tolower($1)=="port"{print $2}' "$f")
if grep -qi '^Include' "$f"; then ports="$ports $(cat "$QIMEN_TEST_ROOT"/etc/ssh/sshd_config.d/*.conf 2>/dev/null | awk 'tolower($1)=="port"{print $2}')"; fi
[ -n "$(echo $ports)" ] || ports=22
for p in $ports; do echo "port $p"; done
echo "passwordauthentication ${FAKE_PWAUTH:-yes}"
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
for a in "$@"; do case "$a" in --add-port=*) echo "${a#--add-port=}" >>"$FAKE/fw-ports" ;; --list-ports) tr '\n' ' ' <"$FAKE/fw-ports" 2>/dev/null; echo ;; esac; done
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
case "$1" in
  status) if [ -e "$FAKE/ufw-on" ]; then echo "Status: active"; else echo "Status: inactive"; fi ;;
  allow) echo "$2" >>"$FAKE/fw-ports" ;;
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
for m in apt-get yum dnf; do
  mk $m <<'EOF2'
#!/bin/bash
echo "$(basename "$0") $*" >>"$CALLS"
args=""; for a in "$@"; do case "$a" in -*) ;; *) args="$args $a" ;; esac; done
set -- $args
case "$1" in
  update | makecache) [ -z "${FAKE_REFRESH_FAIL:-}" ] || exit 1; exit 0 ;;
  clean) exit 0 ;;
  install)
    shift
    for p in "$@"; do
      if grep -qxF -- "$p" "$FAKE/repo" 2>/dev/null || { grep -qxF epel-release "$FAKE/pkgs" 2>/dev/null && grep -qxF -- "$p" "$FAKE/repo-epel" 2>/dev/null; }; then echo "$p" >>"$FAKE/pkgs"; else exit 1; fi
    done
    exit 0 ;;
esac
exit 0
EOF2
done
for m in dpkg rpm; do
  mk $m <<'EOF2'
#!/bin/bash
grep -qxF -- "$2" "$FAKE/pkgs" 2>/dev/null
EOF2
done
mk nginx <<'EOF2'
#!/bin/bash
echo "nginx $*" >>"$CALLS"
case "$1" in
  -v) echo "nginx version: nginx/1.24.0" >&2 ;;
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
  "compose version") echo 2.29.7 ;;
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
mk id <<'EOF2'
#!/bin/bash
[ "$1" = -u ] && { echo 1000; exit 0; }
grep -qxF -- "$1" "$FAKE/users"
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
}
ST="$R/var/lib/qimen/server"

echo "== 清单和脚本 =="
check "安装 Docker 的函数和 Redis 包里的一字不差" /bin/bash -c '
  want=$(awk "/^install_docker\\(\\) \\{/{on=1} /^if ! command -v docker/{on=0} on" "$1/../redis/remote/prepare.sh")
  got=$(awk "/^install_docker\\(\\) \\{/{on=1} /^# daemon.json 只在不存在/{on=0} on" "$2")
  [ -n "$want" ] && [ "$want" = "$got" ]' _ "$ROOT/src-tauri/packs/server" "$AGENT"
for a in check repo tools docker nginx fw-open fw-enable ssh-port-add ssh-port-drop passwd ip-static ip-confirm hostname timezone timesync ssh-key ssh-password-off; do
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
mk apt-get <<'EOF2'
#!/bin/bash
echo "apt-get $*" >>"$CALLS"
case " $* " in *" install "*" nginx "*) [ -e "$(dirname "$0")/nginx.off" ] && mv "$(dirname "$0")/nginx.off" "$(dirname "$0")/nginx" ;; esac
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
expect "加公钥" 0 "已把公钥加给用户 deploy" ssh-key
check "写进 authorized_keys，属主改给这个用户" /bin/bash -c '[ "$(cat "$1")" = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= me@laptop" ] && grep -q "chown -R deploy" "$2"' _ "$AK" "$CALLS"
check "目录 700、文件 600" /bin/bash -c '[ "$(stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1")" = 700 ] && [ "$(stat -f %Lp "$2" 2>/dev/null || stat -c %a "$2")" = 600 ]' _ "$R/home/deploy/.ssh" "$AK"
expect "再加一遍：已经有了" 0 "已经有这把公钥了" ssh-key
SSH_PUBKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= 换了个备注" expect "同一把钥匙换了备注：也算已经有" 0 "已经有这把公钥了" ssh-key
check "没有重复加" /bin/bash -c '[ "$(wc -l <"$1" | tr -d " ")" = 1 ]' _ "$AK"
printf 'ssh-rsa AAAAold old' >"$AK"
expect "原文件末尾没有换行：不和上一把连成一行" 0 "已把公钥加给用户" ssh-key
check "两把各占一行" /bin/bash -c '[ "$(sed -n 1p "$1")" = "ssh-rsa AAAAold old" ] && [ "$(sed -n 2p "$1")" = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= me@laptop" ]' _ "$AK"
cp "$AK" "$TMP/ak.orig"
SSH_PUBKEY="-----BEGIN OPENSSH PRIVATE KEY-----" expect "填的是私钥：拒绝并提醒" 1 "不是私钥" ssh-key
SSH_PUBKEY="ssh-ed25519 not*base64" expect "内容不对：拒绝" 1 "公钥的内容不对" ssh-key
SSH_PUBKEY="ssh-ed25519 BBBBabc" expect "不以 AAAA 开头：拒绝" 1 "AAAA" ssh-key
SSH_PUBKEY=$'ssh-ed25519 AAAAabc\nssh-rsa AAAAevil' expect "多行：拒绝" 1 "只能是一行" ssh-key
TARGET_USER=ghost expect "用户不存在：拒绝" 1 "没有用户 ghost" ssh-key
check "这几种情况文件都没动" cmp -s "$AK" "$TMP/ak.orig"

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

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
