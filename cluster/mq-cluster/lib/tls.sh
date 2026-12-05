#!/usr/bin/env bash
# TLS 证书：TLS_ENABLE=1 时为每个节点签发证书（SAN 含节点 IP/主机名）。
# 指定 TLS_CA_CERT + TLS_CA_KEY 则用企业 CA 签发，否则生成自签 CA（10 年，保存在 build/<集群>/tls/）。
# 节点私钥为未加密 PKCS#8，Kafka(PEM)、RocketMQ(Netty)、RabbitMQ(Erlang) 均可直接使用。

tls_dir() { echo "$BUILD/tls"; }

tls_init() {
  [ "$TLS_ENABLE" = 1 ] || return 0
  command -v openssl >/dev/null || die "TLS_ENABLE=1 需要控制机安装 openssl"
  local d; d=$(tls_dir)
  mkdir -p "$d"; chmod 700 "$d"
  if [ -n "$TLS_CA_CERT" ] || [ -n "$TLS_CA_KEY" ]; then
    [ -f "$TLS_CA_CERT" ] && [ -f "$TLS_CA_KEY" ] || die "TLS_CA_CERT / TLS_CA_KEY 需同时指定且文件存在"
    cp "$TLS_CA_CERT" "$d/ca.crt"; cp "$TLS_CA_KEY" "$d/ca.key"; chmod 600 "$d/ca.key"
    return 0
  fi
  [ -f "$d/ca.crt" ] && [ -f "$d/ca.key" ] && return 0
  log "生成自签 CA：$d/ca.crt"
  cat >"$d/ca.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = v3_ca
prompt = no
[dn]
CN = $CLUSTER_NAME CA
O = mq-cluster
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
EOF
  openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:3072 -out "$d/ca.key" 2>/dev/null
  chmod 600 "$d/ca.key"
  openssl req -x509 -new -key "$d/ca.key" -days 3650 -sha256 -config "$d/ca.cnf" -out "$d/ca.crt"
}

san_entry() { if is_ipv4 "$1"; then echo "IP:$1"; else echo "DNS:$1"; fi; }

# tls_node <主机> <输出目录>：输出 ca.crt、node.crt、node.key、node.pem（私钥+证书链）
tls_node() {
  [ "$TLS_ENABLE" = 1 ] || return 0
  local host=$1 dest=$2 d nd s sans
  d=$(tls_dir); nd="$d/$host"
  if [ ! -f "$nd/node.crt" ] || [ ! -f "$nd/node.key" ]; then
    mkdir -p "$nd"
    sans="$(san_entry "$host"),DNS:localhost,IP:127.0.0.1"
    for s in $TLS_EXTRA_SANS; do
      case $s in IP:*|DNS:*) sans="$sans,$s" ;; *) sans="$sans,$(san_entry "$s")" ;; esac
    done
    printf 'subjectAltName = %s\nextendedKeyUsage = serverAuth,clientAuth\nkeyUsage = critical,digitalSignature,keyEncipherment\nbasicConstraints = CA:FALSE\n' \
      "$sans" >"$nd/ext.cnf"
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$nd/node.key" 2>/dev/null
    openssl req -new -key "$nd/node.key" -subj "/CN=$host/O=mq-cluster" -out "$nd/node.csr"
    openssl x509 -req -in "$nd/node.csr" -CA "$d/ca.crt" -CAkey "$d/ca.key" \
      -set_serial "0x$(openssl rand -hex 12)" -days 1825 -sha256 -extfile "$nd/ext.cnf" -out "$nd/node.crt" 2>/dev/null
    rm -f "$nd/node.csr"
  fi
  mkdir -p "$dest"
  cp "$d/ca.crt" "$nd/node.crt" "$nd/node.key" "$dest/"
  cat "$nd/node.key" "$nd/node.crt" "$d/ca.crt" >"$dest/node.pem"
  chmod 644 "$dest/ca.crt"; chmod 600 "$dest/node.key" "$dest/node.pem" "$dest/node.crt"
}
