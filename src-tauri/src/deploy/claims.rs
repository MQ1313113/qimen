//! 主机级资源冲突检查：同一台服务器上的几套部署（或者同一套部署里放在同一台服务器上的几个节点），
//! 端口、目录、内部网段撞了，或者都想独占同一样东西（keepalived、固定的容器名），要在动手之前说出来。
//!
//! 包在清单里用 `[[claim]]` 声明「我在服务器上占什么」；这里把声明按部署的参数和节点算成具体的值，再两两比对。
//! 这是纯计算，不连任何服务器——所以它只知道 Qimen 里保存的部署，**服务器上别的程序占着什么它不知道**
//! （那是各包「检查每台节点」那一步的事）。
//!
//! 同一个节点自己声明的东西之间不比（一个节点上两个角色的端口冲突由包自己的校验脚本管，它知道绑定地址这类细节）。

use std::collections::BTreeMap;

use super::pack::{ClaimKind, Pack, substitute};
use super::runner::{Node, conn_of};

/// 一样被占着的东西
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// 端口范围（单个端口时两头相等）
    Ports(u32, u32),
    /// 目录（已经去掉结尾的 /）
    Dir(String),
    /// 内部网段
    Subnet(String),
    /// 一台服务器上只能有一份的东西
    Exclusive(String),
}

impl What {
    fn clashes(&self, other: &What) -> bool {
        match (self, other) {
            (What::Ports(a, b), What::Ports(c, d)) => a <= d && c <= b,
            // 相同，或者一个在另一个里面
            (What::Dir(a), What::Dir(b)) => a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/")),
            (What::Subnet(a), What::Subnet(b)) | (What::Exclusive(a), What::Exclusive(b)) => a == b,
            _ => false,
        }
    }

    fn show(&self) -> String {
        match self {
            What::Ports(a, b) if a == b => format!("端口 {a}"),
            What::Ports(a, b) => format!("端口 {a}-{b}"),
            What::Dir(d) => format!("目录 {d}"),
            What::Subnet(s) => format!("内部网段 {s}.0/24"),
            What::Exclusive(x) => x.clone(),
        }
    }
}

/// 某个节点在某台服务器上占着的一样东西
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// 哪台服务器（连接 ID）
    pub server: String,
    /// 节点 ID（同一台服务器上有多个节点时带序号）
    pub node_id: String,
    /// 给人看的节点名
    pub node: String,
    pub what: What,
    /// 这是干什么用的（如「HTTP 端口」）
    pub label: String,
}

fn merged(params: &[(String, String)], node: &Node) -> Vec<(String, String)> {
    let mut out = params.to_vec();
    for (k, v) in &node.params {
        match out.iter_mut().find(|(key, _)| key == k) {
            Some(slot) => slot.1 = v.clone(),
            None => out.push((k.clone(), v.clone())),
        }
    }
    out
}

fn is_set(params: &[(String, String)], key: &str) -> bool {
    params.iter().find(|(k, _)| k == key).is_some_and(|(_, v)| !v.is_empty() && v != "false")
}

/// 「8123」或「20000-20399」
fn parse_ports(s: &str) -> Option<(u32, u32)> {
    let (a, b) = match s.split_once('-') {
        Some((a, b)) => (a.trim().parse().ok()?, b.trim().parse().ok()?),
        None => {
            let p: u32 = s.trim().parse().ok()?;
            (p, p)
        }
    };
    (a >= 1 && a <= b && b <= 65535).then_some((a, b))
}

