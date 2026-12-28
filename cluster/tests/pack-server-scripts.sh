#!/usr/bin/env bash
# 离线测试「服务器准备」包的节点脚本 remote/agent.sh：软件源、常用工具、防火墙、SSH 端口、改密码、固定 IP。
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
  is-enabled) if grep -qxF -- "$unit" "$FAKE/disabled" 2>/dev/null; then exit 1; fi; exit 0 ;;
  enable) if [ -f "$FAKE/disabled" ]; then grep -vxF -- "$unit" "$FAKE/disabled" >"$FAKE/disabled.new"; mv -f "$FAKE/disabled.new" "$FAKE/disabled"; fi; [ "$now" = 1 ] || exit 0; echo "$unit" >>"$FAKE/active"; exit 0 ;;
  disable)
    echo "$unit" >>"$FAKE/disabled"
    if [ "$now" = 1 ]; then grep -vxF -- "$unit" "$FAKE/active" >"$FAKE/active.new" 2>/dev/null; mv -f "$FAKE/active.new" "$FAKE/active"; fi
    exit 0 ;;
  start) [ -z "${FAKE_START_FAIL:-}" ] || exit 1; for u in "$@"; do [ "$u" = "$1" ] || echo "${u%.service}" >>"$FAKE/active"; done; exit 0 ;;
  stop) shift; for u in "$@"; do grep -vxF -- "${u%.service}" "$FAKE/active" >"$FAKE/active.new" 2>/dev/null; mv -f "$FAKE/active.new" "$FAKE/active"; done; exit 0 ;;
  reset-failed) shift; touch "$FAKE/failed-units"; for u in "$@"; do grep -vxF -- "$u" "$FAKE/failed-units" >"$FAKE/failed.new"; mv -f "$FAKE/failed.new" "$FAKE/failed-units"; done; exit 0 ;;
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
while read -r who p; do [ -n "$p" ] && echo "LISTEN 0 128 0.0.0.0:$p 0.0.0.0:* users:((\"$who\",pid=1000,fd=3))"; done <"$FAKE/listen"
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
  --force | enable) touch "$FAKE/ufw-on" ;;
  disable) rm -f "$FAKE/ufw-on" ;;
esac
exit 0
EOF2
mk getenforce <<'EOF2'
#!/bin/bash
if [ -f "$FAKE/selinux" ]; then cat "$FAKE/selinux"; else echo "${FAKE_SELINUX:-Disabled}"; fi
EOF2
mk setenforce <<'EOF2'
#!/bin/bash
echo "setenforce $*" >>"$CALLS"
case "$1" in 0 | Permissive) echo Permissive >"$FAKE/selinux" ;; 1 | Enforcing) echo Enforcing >"$FAKE/selinux" ;; *) exit 1 ;; esac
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
      if grep -qxF -- "$p" "$FAKE/repo" 2>/dev/null || { grep -qxF epel-release "$FAKE/pkgs" 2>/dev/null && grep -qxF -- "$p" "$FAKE/repo-epel" 2>/dev/null; }; then
        echo "$p" >>"$FAKE/pkgs"
        # 和真的一样：装上 epel-release 就有了 EPEL 的源文件
        if [ "$p" = epel-release ]; then mkdir -p "$QIMEN_TEST_ROOT/etc/yum.repos.d"; : >"$QIMEN_TEST_ROOT/etc/yum.repos.d/epel.repo"; fi
      else exit 1; fi
    done
    exit 0 ;;
esac
exit 0
EOF2
done
}
pkg_fakes
mk dpkg <<'EOF2'
#!/bin/bash
echo "dpkg $*" >>"$CALLS"
grep -qxF -- "$2" "$FAKE/pkgs" 2>/dev/null
EOF2
mk rpm <<'EOF2'
#!/bin/bash
echo "rpm $*" >>"$CALLS"
# rpm -q --qf '<格式>' kernel → $FAKE/kernels 里装好的内核（每行一个）
if [ "$1" = -q ] && [ "$2" = --qf ]; then
  [ -s "$FAKE/kernels" ] || exit 1
  cat "$FAKE/kernels"
  exit 0
fi
grep -qxF -- "$2" "$FAKE/pkgs" 2>/dev/null
EOF2
# uname：设了 $FAKE/uname-r 时 -r 输出它（测「内核换了要重启」）；其余照真的
mk uname <<'EOF2'
#!/bin/bash
if [ "$1" = -r ] && [ -s "$FAKE/uname-r" ]; then cat "$FAKE/uname-r"; exit 0; fi
exec /usr/bin/uname "$@"
EOF2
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
  "system prune")
    echo "Deleted Containers:"
    echo "some-container"
    echo "Total reclaimed space: ${FAKE_DOCKER_RECLAIMED:-1.2GB}" ;;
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
  "-4 -o addr show dev "*) [ "$6" = "$iface" ] && [ "$addr" != - ] && echo "2: $iface    inet $addr brd 10.0.0.255 scope global $([ "$how" = dynamic ] && echo dynamic) $iface" ;;
  # 所有网卡：$FAKE/nics 里每行「网卡 地址/前缀」；没有这个文件就只有上面那一块
  "-4 -o addr show scope global")
    if [ -f "$FAKE/nics" ]; then n=2; while read -r i a; do echo "$n: $i    inet $a brd 0.0.0.0 scope global $i"; n=$((n + 1)); done <"$FAKE/nics"
    elif [ "$addr" != - ]; then echo "2: $iface    inet $addr brd 10.0.0.255 scope global $iface"; fi ;;
esac
exit 0
EOF2
mk nmcli <<'EOF2'
#!/bin/bash
echo "nmcli $*" >>"$CALLS"
# 带状态的：连接的设置记在 $FAKE/nm 里（每行「属性 值」），modify 改它、show 读它、up 才让它生效（改 $FAKE/net）。
# 和真的一样：固定地址（manual）没给地址时拒绝；up 之前网卡上的地址不变
NM="$FAKE/nm"; [ -f "$NM" ] || printf 'ipv4.method auto\nipv4.addresses \nipv4.gateway \nipv4.dns \n' >"$NM"
get() { awk -v k="$1" '$1 == k { print $2; exit }' "$NM"; }
case "$*" in
  "-g GENERAL.CONNECTION device show "*) echo "${FAKE_NM_CON-System eth0}" ;;
  "-g ipv4."*" connection show "* | "-g connection."*" connection show "*) get "$2" ;;
  "connection modify "*)
    [ -z "${FAKE_NM_REJECT:-}" ] || { case "$*" in *manual*) exit 1 ;; esac; }
    shift 3; cp "$NM" "$NM.new"
    while [ $# -ge 2 ]; do
      grep -v "^$1 " "$NM.new" >"$NM.tmp"; echo "$1 $2" >>"$NM.tmp"; mv -f "$NM.tmp" "$NM.new"; shift 2
    done
    if [ "$(awk '$1 == "ipv4.method" { print $2 }' "$NM.new")" = manual ] && [ -z "$(awk '$1 == "ipv4.addresses" { print $2 }' "$NM.new")" ]; then
      rm -f "$NM.new"; echo "Error: ipv4.addresses: this property cannot be empty for 'method=manual'." >&2; exit 2
    fi
    mv -f "$NM.new" "$NM" ;;
  "connection up "*)
    [ -z "${FAKE_NM_UP_FAIL:-}" ] || { echo "Error: Connection activation failed: IP configuration could not be reserved" >&2; exit 4; }
    read -r iface _rest <"$FAKE/net"
    if [ "$(get ipv4.method)" = manual ]; then echo "$iface $(get ipv4.addresses) $(get ipv4.gateway) static" >"$FAKE/net"
    elif [ -s "$FAKE/dhcp" ]; then echo "$iface $(cat "$FAKE/dhcp") dynamic" >"$FAKE/net"
    else echo "$iface ${FAKE_DHCP:-10.0.0.50/24 10.0.0.1} dynamic" >"$FAKE/net"; fi ;;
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
unit=""; timer=0
for a in "$@"; do case "$a" in --unit=*) unit=${a#--unit=} ;; --on-active=*) timer=1 ;; esac; done
[ "$timer" = 0 ] || [ -z "${FAKE_TIMER_FAIL:-}" ] || exit 1
# 和真的一样：同名的单元还在运行、或者上次失败后还没 reset-failed，就拒绝
for u in "$unit.timer" "$unit.service"; do
  if grep -qxF -- "$u" "$FAKE/active" 2>/dev/null || grep -qxF -- "${u%.service}" "$FAKE/active" 2>/dev/null || grep -qxF -- "$u" "$FAKE/failed-units" 2>/dev/null; then
    echo "Failed to start transient unit: Unit $u already exists or failed." >&2; exit 1
  fi
done
# 定时器登记成在运行；一次性的服务默认不去跑（测试里自己跑那个脚本），FAKE_RUN_APPLY=1 时像真的那样跑掉
[ "$timer" = 0 ] || echo "$unit.timer" >>"$FAKE/active"
if [ "$timer" = 0 ] && [ -n "${FAKE_RUN_APPLY:-}" ]; then
  for a in "$@"; do case "$a" in --*) shift ;; esac; done
  "$@" >/dev/null 2>&1 || true
fi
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
# du -m <文件> → 大小（MB）：swap 用
# du … -d 1 / → $FAKE/du 里准备好的几行（系统状态用）
for a in "$@"; do case "$a" in -d | --max-depth*) cat "$FAKE/du" 2>/dev/null; exit 0 ;; esac; done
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
if [ -n "$out" ]; then if [ -n "${FAKE_CURL_TGZ:-}" ]; then cp "$FAKE_CURL_TGZ" "$out"; else printf '#!/bin/sh\nexit 0\n' >"$out"; fi; fi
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
u=${!#}
grep -qxF -- "$u" "$FAKE/users" || exit 1
case "$1" in
  -aG)
    old=$(cat "$FAKE/groups-$u" 2>/dev/null)
    for g in $(echo "$2" | tr ',' ' '); do
      case " $old " in *" $g "*) ;; *) old="$old $g" ;; esac
    done
    echo $old >"$FAKE/groups-$u" ;;
  -L)
    awk -F: -v OFS=: -v u="$u" '$1 == u { if ($2 !~ /^!/) $2 = "!" $2 } { print }' "$FAKE/shadow" >"$FAKE/shadow.new"; mv -f "$FAKE/shadow.new" "$FAKE/shadow" ;;
  -U)
    awk -F: -v OFS=: -v u="$u" '$1 == u { if ($2 ~ /^!/) $2 = substr($2, 2) } { print }' "$FAKE/shadow" >"$FAKE/shadow.new"; mv -f "$FAKE/shadow.new" "$FAKE/shadow" ;;
  *) exit 1 ;;
