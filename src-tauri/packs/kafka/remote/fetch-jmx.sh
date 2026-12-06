#!/usr/bin/env bash
# 在 controller / broker 节点上以 root 执行：把监控用的 JMX agent（jmx_prometheus_javaagent）下载到部署目录的缓存里。
# 已经有了就不再下载。离线环境：手工把 jar 放到 <部署目录>/.cache/ 下同名文件，或在参数里关掉「监控指标」。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
if ! my_role broker && ! my_role controller; then echo "这台节点不跑 Kafka，不需要监控组件"; exit 0; fi
ver=${JMX_AGENT_VERSION:?}
case "$ver" in *[!0-9A-Za-z.-]*) die "JMX agent 版本号含有不支持的字符：$ver" ;; esac
name="jmx_prometheus_javaagent-$ver.jar"
cache="${BASE_DIR:?}/.cache"
mkdir -p "$cache"
if [ -s "$cache/$name" ]; then echo "已有 ${name}，不用下载"; exit 0; fi
echo "下载 $name"
if curl -fsSL --max-time 120 -o "$cache/$name.tmp" "https://repo1.maven.org/maven2/io/prometheus/jmx/jmx_prometheus_javaagent/$ver/$name" && [ -s "$cache/$name.tmp" ]; then
  mv "$cache/$name.tmp" "$cache/$name"
  echo "已保存到 $cache/$name"
else
  rm -f "$cache/$name.tmp"
  die "下载 ${name} 失败（这台机器访问不了 Maven 中央仓库？）。可以手工把它放到 $cache/ 下，或在部署参数里关掉「监控指标」"
fi
