//! 终端底部的服务器监控栏（系统、CPU、内存、硬盘、网络……，参考 MobaXterm）。
//!
//! 做法：在这条 SSH 连接上**另开一个通道**执行一段固定的只读脚本，读回原始数字。几条规矩：
//! - **不往用户的 shell 里注入任何东西**（和「同步到终端目录」同一个原则）：用户看不到、历史记录里也没有。
//! - 脚本是写死的，不拼接任何外部输入。
//! - 这里只取原始计数（CPU 的累计时间片、网卡的累计字节数）；使用率、速率由前端拿相邻两次的差去算——
//!   后端不用为每个会话记状态。
//! - 主要支持 Linux（读 /proc）。macOS / BSD 只取得到系统、核数、内存总量、负载和硬盘；别的系统取不到的项为空，
//!   界面上就不显示那一项。

use std::time::Duration;

use serde::Serialize;

use super::client::Link;
use crate::error::{AppError, AppResult};

/// 一段一段输出，每段前面一行 `##名字`。只读、不依赖 bash（服务器上的默认 shell 可能是 dash / ash）
///
/// 硬盘放在最后、而且有时限：服务器上挂着的网络盘（NFS / CIFS）断了的时候 `df` 会一直卡着不回来——
/// 这正是服务器出毛病、最想看一眼状态的时候。有 `timeout` 命令的系统上给它 4 秒（再过 2 秒强杀），
/// 没回来就输出一行 `##dfstuck`：别的数照常显示，硬盘那一项说「读不出来」。
/// 先拿 `timeout -k 1 1 true` 试一下这台服务器的 timeout 认不认这种写法（老的 busybox 不认），不认就照原来那样直接跑
// sysctl、df 这些在 /usr/sbin、/sbin 里，有的登录环境 PATH 里没有它们
const SCRIPT: &str = "PATH=${PATH:-/usr/bin:/bin}:/usr/local/sbin:/usr/sbin:/sbin; export PATH; LC_ALL=C; export LC_ALL; \
echo '##os'; uname -sr 2>/dev/null; (. /etc/os-release 2>/dev/null; echo \"${PRETTY_NAME:-}\"); \
echo '##host'; hostname 2>/dev/null; \
echo '##cpu'; head -n 1 /proc/stat 2>/dev/null; \
echo '##cores'; (grep -c '^processor' /proc/cpuinfo 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null) | head -n 1; \
echo '##load'; cat /proc/loadavg 2>/dev/null || sysctl -n vm.loadavg 2>/dev/null; \
echo '##mem'; cat /proc/meminfo 2>/dev/null || { printf 'MemTotalBytes: '; sysctl -n hw.memsize 2>/dev/null; }; \
echo '##up'; cat /proc/uptime 2>/dev/null; \
echo '##net'; cat /proc/net/dev 2>/dev/null; \
echo '##users'; who 2>/dev/null | wc -l; \
echo '##disk'; if timeout -k 1 1 true >/dev/null 2>&1; then timeout -k 2 4 df -Pk 2>/dev/null; case $? in 124|137) echo '##dfstuck';; esac; else df -Pk 2>/dev/null; fi; \
echo '##end'";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    pub mount: String,
    pub total_kb: u64,
    pub used_kb: u64,
}

/// 一次采样的原始数据。取不到的项是 None（界面上不显示那一项）
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sample {
    /// 发行版名（如 Rocky Linux 9.4）；取不到时是内核名
    pub os: String,
    /// 内核（uname -sr）
    pub kernel: String,
    pub hostname: String,
    pub cores: Option<u32>,
    /// CPU 的累计时间片（开机以来）：全部 / 空闲（含等 IO）。使用率 = 1 - Δ空闲 / Δ全部
    pub cpu_total: Option<u64>,
    pub cpu_idle: Option<u64>,
    /// 1 分钟平均负载
    pub load1: Option<f64>,
    pub mem_total_kb: Option<u64>,
    /// 可用内存（MemAvailable；老内核没有这一项时用 空闲 + 缓冲 + 缓存）
    pub mem_avail_kb: Option<u64>,
    pub swap_total_kb: Option<u64>,
    pub swap_free_kb: Option<u64>,
    pub uptime_secs: Option<u64>,
    /// 网卡的累计收发字节数（除回环外全部加起来）
    pub net_rx: Option<u64>,
    pub net_tx: Option<u64>,
    /// 真实的文件系统（去掉 tmpfs、容器的叠加层这类）
    pub disks: Vec<Disk>,
    /// 登录着的用户数
    pub users: Option<u32>,
    /// 硬盘用量读不出来：`df` 一直不回来（多半是挂着的网络盘断了）。这时 `disks` 是空的
    pub disk_stuck: bool,
    /// 这一次是等到时限才回来的（脚本卡住了，手里只有卡住之前的那部分）：界面隔久一点再取下一次
    pub timed_out: bool,
    /// 采样时间（本机时钟，毫秒）：前端算速率用
    pub at_ms: i64,
}