esac
exit 0
EOF2
# useradd / userdel / visudo / journalctl：用户管理和清理用的
mk useradd <<'EOF2'
#!/bin/bash
echo "useradd $*" >>"$CALLS"
u=${!#}
[ -z "${FAKE_USERADD_FAIL:-}" ] || { echo "useradd: cannot create user" >&2; exit 1; }
grep -qxF -- "$u" "$FAKE/users" 2>/dev/null && { echo "useradd: user '$u' already exists" >&2; exit 1; }
echo "$u" >>"$FAKE/users"
echo "$u:x:1001:1001::/home/$u:/bin/bash" >>"$FAKE/passwd"
echo "$u:!:19000:0:99999:7:::" >>"$FAKE/shadow"
mkdir -p "$QIMEN_TEST_ROOT/home/$u"
EOF2
mk userdel <<'EOF2'
#!/bin/bash
echo "userdel $*" >>"$CALLS"
rmh=0
[ "$1" = -r ] && { rmh=1; shift; }
u=$1
[ -z "${FAKE_USERDEL_FAIL:-}" ] || { echo "userdel: user $u is currently used by process 1234" >&2; exit 1; }
grep -qxF -- "$u" "$FAKE/users" 2>/dev/null || { echo "userdel: user '$u' does not exist" >&2; exit 6; }
grep -vxF -- "$u" "$FAKE/users" >"$FAKE/users.new"; mv -f "$FAKE/users.new" "$FAKE/users"
grep -v "^$u:" "$FAKE/passwd" >"$FAKE/passwd.new" 2>/dev/null; mv -f "$FAKE/passwd.new" "$FAKE/passwd"
grep -v "^$u:" "$FAKE/shadow" >"$FAKE/shadow.new" 2>/dev/null; mv -f "$FAKE/shadow.new" "$FAKE/shadow"
[ "$rmh" = 1 ] && rm -rf "$QIMEN_TEST_ROOT/home/$u"
exit 0
EOF2
mk visudo <<'EOF2'
#!/bin/bash
echo "visudo $*" >>"$CALLS"
[ -z "${FAKE_VISUDO_FAIL:-}" ] || exit 1
f=${!#}
grep -q BROKEN "$f" 2>/dev/null && { echo "$f: syntax error" >&2; exit 1; }
exit 0
EOF2
mk journalctl <<'EOF2'
#!/bin/bash
echo "journalctl $*" >>"$CALLS"
case "$1" in
  --vacuum-size=*)
    if [ "${FAKE_JOURNAL_DELETED:-1}" != 0 ]; then
      echo "Deleted archived journal /var/log/journal/abc/system.journal (8.0M)."
      echo "Deleted archived journal /var/log/journal/abc/user-1000.journal (4.0M)."
    fi ;;
esac
exit 0
EOF2
export PATH="$BIN:$PATH"

R="$QIMEN_TEST_ROOT"
# 一台干净的服务器：给定系统，SSH 默认端口，没有防火墙
fresh() {
  rm -rf "$FAKE" "$R"; mkdir -p "$FAKE" "$R/etc/ssh" "$R/etc/nginx/conf.d" "$R/var/lib/qimen/server/upload"
  : >"$CALLS"; : >"$FAKE/active"; : >"$FAKE/pkgs"; : >"$FAKE/fw-ports"; rm -f "$FAKE/selinux" "$FAKE/ufw-on"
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
  unset REPO_MIRROR TOOLS EPEL EPEL_MIRROR NGINX_CONF FIREWALL_PORTS SSH_PORT TARGET_USER NEW_PASSWORD NEW_IP GATEWAY DNS_SERVERS IFACE SSH_CONNECTION QIMEN_NODE_SSH_PORT QIMEN_NODES QIMEN_FIELD_IP QIMEN_FIELD_GATEWAY QIMEN_FIELD_IFACE
  unset FAKE_SSHD_FAIL FAKE_PWAUTH FAKE_START_FAIL FAKE_RELOAD_FAIL FAKE_RELOAD_DEAF FAKE_FW_FAIL FAKE_SELINUX FAKE_SEMANAGE_FAIL FAKE_REFRESH_FAIL FAKE_NM_CON FAKE_NM_REJECT FAKE_NETPLAN_FAIL FAKE_TIMER_FAIL FAKE_PING_OK FAKE_CHPASSWD_FAIL
  unset TOOLS_PRESETS REPO_FILE REPO_FILE_NAME DOCKER_REPO REGISTRY_MIRROR DOCKER_DATA_ROOT DOCKER_LOG_MAX_SIZE DOCKER_LOG_MAX_FILE DOCKER_ADDRESS_POOLS DOCKER_IPTABLES DOCKER_GROUP_USER COMPOSE_STANDALONE_URL
  unset SITE_NAME SITE_DOMAIN SITE_TYPE SITE_ROOT SITE_BACKEND SITE_PORT SITE_TLS SITE_TLS_CERT SITE_TLS_KEY SITE_HTTPS_PORT FIREWALL_SERVICES FIREWALL_FROM
  unset SSH_PERMIT_ROOT_LOGIN SSH_MAX_AUTH_TRIES SSH_LOGIN_GRACE_TIME SSH_CLIENT_ALIVE_INTERVAL SSH_CLIENT_ALIVE_COUNT_MAX SSH_ALLOW_TCP_FORWARDING SSH_EXTRA SWAP_SIZE SYSCTL_EXTRA LIMITS_NOFILE LIMITS_NPROC HOSTS_EXTRA CUSTOM_SCRIPT SSH_PUBKEYS
  unset IP_MODE IP_DHCP_TRIES JDK_VERSION JDK_PKG MAVEN_PKG MAVEN_URL MAVEN_MIRROR_URL MAVEN_MIRROR_OF MAVEN_LOCAL_REPO PYTHON_VERSION PYTHON_LINK PIP_INDEX_URL FAKE_CURL_TGZ OFFLINE OFFLINE_ISO OFFLINE_ISO_PATH OFFLINE_ISO_NOVERIFY OFFLINE_PKGS DOCKER_PKG COMPOSE_BIN FAKE_LOCAL_FAIL
  unset FAKE_DOCKER_ROOT FAKE_MIRRORS FAKE_USERMOD_FAIL FAKE_SYSCTL_FAIL FAKE_MKSWAP_FAIL FAKE_CURL_FAIL FAKE_SWARM FAKE_NGINX_VER FAKE_XFS
  unset STATUS_PORT CLEAN_ITEMS JOURNAL_MAX DOCKER_PRUNE_ALL NEW_USER NEW_USER_PASSWORD NEW_USER_GROUPS NEW_USER_NOPASSWD SUDO_MODE DELETE_HOME
  unset FAKE_USERADD_FAIL FAKE_USERDEL_FAIL FAKE_JOURNAL_DELETED FAKE_DOCKER_RECLAIMED FAKE_VISUDO_FAIL SUDO_USER
}
ST="$R/var/lib/qimen/server"

echo "== 清单和脚本 =="
check "安装 Docker 的函数和 Redis 包里的一字不差" /bin/bash -c '
  want=$(awk "/^install_docker\\(\\) \\{/{on=1} /^if ! command -v docker/{on=0} on" "$1/../redis/remote/prepare.sh")
  got=$(awk "/^install_docker\\(\\) \\{/{on=1} /^# ======== 原样部分结束/{on=0} on" "$2")
  [ -n "$want" ] && [ "$want" = "$got" ]' _ "$ROOT/src-tauri/packs/server" "$AGENT"
for a in check repo tools docker fw-open fw-enable ssh-port-add ssh-port-drop passwd ip-static ip-confirm jdk maven python hostname timezone timesync ssh-key ssh-password-off root-login disk-list disk-mount disk-umount disk-choices disk-mounted offline-repo offline-repo-off offline-pkgs custom repo-file fw-list fw-close sshd swap sysctl-extra limits hosts-extra status thp-off thp-on cleanup user-add user-sudo user-lock user-unlock user-del reboot poweroff; do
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
check "检查不改任何东西" /bin/bash -c '! grep -Ev "needs-restarting" "$1" | grep -Eq "install|modify|--add-port|allow|reload|restart|enable"' _ "$CALLS"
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
NEW_PASSWORD=short expect "密码太短：拒绝" 1 "至少 6 位" passwd
TARGET_USER=nobody1 expect "用户不存在：拒绝" 1 "没有用户 nobody1" passwd
TARGET_USER='root;id' expect "用户名里有怪字符：拒绝" 1 "不对" passwd
check "这几种情况都没有调 chpasswd" test ! -e "$FAKE/chpasswd.stdin"
FAKE_CHPASSWD_FAIL=1 expect "系统拒绝新密码：报错" 1 "改密码失败" passwd

echo "== 改成固定 IP（NetworkManager） =="
fresh rocky; echo NetworkManager >>"$FAKE/active"
# 一个按钮「固定 IP」：不填新地址 = 固定现在的，生效后自己确认，一步做完
FAKE_RUN_APPLY=1 expect "不填新地址：固定现在的地址，自己确认" 0 "已确认：网卡 eth0 固定用 10.0.0.50/24" ip-static
check "说了不用再点" /bin/bash -c 'printf "%s" "$1" | grep -q "这条命令会自己确认，不用再点" && printf "%s" "$1" | grep -q "新设置已经生效：网卡 eth0 10.0.0.50/24，网关 10.0.0.1"' _ "$OUT"
check "输出里没有「地址变了」那句（界面靠它决定要不要挂提醒）" /bin/bash -c '! printf "%s" "$1" | grep -q "地址变了，这条连接马上会断"' _ "$OUT"
check "网卡真的成了固定地址；定时器停了；等待标记清了" /bin/bash -c '[ "$(cat "$1")" = "eth0 10.0.0.50/24 10.0.0.1 static" ] && ! grep -qx qimen-ip-rollback.timer "$2" && [ ! -e "$3/ip-pending" ] && [ ! -e "$3/ip-rollback.sh" ]' _ "$FAKE/net" "$FAKE/active" "$ST"
check "先定自动改回去、再生效、最后才停定时器" /bin/bash -c 'a=$(grep -n "systemd-run --unit=qimen-ip-rollback" "$1" | head -1 | cut -d: -f1); b=$(grep -n "systemd-run --unit=qimen-ip-apply" "$1" | head -1 | cut -d: -f1); c=$(grep -n "^systemctl stop qimen-ip-rollback.timer$" "$1" | tail -1 | cut -d: -f1); [ "$a" -lt "$b" ] && [ "$b" -lt "$c" ]' _ "$CALLS"
FAKE_RUN_APPLY=1 expect "已经是固定的了再点一次：照样没事" 0 "已确认：网卡 eth0 固定用 10.0.0.50/24" ip-static
# 生效不了：立刻改回去，这条命令如实报失败
fresh rocky; echo NetworkManager >>"$FAKE/active"
FAKE_RUN_APPLY=1 FAKE_NM_UP_FAIL=1 expect "没能生效：报失败，已经改回去" 1 "没能生效，已经立刻改回原来的设置" ip-static
check "设置回到自动获取、定时器停了、没留等待标记" /bin/bash -c '[ "$(awk "\$1 == \"ipv4.method\" { print \$2 }" "$1")" = auto ] && ! grep -qx qimen-ip-rollback.timer "$2" && [ ! -e "$3/ip-pending" ]' _ "$FAKE/nm" "$FAKE/active" "$ST"
# 生效一直没做完（后台那一步没跑起来）：不确认，定时器留着兜底
fresh rocky; echo NetworkManager >>"$FAKE/active"
IP_WAIT_SECS=1 expect "等不到生效：不确认" 1 "等了 1 秒" ip-static
check "定时器还在、等待标记还在（到点会自己改回去）" /bin/bash -c 'grep -qx qimen-ip-rollback.timer "$1" && [ -e "$2/ip-pending" ]' _ "$FAKE/active" "$ST"
# 填了新地址、但和现在的一样：也按「地址没变」走
fresh rocky; echo NetworkManager >>"$FAKE/active"
NEW_IP=10.0.0.50 GATEWAY=10.0.0.9 FAKE_RUN_APPLY=1 expect "填的就是现在的地址（换了网关）：自己确认" 0 "已确认：网卡 eth0 固定用 10.0.0.50/24" ip-static
check "用的是填的网关" /bin/bash -c '[ "$(cat "$1")" = "eth0 10.0.0.50/24 10.0.0.9 static" ]' _ "$FAKE/net"

# 开机自动连接：原来关着的（装机时没勾「开机连接」）一并打开；NetworkManager 没设开机启动的也设上
fresh rocky; echo NetworkManager >>"$FAKE/active"; echo NetworkManager >"$FAKE/disabled"
printf 'ipv4.method auto\nipv4.addresses \nipv4.gateway \nipv4.dns \nconnection.autoconnect no\n' >"$FAKE/nm"
expect "检查环境：开机自动连接没开要醒目说出来" 0 "开机自动连接：没开——重启后这块网卡不会自己起来" check
FAKE_RUN_APPLY=1 expect "固定 IP 时把开机自动连接一并打开" 0 "开机自动连接：原来是关着的（重启后网卡不会自己起来），已经打开" ip-static
check "设置里是 yes；NetworkManager 设成了开机启动" /bin/bash -c '[ "$(awk "\$1 == \"connection.autoconnect\" { print \$2 }" "$1")" = yes ] && grep -q "systemctl enable NetworkManager" "$2" && printf "%s" "$3" | grep -q "NetworkManager 原来没有设成开机启动，已经设上"' _ "$FAKE/nm" "$CALLS" "$OUT"
expect "检查环境：现在是开着的" 0 "开机自动连接：开着" check
FAKE_RUN_APPLY=1 expect "已经开着的：不多说" 0 "开机自动连接：开着" ip-static
# 没确认被自动改回去：地址改回去，但开机自动连接不撤销（开着只有好处）
fresh rocky; echo NetworkManager >>"$FAKE/active"; export NEW_IP=10.0.0.88
printf 'ipv4.method auto\nipv4.addresses \nipv4.gateway \nipv4.dns \nconnection.autoconnect no\n' >"$FAKE/nm"
expect "换新地址" 0 "已经打开" ip-static
/bin/bash "$ST/ip-apply.sh"; /bin/bash "$ST/ip-rollback.sh"
check "改回去之后：地址回到自动获取，开机自动连接仍是开着的" /bin/bash -c '[ "$(awk "\$1 == \"ipv4.method\" { print \$2 }" "$1")" = auto ] && [ "$(awk "\$1 == \"connection.autoconnect\" { print \$2 }" "$1")" = yes ]' _ "$FAKE/nm"
unset NEW_IP

# 「先自动获取一个，再固定」（地址从哪来 = dhcp）
static_box() { # 一台已经是固定地址的服务器（10.0.0.50），路由器会分配的地址写在 $FAKE/dhcp 里（「- -」= 没有 DHCP）
  fresh rocky; echo NetworkManager >>"$FAKE/active"
  echo "eth0 10.0.0.50/24 10.0.0.1 static" >"$FAKE/net"
  printf 'ipv4.method manual\nipv4.addresses 10.0.0.50/24\nipv4.gateway 10.0.0.1\nipv4.dns 223.5.5.5\nconnection.autoconnect yes\n' >"$FAKE/nm"
  echo "$1" >"$FAKE/dhcp"
  export IP_MODE=dhcp IP_DHCP_TRIES=2 FAKE_RUN_APPLY=1
}
fresh rocky; echo NetworkManager >>"$FAKE/active"; export IP_MODE=dhcp FAKE_RUN_APPLY=1
expect "地址本来就是自动获取的：不用再问路由器，直接固定" 0 "就是路由器自动分配的，直接把它固定下来" ip-static
check "没有去探、自己确认了" /bin/bash -c '! grep -q "qimen-ip-dhcp" "$1" && printf "%s" "$2" | grep -q "已确认：网卡 eth0 固定用 10.0.0.50/24"' _ "$CALLS" "$OUT"
static_box "10.0.0.50/24 10.0.0.1"
expect "已经是固定的、路由器给的还是这个地址：直接固定、自己确认" 0 "路由器分配的就是现在这个地址（10.0.0.50/24）" ip-static
check "探的过程交给 systemd；探完设置改回了固定；最后自己确认" /bin/bash -c 'grep -q "systemd-run --unit=qimen-ip-dhcp /bin/bash .*ip-dhcp.sh" "$1" && [ "$(awk "\$1 == \"ipv4.method\" { print \$2 }" "$2")" = manual ] && printf "%s" "$3" | grep -q "已确认：网卡 eth0 固定用 10.0.0.50/24"' _ "$CALLS" "$FAKE/nm" "$OUT"
static_box "10.0.0.77/24 10.0.0.9"
expect "路由器给了另一个地址：先告诉用户是多少，再换过去" 0 "路由器分配给这台服务器的地址是 10.0.0.77（现在是 10.0.0.50）" ip-static
check "走的是换地址那一套：说了连接会断、要改连接地址；用路由器给的网关" /bin/bash -c 'printf "%s" "$1" | grep -q "地址变了，这条连接马上会断" && printf "%s" "$1" | grep -q "把这台服务器的连接地址改成 10.0.0.77" && printf "%s" "$1" | grep -q "10.0.0.50/24 → 10.0.0.77/24，网关 10.0.0.9"' _ "$OUT"
check "先探（改成自动）→ 改回原来的固定 → 定自动改回 → 才换成新地址" /bin/bash -c 'n() { grep -n -- "$1" "$2" | head -1 | cut -d: -f1; }; a=$(n "ipv4.method auto ipv4.addresses" "$1"); b=$(n "ipv4.method manual ipv4.addresses 10.0.0.50/24" "$1"); c=$(n "systemd-run --unit=qimen-ip-rollback" "$1"); d=$(n "ipv4.addresses 10.0.0.77/24" "$1"); [ -n "$a" ] && [ -n "$b" ] && [ -n "$c" ] && [ -n "$d" ] && [ "$a" -lt "$b" ] && [ "$b" -lt "$d" ] && [ "$d" -lt "$c" ]' _ "$CALLS"
cp "$ST/ip-dhcp.sh" /tmp/qfix2/ip-dhcp.sample 2>/dev/null || true
check "等确认的是新地址；改回脚本回到的是原来的固定地址（不是自动获取）" /bin/bash -c 'read -r i a t <"$1/ip-pending"; [ "$a" = 10.0.0.77 ] && grep -q "ipv4.method manual ipv4.addresses 10.0.0.50/24" "$1/ip-rollback.sh"' _ "$ST"
: >"$CALLS"
expect "几分钟内再点：不重新探（上一次还在等确认）" 1 "还在等确认" ip-static
static_box "- -"
expect "这个网络没有自动分配：说清楚，原来的设置不变" 1 "路由器没有分配地址" ip-static
check "设置和地址都还是原来的固定地址，没有定定时器" /bin/bash -c '[ "$(cat "$1")" = "eth0 10.0.0.50/24 10.0.0.1 static" ] && [ "$(awk "\$1 == \"ipv4.addresses\" { print \$2 }" "$2")" = 10.0.0.50/24 ] && ! grep -q "qimen-ip-rollback" "$3" && [ ! -e "$4/ip-pending" ]' _ "$FAKE/net" "$FAKE/nm" "$CALLS" "$ST"
static_box "10.0.0.77/24 10.0.0.9"
NEW_IP=10.0.0.88 expect "选了自动获取又填了新地址：拒绝" 1 "两样只能要一样" ip-static
check "什么都没动" /bin/bash -c '! grep -Eq "connection modify|systemd-run" "$1"' _ "$CALLS"
fresh ubuntu 22.04; mkdir -p "$R/etc/netplan"; echo "network: {version: 2}" >"$R/etc/netplan/50-cloud-init.yaml"; export IP_MODE=dhcp
expect "netplan 管的网络：这种方式不支持，说清怎么办" 1 "现在只支持 NetworkManager" ip-static
unset IP_MODE IP_DHCP_TRIES FAKE_RUN_APPLY

# 下面是两个零件分开测：只固定不确认（ip-pin）、等生效（ip-wait）
fresh rocky; echo NetworkManager >>"$FAKE/active"
NEW_IP=10.0.0.99/24 GATEWAY=10.0.0.9 DNS_SERVERS=9.9.9.9 expect "固定现在的地址（参数里填的新地址一概不看）" 0 "10.0.0.50/24 → 10.0.0.50/24" ip-pin
check "用现在的网关和 DNS" has "$CALLS" "nmcli connection modify System eth0 ipv4.method manual ipv4.addresses 10.0.0.50/24 ipv4.gateway 10.0.0.1 ipv4.dns 223.5.5.5,114.114.114.114"
check "定了 5 分钟后自动改回去" has "$CALLS" "systemd-run --unit=qimen-ip-rollback --on-active=300 /bin/bash $ST/ip-rollback.sh"
check "改回去的脚本会恢复成自动获取、清掉等待标记" /bin/bash -c 'grep -q "nmcli connection modify System\\\\ eth0 ipv4.method auto" "$1" && grep -q "nmcli connection up System\\\\ eth0" "$1" && grep -q "ip-pending" "$1" && [ -x "$1" ]' _ "$ST/ip-rollback.sh"
check "记下了在等确认" /bin/bash -c 'read -r i a t <"$1"; [ "$i" = eth0 ] && [ "$a" = 10.0.0.50 ]' _ "$ST/ip-pending"
check "生效交给 systemd 去做（不挂在这条 SSH 会话下面）" has "$CALLS" "systemd-run --unit=qimen-ip-apply /bin/bash $ST/ip-apply.sh"
check "先清掉同名的旧单元再定（否则 systemd-run 会拒绝）" before "systemctl reset-failed qimen-ip-rollback.timer qimen-ip-rollback.service" "systemd-run --unit=qimen-ip-rollback"
check "生效之前网卡上的地址还没变、还是自动获取" /bin/bash -c 'grep -q "dynamic$" "$1"' _ "$FAKE/net"
check "后台生效的脚本：成了记一笔，不成立刻改回去并停掉定时器" /bin/bash -c 'grep -q "^sleep 2$" "$1" && grep -q "^if nmcli connection up System\\\\ eth0; then$" "$1" && grep -q "echo ok > .*ip-applied" "$1" && grep -q "echo failed > .*ip-applied" "$1" && grep -q "/bin/bash .*ip-rollback.sh" "$1" && grep -q "systemctl stop qimen-ip-rollback.timer" "$1" && [ -x "$1" ]' _ "$ST/ip-apply.sh"
NEW_IP=10.0.0.88 expect "上一次还在等确认：不许再改" 1 "还在等确认" ip-static
expect "上一次还在等确认：也不许再固定" 1 "还在等确认" ip-pin
: >"$CALLS"
IP_WAIT_SECS=1 expect "还没生效完：等到时限就停，不确认" 1 "等了 1 秒" ip-wait
check "等不到时没有停定时器、等待标记还在" /bin/bash -c '! grep -q "stop qimen-ip-rollback.timer" "$1" && [ -e "$2/ip-pending" ]' _ "$CALLS" "$ST"
echo failed >"$ST/ip-applied"
expect "没能生效：如实报" 1 "没能生效，已经立刻改回原来的设置" ip-wait
/bin/bash "$ST/ip-apply.sh"
check "后台脚本真跑一遍：记下生效了" /bin/bash -c '[ "$(cat "$1")" = ok ]' _ "$ST/ip-applied"
expect "生效了：核对地址和网关" 0 "新设置已经生效：网卡 eth0 10.0.0.50/24，网关 10.0.0.1" ip-wait
check "等的这一步只看不改" /bin/bash -c '! grep -q "stop qimen-ip-rollback.timer" "$1" && [ -e "$2/ip-pending" ]' _ "$CALLS" "$ST"
expect "确认：取消自动改回" 0 "不会再自动改回去（重启后也是这个地址）" ip-confirm
check "生效的记号和后台脚本也清掉了" /bin/bash -c '[ ! -e "$1/ip-applied" ] && [ ! -e "$1/ip-apply.sh" ]' _ "$ST"
expect "没有在等的：等这一步直接过" 0 "没有在等生效的改动" ip-wait
check "定时器停了，等待标记和改回脚本清掉了" /bin/bash -c 'grep -q "systemctl stop qimen-ip-rollback.timer" "$1" && [ ! -e "$2/ip-pending" ] && [ ! -e "$2/ip-rollback.sh" ]' _ "$CALLS" "$ST"
expect "没有在等确认的：说明一下" 0 "没有在等确认的改动" ip-confirm

# 没确认、到点自动改回去了：之后再点确认要明说「来不及了」，不能说成没事
fresh rocky; echo NetworkManager >>"$FAKE/active"
expect "再固定一次" 0 "10.0.0.50/24 → 10.0.0.50/24" ip-pin
/bin/bash "$ST/ip-rollback.sh"
check "改回去时记下了时间、清了等待标记" /bin/bash -c '[ -s "$1/ip-rolled-back" ] && [ ! -e "$1/ip-pending" ]' _ "$ST"
expect "改回去之后才点确认：明说来不及了" 1 "来不及了" ip-confirm
expect "检查环境里也说" 0 "自动改回了原来的设置" check
grep -vx qimen-ip-rollback.timer "$FAKE/active" >"$FAKE/active.new"; mv -f "$FAKE/active.new" "$FAKE/active"
expect "重新固定：上次的记号清掉" 0 "10.0.0.50/24 → 10.0.0.50/24" ip-pin
check "「改回去过」的记号没了" test ! -e "$ST/ip-rolled-back"
# 服务器重启过：一次性的定时器没了，等待标记还在——不能永远卡在「还在等确认」
grep -vx qimen-ip-rollback.timer "$FAKE/active" >"$FAKE/active.new"; mv -f "$FAKE/active.new" "$FAKE/active"
expect "定时器已经不在了（重启过）：说明一下，接着改" 0 "定时器已经不在了" ip-pin
check "重新定了定时器、重新记了等待标记" /bin/bash -c 'grep -qx qimen-ip-rollback.timer "$1" && [ -e "$2/ip-pending" ]' _ "$FAKE/active" "$ST"

fresh rocky; echo NetworkManager >>"$FAKE/active"; export NEW_IP=10.0.0.88 GATEWAY=10.0.0.254 DNS_SERVERS="8.8.8.8 1.1.1.1"
expect "换成别的地址（没写前缀就沿用现在的）" 0 "10.0.0.50/24 → 10.0.0.88/24" ip-static
check "用填的网关和 DNS" has "$CALLS" "ipv4.addresses 10.0.0.88/24 ipv4.gateway 10.0.0.254 ipv4.dns 8.8.8.8,1.1.1.1"
check "先定自动改回去，后记等待标记" before "nmcli connection modify System eth0 ipv4.method manual" "systemd-run"
check "输出里有「地址变了」那句（界面看到它才挂「还没确认」的提醒）" /bin/bash -c 'printf "%s" "$1" | grep -q "地址变了，这条连接马上会断"' _ "$OUT"
check "提示连接会断、要改连接地址" /bin/bash -c 'printf "%s" "$1" | grep -q "把这台服务器的连接地址改成 10.0.0.88"' _ "$OUT"
expect "新地址还没生效时确认：拒绝" 1 "新设置还没生效" ip-confirm
check "拒绝时定时器没停" /bin/bash -c '! grep -q "stop qimen-ip-rollback.timer" <(sed -n "/ip-confirm/,\$p" "$1") && [ -e "$2/ip-pending" ]' _ "$CALLS" "$ST"
/bin/bash "$ST/ip-apply.sh"
check "生效脚本真跑一遍：网卡换成了新地址、新网关，不再是自动获取" /bin/bash -c '[ "$(cat "$1")" = "eth0 10.0.0.88/24 10.0.0.254 static" ] && [ "$(cat "$2")" = ok ]' _ "$FAKE/net" "$ST/ip-applied"
expect "新地址生效后确认" 0 "固定用 10.0.0.88/24" ip-confirm

# 生效失败（NetworkManager 激活不了）：立刻改回去，不等 5 分钟；到点改回去的脚本真跑一遍，设置和地址都回到原来的
fresh rocky; echo NetworkManager >>"$FAKE/active"; export NEW_IP=10.0.0.88 GATEWAY=10.0.0.254
expect "再换一次" 0 "10.0.0.50/24 → 10.0.0.88/24" ip-static
FAKE_NM_UP_FAIL=1 /bin/bash "$ST/ip-apply.sh"
check "没能生效：记下失败、设置改回自动获取、定时器停了、等待标记清了" /bin/bash -c '[ "$(cat "$1/ip-applied")" = failed ] && [ "$(awk "\$1 == \"ipv4.method\" { print \$2 }" "$2")" = auto ] && ! grep -qx qimen-ip-rollback.timer "$3" && [ ! -e "$1/ip-pending" ] && [ -s "$1/ip-rolled-back" ]' _ "$ST" "$FAKE/nm" "$FAKE/active"
check "原话留在日志里" grep -q "Connection activation failed" "$ST/ip-apply.log"
expect "等这一步如实报、带原话" 1 "Connection activation failed" ip-wait
expect "重新来一遍" 0 "10.0.0.50/24 → 10.0.0.88/24" ip-static
/bin/bash "$ST/ip-apply.sh"
check "这次生效了" /bin/bash -c '[ "$(cat "$1")" = "eth0 10.0.0.88/24 10.0.0.254 static" ]' _ "$FAKE/net"
/bin/bash "$ST/ip-rollback.sh"
check "到点没确认：改回脚本真跑一遍，地址回到自动获取的那个" /bin/bash -c '[ "$(cat "$1")" = "eth0 10.0.0.50/24 10.0.0.1 dynamic" ] && [ "$(awk "\$1 == \"ipv4.method\" { print \$2 }" "$2")" = auto ]' _ "$FAKE/net" "$FAKE/nm"
# 上次改回去时失败了：服务留在「失败」状态，同名的单元占着——下一次还得定得了定时器
grep -vx qimen-ip-rollback.timer "$FAKE/active" >"$FAKE/active.new"; mv -f "$FAKE/active.new" "$FAKE/active"
printf 'qimen-ip-rollback.service\nqimen-ip-apply.service\n' >"$FAKE/failed-units"
expect "上次的单元留在失败状态：照样定得了定时器" 0 "10.0.0.50/24 → 10.0.0.88/24" ip-static
check "定时器在、失败状态清掉了" /bin/bash -c 'grep -qx qimen-ip-rollback.timer "$1" && [ ! -s "$2" ]' _ "$FAKE/active" "$FAKE/failed-units"
unset GATEWAY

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
check "设置恢复成原来的（自动获取），没留等待标记，没有去生效" /bin/bash -c 'tail -1 "$1" | grep -q "nmcli connection modify System eth0 ipv4.method auto" && [ ! -e "$2/ip-pending" ] && [ ! -e "$2/ip-apply.sh" ] && ! grep -q "qimen-ip-apply" "$1" && [ "$(awk "\$1 == \"ipv4.method\" { print \$2 }" "$3")" = auto ]' _ "$CALLS" "$ST" "$FAKE/nm"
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
check "生效的动作是 netplan apply" grep -qx "if netplan apply; then" "$ST/ip-apply.sh"
fresh ubuntu 20.04; mkdir -p "$R/etc/netplan"; echo "network: {version: 2}" >"$R/etc/netplan/50-cloud-init.yaml"; export NEW_IP=10.0.0.77/24
expect "Ubuntu 20.04：用老写法" 0 "由 netplan 管" ip-static
check "老版本用 gateway4" /bin/bash -c 'grep -q "gateway4: 10.0.0.1" "$1" && ! grep -q "to: default" "$1"' _ "$Y"
fresh ubuntu 22.04; mkdir -p "$R/etc/netplan"; echo "network: {version: 2}" >"$R/etc/netplan/50-cloud-init.yaml"; export NEW_IP=10.0.0.77/24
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
case "$1" in
  passwd) grep "^$2:" "$FAKE/passwd" ;;
  shadow) grep "^$2:" "$FAKE/shadow" ;;
  group) grep -qxF -- "$2" "$FAKE/group-names" 2>/dev/null || exit 2 ;;
