#!/usr/bin/env bash
# 服务器准备（装机前置）：在一台刚拿到手的服务器上把环境备好、把系统设置改好。在目标服务器上以 root 执行。
#
#   agent.sh <动作>
#
#   check            只看不改：系统、软件源、常用工具、Docker、Nginx、防火墙、SSH 端口、网络
#   repo             把软件源换成国内镜像（先备份；换完当场验证，用不了就改回去）
#   tools            安装常用工具（nano、htop……）
#   docker           安装 Docker（已有就不动）
#   jdk / maven / python  安装 JDK（OpenJDK）/ Maven / Python，都是可以免费商用的
#   fw-open          防火墙在运行时放行端口；没在运行就什么都不做
#   fw-enable        打开防火墙（先放行 SSH 端口和参数里的端口，再打开）
#   ssh-port-add     让 SSH 多听一个新端口（旧端口不关）
#   ssh-port-drop    关掉旧 SSH 端口（只有 Qimen 已经是从新端口连进来的才肯做）
#   passwd           改一个用户的登录密码
#   ip-pin / ip-wait 固定 IP 的两个零件（清单里不直接用，离线测试用）：只固定现在的地址不确认 / 等新设置生效并核对
#   ip-static        把网卡改成固定 IP（5 分钟内没「确认」就自动改回去）
#   ip-confirm       确认新地址可用（取消自动改回）
#   ipcert           给这台服务器的 IP 签自签名证书（按网卡勾选写进证书的地址）
#   ipcert-choices   列出各网卡的地址（只读，给界面的勾选框用）
#   hostname         改主机名
#   timezone         改时区
#   timesync         装 chrony 对时
#   ssh-key          给一个用户加一把 SSH 公钥
#   ssh-password-off 禁止密码登录（只有 Qimen 这次不是靠密码进来的才肯做）
#   root-login       开启 / 关闭 root 登录（密钥方式、密码方式、关闭）
#   offline-repo     配置离线软件源（挂上系统安装光盘 ISO 当软件源）
#   offline-pkgs     安装离线软件包（一个装着 rpm / deb 的压缩包）
#   offline-repo-off 撤掉离线软件源
#   disk-list        查看磁盘、分区、挂载情况（只读）
#   disk-mount       挂载数据盘（临时 / 永久；空盘可以先格式化）
#   disk-choices     列出现在能挂载的设备（只读，给界面的下拉框用）
#   disk-mounted     列出现在挂着的数据盘（只读，给界面的下拉框用）
#   disk-umount      卸载数据盘（临时 / 永久）
#   custom           运行自定义脚本
#   repo-file        放一个自定义的软件源文件
#   fw-list          列出防火墙规则（只读）
#   fw-close         把端口从防火墙里移除
#   sshd             写 SSH 常用选项（drop-in 文件）
#   swap             设置 / 关闭 swap
#   sysctl-extra     写自定义内核参数
#   limits           写资源上限（limits）
#   hosts-extra      写自定义解析（/etc/hosts）
#   status           系统状态（只看不改：CPU、内存、负载、磁盘、大目录、监听端口）
#   thp-off / thp-on 关 / 打开透明大页（THP；关时写开机自动关闭的 systemd 单元）
#   cleanup          清理（系统日志上限、软件包缓存、Docker 垃圾）
#   user-add / user-sudo / user-lock / user-unlock / user-del  新建用户（可设密码、组、免密 sudo）/ 设 sudo 免密 / 锁定 / 解锁 / 删除用户
#   reboot / poweroff  重启 / 关机（2 秒后执行）
#
# 会把人锁在外面的三件事（SSH 端口、防火墙、IP）各有各的保护，见各段开头的说明。
# 整个脚本没有在真实的 Linux 服务器上跑过。
set -euo pipefail

die() { echo "$*" >&2; exit 1; }
note() { echo "$*"; }

# 离线测试用的钩子（部署时不会设置）：把 /etc、/var 这些挪到一个临时目录下
R=${QIMEN_TEST_ROOT:-}
# sshd、ip、ss、semanage 这些常在 sbin 里；放在后面，不盖掉已有的
PATH=$PATH:/usr/local/sbin:/usr/sbin:/sbin
export PATH
STATE=$R/var/lib/qimen/server
SSHD_CONFIG=$R/etc/ssh/sshd_config

if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then die "要用 root 执行（登录用户不是 root 时 Qimen 会自动走 sudo）"; fi
ACTION=${1:-}
[ -n "$ACTION" ] || die "agent.sh：缺少动作"

# ---------------------------------------------------------------- 系统
ID=""; ID_LIKE=""; VERSION_ID=""; PRETTY_NAME=""; NAME=""; VERSION_CODENAME=""; UBUNTU_CODENAME=""
if [ -r "$R/etc/os-release" ]; then
  # shellcheck disable=SC1090,SC1091
  . "$R/etc/os-release"
fi
OS_FAMILY=""
case " ${ID:-} ${ID_LIKE:-} " in
  *" debian "* | *" ubuntu "*) OS_FAMILY=debian ;;
  *" rhel "* | *" centos "* | *" fedora "* | *" rocky "* | *" almalinux "* | *" openEuler "* | *" kylin "* | *" anolis "*) OS_FAMILY=rhel ;;
esac
OS_SHOWN=${PRETTY_NAME:-${ID:-不认识的系统}}

need_family() {
  [ -n "$OS_FAMILY" ] || die "不认识这个系统（${OS_SHOWN}），只支持 Debian / Ubuntu 和 CentOS / Rocky / AlmaLinux / openEuler / 麒麟 / 龙蜥 这两大类"
}

pkg_mgr() {
  if [ "$OS_FAMILY" = debian ]; then
    echo apt-get
  elif command -v dnf >/dev/null 2>&1; then
    echo dnf
  else
    echo yum
  fi
}
# ---- 这台服务器不能上网（参数 OFFLINE）----
# 勾上之后，装软件只用 Qimen 配的离线软件源（系统安装光盘，见 do_offline_repo），别的源一律不碰：
# 连不上的在线源会让 yum / dnf / apt 卡半天再整个报错。
# 两种情况算「不能上网」：参数里勾了；或者这台服务器上已经配了离线软件源（配了就用它，不用用户再去勾一次）
is_offline() { case "${OFFLINE:-false}" in yes | y | true | 1) return 0 ;; esac; iso_repo_ready; }
ISO_MOUNT=/mnt/qimen-iso
ISO_REPO_RPM=$R/etc/yum.repos.d/qimen-iso.repo
ISO_REPO_APT=$R/etc/apt/sources.list.d/qimen-iso.list
iso_repo_ready() {
  if [ "$OS_FAMILY" = debian ]; then [ -s "$ISO_REPO_APT" ]; else [ -s "$ISO_REPO_RPM" ]; fi
}
pkg_install() {
  if [ "$OS_FAMILY" = debian ]; then
    if is_offline; then
      DEBIAN_FRONTEND=noninteractive apt-get install -y -q -o "Dir::Etc::sourcelist=$ISO_REPO_APT" -o Dir::Etc::sourceparts=- "$@"
    else
      DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$@"
    fi
  elif is_offline; then "$(pkg_mgr)" install -y -q "--disablerepo=*" "--enablerepo=qimen-iso*" "$@"
  elif command -v dnf >/dev/null; then dnf install -y -q "$@"
  else yum install -y -q "$@"; fi
}
# 刷新索引失败时给用户看的话：在线和离线该怎么办不一样
pkg_why() {
  if ! is_offline; then
    echo "软件源用不了（刷新索引失败）。这台服务器能上网吗？能上网的国内服务器可以先点「配置软件源」换成国内镜像；不能上网的话，点「配置离线软件源」（用系统安装光盘），配好之后装软件就只用它"
  elif iso_repo_ready; then
    echo "离线软件源用不了（刷新索引失败）。系统光盘还挂着吗？重新点一次「配置离线软件源」"
  else
    echo "参数里勾了「这台服务器不能上网」，但还没有离线软件源。先点「配置离线软件源」（用系统安装光盘的 ISO）；或者把要装的软件包打成一个包，点「安装离线软件包」"
  fi
}
pkg_has() {
  if [ "$OS_FAMILY" = debian ]; then dpkg -s "$1" >/dev/null 2>&1; else rpm -q "$1" >/dev/null 2>&1; fi
}
# 刷新软件源的索引；也用来验证「软件源能不能用」
pkg_refresh() {
  if is_offline; then
    iso_repo_ready || return 1
    if [ "$OS_FAMILY" = debian ]; then
      apt-get update -q -o "Dir::Etc::sourcelist=$ISO_REPO_APT" -o Dir::Etc::sourceparts=-
    else
      "$(pkg_mgr)" clean all >/dev/null 2>&1 || true
      "$(pkg_mgr)" makecache -q "--disablerepo=*" "--enablerepo=qimen-iso*"
    fi
  elif [ "$OS_FAMILY" = debian ]; then
    apt-get update -q
  else
    "$(pkg_mgr)" clean all >/dev/null 2>&1 || true
    "$(pkg_mgr)" makecache -q
  fi
}
# 同一个工具在两类系统里包名不一样的那几个
pkg_name() {
  case "$OS_FAMILY:$1" in
    rhel:vim) echo vim-enhanced ;;
    rhel:netcat | rhel:nc) echo nmap-ncat ;;
    debian:netcat | debian:nc) echo netcat-openbsd ;;
    rhel:dnsutils) echo bind-utils ;;
    debian:bind-utils) echo dnsutils ;;
    *) echo "$1" ;;
  esac
}

is_uint() { case "${1:-}" in '' | *[!0-9]*) return 1 ;; *) return 0 ;; esac; }
is_yes() { case "${1:-}" in yes | y | true | 1) return 0 ;; esac; return 1; }
is_port() { is_uint "$1" && [ "$1" -ge 1 ] && [ "$1" -le 65535 ]; }
is_ipv4() {
  local a b c d rest
  case "${1:-}" in '' | *[!0-9.]* | .* | *. | *..*) return 1 ;; esac
  IFS=. read -r a b c d rest <<EOF_IP
$1
EOF_IP
  [ -z "${rest:-}" ] && [ -n "${d:-}" ] || return 1
  for rest in "$a" "$b" "$c" "$d"; do
    if ! is_uint "$rest" || [ "$rest" -gt 255 ]; then return 1; fi
  done
  return 0
}
stamp() { date +%Y%m%d-%H%M%S; }
state_dir() { mkdir -p "$STATE" && chmod 700 "$STATE"; }

# ---------------------------------------------------------------- 几样到处要用的「现在是什么情况」
# sshd 现在配置的端口（一行，空格分隔，从小到大）。查不出来返回非 0——查不出来不能当成「22」
sshd_ports_of() {
  local out
  out=$(sshd -T -f "$1" 2>/dev/null) || return 1
  out=$(printf '%s\n' "$out" | awk 'tolower($1) == "port" { print $2 }' | sort -n | uniq | tr '\n' ' ')
  out=${out% }
  [ -n "$out" ] || return 1
  echo "$out"
}
sshd_ports() { sshd_ports_of "$SSHD_CONFIG"; }
has_word() { case " $1 " in *" $2 "*) return 0 ;; *) return 1 ;; esac; }

# 在运行的防火墙：firewalld / ufw / none
fw_kind() {
  local out=""
  if command -v firewall-cmd >/dev/null 2>&1 && systemctl is-active -q firewalld 2>/dev/null; then
    echo firewalld
    return 0
  fi
  # 先把输出整个收下来再看：写成「ufw status | grep -q」的话，grep 一找到就退出，
  # ufw 后面几行写不出去、整条管道在 pipefail 下算失败，开着的防火墙会被当成没开
  if command -v ufw >/dev/null 2>&1; then out=$(ufw status 2>/dev/null) || out=""; fi
  case "$out" in
    "Status: active"*) echo ufw ;;
    *) echo none ;;
  esac
}
# 把「80 443/tcp 53/udp 8000-8010」整理成每行一个「端口/协议」；写法不对就报错
fw_ports() {
  local t port proto
  for t in $1; do
    case "$t" in
      */*) port=${t%%/*}; proto=${t#*/} ;;
      *) port=$t; proto=tcp ;;
    esac
    case "$proto" in tcp | udp) ;; *) die "防火墙端口「${t}」的协议只能是 tcp 或 udp" ;; esac
    case "$port" in
      *-*)
        if ! is_port "${port%%-*}" || ! is_port "${port#*-}" || [ "${port%%-*}" -gt "${port#*-}" ]; then die "防火墙端口「${t}」写得不对（范围写成 8000-8010）"; fi
        ;;
      *) is_port "$port" || die "防火墙端口「${t}」写得不对" ;;
    esac
    echo "$port/$proto"
  done
}
# 在当前运行的防火墙里放行一批端口（每行一个「端口/协议」）
fw_allow() {
  local kind=$1 list=$2 p
  [ -n "$list" ] || return 0
  case "$kind" in
    firewalld)
      for p in $list; do
        firewall-cmd -q --permanent --add-port="$p" || die "防火墙（firewalld）放行 ${p} 失败"
      done
      firewall-cmd -q --reload || die "防火墙（firewalld）重新加载失败"
      ;;
    ufw)
      for p in $list; do
        # ufw 的范围用冒号
        ufw allow "$(echo "$p" | tr - :)" >/dev/null || die "防火墙（ufw）放行 ${p} 失败"
      done
      ;;
  esac
}

# 有没有程序在听这个 TCP 端口
listening() {
  local out
  out=$(ss -ltn 2>/dev/null) || return 2
  printf '%s\n' "$out" | awk 'NR > 1 { print $4 }' | grep -Eq "[:.]$1\$"
}

# ---------------------------------------------------------------- Docker
# ======== 以下原样取自 packs/redis/remote/prepare.sh（安装 Docker 的那几个函数）========
install_docker() {
  if [ "$OS_FAMILY" = debian ]; then
    local distro=$ID
    [ "$distro" = ubuntu ] || [ "$distro" = debian ] || distro=$( [ "${ID_LIKE#*ubuntu}" != "$ID_LIKE" ] && echo ubuntu || echo debian )
    apt-get update -q
    pkg_install ca-certificates curl gnupg
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "$DOCKER_REPO/linux/$distro/gpg" | gpg --dearmor --yes -o /etc/apt/keyrings/docker.gpg
    local codename=${UBUNTU_CODENAME:-${VERSION_CODENAME:-}}
    [ -n "$codename" ] || { echo "无法确定发行版代号"; return 1; }
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.gpg] $DOCKER_REPO/linux/$distro $codename stable" \
      >/etc/apt/sources.list.d/docker.list
    apt-get update -q
    pkg_install docker-ce docker-ce-cli containerd.io || pkg_install docker.io
  else
    # CentOS / Rocky / Alma / 麒麟 / openEuler 等统一用 centos 仓库
    # 麒麟 V10、openEuler 22.03 等版本号不对应 CentOS，按 8 处理
    local major=${VERSION_ID%%.*}
    case "$major" in 7|8|9|10) ;; *) major=8;; esac
    cat >/etc/yum.repos.d/docker-ce.repo <<EOF
[docker-ce-stable]
name=Docker CE Stable
baseurl=$DOCKER_REPO/linux/centos/$major/\$basearch/stable
enabled=1
gpgcheck=1
gpgkey=$DOCKER_REPO/linux/centos/gpg
EOF
    pkg_install docker-ce docker-ce-cli containerd.io || { rm -f /etc/yum.repos.d/docker-ce.repo; pkg_install docker; }
  fi
}

# ======== 原样部分结束 ========

# daemon.json 只在不存在（或为空）时写入；已存在则保持不变（可能由用户或同机其他集群工具维护）。
# 内容 = 镜像加速 + live-restore，再加上参数里填的：数据目录、日志轮转、地址池、iptables 开关。
DAEMON_JSON=$R/etc/docker/daemon.json
# 标记「这份 daemon.json 是服务器准备写的」：有它才敢跟着参数改这个文件
DAEMON_MARK=$R/etc/docker/.qimen-server-managed
# 把参数整理成 daemon.json 里的几项；写法不对当场报错
dj_add() { parts="$parts${parts:+, }$1"; }
# Docker Swarm 的节点不能开 live-restore（开了 dockerd 起不来）
docker_in_swarm() {
  command -v docker >/dev/null 2>&1 || return 1
  [ "$(docker info --format '{{.Swarm.LocalNodeState}}' 2>/dev/null || true)" = active ]
}
daemon_json_parts() {
  local parts="" pools="" p base rest mask size opts=""
  if [ -n "${REGISTRY_MIRROR:-}" ]; then
    dj_add "$(printf '"registry-mirrors": [%s]' "$(printf '"%s", ' $REGISTRY_MIRROR | sed 's/, $//')")"
  fi
  if docker_in_swarm; then
    echo "提示：这台服务器在 Docker Swarm 里，不写 live-restore（两者不能同时用）" >&2
  else
    dj_add '"live-restore": true'
  fi
  case "${DAEMON_DATA_ROOT:-}" in
    '') ;;
    /?*)
      case "$DAEMON_DATA_ROOT" in *[!A-Za-z0-9._/-]*) die "「Docker 数据目录」写法不对：${DAEMON_DATA_ROOT}" ;; esac
      dj_add "\"data-root\": \"$DAEMON_DATA_ROOT\""
      ;;
    *) die "「Docker 数据目录」要是绝对路径（如 /data/docker）：${DAEMON_DATA_ROOT}" ;;
  esac
  if [ -n "${DOCKER_LOG_MAX_SIZE:-}" ] || [ -n "${DOCKER_LOG_MAX_FILE:-}" ]; then
    case "${DOCKER_LOG_MAX_SIZE:-}" in
      '') ;;
      *[!0-9kKmMgG]*) die "日志大小写成 100m / 1g 这样：${DOCKER_LOG_MAX_SIZE}" ;;
      *) case "$DOCKER_LOG_MAX_SIZE" in [0-9]*[kKmMgG]) ;; *) die "日志大小写到单位（如 100m）：${DOCKER_LOG_MAX_SIZE}" ;; esac
         opts="\"max-size\": \"$DOCKER_LOG_MAX_SIZE\"" ;;
    esac
    case "${DOCKER_LOG_MAX_FILE:-}" in
      '') ;;
      *[!0-9]*) die "日志保留份数要填数字：${DOCKER_LOG_MAX_FILE}" ;;
      *) opts="$opts${opts:+, }\"max-file\": \"$DOCKER_LOG_MAX_FILE\"" ;;
    esac
    dj_add "\"log-driver\": \"json-file\", \"log-opts\": {$opts}"
  fi
  for p in ${DOCKER_ADDRESS_POOLS:-}; do
    case "$p" in */*/*) ;; *) die "地址池写成「网段/掩码/每网大小」，如 172.30.0.0/16/24：${p}" ;; esac
    base=${p%/*/*}
    rest=${p#*/}
    mask=${rest%%/*}
    size=${rest#*/}
    is_ipv4 "$base" || die "地址池的网段不对：${p}"
    is_uint "$mask" && [ "$mask" -ge 8 ] && [ "$mask" -le 30 ] || die "地址池的掩码要在 8～30 之间：${p}"
    is_uint "$size" && [ "$size" -ge "$mask" ] && [ "$size" -le 30 ] || die "地址池的每网掩码不对（要不小于网段掩码、不大于 30）：${p}"
    pools="$pools${pools:+, }{\"base\": \"$base/$mask\", \"size\": $size}"
  done
  if [ -n "$pools" ]; then dj_add "\"default-address-pools\": [$pools]"; fi
  case "${DOCKER_IPTABLES:-keep}" in
    keep) ;;
    true | false) dj_add "\"iptables\": $DOCKER_IPTABLES" ;;
    *) die "「管理 iptables」只能是 默认 / 开 / 关（现在是「${DOCKER_IPTABLES}」）" ;;
  esac
  printf '%s' "$parts"
}

# 参数里有没有填要重启 Docker 才生效的那几项（数据目录、日志轮转、地址池、iptables）
daemon_needs_restart() {
  [ -n "${DAEMON_DATA_ROOT:-}" ] || [ -n "${DOCKER_LOG_MAX_SIZE:-}" ] || [ -n "${DOCKER_LOG_MAX_FILE:-}" ] \
    || [ -n "${DOCKER_ADDRESS_POOLS:-}" ] || [ "${DOCKER_IPTABLES:-keep}" != keep ]
}
write_daemon_json() {
  local parts new old_root new_root
  daemon_json_changed=0
  parts=$(daemon_json_parts) || exit 1
  # 参数里一项 Docker 选项都没填：不写（不平白给一台好好的机器添一份 daemon.json）
  if [ -z "${REGISTRY_MIRROR:-}" ] && ! daemon_needs_restart; then return 0; fi
  new=$(printf '{\n  %s\n}' "$parts")
  if [ -s "$DAEMON_JSON" ]; then
    if [ "$(cat "$DAEMON_JSON")" = "$new" ]; then return 0; fi
    # 这份是不是「服务器准备」自己写的：是的话可以跟着参数改（比如后来才想起来填镜像加速地址）；
    # 别人写的（或者手工改过、没有标记的）不动，把要加的内容说出来让用户自己合进去
    if [ ! -e "$DAEMON_MARK" ]; then
      echo "提示: $DAEMON_JSON 已存在（不是 Qimen 的「服务器准备」写的），没有改动；参数里的 Docker 选项这次没有写进去。要用的话请把下面这些手工合并进去，再执行 systemctl restart docker："
      printf '%s\n' "$new"
      return 0
    fi
    # 数据目录不跟着改：换了目录，原来的镜像和容器就「看不见」了
    old_root=$(sed -n 's/.*"data-root": *"\([^"]*\)".*/\1/p' "$DAEMON_JSON" | head -n 1)
    new_root=$(printf '%s\n' "$new" | sed -n 's/.*"data-root": *"\([^"]*\)".*/\1/p' | head -n 1)
    if [ "$old_root" != "$new_root" ]; then
      echo "!! $DAEMON_JSON 里的数据目录是「${old_root:-默认}」，参数里是「${new_root:-默认}」：已经装好的 Docker 不替你换数据目录（换了之后原来的镜像和容器会看不见）。别的选项也没有改；要换数据目录请自己迁移数据后手工改"
      return 0
    fi
    cp -p "$DAEMON_JSON" "$DAEMON_JSON.qimen-prev"
    printf '%s\n' "$new" >"$DAEMON_JSON"
    daemon_json_changed=1
    echo "已更新 ${DAEMON_JSON}（原来的留在 daemon.json.qimen-prev）"
    return 0
  fi
  mkdir -p "$(dirname "$DAEMON_JSON")"
  printf '%s\n' "$new" >"$DAEMON_JSON"
  : >"$DAEMON_MARK"
  daemon_json_changed=1
  echo "已写入 $DAEMON_JSON"
}

# 镜像加速是否已在运行中的 Docker 里生效（docker info 里的地址末尾带 /，两种写法都认）
docker_mirrors_active() {
  local have m
  have=$(docker info --format '{{range .RegistryConfig.Mirrors}}{{.}} {{end}}' 2>/dev/null) || return 1
  for m in $REGISTRY_MIRROR; do
    case " $have " in
      *" ${m%/}/ "* | *" ${m%/} "*) ;;
      *) return 1 ;;
    esac
  done
  return 0
}

# 让运行中的 Docker 用上刚写入的 daemon.json（不处理的话镜像加速要等下次重启 Docker 才生效，随后的拉镜像就会失败或很慢）。
# 镜像加速和 live-restore Docker 支持热加载（systemctl reload，即给 dockerd 发 SIGHUP），
# 所以先 reload：守护进程不重启，本机已有的容器（可能属于别的集群）不受影响。
# reload 之后核对了镜像加速还是没生效（Docker 太老、单元文件不支持 reload），退回重启。
# 数据目录、日志轮转、地址池、iptables 这几项 **热加载不管用**，必须重启：
# 没有容器在运行就直接重启；有容器在运行时不替用户重启（会带着它们一起重启），如实说「还没生效」。
# 注意那一次重启时 live-restore 还没生效，本机其他容器会跟着重启一次。
apply_daemon_json() {
  local i n
  if daemon_needs_restart; then
    n=$(docker ps -q 2>/dev/null | grep -c . || true)
    if [ "${n:-0}" -gt 0 ]; then
      systemctl reload docker 2>/dev/null || true
      echo "!! 还没生效：数据目录 / 日志轮转 / 地址池 / iptables 要重启 Docker 才生效。这台服务器上有 ${n} 个容器在运行，没有替你重启（重启会让它们跟着重启一次）；找个合适的时候执行 systemctl restart docker"
      return 0
    fi
    echo "数据目录 / 日志轮转 / 地址池 / iptables 要重启 Docker 才生效；现在没有容器在运行，直接重启"
    systemctl restart docker
    return 0
  fi
  if systemctl reload docker 2>/dev/null; then
    for i in 1 2 3 4 5; do
      if docker_mirrors_active; then
        echo "已让 Docker 重新加载 daemon.json（未重启，运行中的容器不受影响）"
        return 0
      fi
      sleep 1
    done
  fi
  echo "Docker 热加载未生效，改为重启 Docker（本机其他容器会随之重启一次）"
  systemctl restart docker
}

# 没在运行就启动（启动时自然会读到 daemon.json）；在运行且 daemon.json 是本次新写的，就让它生效；其余情况不动
ensure_docker_running() {
  systemctl enable docker >/dev/null 2>&1 || true
  if ! systemctl is-active -q docker; then
    systemctl start docker
  elif [ "${daemon_json_changed:-0}" = 1 ]; then
    apply_daemon_json
  fi
}

# ---- 资源：内存、负载、磁盘、CPU、要不要重启（「检查环境」和「系统状态」共用） ----
meminfo_kb() { awk -v k="$1:" '$1 == k { print $2; exit }' "$R/proc/meminfo" 2>/dev/null || true; }
kb_human() {
  local kb=${1:-0}
  if [ "$kb" -ge 1048576 ]; then echo "$((kb / 1048576)).$(((kb % 1048576) / 104858))G"; else echo "$((kb / 1024))M"; fi
}
mem_line() {
  local total avail free b c used pct swap_total swap_free
  [ -r "$R/proc/meminfo" ] || return 1
  total=$(meminfo_kb MemTotal)
  is_uint "$total" && [ "$total" -gt 0 ] || return 1
  avail=$(meminfo_kb MemAvailable)
  if ! is_uint "$avail"; then
    free=$(meminfo_kb MemFree); b=$(meminfo_kb Buffers); c=$(meminfo_kb Cached)
    is_uint "$free" || free=0
    is_uint "$b" || b=0
    is_uint "$c" || c=0
    avail=$((free + b + c))
  fi
  used=$((total - avail))
  [ "$used" -ge 0 ] || used=0
  pct=$((used * 100 / total))
  swap_total=$(meminfo_kb SwapTotal); swap_free=$(meminfo_kb SwapFree)
  is_uint "$swap_total" || swap_total=0
  is_uint "$swap_free" || swap_free=0
  if [ "$swap_total" -gt 0 ]; then
    echo "内存：总 $(kb_human "$total")　已用 $(kb_human "$used")（${pct}%）　可用 $(kb_human "$avail")　swap：$(kb_human $((swap_total - swap_free))) / $(kb_human "$swap_total")"
  else
    echo "内存：总 $(kb_human "$total")　已用 $(kb_human "$used")（${pct}%）　可用 $(kb_human "$avail")　swap：没有"
  fi
}
cpu_count() {
  local n=""
  if [ -r "$R/proc/cpuinfo" ]; then n=$(grep -c '^processor' "$R/proc/cpuinfo" 2>/dev/null || true); fi
  if ! is_uint "${n:-}" || [ "${n:-0}" -lt 1 ]; then n=$(nproc 2>/dev/null || true); fi
  if ! is_uint "${n:-}" || [ "${n:-0}" -lt 1 ]; then n=$(getconf _NPROCESSORS_ONLN 2>/dev/null || true); fi
  if is_uint "${n:-}" && [ "$n" -ge 1 ]; then echo "$n"; fi
}
load_line() {
  local l cores
  [ -r "$R/proc/loadavg" ] || return 1
  l=$(awk '{ print $1, $2, $3 }' "$R/proc/loadavg" 2>/dev/null) || return 1
  [ -n "$l" ] || return 1
  cores=$(cpu_count)
  echo "负载：${l}${cores:+（${cores} 核）}"
}
uptime_text() {
  local s d h m
  [ -r "$R/proc/uptime" ] || return 1
  s=$(awk '{ print int($1) }' "$R/proc/uptime" 2>/dev/null) || return 1
  is_uint "$s" || return 1
  d=$((s / 86400)); h=$(((s % 86400) / 3600)); m=$(((s % 3600) / 60))
  if [ "$d" -gt 0 ]; then echo "已运行 ${d} 天 ${h} 小时 ${m} 分钟"; else echo "已运行 ${h} 小时 ${m} 分钟"; fi
}
# CPU 使用率：隔 0.5 秒读两次 /proc/stat 的 cpu 那一行，按两次的差算
cpu_usage_text() {
  local a b
  [ -r "$R/proc/stat" ] || return 1
  a=$(awk '/^cpu / { print $2, $3, $4, $5, $6, $7, $8, $9; exit }' "$R/proc/stat" 2>/dev/null) || return 1
  [ -n "$a" ] || return 1
  sleep 0.5
  b=$(awk '/^cpu / { print $2, $3, $4, $5, $6, $7, $8, $9; exit }' "$R/proc/stat" 2>/dev/null) || return 1
  [ -n "$b" ] || return 1
  awk -v a="$a" -v b="$b" 'BEGIN {
    n = split(a, x, " "); m = split(b, y, " ")
    if (n < 8 || m < 8) { print "查不出来"; exit }
    for (i = 1; i <= 8; i++) { d = y[i] - x[i]; if (d < 0) d = 0; tot += d; if (i == 4 || i == 5) idle += d }
    if (tot <= 0) { print "查不出来"; exit }
    printf "%.0f%%", (tot - idle) * 100 / tot
  }'
}
# 磁盘用量（和「查看磁盘」一样的过滤：不含 tmpfs 这类）
disk_usage_lines() {
  local out
  out=$(df -hT -x tmpfs -x devtmpfs -x overlay -x squashfs 2>/dev/null) || return 1
  [ -n "$out" ] || return 1
  printf '%s\n' "$out"
}
# 要不要重启：Debian / Ubuntu 看 /var/run/reboot-required；有 needs-restarting 的问它；
# 都没有的 RHEL 系比较「现在跑的内核」和「装好的最新内核」
reboot_reason() {
  local out rc newest running
  if [ -e "$R/var/run/reboot-required" ] || [ -e "$R/run/reboot-required" ]; then
    echo "需要重启（系统装了更新：/var/run/reboot-required）"
    return 0
  fi
  if command -v needs-restarting >/dev/null 2>&1; then
    rc=0
    out=$(needs-restarting -r 2>&1) || rc=$?
    case "$rc" in
      0) echo "不需要重启" ;;
      1) echo "需要重启（有更新装上了，要重启才生效）" ;;
      *) echo "查不出来（needs-restarting 执行出错）" ;;
    esac
    return 0
  fi
  if [ "$OS_FAMILY" = rhel ] && command -v rpm >/dev/null 2>&1; then
    newest=$(rpm -q --qf '%{VERSION}-%{RELEASE}.%{ARCH}\n' kernel 2>/dev/null | sort -V | tail -n 1) || newest=""
    running=$(uname -r 2>/dev/null || true)
    if [ -n "$newest" ] && [ -n "$running" ] && [ "$newest" != "$running" ]; then
      echo "需要重启（新内核 ${newest} 已经装上，现在跑的是 ${running}）"
    elif [ -n "$newest" ]; then
      echo "不需要重启"
    else
      echo "查不出来"
    fi
    return 0
  fi
  echo "查不出来（系统里没有判断的办法）"
}
# 正在监听的 TCP 端口：每行「本地地址　程序」
listen_lines() {
  local out
  out=$(ss -ltnp 2>/dev/null) || return 1
  printf '%s\n' "$out" | awk '$1 == "LISTEN"'
}
listen_show() {
  local lines n
  lines=$(listen_lines) || { note "查不出来（ss 执行不了）"; return 0; }
  n=$(printf '%s\n' "$lines" | grep -c . || true)
  if [ "${n:-0}" = 0 ]; then note "没有程序在监听 TCP 端口"; return 0; fi
  printf '%s\n' "$lines" | awk '{ p = ""; for (i = 6; i <= NF; i++) p = p (p == "" ? "" : " ") $i; if (p == "") p = "（看不出是谁，要用 root 运行才看得到）"; printf "  %-22s %s\n", $4, p }'
}
# 某个端口现在是谁占着
port_holder() {
  local lines hit n
  lines=$(listen_lines) || return 1
  hit=$(printf '%s\n' "$lines" | awk -v p="$1" '$4 ~ ("[:.]" p "$")')
  n=$(printf '%s\n' "$hit" | grep -c . || true)
  if [ "${n:-0}" = 0 ]; then
    echo "端口 $1：现在没有程序在监听"
  else
    echo "端口 $1：被下面的程序占着"
    printf '%s\n' "$hit" | awk '{ p = ""; for (i = 6; i <= NF; i++) p = p (p == "" ? "" : " ") $i; if (p == "") p = "（看不出是谁，要用 root 运行才看得到）"; printf "  %-22s %s\n", $4, p }'
  fi
}
# 透明大页（THP）：sysfs 里 enabled 的当前值（always / madvise / never）
THP_DIR=$R/sys/kernel/mm/transparent_hugepage
THP_UNIT=$R/etc/systemd/system/qimen-thp-off.service
JOURNALD_CONF=$R/etc/systemd/journald.conf
thp_current() {
  local out
  [ -r "$THP_DIR/enabled" ] || return 1
  out=$(awk '{ if (match($0, /\[[^]]+\]/)) { print substr($0, RSTART + 1, RLENGTH - 2); exit } print $1; exit }' "$THP_DIR/enabled" 2>/dev/null) || return 1
  [ -n "$out" ] || return 1
  echo "$out"
}
thp_text() {
  local cur
  cur=$(thp_current) || return 1
  case "$cur" in
    always) echo "always（开着）" ;;
    never) echo "never（关着）" ;;
    madvise) echo "madvise（只在程序要求时用）" ;;
    *) echo "$cur" ;;
  esac
}