/// 按部署的参数和节点，算出这套部署在各台服务器上占着什么。
/// 算不出来的（参数没填、不是数字）就跳过那一项：没填全的草稿不该报出一堆看不懂的冲突
pub fn holdings(pack: &Pack, layout: &str, nodes: &[Node], params: &[(String, String)]) -> Vec<Held> {
    let mut out = Vec::new();
    for node in nodes {
        let mine = merged(params, node);
        for c in &pack.claims {
            if !(c.on.is_empty() || node.roles.iter().any(|r| c.on.contains(r))) {
                continue;
            }
            if !(c.layouts.is_empty() || c.layouts.iter().any(|l| l == layout)) {
                continue;
            }
            if c.when.as_deref().is_some_and(|k| !is_set(&mine, k)) || c.unless.as_deref().is_some_and(|k| is_set(&mine, k)) {
                continue;
            }
            // 值：来自参数（可以写 ${…}），或者来自节点的某个字段（逗号分隔的多个值，如 MySQL 的实例端口）
            let values: Vec<String> = match (&c.field, &c.value) {
                (Some(f), _) => {
                    let raw = node.fields.get(f).map(|v| v.trim()).filter(|v| !v.is_empty()).map(str::to_string).or_else(|| c.default.clone()).unwrap_or_default();
                    raw.split(',').map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect()
                }
                (None, Some(v)) => substitute(v, &mine).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).into_iter().collect(),
                (None, None) => Vec::new(),
            };
            let label = c.label.clone().or_else(|| {
                // 值正好是一个参数：用它在表单上的名字
                let v = c.value.as_deref()?;
                let key = v.strip_prefix("${")?.strip_suffix('}')?;
                pack.params.iter().find(|p| p.key == key).map(|p| p.label.clone())
            });
            for v in values {
                let what = match c.kind {
                    ClaimKind::Port => {
                        let Some((a, b)) = parse_ports(&v) else { continue };
                        let (a, b) = (i64::from(a) + c.offset, i64::from(b) + c.offset + i64::from(c.span.saturating_sub(1)));
                        if a < 1 || b > 65535 {
                            continue;
                        }
                        What::Ports(a as u32, b as u32)
                    }
                    ClaimKind::Dir => {
                        let d = v.trim_end_matches('/').to_string();
                        if !d.starts_with('/') || d.len() < 2 {
                            continue;
                        }
                        What::Dir(d)
                    }
                    ClaimKind::Subnet => What::Subnet(v),
                    ClaimKind::Exclusive => What::Exclusive(v),
                };
                let label = label.clone().unwrap_or_else(|| what.show());
                out.push(Held { server: conn_of(&node.id).to_string(), node_id: node.id.clone(), node: node.name.clone(), what, label });
            }
        }
    }
    out
}

fn describe(h: &Held) -> String {
    let shown = h.what.show();
    // 用途和东西本身说的是一回事（「内部网段」和「内部网段 172.30.1.0/24」）时不重复
    if shown.starts_with(&h.label) { shown } else { format!("「{}」（{shown}）", h.label) }
}