esac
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

echo "== EPEL 源 =="
# 前面的用例可能把 dnf / apt-get 的替身换成了「怎么调都成功」的简化版：先换回通用的那套
pkg_fakes
fresh ubuntu
expect "Debian / Ubuntu：不需要 EPEL" 1 "Debian / Ubuntu 不需要它" epel
fresh rocky; more_env
export OFFLINE=true
expect "不能上网：说清楚两条出路" 1 "EPEL 要从网上下" epel
unset OFFLINE
mkdir -p "$R/etc/yum.repos.d"; : >"$R/etc/yum.repos.d/epel.repo"
expect "已经有 EPEL 源：不动它" 0 "已经有 EPEL 源了：epel.repo" epel
check "没有去装也没有去刷新" /bin/bash -c '! grep -Eq "^(dnf|yum|curl) " "$1"' _ "$CALLS"
fresh rocky; more_env; : >"$CALLS"
printf 'epel-release\n' >"$FAKE/repo"
expect "系统源里有 epel-release：装它" 0 "已装上 epel-release" epel
check "装的是 epel-release，装完刷新了索引" /bin/bash -c 'grep -q "^dnf install -y -q epel-release$" "$1" && grep -q "^dnf makecache" "$1"' _ "$CALLS"
# 假 dnf 装 epel-release 不会真的生成源文件：写一份空的让它算「装好了」，免得走到写镜像源那一步
fresh rocky; more_env; : >"$CALLS"
expect "系统源里没有：写一份镜像站的源（el9）" 0 "EPEL 源已配置好" epel
check "写的地址对（按 x86_64 试了镜像，baseurl 里留 \$basearch）" /bin/bash -c 'grep -q "^curl .*https://mirrors.aliyun.com/epel/9/Everything/x86_64/repodata/repomd.xml" "$1" && grep -q "^baseurl=https://mirrors.aliyun.com/epel/9/Everything/\\\$basearch$" "$2"' _ "$CALLS" "$R/etc/yum.repos.d/qimen-epel.repo"
check "不校验签名，并写了怎么改回校验" /bin/bash -c 'grep -q "^gpgcheck=0$" "$1" && grep -q "RPM-GPG-KEY-EPEL-9" "$1"' _ "$R/etc/yum.repos.d/qimen-epel.repo"
expect "再做一次：已经有了" 0 "已经有 EPEL 源了：qimen-epel.repo" epel
fresh centos7; more_env
FAKE_CURL_FAIL=1 expect "镜像连不上：报错并给替代" 1 "连不上 EPEL 镜像" epel
check "没有留下半截的源文件" /bin/bash -c '[ ! -e "$1" ]' _ "$R/etc/yum.repos.d/qimen-epel.repo"
fresh rocky; more_env
EPEL_MIRROR="https://mirrors.tuna.tsinghua.edu.cn/epel" expect "可以换镜像" 0 "mirrors.tuna.tsinghua.edu.cn/epel/9" epel
fresh rocky; more_env
EPEL_MIRROR="ftp.example" expect "镜像地址写法不对" 1 "要写成 http(s)://" epel

echo "== 停止 / 禁用防火墙、SELinux =="
fresh rocky; more_env; echo firewalld >>"$FAKE/active"
expect "停止防火墙（firewalld）：这次开机不再拦" 0 "firewalld 已停止" fw-stop
check "firewalld 真的不在运行了" /bin/bash -c '! grep -qx firewalld "$1"' _ "$FAKE/active"
check "只是停，没有设成开机不启动" /bin/bash -c '! grep -q "disable" "$1"' _ "$CALLS"
expect "再点一次：本来就没开着" 0 "现在就没开着" fw-stop
fresh rocky; more_env; echo firewalld >>"$FAKE/active"
expect "禁用防火墙：停止并设成开机不启动" 0 "已停止并设为开机不启动" fw-disable
check "disable --now 一起做了" /bin/bash -c 'grep -q "systemctl disable --now firewalld" "$1" && ! grep -qx firewalld "$2"' _ "$CALLS" "$FAKE/active"
fresh ubuntu; more_env; touch "$FAKE/ufw-on"
expect "ufw：关掉并说清楚不会自己再开" 0 "重启也不会自己打开" fw-stop
check "ufw 真的关了" /bin/bash -c '[ ! -e "$1" ]' _ "$FAKE/ufw-on"
fresh ubuntu; more_env
expect "没有防火墙在跑：什么都不做" 0 "没有在运行" fw-stop
fresh rocky; more_env
FAKE_SELINUX=Enforcing expect "SELinux：切到宽容模式" 0 "已切到宽容模式" selinux-stop
check "setenforce 0 执行了、状态变成 Permissive" /bin/bash -c 'grep -q "^setenforce 0$" "$1" && [ "$(cat "$2")" = Permissive ]' _ "$CALLS" "$FAKE/selinux"
expect "SELinux 已经是宽容：不用改" 0 "已经是宽容模式" selinux-stop
fresh rocky; more_env
expect "SELinux 本来就是关着的" 0 "现在是关着的" selinux-stop
fresh rocky; more_env; mkdir -p "$R/etc/selinux"
printf 'SELINUX=enforcing\nSELINUXTYPE=targeted\n' >"$R/etc/selinux/config"
FAKE_SELINUX=Enforcing expect "禁用 SELinux：改配置、这次开机先切宽容" 0 "已设为禁用" selinux-disable
check "配置改成 disabled，别的行没动，留了备份" /bin/bash -c 'grep -q "^SELINUX=disabled$" "$1" && grep -q "^SELINUXTYPE=targeted$" "$1" && grep -q "^SELINUX=enforcing$" "$2"' _ "$R/etc/selinux/config" "$R/etc/selinux/config.qimen-prev"
check "这次开机也切到了宽容" /bin/bash -c '[ "$(cat "$1")" = Permissive ]' _ "$FAKE/selinux"
expect "再做一次：已经是禁用" 0 "已经是禁用的" selinux-disable
fresh ubuntu; more_env
PATH=/usr/bin:/bin expect "没有 SELinux 的系统：停止" 1 "没有 SELinux" selinux-stop
PATH=/usr/bin:/bin expect "没有 SELinux 的系统：禁用" 1 "没有可禁用的" selinux-disable