# ---------------------------------------------------------------- 检查（只看不改）
do_check() {
  local t pkg have miss ports kind iface ncon="" nauto="" nics nic cidr
  note "== 系统 =="
  note "系统：${OS_SHOWN}"
  note "内核：$(uname -sr 2>/dev/null || echo 查不出来)　架构：$(uname -m 2>/dev/null || echo 查不出来)"
  if [ -z "$OS_FAMILY" ]; then
    note "!! 不认识这个系统：软件源、安装工具、Docker 这几项做不了"
  else
    note "软件包管理：$(pkg_mgr)"
  fi
  note "主机名：$(hostname 2>/dev/null || echo 查不出来)"
  note "时间：$(date '+%Y-%m-%d %H:%M:%S %Z')"
  if [ -n "${QIMEN_NOW:-}" ] && is_uint "${QIMEN_NOW}"; then
    t=$(($(date +%s) - QIMEN_NOW))
    [ "$t" -ge 0 ] || t=$((0 - t))
    if [ "$t" -gt 30 ]; then note "!! 和你这台电脑的时间差了 ${t} 秒（装集群之前最好先对时）"; fi
  fi

  note ""
  note "== 资源 =="
  if t=$(mem_line); then note "$t"; else note "内存：查不出来（读不了 /proc/meminfo）"; fi
  if t=$(load_line); then note "$t"; fi
  if t=$(disk_usage_lines); then
    note "磁盘用量："
    printf '%s\n' "$t" | sed 's/^/  /'
  else
    note "磁盘用量：查不出来（df 执行不了）"
  fi
  note "需要重启吗：$(reboot_reason)"

  if [ -n "$OS_FAMILY" ]; then
    note ""
    note "== 常用工具 =="
    have=""; miss=""
    if list=$(tools_all) && [ -n "$list" ]; then
      for t in $list; do
        pkg=$(pkg_name "$t")
        if pkg_has "$pkg"; then have="$have $t"; else miss="$miss $t"; fi
      done
      note "已装：${have:- 无}"
      note "没装：${miss:- 无}"
    else
      note "参数里没有选工具组、也没有填工具"
    fi
  fi

  note ""
  note "== 能不能上网 =="
  if is_offline; then
    if iso_repo_ready && [ -n "$(disk_source_of "$ISO_MOUNT")" ]; then
      note "按不能上网来装软件：只用离线软件源（$(disk_source_of "$ISO_MOUNT") 挂在 ${ISO_MOUNT}）。要改回用网上的源，点「撤掉离线软件源」"
    elif iso_repo_ready; then
      note "!! 离线软件源配过，但光盘现在没有挂着：重新点一次「配置离线软件源」"
    else
      note "参数里勾了「这台服务器不能上网」"
      note "!! 还没有离线软件源：点「配置离线软件源」（用系统安装光盘的 ISO）"
    fi
  else
    note "按能上网来装软件（不能上网的话，点「配置离线软件源」）"
  fi

  note ""
  note "== Docker =="
  if command -v docker >/dev/null 2>&1; then
    note "Docker：$(docker version --format '{{.Server.Version}}' 2>/dev/null || echo '装了，但服务没在运行')"
    note "Compose 插件：$(docker compose version --short 2>/dev/null || echo 没装)"
    t=$(docker info --format '{{.DockerRootDir}}' 2>/dev/null || echo "")
    if [ -n "$t" ]; then note "数据目录：${t}"; fi
    if [ -s "$DAEMON_JSON" ]; then
      note "/etc/docker/daemon.json："
      sed 's/^/  /' "$DAEMON_JSON" | head -n 20
    else
      note "/etc/docker/daemon.json：没有（用的是 Docker 默认设置）"
    fi
  else
    note "没装"
  fi

  note ""
  note "== 开发环境 =="
  if command -v java >/dev/null 2>&1; then note "Java：$(java -version 2>&1 | head -n 1)"; else note "Java：没装"; fi
  if command -v mvn >/dev/null 2>&1; then
    dev=$(mvn -v 2>/dev/null) || dev=""
    note "Maven：$(printf '%s\n' "$dev" | head -n 1)"
  else
    note "Maven：没装"
  fi
  if command -v python3 >/dev/null 2>&1; then note "Python：$(python3 --version 2>&1 | head -n 1)"; else note "Python：没装"; fi

  note ""
  note "== Nginx =="
  if command -v nginx >/dev/null 2>&1; then
    note "$(nginx -v 2>&1 | head -n 1)"
    if systemctl is-active -q nginx 2>/dev/null; then note "在运行（系统里装的；要用「Nginx 网站 / 反向代理」部署包时，它占着的 80 / 443 要先让出来）"; else note "没在运行"; fi
  else
    note "没装"
  fi

  note ""
  note "== 防火墙 =="
  kind=$(fw_kind)
  case "$kind" in
    firewalld)
      note "firewalld 在运行，已放行的端口：$(firewall-cmd --list-ports 2>/dev/null || echo 查不出来)　服务：$(firewall-cmd --list-services 2>/dev/null || echo 查不出来)"
      from=$(firewall-cmd --permanent --list-rich-rules 2>/dev/null || echo "")
      if [ -n "$from" ]; then
        note "限来源的规则（$(printf '%s\n' "$from" | grep -c . ) 条）："
        printf '%s\n' "$from" | sed 's/^/  /' | head -n 20
      fi
      ;;
    ufw) note "ufw 在运行"; ufw status 2>/dev/null | sed -n '4,40p' ;;
    none) note "没在运行（firewalld 和 ufw 都没开）" ;;
  esac
  if command -v getenforce >/dev/null 2>&1; then note "SELinux：$(getenforce 2>/dev/null || echo 查不出来)"; fi

  note ""
  note "== SSH =="
  if ports=$(sshd_ports); then note "SSH 端口：${ports}"; else note "!! 查不出 SSH 端口（sshd -T 执行不了）"; fi
  if [ -n "${QIMEN_NODE_SSH_PORT:-}" ]; then note "Qimen 是从端口 ${QIMEN_NODE_SSH_PORT} 连进来的"; fi
  note "密码登录：$(ssh_pwauth_of "$SSHD_CONFIG" | sed 's/^yes$/允许/;s/^no$/不允许（只能用私钥）/' | grep . || echo 查不出来)"

  note ""
  note "== 系统设置（Qimen 写过的那几项） =="
  # 两处都有一行表头：要看表头之外还有没有
  if swapon -s 2>/dev/null | awk 'NR > 1' | grep -q . || { [ -r "$R/proc/swaps" ] && awk 'NR > 1' "$R/proc/swaps" | grep -q .; }; then
    note "swap：已启用"
    swapon -s 2>/dev/null | sed -n '2,10p' | sed 's/^/  /' || true
  else
    note "swap：没有"
  fi
  if [ -f "$R/etc/security/limits.d/99-qimen.conf" ]; then
    note "资源上限（/etc/security/limits.d/99-qimen.conf）："
    grep -v '^#' "$R/etc/security/limits.d/99-qimen.conf" | grep . | sed 's/^/  /'
  fi
  if [ -f "$R/etc/sysctl.d/99-qimen-extra.conf" ]; then
    note "自定义内核参数（/etc/sysctl.d/99-qimen-extra.conf）：$(grep -vc '^#\|^$' "$R/etc/sysctl.d/99-qimen-extra.conf" 2>/dev/null || echo 0) 条"
  fi
  if [ -f "$R/etc/ssh/sshd_config.d/10-qimen.conf" ]; then
    note "SSH 选项（/etc/ssh/sshd_config.d/10-qimen.conf）："
    grep -v '^#' "$R/etc/ssh/sshd_config.d/10-qimen.conf" | grep . | sed 's/^/  /'
  fi
  if grep -q '^# >>> qimen ssh' "$SSHD_CONFIG" 2>/dev/null; then
    note "SSH 选项（主配置 /etc/ssh/sshd_config 里 Qimen 写的那一段）："
    awk '/^# >>> qimen ssh/ { on = 1; next } /^# <<< qimen ssh/ { on = 0 } on && !/^#/ { print "  " $0 }' "$SSHD_CONFIG"
  fi
  if [ -f "$R/etc/hosts" ] && grep -q '# >>> qimen hosts' "$R/etc/hosts"; then
    note "自定义 hosts（/etc/hosts 里的 qimen 段）："
    awk '/^# >>> qimen hosts/ { on = 1; next } /^# <<< qimen hosts/ { on = 0 } on' "$R/etc/hosts" | sed 's/^/  /'
  fi
  if [ -d "$R/etc/nginx/qimen-certs" ] && [ -n "$(ls -A "$R/etc/nginx/qimen-certs" 2>/dev/null)" ]; then
    note "Nginx 站点证书：$(ls "$R/etc/nginx/qimen-certs" 2>/dev/null | tr '\n' ' ')"
  fi
  if t=$(thp_text); then
    if [ -e "$THP_UNIT" ]; then note "透明大页（THP）：${t}（开机自动关闭：qimen-thp-off.service）"; else note "透明大页（THP）：${t}"; fi
  fi

  note ""
  note "== 正在监听的端口 =="
  listen_show

  note ""
  note "== 网络 =="
  if iface=$(net_iface) && [ -n "$iface" ]; then
    note "网卡：${iface}　地址：$(net_addr "$iface")　网关：$(net_gw "$iface")"
    note "DNS：$(net_dns | tr '\n' ' ')"
    note "由谁管：$(net_backend 2>/dev/null || echo '认不出来（改固定 IP 做不了）')　现在是：$(net_method "$iface")"
    # 开机会不会自己连上（NetworkManager 管的网卡）
    if command -v nmcli >/dev/null 2>&1 && systemctl is-active -q NetworkManager 2>/dev/null; then
      ncon=$(nmcli -g GENERAL.CONNECTION device show "$iface" 2>/dev/null | head -n 1) || ncon=""
      if [ -n "$ncon" ] && [ "$ncon" != "--" ]; then
        nauto=$(nmcli -g connection.autoconnect connection show "$ncon" 2>/dev/null) || nauto=""
        case "$nauto" in
          no | false) note "!! 开机自动连接：没开——重启后这块网卡不会自己起来（服务器会连不上）。点「固定 IP」会一并打开" ;;
          yes | true) note "开机自动连接：开着" ;;
        esac
      fi
    fi
  else
    note "!! 找不到默认路由所在的网卡"
  fi
  nics=$(ipcert_nics)
  if [ "$(printf '%s\n' "$nics" | grep -c .)" -gt 1 ]; then
    note "这台服务器有好几块网卡（地址）："
    while read -r nic cidr; do
      if ipcert_private "${cidr%%/*}"; then note "  ${nic}　${cidr}（内网）"; else note "  ${nic}　${cidr}（公网）"; fi
    done <<EOF_NICS
$nics
EOF_NICS
  fi
  if [ -s "$R/etc/qimen/ip-cert/server.crt" ] && command -v openssl >/dev/null 2>&1; then
    note "IP 证书：$(openssl x509 -in "$R/etc/qimen/ip-cert/server.crt" -noout -enddate 2>/dev/null | sed 's/notAfter=/到期 /')（/etc/qimen/ip-cert）"
  fi
  if [ -e "$STATE/ip-pending" ]; then
    if systemctl is-active -q qimen-ip-rollback.timer 2>/dev/null; then
      note "!! 有一次改 IP 还在等「确认新地址可用」，不确认会自动改回去"
    else
      note "有一次改 IP 没有确认过，但「自动改回去」的定时器已经不在了（服务器重启过）：现在的设置会一直留着。点一下「确认新地址可用」把它了结"
    fi
  fi
  if [ -e "$STATE/ip-rolled-back" ]; then note "!! 上一次改 IP 因为没有确认，已经在 $(cat "$STATE/ip-rolled-back") 自动改回了原来的设置"; fi
}

# ---------------------------------------------------------------- 系统状态（只看不改）
do_status() {
  local port=${STATUS_PORT:-} t
  if [ -n "$port" ] && ! is_port "$port"; then die "「单独看某个端口」要填 1～65535 的数字（现在是「${port}」）。没有动"; fi
  note "== 系统 =="
  note "主机名：$(hostname 2>/dev/null || echo 查不出来)　系统：${OS_SHOWN}"
  note "内核：$(uname -sr 2>/dev/null || echo 查不出来)　架构：$(uname -m 2>/dev/null || echo 查不出来)"
  if t=$(uptime_text); then note "$t"; fi
  if t=$(load_line); then note "$t"; fi
  if [ -r "$R/proc/stat" ]; then note "CPU 使用率：$(cpu_usage_text)"; fi
  if t=$(mem_line); then note "$t"; else note "内存：查不出来（读不了 /proc/meminfo）"; fi
  if t=$(thp_text); then note "透明大页（THP）：${t}"; fi
  note "需要重启吗：$(reboot_reason)"

  note ""
  note "== 磁盘 =="
  if t=$(disk_usage_lines); then printf '%s\n' "$t" | sed 's/^/  /'; else note "查不出来（df 执行不了）"; fi

  note ""
  note "== 占空间最大的目录（/ 下一层，要算一会儿） =="
  # 用 awk 取前 12 行：写成 | head 的话，sort 可能因为管道断开（SIGPIPE）让整条管道算失败，结果被当成空
  t=$(du -xk -d 1 / 2>/dev/null | sort -rn | awk 'NR <= 12') || t=""
  if [ -n "$t" ]; then
    printf '%s\n' "$t" | awk '{ kb = $1 + 0; if (kb >= 1048576) printf "  %.1fG\t%s\n", kb / 1048576, $2; else if (kb >= 1024) printf "  %dM\t%s\n", kb / 1024, $2; else printf "  %dK\t%s\n", kb, $2 }'
  else
    note "查不出来（du 执行不了或者没有权限）"
  fi

  note ""
  if [ -n "$port" ]; then
    note "== 端口 ${port} 是谁占着 =="
    if ! port_holder "$port"; then note "查不出来（ss 执行不了）"; fi
  else
    note "== 正在监听的端口 =="
    listen_show
    note "（要看某个端口是谁占着：在「单独看某个端口」里填端口号再执行）"
  fi
}

# ---------------------------------------------------------------- 软件源
# 只改认识的那几种系统自带的源文件；改之前备份，改完当场刷新一遍索引，刷不动就全部改回去。
MIRROR_HOSTS='mirrors\.aliyun\.com|mirrors\.cloud\.aliyuncs\.com|mirrors\.tuna\.tsinghua\.edu\.cn|mirrors\.ustc\.edu\.cn'
do_repo() {
  need_family
  local m=${REPO_MIRROR:-keep} host files="" f exprs path bk changed="" tmp major
  if is_offline && [ "$m" != keep ]; then
    note "参数里勾了「这台服务器不能上网」：国内镜像也连不上，软件源没有改（离线请用「配置离线软件源」）"
    return 0
  fi
  case "$m" in
    keep) note "软件源：参数里选的是 keep（不改），没有动"; return 0 ;;
    aliyun) host=mirrors.aliyun.com ;;
    tsinghua) host=mirrors.tuna.tsinghua.edu.cn ;;
    ustc) host=mirrors.ustc.edu.cn ;;
    *) die "软件源只认 keep / aliyun / tsinghua / ustc（现在是「${m}」）" ;;
  esac
  major=${VERSION_ID%%.*}
  case "$ID" in
    ubuntu)
      files="$R/etc/apt/sources.list $R/etc/apt/sources.list.d/ubuntu.sources"
      exprs="s#(https?)://([a-z0-9-]+\\.)?(archive|security)\\.ubuntu\\.com/ubuntu#\\1://$host/ubuntu#g;s#(https?)://ports\\.ubuntu\\.com/ubuntu-ports#\\1://$host/ubuntu-ports#g;s#(https?)://($MIRROR_HOSTS)/(ubuntu-ports|ubuntu)#\\1://$host/\\3#g"
      ;;
    debian)
      files="$R/etc/apt/sources.list $R/etc/apt/sources.list.d/debian.sources"
      exprs="s#(https?)://deb\\.debian\\.org/(debian-security|debian)#\\1://$host/\\2#g;s#(https?)://security\\.debian\\.org/debian-security#\\1://$host/debian-security#g;s#(https?)://security\\.debian\\.org/?([[:space:]])#\\1://$host/debian-security\\2#g;s#(https?)://($MIRROR_HOSTS)/(debian-security|debian)#\\1://$host/\\3#g"
      ;;
    centos)
      case "${NAME:-} ${PRETTY_NAME:-}" in *Stream*) die "CentOS Stream 的软件源这里不会配，没有动" ;; esac
      case "$major" in
        7)
          files="$R/etc/yum.repos.d/CentOS-Base.repo"
          path=centos-vault/7.9.2009
          exprs="s|^mirrorlist=|#mirrorlist=|;s|^#[[:space:]]*baseurl=http://mirror\\.centos\\.org/centos/\\\$releasever|baseurl=https://$host/$path|;s#^baseurl=https?://($MIRROR_HOSTS)/$path#baseurl=https://$host/$path#"
          ;;
        8)
          files="$R/etc/yum.repos.d/CentOS-Linux-BaseOS.repo $R/etc/yum.repos.d/CentOS-Linux-AppStream.repo $R/etc/yum.repos.d/CentOS-Linux-Extras.repo"
          path=centos-vault/8.5.2111
          exprs="s|^mirrorlist=|#mirrorlist=|;s|^#[[:space:]]*baseurl=http://mirror\\.centos\\.org/\\\$contentdir/\\\$releasever|baseurl=https://$host/$path|;s#^baseurl=https?://($MIRROR_HOSTS)/$path#baseurl=https://$host/$path#"
          ;;
        *) die "CentOS ${VERSION_ID} 的软件源这里不会配，没有动" ;;
      esac
      note "提示：CentOS ${major} 已经停止维护，用的是镜像站上的存档（${path}），不会再有安全更新"
      ;;
    rocky)
      case "$m" in
        aliyun) path=rockylinux ;;
        ustc) path=rocky ;;
        *) die "这个镜像站没有 Rocky Linux，请在参数里换成 aliyun 或 ustc。没有动" ;;
      esac
      for f in "$R"/etc/yum.repos.d/[Rr]ocky*.repo; do
        if [ -f "$f" ]; then files="$files $f"; fi
      done
      exprs="s|^mirrorlist=|#mirrorlist=|;s|^#[[:space:]]*baseurl=http://dl\\.rockylinux\\.org/\\\$contentdir|baseurl=https://$host/$path|;s#^baseurl=https?://($MIRROR_HOSTS)/(rockylinux|rocky)#baseurl=https://$host/$path#"
      ;;
    almalinux)
      for f in "$R"/etc/yum.repos.d/almalinux*.repo; do
        if [ -f "$f" ]; then files="$files $f"; fi
      done
      exprs="s|^mirrorlist=|#mirrorlist=|;s|^#[[:space:]]*baseurl=https?://repo\\.almalinux\\.org/almalinux|baseurl=https://$host/almalinux|;s#^baseurl=https?://($MIRROR_HOSTS)/almalinux#baseurl=https://$host/almalinux#"
      ;;
    *) die "${OS_SHOWN} 的软件源这里不会配（只会 Ubuntu、Debian、CentOS 7 / 8、Rocky Linux、AlmaLinux），没有动" ;;
  esac

  state_dir
  bk=$STATE/repo-backup/$(stamp)
  for f in $files; do
    [ -f "$f" ] || continue
    tmp="$f.qimen-new"
    sed -E "$exprs" "$f" >"$tmp"
    if cmp -s "$f" "$tmp"; then
      rm -f "$tmp"
      continue
    fi
    mkdir -p "$bk"
    cp -p "$f" "$bk/$(basename "$f")"
    cat "$tmp" >"$f"
    rm -f "$tmp"
    changed="$changed $f"
  done
  if [ -z "$changed" ]; then
    note "软件源：没有要改的（已经是 ${host}，或者源文件不是系统自带的写法）"
    return 0
  fi
  note "已把软件源换成 ${host}：${changed# }"
  note "原来的备份在 ${bk}"
  if pkg_refresh; then
    note "新的源可以用"
  else
    for f in $changed; do cat "$bk/$(basename "$f")" >"$f"; done
    pkg_refresh >/dev/null 2>&1 || true
    die "新的软件源用不了（刷新索引失败），已经改回原来的"
  fi
}

# ---------------------------------------------------------------- 常用工具
# 预设的工具组；可以和参数里自定义的 TOOLS 一起用（重复的只装一次）
tools_preset_list() {
  case "$1" in
    basic) echo "curl wget vim tar unzip zip rsync" ;;
    troubleshoot) echo "htop lsof tcpdump netcat telnet traceroute dnsutils" ;;
    dev) echo "git gcc g++ make autoconf automake libtool pkg-config file patch" ;;
    ops) echo "tmux screen jq ncdu iotop sysstat rsyslog" ;;
    *) return 1 ;;
  esac
}
# 预设 + 自定义，去重，每行一个工具名
tools_all() {
  local p t list=""
  for p in ${TOOLS_PRESETS:-}; do
    t=$(tools_preset_list "$p") || die "不认识的工具组「${p}」（可用：basic、troubleshoot、dev、ops）"
    list="$list
$t"
  done
  if [ -n "${TOOLS:-}" ]; then
    list="$list
$(printf '%s\n' $TOOLS)"
  fi
  # 不引号：让每行的空格也拆开，预设和自定义之间才比得出重复
  printf '%s\n' $list | awk 'NF && !seen[$0]++'
}
do_tools() {
  need_family
  local t pkg added="" had="" bad="" epel_tried=0 list
  list=$(tools_all)
  [ -n "$list" ] || die "没有选工具组、也没有填要装的工具。什么都没有做"
  for t in $list; do
    case "$t" in [A-Za-z0-9]*) ;; *) die "工具名「${t}」不对" ;; esac
    case "$t" in *[!A-Za-z0-9+._-]*) die "工具名「${t}」不对" ;; esac
  done
  # 要的都已经有了：不用去碰软件源（不能上网的服务器上，软件可能是用离线包装好的）
  local miss=0
  for t in $list; do
    if ! pkg_has "$(pkg_name "$t")"; then miss=1; fi
  done
  if [ "$miss" = 0 ]; then
    note "本来就有： $(echo $list)"
    note "这次装上： 无"
    return 0
  fi
  pkg_refresh || die "$(pkg_why)"
  for t in $list; do
    pkg=$(pkg_name "$t")
    if pkg_has "$pkg"; then
      had="$had $t"
      continue
    fi
    if pkg_install "$pkg" >/dev/null 2>&1; then
      added="$added $t"
      continue
    fi
    # htop 这类在 CentOS / Rocky 上要先有 EPEL 源
    if [ "$OS_FAMILY" = rhel ] && [ "$epel_tried" = 0 ] && [ "${EPEL:-true}" = true ]; then
      epel_tried=1
      if ! pkg_has epel-release && pkg_install epel-release >/dev/null 2>&1; then note "已加上 EPEL 源（htop 这类工具在里面）"; fi
    fi
    if pkg_install "$pkg" >/dev/null 2>&1; then added="$added $t"; else bad="$bad $t"; fi
  done
  note "本来就有：${had:- 无}"
  note "这次装上：${added:- 无}"
  if [ -n "$bad" ] && is_offline; then die "没装上：${bad# }——离线软件源（系统光盘）里没有。其余的都处理好了。要装它：把它的安装包打成一个包，用「安装离线软件包」；不需要的话，下次点这条命令时把它从「常用工具」里去掉"; fi
  if [ -n "$bad" ]; then
    if [ "$OS_FAMILY" = rhel ]; then
      die "没装上：${bad# }（软件源里没有这个名字，或者下载失败）。htop / tcpdump / iftop 这类在 EPEL 里：先点「配置 EPEL 源」再试"
    fi
    die "没装上：${bad# }（软件源里没有这个名字，或者下载失败）"
  fi
}

# ---------------------------------------------------------------- 防火墙 / SELinux：停止、禁用
# 「停止」= 这次开机先关掉，重启后按开机设置恢复（firewalld 能这样；ufw 关掉就是关掉）。
# 「禁用」= 关掉并让它开机不再启动。两个都会让所有端口对外敞开 / 少了强制访问控制，命令上都标了危险。
do_fw_stop() {
  case "$(fw_kind)" in
    none) note "没有在运行的 firewalld / ufw：防火墙现在就没开着"; return 0 ;;
    firewalld)
      systemctl stop firewalld >/dev/null 2>&1 || die "停止 firewalld 失败（systemctl stop firewalld）"
      [ "$(fw_kind)" = firewalld ] && die "firewalld 还在运行，没有停下来"
      note "firewalld 已停止：这次开机期间所有端口都不再拦。重启后还会按开机设置启动；要永久关掉点「禁用防火墙」"
      ;;
    ufw)
      ufw disable >/dev/null 2>&1 || die "关掉 ufw 失败（ufw disable）"
      note "ufw 已关闭。ufw 没有「只停这一次」：关掉后重启也不会自己打开，要重新打开点「打开防火墙」"
      ;;
  esac
}
do_fw_disable() {
  local k
  k=$(fw_kind)
  case "$k" in
    firewalld)
      systemctl disable --now firewalld >/dev/null 2>&1 || die "关掉 firewalld 失败（systemctl disable --now firewalld）"
      note "firewalld 已停止并设为开机不启动"
      ;;
    ufw)
      ufw disable >/dev/null 2>&1 || die "关掉 ufw 失败（ufw disable）"
      note "ufw 已关闭（会一直关着，直到再点「打开防火墙」）"
      ;;
    *)
      if command -v firewall-cmd >/dev/null 2>&1; then
        systemctl disable firewalld >/dev/null 2>&1 || true
        note "firewalld 现在没在运行，已设成开机不启动"
      else
        note "这台服务器上没有装 firewalld / ufw，也没有在运行的防火墙，不用改"
      fi
      ;;
  esac
}
do_selinux_stop() {
  command -v getenforce >/dev/null 2>&1 || die "这台服务器没有 SELinux（系统没装，或者内核参数把它关掉了）"
  local now
  now=$(getenforce 2>/dev/null || echo "")
  case "$now" in
    Enforcing)
      setenforce 0 >/dev/null 2>&1 || die "切到宽容模式失败（setenforce 0）：可能是内核参数把 SELinux 锁在 enforcing，或者权限不够"
      [ "$(getenforce 2>/dev/null)" = Permissive ] || die "setenforce 0 之后状态还是 $(getenforce 2>/dev/null)，没有生效"
      note "SELinux 已切到宽容模式（只记日志、不再拦）：这次开机期间有效，重启后按 /etc/selinux/config 的设置恢复"
      ;;
    Permissive) note "SELinux 已经是宽容模式（不拦），不用再改" ;;
    Disabled | "") note "SELinux 现在是关着的（${now:-查不出来}），不用再改" ;;
    *) die "认不出 SELinux 现在的状态：${now}" ;;
  esac
}
do_selinux_disable() {
  local f=$R/etc/selinux/config now
  [ -f "$f" ] || die "找不到 ${f}：这台系统不是用 SELinux 的（如 Ubuntu / Alpine），没有可禁用的"
  now=$(getenforce 2>/dev/null || echo "")
  if grep -q '^SELINUX=disabled' "$f"; then
    note "SELinux 已经是禁用的（当前 ${now:-查不出来}），重启后也不会开"
    return 0
  fi
  cp -p "$f" "$f.qimen-prev" || die "备份 ${f} 失败（部署目录未改动）"
  if grep -q '^SELINUX=' "$f.qimen-prev"; then
    # 只换 SELINUX= 这一行；SELINUXTYPE= 别的行一个字不动。不用 sed -i（老版本和 macOS 不一样）
    sed 's/^SELINUX=.*/SELINUX=disabled/' "$f.qimen-prev" >"$f" || die "写 ${f} 失败"
  else
    { cat "$f.qimen-prev"; echo "SELINUX=disabled"; } >"$f" || die "写 ${f} 失败"
  fi
  if [ "$now" = Enforcing ]; then
    # 这次开机也先别让它拦（真正的关闭要重启）
    setenforce 0 >/dev/null 2>&1 || note "配置已改成禁用，但这次开机切到宽容模式失败：重启后才会彻底关闭"
  fi
  note "SELinux 已设为禁用：${f} 里改成了 SELINUX=disabled（原来的备份在 ${f}.qimen-prev）。这次开机先切到了宽容模式，重启后彻底关闭"
}

