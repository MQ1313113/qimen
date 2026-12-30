#!/usr/bin/env bash
# 中控机：生成 MySQL Shell (AdminAPI) 的 JS 脚本，在一台数据库节点上执行。

js_str() { printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g')"; }

js_prelude() {
  local nodes="" hp
  for hp in $DB_NODES; do
    nodes="$nodes{host: \"$(hp_host "$hp")\", port: $(hp_port "$hp")}, "
  done
  cat <<EOF
var CFG = {
  name: $(js_str "$CLUSTER_NAME"),
  user: $(js_str "$CLUSTER_ADMIN_USER"),
  password: $(js_str "$CLUSTER_ADMIN_PASSWORD"),
  nodes: [${nodes%, }]
};
function conn(n) { return {scheme: "mysql", user: CFG.user, password: CFG.password, host: n.host, port: n.port}; }
function addr(n) { return n.host + ":" + n.port; }
function parseAddr(a) { var i = a.lastIndexOf(":"); return {host: a.substring(0, i), port: parseInt(a.substring(i + 1), 10)}; }
function tryConnect(n) {
  try { shell.connect(conn(n)); return true; }
  catch (e) { println("  [跳过] 连接 " + addr(n) + " 失败: " + e.message); return false; }
}
// 依次尝试各节点，返回第一个能拿到的集群对象
function getClusterAny() {
  for (var i = 0; i < CFG.nodes.length; i++) {
    if (!tryConnect(CFG.nodes[i])) continue;
    try {
      var c = dba.getCluster();
      if (c.getName() !== CFG.name) throw new Error("实例属于另一个集群 " + c.getName() + "，与配置的 " + CFG.name + " 不一致");
      return c;
    } catch (e) { println("  [跳过] " + addr(CFG.nodes[i]) + " 上取不到集群: " + e.message); }
  }
  return null;
}
function summary(c) {
  var s = c.status(), rs = s.defaultReplicaSet;
  println("");
  println("==================== 集群 " + s.clusterName + " ====================");
  println("状态: " + rs.status + "（" + rs.statusText + "）");
  println("主节点: " + rs.primary);
  try {
    for (var k in rs.topology) {
      var m = rs.topology[k];
      var lag = (m.replicationLag && m.replicationLag !== "applier_queue_applied") ? "  延迟 " + m.replicationLag : "";
      println("  " + k + "\t" + m.memberRole + "\t" + m.status + "\t" + (m.mode || "") + lag);
    }
  } catch (e) { print(rs.topology); println(""); }
  println("==========================================================");
}
EOF
}

js_init() {
  cat <<EOF
var createOpts = {
  communicationStack: "MYSQL",          // 组通信复用 MySQL 端口，不需额外开放 33061
  memberSslMode: "REQUIRED",
  consistency: $(js_str "$MGR_CONSISTENCY"),
  expelTimeout: $MGR_EXPEL_TIMEOUT,
  autoRejoinTries: $MGR_AUTO_REJOIN_TRIES,
  exitStateAction: "OFFLINE_MODE",      // 被踢出的节点拒绝业务连接，避免读到旧数据
  paxosSingleLeader: true               // 单主模式下由主节点统一协调消息，降低写延迟
};
function checkAndConfigure(n) {
  var r = dba.checkInstanceConfiguration(conn(n));
  if (r.status !== "ok") {
    println(addr(n) + " 配置不满足组复制要求，自动修正并重启: " + JSON.stringify(r));
    dba.configureInstance(conn(n), {restart: true});
    os.sleep(10);
  }
}

// 1. 找已有集群
var cluster = null, hasMeta = false;
for (var i = 0; i < CFG.nodes.length && !cluster; i++) {
  var n = CFG.nodes[i];
  if (!tryConnect(n)) continue;
  var cnt = session.runSql("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'mysql_innodb_cluster_metadata'").fetchOne()[0];
  if (cnt > 0) {
    hasMeta = true;
    try {
      cluster = dba.getCluster();
      if (cluster.getName() !== CFG.name) throw new Error("实例 " + addr(n) + " 属于另一个集群 " + cluster.getName());
      println("已有集群 " + CFG.name + "，经由 " + addr(n) + " 连接");
    } catch (e) { cluster = null; println("  " + addr(n) + ": " + e.message); }
  }
}

// 2. 没有就在第一个实例上创建
if (!cluster) {
  if (hasMeta) throw new Error("发现集群元数据但集群不可用（可能所有节点都宕过机），请执行 ./deploy.sh recover");
  var first = CFG.nodes[0];
  checkAndConfigure(first);
  shell.connect(conn(first));
  println("在 " + addr(first) + " 上创建集群 " + CFG.name);
  cluster = dba.createCluster(CFG.name, createOpts);
}

// 3. 补齐成员：新实例用 clone 全量拷贝（数据量大时也不依赖 binlog 是否已清理）
var topo = cluster.status().defaultReplicaSet.topology;
CFG.nodes.forEach(function (n) {
  var a = addr(n), m = topo[a];
  if (!m) {
    checkAndConfigure(n);
    println("加入实例 " + a + "（clone）...");
    cluster.addInstance(conn(n), {recoveryMethod: "clone", recoveryProgress: 1});
  } else if (m.status === "ONLINE" || m.status === "RECOVERING") {
    println(a + " 已是成员（" + m.status + "）");
  } else {
    println(a + " 状态为 " + m.status + "，尝试重新加入");
    try { cluster.rejoinInstance(conn(n)); } catch (e) { println("  rejoin 失败: " + e.message); }
  }
});

// 4. Router 账号（最小权限，由 AdminAPI 授权）
var routerAccount = $(js_str "$ROUTER_USER@$ADMIN_HOST");
try {
  cluster.setupRouterAccount(routerAccount, {password: $(js_str "$ROUTER_PASSWORD")});
} catch (e) {
  if (/already exists/i.test(e.message)) cluster.setupRouterAccount(routerAccount, {password: $(js_str "$ROUTER_PASSWORD"), update: true});
  else throw e;
}

// 5. root 远程登录 + 老认证方式（老驱动 useSSL=false 时不用另加 allowPublicKeyRetrieval）
shell.connect(conn(parseAddr(cluster.status().defaultReplicaSet.primary)));
var nativeOn = session.runSql("SELECT COUNT(*) FROM information_schema.PLUGINS WHERE PLUGIN_NAME = 'mysql_native_password' AND PLUGIN_STATUS = 'ACTIVE'").fetchOne()[0] == 1;
var authBy = nativeOn ? "IDENTIFIED WITH mysql_native_password BY" : "IDENTIFIED BY";
if (!nativeOn) println("提醒：还没有启用 mysql_native_password（my.cnf 里要有 loose-mysql_native_password = ON 并重启所有实例）：账号按默认方式改，不走 SSL 的 JDBC 连接串要加 allowPublicKeyRetrieval=true");
session.runSql("ALTER USER 'root'@'localhost' " + authBy + " '$ROOT_PASSWORD'");
if ("${ROOT_HOST:-%}" !== "localhost") {
  session.runSql("CREATE USER IF NOT EXISTS 'root'@'${ROOT_HOST:-%}' " + authBy + " '$ROOT_PASSWORD'");
  session.runSql("ALTER USER 'root'@'${ROOT_HOST:-%}' " + authBy + " '$ROOT_PASSWORD'");
  session.runSql("GRANT ALL PRIVILEGES ON *.* TO 'root'@'${ROOT_HOST:-%}' WITH GRANT OPTION");
  println("root 允许从 ${ROOT_HOST:-%} 登录（和本机 root 同一个密码）");
}
EOF
  if [ -n "${APP_USER:-}" ]; then
    cat <<EOF

// 6. 业务库与账号（在主节点上执行，自动同步到所有成员）
shell.connect(conn(parseAddr(cluster.status().defaultReplicaSet.primary)));
session.runSql("CREATE DATABASE IF NOT EXISTS \`$APP_DB\` DEFAULT CHARACTER SET $CHARACTER_SET COLLATE $COLLATION");
session.runSql("CREATE USER IF NOT EXISTS '$APP_USER'@'$APP_HOST' " + authBy + " '$APP_PASSWORD'");
session.runSql("ALTER USER '$APP_USER'@'$APP_HOST' " + authBy + " '$APP_PASSWORD'");
session.runSql("GRANT ALL PRIVILEGES ON \`$APP_DB\`.* TO '$APP_USER'@'$APP_HOST'");
println("业务账号 $APP_USER@'$APP_HOST' → 库 $APP_DB 已就绪");
cluster = dba.getCluster();
EOF
  fi
  echo 'summary(cluster);'
}

js_status() {
  cat <<'EOF'
var c = getClusterAny();
if (!c) throw new Error("取不到集群：所有节点都连不上，或集群已完全宕机（执行 ./deploy.sh recover）");
summary(c);
println("");
println("---- 详细状态 ----");
print(c.status({extended: 0}));
println("");
println("---- 已注册的 Router ----");
try { print(c.listRouters()); println(""); } catch (e) { println(e.message); }
EOF
}

js_switchover() {
  cat <<EOF
var c = getClusterAny();
if (!c) throw new Error("取不到集群");
c.setPrimaryInstance(conn(parseAddr($(js_str "$1"))));
summary(c);
EOF
}

js_remove() {
  cat <<EOF
var c = getClusterAny();
if (!c) throw new Error("取不到集群");
c.removeInstance(conn(parseAddr($(js_str "$1"))), {force: $2});
summary(c);
EOF
}

# 集群所有成员都宕过（如机房断电）后，组复制不会自动恢复，需要用最新的成员重建
js_recover() {
  cat <<EOF
var primary = $(js_str "${1:-}");
var done = false, errors = [];
var order = CFG.nodes.slice();
if (primary) order.unshift(parseAddr(primary));
for (var i = 0; i < order.length && !done; i++) {
  if (!tryConnect(order[i])) continue;
  try {
    var opts = primary ? {primary: primary} : {};
    var c = dba.rebootClusterFromCompleteOutage(CFG.name, opts);
    done = true;
    summary(c);
  } catch (e) {
    errors.push(addr(order[i]) + ": " + e.message);
    // 集群其实还在线（不需要 reboot）
    try {
      var c2 = dba.getCluster();
      summary(c2);
      println("集群并未完全宕机，无需 reboot；如有成员缺失请执行 ./deploy.sh init 补齐");
      done = true;
    } catch (e2) { }
  }
}
if (!done) throw new Error("恢复失败:\n  " + errors.join("\n  ") + "\n可指定数据最新的实例重试: ./deploy.sh recover IP:端口");
EOF
}

# 选一台装了 MySQL Shell 且 SSH 可达的数据库节点
pick_admin_host() {
  local h
  for h in $(db_hosts); do
    if node_exec "$h" "test -x /usr/local/mysql-shell/bin/mysqlsh" </dev/null >/dev/null 2>&1; then
      echo "$h"
      return 0
    fi
  done
  return 1
}

# run_mgr_js < 脚本：JS 从标准输入读入，前面自动拼接 js_prelude
run_mgr_js() {
  local js="$STAGE_DIR/job.js" host rc
  (umask 077 && { js_prelude; cat; } >"$js")
  host=$(pick_admin_host) || { rm -f "$js"; die "没有可用的数据库节点（SSH 不通或尚未执行 install）"; }
  log_info "在 $host 上执行 MySQL Shell"
  set +e
  run_agent "$host" shell_js
  rc=$?
  set -e
  rm -f "$js"
  return $rc
}