echo "== 工具组 =="
fresh ubuntu
printf 'curl\nwget\nvim\ntar\nunzip\nzip\nrsync\nextra\n' >"$FAKE/repo"
TOOLS_PRESETS="basic" TOOLS="curl extra" expect "预设 basic + 自定义：合起来装，重复的只装一次" 0 "这次装上： curl wget vim tar unzip zip rsync extra" tools
check "curl 只装了一次（去重了）" /bin/bash -c '[ "$(grep -c "^apt-get install .* curl$" "$1")" = 1 ]' _ "$CALLS"
TOOLS_PRESETS=weird expect "不认识的工具组：拒绝" 1 "不认识的工具组" tools
fresh ubuntu
expect "没有工具组也没有自定义：不算成功" 1 "没有选工具组" tools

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
REGISTRY_MIRROR=https://m.example expect "已经有 daemon.json（别人写的）：不动" 0 "没有改动" docker
check "文件没动" /bin/bash -c '[ "$(cat "$1")" = "{\"x\":1}" ]' _ "$R/etc/docker/daemon.json"
check "把要加的内容说出来，让用户自己合进去" /bin/bash -c 'printf "%s" "$1" | grep -q "registry-mirrors" && printf "%s" "$1" | grep -q "手工合并进去"' _ "$OUT"
# 自己写的那份可以跟着参数改：先没填镜像加速、后来才填（用户的真实情况）
fresh ubuntu; export DOCKER_LOG_MAX_SIZE=50m
expect "第一次：只有日志轮转" 0 "已写入" docker
check "留了「这是我写的」的标记" test -e "$R/etc/docker/.qimen-server-managed"
: >"$CALLS"
REGISTRY_MIRROR=https://docker.m.daocloud.io expect "后来加了镜像加速：更新自己写的那份" 0 "已更新" docker
check "新内容里有镜像加速、日志轮转还在、旧的留了一份、是合法 JSON" /bin/bash -c 'grep -q "https://docker.m.daocloud.io" "$1" && grep -q "max-size" "$1" && [ -s "$1.qimen-prev" ] && ! grep -q daocloud "$1.qimen-prev" && python3 -c "import json,sys; json.load(open(sys.argv[1]))" "$1"' _ "$R/etc/docker/daemon.json"
check "让运行中的 Docker 用上（reload 或 restart）" /bin/bash -c 'grep -Eq "systemctl (reload|restart) docker" "$1"' _ "$CALLS"
: >"$CALLS"
REGISTRY_MIRROR=https://docker.m.daocloud.io expect "再来一次、没有变化：不动" 0 "Docker 已经装了" docker
check "没有再写、没有 reload" /bin/bash -c '! grep -Eq "systemctl (reload|restart) docker" "$1" && ! printf "%s" "$2" | grep -q "已更新"' _ "$CALLS" "$OUT"
cp "$R/etc/docker/daemon.json" "$TMP/dj.keep"
REGISTRY_MIRROR=https://docker.m.daocloud.io DOCKER_DATA_ROOT=/data/docker expect "已经装好的 Docker 不替用户换数据目录" 0 "没有改成 /data/docker" docker
check "文件一个字没动" cmp -s "$R/etc/docker/daemon.json" "$TMP/dj.keep"
unset DOCKER_LOG_MAX_SIZE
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
REPO_FILE="" expect "没选文件：不算成功" 1 "没有选自定义源文件" repo-file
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
ROOT_PASSWORD=short expect "密码太短：不动" 1 "至少 6 位" root-login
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
echo "Filesystem Type Size Used Avail Use% Mounted on"
cat "$FAKE/df" 2>/dev/null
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

echo "== 设置没填就无事可做的：不算成功 =="
fresh rocky; echo firewalld >>"$FAKE/active"; export FIREWALL_PORTS="" FIREWALL_SERVICES="" SWAP_SIZE=""
expect "放行端口：一项都没填" 1 "没有选要放行的服务、也没有填端口。什么都没有做" fw-open
expect "关闭端口：一项都没填" 1 "没有填要关闭的端口。什么都没有做" fw-close
expect "swap：没填大小" 1 "没有填 swap 大小。什么都没有做" swap
check "这几次什么都没碰" /bin/bash -c '! grep -Eq "firewall-cmd --(add|remove)|swapon|fallocate|mkswap" "$1"' _ "$CALLS"
unset FIREWALL_PORTS FIREWALL_SERVICES SWAP_SIZE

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
  # 红帽系：系统自带发行版的签名公钥
  case "$1" in rocky | centos7) mkdir -p "$R/etc/pki/rpm-gpg"; : >"$R/etc/pki/rpm-gpg/RPM-GPG-KEY-official"; : >"$R/etc/pki/rpm-gpg/RPM-GPG-KEY-testing" ;; esac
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
expect "没有选光盘：不算成功" 1 "没有选系统安装光盘" offline-repo
check "什么都没做" /bin/bash -c '! grep -Eq "^mount |makecache" "$1" && [ ! -e "$2/etc/yum.repos.d/qimen-iso.repo" ]' _ "$CALLS" "$R"
expect "没配过就撤：说明一下，不动" 0 "没有配过离线软件源" offline-repo-off

# 配置离线软件源：CentOS 8 / Rocky 这类（BaseOS + AppStream）
mkdir -p "$ISO/BaseOS/repodata" "$ISO/AppStream/repodata"
export OFFLINE_ISO_PATH=/root/dvd.iso
expect "用服务器上的 ISO 配置离线软件源" 0 "离线软件源已配好：/root/dvd.iso 挂在 /mnt/qimen-iso" offline-repo
check "只读、按回环设备挂上" grep -qx "mount -o loop,ro $R/root/dvd.iso /mnt/qimen-iso" "$CALLS"
check "两个仓库都写进去了，平时不参与（enabled=0）" /bin/bash -c 'grep -qx "\[qimen-iso-baseos\]" "$1" && grep -qx "baseurl=file:///mnt/qimen-iso/BaseOS" "$1" && grep -qx "\[qimen-iso-appstream\]" "$1" && grep -qx "baseurl=file:///mnt/qimen-iso/AppStream" "$1" && [ "$(grep -c "^enabled=0$" "$1")" = 2 ] && ! grep -q "^enabled=1" "$1"' _ "$R/etc/yum.repos.d/qimen-iso.repo"
check "装软件时校验签名：用系统自带的公钥（路径不带测试用的前缀）" /bin/bash -c '[ "$(grep -c "^gpgcheck=1$" "$1")" = 2 ] && ! grep -q "^gpgcheck=0" "$1" && [ "$(grep -c "^gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-official file:///etc/pki/rpm-gpg/RPM-GPG-KEY-testing$" "$1")" = 2 ]' _ "$R/etc/yum.repos.d/qimen-iso.repo"
check "说了会校验签名" /bin/bash -c 'printf "%s" "$1" | grep -q "签名：装软件时校验签名"' _ "$OUT"
check "当场验证：只用这个源刷新了索引" grep -q -- "dnf makecache -q --disablerepo=\* --enablerepo=qimen-iso\*" "$CALLS"
check "开机自动挂上：只读、nofail、带标记；原来的行没动" /bin/bash -c 'grep -qx "/root/dvd.iso /mnt/qimen-iso iso9660 loop,ro,nofail 0 0 # qimen-iso" "$1" && grep -qx "UUID=uuid-root / xfs defaults 0 0" "$1"' _ "$FSTAB"
# 之后装软件只走离线源
printf 'htop\n' >"$FAKE/repo"; : >"$CALLS"
expect "有了离线软件源：缺的工具从它这里装" 0 "这次装上： htop" tools
check "装的时候别的源一律不碰" /bin/bash -c 'grep -q -- "dnf install -y -q --disablerepo=\* --enablerepo=qimen-iso\* htop" "$1" && ! grep "^dnf " "$1" | grep -v "clean" | grep -vq -- "--disablerepo=\*"' _ "$CALLS"
printf 'htop\n' >"$FAKE/repo"; echo nano >"$FAKE/pkgs"; export TOOLS="nano htop tmux"
expect "光盘里没有的工具：说清是光盘里没有、该怎么办" 1 "没装上：tmux——离线软件源（系统光盘）里没有" tools
check "有的那个照样装上了，并指到「安装离线软件包」" /bin/bash -c 'grep -qx htop "$1" && printf "%s" "$2" | grep -q "这次装上： htop" && printf "%s" "$2" | grep -q "用「安装离线软件包」"' _ "$FAKE/pkgs" "$OUT"
export TOOLS="nano htop"
expect "检查环境：离线软件源已配好" 0 "只用离线软件源（$R/root/dvd.iso 挂在 /mnt/qimen-iso）" check
unset OFFLINE_ISO_PATH
expect "已经配好、这次没选光盘：不动" 0 "离线软件源已经配好了" offline-repo
# 换一张光盘：先卸掉原来的；fstab 里那一行是替换不是多写
: >"$R/root/other.iso"; : >"$CALLS"
OFFLINE_ISO_PATH=/root/other.iso expect "换一张光盘" 0 "/root/other.iso 挂在" offline-repo
check "先卸后挂、fstab 里只有一行" /bin/bash -c 'before() { a=$(grep -n -- "$1" "$3" | head -1 | cut -d: -f1); b=$(grep -n -- "$2" "$3" | head -1 | cut -d: -f1); [ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ]; }; before "^umount /mnt/qimen-iso" "^mount -o loop,ro" "$1" && [ "$(grep -c "qimen-iso$" "$2")" = 1 ] && grep -q "^/root/other.iso " "$2"' _ "$CALLS" "$FSTAB"
# 配好了离线软件源就自动只用它，不用另外勾「不能上网」
unset OFFLINE; printf 'htop\ntree\n' >"$FAKE/repo"; echo nano >"$FAKE/pkgs"; export TOOLS="nano tree"; : >"$CALLS"
expect "没勾「不能上网」、但配了离线软件源：照样只从它这里装" 0 "这次装上： tree" tools
check "别的源一律不碰（没勾也一样）" /bin/bash -c 'grep -q -- "dnf install -y -q --disablerepo=\* --enablerepo=qimen-iso\* tree" "$1" && ! grep "^dnf " "$1" | grep -v "clean" | grep -vq -- "--disablerepo=\*"' _ "$CALLS"
OFFLINE_ISO_PATH=/root/dvd.iso expect "配的时候说清：从现在起只用它、怎么撤" 0 "点「撤掉离线软件源」" offline-repo
# 撤掉：卸光盘、删源文件、去掉 fstab 里那一行；之后回到网上的源
cp "$FSTAB" "$TMP/fstab.iso"; : >"$CALLS"
expect "撤掉离线软件源" 0 "离线软件源已经撤掉" offline-repo-off
check "光盘卸了、源文件删了、fstab 里那一行去掉了、别的行没动" /bin/bash -c 'grep -qx "umount /mnt/qimen-iso" "$1" && [ ! -e "$2/etc/yum.repos.d/qimen-iso.repo" ] && ! grep -q qimen-iso "$3" && grep -qx "UUID=uuid-root / xfs defaults 0 0" "$3" && ! grep -q qimen-iso "$4"' _ "$CALLS" "$R" "$FSTAB" "$MOUNTS"
echo nano >"$FAKE/pkgs"; export TOOLS="nano htop"; : >"$CALLS"
expect "撤掉之后装软件走网上的源" 0 "这次装上： htop" tools
check "没有再限定离线源" /bin/bash -c 'grep -q "^dnf install" "$1" && ! grep -q -- "--disablerepo" "$1"' _ "$CALLS"
OFFLINE=true expect "还勾着「不能上网」时撤：提醒去掉勾" 0 "没有配过离线软件源" offline-repo-off
check "提醒了" /bin/bash -c 'printf "%s" "$1" | grep -q "还勾着「这台服务器不能上网」"' _ "$OUT"
# 在线装失败（服务器其实上不了网）：告诉用户有「配置离线软件源」这条路
echo nano >"$FAKE/pkgs"; : >"$CALLS"
FAKE_REFRESH_FAIL=1 expect "在线的源用不了：指到「配置离线软件源」" 1 "点「配置离线软件源」" tools
export OFFLINE=true

# 系统里没有签名公钥：校验不了，不悄悄跳过——要用户明确勾「不校验签名」
off_fresh rocky; rm -rf "$R/etc/pki"; mkdir -p "$ISO/BaseOS/repodata"; export OFFLINE_ISO_PATH=/root/dvd.iso
expect "没有公钥、没勾不校验：不配" 1 "勾上「不校验签名」再点一次" offline-repo
check "没留下源文件、光盘卸掉了、fstab 没动" /bin/bash -c '[ ! -e "$1/etc/yum.repos.d/qimen-iso.repo" ] && ! grep -q qimen-iso "$2" && ! grep -q qimen-iso "$3"' _ "$R" "$MOUNTS" "$FSTAB"
OFFLINE_ISO_NOVERIFY=true expect "勾了不校验签名：照配，并如实说" 0 "签名：不校验签名" offline-repo
check "源文件里是 gpgcheck=0、没有 gpgkey" /bin/bash -c 'grep -q "^gpgcheck=0$" "$1" && ! grep -q "^gpgcheck=1\|^gpgkey" "$1"' _ "$R/etc/yum.repos.d/qimen-iso.repo"
off_fresh rocky; mkdir -p "$ISO/BaseOS/repodata"; export OFFLINE_ISO_PATH=/root/dvd.iso
OFFLINE_ISO_NOVERIFY=true expect "有公钥但勾了不校验：按不校验配" 0 "签名：不校验签名" offline-repo
check "gpgcheck=0" /bin/bash -c 'grep -q "^gpgcheck=0$" "$1" && ! grep -q "^gpgkey" "$1"' _ "$R/etc/yum.repos.d/qimen-iso.repo"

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
expect "光盘没带签名文件、没勾不校验：不配" 1 "没有带签名文件" offline-repo
check "没留下源文件、光盘卸掉了" /bin/bash -c '[ ! -e "$1/etc/apt/sources.list.d/qimen-iso.list" ] && ! grep -q qimen-iso "$2"' _ "$R" "$MOUNTS"
OFFLINE_ISO_NOVERIFY=true expect "勾了不校验签名：按 trusted=yes 配" 0 "签名：不校验签名" offline-repo
check "源文件带 trusted=yes" grep -qx "deb \[trusted=yes\] file:///mnt/qimen-iso jammy main restricted" "$R/etc/apt/sources.list.d/qimen-iso.list"
off_fresh ubuntu; mkdir -p "$ISO/dists/jammy/main" "$ISO/dists/jammy/restricted"; ln -s jammy "$ISO/dists/stable"; : >"$ISO/dists/jammy/Release.gpg"; export OFFLINE_ISO_PATH=/root/dvd.iso
expect "Ubuntu 光盘" 0 "可用的仓库：jammy：main restricted" offline-repo
check "源文件：本机路径、代号是真的那个（不是 stable 这个链接）；带签名的光盘不写 trusted=yes，让 apt 照常校验" grep -qx "deb file:///mnt/qimen-iso jammy main restricted" "$R/etc/apt/sources.list.d/qimen-iso.list"
check "刷新时只用这一个源" grep -q -- "apt-get update -q -o Dir::Etc::sourcelist=$R/etc/apt/sources.list.d/qimen-iso.list -o Dir::Etc::sourceparts=-" "$CALLS"
export TOOLS=nano; echo nano >"$FAKE/repo"; : >"$CALLS"
expect "Ubuntu：从离线源装" 0 "这次装上： nano" tools
check "apt 装的时候也只用这一个源" grep -q -- "apt-get install -y -q -o Dir::Etc::sourcelist=$R/etc/apt/sources.list.d/qimen-iso.list -o Dir::Etc::sourceparts=- nano" "$CALLS"
off_fresh debian; mkdir -p "$ISO/dists"; export OFFLINE_ISO_PATH=/root/dvd.iso
expect "不是 Debian / Ubuntu 的安装光盘" 1 "没有 dists/…/main" offline-repo