# ---------------------------------------------------------------- 软件：EPEL 源
# CentOS / RHEL / Rocky / AlmaLinux 的扩展源。htop、iftop、tcpdump 这一类工具不在系统自带的源里，在 EPEL 里。
# 先试装官方的 epel-release；系统源里没有（CentOS 8 已经停更，部分镜像把 extras 撤了）就写一份镜像站的 EPEL 源。
do_epel() {
  need_family
  if [ "$OS_FAMILY" = debian ]; then die "EPEL 是 RedHat 系的扩展源；Debian / Ubuntu 不需要它（要的软件直接用 apt 装）"; fi
  case "${ID:-}" in
    centos | rhel | rocky | almalinux) ;;
    *) die "EPEL 只覆盖 CentOS / RHEL / Rocky / AlmaLinux（这台是 ${OS_SHOWN}）。${OS_SHOWN} 上要装工具请用它自己的软件源，或者用「安装离线软件包」" ;;
  esac
  if is_offline; then
    die "这台服务器不能上网：EPEL 要从网上下。可以①先在能上网的机器上把 epel-release 和要装的包的 rpm 下载好，用「安装离线软件包」装；或者②先配好「离线软件源」（系统安装光盘里通常没有 EPEL 的包）"
  fi
  local d=$R/etc/yum.repos.d f=$R/etc/yum.repos.d/qimen-epel.repo x have="" major mirror
  mirror=${EPEL_MIRROR:-https://mirrors.aliyun.com/epel}
  mirror=${mirror%/}
  # 已经有了（epel-release 装的，或者以前配过的）：不动它
  for x in "$d"/*epel*.repo; do
    if [ -e "$x" ]; then have="$have $(basename "$x")"; fi
  done
  if [ -n "$have" ]; then
    note "这台服务器已经有 EPEL 源了：${have# }"
    return 0
  fi
  # 先试官方那个小包：它会把源文件和公钥一起装好
  if pkg_install epel-release >/dev/null 2>&1; then
    for x in "$d"/*epel*.repo; do
      if [ -e "$x" ]; then have="$have $(basename "$x")"; fi
    done
  fi
  if [ -n "$have" ]; then
    pkg_refresh >/dev/null 2>&1 || note "epel-release 装好了，但刷新索引失败：检查一下这台服务器能不能上网"
    note "已装上 epel-release，EPEL 源配好了（${have# }）"
    return 0
  fi
  # 系统源里没有：自己写一份
  major=${VERSION_ID%%.*}
  case "$major" in
    7 | 8 | 9) ;;
    *) die "认不出系统大版本（VERSION_ID=${VERSION_ID:-空}）：EPEL 只有 7 / 8 / 9 三个版本，请在参数里确认，或者手工配置" ;;
  esac
  case "$mirror" in
    http://* | https://*) ;;
    *) die "「EPEL 镜像」要写成 http(s):// 开头的地址（现在是「${mirror}」）" ;;
  esac
  if command -v curl >/dev/null 2>&1; then
    curl -fsS -m 15 -o /dev/null "$mirror/$major/Everything/x86_64/repodata/repomd.xml" >/dev/null 2>&1 ||
      die "连不上 EPEL 镜像 ${mirror}（试的是 ${major} 的仓库）。这台服务器能上网吗？也可以在参数里把「EPEL 镜像」换成别的，比如 https://mirrors.tuna.tsinghua.edu.cn/epel"
  fi
  mkdir -p "$d"
  cat >"$f" <<EOF_EPEL
# 由 Qimen 的「配置 EPEL 源」写入。要改镜像就改 baseurl，或者在部署参数里改「EPEL 镜像」再执行一次
[qimen-epel]
name=EPEL $major (Qimen)
baseurl=$mirror/$major/Everything/\$basearch
enabled=1
# 没有装 EPEL 的签名公钥，所以不校验签名。要校验：rpm --import https://mirrors.aliyun.com/epel/RPM-GPG-KEY-EPEL-${major}，再把这里改成 1
gpgcheck=0
skip_if_unavailable=1
EOF_EPEL
  if pkg_refresh >/dev/null 2>&1; then
    note "EPEL 源已配置好（${mirror}/${major}），索引也刷新了。现在可以装 htop 这类工具了"
  else
    note "EPEL 源已写到 ${f}，但刷新索引失败：检查一下这台服务器能不能上网（或者换个「EPEL 镜像」再执行一次）"
  fi
}

# ---------------------------------------------------------------- Docker
do_docker() {
  need_family
  local had=0 now compose_url=${COMPOSE_STANDALONE_URL:-} u
  DOCKER_REPO=${DOCKER_REPO:-https://mirrors.aliyun.com/docker-ce}
  REGISTRY_MIRROR=${REGISTRY_MIRROR:-}
  if command -v docker >/dev/null 2>&1; then
    had=1
    note "Docker 已经装了，不重装"
  elif [ -n "${DOCKER_PKG:-}" ]; then
    install_docker_static "$STATE/upload/$DOCKER_PKG"
  elif is_offline; then
    die "这台服务器不能上网，装 Docker 要用离线安装包：有网的时候把官方的静态包（docker-<版本>.tgz）下载好，然后再点一次「安装 Docker」，在弹出的框里的「Docker 离线安装包」选上它。没有动"
  else
    note "安装 Docker（源：${DOCKER_REPO}）…"
    install_docker || die "Docker 没装上。这台服务器不能上网的话：再点一次「安装 Docker」，在弹出的框里选好「Docker 离线安装包」（官方的 docker-<版本>.tgz）"
  fi
  # 数据目录：已经装过 Docker 的机器上改它 = 现有镜像和容器「看不见」了（数据还在旧目录），只在新装的机器上设
  DAEMON_DATA_ROOT=""
  if [ -n "${DOCKER_DATA_ROOT:-}" ]; then
    if [ "$had" = 1 ]; then
      now=$(docker info --format '{{.DockerRootDir}}' 2>/dev/null || echo /var/lib/docker)
      if [ "${now%/}" != "${DOCKER_DATA_ROOT%/}" ]; then
        note "!! 这台服务器原来就装过 Docker，数据目录现在是 ${now}；没有改成 ${DOCKER_DATA_ROOT}（直接改的话现有镜像和容器会「消失」，数据还留在旧目录里）。要换目录请先停 Docker、把数据搬过去，再自己改 daemon.json"
      else
        DAEMON_DATA_ROOT=$DOCKER_DATA_ROOT
      fi
    else
      DAEMON_DATA_ROOT=$DOCKER_DATA_ROOT
    fi
  fi
  write_daemon_json
  ensure_docker_running
  note "Docker：$(docker version --format '{{.Server.Version}}' 2>/dev/null || echo 装了，但服务没在运行)"
  if ! docker compose version >/dev/null 2>&1; then
    if [ -n "${COMPOSE_BIN:-}" ]; then
      install_compose_file "$STATE/upload/$COMPOSE_BIN"
    elif is_offline; then
      :
    elif pkg_install docker-compose-plugin >/dev/null 2>&1; then :; else note "!! Compose 插件没装上（Qimen 的集群部署要用它）"; fi
  fi
  if ! docker compose version >/dev/null 2>&1; then
    # 装不上的时候（源里没有包）：把官方独立二进制放进 Docker 找插件的目录，`docker compose` 一样能用
    if [ -n "${COMPOSE_BIN:-}" ]; then
      note "!! Compose 的文件放好了，但 docker compose 还是用不了（文件不对，或者架构和这台服务器不一样？）"
    elif is_offline; then
      note "!! Compose 用不了（Qimen 的集群部署要用它）。这台服务器不能上网：有网的时候下载 docker-compose-linux-<架构> 这个文件，然后再点一次「安装 Docker」，在弹出的框里的「Compose 离线文件」选上它"
    elif [ -z "$compose_url" ]; then
      note "!! Compose 用不了。可以在参数里填「Compose 独立版下载地址」，或者自己装 docker-compose-plugin"
    else
      case "$compose_url" in
        https://* | http://*) ;;
        *) die "「Compose 独立版下载地址」要是 http(s) 开头的网址：${compose_url}" ;;
      esac
      u=$R/usr/local/lib/docker/cli-plugins
      mkdir -p "$u"
      note "下载 Compose 独立版（${compose_url}）…"
      if curl -fsSL --connect-timeout 20 --max-time 300 -o "$u/docker-compose.qimen-new" "$compose_url"; then
        chmod 755 "$u/docker-compose.qimen-new"
        mv -f "$u/docker-compose.qimen-new" "$u/docker-compose"
        note "已放到 $u/docker-compose（docker compose 就能用了）"
      else
        rm -f "$u/docker-compose.qimen-new"
        note "!! Compose 独立版没下载下来（这台服务器上不了这个地址？）。可以离线下载后自己放到 $u/docker-compose"
      fi
    fi
  fi
  if docker compose version >/dev/null 2>&1; then note "Compose 插件：$(docker compose version --short 2>/dev/null || echo 可用)"; fi
  if [ -n "${DOCKER_GROUP_USER:-}" ]; then
    u=$DOCKER_GROUP_USER
    case "$u" in '' | [!a-z_]* | *[!a-z0-9_-]*) die "「加入 docker 组的用户」写法不对：${u}" ;; esac
    id "$u" >/dev/null 2>&1 || die "这台服务器上没有用户 ${u}，没有往 docker 组里加"
    if id -nG "$u" 2>/dev/null | tr ' ' '\n' | grep -qx docker; then
      note "用户 ${u} 已经在 docker 组里"
    else
      usermod -aG docker "$u" || die "把 ${u} 加进 docker 组失败"
      note "已把 ${u} 加进 docker 组（重新登录后生效）"
    fi
  fi
}

# ---------------------------------------------------------------- 防火墙
do_fw_open() {
  local kind list from p sp ssh hit closed="" kept=""
  list=$(fw_wanted)
  [ -n "$list" ] || die "没有选要放行的服务、也没有填端口。什么都没有做"
  # 来源先全部看一遍：有一个写错就一条规则都不加
  for from in ${FIREWALL_FROM:-}; do fw_check_from "$from"; done
  kind=$(fw_kind)
  if [ "$kind" = none ]; then
    note "防火墙没在运行（firewalld 和 ufw 都没开），端口本来就是通的，没有动"
    return 0
  fi
  if [ -z "${FIREWALL_FROM:-}" ]; then
    fw_allow "$kind" "$list"
    note "已在 ${kind} 里放行（所有来源）：$(echo "$list" | tr '\n' ' ')"
    return 0
  fi
  for from in $FIREWALL_FROM; do fw_allow_from "$kind" "$from" "$list"; done
  # 这些端口以前要是对所有来源放行过，得收回，否则「只让这些来源访问」是句空话。
  # SSH 用着的端口不收（收了可能把自己关在外面），如实说明
  ssh=$(fw_ssh_ports) || ssh=""
  for p in $list; do
    if ! fw_is_open "$kind" "$p"; then continue; fi
    hit=0
    if [ -z "$ssh" ]; then
      case "$p" in */tcp) hit=1 ;; esac
    else
      for sp in $ssh; do
        if fw_covers "$p" "$sp"; then hit=1; fi
      done
    fi
    if [ "$hit" = 1 ]; then
      kept="$kept $p"
      continue
    fi
    fw_close_open "$kind" "$p" || die "收回 ${p} 原来「对所有来源放行」的规则失败。限来源的规则已经加上，但这个端口现在仍然对所有来源开放"
    closed="$closed $p"
  done
  if [ "$kind" = firewalld ] && [ -n "$closed" ]; then firewall-cmd -q --reload || die "防火墙（firewalld）重新加载失败"; fi
  note "已在 ${kind} 里放行（只让 ${FIREWALL_FROM} 访问）：$(echo "$list" | tr '\n' ' ')"
  if [ -n "$closed" ]; then note "这些端口原来对所有来源开着，已经收回：${closed# }"; fi
  if [ -n "$kept" ]; then
    if [ -n "$ssh" ]; then
      note "!! ${kept# } 是 SSH 在用的端口，原来「对所有来源放行」的规则没有收回（收了可能连不上）；它现在仍然对所有来源开放"
    else
      note "!! 查不出 SSH 用的端口，${kept# } 原来「对所有来源放行」的规则没有收回；它们现在仍然对所有来源开放"
    fi
  fi
}

# 打开防火墙。保护：先把 SSH 现在用的端口放行，再打开；查不出 SSH 端口就不开。
do_fw_enable() {
  need_family
  local kind list ssh p via
  ssh=$(sshd_ports) || die "查不出 SSH 现在用哪个端口（sshd -T 执行不了），不敢开防火墙：开了可能再也连不上"
  list=$(fw_ports "${FIREWALL_PORTS:-}")
  for p in $ssh; do list="$p/tcp
$list"; done
  # Qimen 这次实际连的是哪个端口（经过端口映射时和 sshd 的不一样，那种情况下服务器上看到的还是 sshd 的端口）
  via=${SSH_CONNECTION:-}
  via=${via##* }
  if is_port "$via" && ! has_word "$ssh" "$via"; then list="$via/tcp
$list"; fi

  kind=$(fw_kind)
  if [ "$kind" != none ]; then
    fw_allow "$kind" "$list"
    note "防火墙（${kind}）本来就开着；已放行：$(echo "$list" | tr '\n' ' ')"
    return 0
  fi
  if [ "$OS_FAMILY" = rhel ]; then
    # firewalld 启动时会清掉 Docker 写的转发规则，运行中的容器会断网，要重启 Docker 才恢复
    if command -v docker >/dev/null 2>&1 && [ -n "$(docker ps -q 2>/dev/null)" ]; then
      die "这台服务器上有正在运行的容器。打开 firewalld 会清掉 Docker 的网络规则、容器会断网（要重启 Docker 才恢复）。请先安排好停机时间、停掉容器再来，没有动"
    fi
    if ! command -v firewall-cmd >/dev/null 2>&1; then pkg_install firewalld >/dev/null 2>&1 || die "firewalld 没装上"; fi
    for p in $list; do
      firewall-offline-cmd --add-port="$p" >/dev/null 2>&1 || die "预先放行 ${p} 失败，没有打开防火墙"
    done
    systemctl enable --now firewalld >/dev/null 2>&1 || die "firewalld 启动不了"
    kind=firewalld
  else
    if ! command -v ufw >/dev/null 2>&1; then pkg_install ufw >/dev/null 2>&1 || die "ufw 没装上"; fi
    for p in $list; do
      ufw allow "$(echo "$p" | tr - :)" >/dev/null || die "预先放行 ${p} 失败，没有打开防火墙"
    done
    ufw --force enable >/dev/null || die "ufw 打不开"
    kind=ufw
  fi
  note "防火墙（${kind}）已打开，开机自动启动。放行了：$(echo "$list" | tr '\n' ' ')"
  note "其余端口从外面连不进来了；以后要开别的端口用「防火墙放行端口」"
}

# ---------------------------------------------------------------- SSH 端口
# 分两步，中间由用户自己验证：
#   1. ssh-port-add：多听一个新端口，旧端口照常能用——这一步做坏了也还能从旧端口连
#   2. 用户把 Qimen 里这个连接的端口改成新的，连一次
#   3. ssh-port-drop：只有 Qimen 这次就是从新端口连进来的，才把旧端口关掉
# 改配置都是先在一份副本上改、用 sshd 自己检查过、端口集合和预期的一模一样，才换上去。
ssh_reload() {
  if systemctl is-active -q ssh.socket 2>/dev/null; then
    # 新版 Ubuntu：端口由 systemd 的 socket 听，它是照 sshd_config 生成的
    systemctl daemon-reload && systemctl restart ssh.socket
  elif systemctl is-active -q sshd 2>/dev/null; then
    systemctl reload sshd
  elif systemctl is-active -q ssh 2>/dev/null; then
    systemctl reload ssh
  else
    echo "找不到在运行的 SSH 服务（sshd / ssh）" >&2
    return 1
  fi
}
selinux_allow_ssh_port() {
  local port=$1
  command -v getenforce >/dev/null 2>&1 || return 0
  [ "$(getenforce 2>/dev/null)" = Enforcing ] || return 0
  if ! command -v semanage >/dev/null 2>&1; then
    pkg_install policycoreutils-python-utils >/dev/null 2>&1 || pkg_install policycoreutils-python >/dev/null 2>&1 || die "SELinux 开着，要先允许 sshd 用端口 ${port}，但 semanage 这个工具没有、也没装上。没有动"
  fi
  if semanage port -l 2>/dev/null | awk '$1 == "ssh_port_t"' | tr ',' ' ' | grep -Eq "(^|[[:space:]])$port([[:space:]]|\$)"; then return 0; fi
  semanage port -a -t ssh_port_t -p tcp "$port" 2>/dev/null || semanage port -m -t ssh_port_t -p tcp "$port" || die "SELinux 不让 sshd 用端口 ${port}（semanage 执行失败）。没有动"
  note "已在 SELinux 里允许 sshd 用端口 ${port}"
}
# 把副本换上去（保留原文件的权限和 SELinux 标签，所以用 cat 而不是 mv）
install_sshd_config() { cat "$1" >"$SSHD_CONFIG"; }

do_ssh_port_add() {
  local new=${SSH_PORT:-} cur now want tmp bak p kind i
  is_port "$new" || die "新 SSH 端口要填 1～65535 的数字"
  cur=$(sshd_ports) || die "查不出 SSH 现在用哪个端口（sshd -T 执行不了），没有动"
  kind=$(fw_kind)
  if has_word "$cur" "$new"; then
    if [ "$kind" != none ]; then fw_allow "$kind" "$new/tcp"; fi
    note "SSH 已经在听端口 ${new} 了（现在的端口：${cur}），没有动"
    return 0
  fi
  if listening "$new"; then die "端口 ${new} 已经被别的程序占着，换一个。没有动"; fi
  sshd -t -f "$SSHD_CONFIG" >/dev/null 2>&1 || die "现有的 SSH 配置本身就检查不通过（sshd -t），先修好它。没有动"

  state_dir
  tmp=$STATE/sshd_config.new
  { echo "Port $new"; cat "$SSHD_CONFIG"; } >"$tmp"
  chmod 600 "$tmp"
  # 原来没写 Port（用的是默认的 22）时，一写新端口默认的就没了：把原来在用的补上
  now=$(sshd_ports_of "$tmp") || { rm -f "$tmp"; die "加了新端口之后 SSH 配置检查不通过，没有动"; }
  for p in $cur; do
    if ! has_word "$now" "$p"; then
      { echo "Port $p"; cat "$tmp"; } >"$tmp.2"
      mv -f "$tmp.2" "$tmp"
    fi
  done
  want=$(printf '%s\n' $cur "$new" | sort -n | uniq | tr '\n' ' ')
  want=${want% }
  now=$(sshd_ports_of "$tmp") || now=""
  if [ "$now" != "$want" ] || ! sshd -t -f "$tmp" >/dev/null 2>&1; then
    rm -f "$tmp"
    die "改出来的 SSH 配置和预期的不一样（应该听 ${want}，实际是 ${now:-查不出来}），没有动"
  fi

  # 配置换上去之前先把路铺好：SELinux、防火墙
  selinux_allow_ssh_port "$new"
  if [ "$kind" != none ]; then
    fw_allow "$kind" "$new/tcp"
    note "已在防火墙（${kind}）里放行 ${new}/tcp"
  fi

  bak=$STATE/sshd_config.$(stamp)
  cp -p "$SSHD_CONFIG" "$bak"
  install_sshd_config "$tmp"
  rm -f "$tmp"
  if ! ssh_reload; then
    install_sshd_config "$bak"
    ssh_reload || true
    die "SSH 服务重新加载失败，配置已经改回去"
  fi
  i=0
  while ! listening "$new"; do
    i=$((i + 1))
    if [ "$i" -ge 10 ]; then
      install_sshd_config "$bak"
      ssh_reload || true
      die "等了 10 秒，SSH 还是没有在听端口 ${new}，配置已经改回去"
    fi
    sleep 1
  done
  note "SSH 现在同时听着：${want}（原来的配置备份在 ${bak}）"
  note "接下来：1. 用的是云服务器的话，到云控制台的安全组里放行 ${new}"
  note "　　　　2. 在 Qimen 里把这台服务器的连接端口改成 ${new}，连一次看通不通"
  note "　　　　3. 通了再回来点「关掉旧 SSH 端口」。旧端口现在还能用，不着急"
}

do_ssh_port_drop() {
  local new=${SSH_PORT:-} cur via tmp bak now
  is_port "$new" || die "新 SSH 端口要填 1～65535 的数字"
  cur=$(sshd_ports) || die "查不出 SSH 现在用哪个端口（sshd -T 执行不了），没有动"
  has_word "$cur" "$new" || die "SSH 还没有在听端口 ${new}（现在的端口：${cur}）。先点「SSH 加新端口」。没有动"
  if [ "$cur" = "$new" ]; then
    note "SSH 已经只听端口 ${new} 了，没有要关的"
    return 0
  fi
  # Qimen 这次是从哪个端口进来的：服务器自己看到的（SSH_CONNECTION）最准；走 sudo 时拿不到，退回 Qimen 里填的端口
  via=${SSH_CONNECTION:-}
  via=${via##* }
  is_port "$via" || via=${QIMEN_NODE_SSH_PORT:-}
  if [ "$via" != "$new" ]; then
    die "Qimen 这次还是从端口 ${via:-（查不出来）} 连进来的，不是 ${new}。先在 Qimen 里把这台服务器的连接端口改成 ${new}、确认连得上，再来关旧端口——否则一关就再也连不上了。没有动"
  fi

  state_dir
  tmp=$STATE/sshd_config.new
  # 去掉主配置里所有的 Port 行，只留新端口
  { echo "Port $new"; awk 'tolower($1) != "port"' "$SSHD_CONFIG"; } >"$tmp"
  chmod 600 "$tmp"
  now=$(sshd_ports_of "$tmp") || now=""
  if [ "$now" != "$new" ] || ! sshd -t -f "$tmp" >/dev/null 2>&1; then
    rm -f "$tmp"
    die "改完之后 SSH 应该只听 ${new}，实际是 ${now:-查不出来}：别的配置文件（/etc/ssh/sshd_config.d/ 里）也写了 Port，要手工去掉。没有动"
  fi
  bak=$STATE/sshd_config.$(stamp)
  cp -p "$SSHD_CONFIG" "$bak"
  install_sshd_config "$tmp"
  rm -f "$tmp"
  if ! ssh_reload; then
    install_sshd_config "$bak"
    ssh_reload || true
    die "SSH 服务重新加载失败，配置已经改回去"
  fi
  if ! listening "$new"; then
    install_sshd_config "$bak"
    ssh_reload || true
    die "关掉旧端口之后 SSH 没有在听端口 ${new} 了，配置已经改回去"
  fi
  note "SSH 现在只听端口 ${new}（原来的配置备份在 ${bak}）"
  note "防火墙和云安全组里旧端口的放行规则没有动，不用了可以自己去掉"
}

# ---------------------------------------------------------------- 改密码
do_passwd() {
  local u=${TARGET_USER:-root} pw=${NEW_PASSWORD:-} auth
  case "$u" in '' | [!a-z_]* | *[!a-z0-9_-]*) die "用户名「${u}」不对" ;; esac
  id "$u" >/dev/null 2>&1 || die "这台服务器上没有用户 ${u}。没有动"
  [ "${#pw}" -ge 6 ] || die "新密码至少 6 位。没有动"
  # 密码从标准输入给 chpasswd，不出现在命令行上
  printf '%s:%s\n' "$u" "$pw" | chpasswd || die "改密码失败（密码太简单被系统拒绝了？）"
  note "用户 ${u} 的密码已经改了"
  note "Qimen 里保存的连接密码不会跟着变：这台服务器的连接要是用密码登录这个用户的，记得去连接设置里改成新密码"
  auth=$(sshd -T -f "$SSHD_CONFIG" 2>/dev/null | awk 'tolower($1) == "passwordauthentication" { print $2 }') || auth=""
  if [ "$auth" = no ]; then note "提示：这台服务器的 SSH 不允许密码登录（只能用私钥），新密码只在控制台和 sudo 时用得上"; fi
}

# ---------------------------------------------------------------- 用户管理
# 新建 / 锁定 / 解锁 / 删除用户，sudo 免密。几条不能破的：
#   · root 不能锁、不能删；Qimen 现在登录用的账号（SUDO_USER）不能锁、不能删——会把自己关在外面
#   · 解锁前看 shadow：只有「锁着、后面确实有密码」的才 usermod -U（没设过密码的账号去掉 ! 可能变成空密码）
#   · sudo 免密写 /etc/sudoers.d/90-qimen-<用户>，先过 visudo 检查；别人的文件不碰；/etc/sudoers 没加载 sudoers.d 就不写
SUDOERS_DIR=$R/etc/sudoers.d
sudoers_file() { echo "$SUDOERS_DIR/90-qimen-$1"; }
# /etc/sudoers 里有没有加载 /etc/sudoers.d（默认那行是 #includedir，Ubuntu 是 @includedir）
sudoers_included() {
  [ -r "$R/etc/sudoers" ] && grep -Eq '^[[:space:]]*[#@]?includedir[[:space:]]+/etc/sudoers\.d' "$R/etc/sudoers"
}
sudoers_set() { # $1 = 用户  $2 = on（免密 sudo）| off（去掉 Qimen 设的免密）
  local u=$1 how=$2 f tmp
  f=$(sudoers_file "$u")
  if [ "$how" = on ]; then
    sudoers_included || die "/etc/sudoers 里没有加载 /etc/sudoers.d（includedir），写进去不会生效。没有动"
    command -v visudo >/dev/null 2>&1 || die "这台服务器上没有 visudo（没装 sudo？），不能安全地写 sudo 配置。没有动"
    if [ -e "$f" ] && ! grep -q '^# 由 Qimen' "$f"; then die "${f#"$R"} 已经存在（不是 Qimen 写的），没有动"; fi
    mkdir -p "$SUDOERS_DIR"
    tmp=$f.qimen-new
    {
      echo "# 由 Qimen 的「服务器准备」写入：${u} 不用密码就能 sudo。去掉：点「设置 sudo 免密」选「去掉 Qimen 设的免密」"
      echo "${u} ALL=(ALL) NOPASSWD:ALL"
    } >"$tmp"
    chmod 440 "$tmp"
    if ! visudo -c -f "$tmp" >/dev/null 2>&1; then rm -f "$tmp"; die "visudo 检查没通过（写出来的 sudo 配置有问题），没有动"; fi
    mv -f "$tmp" "$f"
    note "已设置 sudo 免密：${u} 不用密码就能 sudo（${f#"$R"}）"
  else
    if [ -e "$f" ]; then
      if grep -q '^# 由 Qimen' "$f"; then rm -f "$f"; note "已去掉 ${u} 的 sudo 免密（删掉了 ${f#"$R"}）"; else die "${f#"$R"} 不是 Qimen 写的，没有动"; fi
    else
      note "${u} 没有 Qimen 设的 sudo 免密，没有动"
    fi
  fi
}
user_name_ok() { case "${1:-}" in '' | [!a-z_]* | *[!a-z0-9_-]*) return 1 ;; esac; [ "${#1}" -le 32 ]; }
# 新加的账号要是被 sshd 的 AllowUsers / AllowGroups 挡在外面，提醒一句
user_login_hint() {
  local u=$1 out au ag x gs ok=0
  out=$(sshd -T -f "$SSHD_CONFIG" 2>/dev/null) || return 0
  au=$(printf '%s\n' "$out" | awk 'tolower($1) == "allowusers" { $1 = ""; print }' | tr '\n' ' ')
  au=$(echo $au)
  if [ -n "$au" ] && ! has_word "$au" "$u"; then
    note "!! 这台服务器的 SSH 用 AllowUsers 限定了能登录的账号（${au}），里面没有 ${u}：${u} 从 SSH 登不进来。要在「设置 SSH 选项」的自定义选项里把 ${u} 加进 AllowUsers"
  fi
  ag=$(printf '%s\n' "$out" | awk 'tolower($1) == "allowgroups" { $1 = ""; print }' | tr '\n' ' ')
  ag=$(echo $ag)
  if [ -n "$ag" ]; then
    gs=$(id -nG "$u" 2>/dev/null) || gs=""
    for x in $ag; do if has_word "$gs" "$x"; then ok=1; fi; done
    if [ "$ok" != 1 ]; then note "!! 这台服务器的 SSH 用 AllowGroups 限定了能登录的组（${ag}），${u} 不在这些组里：${u} 从 SSH 登不进来"; fi
  fi
}
do_user_add() {
  local u=${NEW_USER:-} pw=${NEW_USER_PASSWORD:-} groups=${NEW_USER_GROUPS:-} nopw=${NEW_USER_NOPASSWD:-false} admin="" g
  user_name_ok "$u" || die "用户名「${u}」不对（小写字母或 _ 开头，只能有字母、数字、_、-，最多 32 个字符）。没有动"
  if id "$u" >/dev/null 2>&1; then die "这台服务器上已经有用户 ${u} 了。没有动（要改它的密码、组、sudo 用别的命令）"; fi
  if [ -n "$pw" ] && [ "${#pw}" -lt 6 ]; then die "登录密码至少 6 位（系统自己的密码策略更严的话以系统为准）。没有动"; fi
  # 勾的组先都确认存在，再建用户（免得建了用户却加不进组）
  for g in $groups; do
    case "$g" in
      sudo)
        # 管理员组：CentOS 系是 wheel，Ubuntu / Debian 是 sudo，哪个存在用哪个
        if getent group wheel >/dev/null 2>&1; then admin=wheel
        elif getent group sudo >/dev/null 2>&1; then admin=sudo
        else die "这台服务器上没有管理员组（wheel / sudo），加不了「管理员组」。没有动"; fi ;;
      docker)
        getent group docker >/dev/null 2>&1 || die "这台服务器上还没有 docker 组（还没装 Docker，或者 Docker 没建这个组）。没有动：先装 Docker，或者不勾「docker 组」" ;;
      *) die "不认识的组「${g}」（只能是 sudo / docker）。没有动" ;;
    esac
  done
  if is_yes "$nopw"; then
    sudoers_included || die "/etc/sudoers 里没有加载 /etc/sudoers.d（includedir），免密 sudo 写了不会生效。没有动"
    command -v visudo >/dev/null 2>&1 || die "这台服务器上没有 visudo（没装 sudo？），不能安全地写 sudo 配置。没有动"
  fi
  # 免密 sudo 的配置先写、先过 visudo：不过就还什么都没动
  if is_yes "$nopw"; then sudoers_set "$u" on; fi
  if ! useradd -m -s /bin/bash "$u"; then
    if is_yes "$nopw"; then rm -f "$(sudoers_file "$u")"; fi
    die "新建用户失败（useradd）。没有动"
  fi
  note "已新建用户 ${u}（主目录 /home/${u}，登录 shell /bin/bash）"
  if [ -n "$pw" ]; then
    printf '%s:%s\n' "$u" "$pw" | chpasswd || die "用户 ${u} 已经建好，但设密码失败（密码太简单被系统拒绝了？）。请点「修改登录密码」重设"
    note "登录密码已经设好"
  else
    note "没有设密码：这个账号现在不能用密码登录。可以用「下发 SSH 公钥」给它放公钥（用私钥登录），或者点「修改登录密码」设一个"
  fi
  for g in $groups; do
    case "$g" in
      sudo)
        usermod -aG "$admin" "$u" || die "用户 ${u} 已经建好，但加不进管理员组 ${admin}"
        note "已加入管理员组 ${admin}（重新登录后生效）" ;;
      docker)
        usermod -aG docker "$u" || die "用户 ${u} 已经建好，但加不进 docker 组"
        note "已加入 docker 组（重新登录后生效）" ;;
    esac
  done
  user_login_hint "$u"
}
do_user_lock() {
  local u=${TARGET_USER:-} me=${SUDO_USER:-}
  user_name_ok "$u" || die "用户名「${u}」不对。没有动"
  id "$u" >/dev/null 2>&1 || die "这台服务器上没有用户 ${u}。没有动"
  [ "$u" != root ] || die "root 不能锁定（锁了可能连控制台都进不去）。没有动"
  if [ -n "$me" ] && [ "$u" = "$me" ]; then die "${u} 是 Qimen 现在登录用的账号，锁定它可能把自己关在外面。没有动"; fi
  usermod -L "$u" || die "锁定用户 ${u} 失败（usermod -L）"
  note "已锁定用户 ${u} 的密码：不能用密码登录、也不能用密码 sudo（用私钥登录的不受影响）"
  note "要恢复请点「解锁用户」"
}
do_user_unlock() {
  local u=${TARGET_USER:-} f rest
  user_name_ok "$u" || die "用户名「${u}」不对。没有动"
  id "$u" >/dev/null 2>&1 || die "这台服务器上没有用户 ${u}。没有动"
  # 只有「锁着、后面确实有密码」的才解锁：usermod -U 会把开头的 ! 去掉，
  # 没设过密码的账号（shadow 里是 ! 或 !!）去掉之后可能变成空密码
  f=$(getent shadow "$u" 2>/dev/null | cut -d: -f2) || f=""
  case "$f" in
    '') die "查不出用户 ${u} 的密码状态（getent shadow 查不到）。没有动" ;;
    '!'*)
      rest=${f#!}
      case "$rest" in
        '' | '!'* | '*'*) die "账号 ${u} 没有设过密码（密码是锁着的，后面没有密码），没有可以解锁的密码。先用「修改登录密码」给它设一个。没有动" ;;
      esac ;;
    *) note "用户 ${u} 现在没有被锁定，没有要解锁的"; return 0 ;;
  esac
  usermod -U "$u" || die "解锁用户 ${u} 失败（usermod -U）"
  note "已解锁用户 ${u} 的密码"
}
do_user_del() {
  local u=${TARGET_USER:-} me=${SUDO_USER:-} rmhome=${DELETE_HOME:-true} out rc=0 f
  user_name_ok "$u" || die "用户名「${u}」不对。没有动"
  id "$u" >/dev/null 2>&1 || die "这台服务器上没有用户 ${u}。没有动"
  [ "$u" != root ] || die "root 不能删除。没有动"
  if [ -n "$me" ] && [ "$u" = "$me" ]; then die "${u} 是 Qimen 现在登录用的账号，删了 Qimen 就再也进不来了。没有动"; fi
  if is_yes "$rmhome"; then out=$(userdel -r "$u" 2>&1) || rc=$?; else out=$(userdel "$u" 2>&1) || rc=$?; fi
  if [ "$rc" != 0 ]; then die "删除用户 ${u} 失败（退出码 ${rc}）：${out:-没有说明}。还有这个账号的程序在运行时先停掉再试"; fi
  f=$(sudoers_file "$u")
  if [ -e "$f" ] && grep -q '^# 由 Qimen' "$f"; then rm -f "$f"; fi
  if is_yes "$rmhome"; then note "已删除用户 ${u}，连同主目录 /home/${u}"; else note "已删除用户 ${u}（主目录 /home/${u} 留着）"; fi
}
do_user_sudo() {
  local u=${TARGET_USER:-} mode=${SUDO_MODE:-nopasswd}
  user_name_ok "$u" || die "用户名「${u}」不对。没有动"
  id "$u" >/dev/null 2>&1 || die "这台服务器上没有用户 ${u}。没有动"
  case "$mode" in
    nopasswd) sudoers_set "$u" on ;;
    off) sudoers_set "$u" off ;;
    *) die "「怎么设」只能是 nopasswd（免密）或 off（去掉），现在是「${mode}」。没有动" ;;
  esac
}

