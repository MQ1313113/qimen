-- 冒烟测试：由 deploy.sh smoke 执行，{CLUSTER} 会替换为集群名
DROP DATABASE IF EXISTS chcluster_smoke ON CLUSTER {CLUSTER} SYNC;
CREATE DATABASE chcluster_smoke ON CLUSTER {CLUSTER};

CREATE TABLE chcluster_smoke.events_local ON CLUSTER {CLUSTER}
(
    ts      DateTime,
    user_id UInt64,
    payload String
)
ENGINE = ReplicatedMergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (user_id, ts);

CREATE TABLE chcluster_smoke.events ON CLUSTER {CLUSTER}
AS chcluster_smoke.events_local
ENGINE = Distributed({CLUSTER}, chcluster_smoke, events_local, cityHash64(user_id));

-- 同步写入分布式表，保证返回时各分片已落盘
INSERT INTO chcluster_smoke.events
SELECT now() - number, number, toString(number)
FROM numbers(100000)
SETTINGS distributed_foreground_insert = 1;