# 离线软件包
off_fresh rocky; mkdir -p "$TMP/bundle/sub"; : >"$TMP/bundle/htop-3.rpm"; : >"$TMP/bundle/sub/libx-1.rpm"; : >"$TMP/bundle/readme.txt"
tar -czf "$ST/offline/tools.tar.gz" -C "$TMP/bundle" .
expect "没选离线软件包：不算成功" 1 "没有选离线软件包" offline-pkgs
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

echo "== 开发环境：JDK / Maven / Python =="
pkg_fakes
# 造一个压缩包：$1 = 名字  $2 之后是「相对路径=内容」或者「相对路径/」建目录
mktgz() {
  local name=$1 dir=$TMP/dev-$1 x
  shift
  rm -rf "$dir"; mkdir -p "$dir"
  for x in "$@"; do
    case "$x" in */) mkdir -p "$dir/${x%/}" ;; *=*) printf '%s' "${x#*=}" >"$dir/${x%%=*}" ;; esac
  done
  mkdir -p "$ST/upload"
  tar -czf "$ST/upload/$name" -C "$dir" .
}
mkjava() { # $1 = 顶层目录  $2 = 版本那一行  $3 = 有没有 javac（yes / no）
  local d=$TMP/dev-jdk
  rm -rf "$d"; mkdir -p "$d/$1/bin"
  printf '#!/bin/sh\necho "openjdk version \\"%s\\"" >&2\n' "$2" >"$d/$1/bin/java"
  if [ "$3" = yes ]; then printf '#!/bin/sh\nexit 0\n' >"$d/$1/bin/javac"; fi
  chmod 755 "$d/$1/bin/"*
  mkdir -p "$ST/upload"; tar -czf "$ST/upload/$1.tar.gz" -C "$d" "$1"
}
# JDK：从软件源装（Rocky 上没有这个版本的源时的样子 / 正常的）
fresh rocky; mkdir -p "$R/usr/lib/jvm/java-17-openjdk-17.0.13/bin"
printf '#!/bin/sh\necho "openjdk version \\"17.0.13\\" 2024-10-15" >&2\nexit 0\n' >"$R/usr/lib/jvm/java-17-openjdk-17.0.13/bin/java"
printf '#!/bin/sh\nexit 0\n' >"$R/usr/lib/jvm/java-17-openjdk-17.0.13/bin/javac"; chmod 755 "$R/usr/lib/jvm/java-17-openjdk-17.0.13/bin/"*
echo java-17-openjdk-devel >"$FAKE/repo"
JDK_VERSION=17 expect "从软件源装 OpenJDK 17" 0 "默认的 java 现在是：openjdk version" jdk
check "装的是 java-17-openjdk-devel" grep -qx java-17-openjdk-devel "$FAKE/pkgs"
check "JAVA_HOME 和 PATH 写在 profile.d" /bin/bash -c 'grep -qx "export JAVA_HOME=/usr/lib/jvm/java-17-openjdk-17.0.13" "$1" && grep -q "JAVA_HOME/bin:" "$1" && grep -qx "export PATH" "$1"' _ "$R/etc/profile.d/qimen-java.sh"
check "java / javac 放进 /usr/local/bin（软链到真正的那个）" /bin/bash -c '[ "$(readlink "$1")" = "/usr/lib/jvm/java-17-openjdk-17.0.13/bin/java" ] && [ "$(readlink "$2")" = "/usr/lib/jvm/java-17-openjdk-17.0.13/bin/javac" ]' _ "$R/usr/local/bin/java" "$R/usr/local/bin/javac"
check "说了可以免费商用" /bin/bash -c 'printf "%s" "$1" | grep -q "GPLv2 + Classpath Exception"' _ "$OUT"
JDK_VERSION=9 expect "版本只能是 1.8 / 11 / 17 / 21" 1 "只能是 1.8 / 11 / 17 / 21" jdk
# 默认就是 1.8：红帽系的包名是 java-1.8.0-openjdk-devel
mkdir -p "$R/usr/lib/jvm/java-1.8.0-openjdk-1.8.0.312/bin"
printf '#!/bin/sh\necho "openjdk version \\"1.8.0_312\\"" >&2\nexit 0\n' >"$R/usr/lib/jvm/java-1.8.0-openjdk-1.8.0.312/bin/java"
printf '#!/bin/sh\nexit 0\n' >"$R/usr/lib/jvm/java-1.8.0-openjdk-1.8.0.312/bin/javac"; chmod 755 "$R/usr/lib/jvm/java-1.8.0-openjdk-1.8.0.312/bin/"*
echo java-1.8.0-openjdk-devel >>"$FAKE/repo"
expect "什么都不选：装 1.8" 0 'openjdk version "1.8.0_312"' jdk
check "装的是 java-1.8.0-openjdk-devel，JAVA_HOME 换成 1.8 的" /bin/bash -c 'grep -qx java-1.8.0-openjdk-devel "$1" && grep -qx "export JAVA_HOME=/usr/lib/jvm/java-1.8.0-openjdk-1.8.0.312" "$2" && [ "$(readlink "$3")" = "/usr/lib/jvm/java-1.8.0-openjdk-1.8.0.312/bin/java" ]' _ "$FAKE/pkgs" "$R/etc/profile.d/qimen-java.sh" "$R/usr/local/bin/java"
JDK_VERSION=1.8 expect "写 1.8 和写 8 是一回事" 0 "OpenJDK 8 已经装了" jdk
JDK_VERSION=8 expect "写 8 也认" 0 "OpenJDK 8 已经装了" jdk
cp "$R/etc/profile.d/qimen-java.sh" "$TMP/java.sh.before"
JDK_VERSION=21 expect "源里没有这个版本：说清怎么办、指到安装包" 1 "软件源里装不上 OpenJDK 21" jdk
check "提示里给了 Temurin 镜像地址；原来的默认 java 没动" /bin/bash -c 'printf "%s" "$1" | grep -q "mirrors.tuna.tsinghua.edu.cn/Adoptium/21/jdk/x64/linux/" && cmp -s "$2" "$3"' _ "$OUT" "$R/etc/profile.d/qimen-java.sh" "$TMP/java.sh.before"
# JDK：用用户选的压缩包
fresh rocky; mkjava OpenJDK17U-jdk_x64_linux_hotspot_17.0.13_11 17.0.13 yes
JDK_PKG=OpenJDK17U-jdk_x64_linux_hotspot_17.0.13_11.tar.gz expect "用 OpenJDK 压缩包：解开到 /opt/java（不看版本下拉框）" 0 "已把 JDK 解开到 /opt/java/OpenJDK17U-jdk_x64_linux_hotspot_17.0.13_11" jdk
check "JAVA_HOME 指到 /opt/java 下那个目录；没有碰软件源" /bin/bash -c 'grep -qx "export JAVA_HOME=/opt/java/OpenJDK17U-jdk_x64_linux_hotspot_17.0.13_11" "$1" && ! grep -Eq "install" "$2"' _ "$R/etc/profile.d/qimen-java.sh" "$CALLS"
fresh rocky; mkjava jdk-oracle 1.8.0_201 yes
printf '#!/bin/sh\necho "java version \\"1.8.0_201\\"" >&2\necho "Java(TM) SE Runtime Environment (build 1.8.0_201-b09)" >&2\nexit 0\n' >"$TMP/dev-jdk/jdk-oracle/bin/java"; chmod 755 "$TMP/dev-jdk/jdk-oracle/bin/java"
tar -czf "$ST/upload/jdk-oracle.tar.gz" -C "$TMP/dev-jdk" jdk-oracle
JDK_PKG=jdk-oracle.tar.gz expect "Oracle JDK：拦下，说清许可和该换成什么" 1 "这是 Oracle JDK" jdk
check "说清换成哪些" /bin/bash -c 'printf "%s" "$1" | grep -q "Eclipse Temurin、阿里 Dragonwell、腾讯 Kona、华为毕昇、Amazon Corretto"' _ "$OUT"
check "没解开到 /opt/java" test ! -e "$R/opt/java/jdk-oracle"
mkjava jre-only 8 yes; rm -f "$TMP/dev-jdk/jre-only/bin/javac"; tar -czf "$ST/upload/jre.tgz" -C "$TMP/dev-jdk" jre-only
JDK_PKG=jre.tgz expect "只有 JRE：说清要 JDK" 1 "这是 JRE（只能运行）" jdk
mkjava arch 8 yes; printf '#!/bin/sh\necho "cannot execute binary file: Exec format error" >&2\nexit 126\n' >"$TMP/dev-jdk/arch/bin/java"; chmod 755 "$TMP/dev-jdk/arch/bin/java"
tar -czf "$ST/upload/arm-jdk.tar.gz" -C "$TMP/dev-jdk" arch
JDK_PKG=arm-jdk.tar.gz expect "架构不对：装之前就拦下" 1 "跑不起来" jdk
echo 不是压缩包 >"$ST/upload/bad-jdk.tgz"
JDK_PKG=bad-jdk.tgz expect "不是压缩包：说明" 1 "解不开 bad-jdk.tgz" jdk
check "这几次都没有写 JAVA_HOME" /bin/bash -c '[ ! -e "$1/etc/profile.d/qimen-java.sh" ] && [ ! -e "$1/usr/local/bin/java" ]' _ "$R"

# Maven：不能上网又没有安装包 / 能上网就下载 / 用安装包 / 配镜像和本地仓库
fresh rocky
MAVEN_URL="" expect "没选安装包、系统的源里也没有：说清两条路" 1 "系统软件源里也装不上 Maven" maven
check "提示里有下载地址和安装包的做法" /bin/bash -c 'printf "%s" "$1" | grep -q "mirrors.aliyun.com/apache/maven/maven-3/" && printf "%s" "$1" | grep -q "在「Maven 安装包」里选上它"' _ "$OUT"
check "没有去下载" /bin/bash -c '! grep -q "^curl " "$1"' _ "$CALLS"
OFFLINE=true expect "不能上网、还没配离线软件源：指到「配置离线软件源」" 1 "还没有离线软件源" maven
unset OFFLINE
# 配了离线软件源（CentOS 8 的光盘里有 maven）：直接从光盘装，不用下载、也不用安装包
mkdir -p "$R/etc/yum.repos.d"; echo "# qimen" >"$R/etc/yum.repos.d/qimen-iso.repo"; echo maven >"$FAKE/repo"; mkdir -p "$R/usr/share/maven"
OFFLINE=true MAVEN_URL="" expect "不能上网、光盘里有 maven：从软件源装" 0 "从系统的软件源安装 Maven" maven
check "装的是 maven，走的是离线源" /bin/bash -c 'grep -qx maven "$1" && grep -q -- "install -y -q --disablerepo=\* --enablerepo=qimen-iso\* maven" "$2"' _ "$FAKE/pkgs" "$CALLS"
check "MAVEN_HOME 写的是 /usr/share/maven（系统的 maven）" /bin/bash -c 'grep -qx "export MAVEN_HOME=/usr/share/maven" "$1"' _ "$R/etc/profile.d/qimen-maven.sh"
check "说了 mvn 在 /usr/bin" /bin/bash -c 'printf "%s" "$1" | grep -q "mvn 在 /usr/bin"' _ "$OUT"
# 系统的 maven：镜像和本地仓库写在 /etc/maven/settings.xml，原来的留一份
mkdir -p "$R/etc/maven"; printf '<settings>原来的</settings>\n' >"$R/etc/maven/settings.xml"
MAVEN_MIRROR_URL=https://maven.aliyun.com/repository/public expect "系统的 maven：设置写在 /etc/maven/settings.xml" 0 "仓库镜像：https://maven.aliyun.com/repository/public" maven
check "settings 和原件" /bin/bash -c 'grep -q "<url>https://maven.aliyun.com/repository/public</url>" "$1" && [ "$(cat "$1.qimen-orig")" = "<settings>原来的</settings>" ]' _ "$R/etc/maven/settings.xml"
# 已经用系统的源装过（/usr/bin/mvn 在）：不重装
: >"$CALLS"; mkdir -p "$R/usr/bin"; printf '#!/bin/sh\necho "Apache Maven 3.5.4"\n' >"$R/usr/bin/mvn"; chmod 755 "$R/usr/bin/mvn"
MAVEN_URL="" expect "已经用系统的源装过：不重装" 0 "Maven 已经装了（系统的软件源装的" maven
check "没有再装" /bin/bash -c '! grep -q " install " "$1"' _ "$CALLS"
rm -f "$R/usr/bin/mvn" "$R/etc/yum.repos.d/qimen-iso.repo"; unset OFFLINE