# ---------------------------------------------------------------- 固定 IP
# 保护：动手之前先在服务器上定一个 5 分钟后的「自动改回去」（systemd 定时器），再改地址。
# 改完之后 Qimen 能连上这台服务器、执行了「确认新地址可用」，才把定时器取消；
# 否则到点自动恢复原来的网络配置——地址填错了、网关不通，等 5 分钟就能从原来的地址连回来。
# 只支持两种管网络的方式：netplan（Ubuntu）和 NetworkManager（CentOS 7+ / Rocky / Alma / openEuler / 新版 Debian）。
net_iface() {
  if [ -n "${IFACE:-}" ]; then echo "$IFACE"; return 0; fi
  if [ -n "${QIMEN_FIELD_IFACE:-}" ]; then echo "$QIMEN_FIELD_IFACE"; return 0; fi
  ip -4 route show default 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "dev") { print $(i + 1); exit } }'
}
net_addr() { ip -4 -o addr show dev "$1" scope global 2>/dev/null | awk '{ print $4; exit }'; }
net_gw() { ip -4 route show default dev "$1" 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "via") { print $(i + 1); exit } }'; }
net_dns() {
  local f=$R/etc/resolv.conf
  # systemd-resolved 时 /etc/resolv.conf 里是 127.0.0.53，真正的在这里
  if [ -r "$R/run/systemd/resolve/resolv.conf" ]; then f=$R/run/systemd/resolve/resolv.conf; fi
  awk '$1 == "nameserver" && $2 !~ /^127\./ && $2 !~ /:/ { print $2 }' "$f" 2>/dev/null | head -n 3
}
net_method() {
  if ip -4 -o addr show dev "$1" scope global 2>/dev/null | grep -q dynamic; then echo "自动获取（DHCP）"; else echo "固定地址"; fi
}
net_backend() {
  if command -v netplan >/dev/null 2>&1 && ls "$R"/etc/netplan/*.yaml >/dev/null 2>&1; then
    echo netplan
  elif command -v nmcli >/dev/null 2>&1 && systemctl is-active -q NetworkManager 2>/dev/null; then
    echo NetworkManager
  else
    return 1
  fi
}

# 「先自动获取一个，再固定」：向路由器（DHCP）要一个地址，看它给的是什么，**然后立刻改回原来的设置**。
# 结果放在 PROBE_IP（带前缀，如 10.0.0.77/24）/ PROBE_GW / PROBE_DNS；一个都没拿到时 PROBE_IP 是空的。
# 为什么要改回去：给的地址和现在不一样时，直接留在新地址上这条 SSH 连接就断了，用户连新地址是多少都不知道。
# 改回去之后再由正常的「换地址」流程去换（先把新地址告诉用户，带 5 分钟自动改回）。
# 整个过程交给 systemd 在后台做：中途连接闪断也不耽误它把设置改回去。结果留 10 分钟，这期间重新点不用再探一次
ip_dhcp_probe() { # $1 = 网卡  $2 = NetworkManager 的连接名
  local iface=$1 con=$2 res=$STATE/ip-dhcp-result tries=${IP_DHCP_TRIES:-20} wait=${IP_DHCP_WAIT_SECS:-90} i=0 om oa og od fresh=""
  PROBE_IP=""; PROBE_GW=""; PROBE_DNS=""
  state_dir
  if [ -s "$res" ]; then fresh=$(find "$res" -mmin -10 2>/dev/null) || fresh=""; fi
  if [ -z "$fresh" ]; then
    rm -f "$res"
    om=$(nmcli -g ipv4.method connection show "$con") || die "读不出连接「${con}」现在的设置。没有动"
    oa=$(nmcli -g ipv4.addresses connection show "$con")
    og=$(nmcli -g ipv4.gateway connection show "$con")
    od=$(nmcli -g ipv4.dns connection show "$con")
    {
      echo '#!/bin/bash'
      echo '# 向路由器要一个地址看看，然后不管结果怎样都改回原来的设置'
      printf 'exec >%q 2>&1\n' "$STATE/ip-dhcp.log"
      echo 'sleep 2'
      printf 'nmcli connection modify %q ipv4.method auto ipv4.addresses "" ipv4.gateway "" ipv4.dns ""\n' "$con"
      printf 'nmcli connection up %q\n' "$con"
      echo 'got=""; n=0'
      printf 'while [ "$n" -lt %s ]; do\n' "$tries"
      printf '  got=$(ip -4 -o addr show dev %q scope global 2>/dev/null | awk %s)\n' "$iface" "'/dynamic/ { print \$4; exit }'"
      echo '  [ -z "$got" ] || break'
      echo '  sleep 1; n=$((n + 1))'
      echo 'done'
      printf 'gw=$(ip -4 route show default dev %q 2>/dev/null | awk %s)\n' "$iface" "'{ for (i = 1; i < NF; i++) if (\$i == \"via\") { print \$(i + 1); exit } }'"
      printf 'dns=$(awk %s %q 2>/dev/null | head -n 3 | tr %s %s)\n' "'\$1 == \"nameserver\" && \$2 !~ /^127\\./ && \$2 !~ /:/ { print \$2 }'" "$R/etc/resolv.conf" "'\\n'" "' '"
      printf 'nmcli connection modify %q ipv4.method %q ipv4.addresses %q ipv4.gateway %q ipv4.dns %q\n' "$con" "$om" "$oa" "$og" "$od"
      printf 'nmcli connection up %q\n' "$con"
      printf 'echo "${got:-none} ${gw:--} $dns" > %q\n' "$res.tmp"
      printf 'mv -f %q %q\n' "$res.tmp" "$res"
    } >"$STATE/ip-dhcp.sh"
    chmod 700 "$STATE/ip-dhcp.sh"
    note "向路由器要一个地址看看（过程中网络会闪一两下，要完立刻改回现在的设置）…"
    systemctl stop qimen-ip-dhcp.service >/dev/null 2>&1 || true
    systemctl reset-failed qimen-ip-dhcp.service >/dev/null 2>&1 || true
    if ! systemd-run --unit=qimen-ip-dhcp /bin/bash "$STATE/ip-dhcp.sh" >/dev/null 2>&1; then
      (setsid nohup /bin/bash "$STATE/ip-dhcp.sh" >/dev/null 2>&1 &)
    fi
    while [ ! -s "$res" ]; do
      if [ "$i" -ge "$wait" ]; then die "等了 ${wait} 秒，还没有问出路由器给什么地址。原来的设置会自己改回去；过一会儿再点一次，或者在「新地址」里手动填"; fi
      sleep 1
      i=$((i + 1))
    done
  else
    note "几分钟前刚向路由器问过，直接用那次的结果"
  fi
  read -r PROBE_IP PROBE_GW PROBE_DNS <"$res" || true
  if [ "$PROBE_IP" = none ]; then PROBE_IP=""; fi
  if [ "$PROBE_GW" = - ]; then PROBE_GW=""; fi
}

# 两条命令共用：
#   ip-static 清单里的「固定 IP」。新地址留空 / 和现在一样：地址不变，这条 SSH 连接不会断，同一次执行里等它生效、核对、确认；
#             地址变了：连接会断，要用户把连接地址改成新的、连上之后自己点「确认新地址可用」。
#   ip-pin    只固定现在的地址、不确认（零件，离线测试用）
do_ip_static() {
  local pin=${1:-} iface cur want gw dns d backend secs=${IP_ROLLBACK_SECS:-300} con old_method old_addr old_gw old_dns old_auto="" f prefix nodes apply rb dyn=""
  command -v systemd-run >/dev/null 2>&1 || die "这台服务器没有 systemd-run，做不了「到点自动改回去」的保护，所以不改 IP。没有动"
  if [ -e "$STATE/ip-pending" ]; then
    if systemctl is-active -q qimen-ip-rollback.timer 2>/dev/null; then
      die "上一次改 IP 还在等确认：能连上就点「确认新地址可用」，否则等它自动改回去之后再来。没有动"
    fi
    # 「自动改回去」是一次性的定时器，服务器一重启就没了：那次的设置其实一直留着，而 Qimen 现在又连得上它
    note "上一次改 IP 没有确认，但「自动改回去」的定时器已经不在了（服务器重启过），那次的设置一直留到现在。这次接着改"
    rm -f "$STATE/ip-pending"
  fi
  backend=$(net_backend) || die "认不出这台服务器的网络是谁在管（只支持 netplan 和 NetworkManager），不敢改。没有动"
  iface=$(net_iface)
  [ -n "$iface" ] || die "找不到默认路由所在的网卡，请在参数里填网卡名。没有动"
  case "$iface" in *[!A-Za-z0-9_.:-]*) die "网卡名「${iface}」不对" ;; esac
  cur=$(net_addr "$iface")
  [ -n "$cur" ] || die "网卡 ${iface} 上现在没有 IPv4 地址。没有动"

  # 「先自动获取一个，再固定」：不用自己想地址。拿到的和现在一样就直接固定；不一样就接着走下面「换地址」那一套
  if [ "$pin" = auto ] && [ "${IP_MODE:-current}" = dhcp ]; then
    if [ -n "${NEW_IP:-}${QIMEN_FIELD_IP:-}" ]; then die "选了「先自动获取再固定」，又填了新地址：两样只能要一样。想用自己填的地址，把「地址从哪来」改回 current。没有动"; fi
    [ "$backend" = NetworkManager ] || die "「先自动获取再固定」现在只支持 NetworkManager 管的网络（这台是 ${backend}）。请把「地址从哪来」改回 current：地址本来就是自动获取的话，直接固定现在这个就行。没有动"
    dyn=$(ip -4 -o addr show dev "$iface" scope global 2>/dev/null) || dyn=""
    case "$dyn" in
      *dynamic*) note "现在这个地址（${cur}）就是路由器自动分配的，直接把它固定下来" ;;
      *)
        con=$(nmcli -g GENERAL.CONNECTION device show "$iface" 2>/dev/null | head -n 1)
        if [ -z "$con" ] || [ "$con" = "--" ]; then die "NetworkManager 没有在管网卡 ${iface}，不敢改。没有动"; fi
        ip_dhcp_probe "$iface" "$con"
        [ -n "$PROBE_IP" ] || die "路由器没有分配地址（这个网络里可能没有开自动分配 / DHCP）。原来的设置没有变。请把「地址从哪来」改回 current，在「新地址」里手动填"
        if [ "${PROBE_IP%/*}" = "${cur%/*}" ]; then
          note "路由器分配的就是现在这个地址（${cur}），直接把它固定下来"
        else
          note "路由器分配给这台服务器的地址是 ${PROBE_IP%/*}（现在是 ${cur%/*}）。接下来把它固定下来"
          NEW_IP=$PROBE_IP
          if [ -n "$PROBE_GW" ]; then GATEWAY=$PROBE_GW; fi
          if [ -n "$PROBE_DNS" ]; then DNS_SERVERS=$PROBE_DNS; fi
        fi
        ;;
    esac
  fi

  want=${NEW_IP:-${QIMEN_FIELD_IP:-}}
  # 没填新地址 = 就固定现在这个（auto：清单里的「固定 IP」；pin：只固定、连填的网关 DNS 也不看）
  if [ "$pin" = pin ]; then want=""; fi
  # 命令里填的新地址只能给一台用；几台一起做时，要么各自在服务器表里填，要么都不填（= 把各自现在的地址固定下来）
  nodes=$(printf '%s\n' "${QIMEN_NODES:-}" | grep -c . || true)
  if [ -n "${NEW_IP:-}" ] && [ "${nodes:-0}" -gt 1 ]; then die "这个部署里有 ${nodes} 台服务器，不能给它们填同一个新地址：请在服务器表的「固定 IP」一栏里各填各的，这里留空。没有动"; fi
  [ -n "$want" ] || want=$cur
  case "$want" in
    */*) prefix=${want#*/} ;;
    *) prefix=${cur#*/}; want=$want/$prefix ;;
  esac
  if ! is_ipv4 "${want%/*}" || ! is_uint "$prefix" || [ "$prefix" -lt 8 ] || [ "$prefix" -gt 30 ]; then die "固定 IP 要写成 10.0.0.11/24 这样（现在是「${want}」）。没有动"; fi
  gw=${GATEWAY:-${QIMEN_FIELD_GATEWAY:-}}
  if [ "$pin" = pin ]; then gw=""; fi
  [ -n "$gw" ] || gw=$(net_gw "$iface")
  is_ipv4 "$gw" || die "网关「${gw}」不是一个 IP（没填时用现在的默认网关，现在查不出来）。没有动"
  dns=${DNS_SERVERS:-}
  if [ "$pin" = pin ]; then dns=""; fi
  [ -n "$dns" ] || dns=$(net_dns | tr '\n' ' ')
  dns=$(echo $dns)
  [ -n "$dns" ] || die "查不出现在用的 DNS，请在参数里填。没有动"
  for d in $dns; do is_ipv4 "$d" || die "DNS「${d}」不是一个 IP。没有动"; done
  # 换成别的地址时：这个地址要是已经有机器在用，改过去两台都会出问题
  if [ "${want%/*}" != "${cur%/*}" ] && ping -c 1 -W 1 "${want%/*}" >/dev/null 2>&1; then die "${want%/*} 现在 ping 得通，已经有别的机器在用这个地址。没有动"; fi

  state_dir
  rm -f "$STATE/ip-rolled-back" "$STATE/ip-applied"
  rb=$STATE/ip-rollback.sh
  case "$backend" in
    NetworkManager)
      con=$(nmcli -g GENERAL.CONNECTION device show "$iface" 2>/dev/null | head -n 1)
      if [ -z "$con" ] || [ "$con" = "--" ]; then die "NetworkManager 没有在管网卡 ${iface}，不敢改。没有动"; fi
      old_method=$(nmcli -g ipv4.method connection show "$con") || die "读不出连接「${con}」现在的设置。没有动"
      old_addr=$(nmcli -g ipv4.addresses connection show "$con")
      old_gw=$(nmcli -g ipv4.gateway connection show "$con")
      old_dns=$(nmcli -g ipv4.dns connection show "$con")
      {
        echo '#!/bin/bash'
        echo '# 改 IP 之后没有确认：恢复原来的网络设置'
        printf 'nmcli connection modify %q ipv4.method %q ipv4.addresses %q ipv4.gateway %q ipv4.dns %q\n' "$con" "$old_method" "$old_addr" "$old_gw" "$old_dns"
        printf 'nmcli connection up %q\n' "$con"
        printf 'rm -f %q\n' "$STATE/ip-pending"
        printf "date '+%%Y-%%m-%%d %%H:%%M:%%S' > %q\n" "$STATE/ip-rolled-back"
      } >"$rb"
      apply=$(printf 'nmcli connection up %q' "$con")
      ;;
    netplan)
      f=$R/etc/netplan/99-qimen-static.yaml
      {
        echo '#!/bin/bash'
        echo '# 改 IP 之后没有确认：恢复原来的网络设置'
        if [ -f "$f" ]; then
          cp -p "$f" "$STATE/netplan-prev.yaml"
          printf 'cat %q > %q\n' "$STATE/netplan-prev.yaml" "$f"
        else
          printf 'rm -f %q\n' "$f"
        fi
        echo 'netplan apply'
        printf 'rm -f %q\n' "$STATE/ip-pending"
        printf "date '+%%Y-%%m-%%d %%H:%%M:%%S' > %q\n" "$STATE/ip-rolled-back"
      } >"$rb"
      apply='netplan apply'
      ;;
  esac
  chmod 700 "$rb"

  # 先写好新配置（这时还没生效），写不成就不往下走
  case "$backend" in
    NetworkManager)
      # 开机自动连接一起打开：CentOS 装机时没勾「开机连接」的网卡（ONBOOT=no）重启后不会自己起来，
      # 固定了 IP 也白搭——用户的服务器就是这样「重启后网络没了」。这一项不跟着「自动改回去」撤销（开着只有好处）
      old_auto=$(nmcli -g connection.autoconnect connection show "$con" 2>/dev/null) || old_auto=""
      nmcli connection modify "$con" ipv4.method manual ipv4.addresses "$want" ipv4.gateway "$gw" ipv4.dns "$(echo "$dns" | tr ' ' ',')" connection.autoconnect yes || {
        bash "$rb" >/dev/null 2>&1 || true
        die "NetworkManager 不接受这组设置，已经改回去。没有动"
      }
      case "$old_auto" in
        no | false) note "开机自动连接：原来是关着的（重启后网卡不会自己起来），已经打开" ;;
        *) note "开机自动连接：开着" ;;
      esac
      # NetworkManager 这个服务本身也得开机启动
      if ! systemctl is-enabled -q NetworkManager 2>/dev/null; then
        if systemctl enable NetworkManager >/dev/null 2>&1; then note "NetworkManager 原来没有设成开机启动，已经设上"; else note "!! NetworkManager 没有设成开机启动，设置失败：重启后网络可能起不来，请手工执行 systemctl enable NetworkManager"; fi
      fi
      ;;
    netplan)
      {
        echo "# 由 Qimen 的「改成固定 IP」写入"
        echo "network:"
        echo "  version: 2"
        echo "  ethernets:"
        echo "    $iface:"
        echo "      dhcp4: false"
        echo "      addresses: [$want]"
        # 老版本的 netplan（Ubuntu 20.04 及更早）不认 routes 里的 default
        if [ "${ID:-}" = ubuntu ] && is_uint "${VERSION_ID%%.*}" && [ "${VERSION_ID%%.*}" -lt 22 ]; then
          echo "      gateway4: $gw"
        else
          echo "      routes:"
          echo "        - to: default"
          echo "          via: $gw"
        fi
        echo "      nameservers:"
        echo "        addresses: [$(echo "$dns" | sed 's/ /, /g')]"
      } >"$f"
      chmod 600 "$f"
      if ! netplan generate >/dev/null 2>&1; then
        if [ -f "$STATE/netplan-prev.yaml" ]; then cat "$STATE/netplan-prev.yaml" >"$f"; else rm -f "$f"; fi
        die "netplan 不接受这份配置（netplan generate 失败），已经改回去。没有动"
      fi
      ;;
  esac

  # 定好「到点自动改回去」，定不成就把刚写的配置撤掉
  # 同名的单元还在（上一次的定时器，或者上一次改回去时失败、留在「失败」状态的服务）时 systemd-run 会拒绝：先清掉
  systemctl stop qimen-ip-rollback.timer qimen-ip-rollback.service >/dev/null 2>&1 || true
  systemctl reset-failed qimen-ip-rollback.timer qimen-ip-rollback.service >/dev/null 2>&1 || true
  if ! systemd-run --unit=qimen-ip-rollback --on-active="$secs" /bin/bash "$rb" >/dev/null 2>&1; then
    case "$backend" in
      NetworkManager) nmcli connection modify "$con" ipv4.method "$old_method" ipv4.addresses "$old_addr" ipv4.gateway "$old_gw" ipv4.dns "$old_dns" >/dev/null 2>&1 || true ;;
      netplan) if [ -f "$STATE/netplan-prev.yaml" ]; then cat "$STATE/netplan-prev.yaml" >"$f"; else rm -f "$f"; fi ;;
    esac
    die "定不了「到点自动改回去」的定时器，所以不改 IP，刚写的配置已经撤掉。没有动"
  fi
  printf '%s %s %s\n' "$iface" "${want%/*}" "$(date +%s)" >"$STATE/ip-pending"

  note "网卡 ${iface}：${cur} → ${want}，网关 ${gw}，DNS ${dns}（由 ${backend} 管）"
  note "2 秒后生效。$((secs / 60)) 分钟内没有点「确认新地址可用」，会自动改回原来的设置"
  if [ "${want%/*}" != "${cur%/*}" ]; then
    note "地址变了，这条连接马上会断。接下来：在 Qimen 里把这台服务器的连接地址改成 ${want%/*}，连上之后回来点「确认新地址可用」"
  elif [ "$pin" = pin ] || [ "$pin" = auto ]; then
    note "地址没变（只是改成固定的）。生效之后这条命令会自己确认，不用再点"
  else
    note "地址没变。接下来：点「确认新地址可用」"
  fi
  # 生效这一步放到后台去做：改地址时这条 SSH 连接可能断，脚本要先把上面的话说完。
  # 没能生效（NetworkManager / netplan 报错）就立刻改回去，不让服务器在坏的设置上等满那几分钟
  {
    echo '#!/bin/bash'
    printf 'exec >%q 2>&1\n' "$STATE/ip-apply.log"
    echo 'sleep 2'
    printf 'if %s; then\n  echo ok > %q\nelse\n  echo failed > %q\n  /bin/bash %q\n  systemctl stop qimen-ip-rollback.timer\nfi\n' "$apply" "$STATE/ip-applied" "$STATE/ip-applied" "$rb"
  } >"$STATE/ip-apply.sh"
  chmod 700 "$STATE/ip-apply.sh"
  # 交给 systemd 去跑（不挂在这条 SSH 会话下面：连接断了、会话被清理都不影响它）；交不出去再退回自己放到后台
  systemctl stop qimen-ip-apply.service >/dev/null 2>&1 || true
  systemctl reset-failed qimen-ip-apply.service >/dev/null 2>&1 || true
  if ! systemd-run --unit=qimen-ip-apply /bin/bash "$STATE/ip-apply.sh" >/dev/null 2>&1; then
    (setsid nohup /bin/bash "$STATE/ip-apply.sh" >/dev/null 2>&1 &)
  fi
  # 地址没变：这条连接不会断。等新设置生效、核对过，当场确认——用户不用再点一次
  if [ "$pin" = auto ] && [ "${want%/*}" = "${cur%/*}" ]; then
    do_ip_wait
    do_ip_confirm
  fi
}

# 等后台的「生效」做完，并核对结果（只看不改）。「固定 IP」在地址没变时接着做这一步和确认：
# 这一步能跑完、下一步还能发得过来，就说明新设置生效之后 Qimen 还连得上这台服务器
do_ip_wait() {
  local secs=${IP_WAIT_SECS:-60} i=0 iface want t cur gw st
  if [ ! -e "$STATE/ip-pending" ] && [ ! -e "$STATE/ip-applied" ]; then
    note "没有在等生效的改动"
    return 0
  fi
  while [ ! -e "$STATE/ip-applied" ]; do
    if [ "$i" -ge "$secs" ]; then die "等了 ${secs} 秒，新的网络设置还没有生效完。没有确认：到点会自动改回原来的设置；要是其实已经好了，点「确认新地址可用」"; fi
    sleep 1
    i=$((i + 1))
  done
  st=$(cat "$STATE/ip-applied")
  if [ "$st" != ok ]; then
    die "新的网络设置没能生效，已经立刻改回原来的设置。原话：$(tail -n 3 "$STATE/ip-apply.log" 2>/dev/null | tr '\n' ' ')"
  fi
  [ -e "$STATE/ip-pending" ] || die "新设置生效过，但已经被自动改回去了（超过时限没有确认）"
  read -r iface want t <"$STATE/ip-pending" || true
  cur=$(net_addr "$iface")
  if [ "${cur%/*}" != "$want" ]; then die "新设置生效之后，网卡 ${iface} 上的地址是 ${cur:-（没有）}，不是 ${want}。没有确认：到点会自动改回原来的设置"; fi
  gw=$(net_gw "$iface")
  [ -n "$gw" ] || die "新设置生效之后查不到默认网关。没有确认：到点会自动改回原来的设置"
  note "新设置已经生效：网卡 ${iface} ${cur}，网关 ${gw}"
}

do_ip_confirm() {
  local iface want t cur
  if [ ! -e "$STATE/ip-pending" ]; then
    if [ -e "$STATE/ip-rolled-back" ]; then
      die "来不及了：上次改完 IP 没有在限定时间内确认，服务器已经在 $(cat "$STATE/ip-rolled-back") 自动改回了原来的设置（不是固定 IP 了）。要固定 IP 请重新做一遍"
    fi
    note "没有在等确认的改动"
    return 0
  fi
  read -r iface want t <"$STATE/ip-pending" || true
  cur=$(net_addr "$iface")
  if [ "${cur%/*}" != "$want" ]; then die "网卡 ${iface} 上现在的地址是 ${cur:-（没有）}，不是要改成的 ${want}：新设置还没生效，过几秒再点。没有动"; fi
  systemctl stop qimen-ip-rollback.timer >/dev/null 2>&1 || true
  if systemctl is-active -q qimen-ip-rollback.timer 2>/dev/null; then die "取消不了「自动改回去」的定时器（qimen-ip-rollback.timer），到点它还是会改回去"; fi
  rm -f "$STATE/ip-pending" "$STATE/ip-rollback.sh" "$STATE/netplan-prev.yaml" "$STATE/ip-applied" "$STATE/ip-apply.sh" "$STATE/ip-rolled-back" "$STATE/ip-dhcp-result" "$STATE/ip-dhcp.sh"
  note "已确认：网卡 ${iface} 固定用 ${cur}，不会再自动改回去（重启后也是这个地址）"
}

# ---------------------------------------------------------------- 给 IP 签自签名证书
# 证书放在 /etc/qimen/ip-cert/：ca.crt（要发给客户端去信任的那张）、server.crt / server.key、fullchain.pem（= server.crt + ca.crt）。
# 各服务包的证书栏点「用服务器上签好的 IP 证书」，部署时就直接从这里复制（不用先拷回电脑再传上来）。
# CA：用户自己选了 CA（证书 + 私钥）就用它签，几台服务器的证书才能互相信任；没选就用这台上次生成的，第一次生成一个。
# 只用 openssl 的老写法（-extfile / -config），CentOS 7 的 1.0.2 也能用。
IPCERT_DIR=$R/etc/qimen/ip-cert
IPCERT_UP=$R/var/lib/qimen/server/upload/ipcert

# 这台服务器上的 IPv4（每行「网卡 地址/前缀」）：Docker / 虚拟网桥这类不列
ipcert_nics() {
  local out
  out=$(ip -4 -o addr show scope global 2>/dev/null) || return 0
  printf '%s\n' "$out" | awk '{ print $2, $4 }' | awk '$1 !~ /^(docker[0-9]*|br-|veth|virbr|cni|flannel|cali|kube-|vxlan|tun|tap|qimen-)/ && $2 != ""'
}
# 是不是内网地址（10 / 172.16–31 / 192.168 / 100.64–127 运营商级 NAT）
ipcert_private() {
  local a b
  IFS=. read -r a b _ <<EOF_IP
$1
EOF_IP
  case "$a" in
    10) return 0 ;;
    172) [ "${b:-0}" -ge 16 ] && [ "${b:-0}" -le 31 ] ;;
    192) [ "${b:-0}" = 168 ] ;;
    100) [ "${b:-0}" -ge 64 ] && [ "${b:-0}" -le 127 ] ;;
    *) return 1 ;;
  esac
}
ipcert_is_ipv4() {
  local x n
  case "$1" in *[!0-9.]* | "" | .* | *. | *..*) return 1 ;; esac
  n=0
  for x in $(printf '%s' "$1" | tr . ' '); do
    n=$((n + 1))
    [ "${#x}" -le 3 ] && [ "$x" -le 255 ] || return 1
  done
  [ "$n" = 4 ]
}
ipcert_is_ipv6() { case "$1" in *:*:*) case "$1" in *[!0-9A-Fa-f:.]*) return 1 ;; esac; return 0 ;; esac; return 1; }
ipcert_is_name() {
  case "$1" in "" | .* | *. | *..* | -* | *[!A-Za-z0-9.*-]*) return 1 ;; esac
  # 全是数字和点的不是域名（是写错的 IP，比如 1.2.3）
  case "$1" in *[A-Za-z]*) ;; *) return 1 ;; esac
  case "$1" in \*.*) case "${1#\*.}" in *\**) return 1 ;; esac ;; *\**) return 1 ;; esac
  return 0
}

# 给界面的勾选框用（只读）：每行「地址<TAB>说明」，说明里写是哪块网卡、内网还是公网
do_ipcert_choices() {
  local nic cidr ip kind def
  def=$(net_iface 2>/dev/null) || def=""
  while read -r nic cidr; do
    [ -n "$nic" ] || continue
    ip=${cidr%%/*}
    if ipcert_private "$ip"; then kind=内网; else kind=公网; fi
    if [ "$nic" = "$def" ]; then kind="${kind}，默认路由走这块"; fi
    printf '%s\t网卡 %s　%s（%s）\n' "$ip" "$nic" "$cidr" "$kind"
  done <<EOF_NICS
$(ipcert_nics)
EOF_NICS
  printf '127.0.0.1\t本机回环 127.0.0.1（只在这台服务器上自己连自己时用）\n'
}

do_ipcert() {
  local ips=${IPCERT_IPS:-} extra=${IPCERT_EXTRA:-} days=${IPCERT_DAYS:-825} new_ca=${IPCERT_NEW_CA:-false}
  local ca_cert=${IPCERT_CA_CERT:-} ca_key=${IPCERT_CA_KEY:-}
  local x all=() names=() san="" first="" n=0 tmp ca_mode own_ip found
  command -v openssl >/dev/null 2>&1 || die "这台服务器上没有 openssl：先装上（apt-get install openssl / yum install openssl）再点。没有动"
  case "$days" in *[!0-9]* | "") die "有效天数要是整数" ;; esac
  { [ "$days" -ge 1 ] && [ "$days" -le 3650 ]; } || die "有效天数要在 1～3650 之间"
  if [ -n "$ca_cert" ] && [ -z "$ca_key" ]; then die "选了 CA 证书却没有选 CA 私钥：两样要一起选。没有动"; fi
  if [ -z "$ca_cert" ] && [ -n "$ca_key" ]; then die "选了 CA 私钥却没有选 CA 证书：两样要一起选。没有动"; fi

  # 要写进证书的地址：勾的那几个（一个都没勾 = 这台上所有网卡的地址）+ 另外填的（公网 IP、域名）
  if [ -z "$(echo $ips)" ]; then
    ips=$(ipcert_nics | awk '{ sub(/\/.*/, "", $2); print $2 }' | tr '\n' ' ')
    [ -n "$(echo $ips)" ] || die "这台服务器上找不到网卡地址，也没有勾选。可以在「另外加上」里填。没有动"
    note "没有勾选网卡：用这台服务器上所有网卡的地址"
  fi
  for x in $ips $(printf '%s' "$extra" | tr ',;，' '   '); do
    case " ${all[*]:-} " in *" $x "*) continue ;; esac
    if ipcert_is_ipv4 "$x" || ipcert_is_ipv6 "$x"; then
      all+=("$x"); san="${san:+$san,}IP:$x"
    elif ipcert_is_name "$x"; then
      all+=("$x"); names+=("$x"); san="${san:+$san,}DNS:$x"
    else
      die "「${x}」既不是 IP 地址也不是域名。没有动"
    fi
    [ -n "$first" ] || first=$x
    n=$((n + 1))
  done
  [ "$n" -le 100 ] || die "一张证书里最多放 100 个地址 / 域名"
  # 勾的地址不在这台服务器的网卡上：可能是公网 IP（NAT 映射进来的），提醒一句，照签
  own_ip=" $(ipcert_nics | awk '{ sub(/\/.*/, "", $2); printf "%s ", $2 }')127.0.0.1 "
  for x in "${all[@]}"; do
    if ipcert_is_ipv4 "$x"; then
      case "$own_ip" in *" $x "*) ;; *) note "提示：${x} 不在这台服务器的网卡上（公网 IP 经路由器 / 云平台映射进来的就是这样），照样写进证书" ;; esac
    fi
  done
  [ "$days" -le 825 ] || note "提示：有效期超过 825 天，苹果设备（iPhone / Mac 的浏览器）会不认这张证书"

  tmp=$(mktemp -d "${TMPDIR:-/tmp}/qimen-ipcert.XXXXXX")
  chmod 700 "$tmp"
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" EXIT
  cat >"$tmp/openssl.cnf" <<EOF_CNF