/// 不算数的文件系统：内存里的、内核虚拟的、容器和镜像挂出来的
fn is_real_fs(source: &str, mount: &str) -> bool {
    const SKIP_SOURCE: &[&str] = &["tmpfs", "devtmpfs", "overlay", "shm", "none", "udev", "devfs", "map", "squashfs", "efivarfs", "proc", "sysfs", "cgroup", "cgroup2", "run", "ramfs", "nsfs"];
    const SKIP_MOUNT: &[&str] = &["/dev", "/proc", "/sys", "/run", "/snap", "/boot/efi", "/var/lib/docker", "/var/lib/containers", "/var/lib/kubelet", "/System/Volumes", "/private/var/vm"];
    if SKIP_SOURCE.iter().any(|s| source == *s || source.starts_with(&format!("{s} "))) || source.starts_with("/dev/loop") || source.starts_with("map ") {
        return false;
    }
    !SKIP_MOUNT.iter().any(|m| mount == *m || mount.starts_with(&format!("{m}/")))
}

/// 把脚本的输出解析成一次采样。任何一段缺了、格式不认识，都只是那一项为空，不报错
pub fn parse(output: &str, at_ms: i64) -> Sample {
    let mut s = Sample { at_ms, ..Default::default() };
    let mut section = "";
    let (mut free, mut buffers, mut cached) = (None::<u64>, None::<u64>, None::<u64>);
    let (mut rx, mut tx, mut saw_net) = (0u64, 0u64, false);
    let mut os_lines: Vec<&str> = Vec::new();
    for line in output.lines() {
        if let Some(name) = line.strip_prefix("##") {
            section = name.trim();
            if section == "dfstuck" {
                s.disk_stuck = true;
            }
            continue;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match section {
            "os" => os_lines.push(line),
            "host" if s.hostname.is_empty() => s.hostname = line.to_string(),
            "cpu" => {
                // cpu  user nice system idle iowait irq softirq steal …
                let mut it = line.split_whitespace();
                if it.next() == Some("cpu") {
                    let v: Vec<u64> = it.filter_map(|x| x.parse().ok()).collect();
                    if v.len() >= 4 {
                        // 只加前 8 项：后面的 guest 已经算在 user 里了
                        s.cpu_total = Some(v.iter().take(8).sum());
                        s.cpu_idle = Some(v[3] + v.get(4).copied().unwrap_or(0));
                    }
                }
            }
            "cores" if s.cores.is_none() => s.cores = line.parse().ok().filter(|n| *n > 0),
            "load" if s.load1.is_none() => {
                // Linux：「0.52 0.41 0.30 1/234 5678」；macOS：「{ 1.52 1.41 1.30 }」
                s.load1 = line.split_whitespace().find_map(|x| x.parse::<f64>().ok());
            }
            "mem" => {
                let Some((key, rest)) = line.split_once(':') else { continue };
                let Some(n) = rest.split_whitespace().next().and_then(|x| x.parse::<u64>().ok()) else { continue };
                match key.trim() {
                    "MemTotal" => s.mem_total_kb = Some(n),
                    "MemAvailable" => s.mem_avail_kb = Some(n),
                    "MemFree" => free = Some(n),
                    "Buffers" => buffers = Some(n),
                    "Cached" => cached = Some(n),
                    "SwapTotal" => s.swap_total_kb = Some(n),
                    "SwapFree" => s.swap_free_kb = Some(n),
                    // macOS：只有总量（字节）
                    "MemTotalBytes" => s.mem_total_kb = Some(n / 1024),
                    _ => {}
                }
            }
            "up" if s.uptime_secs.is_none() => s.uptime_secs = line.split_whitespace().next().and_then(|x| x.parse::<f64>().ok()).map(|f| f as u64),
            "net" => {
                // 「  eth0: 收字节 包 … (8 列) 发字节 …」；前两行是表头（没有以数字开头的字段）
                let Some((name, rest)) = line.split_once(':') else { continue };
                if name.trim() == "lo" {
                    continue;
                }
                let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if v.len() >= 9 {
                    rx += v[0];
                    tx += v[8];
                    saw_net = true;
                }
            }
            "disk" => {
                // df -P：文件系统 1024块 已用 可用 容量 挂载点。文件系统的名字里可能有空格（macOS 的 map auto_home），从右边数
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 6 {
                    continue;
                }
                let Some(cap) = cols.iter().rposition(|c| c.ends_with('%') && c[..c.len() - 1].parse::<u32>().is_ok()) else { continue };
                if cap < 4 {
                    continue;
                }
                let (Ok(total), Ok(used)) = (cols[cap - 3].parse::<u64>(), cols[cap - 2].parse::<u64>()) else { continue };
                let source = cols[..cap - 3].join(" ");
                let mount = cols[cap + 1..].join(" ");
                if total == 0 || mount.is_empty() || !is_real_fs(&source, &mount) {
                    continue;
                }
                // 同一个设备挂了几处（绑定挂载）只算一次：留挂载点最短的那个
                if let Some(old) = s.disks.iter_mut().find(|d| d.total_kb == total && d.used_kb == used) {
                    if mount.len() < old.mount.len() {
                        old.mount = mount;
                    }
                    continue;
                }
                s.disks.push(Disk { mount, total_kb: total, used_kb: used });
            }
            "users" if s.users.is_none() => s.users = line.parse().ok(),
            _ => {}
        }
    }
    s.kernel = os_lines.first().map(|l| l.to_string()).unwrap_or_default();
    s.os = os_lines.get(1).map(|l| l.to_string()).unwrap_or_else(|| s.kernel.clone());
    if s.mem_avail_kb.is_none()
        && let Some(f) = free
    {
        s.mem_avail_kb = Some(f + buffers.unwrap_or(0) + cached.unwrap_or(0));
    }
    if saw_net {
        s.net_rx = Some(rx);
        s.net_tx = Some(tx);
    }
    // 根目录排最前，其余按挂载点
    s.disks.sort_by(|a, b| (a.mount != "/").cmp(&(b.mount != "/")).then_with(|| a.mount.cmp(&b.mount)));
    s
}

/// 取一次样。另开通道执行，10 秒没回来就算超时
pub async fn sample(link: &Link) -> AppResult<Sample> {
    sample_with(link, SCRIPT, Duration::from_secs(10)).await
}

pub(super) async fn sample_with(link: &Link, script: &str, limit: Duration) -> AppResult<Sample> {
    // 正常只有几 KB；上限防着有人把 /proc 换成了奇怪的东西
    let got = link.capture(script, limit, 1024 * 1024).await?;
    let text = String::from_utf8_lossy(&got.out);
    let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    if got.timed_out {
        // 卡在最后一段（硬盘）上、前面的都读到了：有多少给多少，硬盘那一项说读不出来。
        // 这是没有 timeout 命令可用的系统才会走到的路（有的话脚本自己就把 df 停掉了）
        if text.contains("##disk") {
            let mut s = parse(&text, at_ms);
            s.disks.clear();
            s.disk_stuck = true;
            s.timed_out = true;
            return Ok(s);
        }
        return Err(AppError::Timeout("读取服务器状态超时（10 秒没有读完）".into()));
    }
    if got.refused || !text.contains("##os") {
        return Err(AppError::Ssh("这台服务器不能执行命令（受限的 shell？），取不到运行状态".into()));
    }
    Ok(parse(&text, at_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: &str = "##os
Linux 5.14.0-427.13.1.el9_4.x86_64
Rocky Linux 9.4 (Blue Onyx)
##host
db-prod-01
##cpu
cpu  1000 20 300 8000 500 10 30 40 0 0
##cores
8
##load
0.52 0.41 0.30 2/345 12345
##mem
MemTotal:       16384000 kB
MemFree:         1000000 kB
MemAvailable:    9000000 kB
Buffers:          200000 kB
Cached:          7000000 kB
SwapCached:            0 kB
SwapTotal:       4194300 kB
SwapFree:        4194000 kB
##up
1036800.55 8000000.12
##net
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 9999999   10000    0    0    0     0          0         0  9999999   10000    0    0    0     0       0          0
  eth0: 5000000   40000    0    0    0     0          0         0  3000000   30000    0    0    0     0       0          0
docker0: 100000    1000    0    0    0     0          0         0   200000    2000    0    0    0     0       0          0
##disk
Filesystem     1024-blocks      Used Available Capacity Mounted on
devtmpfs           8000000         0   8000000       0% /dev
tmpfs              8192000         0   8192000       0% /dev/shm
/dev/mapper/rl-root 52403200 23581440  28821760      45% /
/dev/sda1           1038336   250000    788336      25% /boot
/dev/sdb1         209612800 167690240  41922560      80% /data
overlay            52403200  23581440  28821760      45% /var/lib/docker/overlay2/abc/merged
/dev/sdb1         209612800 167690240  41922560      80% /data/mysql
/dev/loop0            65536     65536         0     100% /snap/core/123
##users
       2
##end
";

    #[test]
    fn linux_output_is_parsed() {
        let s = parse(LINUX, 42);
        assert_eq!((s.os.as_str(), s.kernel.as_str(), s.hostname.as_str()), ("Rocky Linux 9.4 (Blue Onyx)", "Linux 5.14.0-427.13.1.el9_4.x86_64", "db-prod-01"));
        assert_eq!(s.cores, Some(8));
        // 全部 = 前 8 项之和；空闲 = idle + iowait
        assert_eq!((s.cpu_total, s.cpu_idle), (Some(9900), Some(8500)));
        assert_eq!(s.load1, Some(0.52));
        assert_eq!((s.mem_total_kb, s.mem_avail_kb, s.swap_total_kb, s.swap_free_kb), (Some(16_384_000), Some(9_000_000), Some(4_194_300), Some(4_194_000)));
        assert_eq!(s.uptime_secs, Some(1_036_800));
        // 回环不算；其余网卡加起来
        assert_eq!((s.net_rx, s.net_tx), (Some(5_100_000), Some(3_200_000)));
        // 只留真实的盘：根目录在最前；同一个设备挂了两处只算一次（留短的那个挂载点）
        assert_eq!(s.disks.iter().map(|d| (d.mount.as_str(), d.total_kb, d.used_kb)).collect::<Vec<_>>(), [("/", 52_403_200, 23_581_440), ("/boot", 1_038_336, 250_000), ("/data", 209_612_800, 167_690_240)]);
        assert_eq!((s.users, s.at_ms), (Some(2), 42));
    }

    #[test]
    fn missing_or_odd_sections_just_leave_fields_empty() {
        // 老内核没有 MemAvailable：用 空闲 + 缓冲 + 缓存
        let old = LINUX.replace("MemAvailable:    9000000 kB\n", "");
        assert_eq!(parse(&old, 0).mem_avail_kb, Some(8_200_000));
        // macOS：没有 /proc
        let mac = "##os\nDarwin 25.3.0\n\n##host\nmbp.local\n##cpu\n##cores\n10\n##load\n{ 1.52 1.41 1.30 }\n##mem\nMemTotalBytes: 34359738368\n##up\n##net\n##disk\n\
Filesystem     1024-blocks      Used Available Capacity  Mounted on\n/dev/disk3s1s1   971350180  11000000 500000000     3%    /\ndevfs                  200       200         0   100%    /dev\n\
/dev/disk3s5     971350180 440000000 500000000    47%    /System/Volumes/Data\nmap auto_home            0         0         0   100%    /System/Volumes/Data/home\n/dev/disk5s1       1000000    400000    600000    40%    /Volumes/My Disk\n##users\n3\n##end\n";
        let s = parse(mac, 0);
        assert_eq!((s.os.as_str(), s.kernel.as_str(), s.cores, s.load1), ("Darwin 25.3.0", "Darwin 25.3.0", Some(10), Some(1.52)));
        assert_eq!((s.mem_total_kb, s.mem_avail_kb, s.cpu_total, s.net_rx, s.uptime_secs), (Some(33_554_432), None, None, None, None));
        // 挂载点里有空格也认得；系统内部的卷不列
        assert_eq!(s.disks.iter().map(|d| d.mount.as_str()).collect::<Vec<_>>(), ["/", "/Volumes/My Disk"]);
        // 一堆乱七八糟的输出：不崩，能认多少认多少
        let junk = parse("hello\n##cpu\ncpu x y\ncpu0 1 2 3 4\n##mem\nMemTotal: abc kB\nnocolon\n##disk\na b c\n/dev/x 10 5 5 zz% /m\n##net\neth0: 1 2 3\n##cores\n0\n##users\nmany\n", 7);
        assert_eq!(junk, Sample { at_ms: 7, ..Default::default() });
        assert_eq!(parse("", 0), Sample::default());
    }

    #[test]
    fn a_df_that_never_comes_back_is_said_so() {
        // 脚本说 df 没回来（##dfstuck）：硬盘读不出来，别的照常
        let head = &LINUX[..LINUX.find("##disk").unwrap()];
        let s = parse(&format!("{head}##users\n3\n##disk\n##dfstuck\n##end\n"), 1);
        assert!(s.disk_stuck && s.disks.is_empty() && !s.timed_out, "{s:?}");
        assert_eq!((s.cores, s.users, s.load1), (Some(8), Some(3), Some(0.52)));
        assert!(!parse(LINUX, 1).disk_stuck);
    }

    /// 在本机用假的 df / timeout 把脚本真跑一遍：df 不回来时脚本自己把它停掉、说一声，别的照常
    #[cfg(unix)]
    #[test]
    fn the_script_gives_df_a_time_limit_when_the_server_has_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str, body: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let run = || {
            let path = format!("{}:{}", dir.path().display(), std::env::var("PATH").unwrap_or_default());
            let out = std::process::Command::new("sh").arg("-c").arg(SCRIPT).env("PATH", path).output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        // 照 coreutils 的用法写的 timeout（-k 秒数 秒数 命令…；到时间杀掉，退出码 124）
        let timeout = "#!/bin/sh\n[ \"$1\" = -k ] && shift 2\nsecs=$1; shift\n\"$@\" &\npid=$!\n( sleep \"$secs\"; kill -9 $pid 2>/dev/null ) >/dev/null 2>&1 &\nw=$!\nwait $pid; rc=$?\nkill $w 2>/dev/null\n[ $rc -gt 128 ] && exit 124\nexit $rc\n";
        let df_ok = "#!/bin/sh\necho 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho '/dev/sda1 1000 400 600 40% /'\n";

        // 一个永远不回来的 df（挂着的网络盘断了就是这样）：4 秒的时限到了就不等，脚本照样走完
        put("timeout", timeout);
        put("df", "#!/bin/sh\nexec sleep 600\n");
        let t0 = std::time::Instant::now();
        let text = run();
        assert!(t0.elapsed() < Duration::from_secs(9), "{:?}", t0.elapsed());
        assert!(text.contains("##dfstuck") && text.trim_end().ends_with("##end"), "{text}");
        let s = parse(&text, 1);
        assert!(s.disk_stuck && s.disks.is_empty(), "{s:?}");
        assert!(!s.os.is_empty() && s.cores.is_some_and(|c| c > 0), "{s:?}");

        // df 正常：经过 timeout 也照常读到，不说卡住
        put("df", df_ok);
        let s = parse(&run(), 1);
        assert!(!s.disk_stuck, "{s:?}");
        assert_eq!(s.disks, [Disk { mount: "/".into(), total_kb: 1000, used_kb: 400 }]);

        // 这台服务器的 timeout 不认这种写法（老的 busybox）：照原来那样直接跑 df
        put("timeout", "#!/bin/sh\necho 'timeout: invalid option -- k' >&2\nexit 1\n");
        let s = parse(&run(), 1);
        assert!(!s.disk_stuck, "{s:?}");
        assert_eq!(s.disks, [Disk { mount: "/".into(), total_kb: 1000, used_kb: 400 }]);
    }

    #[test]
    fn the_script_is_fixed_and_read_only() {
        // 脚本里不该有会改东西的命令，也不该有任何占位符（它不拼接外部输入）
        for bad in ["rm ", "mv ", "> /", ">>", "kill", "sudo", "{}", "%s", "tee "] {
            assert!(!SCRIPT.contains(bad), "脚本里出现了 {bad:?}");
        }
        // 在本机真的跑一遍：sh 能执行、每一段的标记都在
        let out = std::process::Command::new("sh").arg("-c").arg(SCRIPT).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        for mark in ["##os", "##host", "##cpu", "##cores", "##load", "##mem", "##up", "##net", "##disk", "##users", "##end"] {
            assert!(text.contains(mark), "缺 {mark}：\n{text}");
        }
        let s = parse(&text, 1);
        assert!(!s.os.is_empty() && !s.hostname.is_empty() && s.cores.is_some_and(|c| c > 0) && s.mem_total_kb.is_some_and(|m| m > 0), "{s:?}");
        assert!(s.disks.iter().any(|d| d.mount == "/"), "{:?}", s.disks);
    }
}