rm -rf "$TMP/dev-mvn"; mkdir -p "$TMP/dev-mvn/apache-maven-3.9.16/bin" "$TMP/dev-mvn/apache-maven-3.9.16/lib"
printf '#!/bin/sh\necho "Apache Maven 3.9.16"\n' >"$TMP/dev-mvn/apache-maven-3.9.16/bin/mvn"; chmod 755 "$TMP/dev-mvn/apache-maven-3.9.16/bin/mvn"
: >"$TMP/dev-mvn/apache-maven-3.9.16/lib/maven-core-3.9.16.jar"
tar -czf "$TMP/maven-bin.tar.gz" -C "$TMP/dev-mvn" apache-maven-3.9.16
fresh rocky; unset OFFLINE; : >"$CALLS"
MAVEN_URL=https://example.com/apache-maven-3.9.16-bin.tar.gz FAKE_CURL_FAIL=1 expect "下载失败、源里也没有：说清两条路（先说明下载失败）" 1 "系统软件源里也装不上 Maven" maven
check "说了下载失败、改用系统的源" /bin/bash -c 'printf "%s" "$1" | grep -q "下载失败（这台服务器能上网吗？），改用系统的软件源"' _ "$OUT"
check "没留下半截文件、没装" /bin/bash -c '[ ! -e "$1/maven-download.tar.gz" ] && [ ! -e "$2/opt/maven" ]' _ "$ST" "$R"
# 下载失败、但系统的源里有：照样装上
fresh rocky; echo maven >"$FAKE/repo"
MAVEN_URL=https://example.com/x.tar.gz FAKE_CURL_FAIL=1 expect "下载失败但源里有：改用系统的源装上" 0 "从系统的软件源安装 Maven" maven
unset MAVEN_URL; : >"$R/etc/maven/settings.xml" 2>/dev/null || true
MAVEN_URL=ftp://example.com/a.tar.gz expect "下载地址写法不对" 1 "要是 http(s)://" maven
: >"$CALLS"
MAVEN_URL=https://example.com/apache-maven-3.9.16-bin.tar.gz FAKE_CURL_TGZ="$TMP/maven-bin.tar.gz" expect "能上网：从填的地址下载" 0 "已把 Maven 解开到 /opt/maven/apache-maven-3.9.16" maven
check "真的去下载了那个地址" /bin/bash -c 'grep -q "^curl -fsSL --connect-timeout 10 --max-time 900 -o .* https://example.com/apache-maven-3.9.16-bin.tar.gz$" "$1"' _ "$CALLS"
check "MAVEN_HOME 写在 profile.d，mvn 放进 /usr/local/bin" /bin/bash -c 'grep -qx "export MAVEN_HOME=/opt/maven/apache-maven-3.9.16" "$1" && [ "$(readlink "$2")" = "/opt/maven/apache-maven-3.9.16/bin/mvn" ]' _ "$R/etc/profile.d/qimen-maven.sh" "$R/usr/local/bin/mvn"
check "说了 Apache 2.0、可以免费商用" /bin/bash -c 'printf "%s" "$1" | grep -q "Apache License 2.0"' _ "$OUT"
check "下载的临时文件删掉了" test ! -e "$ST/maven-download.tar.gz"
# 已经装了、又没选新的包：不重装，只按参数改设置；原来的 settings.xml 留一份
mkdir -p "$R/opt/maven/apache-maven-3.9.16/conf"; printf '<settings>原来的</settings>\n' >"$R/opt/maven/apache-maven-3.9.16/conf/settings.xml"
: >"$CALLS"
MAVEN_URL="" MAVEN_MIRROR_URL=https://maven.aliyun.com/repository/public MAVEN_LOCAL_REPO=/data/maven-repo expect "配仓库镜像和本地仓库目录" 0 "仓库镜像：https://maven.aliyun.com/repository/public" maven
check "没有重新解包" /bin/bash -c '! grep -q "^curl " "$1"' _ "$CALLS"
check "settings.xml：镜像、本地仓库、原来的留一份" /bin/bash -c 'grep -q "<url>https://maven.aliyun.com/repository/public</url>" "$1" && grep -q "<mirrorOf>central</mirrorOf>" "$1" && grep -q "<localRepository>/data/maven-repo</localRepository>" "$1" && [ "$(cat "$1.qimen-orig")" = "<settings>原来的</settings>" ]' _ "$R/opt/maven/apache-maven-3.9.16/conf/settings.xml"
check "本地仓库目录建好了" test -d "$R/data/maven-repo"
MAVEN_URL="" MAVEN_MIRROR_URL=http://nexus.lan:8081/repository/maven-public MAVEN_MIRROR_OF='*' expect "内网私服：镜像所有仓库" 0 "镜像 *" maven
check "mirrorOf 是 *" grep -q "<mirrorOf>\\*</mirrorOf>" "$R/opt/maven/apache-maven-3.9.16/conf/settings.xml"
MAVEN_URL="" MAVEN_MIRROR_URL="" MAVEN_LOCAL_REPO="" expect "两项都清空：settings.xml 放回原来的" 0 "已放回原来的" maven
check "内容回到原来的" /bin/bash -c '[ "$(cat "$1")" = "<settings>原来的</settings>" ] && [ ! -e "$1.qimen-orig" ]' _ "$R/opt/maven/apache-maven-3.9.16/conf/settings.xml"
MAVEN_MIRROR_URL='https://maven.example.com/x?a=<b' expect "镜像地址里有把 XML 弄坏的字符：拒绝" 1 "不能用的字符" maven
MAVEN_LOCAL_REPO=repo expect "本地仓库目录不是绝对路径：拒绝" 1 "要是绝对路径" maven
# 源码包（没有 bin/mvn 和 lib/maven-core）
fresh rocky; rm -rf "$TMP/dev-src"; mkdir -p "$TMP/dev-src/apache-maven-3.9.16"; : >"$TMP/dev-src/apache-maven-3.9.16/pom.xml"
tar -czf "$ST/upload/mvn-src.tar.gz" -C "$TMP/dev-src" apache-maven-3.9.16
MAVEN_PKG=mvn-src.tar.gz expect "源码包：说清要带 -bin 的" 1 "带 -bin 的" maven
MAVEN_PKG=nope.tar.gz expect "文件没传上来" 1 "找不到传上来的 Maven 安装包" maven
cp "$TMP/maven-bin.tar.gz" "$ST/upload/apache-maven-3.9.16-bin.tar.gz"; : >"$CALLS"
OFFLINE=true MAVEN_PKG=apache-maven-3.9.16-bin.tar.gz expect "不能上网：用选的安装包装" 0 "已把 Maven 解开到 /opt/maven/apache-maven-3.9.16" maven
check "没有去下载" /bin/bash -c '! grep -q "^curl " "$1"' _ "$CALLS"

# Python（假的 python3.x：只会报版本）
for v in 3.6 3.11; do
  printf '#!/bin/sh\necho "Python %s.0"\n' "$v" >"$BIN/python$v"; chmod 755 "$BIN/python$v"
done
fresh rocky; printf 'python3.11\npython3.11-pip\n' >"$FAKE/repo"
PYTHON_VERSION=3.11 expect "Rocky 9：装 python3.11 和它的 pip" 0 "装好了：Python 3.11.0" python
check "装了 python3.11 和 python3.11-pip" /bin/bash -c 'grep -qx python3.11 "$1" && grep -qx python3.11-pip "$1"' _ "$FAKE/pkgs"
check "python / pip 放进 /usr/local/bin（系统自己的 python3 不动）" /bin/bash -c '[ "$(readlink "$1/python")" = "$2/python3.11" ] && grep -qx "exec $2/python3.11 -m pip \"\\\$@\"" "$1/pip" && [ -x "$1/pip" ] && [ ! -e "$1/python3" ]' _ "$R/usr/local/bin" "$BIN"
check "说了可以免费商用" /bin/bash -c 'printf "%s" "$1" | grep -q "PSF 许可"' _ "$OUT"
fresh rocky; printf 'python3.11\npython3.11-pip\n' >"$FAKE/repo"
PYTHON_VERSION=3.11 PYTHON_LINK=false expect "不要快捷方式：只装" 0 "许可：CPython" python
check "没有 python / pip" /bin/bash -c '[ ! -e "$1/python" ] && [ ! -e "$1/pip" ]' _ "$R/usr/local/bin"
mkdir -p "$R/usr/local/bin"; echo 别人放的 >"$R/usr/local/bin/python"; echo 别人放的 >"$R/usr/local/bin/pip"
PYTHON_VERSION=3.11 expect "/usr/local/bin 里已经有别人放的 python / pip：不盖" 0 "没有盖掉" python
check "内容没动" /bin/bash -c '[ "$(cat "$1/python")" = 别人放的 ] && [ "$(cat "$1/pip")" = 别人放的 ]' _ "$R/usr/local/bin"
fresh ubuntu; printf 'python3\npython3-pip\npython3-venv\n' >"$FAKE/repo"
PYTHON_VERSION=system expect "Ubuntu：系统自带的 python3 + pip + venv" 0 "装好了：Python 3" python
check "装了 python3、pip 和 venv" /bin/bash -c 'grep -qx python3 "$1" && grep -qx python3-pip "$1" && grep -qx python3-venv "$1"' _ "$FAKE/pkgs"
fresh rocky; printf 'ID="centos"\nID_LIKE="rhel"\nVERSION_ID="8"\nPRETTY_NAME="CentOS Linux 8"\n' >"$R/etc/os-release"
printf 'python36\npython3-pip\n' >"$FAKE/repo"
PYTHON_VERSION=3.6 expect "CentOS 8：3.6 的包叫 python36" 0 "装好了：Python 3.6.0" python
check "装了 python36、python3-pip" /bin/bash -c 'grep -qx python36 "$1" && grep -qx python3-pip "$1"' _ "$FAKE/pkgs"
PYTHON_VERSION=3.11 expect "源里没有 3.11：说清" 1 "装不上 Python 3.11" python
PYTHON_VERSION=2.7 expect "版本只能是列出来的那些" 1 "只能是 system" python
PIP_INDEX_URL='https://x/simple/;rm' PYTHON_VERSION=3.6 expect "pip 镜像地址里有怪字符：拒绝" 1 "不能用的字符" python
PIP_INDEX_URL=http://mirrors.aliyun.com/pypi/simple/ PYTHON_VERSION=3.6 expect "配 pip 镜像（http 自动加 trusted-host）" 0 "pip 镜像：http://mirrors.aliyun.com/pypi/simple/" python
check "写在 /etc/pip.conf" /bin/bash -c 'grep -qx "index-url = http://mirrors.aliyun.com/pypi/simple/" "$1" && grep -qx "trusted-host = mirrors.aliyun.com" "$1"' _ "$R/etc/pip.conf"
PYTHON_VERSION=3.6 expect "镜像清空：删掉 Qimen 写的那份" 0 "删掉了 Qimen 写的 /etc/pip.conf" python
check "pip.conf 没了" test ! -e "$R/etc/pip.conf"
printf '[global]\nindex-url = https://自己的/pypi\n' >"$R/etc/pip.conf"
PIP_INDEX_URL=https://mirrors.aliyun.com/pypi/simple/ PYTHON_VERSION=3.6 expect "别人的 pip.conf：不盖" 0 "pip 镜像没有设" python
check "内容没动" /bin/bash -c 'grep -q "自己的/pypi" "$1"' _ "$R/etc/pip.conf"
PYTHON_VERSION=3.6 expect "别人的 pip.conf、这次没填镜像：也不删" 0 "许可：CPython" python
check "还在" test -s "$R/etc/pip.conf"
expect "检查环境里列出 Java / Maven / Python" 0 "== 开发环境 ==" check
check "也列出各自的状态" /bin/bash -c 'printf "%s" "$1" | grep -q "Java：" && printf "%s" "$1" | grep -q "Maven：" && printf "%s" "$1" | grep -q "Python："' _ "$OUT"
unset PYTHON_VERSION PYTHON_LINK PIP_INDEX_URL MAVEN_URL MAVEN_MIRROR_URL MAVEN_MIRROR_OF MAVEN_LOCAL_REPO JDK_VERSION JDK_PKG MAVEN_PKG

echo "== 给 IP 签证书 =="
if ! command -v openssl >/dev/null 2>&1; then
  echo "  （这台电脑没有 openssl，跳过）"
else
ipc_fresh() {
  fresh rocky
  unset IPCERT_IPS IPCERT_EXTRA IPCERT_DAYS IPCERT_CA_CERT IPCERT_CA_KEY IPCERT_NEW_CA
  printf 'eth0 10.0.0.50/24\neth1 192.168.10.5/24\neth2 203.0.113.9/28\ndocker0 172.17.0.1/16\nbr-1a2b 172.18.0.1/16\n' >"$FAKE/nics"
}
IPD="$R/etc/qimen/ip-cert"
san_of() { openssl x509 -in "$1" -noout -text 2>/dev/null | awk 'hit { print; exit } /Subject Alternative Name/ { hit = 1 }'; }
ipc_fresh; IPD="$R/etc/qimen/ip-cert"
expect "列出每块网卡的地址（给勾选框）" 0 "10.0.0.50	网卡 eth0　10.0.0.50/24（内网，默认路由走这块）" ipcert-choices
check "第二、三块也列出来，公网标出来" /bin/bash -c 'printf "%s" "$1" | grep -q "^192.168.10.5	网卡 eth1　192.168.10.5/24（内网）" && printf "%s" "$1" | grep -q "^203.0.113.9	网卡 eth2　203.0.113.9/28（公网）"' _ "$OUT"
check "Docker / 网桥的不列" /bin/bash -c '! printf "%s" "$1" | grep -q "172.1[78]"' _ "$OUT"
check "带本机回环" /bin/bash -c 'printf "%s" "$1" | grep -q "^127.0.0.1	"' _ "$OUT"
expect "检查环境：几块网卡都列出来" 0 "这台服务器有好几块网卡" check
check "内网 / 公网都标了" /bin/bash -c 'printf "%s" "$1" | grep -q "eth1　192.168.10.5/24（内网）" && printf "%s" "$1" | grep -q "eth2　203.0.113.9/28（公网）"' _ "$OUT"

IPCERT_IPS="10.0.0.50 192.168.10.5" expect "勾两块网卡的地址：签好" 0 "签好了" ipcert
check "四个文件都在，私钥 600" /bin/bash -c 'for f in ca.crt server.crt server.key fullchain.pem ca.key; do [ -s "$1/$f" ] || exit 1; done; [ "$(stat -f %Lp "$1/server.key" 2>/dev/null || stat -c %a "$1/server.key")" = 600 ]' _ "$IPD"
check "证书里正好是勾的两个地址" /bin/bash -c 's=$(openssl x509 -in "$1/server.crt" -noout -text | awk "hit { print; exit } /Subject Alternative Name/ { hit = 1 }"); printf "%s" "$s" | grep -q "IP Address:10.0.0.50" && printf "%s" "$s" | grep -q "IP Address:192.168.10.5" && ! printf "%s" "$s" | grep -q "203.0.113.9"' _ "$IPD"
check "CA 验得过、私钥和证书配对" /bin/bash -c 'openssl verify -CAfile "$1/ca.crt" "$1/server.crt" >/dev/null && [ "$(openssl x509 -in "$1/server.crt" -noout -pubkey)" = "$(openssl pkey -in "$1/server.key" -pubout)" ]' _ "$IPD"
check "fullchain = 证书 + CA" /bin/bash -c '[ "$(cat "$1/server.crt" "$1/ca.crt")" = "$(cat "$1/fullchain.pem")" ]' _ "$IPD"
check "是服务器证书（不是 CA）、能当 TLS 服务端" /bin/bash -c 't=$(openssl x509 -in "$1/server.crt" -noout -text); printf "%s" "$t" | grep -q "CA:FALSE" && printf "%s" "$t" | grep -q "TLS Web Server Authentication"' _ "$IPD"
check "输出里带 ca.crt 全文" /bin/bash -c 'printf "%s" "$1" | grep -q "BEGIN CERTIFICATE"' _ "$OUT"
cp "$IPD/ca.crt" "$TMP/ca1.crt"
IPCERT_EXTRA="8.8.4.4, app.example.com *.svc.example.com" IPCERT_IPS="" expect "一个都不勾 = 所有网卡；另外加公网 IP 和域名" 0 "没有勾选网卡：用这台服务器上所有网卡的地址" ipcert
check "网卡地址都在、Docker 的不在、另加的在" /bin/bash -c 's=$(openssl x509 -in "$1/server.crt" -noout -text | awk "hit { print; exit } /Subject Alternative Name/ { hit = 1 }"); for x in "IP Address:10.0.0.50" "IP Address:192.168.10.5" "IP Address:203.0.113.9" "IP Address:8.8.4.4" "DNS:app.example.com" "DNS:*.svc.example.com"; do printf "%s" "$s" | grep -qF "$x" || exit 1; done; ! printf "%s" "$s" | grep -q "172.17"' _ "$IPD"
check "不在网卡上的 IP 提醒一句（照签）" /bin/bash -c 'printf "%s" "$1" | grep -q "8.8.4.4 不在这台服务器的网卡上"' _ "$OUT"
check "再签沿用原来的 CA（客户端不用重新信任）" cmp -s "$IPD/ca.crt" "$TMP/ca1.crt"
check "原来的留了一份在 prev" test -s "$IPD/prev/server.crt"
check "说的是沿用" /bin/bash -c 'printf "%s" "$1" | grep -q "沿用这台服务器上原来的 CA"' _ "$OUT"
IPCERT_NEW_CA=true IPCERT_IPS=10.0.0.50 expect "勾「重新生成 CA」：换一个" 0 "新生成的" ipcert
check "CA 换了" /bin/bash -c '! cmp -s "$1" "$2"' _ "$IPD/ca.crt" "$TMP/ca1.crt"
cp -R "$IPD" "$TMP/ipd.before"
IPCERT_IPS="10.0.0.50 1.2.3" expect "写错的地址：拒绝，什么都不动" 1 "既不是 IP 地址也不是域名" ipcert
check "原来的文件没动" diff -rq "$IPD" "$TMP/ipd.before"
IPCERT_IPS='10.0.0.50 a;rm' expect "带怪字符：拒绝" 1 "既不是 IP 地址也不是域名" ipcert
IPCERT_DAYS=5000 IPCERT_IPS=10.0.0.50 expect "有效天数超范围：拒绝" 1 "1～3650" ipcert
IPCERT_DAYS=1000 IPCERT_IPS=10.0.0.50 expect "超过 825 天：提醒苹果设备不认" 0 "苹果设备" ipcert
rm -rf "$TMP/ipd.before"