[ req ]
distinguished_name = dn
prompt = no
[ dn ]
CN = placeholder
[ v3_ca ]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
[ srv ]
basicConstraints = CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth,clientAuth
subjectAltName = $san
EOF_CNF

  # ---- CA ----
  if [ -n "$ca_cert" ]; then
    ca_mode=user
    [ -s "$IPCERT_UP/ca-cert/$ca_cert" ] || die "找不到传上来的 CA 证书（上传那一步没有成功？）"
    [ -s "$IPCERT_UP/ca-key/$ca_key" ] || die "找不到传上来的 CA 私钥（上传那一步没有成功？）"
    cp "$IPCERT_UP/ca-cert/$ca_cert" "$tmp/ca.crt"
    cp "$IPCERT_UP/ca-key/$ca_key" "$tmp/ca.key"
    # 用户的 CA 私钥用完就删，不留在服务器上（以后再签要重新选）
    rm -f "$IPCERT_UP/ca-key/$ca_key"
    if grep -q -- '-----BEGIN ENCRYPTED PRIVATE KEY-----' "$tmp/ca.key" || grep -q '^Proc-Type:.*ENCRYPTED' "$tmp/ca.key"; then die "CA 私钥带着口令：先去掉口令（openssl pkey -in 原私钥 -out 新私钥）再选。没有动"; fi
    openssl x509 -in "$tmp/ca.crt" -noout >/dev/null 2>&1 || die "CA 证书读不出来（要 PEM 格式）。没有动"
    [ "$(openssl x509 -in "$tmp/ca.crt" -noout -pubkey 2>/dev/null)" = "$(openssl pkey -in "$tmp/ca.key" -pubout 2>/dev/null)" ] || die "CA 证书和 CA 私钥不是一对。没有动"
    openssl x509 -in "$tmp/ca.crt" -noout -text 2>/dev/null | grep -q 'CA:TRUE' || die "选的「CA 证书」不是 CA（里面没有 CA:TRUE），不能拿来签别的证书。没有动"
    openssl x509 -in "$tmp/ca.crt" -noout -checkend 0 >/dev/null 2>&1 || die "CA 证书已经过期。没有动"
  elif [ -s "$IPCERT_DIR/ca.key" ] && [ -s "$IPCERT_DIR/ca.crt" ] && [ "$new_ca" != true ] && openssl x509 -in "$IPCERT_DIR/ca.crt" -noout -checkend $((days * 86400)) >/dev/null 2>&1; then
    ca_mode=keep
    cp "$IPCERT_DIR/ca.crt" "$tmp/ca.crt"
    cp "$IPCERT_DIR/ca.key" "$tmp/ca.key"
  else
    ca_mode=new
    if [ -s "$IPCERT_DIR/ca.crt" ] && [ "$new_ca" != true ]; then note "原来的 CA 撑不到新证书到期：重新生成一个 CA（客户端要重新信任新的 ca.crt）"; fi
    openssl req -x509 -new -newkey rsa:2048 -nodes -sha256 -days 3650 -keyout "$tmp/ca.key" -out "$tmp/ca.crt" \
      -subj "/CN=Qimen IP CA $(hostname 2>/dev/null || echo server)" -config "$tmp/openssl.cnf" -extensions v3_ca >/dev/null 2>"$tmp/err" \
      || die "生成 CA 失败：$(tail -n 3 "$tmp/err" | tr '\n' ' ')"
  fi
  chmod 600 "$tmp/ca.key"

  # ---- 服务器证书 ----
  openssl req -new -newkey rsa:2048 -nodes -sha256 -keyout "$tmp/server.key" -out "$tmp/server.csr" -subj "/CN=$first" -config "$tmp/openssl.cnf" >/dev/null 2>"$tmp/err" \
    || die "生成私钥失败：$(tail -n 3 "$tmp/err" | tr '\n' ' ')"
  openssl x509 -req -sha256 -in "$tmp/server.csr" -CA "$tmp/ca.crt" -CAkey "$tmp/ca.key" -set_serial "0x$(openssl rand -hex 16)" -days "$days" \
    -extfile "$tmp/openssl.cnf" -extensions srv -out "$tmp/server.crt" >/dev/null 2>"$tmp/err" \
    || die "签证书失败：$(tail -n 3 "$tmp/err" | tr '\n' ' ')"
  openssl verify -CAfile "$tmp/ca.crt" "$tmp/server.crt" >/dev/null 2>&1 || die "签出来的证书用 CA 验不过（不该出现）。没有动"
  cat "$tmp/server.crt" "$tmp/ca.crt" >"$tmp/fullchain.pem"

  # ---- 换上去：原来的留一份在 prev 里 ----
  mkdir -p "$IPCERT_DIR"
  chmod 755 "$IPCERT_DIR"
  if [ -s "$IPCERT_DIR/server.crt" ]; then
    rm -rf "$IPCERT_DIR/prev"
    mkdir -m 700 "$IPCERT_DIR/prev"
    for x in ca.crt ca.key server.crt server.key fullchain.pem; do
      if [ -e "$IPCERT_DIR/$x" ]; then cp -p "$IPCERT_DIR/$x" "$IPCERT_DIR/prev/"; fi
    done
  fi
  install -m 644 "$tmp/ca.crt" "$IPCERT_DIR/ca.crt"
  install -m 644 "$tmp/server.crt" "$IPCERT_DIR/server.crt"
  install -m 644 "$tmp/fullchain.pem" "$IPCERT_DIR/fullchain.pem"
  install -m 600 "$tmp/server.key" "$IPCERT_DIR/server.key"
  if [ "$ca_mode" = user ]; then
    rm -f "$IPCERT_DIR/ca.key"
  else
    install -m 600 "$tmp/ca.key" "$IPCERT_DIR/ca.key"
  fi

  note "签好了：$(openssl x509 -in "$IPCERT_DIR/server.crt" -noout -enddate | sed 's/notAfter=/到期 /')"
  note "适用于：$(printf '%s' "$san" | sed 's/,/、/g; s/IP://g; s/DNS://g')"
  case "$ca_mode" in
    user) note "CA：用你选的那个 CA 签的（它的私钥没有留在服务器上）" ;;
    keep) note "CA：沿用这台服务器上原来的 CA（已经信任过它的客户端不用再动）" ;;
    new) note "CA：新生成的（有效 10 年）。客户端要信任下面这张 ca.crt，否则会报证书不受信任" ;;
  esac
  note "文件在 ${IPCERT_DIR#$R}/：ca.crt、server.crt、server.key、fullchain.pem（= 证书 + CA）"
  note "用法：部署服务时在证书那一栏点「用服务器上签好的 IP 证书」。已经在用它的服务要点一次「更新配置」才会换上新证书"
  note ""
  note "== ca.crt（复制下面整段发给要连接的客户端去信任）=="
  cat "$IPCERT_DIR/ca.crt"
}

# ---------------------------------------------------------------- 主机名
do_hostname() {
  local name=${NEW_HOSTNAME:-${QIMEN_FIELD_HOSTNAME:-}} nodes cur hosts=$R/etc/hosts
  nodes=$(printf '%s\n' "${QIMEN_NODES:-}" | grep -c . || true)
  if [ -n "${NEW_HOSTNAME:-}" ] && [ "${nodes:-0}" -gt 1 ]; then die "这个部署里有 ${nodes} 台服务器，不能给它们起同一个主机名：请在服务器表的「主机名」一栏里各填各的，这里留空。没有动"; fi
  if [ -z "$name" ]; then
    note "这台服务器没有填主机名，没有动"
    return 0
  fi
  case "$name" in
    *[!A-Za-z0-9.-]* | -* | *- | .* | *. | *..* | *.-* | *-.*) die "主机名「${name}」不对：只能用字母、数字、横线和点，不能以横线或点开头结尾。没有动" ;;
  esac
  [ "${#name}" -le 63 ] || die "主机名太长（最多 63 个字符）。没有动"
  cur=$(hostname 2>/dev/null || true)
  if [ "$cur" = "$name" ]; then
    note "主机名已经是 ${name}"
  else
    command -v hostnamectl >/dev/null 2>&1 || die "这台服务器没有 hostnamectl，不会改主机名。没有动"
    hostnamectl set-hostname "$name" || die "改主机名失败"
    note "主机名：${cur:-（查不出来）} → ${name}（已经打开的终端要重新登录才显示新名字）"
  fi
  # 主机名解析不到自己时 sudo 每次都会慢几秒、还报一句警告
  if [ -f "$hosts" ] && ! awk -v n="$name" '!/^[[:space:]]*#/ { for (i = 2; i <= NF; i++) if ($i == n) found = 1 } END { exit found ? 0 : 1 }' "$hosts"; then
    printf '127.0.1.1 %s\n' "$name" >>"$hosts"
    note "已在 /etc/hosts 里加上 127.0.1.1 ${name}"
  fi
}

# ---------------------------------------------------------------- 时区
do_timezone() {
  local tz=${TZ_NAME:-Asia/Shanghai} cur
  case "$tz" in '' | *[!A-Za-z0-9_/+-]* | /* | *..*) die "时区「${tz}」不对（写成 Asia/Shanghai 这样）。没有动" ;; esac
  [ -f "$R/usr/share/zoneinfo/$tz" ] || die "这台服务器不认识时区 ${tz}（/usr/share/zoneinfo 里没有）。没有动"
  command -v timedatectl >/dev/null 2>&1 || die "这台服务器没有 timedatectl，不会改时区。没有动"
  cur=$(timedatectl show -p Timezone --value 2>/dev/null || true)
  if [ "$cur" = "$tz" ]; then
    note "时区已经是 ${tz}"
    return 0
  fi
  timedatectl set-timezone "$tz" || die "改时区失败"
  note "时区：${cur:-（查不出来）} → ${tz}。现在是 $(date '+%Y-%m-%d %H:%M:%S %Z')"
  note "提示：已经在运行的程序（数据库、定时任务）要重启后才按新时区算"
}

# ---------------------------------------------------------------- 对时（chrony）
do_timesync() {
  need_family
  local servers=${NTP_SERVERS:-} s conf svc tmp bak="" changed=0
  for s in $servers; do
    case "$s" in *[!A-Za-z0-9.-]* | -* | .*) die "对时服务器「${s}」不对（写域名或 IP）。没有动" ;; esac
  done
  if [ "$OS_FAMILY" = debian ]; then conf=$R/etc/chrony/chrony.conf; svc=chrony; else conf=$R/etc/chrony.conf; svc=chronyd; fi
  if ! command -v chronyd >/dev/null 2>&1; then
    pkg_refresh || die "$(pkg_why)"
    pkg_install chrony >/dev/null 2>&1 || die "chrony 没装上"
    note "已安装 chrony"
  fi
  if [ -n "$servers" ]; then
    [ -f "$conf" ] || die "找不到 chrony 的配置文件 ${conf}。没有动"
    tmp="$conf.qimen-new"
    {
      # 去掉上次写的那一段，原来在用的对时服务器注释掉
      awk '
        /^# >>> qimen/ { skip = 1; next }
        /^# <<< qimen/ { skip = 0; next }
        skip { next }
        /^(pool|server)[[:space:]]/ { print "#" $0; next }
        { print }
      ' "$conf"
      echo "# >>> qimen（由 Qimen 的「对时」写入，下面这几行会被整段替换）"
      for s in $servers; do echo "server $s iburst"; done
      echo "# <<< qimen"
    } >"$tmp"
    if cmp -s "$conf" "$tmp"; then
      rm -f "$tmp"
    else
      state_dir
      bak=$STATE/chrony.conf.$(stamp)
      cp -p "$conf" "$bak"
      cat "$tmp" >"$conf"
      rm -f "$tmp"
      changed=1
      note "对时服务器改成：${servers}（原来的配置备份在 ${bak}）"
    fi
  fi
  systemctl enable "$svc" >/dev/null 2>&1 || true
  if ! systemctl is-active -q "$svc" 2>/dev/null; then
    systemctl start "$svc" || die "chrony 启动不了（看 journalctl -u ${svc}）"
    note "chrony 已启动，开机自动启动"
  elif [ "$changed" = 1 ]; then
    if ! systemctl restart "$svc"; then
      cat "$bak" >"$conf"
      systemctl restart "$svc" || true
      die "chrony 用新配置起不来，已经改回原来的"
    fi
    note "chrony 已按新配置重启"
  else
    note "chrony 在运行，配置没有变化"
  fi
  chronyc tracking 2>/dev/null | grep -E '^(Reference ID|System time|Leap status)' || note "（刚启动，过一会儿用 chronyc tracking 看对上了没有）"
}

# ---------------------------------------------------------------- SSH 公钥
user_home() {
  local h
  h=$(getent passwd "$1" 2>/dev/null | cut -d: -f6)
  [ -n "$h" ] || return 1
  echo "$R$h"
}
do_ssh_key() {
  local u=${TARGET_USER:-root} keys=${SSH_PUBKEYS:-} home dir f line kind b64 rest n=0
  case "$u" in '' | [!a-z_]* | *[!a-z0-9_-]*) die "用户名「${u}」不对" ;; esac
  id "$u" >/dev/null 2>&1 || die "这台服务器上没有用户 ${u}。没有动"
  [ -n "$keys" ] || [ -z "${SSH_PUBKEY:-}" ] || keys=$SSH_PUBKEY
  [ -n "$keys" ] || die "没有填公钥。没有动"
  # 先把每一行都校验一遍，有一把不对就一把都不加
  while IFS= read -r line; do
    line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    [ -n "$line" ] || continue
    case "$line" in \#*) continue ;; esac
    read -r kind b64 rest <<EOF_KEY
$line
EOF_KEY
    case "$kind" in
      ssh-ed25519 | ssh-rsa | ecdsa-sha2-nistp256 | ecdsa-sha2-nistp384 | ecdsa-sha2-nistp521) ;;
      *) die "第 $((${n:-0} + 1)) 把公钥开头不认识（应该以 ssh-ed25519、ssh-rsa 或 ecdsa-sha2-… 开头）：${kind}。注意要填的是公钥（.pub 文件的内容），不是私钥。没有动" ;;
    esac
    case "$b64" in '' | *[!A-Za-z0-9+/=]*) die "公钥的内容不对（第二段应该是一长串字母数字）。没有动" ;; esac
    case "$b64" in AAAA*) ;; *) die "公钥的内容不对（第二段应该以 AAAA 开头）。没有动" ;; esac
    n=$((n + 1))
  done <<EOF_KEYS
$keys
EOF_KEYS
  home=$(user_home "$u") || die "查不出用户 ${u} 的主目录。没有动"
  dir=$home/.ssh
  f=$dir/authorized_keys
  mkdir -p "$dir"
  chmod 700 "$dir"
  n=0
  while IFS= read -r line; do
    line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    [ -n "$line" ] || continue
    case "$line" in \#*) continue ;; esac
    read -r kind b64 rest <<EOF_KEY
$line
EOF_KEY
    if [ -f "$f" ] && grep -qF -- "$kind $b64" "$f"; then
      note "用户 ${u} 已经有这把公钥了（⋯$(printf '%s' "$b64" | cut -c1-16)…），跳过"
      continue
    fi
    # 文件末尾没有换行时先补一个，免得和上一把钥匙连成一行
    if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then echo >>"$f"; fi
    printf '%s\n' "$kind $b64${rest:+ $rest}" >>"$f"
    n=$((n + 1))
  done <<EOF_KEYS
$keys
EOF_KEYS
  if [ "$n" -gt 0 ]; then
    chmod 600 "$f"
    chown -R "$u" "$dir" 2>/dev/null || chown "$u" "$dir" "$f" || die "改不了 ${dir} 的属主"
    if command -v restorecon >/dev/null 2>&1; then restorecon -R "$dir" >/dev/null 2>&1 || true; fi
    note "已把 ${n} 把公钥加给用户 ${u}（${f#"$R"}）"
    note "接下来：在 Qimen 里把这台服务器的连接改成用对应的私钥登录，连一次看通不通"
  else
    note "这次没有新加的公钥（都已经有了）"
  fi
}

# ---------------------------------------------------------------- 禁止密码登录
# 保护：只有 Qimen 这次不是靠密码登录进来的（私钥 / Agent）才肯做——否则一关，Qimen 自己就再也进不来了。
# 查不出来时输出为空（不能让管道的失败把整个脚本带走——那样用户看不到原因）
ssh_pwauth_of() {
  local out
  out=$(sshd -T -f "$1" 2>/dev/null) || return 0
  printf '%s\n' "$out" | awk 'tolower($1) == "passwordauthentication" { print $2; exit }'
}
do_ssh_password_off() {
  local how=${QIMEN_NODE_AUTH:-} cur tmp bak now
  case "$how" in
    key | agent) ;;
    *) die "Qimen 这次是用密码登录这台服务器的（连接设置里的登录方式不是私钥）。先点「下发 SSH 公钥」，把连接改成私钥登录、确认连得上，再来禁止密码登录——否则一关就再也连不上了。没有动" ;;
  esac
  cur=$(ssh_pwauth_of "$SSHD_CONFIG")
  [ -n "$cur" ] || die "查不出 SSH 现在允不允许密码登录（sshd -T 执行不了），没有动"
  if [ "$cur" = no ]; then
    note "SSH 已经不允许密码登录了，没有动"
    return 0
  fi
  state_dir
  tmp=$STATE/sshd_config.new
  # 写在最前面：sshd 对同一项以先出现的为准，后面（含 sshd_config.d 里云厂商写的）都不再起作用
  { echo "PasswordAuthentication no"; cat "$SSHD_CONFIG"; } >"$tmp"
  chmod 600 "$tmp"
  now=$(ssh_pwauth_of "$tmp")
  if [ "$now" != no ] || ! sshd -t -f "$tmp" >/dev/null 2>&1; then
    rm -f "$tmp"
    die "改出来的 SSH 配置没有达到预期（密码登录应该是 no，实际是 ${now:-查不出来}），没有动"
  fi
  bak=$STATE/sshd_config.$(stamp)
  cp -p "$SSHD_CONFIG" "$bak"
  install_sshd_config "$tmp"
  rm -f "$tmp"
  if ! ssh_reload; then
    install_sshd_config "$bak"
    ssh_reload || true
    die "SSH 服务重新加载失败，配置已经改回去"
  fi
  note "SSH 已经不允许密码登录，只能用私钥（原来的配置备份在 ${bak}）"
  note "已经连着的会话不受影响。这台服务器上别的靠密码登录的人，从现在起登不进来了"
}

# ---------------------------------------------------------------- 开启 / 关闭 root 登录
# 很多系统（Ubuntu 装好之后就是）不让 root 直接登录：只能用普通账号进来再 sudo。这里按用户的选择打开它：
#   key      只允许 root 用密钥登录（PermitRootLogin prohibit-password），把公钥放进 /root/.ssh/authorized_keys
#   password 允许 root 用密码登录（PermitRootLogin yes），并给 root 设密码（root 的密码原来是锁着的话顺带解锁）
#   off      不让 root 登录（PermitRootLogin no）。Qimen 这次就是用 root 进来的话不做——关了自己就进不来了
# sshd 那一行写在主配置最前面（先出现的为准），改之前备份，改完用 sshd -T 核对，重新加载失败就改回去
sshd_opt_of() { # 配置文件 选项名（小写）→ sshd 算出来的值；查不出来输出为空
  local out
  out=$(sshd -T -f "$1" 2>/dev/null) || return 0
  printf '%s\n' "$out" | awk -v k="$2" 'tolower($1) == k { print $2; exit }'
}
# 老版本把 prohibit-password 叫 without-password
root_login_is() {
  case "$2" in
    prohibit-password) [ "$1" = prohibit-password ] || [ "$1" = without-password ] ;;
    *) [ "$1" = "$2" ] ;;
  esac
}
# 把 PermitRootLogin 改成给定的值；已经是了就不动。成功后 ROOT_LOGIN_BAK 是备份的路径（没改就是空的）
root_login_set() {
  local want=$1 cur now tmp
  ROOT_LOGIN_BAK=""
  cur=$(sshd_opt_of "$SSHD_CONFIG" permitrootlogin)
  [ -n "$cur" ] || die "查不出 SSH 现在让不让 root 登录（sshd -T 执行不了）。SSH 的配置没有动"
  if root_login_is "$cur" "$want"; then return 0; fi
  state_dir
  tmp=$STATE/sshd_config.new
  { echo "PermitRootLogin $want"; cat "$SSHD_CONFIG"; } >"$tmp"
  chmod 600 "$tmp"
  now=$(sshd_opt_of "$tmp" permitrootlogin)
  if ! root_login_is "$now" "$want" || ! sshd -t -f "$tmp" >/dev/null 2>&1; then
    rm -f "$tmp"
    die "改出来的 SSH 配置没有达到预期（root 登录应该是 ${want}，实际是 ${now:-查不出来}）。SSH 的配置没有动"
  fi
  ROOT_LOGIN_BAK=$STATE/sshd_config.$(stamp)
  cp -p "$SSHD_CONFIG" "$ROOT_LOGIN_BAK"
  install_sshd_config "$tmp"
  rm -f "$tmp"
  if ! ssh_reload; then
    install_sshd_config "$ROOT_LOGIN_BAK"
    ssh_reload || true
    die "SSH 服务重新加载失败，SSH 的配置已经改回去"
  fi
}
# sshd 里要是用 AllowUsers 限了能登录的人、里面又没有 root，上面那些都白做：提醒一句
root_login_allowusers() {
  local out users
  out=$(sshd -T -f "$SSHD_CONFIG" 2>/dev/null) || return 0
  users=$(printf '%s\n' "$out" | awk 'tolower($1) == "allowusers" { $1 = ""; print }' | tr '\n' ' ')
  users=$(echo $users)
  [ -n "$users" ] || return 0
  if ! has_word "$users" root; then
    note "!! 这台服务器的 SSH 用 AllowUsers 限定了能登录的账号（${users}），里面没有 root：root 还是登不进来。要在「设置 SSH 选项」的自定义选项里把 root 加进 AllowUsers"
  fi
}
do_root_login() {
  local mode=${ROOT_LOGIN_MODE:-key} keys=${ROOT_PUBKEYS:-} pw=${ROOT_PASSWORD:-} me=${SUDO_USER:-} home st pam
  id root >/dev/null 2>&1 || die "这台服务器上没有 root 这个账号。没有动"
  case "$mode" in
    key)
      if [ -z "$keys" ]; then
        # 没填公钥：把 Qimen 现在登录用的那个账号的公钥给 root 也放一份——同一把私钥，换个用户名就能登
        [ -n "$me" ] && [ "$me" != root ] || die "没有填公钥，也认不出 Qimen 现在是用哪个账号登录的。请在「公钥」里填上要给 root 用的公钥。没有动"
        home=$(user_home "$me") || die "查不出账号 ${me} 的主目录，没法把它的公钥给 root 用。请在「公钥」里直接填。没有动"
        if [ -s "$home/.ssh/authorized_keys" ]; then keys=$(grep -v '^[[:space:]]*#' "$home/.ssh/authorized_keys" | grep . || true); fi
        [ -n "$keys" ] || die "没有填公钥，账号 ${me} 自己也没有公钥（它是用密码登录的）。请在「公钥」里填上要给 root 用的公钥，或者改用「密码」方式。没有动"
        note "没有填公钥：把账号 ${me} 的公钥给 root 也放一份（同一把私钥就能登 root）"
      fi
      # root 的密码是锁着的、SSH 又没开 PAM 时，密钥也登不进来（sshd 把锁着的账号整个拒掉）
      st=$(passwd -S root 2>/dev/null | awk '{ print $2 }') || st=""
      pam=$(sshd_opt_of "$SSHD_CONFIG" usepam)
      case "$st" in
        L | LK) if [ "$pam" = no ]; then die "root 这个账号是锁着的，而这台服务器的 SSH 没有开 PAM：这种情况下放了公钥 root 也登不进来。请改用「密码」方式（会给 root 设密码，账号随之解锁）。没有动"; fi ;;
      esac
      # 公钥有一把不对就一把都不加（do_ssh_key 自己先整体检查）
      TARGET_USER=root SSH_PUBKEYS=$keys SSH_PUBKEY="" do_ssh_key >/dev/null
      note "公钥已经放进 root 的 authorized_keys"
      # 现在要是连密码都允许（yes），就不动它：改成「只许密钥」会让正在靠密码登 root 的人进不来，那不是这条命令该做的事
      if [ "$(sshd_opt_of "$SSHD_CONFIG" permitrootlogin)" = yes ]; then
        ROOT_LOGIN_BAK=""
      else
        root_login_set prohibit-password
      fi
      if [ -n "$ROOT_LOGIN_BAK" ]; then note "SSH 已经允许 root 用密钥登录（密码仍然不行；原来的配置备份在 ${ROOT_LOGIN_BAK}）"; else note "SSH 本来就允许 root 登录，配置没有动"; fi
      root_login_allowusers
      note "接下来：在 Qimen 里把这台服务器的连接的用户名改成 root（登录方式用私钥），连一次看通不通"
      ;;
    password)
      [ "${#pw}" -ge 6 ] || die "root 的密码至少 6 位。没有动"
      if [ "$(ssh_pwauth_of "$SSHD_CONFIG")" = no ]; then
        die "这台服务器的 SSH 不允许密码登录（只能用私钥），给 root 设了密码也登不进来。请改用「密钥」方式。没有动"
      fi
      printf 'root:%s\n' "$pw" | chpasswd || die "给 root 设密码失败（密码太简单被系统拒绝了？）。SSH 的配置没有动"
      note "root 的密码已经设好（原来是锁着的话，现在解开了）"
      root_login_set yes
      if [ -n "$ROOT_LOGIN_BAK" ]; then note "SSH 已经允许 root 用密码登录（原来的配置备份在 ${ROOT_LOGIN_BAK}）"; else note "SSH 本来就允许 root 用密码登录，配置没有动"; fi
      root_login_allowusers
      note "!! root 能用密码从网络上登录之后，会有人不停地来猜密码：密码要够长够乱；能用密钥就尽量用「密钥」方式"
      note "接下来：在 Qimen 里把这台服务器的连接的用户名改成 root、密码填刚设的，连一次看通不通"
      ;;
    off)
      [ -n "$me" ] && [ "$me" != root ] || die "Qimen 这次就是用 root 登录这台服务器的：关掉 root 登录，Qimen 自己就再也进不来了。先把连接改成用普通账号登录（要有 sudo 权限）、确认连得上，再来关。没有动"
      root_login_set no
      if [ -n "$ROOT_LOGIN_BAK" ]; then note "SSH 已经不让 root 登录（原来的配置备份在 ${ROOT_LOGIN_BAK}）"; else note "SSH 本来就不让 root 登录，没有动"; fi
      note "root 的公钥和密码都没有动（只是 SSH 不让它进来）。已经连着的 root 会话不受影响"
      ;;
    *) die "「方式」只能是 key（密钥）/ password（密码）/ off（关闭），现在是「${mode}」" ;;
  esac
}

# ---------------------------------------------------------------- 自定义脚本
# 直接运行用户给的脚本（内容经环境变量送来、写到临时文件再执行，不出现在命令行上）。
do_custom() {
  local s=${CUSTOM_SCRIPT:-} tmp rc=0 lines
  [ -n "$s" ] || die "没有填要执行的脚本。没有动"
  lines=$(printf '%s\n' "$s" | grep -c . || true)
  state_dir
  tmp=$STATE/custom.sh
  ( umask 077; printf '%s\n' "$s" >"$tmp" ) || die "写临时脚本失败"
  note "开始执行自定义脚本：${lines} 行"
  bash "$tmp" || rc=$?
  rm -f "$tmp"
  [ "$rc" = 0 ] || die "自定义脚本失败（退出码 ${rc}）。前面的改动都已经落在服务器上了"
  note "自定义脚本执行完毕"
}

# ---------------------------------------------------------------- 重启 / 关机
# 2 秒后才真的做：这次执行的输出和「已安排」先送回去，SSH 通道正常关闭；
# 子进程用 setsid 脱离会话（没有 setsid 用 nohup），连接断开不会把它带走。
do_power() {
  local kind=$1 word cmd
  case "$kind" in
    reboot)
      word="重启"
      if command -v systemctl >/dev/null 2>&1; then cmd="systemctl reboot"; else cmd="shutdown -r now"; fi ;;
    poweroff)
      word="关机"
      if command -v systemctl >/dev/null 2>&1; then cmd="systemctl poweroff"; else cmd="shutdown -h now"; fi ;;
    *) die "do_power：不认识的「${kind}」" ;;
  esac
  if command -v setsid >/dev/null 2>&1; then
    setsid sh -c "sleep 2; ${cmd}" </dev/null >/dev/null 2>&1 &
  else
    nohup sh -c "sleep 2; ${cmd}" </dev/null >/dev/null 2>&1 &
  fi
  note "已安排${word}：2 秒后这台服务器会${word}，Qimen 的连接会断开"
  if [ "$kind" = reboot ]; then
    note "重启一般要一两分钟：等一会儿再重新连接这台服务器"
  else
    note "关机之后要手动（或者去云控制台）开机才能再用"
  fi
}

# ---------------------------------------------------------------- 自定义软件源文件
# 用户给一个源文件，放到 sources.list.d / yum.repos.d 下并刷新索引；刷不动就改回去。
do_repo_file() {
  need_family
  local f=${REPO_FILE:-} name=${REPO_FILE_NAME:-} src dst bk had=0
  [ -n "$f" ] || die "没有选自定义源文件。什么都没有做"
  src=$STATE/upload/$f
  [ -s "$src" ] || die "找不到传上来的源文件 ${src}"
  if [ -z "$name" ]; then
    if [ "$OS_FAMILY" = debian ]; then name=qimen-custom.list; else name=qimen-custom.repo; fi
  fi
  case "$name" in '' | *[!A-Za-z0-9._-]*) die "源文件名「${name}」只能用字母、数字、点、横线和下划线" ;; esac
  if [ "$OS_FAMILY" = debian ]; then
    dst=$R/etc/apt/sources.list.d/$name
    case "$name" in *.list | *.sources) ;; *) dst=$dst.list ;; esac
  else
    dst=$R/etc/yum.repos.d/$name
    case "$name" in *.repo) ;; *) dst=$dst.repo ;; esac
  fi
  mkdir -p "$(dirname "$dst")"
  if [ -f "$dst" ]; then
    had=1
    state_dir
    bk=$STATE/repo-file-backup/$(stamp)/$(basename "$dst")
    mkdir -p "$(dirname "$bk")"
    cp -p "$dst" "$bk"
  fi
  cat "$src" >"$dst" || die "写源文件失败：${dst}"
  if pkg_refresh; then
    note "已放好自定义源 ${dst}，刷新索引成功"
    if [ "$had" = 1 ]; then note "原来那份备份在 ${bk}"; fi
    return 0
  fi
  if [ "$had" = 1 ]; then cat "$bk" >"$dst"; else rm -f "$dst"; fi
  die "自定义源用不了（刷新索引失败），已经改回去了"
}

# ---------------------------------------------------------------- 防火墙：预设服务、限来源、列出、关闭
fw_service_ports() { # 把 http / https / mysql 这样的名字换成「端口/协议」
  local s p ports
  for s in $1; do
    case "$s" in
      http) echo 80/tcp ;;
      https) echo 443/tcp ;;
      ssh | sftp)
        # 以 sshd 现在实际用的端口为准（改过端口的服务器上不是 22）
        if ports=$(sshd_ports); then
          for p in $ports; do echo "$p/tcp"; done
        else
          echo 22/tcp
        fi
        ;;
      mysql | mariadb) echo 3306/tcp ;;
      postgres | postgresql) echo 5432/tcp ;;
      redis) echo 6379/tcp ;;
      mqtt) echo 1883/tcp ;;
      mqtts) echo 8883/tcp ;;
      kafka) echo 9092/tcp ;;
      rabbitmq) echo 5672/tcp ;;
      dns) echo 53/udp ;;
      http-alt) echo 8080/tcp ;;
      *) die "不认识的预设服务「${s}」（可用：http https ssh sftp mysql mariadb postgres redis mqtt mqtts kafka rabbitmq dns http-alt）" ;;
    esac
  done
}
# 收集这次要放行（或关闭）的端口：预设服务 + 自定义端口
fw_wanted() {
  local list="" p
  if [ -n "${FIREWALL_SERVICES:-}" ]; then
    list=$(fw_service_ports "$FIREWALL_SERVICES") || exit 1
  fi
  for p in ${FIREWALL_PORTS:-}; do list="$list $(fw_ports "$p")" || exit 1; done
  printf '%s\n' $list | awk NF
}
# 带来源限制的放行：只让 FIREWALL_FROM 里的网段 / 地址访问这些端口
fw_check_from() {
  case "$1" in '' | *[!0-9./:a-fA-F]*) die "限来源的写法不对（写 10.0.0.0/8 或 192.168.1.10 这样）：${1}。没有动" ;; esac
}
# SSH 现在用着的端口：sshd 配置的 + 这次连接进来的那个。一个都查不出来返回非 0
fw_ssh_ports() {
  local out="" p
  out=$(sshd_ports) || out=""
  p=${SSH_CONNECTION:-}
  p=${p##* }
  if is_port "$p"; then out="$out $p"; fi
  if is_port "${QIMEN_NODE_SSH_PORT:-}"; then out="$out $QIMEN_NODE_SSH_PORT"; fi
  out=$(echo $out)
  [ -n "$out" ] || return 1
  echo "$out"
}
# 「端口/协议」（可以是范围）包不包含某个 tcp 端口
fw_covers() {
  local port=${1%%/*}
  [ "${1#*/}" = tcp ] || return 1
  case "$port" in
    *-*) [ "$2" -ge "${port%%-*}" ] && [ "$2" -le "${port#*-}" ] ;;
    *) [ "$port" = "$2" ] ;;
  esac
}
fw_ufw_spec() { echo "$1" | tr - :; } # ufw 的范围用冒号：8000-8010/tcp → 8000:8010/tcp
# 这个端口现在是不是对所有来源开着
fw_is_open() {
  case "$1" in
    firewalld) firewall-cmd -q --permanent --query-port="$2" 2>/dev/null ;;
    ufw) ufw status 2>/dev/null | awk -v t="$(fw_ufw_spec "$2")" '$1 == t && $2 == "ALLOW" && $3 == "Anywhere" { f = 1 } END { exit f ? 0 : 1 }' ;;
    *) return 1 ;;
  esac
}
# firewalld 里这个端口的限来源规则（原样，一行一条）；给了来源就只要那个来源的。
# firewalld 列出来的写法带引号（port="80"），我们加的时候不带，两种都认
fw_rich_lines() {
  firewall-cmd --permanent --list-rich-rules 2>/dev/null | awk -v port="${1%%/*}" -v proto="${1#*/}" -v src="${2:-}" '
    {
      line = $0; gsub(/"/, "", line); line = line " "
      if (index(line, " port port=" port " ") == 0 || index(line, " protocol=" proto " ") == 0) next
      if (src != "" && index(line, " source address=" src " ") == 0) next
      print
    }' || true
}
# ufw 里这个端口都对哪些来源开着（不含「所有来源」）
fw_ufw_sources() {
  ufw status 2>/dev/null | awk -v t="$(fw_ufw_spec "$1")" '$1 == t && $2 == "ALLOW" && $3 != "Anywhere" { print $3 }' || true
}
fw_ufw_has_source() { # 端口/协议 来源
  ufw status 2>/dev/null | awk -v t="$(fw_ufw_spec "$1")" -v s="$2" '$1 == t && $2 == "ALLOW" && $3 == s { f = 1 } END { exit f ? 0 : 1 }'
}
# 带来源限制的放行：只让某个网段 / 地址访问这些端口
fw_allow_from() {
  local kind=$1 cidr=$2 list=$3 p
  [ -n "$list" ] || return 0
  fw_check_from "$cidr"
  case "$kind" in
    firewalld)
      for p in $list; do
        firewall-cmd -q --permanent --add-rich-rule="rule family=ipv4 source address=$cidr port port=${p%%/*} protocol=${p#*/} accept" || die "防火墙（firewalld）放行 ${p}（来源 ${cidr}）失败"
      done
      firewall-cmd -q --reload || die "防火墙（firewalld）重新加载失败"
      ;;
    ufw)
      for p in $list; do
        ufw allow from "$cidr" to any port "$(fw_ufw_spec "${p%%/*}")" proto "${p#*/}" >/dev/null || die "防火墙（ufw）放行 ${p}（来源 ${cidr}）失败"
      done
      ;;
  esac
}
# 收回「对所有来源放行」
fw_close_open() {
  case "$1" in
    firewalld) firewall-cmd -q --permanent --remove-port="$2" ;;
    ufw) ufw delete allow "$(fw_ufw_spec "$2")" >/dev/null ;;
  esac
}