/// 找出冲突。`mine` 是这套部署占着的，`others` 是别的部署（名字 → 占着的）。
/// 返回给人看的句子，同一处冲突只说一遍
pub fn conflicts(mine: &[Held], others: &BTreeMap<String, Vec<Held>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut say = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    // 这套部署自己：放在同一台服务器上的不同节点之间。只比端口和目录——
    // 内部网段、只能有一份的东西是整套部署共用的（几个节点都在同一个网段里，那正是本意）
    for (i, a) in mine.iter().enumerate() {
        for b in &mine[i + 1..] {
            if a.server == b.server && a.node_id != b.node_id && matches!(a.what, What::Ports(..) | What::Dir(_)) && a.what.clashes(&b.what) {
                say(format!("{} 的{}，和 {} 的{}撞了（它们在同一台服务器上）", a.node, describe(a), b.node, describe(b)));
            }
        }
    }
    // 和别的部署
    for (name, theirs) in others {
        for a in mine {
            for b in theirs.iter().filter(|b| b.server == a.server && a.what.clashes(&b.what)) {
                let server = a.node.split(" #").next().unwrap_or(&a.node);
                say(match (&a.what, &b.what) {
                    (What::Exclusive(x), _) => format!("服务器 {server} 上已经有部署「{name}」的{x}，一台服务器上只能有一份"),
                    _ => format!("服务器 {server} 上：这里的{}，和部署「{name}」的{}撞了", describe(a), describe(b)),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::pack::tests::write_pack;
    use super::*;

    const PACK: &str = r#"
[pack]
id = "c"
name = "c"
version = "0"

[[param]]
key = "HTTP_PORT"
label = "HTTP 端口"
type = "int"
default = "8123"

[[param]]
key = "POOL_BASE"
label = "端口池起点"
type = "int"
default = "20000"

[[param]]
key = "DATA_DIR"
label = "数据目录"
type = "string"
default = "/data/x"

[[param]]
key = "VIP"
label = "VIP"
type = "string"
default = ""

[[param]]
key = "NET"
label = "内部网段"
type = "string"
default = "172.30.1"

[[role]]
id = "db"
label = "数据库"
[[role.field]]
key = "ports"
label = "实例端口"
type = "string"

[[role]]
id = "proxy"
label = "入口"

[[step]]
id = "go"
label = "做"
action = "run"
script = "remote/x.sh"

[[command]]
id = "install"
label = "安装"
steps = ["go"]
checkConflicts = true

[[claim]]
kind = "port"
value = "${HTTP_PORT}"
on = ["proxy"]

[[claim]]
kind = "port"
value = "${POOL_BASE}"
span = 400
label = "内部端口池"
on = ["proxy"]
layouts = ["cluster"]

[[claim]]
kind = "port"
field = "ports"
default = "3306"
label = "实例端口"
on = ["db"]

[[claim]]
kind = "port"
field = "ports"
default = "3306"
offset = 30000
label = "X 协议端口"
on = ["db"]

[[claim]]
kind = "dir"
value = "${DATA_DIR}"

[[claim]]
kind = "subnet"
value = "${NET}"
layouts = ["local"]

[[claim]]
kind = "exclusive"
value = "keepalived（VIP）"
on = ["proxy"]
when = "VIP"
"#;

    fn pack() -> Pack {
        Pack::load(write_pack(PACK, &[("remote/x.sh", "true\n")]).path()).unwrap()
    }
    fn node(id: &str, roles: &[&str], ports: &str) -> Node {
        Node {
            id: id.into(),
            name: id.replace('#', " #"),
            host: "h".into(),
            ssh_host: "h".into(),
            user: "root".into(),
            ssh_port: 22,
            sudo: false,
            roles: roles.iter().map(|r| r.to_string()).collect(),
            fields: if ports.is_empty() { BTreeMap::new() } else { [("ports".to_string(), ports.to_string())].into() },
            params: vec![],
        }
    }
    fn params(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut base: Vec<(String, String)> = [("HTTP_PORT", "8123"), ("POOL_BASE", "20000"), ("DATA_DIR", "/data/x"), ("VIP", ""), ("NET", "172.30.1")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        for (k, v) in pairs {
            base.iter_mut().find(|(key, _)| key == k).unwrap().1 = v.to_string();
        }
        base
    }
    fn whats(h: &[Held]) -> Vec<String> {
        h.iter().map(|x| format!("{}:{}", x.node, x.what.show())).collect()
    }

    #[test]
    fn holdings_follow_roles_layouts_fields_and_conditions() {
        let p = pack();
        // 入口：HTTP 端口 + 端口池（400 个）+ 数据目录；没配 VIP 不占 keepalived；多机集群不占内部网段
        let h = holdings(&p, "cluster", &[node("s1", &["proxy"], "")], &params(&[]));
        assert_eq!(whats(&h), ["s1:端口 8123", "s1:端口 20000-20399", "s1:目录 /data/x"]);
        assert_eq!(h[0].label, "HTTP 端口");
        assert_eq!(h[1].label, "内部端口池");
        // 配了 VIP：多占一个 keepalived；单机集群：占内部网段，不占端口池
        let h = holdings(&p, "local", &[node("s1", &["proxy"], "")], &params(&[("VIP", "10.0.0.100")]));
        assert_eq!(whats(&h), ["s1:端口 8123", "s1:目录 /data/x", "s1:内部网段 172.30.1.0/24", "s1:keepalived（VIP）"]);
        // 数据库：字段里的每个端口各占一个，再各占一个偏移过的；字段没填用默认值
        let h = holdings(&p, "cluster", &[node("s1", &["db"], "3306, 3307"), node("s2", &["db"], "")], &params(&[]));
        assert_eq!(whats(&h), ["s1:端口 3306", "s1:端口 3307", "s1:端口 33306", "s1:端口 33307", "s1:目录 /data/x", "s2:端口 3306", "s2:端口 33306", "s2:目录 /data/x"]);
        // 节点自己的参数盖过部署的（单机集群里每个节点的目录不一样）
        let mut n = node("s1#2", &["proxy"], "");
        n.params = vec![("DATA_DIR".into(), "/data/x/n2/".into())];
        let h = holdings(&p, "single", &[n], &params(&[]));
        assert_eq!((h[1].what.clone(), h[1].server.as_str(), h[1].node.as_str()), (What::Dir("/data/x/n2".into()), "s1", "s1 #2"));
        // 算不出来的跳过：端口不是数字、越界，目录是空的或不是绝对路径
        let h = holdings(&p, "cluster", &[node("s1", &["proxy", "db"], "abc,70000,35536")], &params(&[("HTTP_PORT", ""), ("DATA_DIR", "relative"), ("POOL_BASE", "65500")]));
        assert_eq!(whats(&h), ["s1:端口 35536"]);
    }

    #[test]
    fn conflicts_between_deployments_on_the_same_server() {
        let p = pack();
        let mine = holdings(&p, "cluster", &[node("s1", &["proxy"], ""), node("s2", &["db"], "3306")], &params(&[("VIP", "10.0.0.100")]));
        let hold = |nodes: &[Node], pairs: &[(&str, &str)]| holdings(&p, "cluster", nodes, &params(pairs));
        let against = |name: &str, h: Vec<Held>| conflicts(&mine, &[(name.to_string(), h)].into());

        // 别的服务器上的：不相干
        assert!(against("甲", hold(&[node("s9", &["proxy", "db"], "3306")], &[("VIP", "10.0.0.200")])).is_empty());
        // 同一台服务器、端口和目录都错开了：不撞
        assert!(against("甲", hold(&[node("s1", &["proxy"], "")], &[("HTTP_PORT", "8124"), ("POOL_BASE", "21000"), ("DATA_DIR", "/data/y")])).is_empty());
        // 同一台服务器、全用默认值：端口、端口池、目录都撞
        let c = against("甲", hold(&[node("s1", &["proxy"], "")], &[]));
        assert_eq!(c, [
            "服务器 s1 上：这里的「HTTP 端口」（端口 8123），和部署「甲」的「HTTP 端口」（端口 8123）撞了",
            "服务器 s1 上：这里的「内部端口池」（端口 20000-20399），和部署「甲」的「内部端口池」（端口 20000-20399）撞了",
            "服务器 s1 上：这里的「数据目录」（目录 /data/x），和部署「甲」的「数据目录」（目录 /data/x）撞了",
        ]);
        // 端口落在对方的范围里也算；目录一个在另一个里面也算；只是名字像（/data/xy）不算
        let c = against("甲", hold(&[node("s1", &["proxy"], "")], &[("HTTP_PORT", "20100"), ("POOL_BASE", "30000"), ("DATA_DIR", "/data/x/sub")]));
        assert_eq!(c.len(), 2, "{c:?}");
        assert!(c[0].contains("「内部端口池」（端口 20000-20399），和部署「甲」的「HTTP 端口」（端口 20100）") && c[1].contains("目录 /data/x/sub"), "{c:?}");
        assert!(against("甲", hold(&[node("s1", &["proxy"], "")], &[("HTTP_PORT", "9"), ("POOL_BASE", "30000"), ("DATA_DIR", "/data/xy")])).is_empty());
        // 都要独占 keepalived
        let c = against("甲", hold(&[node("s1", &["proxy"], "")], &[("HTTP_PORT", "9"), ("POOL_BASE", "30000"), ("DATA_DIR", "/y"), ("VIP", "10.0.0.200")]));
        assert_eq!(c, ["服务器 s1 上已经有部署「甲」的keepalived（VIP），一台服务器上只能有一份"]);
        // 数据库实例端口：偏移过的端口撞上对方的普通端口也查得出来
        let c = against("乙", hold(&[node("s2", &["db"], "33306")], &[("DATA_DIR", "/y")]));
        assert_eq!(c, ["服务器 s2 上：这里的「X 协议端口」（端口 33306），和部署「乙」的「实例端口」（端口 33306）撞了"]);
        // 同一处冲突只说一遍；多个部署各说各的
        let both: BTreeMap<String, Vec<Held>> = [("甲".to_string(), hold(&[node("s1", &["proxy"], "")], &[])), ("乙".to_string(), hold(&[node("s1", &["proxy"], "")], &[]))].into();
        assert_eq!(conflicts(&mine, &both).len(), 6);
    }

    #[test]
    fn conflicts_inside_one_deployment_only_between_different_nodes_on_one_server() {
        let p = pack();
        // 同一个节点上两个角色各自声明的东西不比（那是包自己的校验脚本的事）
        let h = holdings(&p, "cluster", &[node("s1", &["proxy", "db"], "8123")], &params(&[]));
        assert!(conflicts(&h, &BTreeMap::new()).is_empty());
        // 单机集群：同一台服务器上的两个节点，目录没错开、端口也一样
        let h = holdings(&p, "single", &[node("s1#1", &["proxy"], ""), node("s1#2", &["proxy"], "")], &params(&[]));
        let c = conflicts(&h, &BTreeMap::new());
        assert_eq!(c, ["s1 #1 的「HTTP 端口」（端口 8123），和 s1 #2 的「HTTP 端口」（端口 8123）撞了（它们在同一台服务器上）", "s1 #1 的「数据目录」（目录 /data/x），和 s1 #2 的「数据目录」（目录 /data/x）撞了（它们在同一台服务器上）"]);
        // 各自的目录和端口错开了就没事
        let mut a = node("s1#1", &["proxy"], "");
        a.params = vec![("DATA_DIR".into(), "/data/x/n1".into()), ("HTTP_PORT".into(), "8124".into())];
        let mut b = node("s1#2", &["proxy"], "");
        b.params = vec![("DATA_DIR".into(), "/data/x/n2".into())];
        assert!(conflicts(&holdings(&p, "single", &[a, b], &params(&[])), &BTreeMap::new()).is_empty());
        // 不同服务器上的节点不比
        let h = holdings(&p, "cluster", &[node("s1", &["proxy"], ""), node("s2", &["proxy"], "")], &params(&[]));
        assert!(conflicts(&h, &BTreeMap::new()).is_empty());
        // 内部网段、只能有一份的东西是整套部署共用的：自己的几个节点之间不算撞，和别的部署才算
        let mut a = node("s1#1", &["proxy"], "");
        a.params = vec![("DATA_DIR".into(), "/data/x/n1".into()), ("HTTP_PORT".into(), "8124".into())];
        let mut b = node("s1#2", &["proxy"], "");
        b.params = vec![("DATA_DIR".into(), "/data/x/n2".into())];
        let h = holdings(&p, "local", &[a, b], &params(&[("VIP", "10.0.0.100")]));
        assert_eq!(h.iter().filter(|x| matches!(x.what, What::Subnet(_) | What::Exclusive(_))).count(), 4);
        assert!(conflicts(&h, &BTreeMap::new()).is_empty());
        let other = holdings(&p, "local", &[node("s1", &["proxy"], "")], &params(&[("HTTP_PORT", "9"), ("DATA_DIR", "/y"), ("VIP", "10.0.0.200")]));
        let c = conflicts(&h, &[("丙".to_string(), other)].into());
        // 两个节点都报同一件事：只说一遍
        assert_eq!(c, ["服务器 s1 上：这里的内部网段 172.30.1.0/24，和部署「丙」的内部网段 172.30.1.0/24撞了", "服务器 s1 上已经有部署「丙」的keepalived（VIP），一台服务器上只能有一份"]);
    }
}