# 用自己的 CA 签
mkdir -p "$TMP/myca" "$R/var/lib/qimen/server/upload/ipcert/ca-cert" "$R/var/lib/qimen/server/upload/ipcert/ca-key"
printf '[v3]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign\n[req]\ndistinguished_name=d\n[d]\n' >"$TMP/myca/cnf"
openssl req -x509 -new -newkey rsa:2048 -nodes -days 30 -subj "/CN=My CA" -keyout "$TMP/myca/ca.key" -out "$TMP/myca/ca.crt" -config "$TMP/myca/cnf" -extensions v3 >/dev/null 2>&1
cp "$TMP/myca/ca.crt" "$R/var/lib/qimen/server/upload/ipcert/ca-cert/ca.crt"
cp "$TMP/myca/ca.key" "$R/var/lib/qimen/server/upload/ipcert/ca-key/ca.key"
IPCERT_CA_CERT=ca.crt IPCERT_CA_KEY=ca.key IPCERT_IPS=192.168.10.5 expect "用自己的 CA 签" 0 "用你选的那个 CA 签的" ipcert
check "用那个 CA 验得过" /bin/bash -c 'openssl verify -CAfile "$1" "$2" >/dev/null' _ "$TMP/myca/ca.crt" "$IPD/server.crt"
check "CA 私钥用完就删、也不留在证书目录" /bin/bash -c '[ ! -e "$1/var/lib/qimen/server/upload/ipcert/ca-key/ca.key" ] && [ ! -e "$2/ca.key" ]' _ "$R" "$IPD"
IPCERT_CA_CERT=ca.crt IPCERT_IPS=10.0.0.50 expect "只选了 CA 证书：拒绝" 1 "两样要一起选" ipcert
openssl req -x509 -new -newkey rsa:2048 -nodes -days 30 -subj "/CN=leaf" -keyout "$TMP/myca/leaf.key" -out "$TMP/myca/leaf.crt" >/dev/null 2>&1
cp "$TMP/myca/ca.crt" "$R/var/lib/qimen/server/upload/ipcert/ca-cert/ca.crt"
cp "$TMP/myca/leaf.key" "$R/var/lib/qimen/server/upload/ipcert/ca-key/other.key"
IPCERT_CA_CERT=ca.crt IPCERT_CA_KEY=other.key IPCERT_IPS=10.0.0.50 expect "CA 证书和私钥不是一对：拒绝" 1 "不是一对" ipcert
unset IPCERT_IPS IPCERT_EXTRA IPCERT_DAYS IPCERT_CA_CERT IPCERT_CA_KEY IPCERT_NEW_CA
fi

echo "== 系统状态（只看不改） =="
fresh ubuntu
mkdir -p "$R/proc" "$R/sys/kernel/mm/transparent_hugepage"
printf 'MemTotal:        8000000 kB\nMemAvailable:    4000000 kB\nSwapTotal:       0 kB\nSwapFree:        0 kB\n' >"$R/proc/meminfo"
printf '0.50 0.30 0.10 1/200 1234\n' >"$R/proc/loadavg"
printf '90061.00 100.00\n' >"$R/proc/uptime"
printf 'processor\t: 0\nprocessor\t: 1\n' >"$R/proc/cpuinfo"
printf 'cpu  100 0 100 800 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0\n' >"$R/proc/stat"
printf '[always] madvise never\n' >"$R/sys/kernel/mm/transparent_hugepage/enabled"
printf 'always [madvise] never\n' >"$R/sys/kernel/mm/transparent_hugepage/defrag"
cat >"$FAKE/df" <<'EOF3'
/dev/sda1 ext4 100G 40G 60G 40% /
EOF3
cat >"$FAKE/du" <<'EOF3'
2097152	/var
1048576	/home
512	/opt
EOF3
printf 'sshd 22\nnginx 80\njava 3306\n' >"$FAKE/listen"
: >"$CALLS"
expect "系统状态：系统、磁盘、占空间最大的目录、监听的端口" 0 "== 系统 ==" status
check "运行了多久、负载、内存、CPU、THP、要不要重启" /bin/bash -c 'printf "%s" "$1" | grep -q "已运行 1 天 1 小时 1 分钟" && printf "%s" "$1" | grep -q "负载：0.50 0.30 0.10（2 核）" && printf "%s" "$1" | grep -q "内存：总 7.6G　已用 3.8G（50%）　可用 3.8G　swap：没有" && printf "%s" "$1" | grep -q "CPU 使用率：查不出来" && printf "%s" "$1" | grep -q "透明大页（THP）：always（开着）" && printf "%s" "$1" | grep -q "需要重启吗：查不出来（系统里没有判断的办法）"' _ "$OUT"
check "磁盘用量、大目录（G / M / K）、监听的端口和程序" /bin/bash -c 'printf "%s" "$1" | grep -q "/dev/sda1 ext4 100G 40G 60G 40% /" && printf "%s" "$1" | grep -q "2.0G.*/var" && printf "%s" "$1" | grep -q "1.0G.*/home" && printf "%s" "$1" | grep -q "512K.*/opt" && printf "%s" "$1" | grep -q "0.0.0.0:3306.*java" && printf "%s" "$1" | grep -q "0.0.0.0:80.*nginx"' _ "$OUT"
check "系统状态不改任何东西" /bin/bash -c '! grep -Eq "install|modify|--add-port|allow|reload|restart|enable" "$1"' _ "$CALLS"
STATUS_PORT=3306 expect "只看某个端口：谁占着" 0 "端口 3306：被下面的程序占着" status
check "列出了占着端口的程序" /bin/bash -c 'printf "%s" "$1" | grep -q "== 端口 3306 是谁占着 ==" && printf "%s" "$1" | grep -q "0.0.0.0:3306.*java"' _ "$OUT"
STATUS_PORT=9999 expect "只看某个端口：没人听" 0 "端口 9999：现在没有程序在监听" status
STATUS_PORT=abc expect "端口不是数字：拒绝" 1 "要填 1～65535 的数字" status
STATUS_PORT=70000 expect "端口超出范围：拒绝" 1 "要填 1～65535 的数字" status
fresh ubuntu
expect "没有 /proc 时如实说查不出来" 0 "内存：查不出来（读不了 /proc/meminfo）" status
fresh ubuntu; mkdir -p "$R/var/run"; : >"$R/var/run/reboot-required"
expect "有 reboot-required 标记：说要重启" 0 "需要重启（系统装了更新：/var/run/reboot-required）" status
rm -f "$R/var/run/reboot-required"
mk needs-restarting <<'EOF2'
#!/bin/bash
exit "${FAKE_NEEDS_RESTART_RC:-0}"
EOF2
FAKE_NEEDS_RESTART_RC=0 expect "needs-restarting 说不用重启" 0 "需要重启吗：不需要重启" status
FAKE_NEEDS_RESTART_RC=1 expect "needs-restarting 说需要重启" 0 "需要重启（有更新装上了" status
FAKE_NEEDS_RESTART_RC=2 expect "needs-restarting 出错：说查不出来" 0 "查不出来（needs-restarting 执行出错）" status
rm -f "$BIN/needs-restarting"
fresh rocky; mkdir -p "$R/proc"
printf '5.14.0-427.13.1.el9_4.x86_64\n5.14.0-427.20.1.el9_4.x86_64\n' >"$FAKE/kernels"
echo 5.14.0-427.13.1.el9_4.x86_64 >"$FAKE/uname-r"
expect "Rocky：装了新内核、还在跑旧的 → 要重启" 0 "新内核 5.14.0-427.20.1.el9_4.x86_64 已经装上" status
echo 5.14.0-427.20.1.el9_4.x86_64 >"$FAKE/uname-r"
expect "Rocky：跑的就是最新内核 → 不用重启" 0 "需要重启吗：不需要重启" status
rm -f "$FAKE/kernels"
expect "Rocky：查不到内核版本 → 查不出来" 0 "需要重启吗：查不出来" status

echo "== 关闭 / 打开透明大页（THP） =="
fresh ubuntu; THPD="$R/sys/kernel/mm/transparent_hugepage"; mkdir -p "$THPD"
printf '[always] madvise never\n' >"$THPD/enabled"; printf 'always [madvise] never\n' >"$THPD/defrag"
expect "关闭 THP：现在关掉，并装开机自动关的单元" 0 "透明大页已关闭（现在）" thp-off
check "sysfs 写成了 never，并设了开机启动、重新加载了 systemd" /bin/bash -c '[ "$(cat "$1/enabled")" = never ] && [ "$(cat "$1/defrag")" = never ] && grep -q "systemctl enable qimen-thp-off.service" "$2" && grep -q "systemctl daemon-reload" "$2"' _ "$THPD" "$CALLS"
check "systemd 单元里开机执行的就是关 THP 的两句" /bin/bash -c 'grep -q "ExecStart=/bin/sh -c" "$1" && grep -q "echo never > /sys/kernel/mm/transparent_hugepage/enabled" "$1"' _ "$R/etc/systemd/system/qimen-thp-off.service"
expect "再关一次：照样成功" 0 "开机自动关" thp-off
expect "检查环境里能看到 THP 的状态和开机单元" 0 "透明大页（THP）：never（关着）（开机自动关闭：qimen-thp-off.service）" check
expect "打开 THP：恢复 always、删掉单元" 0 "透明大页已打开（恢复内核默认 always），开机自动关闭的单元已经删掉" thp-on
check "enabled 是 always，单元文件删掉了，而且 disable 了" /bin/bash -c '[ "$(cat "$1/enabled")" = always ] && [ ! -e "$2" ] && grep -q "systemctl disable qimen-thp-off.service" "$3"' _ "$THPD" "$R/etc/systemd/system/qimen-thp-off.service" "$CALLS"
expect "没有 Qimen 的单元时再打开：说一声" 0 "透明大页已打开（恢复内核默认 always）" thp-on
fresh ubuntu; THPD="$R/sys/kernel/mm/transparent_hugepage"; mkdir -p "$THPD"
printf '[always] madvise never\n' >"$THPD/enabled"; chmod 444 "$THPD/enabled"
expect "内核不让改（写不进去）：报没关掉，不写开机单元" 1 "没关掉：现在还是 always" thp-off
check "没有写开机单元" test ! -e "$R/etc/systemd/system/qimen-thp-off.service"
chmod 644 "$THPD/enabled"
fresh ubuntu
expect "内核没有透明大页：不用动" 0 "没有透明大页" thp-off
check "没有写开机单元" test ! -e "$R/etc/systemd/system/qimen-thp-off.service"

echo "== 清理 =="
clean_fresh() {
  fresh ubuntu
  mkdir -p "$R/etc/systemd"
  printf '[Journal]\n#SystemMaxUse=\n#Storage=auto\n' >"$R/etc/systemd/journald.conf"
  echo systemd-journald >>"$FAKE/active"
  printf 'sshd 22\n' >"$FAKE/listen"
  unset CLEAN_ITEMS JOURNAL_MAX DOCKER_PRUNE_ALL
}
clean_fresh
CLEAN_ITEMS="" expect "没勾项目：拒绝" 1 "没有勾要清理的项目" cleanup
CLEAN_ITEMS=bogus expect "不认识的项目：拒绝" 1 "不认识的清理项目" cleanup
CLEAN_ITEMS=journal JOURNAL_MAX=abc expect "日志上限写法不对：拒绝" 1 "写法不对" cleanup
CLEAN_ITEMS=journal JOURNAL_MAX=-5M expect "日志上限写法不对（带负号）：拒绝" 1 "写法不对" cleanup
CLEAN_ITEMS="pkgcache bogus" expect "有一项不认识：整条不动" 1 "不认识" cleanup
check "这几种都没动手（没清缓存、没删日志）" /bin/bash -c '! grep -q "apt-get clean" "$1" && ! grep -q "vacuum" "$1"' _ "$CALLS"
check "journald.conf 没有动" grep -qx "#SystemMaxUse=" "$R/etc/systemd/journald.conf"
CLEAN_ITEMS=journal expect "清系统日志：设上限 + 删超出的旧日志" 0 "已删掉超出的旧日志（2 个文件）" cleanup
check "journald.conf：SystemMaxUse=500M 换掉了注释行，别的行不动，只有一行" /bin/bash -c 'grep -qx "SystemMaxUse=500M" "$1" && grep -qx "\[Journal\]" "$1" && grep -qx "#Storage=auto" "$1" && [ "$(grep -c SystemMaxUse "$1")" = 1 ]' _ "$R/etc/systemd/journald.conf"
check "改之前留了备份" /bin/bash -c 'ls "$1"/journald.conf.20* >/dev/null 2>&1' _ "$ST"
check "重启了 systemd-journald，并按上限删旧日志" /bin/bash -c 'grep -q "systemctl restart systemd-journald" "$1" && grep -q "journalctl --vacuum-size=500M" "$1"' _ "$CALLS"
CLEAN_ITEMS=journal JOURNAL_MAX=1G expect "再清一次：换上限（JOURNAL_MAX=1G）" 0 "已设置系统日志上限：1G" cleanup
check "还是只有一行 SystemMaxUse，值是 1G" /bin/bash -c '[ "$(grep -c SystemMaxUse "$1")" = 1 ] && grep -qx "SystemMaxUse=1G" "$1"' _ "$R/etc/systemd/journald.conf"
printf '[Journal]\nStorage=auto\n' >"$R/etc/systemd/journald.conf"
CLEAN_ITEMS=journal expect "原来没有 SystemMaxUse：加在 [Journal] 下面" 0 "已设置系统日志上限：500M" cleanup
check "加在 [Journal] 下面，别的行不动" /bin/bash -c 'grep -qx "SystemMaxUse=500M" "$1" && grep -qx "Storage=auto" "$1"' _ "$R/etc/systemd/journald.conf"
rm -f "$R/etc/systemd/journald.conf"
CLEAN_ITEMS=journal expect "没有配置文件：新建一份" 0 "已设置系统日志上限：500M" cleanup
check "新建的是 [Journal] + SystemMaxUse" /bin/bash -c 'grep -qx "\[Journal\]" "$1" && grep -qx "SystemMaxUse=500M" "$1"' _ "$R/etc/systemd/journald.conf"
printf 'foo=bar\n' >"$R/etc/systemd/journald.conf"; cp "$R/etc/systemd/journald.conf" "$TMP/journald.bad"
CLEAN_ITEMS=journal expect "配置文件写法不认识：拒绝，文件不动" 1 "没找到可以放 SystemMaxUse 的地方" cleanup
check "文件没动，也没留下临时文件" /bin/bash -c 'cmp -s "$1" "$2" && [ ! -e "$1.qimen-new" ]' _ "$R/etc/systemd/journald.conf" "$TMP/journald.bad"
clean_fresh
CLEAN_ITEMS=journal FAKE_JOURNAL_DELETED=0 expect "旧日志没超上限：说一声" 0 "旧日志没有超出上限，没有要删的" cleanup
clean_fresh; grep -vx systemd-journald "$FAKE/active" >"$FAKE/active.new"; mv -f "$FAKE/active.new" "$FAKE/active"
CLEAN_ITEMS=journal expect "journald 没在运行：不重启它" 0 "已设置系统日志上限" cleanup
check "没有重启 systemd-journald" hasnt "$CALLS" "restart systemd-journald"
clean_fresh
mv "$BIN/journalctl" "$BIN/journalctl.off"
CLEAN_ITEMS=journal expect "没有 journalctl：跳过系统日志" 0 "这台服务器上没有 journalctl" cleanup
mv "$BIN/journalctl.off" "$BIN/journalctl"
clean_fresh
CLEAN_ITEMS=pkgcache expect "清软件包缓存（Ubuntu：apt-get clean）" 0 "软件包缓存已清掉" cleanup
check "调了 apt-get clean" has "$CALLS" "apt-get clean"
fresh rocky; printf 'sshd 22\n' >"$FAKE/listen"
CLEAN_ITEMS=pkgcache expect "清软件包缓存（Rocky：dnf clean all）" 0 "软件包缓存已清掉" cleanup
check "调了 dnf clean all" has "$CALLS" "dnf clean all"
fresh weird; printf 'sshd 22\n' >"$FAKE/listen"
CLEAN_ITEMS=pkgcache expect "不认识的系统：跳过软件包缓存" 0 "软件包缓存没有清" cleanup
clean_fresh; echo docker >>"$FAKE/active"
CLEAN_ITEMS=docker expect "清 Docker：只删悬空的（-f），说腾出来多少" 0 "腾出来：1.2GB" cleanup
check "调的是 docker system prune -f" /bin/bash -c 'grep -qx "docker system prune -f" "$1"' _ "$CALLS"
: >"$CALLS"
CLEAN_ITEMS=docker DOCKER_PRUNE_ALL=true expect "勾了没用到的镜像也删（-af）" 0 "已清理 Docker" cleanup
check "调的是 docker system prune -af" /bin/bash -c 'grep -qx "docker system prune -af" "$1"' _ "$CALLS"
clean_fresh
CLEAN_ITEMS=docker expect "Docker 没在运行：跳过" 0 "Docker 没在运行，跳过 Docker 清理" cleanup
check "没有调 docker" hasnt "$CALLS" "docker system prune"
mv "$BIN/docker" "$BIN/docker.off"
CLEAN_ITEMS=docker PATH="$NODOCKER" expect "没装 Docker：跳过" 0 "这台服务器上没有 Docker，跳过 Docker 清理" cleanup
mv "$BIN/docker.off" "$BIN/docker"
clean_fresh; echo docker >>"$FAKE/active"
CLEAN_ITEMS="journal pkgcache docker" expect "三项一起清：每项都做" 0 "已清理 Docker" cleanup
check "日志、缓存、Docker 三项都做了" /bin/bash -c 'grep -q "journalctl --vacuum-size=500M" "$1" && grep -q "apt-get clean" "$1" && grep -q "docker system prune -f" "$1"' _ "$CALLS"

