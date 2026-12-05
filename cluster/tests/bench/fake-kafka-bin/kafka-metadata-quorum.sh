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
case " $* " in
  *" describe --status "*)
    [ -f "$FAKE_STATE/quorum_status_fail" ] && { echo "Timed out waiting for a node assignment." >&2; exit 1; }
    printf 'ClusterId:              test\nLeaderId:               1\nLeaderEpoch:            5\nHighWatermark:          1000\n' ;;
  *" describe --replication "*)
    printf 'NodeId\tDirectoryId\tLogEndOffset\tLag\tLastFetchTimestamp\tLastCaughtUpTimestamp\tStatus\n'
    printf '1\tdirA\t1000\t0\t1\t1\tLeader\n2\tdirB\t1000\t0\t1\t1\tFollower\n3\tdirC\t1000\t0\t1\t1\tFollower\n'
    printf '101\tdirD\t1000\t0\t1\t1\tObserver\n102\tdirE\t1000\t0\t1\t1\tObserver\n103\tdirF\t1000\t0\t1\t1\tObserver\n' ;;
esac
exit 0
