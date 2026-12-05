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
# 假 kafka-topics.sh：只模拟 --under-replicated-partitions 查询
#   urp_fail            存在 → 查询失败（退出码 1，标准输出为空）
#   urp_fail_calls "a b" → 第 a 到第 b 次查询失败
#   urp_n  N            → 输出 N 行未同步分区
case " $* " in
  *" --under-replicated-partitions "*)
    n=0; [ -f "$FAKE_STATE/urp_calls" ] && n=$(cat "$FAKE_STATE/urp_calls")
    n=$((n + 1)); echo "$n" > "$FAKE_STATE/urp_calls"
    if [ -f "$FAKE_STATE/urp_fail" ]; then echo "Error while executing topic command : Timed out waiting for a node assignment." >&2; exit 1; fi
    if [ -f "$FAKE_STATE/urp_fail_calls" ]; then
      read -r a b < "$FAKE_STATE/urp_fail_calls"
      if [ "$n" -ge "$a" ] && [ "$n" -le "$b" ]; then echo "Error while executing topic command : Timed out waiting for a node assignment." >&2; exit 1; fi
    fi
    if [ -f "$FAKE_STATE/urp_n" ]; then
      i=0
      while [ "$i" -lt "$(cat "$FAKE_STATE/urp_n")" ]; do
        printf '\tTopic: orders\tPartition: %d\tLeader: 101\tReplicas: 101,102,103\tIsr: 101\n' "$i"
        i=$((i + 1))
      done
    fi ;;
esac
exit 0
