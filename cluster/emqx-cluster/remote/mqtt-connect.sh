#!/usr/bin/env bash
# 用 bash /dev/tcp 发送 MQTT 3.1.1 CONNECT，打印 CONNACK 返回码，不依赖任何 MQTT 客户端。
#   0 = 连接成功   4 = 用户名或密码错误   5 = 未授权
#   closed = 服务端直接断开（如 quick_deny_anonymous）   unreachable = TCP 不通
# 用法：mqtt-connect.sh <host> <port> <clientid> [username] [password]
set -u
host=$1 port=$2 cid=$3 user=${4:-} pass=${5:-}

# 只处理 ASCII 字符串（字节数 = 字符数）
hex() { printf "\\x$(printf %02x "$1")"; }
w16() { hex $(($1 >> 8)); hex $(($1 & 255)); }
wstr() { w16 ${#1}; printf '%s' "$1"; }
varint() {
  local n=$1 b
  while :; do
    b=$((n % 128)); n=$((n / 128))
    [ $n -gt 0 ] && b=$((b | 128))
    hex $b
    [ $n -gt 0 ] || break
  done
}

flags=2                                  # clean session
[ -n "$user" ] && flags=$((flags | 128))
[ -n "$pass" ] && flags=$((flags | 64))

tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
{
  wstr MQTT; hex 4; hex $flags; w16 30
  wstr "$cid"
  [ -n "$user" ] && wstr "$user"
  [ -n "$pass" ] && wstr "$pass"
} >"$tmp"
len=$(wc -c <"$tmp" | tr -d ' ')

{ hex 16; varint "$len"; cat "$tmp"; } >"$tmp.pkt"
# 整个交互限时 8 秒；连不上时内层以 9 退出
resp=$(timeout 8 bash -c 'exec 3<>"/dev/tcp/$1/$2" || exit 9; cat "$3" >&3; head -c 4 <&3 | od -An -tx1' \
  _ "$host" "$port" "$tmp.pkt" 2>/dev/null)
rc=$?
rm -f "$tmp.pkt"
resp=$(printf '%s' "$resp" | tr -d ' \n')
if [ $rc -eq 9 ]; then echo unreachable; exit 0; fi
case $resp in
  2002????) echo $((16#${resp:6:2})) ;;
  *) echo closed ;;
esac