echo "== 用户管理 =="
user_fresh() {
  fresh "$1"; more_env
  printf 'root:*:19000:0:99999:7:::\ndeploy:$6$abc:19000:0:99999:7:::\n' >"$FAKE/shadow"
  printf 'wheel\ndocker\nsudo\n' >"$FAKE/group-names"
  printf '# sudoers\nroot ALL=(ALL) ALL\n#includedir /etc/sudoers.d\n' >"$R/etc/sudoers"
  mkdir -p "$R/etc/sudoers.d"
}
user_fresh rocky
NEW_USER=app NEW_USER_PASSWORD='Secret123' NEW_USER_GROUPS='sudo docker' expect "新建用户：设密码、加管理员组和 docker 组" 0 "已新建用户 app" user-add
check "用户建出来了，密码经标准输入设上（不在命令行上）" /bin/bash -c 'grep -qx app "$1" && [ "$(cat "$2")" = "app:Secret123" ] && grep -qx "useradd -m -s /bin/bash app" "$3"' _ "$FAKE/users" "$FAKE/chpasswd.stdin" "$CALLS"
check "加进了 wheel（Rocky 的管理员组）和 docker 组" /bin/bash -c '[ "$(cat "$1")" = "wheel docker" ]' _ "$FAKE/groups-app"
check "主目录建了；没勾免密 sudo 就没写 sudoers" /bin/bash -c '[ -d "$1/home/app" ] && [ ! -e "$2/90-qimen-app" ]' _ "$R" "$R/etc/sudoers.d"
NEW_USER=app expect "同名用户已经有：拒绝" 1 "已经有用户 app" user-add
NEW_USER=Bad expect "用户名带大写：拒绝" 1 "不对" user-add
NEW_USER='a b' expect "用户名带空格：拒绝" 1 "不对" user-add
NEW_USER=pwtest NEW_USER_PASSWORD=12345 expect "密码太短：拒绝" 1 "至少 6 位" user-add
check "密码太短时没有建用户" hasnt "$FAKE/users" pwtest
NEW_USER=d1 NEW_USER_GROUPS=bogus expect "不认识的组：拒绝" 1 "不认识的组" user-add
check "不认识的组时没有建用户" hasnt "$FAKE/users" d1
printf 'wheel\nsudo\n' >"$FAKE/group-names"
NEW_USER=d2 NEW_USER_GROUPS=docker expect "还没有 docker 组：拒绝" 1 "还没有 docker 组" user-add
check "没有 docker 组时没有建用户" hasnt "$FAKE/users" d2
user_fresh ubuntu; printf 'sudo\ndocker\n' >"$FAKE/group-names"
NEW_USER=ops NEW_USER_GROUPS=sudo expect "Ubuntu：加进 sudo 组（没有 wheel）" 0 "已加入管理员组 sudo" user-add
check "groups-ops 是 sudo" /bin/bash -c '[ "$(cat "$1")" = "sudo" ]' _ "$FAKE/groups-ops"
user_fresh rocky
NEW_USER=ci NEW_USER_NOPASSWD=true expect "新建用户 + 免密 sudo：写好 sudoers.d、不设密码" 0 "已设置 sudo 免密：ci" user-add
check "sudoers 文件内容对、权限 440、开头是 Qimen 的标记" /bin/bash -c 'grep -qx "ci ALL=(ALL) NOPASSWD:ALL" "$1" && grep -q "^# 由 Qimen" "$1" && ls -l "$1" | grep -q "^-r--r-----"' _ "$R/etc/sudoers.d/90-qimen-ci"
check "没勾密码：没有调用 chpasswd，并说了没设密码" /bin/bash -c '! grep -q chpasswd "$1" && printf "%s" "$2" | grep -q "没有设密码"' _ "$CALLS" "$OUT"
user_fresh rocky
NEW_USER=ci2 NEW_USER_NOPASSWD=true FAKE_VISUDO_FAIL=1 expect "visudo 不过：什么都不动" 1 "visudo 检查没通过" user-add
check "用户没建、sudoers 没留下（也没有临时文件）" /bin/bash -c '! grep -qx ci2 "$1" && [ ! -e "$2/90-qimen-ci2" ] && [ ! -e "$2/90-qimen-ci2.qimen-new" ]' _ "$FAKE/users" "$R/etc/sudoers.d"
user_fresh rocky; printf '# sudoers\nroot ALL=(ALL) ALL\n' >"$R/etc/sudoers"
NEW_USER=ci3 NEW_USER_NOPASSWD=true expect "sudoers 没加载 sudoers.d：拒绝" 1 "没有加载 /etc/sudoers.d" user-add
check "用户没建" hasnt "$FAKE/users" ci3
user_fresh rocky
NEW_USER=bad1 NEW_USER_NOPASSWD=true FAKE_USERADD_FAIL=1 expect "useradd 失败：刚才写的免密 sudo 文件也删掉" 1 "新建用户失败" user-add
check "sudoers 文件没有留下" test ! -e "$R/etc/sudoers.d/90-qimen-bad1"
user_fresh rocky; printf 'AllowUsers root\n' >>"$R/etc/ssh/sshd_config"
NEW_USER=app expect "新账号不在 sshd 的 AllowUsers 里：提醒一句" 0 "AllowUsers" user-add
user_fresh rocky
: >"$CALLS"
TARGET_USER=deploy SUDO_MODE=nopasswd expect "设置 sudo 免密" 0 "已设置 sudo 免密：deploy" user-sudo
check "文件内容对" has "$R/etc/sudoers.d/90-qimen-deploy" "deploy ALL=(ALL) NOPASSWD:ALL"
TARGET_USER=deploy SUDO_MODE=off expect "去掉 Qimen 设的免密" 0 "已去掉 deploy 的 sudo 免密" user-sudo
check "文件删掉了" test ! -e "$R/etc/sudoers.d/90-qimen-deploy"
TARGET_USER=deploy SUDO_MODE=off expect "本来就没有：说一声" 0 "没有 Qimen 设的 sudo 免密" user-sudo
printf 'deploy ALL=(ALL) ALL\n' >"$R/etc/sudoers.d/90-qimen-deploy"
TARGET_USER=deploy SUDO_MODE=nopasswd expect "同名文件不是 Qimen 写的：不覆盖" 1 "不是 Qimen 写的" user-sudo
TARGET_USER=deploy SUDO_MODE=off expect "不是 Qimen 写的：也不删" 1 "不是 Qimen 写的" user-sudo
check "别人的文件原样留着" /bin/bash -c '[ "$(cat "$1")" = "deploy ALL=(ALL) ALL" ]' _ "$R/etc/sudoers.d/90-qimen-deploy"
TARGET_USER=nobody SUDO_MODE=nopasswd expect "没有这个用户：拒绝" 1 "没有用户 nobody" user-sudo
TARGET_USER=deploy SUDO_MODE=bogus expect "不认识的模式：拒绝" 1 "只能是 nopasswd" user-sudo
user_fresh rocky; printf '# sudoers\nroot ALL=(ALL) ALL\n' >"$R/etc/sudoers"
TARGET_USER=deploy SUDO_MODE=nopasswd expect "sudoers 没加载 sudoers.d：拒绝" 1 "没有加载 /etc/sudoers.d" user-sudo
user_fresh rocky
TARGET_USER=deploy expect "锁定用户：shadow 里密码前面加 !" 0 "已锁定用户 deploy" user-lock
check "shadow 里 deploy 的密码锁上了" /bin/bash -c 'grep -qF "deploy:!\$6\$abc:" "$1"' _ "$FAKE/shadow"
TARGET_USER=root expect "root 不能锁定" 1 "root 不能锁定" user-lock
SUDO_USER=deploy TARGET_USER=deploy expect "Qimen 现在登录用的账号不能锁" 1 "Qimen 现在登录用的账号" user-lock
TARGET_USER=nobody expect "没有这个用户：拒绝" 1 "没有用户 nobody" user-lock
TARGET_USER=A expect "用户名不对：拒绝" 1 "不对" user-lock
TARGET_USER=deploy expect "解锁被锁的用户" 0 "已解锁用户 deploy" user-unlock
check "shadow 恢复成没有 ! 的" /bin/bash -c 'grep -qF "deploy:\$6\$abc:" "$1" && ! grep -qF "deploy:!\$6\$abc:" "$1"' _ "$FAKE/shadow"
: >"$CALLS"
TARGET_USER=deploy expect "没被锁：没有要解锁的" 0 "现在没有被锁定，没有要解锁的" user-unlock
check "没有调 usermod -U" hasnt "$CALLS" "usermod -U"
printf 'root:*:19000:0:99999:7:::\ndeploy:$6$abc:19000:0:99999:7:::\nnewbie:!:19000:0:99999:7:::\nlock2:!!:19000:0:99999:7:::\nlock3:!*:19000:0:99999:7:::\n' >"$FAKE/shadow"
printf 'root\ndeploy\nnewbie\nlock2\nlock3\nghost\n' >"$FAKE/users"
TARGET_USER=newbie expect "没设过密码（!）：不能直接解锁（会变成空密码）" 1 "没有设过密码" user-unlock
TARGET_USER=lock2 expect "锁着但后面没密码（!!）：不能解锁" 1 "没有设过密码" user-unlock
TARGET_USER=lock3 expect "锁着的是 *：不能解锁" 1 "没有设过密码" user-unlock
check "这几种都没调 usermod -U，shadow 原样" /bin/bash -c '! grep -q "usermod -U" "$1" && grep -qF "newbie:!:" "$2" && grep -qF "lock2:!!:" "$2"' _ "$CALLS" "$FAKE/shadow"
TARGET_USER=ghost expect "查不出密码状态（shadow 里没有）：拒绝" 1 "查不出用户 ghost 的密码状态" user-unlock
user_fresh rocky
: >"$CALLS"
TARGET_USER=deploy expect "删除用户：连主目录一起删" 0 "已删除用户 deploy，连同主目录 /home/deploy" user-del
check "用户没了、主目录没了、调的是 userdel -r" /bin/bash -c '! grep -qx deploy "$1" && [ ! -e "$2/home/deploy" ] && grep -qx "userdel -r deploy" "$3"' _ "$FAKE/users" "$R" "$CALLS"
echo app >>"$FAKE/users"; echo 'app:x:1001:1001::/home/app:/bin/bash' >>"$FAKE/passwd"; mkdir -p "$R/home/app"
: >"$CALLS"
TARGET_USER=app DELETE_HOME=false expect "不勾「同时删掉主目录」：userdel，主目录留着" 0 "主目录 /home/app 留着" user-del
check "调的是 userdel app（没有 -r），主目录还在" /bin/bash -c 'grep -qx "userdel app" "$1" && [ -d "$2/home/app" ]' _ "$CALLS" "$R"
TARGET_USER=root expect "root 不能删" 1 "root 不能删除" user-del
echo bob >>"$FAKE/users"
SUDO_USER=bob TARGET_USER=bob expect "Qimen 现在登录用的账号不能删" 1 "Qimen 就再也进不来了" user-del
FAKE_USERDEL_FAIL=1 TARGET_USER=bob expect "删除失败：把原因带出来" 1 "删除用户 bob 失败（退出码 1）" user-del
check "失败原因里有 userdel 的原话" /bin/bash -c 'printf "%s" "$1" | grep -q "currently used by process"' _ "$OUT"
printf '# 由 Qimen 的「服务器准备」写入：bob\nbob ALL=(ALL) NOPASSWD:ALL\n' >"$R/etc/sudoers.d/90-qimen-bob"
TARGET_USER=bob expect "删用户时连 Qimen 写的 sudo 免密一起删" 0 "已删除用户 bob" user-del
check "sudoers 文件删掉了" test ! -e "$R/etc/sudoers.d/90-qimen-bob"
echo bob >>"$FAKE/users"; printf 'bob ALL=(ALL) ALL\n' >"$R/etc/sudoers.d/90-qimen-bob"
TARGET_USER=bob expect "别人写的 sudoers 文件不动" 0 "已删除用户 bob" user-del
check "别人的文件还在" test -e "$R/etc/sudoers.d/90-qimen-bob"

echo "== 重启 / 关机 =="
fresh ubuntu
: >"$CALLS"
expect "重启：先说清楚，2 秒后执行" 0 "已安排重启：2 秒后这台服务器会重启" reboot
n=0; while [ "$n" -lt 20 ] && ! grep -q "systemctl reboot" "$CALLS"; do sleep 0.5; n=$((n + 1)); done
check "过一会儿真的调了 systemctl reboot" has "$CALLS" "systemctl reboot"
: >"$CALLS"
expect "关机：先说清楚，2 秒后执行" 0 "已安排关机：2 秒后这台服务器会关机" poweroff
n=0; while [ "$n" -lt 20 ] && ! grep -q "systemctl poweroff" "$CALLS"; do sleep 0.5; n=$((n + 1)); done
check "过一会儿真的调了 systemctl poweroff" has "$CALLS" "systemctl poweroff"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