do_fw_list() {
  local kind
  kind=$(fw_kind)
  case "$kind" in
    none) note "防火墙没在运行（firewalld 和 ufw 都没开）" ;;
    firewalld)
      note "firewalld 在运行"
      note "放行的端口：$(firewall-cmd --list-ports 2>/dev/null || echo 查不出来)"
      note "放行的服务：$(firewall-cmd --list-services 2>/dev/null || echo 查不出来)"
      note "限来源的规则："
      firewall-cmd --list-rich-rules 2>/dev/null | sed 's/^/  /' || note "  查不出来"
      ;;
    ufw)
      note "ufw 在运行"
      ufw status 2>/dev/null || note "查不出来"
      ;;
  esac
}

# 关闭端口。没填「只允许这些来源」= 把这个端口的放行全部去掉（所有来源的那条 + 限来源的那些）；
# 填了 = 只去掉这几个来源的。SSH 在用的端口不让关。做完再查一遍，没去掉的如实报出来
do_fw_close() {
  local kind list p sp ssh from src line removed="" absent="" left="" did
  list=$(fw_wanted)
  [ -n "$list" ] || die "没有填要关闭的端口。什么都没有做"
  for from in ${FIREWALL_FROM:-}; do fw_check_from "$from"; done
  kind=$(fw_kind)
  if [ "$kind" = none ]; then
    note "防火墙没在运行，没有要关的"
    return 0
  fi
  ssh=$(fw_ssh_ports) || die "查不出 SSH 现在用的端口，不敢动防火墙里的端口（怕把自己关在外面）。没有动"
  for p in $list; do
    for sp in $ssh; do
      if fw_covers "$p" "$sp"; then
        die "${p} 包含 SSH 正在用的端口 ${sp}，关了它就连不上这台服务器了。没有动（要换 SSH 端口请用「SSH 加新端口 / 关掉旧 SSH 端口」）"
      fi
    done
  done
  for p in $list; do
    did=0
    case "$kind" in
      firewalld)
        if [ -z "${FIREWALL_FROM:-}" ]; then
          if fw_is_open "$kind" "$p"; then
            firewall-cmd -q --permanent --remove-port="$p" || true
            did=1
          fi
        fi
        # 没填来源 = 这个端口所有限来源的规则都去掉（用一个占位让循环走一遍）
        for from in ${FIREWALL_FROM:-ALL}; do
          if [ "$from" = ALL ]; then from=""; fi
          while IFS= read -r line; do
            [ -n "$line" ] || continue
            firewall-cmd -q --permanent --remove-rich-rule="$line" || true
            did=1
          done <<EOF_RULES
$(fw_rich_lines "$p" "$from")
EOF_RULES
        done
        ;;
      ufw)
        if [ -z "${FIREWALL_FROM:-}" ]; then
          if fw_is_open "$kind" "$p"; then
            ufw delete allow "$(fw_ufw_spec "$p")" >/dev/null 2>&1 || true
            did=1
          fi
          src=$(fw_ufw_sources "$p")
        else
          src=$FIREWALL_FROM
        fi
        for from in $src; do
          if fw_ufw_has_source "$p" "$from"; then
            ufw delete allow from "$from" to any port "$(fw_ufw_spec "${p%%/*}")" proto "${p#*/}" >/dev/null 2>&1 || true
            did=1
          fi
        done
        ;;
    esac
    if [ "$did" = 1 ]; then removed="$removed $p"; else absent="$absent $p"; fi
  done
  if [ "$kind" = firewalld ]; then firewall-cmd -q --reload || die "防火墙（firewalld）重新加载失败"; fi
  # 再查一遍：说「已移除」之前要确认真的没有了
  for p in $list; do
    if [ -z "${FIREWALL_FROM:-}" ]; then
      if fw_is_open "$kind" "$p"; then left="$left $p"; continue; fi
      case "$kind" in
        firewalld) if [ -n "$(fw_rich_lines "$p")" ]; then left="$left $p"; fi ;;
        ufw) if [ -n "$(fw_ufw_sources "$p")" ]; then left="$left $p"; fi ;;
      esac
    else
      for from in $FIREWALL_FROM; do
        case "$kind" in
          firewalld) if [ -n "$(fw_rich_lines "$p" "$from")" ]; then left="$left $p（来源${from}）"; fi ;;
          ufw) if fw_ufw_has_source "$p" "$from"; then left="$left $p（来源${from}）"; fi ;;
        esac
      done
    fi
  done
  if [ -n "$removed" ]; then note "已在 ${kind} 里移除：${removed# }${FIREWALL_FROM:+（只移除了来源 ${FIREWALL_FROM} 的规则）}"; fi
  if [ -n "$absent" ]; then note "本来就没有放行：${absent# }"; fi
  if [ -n "$left" ]; then die "没有移除干净，这些还开着：${left# }（用「列出防火墙规则」看一下现在的规则）"; fi
}

# ---------------------------------------------------------------- SSH：常用选项（写 drop-in，不动主配置）
# 所有选项集中在 /etc/ssh/sshd_config.d/10-qimen.conf 里；一项都不填再执行一次 = 删掉这个文件、恢复默认。
# 把「设置 SSH 选项」动过的那个文件放回去：有备份就用备份，没有（原来就没这个文件）就删掉
sshd_options_restore() {
  if [ -n "$2" ]; then cat "$2" >"$1"; else rm -f "$1"; fi
}
do_sshd() {
  local f=$R/etc/ssh/sshd_config.d/10-qimen.conf tmp bk="" n line all k want got miss="" body where target empty
  case "${SSH_PERMIT_ROOT_LOGIN:-default}" in
    default | yes | prohibit-password | no) ;;
    *) die "「root 登录」只能是 默认 / 允许 / 只允许密钥 / 禁止" ;;
  esac
  for n in SSH_MAX_AUTH_TRIES SSH_LOGIN_GRACE_TIME SSH_CLIENT_ALIVE_INTERVAL SSH_CLIENT_ALIVE_COUNT_MAX; do
    case "${!n:-}" in '' | *[!0-9]*) [ -z "${!n:-}" ] || die "「${n}」要填数字（现在是「${!n}」）" ;; esac
  done
  case "${SSH_ALLOW_TCP_FORWARDING:-default}" in
    default | yes | no) ;;
    *) die "「允许端口转发」只能是 默认 / 允许 / 禁止" ;;
  esac
  if [ -n "${SSH_EXTRA:-}" ]; then
    # sshd 的「选项 值」和「选项=值」两种写法都要拦
    # 不用「printf | grep -q」：grep 一找到就退出，管道在 pipefail 下可能算失败，该拦的就漏过去了
    if grep -Eiq '^[[:space:]]*port([[:space:]]|=|$)' <<EOF_EXTRA
$SSH_EXTRA
EOF_EXTRA
    then
      die "自定义 SSH 选项里不要写 Port（端口用「SSH 加新端口 / 关掉旧 SSH 端口」来管）。没有动"
    fi
    if grep -Eiq '^[[:space:]]*(match|include)([[:space:]]|=|$)' <<EOF_EXTRA
$SSH_EXTRA
EOF_EXTRA
    then
      die "自定义 SSH 选项里不要写 Match / Include（会影响整份配置的结构）。没有动"
    fi
  fi
  state_dir
  body=$STATE/sshd-options.body
  {
    case "${SSH_PERMIT_ROOT_LOGIN:-default}" in default) ;; *) echo "PermitRootLogin ${SSH_PERMIT_ROOT_LOGIN}" ;; esac
    if [ -n "${SSH_MAX_AUTH_TRIES:-}" ]; then echo "MaxAuthTries ${SSH_MAX_AUTH_TRIES}"; fi
    if [ -n "${SSH_LOGIN_GRACE_TIME:-}" ]; then echo "LoginGraceTime ${SSH_LOGIN_GRACE_TIME}"; fi
    if [ -n "${SSH_CLIENT_ALIVE_INTERVAL:-}" ]; then echo "ClientAliveInterval ${SSH_CLIENT_ALIVE_INTERVAL}"; fi
    if [ -n "${SSH_CLIENT_ALIVE_COUNT_MAX:-}" ]; then echo "ClientAliveCountMax ${SSH_CLIENT_ALIVE_COUNT_MAX}"; fi
    case "${SSH_ALLOW_TCP_FORWARDING:-default}" in default) ;; *) echo "AllowTcpForwarding ${SSH_ALLOW_TCP_FORWARDING}" ;; esac
    if [ -n "${SSH_EXTRA:-}" ]; then
      printf '%s\n' "$SSH_EXTRA" | while IFS= read -r line; do
        line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
        case "$line" in '' | \#*) ;; *) echo "$line" ;; esac
      done
    fi
  } >"$body" || die "写临时文件失败"
  # 写到哪：主配置读 sshd_config.d 的（新系统）单独放一个文件，不碰主配置；
  # 不读的（CentOS 7 / 8、Debian 10、Ubuntu 18.04——CentOS 8 的 OpenSSH 8.0 连 Include 这个写法都没有）
  # 写进主配置最前面 Qimen 自己的一段里（夹在两行标记之间，重新执行整段替换，不碰别的行）
  if grep -Eiq '^[[:space:]]*include[[:space:]=].*sshd_config\.d' "$SSHD_CONFIG" 2>/dev/null; then
    where=dropin
    target=$f
    mkdir -p "$(dirname "$f")"
  else
    where=main
    target=$SSHD_CONFIG
    [ -f "$target" ] || { rm -f "$body"; die "找不到 SSH 的主配置 /etc/ssh/sshd_config。没有动"; }
  fi
  tmp=$STATE/sshd-options.new
  if [ "$where" = dropin ]; then
    if [ -s "$body" ]; then { echo "# 由 Qimen 的「SSH 选项」写入；改参数后重新执行会整段替换"; cat "$body"; } >"$tmp"; else : >"$tmp"; fi
  else
    {
      if [ -s "$body" ]; then
        echo "# >>> qimen ssh"
        echo "# 由 Qimen 的「设置 SSH 选项」写入；改参数后重新执行会整段替换。放在最前面：sshd 对同一项以先出现的为准"
        cat "$body"
        echo "# <<< qimen ssh"
      fi
      awk '/^# >>> qimen ssh/ { skip = 1; next } /^# <<< qimen ssh/ { skip = 0; next } !skip { print }' "$target"
    } >"$tmp"
  fi
  chmod 600 "$tmp"
  empty=0
  if [ ! -s "$body" ]; then empty=1; fi
  rm -f "$body"
  # 和现在的一样就不动
  if [ -f "$target" ] && cmp -s "$tmp" "$target"; then
    rm -f "$tmp"
    if [ "$empty" = 1 ]; then note "没有填 SSH 选项，没有动"; else note "SSH 选项和现在的一样，没有动"; fi
    return 0
  fi
  if [ "$empty" = 1 ] && [ "$where" = dropin ] && [ ! -f "$target" ]; then
    rm -f "$tmp"
    note "没有填 SSH 选项，没有动"
    return 0
  fi
  if [ -f "$target" ]; then bk=$STATE/sshd-options.$(stamp); cp -p "$target" "$bk"; fi
  if [ "$empty" = 1 ] && [ "$where" = dropin ]; then rm -f "$target"; else cat "$tmp" >"$target"; fi
  rm -f "$tmp"
  if ! sshd -t -f "$SSHD_CONFIG" >/dev/null 2>&1; then
    sshd_options_restore "$target" "$bk"
    die "这些 SSH 选项 sshd 不接受（检查拼写和取值），已经改回去了"
  fi
  # 写进去不等于生效：sshd 以先出现的为准，主配置或别的文件里更靠前的设置会盖过它。拿 sshd 自己算出来的结果核对
  all=$(sshd -T -f "$SSHD_CONFIG" 2>/dev/null) || all=""
  for n in "permitrootlogin:${SSH_PERMIT_ROOT_LOGIN:-default}" "maxauthtries:${SSH_MAX_AUTH_TRIES:-}" "logingracetime:${SSH_LOGIN_GRACE_TIME:-}" \
    "clientaliveinterval:${SSH_CLIENT_ALIVE_INTERVAL:-}" "clientalivecountmax:${SSH_CLIENT_ALIVE_COUNT_MAX:-}" "allowtcpforwarding:${SSH_ALLOW_TCP_FORWARDING:-default}"; do
    k=${n%%:*}
    want=${n#*:}
    case "$want" in '' | default) continue ;; esac
    got=$(printf '%s\n' "$all" | awk -v k="$k" 'tolower($1) == k { print $2; exit }')
    # 老版本把 prohibit-password 叫 without-password
    if [ "$k" = permitrootlogin ] && [ "$want" = prohibit-password ] && [ "$got" = without-password ]; then continue; fi
    if [ "$got" != "$want" ]; then miss="$miss ${k}（想要 ${want}，实际 ${got:-查不出来}）;"; fi
  done
  if [ -n "$miss" ]; then
    sshd_options_restore "$target" "$bk"
    die "写进去了但没有生效（主配置或别的文件里更靠前的设置盖过了它）：${miss} 已经改回去了，SSH 没有受影响"
  fi
  if ! ssh_reload; then
    sshd_options_restore "$target" "$bk"
    ssh_reload || true
    die "SSH 服务重新加载失败，已经改回去了"
  fi
  if [ "$empty" = 1 ]; then
    if [ "$where" = dropin ]; then note "SSH 选项全部恢复默认（删掉了 ${f}）"; else note "SSH 选项全部恢复默认（去掉了主配置里 Qimen 写的那一段；原来的备份在 ${bk}）"; fi
    return 0
  fi
  if [ "$where" = dropin ]; then
    note "SSH 选项已生效（写在 ${f}）"
    sed 's/^/  /' "$f"
  else
    note "SSH 选项已生效。这台服务器的 SSH 不读 sshd_config.d 目录，所以写在主配置 /etc/ssh/sshd_config 最前面 Qimen 自己的那一段里（别的行没有动；原来的备份在 ${bk}）"
    awk '/^# >>> qimen ssh/ { on = 1; next } /^# <<< qimen ssh/ { on = 0 } on && !/^#/ { print "  " $0 }' "$target"
  fi
}

# ---------------------------------------------------------------- 系统：swap / sysctl / limits / hosts
# 建 swap 文件：fallocate 快（瞬间完成），dd 慢但到处都认
swap_create() {
  rm -f "$1"
  if [ "$3" = fallocate ]; then
    command -v fallocate >/dev/null 2>&1 || return 1
    fallocate -l "${2}M" "$1" 2>/dev/null || { rm -f "$1"; return 1; }
  else
    dd if=/dev/zero of="$1" bs=1M count="$2" 2>/dev/null || { rm -f "$1"; return 1; }
  fi
  chmod 600 "$1"
  mkswap "$1" >/dev/null 2>&1 || { rm -f "$1"; return 1; }
}
do_swap() {
  local size=${SWAP_SIZE:-} f=$R/swapfile_qimen want=0 n cur on=0
  case "$size" in
    '') die "没有填 swap 大小。什么都没有做" ;;
    0 | off | no) ;;
    *) case "$size" in *[!0-9MGmg]*) die "swap 大小写法不对（写成 4G / 512M，或者 0 关掉）：现在是「${size}」" ;; esac
       n=${size%[GgMm]}
       is_uint "$n" || die "swap 大小写法不对：${size}"
       case "$size" in *[Gg]) want=$((n * 1024)) ;; *) want=$n ;; esac ;;
  esac
  if [ -e "$f" ] && swapon -s 2>/dev/null | awk -v f="$f" '$1 == f { hit = 1 } END { exit hit ? 0 : 1 }'; then on=1; fi
  if [ "$want" = 0 ]; then
    if [ "$on" = 1 ]; then swapoff "$f" || die "关不掉 swap（${f}）"; note "swap 已关闭"; fi
    if [ -f "$f" ]; then rm -f "$f"; note "swap 文件已删除（${f}）"; fi
    if [ -f "$R/etc/fstab" ] && grep -q 'qimen-swap' "$R/etc/fstab"; then
      grep -v 'qimen-swap' "$R/etc/fstab" >"$R/etc/fstab.qimen" 2>/dev/null || true
      cat "$R/etc/fstab.qimen" >"$R/etc/fstab"
      rm -f "$R/etc/fstab.qimen"
      note "已从 /etc/fstab 里去掉"
    fi
    return 0
  fi
  [ "$want" -ge 64 ] || die "swap 至少 64M（现在是 ${size}）"
  if [ -f "$f" ]; then
    cur=$(du -m "$f" 2>/dev/null | awk '{print $1}')
    if [ "$cur" = "$want" ]; then
      if [ "$on" = 1 ]; then note "swap 文件已经是 ${size}（${f}）"; fi
    else
      if [ "$on" = 1 ]; then swapoff "$f" || die "改大小前停不掉旧的 swap"; on=0; fi
      rm -f "$f"
    fi
  fi
  if [ ! -f "$f" ]; then
    swap_create "$f" "$want" fallocate || swap_create "$f" "$want" dd || die "建 swap 文件失败（磁盘空间不够？）"
  fi
  if [ "$on" != 1 ]; then
    if ! swapon "$f" 2>/dev/null; then
      # 老内核上的 XFS（CentOS 7 默认就是）不认 fallocate 出来的文件：老老实实用 dd 写一遍再试。
      # 上次失败留下的文件也走这里，不会卡在「文件在、却挂不上」
      note "这个 swap 文件挂不上（老内核的 XFS 不认快速分配出来的文件），改用 dd 重建，要等一会儿"
      swap_create "$f" "$want" dd || die "重建 swap 文件失败（磁盘空间不够？）"
      swapon "$f" || { rm -f "$f"; die "swapon 还是失败，swap 文件已经删掉"; }
    fi
  fi
  if ! grep -q "qimen-swap" "$R/etc/fstab" 2>/dev/null; then
    printf '%s none swap sw 0 0 # qimen-swap\n' "${f#"$R"}" >>"$R/etc/fstab"
    note "已写进 /etc/fstab（开机自动挂上）"
  fi
  note "swap 已启用：${size}（${f}）"
}

do_sysctl_extra() {
  local f=$R/etc/sysctl.d/99-qimen-extra.conf line k bad="" tmp=$R/etc/sysctl.d/99-qimen-extra.conf.qimen-new
  mkdir -p "$(dirname "$f")"
  if [ -z "${SYSCTL_EXTRA:-}" ]; then
    if [ -f "$f" ]; then rm -f "$f"; note "自定义内核参数已清空（删掉了 ${f}）"; else note "没有自定义内核参数，没有动"; fi
    return 0
  fi
  {
    echo "# 由 Qimen 的「自定义内核参数」写入；改参数后重新执行会整段替换"
    printf '%s\n' "$SYSCTL_EXTRA" | while IFS= read -r line; do
      line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
      if [ -n "$line" ]; then echo "$line"; fi
    done
  } >"$tmp" || die "写临时文件失败"
  while IFS= read -r line; do
    line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    [ -n "$line" ] || continue
    case "$line" in \#*) continue ;; esac
    case "$line" in *=*) ;; *) bad="$bad ${line}（缺等号）;" ; continue ;; esac
    k=${line%%=*}
    k=$(printf '%s' "$k" | sed 's/[[:space:]]*$//')
    case "$k" in '' | *[!A-Za-z0-9._-]*) bad="$bad ${line}（键名不对）;" ;; esac
  done <"$tmp"
  if [ -n "$bad" ]; then
    rm -f "$tmp"
    die "自定义内核参数写法不对：${bad}没有动"
  fi
  local out
  cat "$tmp" >"$f"
  rm -f "$tmp"
  if ! out=$(sysctl -q -e -p "$f" 2>&1); then
    die "自定义内核参数没能全部生效（文件留在 ${f}）：$(printf '%s\n' "$out" | head -3)"
  fi
  note "自定义内核参数已生效（${f}）"
}

do_limits() {
  local f=$R/etc/security/limits.d/99-qimen.conf nofile=${LIMITS_NOFILE:-} nproc=${LIMITS_NPROC:-} w=0
  case "$nofile" in '') ;; *[!0-9]*) die "「文件句柄上限」要填数字" ;; *)
    w=1
    # 给所有登录用户设很高的硬上限，有的系统上 sshd 抬不动，pam_limits 会拒绝开会话：SSH 登录后立刻断开（退出码 254）
    [ "$nofile" -le 1048576 ] || die "「文件句柄上限」不要超过 1048576：有的系统上 sshd 抬不动这么高的硬上限，SSH 登录会直接失败（pam_limits: Operation not permitted）"
    ;;
  esac
  case "$nproc" in '') ;; *[!0-9]*) die "「进程数上限」要填数字" ;; *) w=1 ;; esac
  if [ "$w" = 0 ]; then
    if [ -f "$f" ]; then rm -f "$f"; note "资源上限已恢复默认（删掉了 ${f}）"; else note "没有填资源上限，没有动"; fi
    return 0
  fi
  mkdir -p "$(dirname "$f")"
  {
    echo "# 由 Qimen 的「资源上限（limits）」写入"
    if [ -n "$nofile" ]; then echo "* soft nofile $nofile"; echo "* hard nofile $nofile"; fi
    if [ -n "$nproc" ]; then echo "* soft nproc $nproc"; echo "* hard nproc $nproc"; fi
  } >"$f" || die "写 ${f} 失败"
  note "资源上限已写入 ${f}（重新登录后生效）"
  note "提醒：给所有登录用户设很高的硬上限，有的系统上会让 SSH 登录直接失败（pam_limits: Operation not permitted，登录后立刻断开、退出码 254）。真遇到了把 ${f} 删掉就能恢复"
}

do_hosts_extra() {
  local f=$R/etc/hosts new=$R/etc/hosts.qimen-new bad=""
  if [ -n "${HOSTS_EXTRA:-}" ]; then
    printf '%s\n' "$HOSTS_EXTRA" | while IFS= read -r line; do
      line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
      if [ -n "$line" ]; then echo "$line"; fi
    done >"$new" || die "写临时文件失败"
    bad=$(awk '!/^#/ && NF < 2 { print; bad = 1 } END { exit bad ? 1 : 0 }' "$new" || true)
    if [ -n "$bad" ]; then
      rm -f "$new"
      die "自定义 hosts 写法不对（每行「IP 名字…」）：$(printf '%s\n' "$bad" | head -3)"
    fi
  else
    : >"$new"
  fi
  [ -f "$f" ] || touch "$f"
  # 整段替换：去掉上次写的段，再按这次的写回去
  awk 'BEGIN { skip = 0 } /^# >>> qimen hosts/ { skip = 1; next } /^# <<< qimen hosts/ { skip = 0; next } skip { next } { print }' "$f" >"$f.qimen-base"
  if [ -s "$new" ]; then
    { echo "# >>> qimen hosts"; cat "$new"; echo "# <<< qimen hosts"; } >>"$f.qimen-base"
  fi
  cat "$f.qimen-base" >"$f"
  rm -f "$f.qimen-base" "$new"
  if [ -n "${HOSTS_EXTRA:-}" ]; then note "自定义解析已写进 /etc/hosts"; else note "自定义 hosts 已清空"; fi
}

# ---------------------------------------------------------------- 透明大页（THP）
# 关：现在关（sysfs 写 never）+ 开机自动关（systemd 单元 qimen-thp-off.service）。
# 开：恢复内核默认（always），删掉 Qimen 加的那个单元。
do_thp() {
  local mode=$1 cur
  if [ ! -d "$THP_DIR" ]; then
    note "这台服务器的内核没有透明大页（/sys/kernel/mm/transparent_hugepage 不存在），不用动"
    return 0
  fi
  if [ "$mode" = off ]; then
    if [ -w "$THP_DIR/enabled" ]; then echo never >"$THP_DIR/enabled" 2>/dev/null || true; fi
    if [ -w "$THP_DIR/defrag" ]; then echo never >"$THP_DIR/defrag" 2>/dev/null || true; fi
    cur=$(thp_current || true)
    if [ "$cur" != never ]; then die "没关掉：现在还是 ${cur:-查不出来}（内核可能不允许运行时改）。开机自动关闭也没有写"; fi
    if command -v systemctl >/dev/null 2>&1; then
      mkdir -p "$(dirname "$THP_UNIT")"
      cat >"$THP_UNIT" <<'EOF_THP'
# 由 Qimen 的「服务器准备」写入：开机时关掉透明大页（THP）。要去掉请点「打开透明大页（THP）」
[Unit]
Description=Disable transparent hugepage (written by Qimen)
After=sysinit.target local-fs.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo never > /sys/kernel/mm/transparent_hugepage/enabled; echo never > /sys/kernel/mm/transparent_hugepage/defrag'

[Install]
WantedBy=multi-user.target
EOF_THP
      chmod 644 "$THP_UNIT"
      systemctl daemon-reload || die "systemctl daemon-reload 失败，开机自动关闭没有装上（这次已经关了）"
      systemctl enable qimen-thp-off.service >/dev/null 2>&1 || die "设不了开机启动（systemctl enable 失败）：开机后不会自动关。这次已经关了"
      note "透明大页已关闭（现在），并且开机自动关（qimen-thp-off.service）"
    else
      note "透明大页已关闭（现在）。这台服务器没有 systemctl，开机自动关没有装：重启后会恢复"
    fi
  elif [ "$mode" = on ]; then
    if [ -w "$THP_DIR/enabled" ]; then echo always >"$THP_DIR/enabled" 2>/dev/null || true; fi
    if [ -w "$THP_DIR/defrag" ]; then echo always >"$THP_DIR/defrag" 2>/dev/null || true; fi
    if [ -e "$THP_UNIT" ]; then
      if command -v systemctl >/dev/null 2>&1; then
        systemctl disable qimen-thp-off.service >/dev/null 2>&1 || true
        systemctl stop qimen-thp-off.service >/dev/null 2>&1 || true
        systemctl daemon-reload >/dev/null 2>&1 || true
      fi
      rm -f "$THP_UNIT"
      note "透明大页已打开（恢复内核默认 always），开机自动关闭的单元已经删掉"
    else
      note "透明大页已打开（恢复内核默认 always）"
    fi
  else
    die "do_thp：不认识的方式「${mode}」"
  fi
}

