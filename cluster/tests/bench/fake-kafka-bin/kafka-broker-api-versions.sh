#!/bin/bash
# 真实环境里，每个 Kafka 命令行工具都会把 $KAFKA_OPTS 加到自己的 JVM 上。里面要是带着 broker 的
# -javaagent（监控指标），工具也会去监听同一个端口，而端口已被 broker 占着，JVM 直接启动失败。
case "${KAFKA_OPTS:-}" in
  *-javaagent*)
    echo "Exception in thread \"main\" java.lang.reflect.InvocationTargetException" >&2
    echo "Caused by: java.net.BindException: Address already in use" >&2
    echo "*** java.lang.instrument ASSERTION FAILED ***: \"result\" with message agent load/premain call failed" >&2
    exit 1 ;;
esac
printf '10.0.0.21:9092 (id: 101 rack: az1) -> (\n10.0.0.22:9092 (id: 102 rack: az2) -> (\n10.0.0.23:9092 (id: 103 rack: az3) -> (\n'
