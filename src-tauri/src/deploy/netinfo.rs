//! 读一台服务器上的网卡地址：选服务器时给「内网地址」填默认值（私有网段那张网卡的 IP）。
//! 只读，命令写死（`ip -4 -o addr show scope global` + 默认路由），不拼任何外部输入。
//!
//! 内网地址 = 服务之间互相访问用的地址；外网地址（外面连服务用）默认是连接的主机地址（云主机的公网 IP 不在网卡上）。

use serde::{Deserialize, Serialize};

/// 一块网卡上的一个 IPv4 地址
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Nic {
    pub name: String,
    pub address: String,
    /// 带前缀长度，如 `10.0.0.11/24`
    pub cidr: String,
    /// 私有网段（10/8、172.16/12、192.168/16、100.64/10）
    pub private: bool,
    /// 默认路由走这块网卡
    pub default: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeNetwork {
    /// 内网地址的默认值：默认路由走的那块网卡上的私有地址，没有就是第一块网卡的私有地址；都没有 = null
    pub lan: Option<String>,
    pub nics: Vec<Nic>,
}

/// 在服务器上跑的只读命令（写死的，不含任何外部输入）
pub const PROBE: &str = "ip -4 -o addr show scope global 2>/dev/null; echo '##default'; ip -4 route show default 2>/dev/null";

/// 这些是容器 / 虚拟网桥的网卡，不是给人用的地址
fn virtual_nic(name: &str) -> bool {
    ["docker", "br-", "veth", "virbr", "cni", "flannel", "cali", "kube-", "vxlan", "tun", "tap", "qimen-", "lo"].iter().any(|p| name == *p || name.starts_with(p))
}

fn ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() || p.len() > 3 || !p.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        out[i] = p.parse::<u8>().ok()?;
    }
    Some(out)
}

/// 私有网段：A 10/8、B 172.16-31、C 192.168/16，以及运营商级 NAT 100.64/10
pub fn is_private(ip: [u8; 4]) -> bool {
    matches!(ip, [10, ..] | [172, 16..=31, ..] | [192, 168, ..] | [100, 64..=127, ..])
}

/// 解析 `PROBE` 的输出
pub fn parse(out: &str) -> NodeNetwork {
    let mut default_nic: Option<String> = None;
    let mut in_default = false;
    let mut nics: Vec<Nic> = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line == "##default" {
            in_default = true;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if in_default {
            // default via 10.0.0.1 dev eth0 proto dhcp src 10.0.0.11 metric 100
            let toks: Vec<&str> = line.split_whitespace().collect();
            if toks.first() == Some(&"default")
                && let Some(i) = toks.iter().position(|t| *t == "dev")
                && let Some(name) = toks.get(i + 1)
            {
                default_nic = Some((*name).to_string());
            }
            continue;
        }
        // 2: eth0    inet 10.0.0.11/24 brd 10.0.0.255 scope global eth0\       valid_lft forever
        let toks: Vec<&str> = line.split_whitespace().collect();
        if toks.len() < 4 || toks[2] != "inet" {
            continue;
        }
        // 第一段是「2:」，第二段是网卡名（可能带 @if5 之类，取 @ 前面）
        let name = toks[1].split('@').next().unwrap_or("").to_string();
        if name.is_empty() || virtual_nic(&name) {
            continue;
        }
        let cidr = toks[3].to_string();
        let addr = cidr.split('/').next().unwrap_or("");
        let Some(ip) = ipv4(addr) else { continue };
        // 链路本地地址（169.254.x.x）不算
        if ip[0] == 169 && ip[1] == 254 {
            continue;
        }
        if nics.iter().any(|n| n.name == name && n.address == addr) {
            continue;
        }
        nics.push(Nic { name, address: addr.to_string(), cidr, private: is_private(ip), default: false });
    }
    for n in nics.iter_mut() {
        n.default = default_nic.as_deref() == Some(n.name.as_str());
    }
    // 内网地址：默认路由那块网卡上的私有地址优先，其次任何私有地址
    let lan = nics.iter().find(|n| n.private && n.default).or_else(|| nics.iter().find(|n| n.private)).map(|n| n.address.clone());
    NodeNetwork { lan, nics }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever\n\
2: eth0    inet 203.0.113.9/28 brd 203.0.113.15 scope global eth0\\       valid_lft forever preferred_lft forever\n\
3: eth1    inet 192.168.1.10/24 brd 192.168.1.255 scope global dynamic eth1\\       valid_lft 86300sec preferred_lft 86300sec\n\
4: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0\\       valid_lft forever preferred_lft forever\n\
5: eth1    inet 10.9.9.9/24 brd 10.9.9.255 scope global secondary eth1\\       valid_lft forever preferred_lft forever\n\
##default\n\
default via 192.168.1.1 dev eth1 proto dhcp src 192.168.1.10 metric 100\n";

    #[test]
    fn picks_the_private_address_of_the_default_route_nic() {
        let n = parse(SAMPLE);
        assert_eq!(n.lan.as_deref(), Some("192.168.1.10"));
        let names: Vec<(&str, &str, bool, bool)> = n.nics.iter().map(|x| (x.name.as_str(), x.address.as_str(), x.private, x.default)).collect();
        assert_eq!(names, [("eth0", "203.0.113.9", false, false), ("eth1", "192.168.1.10", true, true), ("eth1", "10.9.9.9", true, true)]);
    }

    #[test]
    fn no_private_nic_means_no_default() {
        // 只有公网地址：内网地址不填（还是用连接的主机地址）
        let out = "2: eth0    inet 203.0.113.9/28 scope global eth0\n##default\ndefault via 203.0.113.1 dev eth0\n";
        let n = parse(out);
        assert_eq!(n.lan, None);
        assert_eq!(n.nics.len(), 1);
        assert!(!n.nics[0].private);
    }

    #[test]
    fn default_route_is_public_so_use_another_private_nic() {
        let out = "2: eth0    inet 203.0.113.9/28 scope global eth0\n3: eth1    inet 172.20.0.5/16 scope global eth1\n##default\ndefault via 203.0.113.1 dev eth0\n";
        let n = parse(out);
        assert_eq!(n.lan.as_deref(), Some("172.20.0.5"));
        assert!(n.nics[0].default && !n.nics[1].default);
    }

    #[test]
    fn skips_containers_link_local_garbage_and_bad_output() {
        let out = "2: br-1a2b    inet 172.18.0.1/16 scope global br-1a2b\n3: veth9    inet 172.17.0.2/16 scope global veth9\n4: eth0    inet 169.254.1.2/16 scope global eth0\n5: eno1    inet 10.1.2.3/24 scope global eno1\n##default\n";
        let n = parse(out);
        assert_eq!(n.nics.iter().map(|x| x.address.as_str()).collect::<Vec<_>>(), ["10.1.2.3"]);
        assert_eq!(parse("garbage\nnot ip\n").lan, None);
        assert!(!is_private([172, 32, 0, 1]) && is_private([172, 31, 255, 1]) && is_private([100, 64, 0, 1]) && !is_private([100, 128, 0, 1]));
    }

    #[test]
    fn an_interface_with_a_secondary_address_is_not_listed_twice() {
        let out = "2: eth0    inet 10.0.0.1/24 scope global eth0\n2: eth0    inet 10.0.0.1/24 scope global secondary eth0\n##default\ndefault via 10.0.0.254 dev eth0\n";
        assert_eq!(parse(out).nics.len(), 1);
    }
}