# ---------------------------------------------------------------- 清理
# 按勾选的项目做：系统日志上限（journald）、软件包缓存、Docker 的垃圾。数据卷永远不动。
do_cleanup() {
  local items=${CLEAN_ITEMS:-} item max=${JOURNAL_MAX:-500M} out n t
  [ -n "$items" ] || die "没有勾要清理的项目。没有动"
  # 先把勾的项目和写法都校验一遍，有一项不对就什么都不动
  for item in $items; do
    case "$item" in
      journal)
        case "$max" in '' | *[!0-9KMGTPkmg]*) die "「日志最多留多少」写法不对（写成 500M、2G 这样）：${max}。没有动" ;; esac
        case "$max" in [0-9]*) ;; *) die "「日志最多留多少」要以数字开头（如 500M）：${max}。没有动" ;; esac ;;
      pkgcache | docker) ;;
      *) die "不认识的清理项目「${item}」（只能是 journal / pkgcache / docker）。没有动" ;;
    esac
  done
  for item in $items; do
    case "$item" in
      journal)
        if ! command -v journalctl >/dev/null 2>&1; then
          note "这台服务器上没有 journalctl（不是 systemd 的日志），跳过系统日志"
          continue
        fi
        if [ -f "$JOURNALD_CONF" ]; then
          state_dir
          cp -p "$JOURNALD_CONF" "$STATE/journald.conf.$(stamp)"
          if grep -Eq '^[[:space:]]*#?[[:space:]]*SystemMaxUse=' "$JOURNALD_CONF"; then
            awk -v v="SystemMaxUse=$max" 'BEGIN { done = 0 } !done && /^[[:space:]]*#?[[:space:]]*SystemMaxUse=/ { print v; done = 1; next } { print }' "$JOURNALD_CONF" >"$JOURNALD_CONF.qimen-new"
          else
            awk -v v="SystemMaxUse=$max" 'BEGIN { done = 0 } !done && /^[[:space:]]*\[Journal\]/ { print; print v; done = 1; next } { print }' "$JOURNALD_CONF" >"$JOURNALD_CONF.qimen-new"
          fi
          if ! grep -qx "SystemMaxUse=$max" "$JOURNALD_CONF.qimen-new" 2>/dev/null; then rm -f "$JOURNALD_CONF.qimen-new"; die "没找到可以放 SystemMaxUse 的地方（/etc/systemd/journald.conf 的写法不认识），没有改"; fi
          cat "$JOURNALD_CONF.qimen-new" >"$JOURNALD_CONF"
          rm -f "$JOURNALD_CONF.qimen-new"
        else
          mkdir -p "$(dirname "$JOURNALD_CONF")"
          printf '[Journal]\nSystemMaxUse=%s\n' "$max" >"$JOURNALD_CONF"
        fi
        note "已设置系统日志上限：${max}（/etc/systemd/journald.conf 的 SystemMaxUse）"
        if command -v systemctl >/dev/null 2>&1 && systemctl is-active -q systemd-journald 2>/dev/null; then
          systemctl restart systemd-journald || note "!! systemd-journald 重启失败：新上限要等它下次启动才生效"
        fi
        out=$(journalctl --vacuum-size="$max" 2>&1) || out=""
        n=$(printf '%s\n' "$out" | grep -c 'Deleted' || true)
        if [ "${n:-0}" -gt 0 ]; then note "已删掉超出的旧日志（${n} 个文件）"; else note "旧日志没有超出上限，没有要删的"; fi
        ;;
      pkgcache)
        if [ -z "$OS_FAMILY" ]; then
          note "不认识这个系统，软件包缓存没有清"
        else
          if [ "$OS_FAMILY" = debian ]; then apt-get clean || die "清软件包缓存失败（apt-get clean）"
          else "$(pkg_mgr)" clean all || die "清软件包缓存失败（$(pkg_mgr) clean all）"; fi
          note "软件包缓存已清掉（下次装软件要重新下载）"
        fi
        ;;
      docker)
        if ! command -v docker >/dev/null 2>&1; then
          note "这台服务器上没有 Docker，跳过 Docker 清理"
        elif ! systemctl is-active -q docker 2>/dev/null; then
          note "Docker 没在运行，跳过 Docker 清理"
        else
          if is_yes "${DOCKER_PRUNE_ALL:-false}"; then
            out=$(docker system prune -af 2>&1) || die "Docker 清理失败：${out}"
            note "已清理 Docker：停掉的容器、没用的网络、没在用的镜像和构建缓存（数据卷没有动）"
          else
            out=$(docker system prune -f 2>&1) || die "Docker 清理失败：${out}"
            note "已清理 Docker：停掉的容器、没用的网络、悬空镜像和构建缓存（数据卷和没在用的镜像没有动）"
          fi
          t=$(printf '%s\n' "$out" | awk -F': ' '/Total reclaimed space/ { print $2 }' | tail -n 1) || t=""
          if [ -n "$t" ]; then note "腾出来：${t}"; fi
        fi
        ;;
    esac
  done
}

# ---------------------------------------------------------------- 离线：Docker 静态包、系统光盘当软件源、离线软件包
# Docker 官方的静态包（docker-<版本>.tgz）：一个压缩包，里面是 dockerd / containerd / runc / docker 这些可执行文件，
# 所有发行版通用，不依赖软件源。解开放进 /usr/bin，配一个 systemd 单元。
install_docker_static() {
  local tgz=$1 tmp=$STATE/docker-static x n=0
  [ -s "$tgz" ] || die "找不到传上来的 Docker 离线安装包 ${tgz}。没有动"
  state_dir
  rm -rf "$tmp"
  mkdir -p "$tmp"
  tar -xzf "$tgz" -C "$tmp" 2>/dev/null || { rm -rf "$tmp"; die "解不开这个 Docker 离线安装包（要的是官方的静态包 docker-<版本>.tgz）。没有动"; }
  if [ ! -f "$tmp/docker/dockerd" ] || [ ! -f "$tmp/docker/docker" ]; then
    rm -rf "$tmp"
    die "这个包里没有 dockerd / docker（要的是官方的静态包 docker-<版本>.tgz，不是 rpm / deb，也不是镜像包）。没有动"
  fi
  chmod 755 "$tmp"/docker/*
  # 架构不对的话可执行文件根本跑不起来：装之前先试一下
  if ! "$tmp/docker/docker" --version >/dev/null 2>&1; then
    rm -rf "$tmp"
    die "这个包里的程序在这台服务器上跑不起来（这台是 $(uname -m)，包多半是给别的架构的：x86_64 和 aarch64 要分别下载）。没有动"
  fi
  note "安装 Docker（离线安装包 $(basename "$tgz")）…"
  mkdir -p "$R/usr/bin" "$R/etc/systemd/system"
  for x in "$tmp"/docker/*; do
    install -m 0755 "$x" "$R/usr/bin/$(basename "$x")" || die "把 $(basename "$x") 放进 /usr/bin 失败"
    n=$((n + 1))
  done
  rm -rf "$tmp"
  getent group docker >/dev/null 2>&1 || groupadd docker 2>/dev/null || true
  # dockerd 自己带着 containerd 起（没有单独的 containerd 服务）
  cat >"$R/etc/systemd/system/docker.service" <<'EOF_UNIT'
# 由 Qimen 的「安装 Docker」（离线安装包）写入
[Unit]
Description=Docker Application Container Engine
Documentation=https://docs.docker.com
After=network-online.target firewalld.service
Wants=network-online.target

[Service]
Type=notify
ExecStart=/usr/bin/dockerd
ExecReload=/bin/kill -s HUP $MAINPID
LimitNOFILE=infinity
LimitNPROC=infinity
LimitCORE=infinity
TimeoutStartSec=0
Delegate=yes
KillMode=process
Restart=on-failure
StartLimitBurst=3
StartLimitInterval=60s

[Install]
WantedBy=multi-user.target
EOF_UNIT
  systemctl daemon-reload >/dev/null 2>&1 || true
  note "已把 ${n} 个程序放进 /usr/bin，并配好了 docker 服务"
}
# Compose 的单个可执行文件（docker-compose-linux-<架构>）：放进 Docker 找插件的目录，docker compose 就能用
install_compose_file() {
  local src=$1 dir=$R/usr/local/lib/docker/cli-plugins
  [ -s "$src" ] || die "找不到传上来的 Compose 文件 ${src}"
  mkdir -p "$dir"
  install -m 0755 "$src" "$dir/docker-compose" || die "把 Compose 放进 ${dir} 失败"
  note "已把 Compose 放到 /usr/local/lib/docker/cli-plugins/docker-compose"
}

# 把系统安装光盘（ISO 文件，或者光驱 / U 盘这样的设备）挂上当软件源。之后勾了「不能上网」的安装都从它这里装。
# 光盘里的包是装系统时那个版本的，和系统自己配套；只读挂载，不改光盘。
do_offline_repo() {
  need_family
  local iso=${OFFLINE_ISO:-} path=${OFFLINE_ISO_PATH:-} src real opts m=$R$ISO_MOUNT codename comps="" c repos noverify=0 trust="" signed="" keys="" k
  case "${OFFLINE_ISO_NOVERIFY:-false}" in yes | y | true | 1) noverify=1 ;; esac
  if [ -n "$iso" ]; then
    real=/var/lib/qimen/server/offline/$iso
  elif [ -n "$path" ]; then
    case "$path" in /?*) case "$path" in *[!A-Za-z0-9/_.+@-]* | *..*) die "「服务器上的光盘路径」写法不对：${path}" ;; esac ;; *) die "「服务器上的光盘路径」要是绝对路径（如 /root/CentOS-8.iso 或 /dev/sr0）：${path}" ;; esac
    real=$path
  elif iso_repo_ready && [ -n "$(disk_source_of "$ISO_MOUNT")" ]; then
    note "离线软件源已经配好了（挂的是 $(disk_source_of "$ISO_MOUNT")），没有动"
    return 0
  else
    # 什么都没给、又没配过：这不是「成功」，要让用户看到
    die "没有选系统安装光盘：在「系统安装光盘 ISO」里选这台电脑上的 ISO 文件，或者在「服务器上的光盘路径」里填已经在服务器上的 ISO / 光驱。什么都没有做"
  fi
  src=$R$real
  [ -e "$src" ] || die "服务器上找不到 ${real}。没有动"
  # 换一张光盘：先把原来挂着的卸掉
  if [ -n "$(disk_source_of "$ISO_MOUNT")" ]; then
    umount "$ISO_MOUNT" 2>/dev/null || die "原来挂在 ${ISO_MOUNT} 上的光盘卸不下来（有程序正在用它）。没有动"
  fi
  mkdir -p "$m"
  if [ -b "$src" ]; then opts=ro; else opts=loop,ro; fi
  mount -o "$opts" "$src" "$ISO_MOUNT" || die "挂不上 ${real}（上面是 mount 的原话）。它是一张完整的系统安装光盘吗？"
  if [ "$OS_FAMILY" = debian ]; then
    codename=""
    for c in "$m"/dists/*; do
      # 光盘里 stable / unstable 这些是指向真正那个目录的链接
      if [ -d "$c" ] && [ ! -L "$c" ]; then codename=$(basename "$c"); break; fi
    done
    for c in main restricted contrib; do
      if [ -n "$codename" ] && [ -d "$m/dists/$codename/$c" ]; then comps="$comps $c"; fi
    done
    if [ -z "$comps" ]; then
      umount "$ISO_MOUNT" 2>/dev/null || true
      die "这张光盘里没有软件仓库（没有 dists/…/main）。要的是 Debian / Ubuntu 的安装光盘 ISO。没有配置"
    fi
    # 签名：光盘带着签名文件（Ubuntu 的有）就让 apt 照常校验；没有的（Debian 的光盘）校验不了，要用户明确说不校验
    if [ "$noverify" = 1 ]; then
      trust=" [trusted=yes]"; signed="不校验签名（你勾了「不校验签名」）"
    elif [ -f "$m/dists/$codename/Release.gpg" ] || [ -f "$m/dists/$codename/InRelease" ]; then
      trust=""; signed="装软件时校验签名（用系统自带的公钥）"
    else
      umount "$ISO_MOUNT" 2>/dev/null || true
      die "这张光盘没有带签名文件（dists/${codename}/Release.gpg），没法校验里面的软件包是不是原版。确认光盘来源可靠的话，勾上「不校验签名」再点一次。没有配置"
    fi
    mkdir -p "$(dirname "$ISO_REPO_APT")"
    {
      echo "# 由 Qimen 的「配置离线软件源」写入：系统安装光盘。配了它之后，Qimen 装软件只用这一个源"
      echo "deb${trust} file://$ISO_MOUNT $codename${comps}"
    } >"$ISO_REPO_APT"
    repos="${codename}：${comps# }"
  else
    repos=""
    if [ -d "$m/BaseOS/repodata" ]; then
      repos="BaseOS"
      if [ -d "$m/AppStream/repodata" ]; then repos="$repos AppStream"; fi
    elif [ -d "$m/repodata" ]; then
      repos="."
    else
      umount "$ISO_MOUNT" 2>/dev/null || true
      die "这张光盘里没有软件仓库（没有 repodata）。要的是完整的安装光盘（DVD ISO），不是 boot / netinstall 那种只有几百 MB 的。没有配置"
    fi
    # 签名：用系统自带的发行版公钥（/etc/pki/rpm-gpg/）校验光盘里的包；系统里没有公钥就校验不了，要用户明确说不校验
    keys=""
    for k in "$R"/etc/pki/rpm-gpg/RPM-GPG-KEY-*; do
      if [ -f "$k" ]; then keys="$keys file://${k#"$R"}"; fi
    done
    if [ "$noverify" = 1 ]; then
      keys=""; signed="不校验签名（你勾了「不校验签名」）"
    elif [ -n "$keys" ]; then
      signed="装软件时校验签名（用系统自带的公钥）"
    else
      umount "$ISO_MOUNT" 2>/dev/null || true
      die "这台服务器上没有系统自带的签名公钥（/etc/pki/rpm-gpg/ 是空的），没法校验光盘里的软件包是不是原版。确认光盘来源可靠的话，勾上「不校验签名」再点一次。没有配置"
    fi
    mkdir -p "$(dirname "$ISO_REPO_RPM")"
    {
      echo "# 由 Qimen 的「配置离线软件源」写入：系统安装光盘。"
      echo "# enabled=0：平时不参与；Qimen 装软件时点名只用它（--disablerepo=* --enablerepo=qimen-iso*）"
      for c in $repos; do
        if [ "$c" = . ]; then echo "[qimen-iso]"; echo "name=Qimen offline (install media)"; echo "baseurl=file://$ISO_MOUNT"
        else echo "[qimen-iso-$(echo "$c" | tr 'A-Z' 'a-z')]"; echo "name=Qimen offline (install media $c)"; echo "baseurl=file://$ISO_MOUNT/$c"; fi
        echo "enabled=0"
        if [ -n "$keys" ]; then echo "gpgcheck=1"; echo "gpgkey=${keys# }"; else echo "gpgcheck=0"; fi
        echo
      done
    } >"$ISO_REPO_RPM"
    repos=$(echo "$repos" | sed 's/^\.$/整张光盘/')
  fi
  # 当场用它刷新一遍索引：用不了就撤掉，不留一个坏的源
  if ! OFFLINE=true pkg_refresh; then
    rm -f "$ISO_REPO_RPM" "$ISO_REPO_APT"
    umount "$ISO_MOUNT" 2>/dev/null || true
    die "光盘挂上了，但当软件源用不了（刷新索引失败），已经撤掉。光盘和这台服务器的系统版本对得上吗？（也可能是签名校验没过：确认光盘来源可靠的话，可以勾上「不校验签名」再试）"
  fi
  # 开机自动挂上：行尾带标记，重新配置时整行替换；nofail = 光盘文件没了也不耽误开机
  [ -f "$FSTAB" ] || : >"$FSTAB"
  grep -v '# qimen-iso$' "$FSTAB" >"$FSTAB.qimen-new" 2>/dev/null || true
  if [ -s "$FSTAB.qimen-new" ] && [ -n "$(tail -c 1 "$FSTAB.qimen-new")" ]; then echo >>"$FSTAB.qimen-new"; fi
  echo "$real $ISO_MOUNT iso9660 $opts,nofail 0 0 # qimen-iso" >>"$FSTAB.qimen-new"
  cat "$FSTAB.qimen-new" >"$FSTAB"
  rm -f "$FSTAB.qimen-new"
  note "离线软件源已配好：${real} 挂在 ${ISO_MOUNT}（只读，开机自动挂上），可用的仓库：${repos}"
  note "从现在起，这台服务器上「安装常用工具」「对时」这些只从它这里装，不再去连网上的软件源"
  note "签名：${signed}"
  if [ "$noverify" != 1 ]; then note "以后装软件时要是报 GPG / 签名（signature）的错：光盘和系统不是同一家的，或者光盘被改过。确认来源可靠的话，重新点「配置离线软件源」并勾上「不校验签名」"; fi
  note "以后这台服务器能上网了、想改回用网上的源：点「撤掉离线软件源」"
  note "提示：光盘里没有的软件（比如 htop 在 EPEL 里）装不上，要用「安装离线软件包」"
}

# 撤掉离线软件源：卸掉光盘、删掉源文件和开机自动挂载。传上来的光盘文件不删（几个 GB，再配时不用重传）
do_offline_repo_off() {
  need_family
  local had=0
  if [ -n "$(disk_source_of "$ISO_MOUNT")" ]; then
    umount "$ISO_MOUNT" 2>/dev/null || die "挂在 ${ISO_MOUNT} 上的光盘卸不下来（有程序正在用它）。没有动"
    had=1
  fi
  if [ -e "$ISO_REPO_RPM" ] || [ -e "$ISO_REPO_APT" ]; then
    rm -f "$ISO_REPO_RPM" "$ISO_REPO_APT"
    had=1
  fi
  if [ -f "$FSTAB" ] && grep -q '# qimen-iso$' "$FSTAB"; then
    grep -v '# qimen-iso$' "$FSTAB" >"$FSTAB.qimen-new" 2>/dev/null || true
    cat "$FSTAB.qimen-new" >"$FSTAB"
    rm -f "$FSTAB.qimen-new"
    had=1
  fi
  if [ "$had" = 1 ]; then
    note "离线软件源已经撤掉：从现在起装软件走网上的软件源"
    note "传上来的光盘文件还留在 /var/lib/qimen/server/offline/（以后再配不用重传；不要了可以自己删）"
  else
    note "这台服务器上没有配过离线软件源，没有动"
  fi
  case "${OFFLINE:-false}" in yes | y | true | 1) note "!! 参数里还勾着「这台服务器不能上网」：装软件仍然不会去连网上的源，要用网上的源请去掉这个勾" ;; esac
}

# 一个装着 rpm / deb 的压缩包（或者单个 rpm / deb）：传上来，全部装上，不碰任何软件源。
# 包里要带齐依赖——这里不联网，缺的补不了。
do_offline_pkgs() {
  need_family
  local f=${OFFLINE_PKGS:-} src dir=$STATE/offline-pkgs ext list n
  [ -n "$f" ] || die "没有选离线软件包。什么都没有做"
  src=$STATE/offline/$f
  [ -s "$src" ] || die "找不到传上来的离线软件包 ${src}"
  if [ "$OS_FAMILY" = debian ]; then ext=deb; else ext=rpm; fi
  state_dir
  rm -rf "$dir"
  mkdir -p "$dir"
  case "$f" in
    *.rpm | *.deb) cp "$src" "$dir/" ;;
    *.tar | *.tar.gz | *.tgz) tar -xf "$src" -C "$dir" 2>/dev/null || { rm -rf "$dir"; die "解不开 ${f}（要的是 tar 或 tar.gz）。没有动"; } ;;
    *) rm -rf "$dir"; die "离线软件包要是 .tar / .tar.gz / .tgz（里面放着 .${ext} 文件），或者单个 .${ext}。现在是「${f}」" ;;
  esac
  list=$(find "$dir" -type f -name "*.$ext" | sort)
  n=$(printf '%s\n' "$list" | grep -c . || true)
  if [ "$n" = 0 ]; then
    rm -rf "$dir"
    die "这个包里没有 .${ext} 文件（这台服务器是 ${OS_SHOWN}，要的是 .${ext}）。没有动"
  fi
  note "包里有 ${n} 个 .${ext}，开始安装（不联网）…"
  if [ "$OS_FAMILY" = debian ]; then
    # shellcheck disable=SC2086
    DEBIAN_FRONTEND=noninteractive apt-get install -y -o Dir::Etc::sourcelist=/dev/null -o Dir::Etc::sourceparts=- $list || {
      rm -rf "$dir"
      die "没装上（上面是 apt 的原话）。常见原因：包里缺依赖（要把依赖一起放进来），或者包是给别的系统版本的"
    }
  else
    # shellcheck disable=SC2086
    "$(pkg_mgr)" install -y "--disablerepo=*" $list || {
      rm -rf "$dir"
      die "没装上（上面是 $(pkg_mgr) 的原话）。常见原因：包里缺依赖（要把依赖一起放进来），或者包是给别的系统版本的"
    }
  fi
  rm -rf "$dir"
  note "已安装离线软件包里的 ${n} 个包"
}

# ---------------------------------------------------------------- 数据盘：查看 / 挂载 / 卸载
# 几条底线：
#   - 系统盘（上面挂着 / 、/boot，或者有 swap 的那块，连同它的分区）一律不碰；
#   - **只格式化空盘**：设备上已经有文件系统（或者有分区）就不格式化，不管参数怎么填；
#   - 挂载点里已经有东西就不挂（挂上去会把原来的东西盖住，看起来像丢了）；
#   - 永久挂载写 /etc/fstab：用 UUID（盘符会变）、带 nofail（盘坏了 / 拔了也不耽误开机），行尾标 # qimen-disk；
#     改之前备份，写完当场用它挂一次，挂不上就改回去。
FSTAB=$R/etc/fstab
MOUNTS=$R/proc/mounts
disk_dev_ok() { case "$1" in /dev/?*) case "$1" in *[!A-Za-z0-9/_.-]* | *..*) return 1 ;; *) return 0 ;; esac ;; *) return 1 ;; esac; }
# 挂载点：规整的绝对路径
disk_mp_ok() { case "$1" in /?*) case "$1" in *[!A-Za-z0-9/_.-]* | *//* | */ | *..* | */./* | */.) return 1 ;; *) return 0 ;; esac ;; *) return 1 ;; esac; }
# 设备现在挂在哪（一行一个）；挂载点上现在是谁
disk_mounted_at() { awk -v d="$1" '$1 == d { print $2 }' "$MOUNTS" 2>/dev/null || true; }
disk_source_of() { awk -v m="$1" '$2 == m { s = $1 } END { if (s != "") print s }' "$MOUNTS" 2>/dev/null || true; }
# 这块设备（连同它下面的分区 / 逻辑卷）是不是系统在用的：上面挂着 / 、/boot、/boot/efi，或者是 swap
disk_is_system() {
  local out
  out=$(lsblk -nro MOUNTPOINT "$1" 2>/dev/null) || return 1
  printf '%s\n' "$out" | awk '$0 == "/" || $0 == "/boot" || $0 == "/boot/efi" || $0 == "[SWAP]" { f = 1 } END { exit f ? 0 : 1 }'
}
disk_backup_fstab() {
  state_dir
  FSTAB_BAK=$STATE/fstab.$(stamp)
  [ -f "$FSTAB" ] || : >"$FSTAB"
  cp -p "$FSTAB" "$FSTAB_BAK"
}
# fstab 里挂到这个挂载点的那几行（不含注释）
disk_fstab_lines() { awk -v m="$1" '!/^[[:space:]]*#/ && $2 == m' "$FSTAB" 2>/dev/null || true; }

do_disk_list() {
  local out
  note "== 磁盘和分区 =="
  if out=$(lsblk -o NAME,SIZE,TYPE,FSTYPE,MOUNTPOINT,UUID 2>/dev/null); then printf '%s\n' "$out"; else note "!! 列不出来（这台服务器上没有 lsblk）"; fi
  note ""
  note "== 已经挂载的（不含 tmpfs 这类）=="
  if out=$(df -hT -x tmpfs -x devtmpfs -x overlay -x squashfs 2>/dev/null); then printf '%s\n' "$out"; else note "查不出来"; fi
  note ""
  note "== 开机自动挂载（/etc/fstab）=="
  if [ -f "$FSTAB" ]; then
    out=$(grep -v '^[[:space:]]*#' "$FSTAB" | grep . || true)
    if [ -n "$out" ]; then printf '%s\n' "$out"; else note "没有"; fi
  else
    note "没有 /etc/fstab"
  fi
  note ""
  note "带 # qimen-disk 的是 Qimen 加的。要挂哪块盘，就把「磁盘和分区」里它的名字前面加上 /dev/ 填进「设备」（如 /dev/sdb1）"
}

# 给界面的下拉框用（只读）：现在能拿来挂载的设备，每行「设备<TAB>说明」。
# 系统盘、已经挂着的、下面还有分区的整块盘、swap / LVM 成员这些不列——列出来的都是点了就能挂的
do_disk_choices() {
  local out name type size fs n
  out=$(lsblk -rnpo NAME,TYPE 2>/dev/null) || die "列不出磁盘（这台服务器上没有 lsblk）"
  while read -r name type; do
    if [ -z "$name" ] || ! disk_dev_ok "$name"; then continue; fi
    case "$type" in disk | part | lvm | raid* | crypt | mpath) ;; *) continue ;; esac
    if disk_is_system "$name"; then continue; fi
    n=$(lsblk -nro NAME "$name" 2>/dev/null | grep -c . || true)
    if [ "${n:-1}" -gt 1 ]; then continue; fi
    if [ -n "$(disk_mounted_at "$name")" ]; then continue; fi
    fs=$(blkid -s TYPE -o value "$name" 2>/dev/null) || fs=""
    case "$fs" in swap | LVM2_member | linux_raid_member | crypto_LUKS) continue ;; esac
    size=$(lsblk -dno SIZE "$name" 2>/dev/null) || size=""
    size=$(echo $size)
    if [ -n "$fs" ]; then
      printf '%s\t%s　%s　%s（已有文件系统，直接挂，不会格式化）\n' "$name" "$name" "${size:-大小未知}" "$fs"
    else
      printf '%s\t%s　%s　空盘（要在下面选「空盘格式化成」）\n' "$name" "$name" "${size:-大小未知}"
    fi
  done <<EOF_DISKS
$out
EOF_DISKS
}
# 给界面的下拉框用（只读）：现在挂着的数据盘，每行「挂载点<TAB>说明」。系统目录不列
do_disk_mounted() {
  [ -r "$MOUNTS" ] || die "读不到挂载情况（/proc/mounts）"
  awk '$1 ~ /^\/dev\// {
    m = $2
    if (m == "/" || m == "/boot" || m ~ /^\/boot\// || m == "/usr" || m ~ /^\/usr\// || m == "/var" || m == "/etc" || m ~ /^\/(dev|proc|sys|run)(\/|$)/) next
    if (seen[m]++) next
    printf "%s\t%s　← %s（%s）\n", m, m, $1, $3
  }' "$MOUNTS"
}

