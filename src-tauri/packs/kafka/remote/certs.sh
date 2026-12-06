#!/usr/bin/env bash
# 在每台要用证书的节点上以 root 执行（只读）：检查刚传上来的 TLS 证书能不能用。
# 这个脚本在支持 TLS 的几个包（EMQX / RabbitMQ）里内容相同，改动时一起改。
# 证书是用户自己提供的（证书、私钥，可选的 CA），由引擎传到 <部署目录>/.certs/{cert,key,ca}/ 下，文件名不变。
# 用法：certs.sh [证书所在的目录]   不给就是 <部署目录>/.certs（没有部署目录的包，如 Redis，自己指定）
# 这里只检查，不改任何东西；有问题在动配置之前就说出来——带着一张用不了的证书重启，TLS 端口会起不来。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
errs=0
bad() { echo "$*" >&2; errs=1; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }

if [ -z "${TLS_CERT:-}" ]; then
  if [ -n "${TLS_KEY:-}" ] || [ -n "${TLS_CA:-}" ]; then die "选了私钥或 CA，却没有选证书：「证书」和「私钥」要一起选"; fi
  echo "没有选 TLS 证书：不开 TLS 接入"
  exit 0
fi
[ -n "${TLS_KEY:-}" ] || die "选了证书却没有选私钥：证书和私钥要一起选"
if is_yes "${TLS_VERIFY_PEER:-false}" && [ -z "${TLS_CA:-}" ]; then die "打开了「要求客户端证书」，就必须选 CA 证书（用它来验客户端的证书）"; fi
D=${1:-}
if [ -z "$D" ]; then
  case "${BASE_DIR:-}" in /?*) ;; *) die "部署目录必须是绝对路径" ;; esac
  D=${BASE_DIR%/}/.certs
fi
case "$D" in /?*) ;; *) die "证书目录必须是绝对路径" ;; esac
D=${D%/}
cert=$D/cert/$TLS_CERT
key=$D/key/$TLS_KEY
ca=""
if [ -n "${TLS_CA:-}" ]; then ca=$D/ca/$TLS_CA; fi
for f in "$cert" "$key" $ca; do
  [ -s "$f" ] || die "节点上找不到传上来的文件 ${f}（上传那一步没有成功？）"
done

# ---- 不依赖 openssl 也能看出来的 ----
grep -q -- '-----BEGIN CERTIFICATE-----' "$cert" || bad "「证书」那个文件不是 PEM 格式的证书（里面没有 BEGIN CERTIFICATE）。.cer / .crt 要是二进制的 DER 格式，得先转成 PEM"
if grep -q -- 'PRIVATE KEY-----' "$cert"; then echo "提示：「证书」那个文件里还带着私钥。能用，但证书文件一般不放私钥"; fi
if grep -q -- '-----BEGIN ENCRYPTED PRIVATE KEY-----' "$key" || grep -q '^Proc-Type:.*ENCRYPTED' "$key"; then
  bad "私钥带着口令，服务启动时没人替它输入。请先去掉口令（openssl pkey -in 原私钥 -out 新私钥）再选"
elif ! grep -Eq -- '-----BEGIN ([A-Z]+ )?PRIVATE KEY-----' "$key"; then
  bad "「私钥」那个文件不是 PEM 格式的私钥（里面没有 BEGIN … PRIVATE KEY）。是不是和证书选反了？"
fi
if [ -n "$ca" ]; then
  grep -q -- '-----BEGIN CERTIFICATE-----' "$ca" || bad "「CA 证书」那个文件不是 PEM 格式的证书"
fi
[ "$errs" -eq 0 ] || die "证书检查没有通过，什么都没有改"

n=$(grep -c -- '-----BEGIN CERTIFICATE-----' "$cert")
if ! command -v openssl >/dev/null 2>&1; then
  echo "证书文件里有 ${n} 张证书。这台节点没有 openssl，没法进一步检查（有没有过期、和私钥配不配）"
  exit 0
fi

# ---- 用 openssl 看 ----
subject=$(openssl x509 -in "$cert" -noout -subject 2>/dev/null) || die "证书读不出来（openssl 不认），文件可能不完整"
subject=${subject#subject=}
subject=${subject# }
end=$(openssl x509 -in "$cert" -noout -enddate 2>/dev/null) || end=""
end=${end#notAfter=}
echo "证书：${subject}"
echo "到期：${end}"
# 适用的域名 / IP：从整张证书的文字里找「Subject Alternative Name」的下一行。
# 不用 -ext：老版本的 openssl（CentOS 7 的 1.0.2、LibreSSL）没有这个选项
text=$(openssl x509 -in "$cert" -noout -text 2>/dev/null) || text=""
san=$(printf '%s\n' "$text" | awk 'hit { sub(/^[ \t]+/, ""); print; exit } /Subject Alternative Name/ { hit = 1 }')
if [ -n "$san" ]; then
  echo "适用于：${san}"
  echo "（客户端连接时填的域名或 IP 要在这里面，否则客户端会报证书名字不符）"
fi
if is_yes "${TLS_VERIFY_HOSTNAME:-}" && [ -n "${QIMEN_NODE_HOST:-}" ]; then
  # 节点之间也校验证书名字（Kafka）：证书里没有这个地址，集群就起不来
  h=$QIMEN_NODE_HOST
  if ! printf '%s\n' "$san" | sed 's/, */\n/g' | grep -qxF -e "IP Address:$h" -e "DNS:$h"; then
    echo "[WARN] 证书不覆盖这台节点的地址 ${h}：节点之间也校验证书名字，集群可能起不来。证书要覆盖每台节点的地址，或者把「校验证书里的主机名」关掉"
  fi
fi
if ! openssl x509 -in "$cert" -noout -checkend 0 >/dev/null 2>&1; then
  bad "证书已经过期（${end}）"
elif ! openssl x509 -in "$cert" -noout -checkend 2592000 >/dev/null 2>&1; then
  echo "[WARN] 证书 30 天内到期（${end}），记得及时换"
fi
# 证书和私钥是不是一对：两边的公钥要一样
pub_c=$(openssl x509 -in "$cert" -noout -pubkey 2>/dev/null) || pub_c=""
pub_k=$(openssl pkey -in "$key" -pubout 2>/dev/null) || pub_k=""
if [ -z "$pub_k" ]; then
  bad "私钥读不出来（openssl 不认）"
elif [ "$pub_c" != "$pub_k" ]; then
  bad "证书和私钥不是一对（公钥对不上）。是不是选了别的域名的私钥？"
fi
if [ "$n" -eq 1 ]; then
  # 自己签自己的不需要中间证书；别人签的通常需要
  issuer=$(openssl x509 -in "$cert" -noout -issuer 2>/dev/null) || issuer=""
  issuer=${issuer#issuer=}
  issuer=${issuer# }
  if [ -n "$issuer" ] && [ "$issuer" != "$subject" ]; then
    echo "[WARN] 证书文件里只有 1 张证书。公共机构签的证书要用带中间证书的那份（常叫 fullchain.pem），否则一部分客户端会报证书不受信任"
  fi
else
  echo "证书文件里有 ${n} 张证书（含中间证书）"
fi
if [ -n "$ca" ]; then
  openssl x509 -in "$ca" -noout >/dev/null 2>&1 || bad "CA 证书读不出来（openssl 不认）"
fi
[ "$errs" -eq 0 ] || die "证书检查没有通过，什么都没有改"
echo "证书检查通过"