do_disk_mount() {
  local dev=${DISK_DEVICE:-} mp=${DISK_MOUNT_POINT:-} fmt=${DISK_FORMAT:-none} opts=${DISK_OPTIONS:-defaults} persist=${DISK_PERSIST:-true}
  local type n at src fstype uuid line already=0 mine
  disk_dev_ok "$dev" || die "「设备」要写成 /dev/sdb1 这样（现在是「${dev}」）。先点「查看磁盘」看有哪些。没有动"
  disk_mp_ok "$mp" || die "「挂载点」要是规整的绝对路径，如 /data（现在是「${mp}」）。没有动"
  case "$mp" in
    /boot | /boot/* | /etc | /etc/* | /usr | /usr/* | /bin | /sbin | /lib | /lib64 | /dev | /dev/* | /proc | /proc/* | /sys | /sys/* | /run | /run/*)
      die "不能挂到系统目录 ${mp} 上。数据盘请挂到 /data 这样的目录。没有动" ;;
  esac
  case "$fmt" in none | ext4 | xfs) ;; *) die "「格式化成」只能是 none（不格式化）/ ext4 / xfs，现在是「${fmt}」" ;; esac
  case "$opts" in '' | *[!A-Za-z0-9=,._-]*) die "挂载选项写法不对：${opts}（如 defaults 或 defaults,noatime）" ;; esac
  type=$(lsblk -dno TYPE "$dev" 2>/dev/null) || die "这台服务器上没有 ${dev} 这块设备。先点「查看磁盘」看有哪些。没有动"
  type=$(echo $type)
  case "$type" in
    disk | part | lvm | raid* | crypt | mpath) ;;
    *) die "${dev} 不是能挂载的磁盘或分区（它是 ${type:-认不出来的东西}）。没有动" ;;
  esac
  if disk_is_system "$dev"; then die "${dev} 是系统在用的盘（上面有 / 、/boot 或 swap），不能当数据盘动它。没有动"; fi
  n=$(lsblk -nro NAME "$dev" 2>/dev/null | grep -c . || true)
  if [ "${n:-1}" -gt 1 ]; then die "${dev} 下面还有分区（或逻辑卷），要挂的是其中某一个，不是整块。点「查看磁盘」看它们的名字，把那个填进「设备」。没有动"; fi
  # 现在挂在哪
  at=$(disk_mounted_at "$dev")
  if [ -n "$at" ]; then
    if [ "$(printf '%s\n' "$at" | grep -cxF -- "$mp" || true)" -ge 1 ]; then already=1; else die "${dev} 已经挂在 $(echo $at) 上了。要换地方先点「卸载数据盘」。没有动"; fi
  fi
  src=$(disk_source_of "$mp")
  if [ -n "$src" ] && [ "$already" != 1 ]; then die "${mp} 上已经挂着别的设备（${src}）。换一个挂载点，或者先把它卸掉。没有动"; fi
  # 文件系统：有就用，绝不重新格式化；没有才按参数格式化
  fstype=$(blkid -s TYPE -o value "$dev" 2>/dev/null) || fstype=""
  case "$fstype" in
    swap | LVM2_member | linux_raid_member | crypto_LUKS) die "${dev} 上是 ${fstype}，不是能直接挂载的文件系统。没有动" ;;
  esac
  if [ -z "$fstype" ]; then
    [ "$fmt" != none ] || die "${dev} 上还没有文件系统（是块空盘 / 空分区），挂不上。要用它，把「格式化成」选成 ext4 或 xfs 再执行（盘上现在没有文件系统，所以不会丢数据）。没有动"
    command -v "mkfs.$fmt" >/dev/null 2>&1 || die "这台服务器上没有 mkfs.${fmt}，格式化不了。换一种文件系统，或者先装上工具（xfs 是 xfsprogs，ext4 是 e2fsprogs）。没有动"
    note "${dev} 是空的，格式化成 ${fmt}…"
    # 不加强制的选项：万一上面其实有东西，mkfs 自己会拒绝
    "mkfs.$fmt" -q "$dev" </dev/null || die "格式化 ${dev} 失败（上面是 mkfs 的原话）。没有挂载"
    fstype=$(blkid -s TYPE -o value "$dev" 2>/dev/null) || fstype=""
    [ -n "$fstype" ] || fstype=$fmt
    note "已格式化成 ${fstype}"
  elif [ "$fmt" != none ]; then
    note "${dev} 上已经有文件系统（${fstype}），不格式化，直接挂（格式化会清掉上面的数据，这里不做）"
  fi
  # 挂载点：没有就建；里面有东西就不挂
  if [ "$already" != 1 ]; then
    if [ -e "$R$mp" ] && [ ! -d "$R$mp" ]; then die "${mp} 是个文件，不是目录。没有挂载"; fi
    if [ -d "$R$mp" ] && [ -n "$(ls -A "$R$mp" 2>/dev/null)" ]; then
      die "${mp} 里面已经有东西了。挂上去之后它们会被盖住、看起来像丢了（卸载后才回来）。换一个空目录当挂载点，或者先把里面的东西挪走。没有挂载"
    fi
    mkdir -p "$R$mp"
  fi
  if is_yes "$persist"; then
    uuid=$(blkid -s UUID -o value "$dev" 2>/dev/null) || uuid=""
    [ -n "$uuid" ] || die "查不出 ${dev} 的 UUID，没法写进 /etc/fstab（用盘符写的话，盘符一变就挂错盘）。可以把「开机自动挂载」关掉，先临时挂上。没有动"
    line="UUID=$uuid $mp $fstype $opts,nofail 0 0 # qimen-disk"
    mine=$(disk_fstab_lines "$mp" | grep -c 'qimen-disk' || true)
    if [ -n "$(disk_fstab_lines "$mp" | grep -v 'qimen-disk' || true)" ]; then
      note "/etc/fstab 里已经有挂到 ${mp} 的一行，不是 Qimen 写的，没有动它"
      if [ "$already" != 1 ]; then mount "$mp" || die "按 /etc/fstab 里现有的那一行挂 ${mp} 没挂上（上面是 mount 的原话）"; fi
    elif [ "$mine" -ge 1 ] && [ "$(disk_fstab_lines "$mp")" = "$line" ]; then
      if [ "$already" != 1 ]; then mount "$mp" || die "挂载 ${mp} 失败（上面是 mount 的原话）"; fi
    else
      disk_backup_fstab
      # 先去掉 Qimen 以前给这个挂载点、这块盘写的行，再加新的
      awk -v m="$mp" -v u="UUID=$uuid" '/qimen-disk/ && !/^[[:space:]]*#/ && ($2 == m || $1 == u) { next } { print }' "$FSTAB_BAK" >"$FSTAB"
      if [ -s "$FSTAB" ] && [ -n "$(tail -c 1 "$FSTAB")" ]; then echo >>"$FSTAB"; fi
      echo "$line" >>"$FSTAB"
      if [ "$already" != 1 ] && ! mount "$mp"; then
        cat "$FSTAB_BAK" >"$FSTAB"
        die "按新写的 /etc/fstab 挂 ${mp} 没挂上（上面是 mount 的原话），/etc/fstab 已经改回去"
      fi
      systemctl daemon-reload >/dev/null 2>&1 || true
      note "已写进 /etc/fstab（开机自动挂上；原来的备份在 ${FSTAB_BAK}）：${line}"
    fi
  else
    if [ "$already" != 1 ]; then mount -o "$opts" "$dev" "$mp" || die "挂载 ${dev} 到 ${mp} 失败（上面是 mount 的原话）"; fi
    note "这次是临时挂载：没有写 /etc/fstab，重启之后要重新挂"
  fi
  # 说「挂上了」之前看一眼是不是真的挂上了
  [ -n "$(disk_source_of "$mp")" ] || die "mount 没有报错，但 ${mp} 上看不到挂着东西。请点「查看磁盘」确认"
  if [ "$already" = 1 ]; then note "${dev} 本来就挂在 ${mp} 上"; else note "已把 ${dev}（${fstype}）挂到 ${mp}"; fi
  df -h "$mp" 2>/dev/null | sed 's/^/  /' || true
}

do_disk_umount() {
  local mp=${DISK_MOUNT_POINT:-} persist=${DISK_PERSIST:-true} src mine other out
  disk_mp_ok "$mp" || die "「挂载点」要是规整的绝对路径，如 /data（现在是「${mp}」）。没有动"
  case "$mp" in
    /boot | /boot/* | /usr | /usr/* | /var | /etc | /etc/* | /dev | /dev/* | /proc | /proc/* | /sys | /sys/* | /run | /run/*)
      die "${mp} 是系统在用的目录，不能卸载。没有动" ;;
  esac
  src=$(disk_source_of "$mp")
  if [ -n "$src" ]; then
    if disk_is_system "$src" && [ "$mp" = / ]; then die "不能卸载根目录"; fi
    if ! out=$(umount "$mp" 2>&1); then
      printf '%s\n' "$out" >&2
      case "$out" in
        *busy* | *忙*) die "${mp} 正在被使用，卸不下来（上面是 umount 的原话）：有程序开着里面的文件，或者有终端正停在这个目录里。先把它们关掉 / 退出这个目录再试。这里不做强制卸载（可能损坏数据）。没有动" ;;
        *) die "卸载 ${mp} 失败（上面是 umount 的原话）。没有动" ;;
      esac
    fi
    [ -z "$(disk_source_of "$mp")" ] || die "umount 没有报错，但 ${mp} 上还挂着东西。请点「查看磁盘」确认"
    note "已卸载 ${mp}（原来挂的是 ${src}）。盘上的数据没有动，目录 ${mp} 留着（现在是空的）"
  else
    note "${mp} 上现在没有挂着东西"
  fi
  mine=$(disk_fstab_lines "$mp" | grep -c 'qimen-disk' || true)
  other=$(disk_fstab_lines "$mp" | grep -vc 'qimen-disk' || true)
  if is_yes "$persist"; then
    if [ "$mine" -ge 1 ] || [ "$other" -ge 1 ]; then
      disk_backup_fstab
      # Qimen 写的行删掉；别人写的不删，注释掉（前面加 # qimen-off: ），想恢复时去掉这个前缀就行
      awk -v m="$mp" '!/^[[:space:]]*#/ && $2 == m { if ($0 ~ /qimen-disk/) next; print "# qimen-off: " $0; next } { print }' "$FSTAB_BAK" >"$FSTAB"
      systemctl daemon-reload >/dev/null 2>&1 || true
      if [ "$other" -ge 1 ]; then
        note "已从 /etc/fstab 里停用（那一行不是 Qimen 写的，所以没有删，改成了注释「# qimen-off: …」；原来的备份在 ${FSTAB_BAK}）。以后开机不会再自动挂上"
      else
        note "已从 /etc/fstab 里去掉（原来的备份在 ${FSTAB_BAK}）。以后开机不会再自动挂上"
      fi
    else
      note "/etc/fstab 里本来就没有它"
    fi
  elif [ "$mine" -ge 1 ] || [ "$other" -ge 1 ]; then
    note "这次是临时卸载：/etc/fstab 里还留着它，重启之后会自动再挂上"
  fi
}

# ---------------------------------------------------------------- 入口
# ---------------------------------------------------------------- 开发环境：JDK / Maven / Python
# 三样都只装可以免费商用的：JDK 是 OpenJDK（GPLv2 + Classpath Exception；Oracle JDK 会拦下），
# Maven 是 Apache 2.0，Python 是 CPython（PSF 许可）。
LOCAL_BIN=$R/usr/local/bin
PROFILE_D=$R/etc/profile.d

# 把一个命令放到 /usr/local/bin（软链）：不登录的 shell、systemd 服务也找得到。
# 那里已经有一个同名的普通文件（不是软链）时不盖——那不是 Qimen 放的
dev_link() { # $1 = 名字  $2 = 目标（服务器上的真实路径）
  local dst=$LOCAL_BIN/$1
  mkdir -p "$LOCAL_BIN"
  if [ -e "$dst" ] && [ ! -L "$dst" ]; then
    note "!! /usr/local/bin/$1 已经有一个文件（不是 Qimen 放的），没有盖掉"
    return 0
  fi
  ln -sfn "$2" "$dst"
}

# 解开一个 .tar.gz，要求里面只有一个顶层目录；结果放在 DEV_TOP（解开后的那个目录）
dev_unpack() { # $1 = 压缩包  $2 = 临时目录  $3 = 给人看的名字
  local n
  [ -s "$1" ] || die "找不到传上来的 ${3}：${1}。没有动"
  case "$1" in *.tar.gz | *.tgz) ;; *) die "${3} 要是 .tar.gz / .tgz（现在是 $(basename "$1")）。没有动" ;; esac
  state_dir
  rm -rf "$2"
  mkdir -p "$2"
  tar -xzf "$1" -C "$2" 2>/dev/null || { rm -rf "$2"; die "解不开 $(basename "$1")（文件不完整，或者不是 .tar.gz）。没有动"; }
  n=$(find "$2" -mindepth 1 -maxdepth 1 | grep -c . || true)
  DEV_TOP=$(find "$2" -mindepth 1 -maxdepth 1 -type d | head -n 1)
  if [ "$n" != 1 ] || [ -z "$DEV_TOP" ]; then rm -rf "$2"; die "$(basename "$1") 解开后不是一个目录，不像是 ${3}。没有动"; fi
}

# Oracle JDK（不是 OpenJDK）的 java -version 里写的是 Java(TM) SE；各家 OpenJDK 发行版写的都是 OpenJDK
jdk_is_oracle() { case "$1" in *"Java(TM) SE"*) return 0 ;; esac; return 1; }

# 用户选的 OpenJDK 压缩包：放到 /opt/java/<包里的目录名>。结果：DEV_HOME（服务器上的路径，不带测试用的前缀）
jdk_from_tarball() {
  local tgz=$1 tmp=$STATE/jdk-unpack out name dest
  dev_unpack "$tgz" "$tmp" "JDK 安装包"
  # 有的包（macOS 版）里是 Contents/Home：那不是给 Linux 用的
  if [ ! -f "$DEV_TOP/bin/java" ]; then rm -rf "$tmp"; die "这个包里没有 bin/java：要的是 Linux 版的 JDK 压缩包（文件名里一般有 linux）。没有动"; fi
  if [ ! -f "$DEV_TOP/bin/javac" ]; then rm -rf "$tmp"; die "这个包里没有 bin/javac：这是 JRE（只能运行），要的是 JDK（文件名里是 jdk 不是 jre）。没有动"; fi
  # 架构不对的话根本跑不起来：装之前先试一下，顺便看是哪一家的
  if ! out=$("$DEV_TOP/bin/java" -version 2>&1); then
    rm -rf "$tmp"
    die "这个包里的 java 在这台服务器上跑不起来（这台是 $(uname -m)，包多半是给别的架构的：x64 和 aarch64 要分别下载）。没有动"
  fi
  if jdk_is_oracle "$out"; then
    rm -rf "$tmp"
    die "这是 Oracle JDK（java -version 里写着 Java(TM) SE），它的许可证对商用有限制（8u211 之后的 8、11～16 商用要付费订阅；17 以后免费但有期限），所以这里不装。请换成可以免费商用的 OpenJDK 发行版：Eclipse Temurin、阿里 Dragonwell、腾讯 Kona、华为毕昇、Amazon Corretto 都可以。没有动"
  fi
  name=$(basename "$DEV_TOP")
  case "$name" in *[!A-Za-z0-9._+-]*) rm -rf "$tmp"; die "包里的目录名「${name}」里有怪字符。没有动" ;; esac
  dest=$R/opt/java/$name
  if [ -x "$dest/bin/java" ]; then
    note "/opt/java/${name} 已经在了，不重新解开"
  else
    mkdir -p "$R/opt/java"
    rm -rf "$dest"
    mv "$DEV_TOP" "$dest" || { rm -rf "$tmp"; die "把 JDK 放到 /opt/java/${name} 失败"; }
    chown -R 0:0 "$dest" 2>/dev/null || true
    note "已把 JDK 解开到 /opt/java/${name}"
  fi
  rm -rf "$tmp"
  DEV_HOME=/opt/java/$name
}

# 从系统的软件源装 OpenJDK（离线软件源里也有）。结果：DEV_HOME；装上了但找不到目录时是空的
jdk_from_repo() {
  local ver=$1 pkg pat d
  if [ "$OS_FAMILY" = debian ]; then
    pkg=openjdk-$ver-jdk; pat="java-$ver-openjdk*"
  elif [ "$ver" = 8 ]; then
    pkg=java-1.8.0-openjdk-devel; pat="java-1.8.0-openjdk*"
  else
    pkg=java-$ver-openjdk-devel; pat="java-$ver-openjdk*"
  fi
  if pkg_has "$pkg"; then
    note "OpenJDK ${ver} 已经装了（${pkg}）"
  else
    pkg_refresh || die "$(pkg_why)"
    note "从软件源安装 OpenJDK ${ver}（${pkg}）…"
    if ! pkg_install "$pkg" >/dev/null 2>&1; then
      die "软件源里装不上 OpenJDK ${ver}（包名 ${pkg}）：这个系统的源里多半没有这个版本（CentOS 8 的光盘里有 1.8 / 11 / 17，CentOS 7 只有 1.8 / 11）。可以换一个版本；或者下载一个 OpenJDK 压缩包（如 https://mirrors.tuna.tsinghua.edu.cn/Adoptium/${ver}/jdk/x64/linux/ 里的 .tar.gz，ARM 服务器把 x64 换成 aarch64），在「JDK 安装包」里选上它再点一次。没有动"
    fi
  fi
  DEV_HOME=""
  for d in "$R"/usr/lib/jvm/$pat; do
    if [ -x "$d/bin/javac" ]; then DEV_HOME=${d#"$R"}; break; fi
  done
}

# 设成默认的 java：写 JAVA_HOME（/etc/profile.d），并把常用命令软链到 /usr/local/bin
java_activate() { # $1 = JDK 的目录（服务器上的路径）
  local home=$1 x
  mkdir -p "$PROFILE_D"
  {
    echo "# 由 Qimen 的「安装 JDK」写入；重新执行会整个替换"
    echo "export JAVA_HOME=$home"
    echo 'case ":$PATH:" in *":$JAVA_HOME/bin:"*) ;; *) PATH=$JAVA_HOME/bin:$PATH ;; esac'
    echo "export PATH"
  } >"$PROFILE_D/qimen-java.sh"
  chmod 644 "$PROFILE_D/qimen-java.sh"
  for x in java javac jar keytool jps jstack jmap jcmd; do
    if [ -f "$R$home/bin/$x" ]; then dev_link "$x" "$home/bin/$x"; fi
  done
}

do_jdk() {
  need_family
  local ver=${JDK_VERSION:-1.8} pkg=${JDK_PKG:-} out
  # 1.8 和 8 是同一个版本的两种叫法
  if [ "$ver" = 1.8 ]; then ver=8; fi
  case "$ver" in 8 | 11 | 17 | 21) ;; *) die "JDK 版本只能是 1.8 / 11 / 17 / 21（现在是「${ver}」）" ;; esac
  DEV_HOME=""
  if [ -n "$pkg" ]; then
    jdk_from_tarball "$STATE/upload/$pkg"
  else
    jdk_from_repo "$ver"
  fi
  if [ -z "$DEV_HOME" ]; then
    note "!! OpenJDK 装上了，但在 /usr/lib/jvm 下面没找到它的目录，所以没有把它设成默认的 java（JAVA_HOME 没有写）。用 alternatives --config java 可以手工选"
    return 0
  fi
  out=$("$R$DEV_HOME/bin/java" -version 2>&1) || die "${DEV_HOME}/bin/java 跑不起来：${out}"
  if jdk_is_oracle "$out"; then die "${DEV_HOME} 是 Oracle JDK（不是 OpenJDK），商用有许可限制，没有把它设成默认的"; fi
  java_activate "$DEV_HOME"
  note "默认的 java 现在是：$(printf '%s\n' "$out" | head -n 1)"
  note "JAVA_HOME=${DEV_HOME}（写在 /etc/profile.d/qimen-java.sh，重新登录后生效）；java / javac 等已经放进 /usr/local/bin，现在就能用"
  note "许可：OpenJDK（GPLv2 + Classpath Exception），可以免费商用"
}

# Maven 的 settings.xml 里要拼进去的值：不许有会把 XML 弄坏的字符
dev_xml_safe() { case "$1" in *[\<\>\&\"\']*) return 1 ;; esac; return 0; }

do_maven() {
  need_family
  local pkg=${MAVEN_PKG:-} url=${MAVEN_URL:-} mirror=${MAVEN_MIRROR_URL:-} of=${MAVEN_MIRROR_OF:-central} repo=${MAVEN_LOCAL_REPO:-}
  local tmp=$STATE/maven-unpack src="" name dest="" d conf="" out="" tried="" how="" major=${VERSION_ID%%.*} extra
  if [ -n "$mirror" ]; then
    case "$mirror" in http://* | https://*) ;; *) die "仓库镜像地址要以 http:// 或 https:// 开头。没有动" ;; esac
    dev_xml_safe "$mirror" || die "仓库镜像地址里有不能用的字符（< > & 引号）。没有动"
    dev_xml_safe "$of" || die "「镜像哪些仓库」里有不能用的字符。没有动"
    [ -n "$of" ] || of=central
  fi
  if [ -n "$repo" ]; then
    case "$repo" in /*) ;; *) die "本地仓库目录要是绝对路径。没有动" ;; esac
    dev_xml_safe "$repo" || die "本地仓库目录里有不能用的字符。没有动"
  fi
  # 装在哪：① /opt/maven 下解开的一份（安装包或下载的）② 系统的软件源装的（mvn 在 /usr/bin，settings 在 /etc/maven）
  if [ -z "$pkg" ]; then
    for d in "$R"/opt/maven/*; do
      if [ -f "$d/bin/mvn" ]; then dest=$d; fi
    done
  fi
  if [ -n "$dest" ]; then
    note "Maven 已经装了（${dest#"$R"}），不重装"
    how=existing
    conf=$dest/conf/settings.xml
  elif [ -n "$pkg" ]; then
    src=$STATE/upload/$pkg
    how=tarball
  else
    # 先看能不能下载（只有能上网的时候才值得试）
    if ! is_offline && [ -n "$url" ]; then
      case "$url" in https://*.tar.gz | http://*.tar.gz | https://*.tgz | http://*.tgz) ;; *) die "Maven 下载地址要是 http(s)://….tar.gz。没有动" ;; esac
      if ! command -v curl >/dev/null 2>&1; then
        note "这台服务器没有 curl，下载不了，改用系统的软件源"
      else
        state_dir
        src=$STATE/maven-download.tar.gz
        note "下载 Maven：${url}"
        if ! curl -fsSL --connect-timeout 10 --max-time 900 -o "$src" "$url"; then
          rm -f "$src"
          src=""
          note "!! 下载失败（这台服务器能上网吗？），改用系统的软件源"
        fi
      fi
    fi
    if [ -n "$src" ]; then
      how=download
    else
      # 系统的软件源：配了离线软件源就从光盘装（CentOS 8 的光盘里是 3.5.4），能上网的就从网上的源装
      if [ -x "$R/usr/bin/mvn" ]; then
        note "Maven 已经装了（系统的软件源装的：$(mvn -v 2>/dev/null | head -n 1)），不重装"
        how=repo
      else
        pkg_refresh || die "$(pkg_why)"
        note "从系统的软件源安装 Maven…"
        tried=1
        if ! pkg_install maven >/dev/null 2>&1; then
          # CentOS 8 的 maven 在 AppStream 的模块里：先启用默认的那个流再装
          if [ "$OS_FAMILY" = rhel ] && [ "$major" = 8 ] && command -v dnf >/dev/null 2>&1; then
            extra=""
            if is_offline; then extra="--disablerepo=* --enablerepo=qimen-iso*"; fi
            # shellcheck disable=SC2086
            dnf -y -q $extra module enable maven:3.5 >/dev/null 2>&1 || true
          fi
          if ! pkg_install maven >/dev/null 2>&1; then
            die "系统软件源里也装不上 Maven（包名 maven）${tried:+：这个系统的源里没有它（CentOS 8 的光盘里有；没配离线软件源的话先点「配置离线软件源」）}。另一个办法：有网的时候下载 apache-maven-<版本>-bin.tar.gz（如 https://mirrors.aliyun.com/apache/maven/maven-3/ 里挑一个版本，进 binaries 目录），然后再点一次「安装 Maven」，在「Maven 安装包」里选上它。没有动"
          fi
        fi
        how=repo
      fi
    fi
  fi
  case "$how" in
  tarball | download)
    dev_unpack "$src" "$tmp" "Maven 安装包"
    rm -f "$STATE/maven-download.tar.gz"
    if [ ! -f "$DEV_TOP/bin/mvn" ] || ! ls "$DEV_TOP"/lib/maven-core-*.jar >/dev/null 2>&1; then
      rm -rf "$tmp"
      die "这个包里没有 bin/mvn 和 lib/maven-core-*.jar：要的是 apache-maven-<版本>-bin.tar.gz（带 -bin 的，不是 -src 源码包）。没有动"
    fi
    name=$(basename "$DEV_TOP")
    case "$name" in *[!A-Za-z0-9._+-]*) rm -rf "$tmp"; die "包里的目录名「${name}」里有怪字符。没有动" ;; esac
    dest=$R/opt/maven/$name
    mkdir -p "$R/opt/maven"
    rm -rf "$dest"
    mv "$DEV_TOP" "$dest" || { rm -rf "$tmp"; die "把 Maven 放到 /opt/maven/${name} 失败"; }
    rm -rf "$tmp"
    chown -R 0:0 "$dest" 2>/dev/null || true
    chmod 755 "$dest/bin/mvn"
    note "已把 Maven 解开到 /opt/maven/${name}"
    d=${dest#"$R"}
    mkdir -p "$PROFILE_D"
    {
      echo "# 由 Qimen 的「安装 Maven」写入；重新执行会整个替换"
      echo "export MAVEN_HOME=$d"
      echo 'case ":$PATH:" in *":$MAVEN_HOME/bin:"*) ;; *) PATH=$MAVEN_HOME/bin:$PATH ;; esac'
      echo "export PATH"
    } >"$PROFILE_D/qimen-maven.sh"
    chmod 644 "$PROFILE_D/qimen-maven.sh"
    dev_link mvn "$d/bin/mvn"
    conf=$dest/conf/settings.xml
    ;;
  repo)
    # 系统的 maven：mvn 已经在 /usr/bin；MAVEN_HOME 在 /usr/share/maven（settings 在 /etc/maven/settings.xml）
    if [ -d "$R/usr/share/maven" ]; then
      mkdir -p "$PROFILE_D"
      {
        echo "# 由 Qimen 的「安装 Maven」写入；重新执行会整个替换"
        echo "export MAVEN_HOME=/usr/share/maven"
        echo 'case ":$PATH:" in *":$MAVEN_HOME/bin:"*) ;; *) PATH=$MAVEN_HOME/bin:$PATH ;; esac'
        echo "export PATH"
      } >"$PROFILE_D/qimen-maven.sh"
      chmod 644 "$PROFILE_D/qimen-maven.sh"
    fi
    conf=$R/etc/maven/settings.xml
    how=repo
    ;;
  esac

  # 设置：仓库镜像（国内镜像 / 内网私服）和本地仓库目录。原来的 settings.xml 留一份；两项都清空 = 放回原来的
  if [ -n "$mirror" ] || [ -n "$repo" ]; then
    mkdir -p "$(dirname "$conf")"
    if [ -f "$conf" ] && [ ! -f "$conf.qimen-orig" ]; then cp -p "$conf" "$conf.qimen-orig"; fi
    {
      echo '<?xml version="1.0" encoding="UTF-8"?>'
      echo '<!-- 由 Qimen 的「安装 Maven」写入；原来的在 settings.xml.qimen-orig。重新执行会整个替换 -->'
      echo '<settings xmlns="http://maven.apache.org/SETTINGS/1.0.0" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="http://maven.apache.org/SETTINGS/1.0.0 https://maven.apache.org/xsd/settings-1.0.0.xsd">'
      if [ -n "$repo" ]; then echo "  <localRepository>$repo</localRepository>"; fi
      if [ -n "$mirror" ]; then
        echo "  <mirrors>"
        echo "    <mirror>"
        echo "      <id>qimen-mirror</id>"
        echo "      <mirrorOf>$of</mirrorOf>"
        echo "      <name>Qimen mirror</name>"
        echo "      <url>$mirror</url>"
        echo "    </mirror>"
        echo "  </mirrors>"
      fi
      echo '</settings>'
    } >"$conf"
    if [ -n "$mirror" ]; then note "仓库镜像：${mirror}（镜像 ${of}）"; fi
    if [ -n "$repo" ]; then mkdir -p "$R$repo"; note "本地仓库目录：${repo}"; fi
  elif [ -f "$conf.qimen-orig" ]; then
    cat "$conf.qimen-orig" >"$conf"
    rm -f "$conf.qimen-orig"
    note "仓库镜像和本地仓库目录都清空了：settings.xml 已放回原来的"
  fi

  if [ "$how" = repo ]; then
    note "Maven 装好了：$(mvn -v 2>/dev/null | head -n 1)"
    note "mvn 在 /usr/bin，现在就能用"
    if [ -d "$R/usr/share/maven" ]; then note "MAVEN_HOME=/usr/share/maven（写在 /etc/profile.d/qimen-maven.sh，重新登录后生效）"; fi
  elif command -v java >/dev/null 2>&1 || [ -e "$LOCAL_BIN/java" ]; then
    out=$("$dest/bin/mvn" -v 2>/dev/null) || out=""
    out=$(printf '%s\n' "$out" | head -n 1)
    note "Maven 装好了：${out:-${dest#"$R"}}"
    note "MAVEN_HOME=${dest#"$R"}（写在 /etc/profile.d/qimen-maven.sh，重新登录后生效）；mvn 已经放进 /usr/local/bin，现在就能用"
  else
    note "Maven 已经放好（${dest#"$R"}），但这台服务器还没有 Java：Maven 要有 JDK 才能用，先点「安装 JDK」"
    note "MAVEN_HOME=${dest#"$R"}（写在 /etc/profile.d/qimen-maven.sh，重新登录后生效）；mvn 已经放进 /usr/local/bin，现在就能用"
  fi
  note "许可：Apache Maven（Apache License 2.0），可以免费商用"
}

do_python() {
  need_family
  local ver=${PYTHON_VERSION:-system} link=${PYTHON_LINK:-true} index=${PIP_INDEX_URL:-} major=${VERSION_ID%%.*}
  local main pip="" extra="" bin p real f=$R/etc/pip.conf host shown
  case "$ver" in system | 3.6 | 3.8 | 3.9 | 3.11 | 3.12) ;; *) die "Python 版本只能是 system / 3.6 / 3.8 / 3.9 / 3.11 / 3.12（现在是「${ver}」）" ;; esac
  if [ -n "$index" ]; then
    case "$index" in http://* | https://*) ;; *) die "pip 镜像地址要以 http:// 或 https:// 开头。没有动" ;; esac
    case "$index" in *[!A-Za-z0-9._:/@+~%-]*) die "pip 镜像地址里有不能用的字符。没有动" ;; esac
  fi
  # 各家的包名不一样：CentOS 8 上 3.6 / 3.8 / 3.9 叫 python36 / python38 / python39，别的都叫 python3.x
  if [ "$ver" = system ]; then
    main=python3; pip=python3-pip; bin=python3; shown="系统自带的 Python 3"
    if [ "$OS_FAMILY" = debian ]; then extra=python3-venv; fi
  elif [ "$OS_FAMILY" = debian ]; then
    main=python$ver; pip=python3-pip; extra=python$ver-venv; bin=python$ver; shown="Python ${ver}"
  elif [ "$major" = 8 ] && [ "$ver" = 3.6 ]; then
    main=python36; pip=python3-pip; bin=python3.6; shown="Python 3.6"
  elif [ "$major" = 8 ] && { [ "$ver" = 3.8 ] || [ "$ver" = 3.9 ]; }; then
    main=python${ver/./}; pip=$main-pip; bin=python$ver; shown="Python ${ver}"
  else
    main=python$ver; pip=python$ver-pip; bin=python$ver; shown="Python ${ver}"
  fi
  if pkg_has "$main"; then
    note "${shown} 已经装了（${main}）"
  else
    pkg_refresh || die "$(pkg_why)"
    note "从软件源安装 ${shown}（${main}）…"
    if ! pkg_install "$main" >/dev/null 2>&1; then
      die "软件源里装不上 ${shown}（包名 ${main}）：这个系统的源里多半没有这个版本（CentOS 8 的光盘里有 3.6 / 3.8 / 3.9；Ubuntu / Debian 一般只有系统自带的那一个版本，选 system）。换一个版本再试。没有动"
    fi
  fi
  for p in $pip $extra; do
    if pkg_has "$p"; then continue; fi
    pkg_refresh >/dev/null 2>&1 || true
    if ! pkg_install "$p" >/dev/null 2>&1; then note "!! ${p} 没装上（${shown} 本身装好了；pip / venv 用不了的话要另外装这个包）"; fi
  done
  real=$(command -v "$bin" 2>/dev/null) || real=""
  if [ -z "$real" ]; then
    note "!! 包装上了，但找不到 ${bin} 这个命令，没有做 python / pip 的快捷方式"
  else
    note "装好了：$("$real" --version 2>&1 | head -n 1)（${real}）"
    case "$link" in
      yes | y | true | 1)
        # 只加 python 和 pip 这两个名字；系统自己的 python3 不碰（Ubuntu 的 apt、CentOS 的 dnf 都靠它）
        dev_link python "$real"
        if [ -e "$LOCAL_BIN/pip" ] && ! grep -q '^# 由 Qimen' "$LOCAL_BIN/pip" 2>/dev/null; then
          note "!! /usr/local/bin/pip 已经有一个文件（不是 Qimen 放的），没有盖掉"
        else
          rm -f "$LOCAL_BIN/pip"
          printf '#!/bin/sh\n# 由 Qimen 的「安装 Python」写入\nexec %s -m pip "$@"\n' "$real" >"$LOCAL_BIN/pip"
          chmod 755 "$LOCAL_BIN/pip"
        fi
        note "python 和 pip 这两个命令现在指到 ${bin}（放在 /usr/local/bin；系统自己的 python3 没有动）"
        ;;
    esac
  fi
  # pip 镜像：/etc/pip.conf。别人写的不盖；清空 = 把 Qimen 写的那份删掉
  if [ -n "$index" ]; then
    if [ -f "$f" ] && ! grep -q '^# 由 Qimen' "$f"; then
      note "!! /etc/pip.conf 已经有了（不是 Qimen 写的），没有改；pip 镜像没有设"
    else
      host=${index#*://}; host=${host%%/*}; host=${host%%:*}
      {
        echo "# 由 Qimen 的「安装 Python」写入；重新执行会整个替换"
        echo "[global]"
        echo "index-url = $index"
        case "$index" in http://*) echo "trusted-host = $host" ;; esac
      } >"$f"
      chmod 644 "$f"
      note "pip 镜像：${index}"
    fi
  elif [ -f "$f" ] && grep -q '^# 由 Qimen' "$f"; then
    rm -f "$f"
    note "pip 镜像清空了：删掉了 Qimen 写的 /etc/pip.conf"
  fi
  note "许可：CPython（PSF 许可），可以免费商用"
}

case "$ACTION" in
  check) do_check ;;
  repo) do_repo ;;
  tools) do_tools ;;
  epel) do_epel ;;
  docker) do_docker ;;
  jdk) do_jdk ;;
  maven) do_maven ;;
  python) do_python ;;
  fw-open) do_fw_open ;;
  fw-enable) do_fw_enable ;;
  fw-stop) do_fw_stop ;;
  fw-disable) do_fw_disable ;;
  selinux-stop) do_selinux_stop ;;
  selinux-disable) do_selinux_disable ;;
  ssh-port-add) do_ssh_port_add ;;
  ssh-port-drop) do_ssh_port_drop ;;
  passwd) do_passwd ;;
  ip-pin) do_ip_static pin ;;
  ip-static) do_ip_static auto ;;
  ip-wait) do_ip_wait ;;
  ip-confirm) do_ip_confirm ;;
  ipcert) do_ipcert ;;
  ipcert-choices) do_ipcert_choices ;;
  hostname) do_hostname ;;
  timezone) do_timezone ;;
  timesync) do_timesync ;;
  ssh-key) do_ssh_key ;;
  ssh-password-off) do_ssh_password_off ;;
  root-login) do_root_login ;;
  offline-repo) do_offline_repo ;;
  offline-pkgs) do_offline_pkgs ;;
  offline-repo-off) do_offline_repo_off ;;
  disk-list) do_disk_list ;;
  disk-mount) do_disk_mount ;;
  disk-choices) do_disk_choices ;;
  disk-mounted) do_disk_mounted ;;
  disk-umount) do_disk_umount ;;
  custom) do_custom ;;
  repo-file) do_repo_file ;;
  fw-list) do_fw_list ;;
  fw-close) do_fw_close ;;
  sshd) do_sshd ;;
  swap) do_swap ;;
  sysctl-extra) do_sysctl_extra ;;
  limits) do_limits ;;
  hosts-extra) do_hosts_extra ;;
  status) do_status ;;
  thp-off) do_thp off ;;
  thp-on) do_thp on ;;
  cleanup) do_cleanup ;;
  user-add) do_user_add ;;
  user-sudo) do_user_sudo ;;
  user-lock) do_user_lock ;;
  user-unlock) do_user_unlock ;;
  user-del) do_user_del ;;
  reboot) do_power reboot ;;
  poweroff) do_power poweroff ;;
  *) die "agent.sh：不认识的动作「${ACTION}」" ;;
esac
