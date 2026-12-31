//! 部署包：一个目录 = `pack.toml`（清单）+ 节点侧脚本和静态文件。
//!
//! 新增一个产品只写包，不改 Rust。所以清单的校验要严：写错的地方在加载时就用中文指出来，
//! 不认识的字段直接报错（悄悄忽略的话，写错字段名的人会以为它生效了）。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pack {
    #[serde(rename(deserialize = "pack"))]
    pub meta: Meta,
    #[serde(default, rename(deserialize = "param"))]
    pub params: Vec<Param>,
    #[serde(default, rename(deserialize = "role"))]
    pub roles: Vec<Role>,
    #[serde(default, rename(deserialize = "probe"))]
    pub probes: Vec<Probe>,
    #[serde(default, rename(deserialize = "step"))]
    pub steps: Vec<Step>,
    #[serde(default, rename(deserialize = "command"))]
    pub commands: Vec<Command>,
    /// 部署方式（单节点 / 单机集群 / 多机集群）。一个都没写 = 只有「多机集群」
    #[serde(default, rename(deserialize = "layout"))]
    pub layouts: Vec<Layout>,
    /// 「按顺序做一遍」：几条命令排好先后，用户勾选要做哪些，一条一条执行；某一条失败不耽误后面的
    #[serde(default, rename(deserialize = "plan"))]
    pub plans: Vec<Plan>,
    /// 这个包在服务器上占什么（端口、目录、内部网段、独占的东西）：用来查同一台服务器上几套部署会不会撞
    #[serde(default, rename(deserialize = "claim"))]
    pub claims: Vec<Claim>,
    /// 装好之后别的系统怎么连它（对外的服务端口、管理界面）：只是给人看的说明，界面汇总成「连接信息」，不影响执行
    #[serde(default, rename(deserialize = "endpoint"))]
    pub endpoints: Vec<Endpoint>,
    /// 包所在的目录（加载时填，不在清单里）
    #[serde(skip)]
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndpointKind {
    /// 给业务系统连的服务端口
    Service,
    /// 给人用的管理界面（控制面板）
    Console,
}

/// 一个对外的连接点：担任 `on` 里某个角色的节点上的 `port`。地址不写在这里——界面按部署里的服务器算
/// （外网地址 = 连接的主机地址，内网地址 = 节点的「集群内地址」），配了 `vip` 指的参数时再多列一个 VIP
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Endpoint {
    pub label: String,
    pub kind: EndpointKind,
    /// 端口，可写 `${参数名}`；也可以是「6446」这样的固定值
    pub port: String,
    /// 协议前缀（http / https / mysql / redis / amqp / mqtt…）：给人看的，界面拼成「协议://地址:端口路径」
    #[serde(default)]
    pub scheme: Option<String>,
    /// 地址后面的路径（管理界面常有，如 `/stats`）
    #[serde(default)]
    pub path: Option<String>,
    /// 哪些角色的节点上有它；空 = 所有节点
    #[serde(default)]
    pub on: Vec<String>,
    /// 哪些部署方式下有；空 = 都有（单机集群里只有映射出来的入口端口从外面连得到）
    #[serde(default)]
    pub layouts: Vec<String>,
    /// 账号，可写 `${参数名}`
    #[serde(default)]
    pub user: Option<String>,
    /// 密码是哪个密码类参数（界面只给「复制」，不显示明文）
    #[serde(default)]
    pub password: Option<String>,
    /// 存 VIP 的那个参数：有值时多列一个 VIP 地址
    #[serde(default)]
    pub vip: Option<String>,
    /// 只有这个参数有值时才有（如选了证书才有 TLS 端口）
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub unless: Option<String>,
    /// 给人看的补充说明
    #[serde(default)]
    pub note: Option<String>,
    /// 连接信息里这一行前面的小标签（如「管理账号」「超级管理员」「只读账号」）；不写就按 kind 显示「管理界面」/「服务接口」
    #[serde(default)]
    pub badge: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClaimKind {
    /// 服务器上的一个端口或一段端口（值写「8123」或「20000-20399」）
    Port,
    /// 一个目录（和别人的相同、或者一个在另一个里面都算撞）
    Dir,
    /// 单机集群的内部网段（前三段）
    Subnet,
    /// 一台服务器上只能有一份的东西（值是给人看的名字，如「keepalived（VIP）」）
    Exclusive,
}

/// 一条声明：担任 `on` 里某个角色的节点，在 `layouts` 这几种部署方式下，在它所在的服务器上占着 `value`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Claim {
    pub kind: ClaimKind,
    /// 值，可写 `${参数名}`（节点自己的参数优先）。和 `field` 二选一
    #[serde(default)]
    pub value: Option<String>,
    /// 值来自节点的这个字段（逗号分隔的多个值各算一个，如 MySQL 的实例端口）；字段没填时用 `default`
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
    /// 给人看的用途；不写时，值正好是一个参数就用那个参数的名字
    #[serde(default)]
    pub label: Option<String>,
    /// 哪些角色；空 = 所有节点
    #[serde(default)]
    pub on: Vec<String>,
    /// 哪些部署方式；空 = 都算
    #[serde(default)]
    pub layouts: Vec<String>,
    /// 端口：在值上加这么多（如「AMQP 端口 + 20000」）
    #[serde(default)]
    pub offset: i64,
    /// 端口：从值开始连续占这么多个（如 400 个端口的端口池）；0 和 1 都是只占一个
    #[serde(default)]
    pub span: u32,
    /// 只有这个参数有值时才算（如配了 VIP 才占 keepalived）
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub unless: Option<String>,
}

/// 没写部署方式的包、以及老的部署，都算这一种
pub const LAYOUT_CLUSTER: &str = "cluster";

/// 一种部署方式。`id` 只有三种：
/// - `single`：单节点——一台服务器、一个节点；
/// - `local`：单机集群——一台服务器上起一整套集群；
/// - `cluster`：多机集群——用户自己挑服务器、指派角色。
///
/// 前两种写了 `[[layout.node]]`（预设的节点）：用户只挑一台服务器，角色和字段照预设来。
/// 预设了多个节点 = 在那一台服务器上起多个节点：每个节点要有自己的地址（`address`，通常是单机内部网络里的一个 IP），
/// 并用 `[layout.node.params]` 把部署目录、数据目录之类错开。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Layout {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub hint: Option<String>,
    /// 这种方式下固定的参数值：表单里不让填，执行时以这里为准（如单节点时「允许不满足高可用」= true）
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default, rename(deserialize = "node"))]
    pub nodes: Vec<LayoutNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LayoutNode {
    pub roles: Vec<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    /// 这个节点的地址，可写 `${参数名}`；不写 = 用服务器自己的地址（只有一个预设节点时）
    #[serde(default)]
    pub address: Option<String>,
    /// 只对这个节点生效的参数值，可写 `${参数名}`（引用的是整个部署的值），如 `BASE_DIR = "${BASE_DIR}/n1"`
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Meta {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// 在哪些系统上端到端验证过；空着的包在界面上标「未经真机验证」
    #[serde(default)]
    pub verified: Vec<String>,
    /// 在界面上的先后（新建部署时的下拉框、包列表）：小的排前面，越大越靠后；不写 = 排在内置包之后、按目录名排
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i64>,
}

/// 挂在另一条命令后面（`after`）的命令和那条是什么关系
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pair {
    /// 反过来做：挂载 ⇄ 卸载、放行端口 ⇄ 关闭端口
    Reverse,
    /// 同一件事的另一种做法（不分先后）
    Also,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamKind {
    String,
    Int,
    Bool,
    Password,
    Enum,
    /// 多选：从 `options` 里勾几个（可以一个都不勾）。存的、交给节点脚本的是勾中的那几个值，用空格隔开
    /// （界面上是一组勾选框——原来这种参数是 string，要人照着说明手打英文词）
    Multi,
    Text,
    /// 运行 Qimen 的这台电脑上的一个文件（离线镜像包、安装包、证书）。保存的是本机路径；
    /// 由 `action = "upload"` 的步骤传到节点上，节点脚本拿到的环境变量是**文件名**（不带本机目录）
    File,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Param {
    /// 变量名，原样作为环境变量交给节点脚本
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: ParamKind,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub required: bool,
    /// 值必须整体匹配的正则
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
    /// 只在这些部署方式下用得着（表单里别的方式不显示）；空 = 都用
    #[serde(default)]
    pub layouts: Vec<String>,
    /// 只在别的参数取这几个值时才用得着（表单里不显示，值照样保存、照样交给节点脚本）。
    /// 如 Nginx 的「跳转到」只在 `SITE_TYPE = ["redirect"]` 时显示。只能引用全局的 enum / bool 参数
    #[serde(default)]
    pub show_when: BTreeMap<String, Vec<String>>,
    /// 可选的值到服务器上去问：写一个步骤的 id（`action = "run"`），界面打开这条命令的参数框时
    /// 在第一台目标服务器上执行它，标准输出每行「值<TAB>给人看的说明」就是一个选项。只能用在命令自己的 string 参数上
    #[serde(default)]
    pub options_from: Option<String>,
    /// enum 的每个选项给人看的名字（和 `options` 一一对应）；不写就直接显示选项本身
    #[serde(default)]
    pub option_labels: Vec<String>,
    /// 作废的旧默认值：部署里保存的值正好是其中一个时，当作没填、用现在的默认值。
    /// 给「以前的默认值已经用不了」的情况用（MinIO 的官方镜像从 Docker Hub 撤掉了）——老部署不用用户挨个去改
    #[serde(default)]
    pub retired: Vec<String>,
    /// 留空时自动生成一次：`password:24` / `hex:32` / `alnum:8`（冒号后是长度）；
    /// `b64url:16` 是 16 个随机字节的 base64url（不带填充，22 个字符；Kafka 的 KRaft 集群 ID 就是这种）
    #[serde(default)]
    pub generate: Option<String>,
    /// 文件类型参数：除了选这台电脑上的文件，还可以选**服务器上已有的这个文件**（绝对路径）。
    /// 现在是「服务器准备」签好的 IP 证书（/etc/qimen/ip-cert/...），部署时在节点上直接复制一份过去
    #[serde(default)]
    pub server_file: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    String,
    Int,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RoleField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: FieldKind,
    #[serde(default)]
    pub required: bool,
    /// 同角色的节点之间不能重复（如 keeper 编号）
    #[serde(default)]
    pub unique: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Role {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub min: usize,
    #[serde(default)]
    pub max: Option<usize>,
    /// 数量必须是奇数（投票类组件）
    #[serde(default)]
    pub odd: bool,
    #[serde(default, rename(deserialize = "field"))]
    pub fields: Vec<RoleField>,
}

/// 探测：节点脚本。退出码 0 = 健康；1 = 不健康（标准输出是原因）；其他（含超时）= 查不出来
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Probe {
    pub id: String,
    pub label: String,
    pub script: String,
    #[serde(default = "d30")]
    pub timeout: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// 逐台执行，一台失败就停
    Serial,
    /// 同时执行，全部跑完再看结果
    #[default]
    Parallel,
    /// 逐台执行，每台做完要过 `gate` 探测才动下一台
    Rolling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// 在节点上执行脚本
    Run,
    /// 把包里的一个目录推到节点
    Push,
    /// 把用户在「文件」类型参数里选的本机文件传到节点的 `dest` 目录下（文件名不变）。
    /// 那个参数没填时整步跳过；节点上已有内容相同的文件时不重复传
    Upload,
    /// 反复探测直到健康
    Wait,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Step {
    pub id: String,
    pub label: String,
    /// 在哪些角色的节点上执行；空 = 所有节点
    #[serde(default)]
    pub on: Vec<String>,
    #[serde(default)]
    pub mode: Mode,
    pub action: Action,
    #[serde(default)]
    pub script: Option<String>,
    /// 脚本的位置参数，可写 `${参数名}`（会出现在节点的进程列表里，密码类参数不允许）
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub src: Option<String>,
    /// 推送 / 上传的目标目录，可写 `${参数名}`
    #[serde(default)]
    pub dest: Option<String>,
    /// upload：要上传哪个「文件」类型的参数
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub probe: Option<String>,
    /// 单台节点的超时（秒）；wait 是「最多等多久」
    #[serde(default = "d600")]
    pub timeout: u64,
    /// 动手之前先在所有目标节点上做的只读检查（探测）：有一台没通过就一台都不动
    #[serde(default)]
    pub precheck: Option<String>,
    /// 滚动时每做完一台必须通过的探测
    #[serde(default)]
    pub gate: Option<String>,
    #[serde(default = "d300", alias = "gate_timeout")]
    pub gate_timeout: u64,
    /// 滚动时每台通过 gate 后再多等几秒
    #[serde(default)]
    pub settle: u64,
    /// wait / gate 两次探测之间隔几秒
    #[serde(default = "d3")]
    pub interval: u64,
    /// 只在第一台目标节点上执行（冒烟测试、在任意一台节点上执行一次就行的检查）
    #[serde(default)]
    pub single: bool,
    /// 只有这个参数有值（bool 参数为 true）时才执行；为空时整步跳过（如没配 VIP 就不碰 keepalived）
    #[serde(default)]
    pub when: Option<String>,
    /// 和 when 相反：这个参数有值时整步跳过（如「让出 VIP」只在没填 VIP 时做）
    #[serde(default)]
    pub unless: Option<String>,
    /// 把每台节点脚本输出的最后一行记下来，交给这条命令后面的步骤：环境变量 `QIMEN_COLLECT_<名字>`，
    /// 每台一行「地址 那一行输出」。用于「每台节点生成配置时要知道别的节点的情况」（如各节点的硬件）
    #[serde(default)]
    pub collect: Option<String>,
    /// 滚动时先问每台节点「现在是什么身份」（探测脚本的标准输出，如 leader / follower），按身份排序再动。
    /// 列在 order_last 里的身份排在后面，**越靠后写的越晚动**（如 `["core", "seed"]`：其余的先、core 其次、seed 最后）；
    /// 问不出身份的排在最最后（它可能正是最不该先动的那个）
    #[serde(default)]
    pub order: Option<String>,
    #[serde(default, rename = "orderLast")]
    pub order_last: Vec<String>,
    /// 只在这些部署方式下执行（如「建单机集群的内部网络」只在 local 下做）；空 = 都执行
    #[serde(default)]
    pub layouts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Plan {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub hint: Option<String>,
    /// 按先后顺序列出的命令 id。只能放「不用另外填参数」的命令
    pub commands: Vec<String>,
    /// 默认勾上的那几条（不写 = 一条都不勾，让用户自己挑）
    #[serde(default)]
    pub default: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Command {
    pub id: String,
    pub label: String,
    /// 界面上归到哪一组（只是把按钮分组摆放；不写就不分组）
    #[serde(default)]
    pub group: Option<String>,
    pub steps: Vec<String>,
    #[serde(default)]
    pub hint: Option<String>,
    /// 危险命令（停止、销毁、升级）：执行前要用户确认
    #[serde(default)]
    pub danger: bool,
    /// 确认框里的说明
    #[serde(default)]
    pub confirm: Option<String>,
    /// 执行前先看和同一台服务器上别的部署撞不撞（端口、目录……）；撞了要用户确认才继续。安装类的命令打开
    #[serde(default)]
    pub check_conflicts: bool,
    /// 做完这条命令之后还有一步要用户做（分两步的事：换 IP → 确认、加 SSH 端口 → 关旧端口）：
    /// 界面上常驻一条提醒，带着去做那一步的按钮，直到那一步做成（或用户收起）
    #[serde(default)]
    pub follow_up: Option<FollowUp>,
    /// 这条命令是另一条命令的「下一步 / 反过来做」（确认新地址、关旧端口、卸载…）：界面上紧挨着那条命令、框在一起显示
    #[serde(default)]
    pub after: Option<String>,
    /// 写了 `after` 时，和那条命令是什么关系（界面上两个按钮之间画什么）：
    /// 不写 = 下一步（先做那条、再做这条，画箭头）；`reverse` = 反过来做（挂载 ⇄ 卸载）；`also` = 同一件事的另一种做法
    #[serde(default)]
    pub pair: Option<Pair>,
    /// 这条命令用到的全局参数：点命令时界面把它们摆出来（带着部署里保存的值），执行时存回部署。
    /// 给「每条命令是一件独立的事」的包用——设置不用藏在「编辑部署」里
    #[serde(default)]
    pub uses: Vec<String>,
    /// `uses` 里至少要填一项的那几个：都空着时这条命令无事可做，不执行（而不是跑一遍、显示成功）
    #[serde(default)]
    pub needs: Vec<String>,
    /// 这条命令做成之后，把命令的一个密码参数存成部署的密码（「修改账号密码」：先到服务里改，改成了才更新 Qimen 里保存的）
    #[serde(default)]
    pub saves: Option<Saves>,
    /// 只在这几种部署方式下有这条命令（不写 = 都有）。同一个包里不同的部署方式是两套做法时用
    /// （MySQL 的单节点是 Docker 里的一个实例，没有「切换主节点」这些集群的命令）
    #[serde(default)]
    pub layouts: Vec<String>,
    /// 只在全局参数取这几个值时才能执行（如「发布网站文件」只给静态网站）：别的值时界面上按钮是灰的、写明原因，
    /// 后端在连任何服务器、传任何文件之前就拒绝（不执行）。只能引用全局的 enum / bool 参数
    #[serde(default)]
    pub only_when: BTreeMap<String, Vec<String>>,
    /// 不满足 onlyWhen 时告诉用户该怎么办（不写就自动拼一句「「站点类型」现在是…，只在…时能用」）
    #[serde(default)]
    pub only_when_hint: Option<String>,
    /// 这条命令自己的参数（如升级的镜像）
    #[serde(default, rename(deserialize = "param"))]
    pub params: Vec<Param>,
}

/// 命令做成之后要存下来的密码：值是命令自己的密码参数 `param`（留空时引擎按目标参数的 `generate` 现生成一个），
/// 存到哪个密码由命令的另一个参数 `by`（enum）的取值决定：`to[<by 的值>]` = 部署的密码类参数。
/// 节点脚本拿到的 `param` 永远是有值的；它要做的是「到服务里把密码改掉、确认新密码能用」，全部步骤都成功引擎才保存
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Saves {
    pub param: String,
    pub by: String,
    pub to: BTreeMap<String, String>,
    /// 这一步（在所有目标节点上）做成之后就算改成了：引擎当场把新密码存进部署，
    /// 后面的步骤拿到的目标密码参数已经是新的（可以直接接着用原有的「生成配置」「同步配置」「重启」步骤）。
    /// 不写 = 整条命令全部做成才保存
    #[serde(default)]
    pub after: Option<String>,
}

impl Command {
    /// 这次执行要存到哪个密码参数（命令没有 `saves`、或者 `by` 的值不在表里时是 None）
    pub fn save_target(&self, command_params: &BTreeMap<String, String>) -> Option<&str> {
        let s = self.saves.as_ref()?;
        let by = command_params.get(&s.by).filter(|v| !v.is_empty()).cloned().or_else(|| self.params.iter().find(|p| p.key == s.by).and_then(|p| p.default.clone()))?;
        s.to.get(&by).map(String::as_str)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct FollowUp {
    /// 接下来要做的那条命令的 id
    /// （可以不写：只是提醒用户去做一件 Qimen 之外的事，比如改连接设置）
    #[serde(default)]
    pub command: Option<String>,
    /// 提醒的话
    pub text: String,
    /// 要在多少秒之内做（服务器那边到点会自动撤销时写上；界面上倒计时）
    #[serde(default)]
    pub within: Option<u64>,
    /// 超过时限之后提醒换成这句话
    #[serde(default)]
    pub expired: Option<String>,
    /// 只有这次执行的输出里出现了这段文字才提醒（同一条命令有时要下一步、有时不要：地址没变的固定 IP 自己就确认了）
    #[serde(default)]
    pub if_output: Option<String>,
    /// 这一步要用户去改这台服务器的连接设置（地址、端口、登录方式、用户名、密码变了）：
    /// 提醒里放一个直接打开连接设置的按钮，不用自己切到「连接」那边去找
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub connection: bool,
}

fn d3() -> u64 {
    3
}
fn d30() -> u64 {
    30
}
fn d300() -> u64 {
    300
}
fn d600() -> u64 {
    600
}

fn is_id(s: &str) -> bool {
    let mut it = s.chars();
    matches!(it.next(), Some(c) if c.is_ascii_lowercase()) && it.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_param_key(s: &str) -> bool {
    let mut it = s.chars();
    matches!(it.next(), Some(c) if c.is_ascii_uppercase()) && it.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// 包内的相对路径：不能是绝对路径，不能往上跳
fn is_inner_path(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('/') && !s.contains('\\') && s.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// `${NAME}` 里出现的名字
pub fn placeholders(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        rest = &rest[i + 2..];
        match rest.find('}') {
            Some(j) => {
                out.push(rest[..j].to_string());
                rest = &rest[j + 1..];
            }
            None => break,
        }
    }
    out
}

/// 把 `${NAME}` 换成值；没有这个名字时报错（不会留着占位符原样发出去）
pub fn substitute(s: &str, vars: &[(String, String)]) -> AppResult<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let j = after.find('}').ok_or_else(|| AppError::Invalid(format!("「{s}」里的 ${{ 没有配对的 }}")))?;
        let name = &after[..j];
        let v = vars.iter().find(|(k, _)| k == name).ok_or_else(|| AppError::Invalid(format!("「{s}」引用了不存在的参数 {name}")))?;
        out.push_str(&v.1);
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn check_generate(spec: &str) -> bool {
    match spec.split_once(':') {
        Some((kind, n)) => matches!(kind, "password" | "hex" | "alnum" | "b64url") && n.parse::<usize>().is_ok_and(|n| (4..=128).contains(&n)),
        None => false,
    }
}

/// 校验一条「某个参数取这几个值」的规则（参数的 showWhen / 命令的 showWhen）：
/// 引用的参数要在 `pool` 里、不能是密码或文件类型，值要是那个参数能取的值
fn check_cond(pool: &[Param], key: &str, values: &[String], at: &str, errs: &mut Vec<String>) {
    match pool.iter().find(|p| p.key == key) {
        None => errs.push(format!("{at}：引用了不存在的参数 {key}")),
        Some(p) if matches!(p.kind, ParamKind::Password | ParamKind::File) => errs.push(format!("{at}：不能引用密码或文件类型的参数 {key}")),
        Some(p) => {
            if values.is_empty() {
                errs.push(format!("{at}：里的「{key}」没有写可以取哪些值"));
            }
            for v in values {
                if let Err(e) = check_value(p, v) {
                    errs.push(format!("{at}：里的「{key}」不能取「{v}」（{e}）"));
                }
            }
        }
    }
}

fn check_params(params: &[Param], seen: &mut HashSet<String>, scope: &str, errs: &mut Vec<String>) {
    for p in params {
        let at = format!("{scope}参数 {}", p.key);
        if !is_param_key(&p.key) {
            errs.push(format!("{at}：参数名只能用大写字母、数字、下划线，且以字母开头"));
        }
        if p.key.starts_with("QIMEN_") {
            errs.push(format!("{at}：QIMEN_ 开头的名字留给引擎自己用"));
        }
        if !seen.insert(p.key.clone()) {
            errs.push(format!("{at}：参数名重复"));
        }
        if p.label.trim().is_empty() {
            errs.push(format!("{at}：缺少 label（表单上显示的名字）"));
        }
        if !p.retired.is_empty() {
            match &p.default {
                None => errs.push(format!("{at}：写了 retired（作废的旧默认值）就要有 default（换成什么）")),
                Some(d) if p.retired.contains(d) => errs.push(format!("{at}：retired 里不能有现在的默认值")),
                _ => {}
            }
            if p.kind == ParamKind::Password {
                errs.push(format!("{at}：密码类参数不能写 retired"));
            }
        }
        if p.kind == ParamKind::Enum && p.options.is_empty() {
            errs.push(format!("{at}：enum 类型必须给出 options"));
        }
        if p.kind == ParamKind::Multi && p.options.is_empty() && p.options_from.is_none() {
            errs.push(format!("{at}：multi 类型必须给出 options"));
        }
        if !matches!(p.kind, ParamKind::Enum | ParamKind::Multi) && !p.options.is_empty() {
            errs.push(format!("{at}：只有 enum / multi 类型才能写 options"));
        }
        // 多选的值是「勾中的几个用空格隔开」：选项本身不能是空的、不能带空白，也不能重复
        if p.kind == ParamKind::Multi {
            if p.options.iter().any(|o| o.is_empty() || o.contains(char::is_whitespace)) {
                errs.push(format!("{at}：multi 类型的选项不能是空的、不能带空白"));
            }
            if p.options.iter().collect::<HashSet<_>>().len() != p.options.len() {
                errs.push(format!("{at}：multi 类型的选项有重复的"));
            }
        }
        if !p.option_labels.is_empty() && p.option_labels.len() != p.options.len() {
            errs.push(format!("{at}：optionLabels 要和 options 一样多（一一对应）"));
        }
        if (p.min.is_some() || p.max.is_some()) && p.kind != ParamKind::Int {
            errs.push(format!("{at}：min / max 只对 int 类型有意义"));
        }
        if let (Some(a), Some(b)) = (p.min, p.max)
            && a > b
        {
            errs.push(format!("{at}：min 比 max 大"));
        }
        if let Some(pat) = &p.pattern
            && Regex::new(&format!("^(?:{pat})$")).is_err()
        {
            errs.push(format!("{at}：pattern 不是合法的正则表达式"));
        }
        if let Some(g) = &p.generate {
            if !matches!(p.kind, ParamKind::Password | ParamKind::String) {
                errs.push(format!("{at}：generate 只能用在 password / string 类型上"));
            }
            if !check_generate(g) {
                errs.push(format!("{at}：generate 要写成 password:24、hex:32 或 alnum:8 这样（长度 4～128）"));
            }
            if p.default.is_some() {
                errs.push(format!("{at}：generate 和 default 不能同时写"));
            }
        }
        if let Some(sf) = &p.server_file {
            if p.kind != ParamKind::File {
                errs.push(format!("{at}：serverFile 只能用在 file 类型上"));
            }
            if !sf.starts_with('/') || sf.ends_with('/') || sf.trim_start_matches('/').split('/').any(|seg| seg == ".." || seg.is_empty()) || !sf.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')) || file_name_of(&format!("{SERVER_FILE}{sf}")).is_none() {
                errs.push(format!("{at}：serverFile 要写成服务器上的绝对路径（字母、数字和 / . _ -）"));
            }
        }
        if p.kind == ParamKind::File && (p.default.is_some() || p.pattern.is_some()) {
            errs.push(format!("{at}：file 类型不能写 default / pattern（它是用户电脑上的路径，每个人都不一样）"));
        }
        if p.kind == ParamKind::Password && p.default.is_some() {
            errs.push(format!("{at}：密码不能在清单里写默认值（包是明文文件）"));
        }
        // 默认值本身也要过一遍这个参数的规则
        if let Some(d) = &p.default
            && let Err(e) = check_value(p, d)
        {
            errs.push(format!("{at}：默认值不合规——{e}"));
        }
    }
}

/// 一个值是否符合参数的类型和约束。返回给用户看的原因
pub fn check_value(p: &Param, v: &str) -> Result<(), String> {
    if v.contains('\0') {
        return Err("不能包含空字符".into());
    }
    if p.kind != ParamKind::Text && v.contains('\n') {
        return Err("不能换行".into());
    }
    match p.kind {
        ParamKind::Int => {
            let n: i64 = v.parse().map_err(|_| "必须是整数".to_string())?;
            if p.min.is_some_and(|m| n < m) || p.max.is_some_and(|m| n > m) {
                return Err(match (p.min, p.max) {
                    (Some(a), Some(b)) => format!("必须在 {a}～{b} 之间"),
                    (Some(a), None) => format!("不能小于 {a}"),
                    (None, Some(b)) => format!("不能大于 {b}"),
                    (None, None) => unreachable!(),
                });
            }
        }
        ParamKind::Bool => {
            if !matches!(v, "true" | "false") {
                return Err("必须是 true 或 false".into());
            }
        }
        ParamKind::Enum => {
            if !p.options.iter().any(|o| o == v) {
                return Err(format!("只能是：{}", p.options.join(" / ")));
            }
        }
        // 选项到服务器上去问的多选：可选的值只有服务器知道，这里只管格式（由节点脚本再查一遍）
        ParamKind::Multi if p.options_from.is_some() => {
            if v.chars().any(|c| matches!(c, '\'' | '"' | '`' | '$' | '\\' | ';')) {
                return Err("里面有引号、$、分号这类字符".into());
            }
        }
        ParamKind::Multi => {
            if let Some(bad) = v.split_whitespace().find(|t| !p.options.iter().any(|o| o == t)) {
                return Err(format!("里面有不认识的选项「{bad}」（可以选的：{}）", p.options.join(" / ")));
            }
        }
        ParamKind::File if server_file(v).is_some() => {
            let path = server_file(v).unwrap_or_default();
            if !path.starts_with('/') || path.ends_with('/') || path.split('/').any(|seg| seg == "..") || path.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`' | '$' | '\\')) {
                return Err("服务器上的文件要写完整的绝对路径（不能有空白、引号、..）".into());
            }
            if file_name_of(path).is_none() {
                return Err("服务器上那个文件的名字里有空白、引号这类字符".into());
            }
        }
        ParamKind::File => {
            if !Path::new(v).is_absolute() || v.ends_with('/') || v.ends_with('\\') {
                return Err("要填文件的完整路径".into());
            }
            if file_name_of(v).is_none() {
                return Err("文件名里不能有空白、引号这类字符（传到服务器上不好用），请先把文件改个名".into());
            }
        }
        ParamKind::String | ParamKind::Password | ParamKind::Text => {}
    }
    if let Some(pat) = &p.pattern
        && let Ok(re) = Regex::new(&format!("^(?:{pat})$"))
        && !re.is_match(v)
    {
        // 先说「格式不对」，再说要什么样的（原来直接把这一项的说明原文当报错，看不出是格式的问题）：
        // 能把格式要求翻成大白话的用大白话，翻不了的给这一项的说明，都没有才给正则
        return Err(match (describe_pattern(pat), &p.hint) {
            (Some(plain), _) => format!("格式不对：{plain}"),
            (None, Some(hint)) => format!("格式不对。{hint}"),
            (None, None) => format!("格式不对（要符合：{pat}）"),
        });
    }
    Ok(())
}

/// 把简单的格式要求翻成大白话。只认「`[字符集]` 后面跟 `+` `*` `?` `{m,n}`」这种写法、最多两段；
/// 分组、「或」、转义这些认不出来的返回 None（宁可不说，也不说错）
fn describe_pattern(pat: &str) -> Option<String> {
    struct Part {
        letters: Option<&'static str>,
        digits: bool,
        symbols: Vec<char>,
        min: usize,
        max: Option<usize>,
    }
    fn class(body: &str) -> Option<(Option<&'static str>, bool, Vec<char>)> {
        if body.is_empty() || body.starts_with('^') || body.contains('\\') || body.contains('[') {
            return None;
        }
        let cs: Vec<char> = body.chars().collect();
        let (mut upper, mut lower, mut digits, mut symbols) = (false, false, false, Vec::new());
        let mut i = 0;
        while i < cs.len() {
            if i + 2 < cs.len() && cs[i + 1] == '-' {
                match (cs[i], cs[i + 2]) {
                    ('A', 'Z') => upper = true,
                    ('a', 'z') => lower = true,
                    ('0', '9') => digits = true,
                    _ => return None,
                }
                i += 3;
            } else {
                if cs[i].is_alphanumeric() || cs[i].is_whitespace() {
                    return None;
                }
                symbols.push(cs[i]);
                i += 1;
            }
        }
        let letters = match (upper, lower) {
            (true, true) => Some("字母"),
            (false, true) => Some("小写字母"),
            (true, false) => Some("大写字母"),
            (false, false) => None,
        };
        Some((letters, digits, symbols))
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut rest = pat;
    while !rest.is_empty() {
        let inner = rest.strip_prefix('[')?;
        let end = inner.find(']')?;
        let (letters, digits, symbols) = class(&inner[..end])?;
        rest = &inner[end + 1..];
        let (min, max) = if let Some(r) = rest.strip_prefix('+') {
            rest = r;
            (1, None)
        } else if let Some(r) = rest.strip_prefix('*') {
            rest = r;
            (0, None)
        } else if let Some(r) = rest.strip_prefix('?') {
            rest = r;
            (0, Some(1))
        } else if let Some(r) = rest.strip_prefix('{') {
            let close = r.find('}')?;
            let q = &r[..close];
            rest = &r[close + 1..];
            match q.split_once(',') {
                None => {
                    let n: usize = q.parse().ok()?;
                    (n, Some(n))
                }
                Some((a, "")) => (a.parse().ok()?, None),
                Some((a, b)) => (a.parse().ok()?, Some(b.parse().ok()?)),
            }
        } else {
            (1, Some(1))
        };
        parts.push(Part { letters, digits, symbols, min, max });
    }
    // 「字母、数字和 . _ -」；开头那一个字符用「或」连
    let say = |p: &Part, or: bool| {
        let mut kinds: Vec<String> = Vec::new();
        if let Some(l) = p.letters {
            kinds.push(l.to_string());
        }
        if p.digits {
            kinds.push("数字".into());
        }
        let symbols = p.symbols.iter().map(char::to_string).collect::<Vec<_>>().join(" ");
        match (kinds.is_empty(), symbols.is_empty()) {
            (false, true) => kinds.join(if or { "或" } else { "、" }),
            (true, false) => symbols,
            (false, false) => format!("{}{}{symbols}", kinds.join("、"), if or { "或 " } else { "和 " }),
            (true, true) => String::new(),
        }
    };
    match parts.as_slice() {
        [one] => {
            let mut out = format!("只能有{}", say(one, false));
            if one.min > 1 {
                out.push_str(&format!("，至少 {} 个字符", one.min));
            }
            if let Some(max) = one.max.filter(|m| *m > 1) {
                out.push_str(&format!("，最多 {max} 个字符"));
            }
            Some(out)
        }
        [first, more] if first.min == 1 && first.max == Some(1) => {
            let mut out = format!("要以{}{}开头，后面只能有{}", say(first, true), if first.symbols.is_empty() { "" } else { " " }, say(more, false));
            if let Some(max) = more.max {
                out.push_str(&format!("，一共最多 {} 个字符", max + 1));
            }
            Some(out)
        }
        _ => None,
    }
}

/// 「文件」类型参数的值以这个开头 = 不是本机的文件，是**节点上已经有的文件**（绝对路径）：
/// 上传那一步改成在节点上复制一份过去（「服务器准备」签好的 IP 证书就这么用，不用先拷回电脑再传上去）
pub const SERVER_FILE: &str = "server:";

/// 值是「节点上已有的文件」时给出那个路径
pub fn server_file(v: &str) -> Option<&str> {
    v.strip_prefix(SERVER_FILE)
}

/// 「文件」类型参数的值（本机路径）对应的文件名。只接受字母、数字、中日韩文字和 `. _ - + @`：
/// 这个名字会交给节点脚本、拼进节点上的路径
pub fn file_name_of(local: &str) -> Option<String> {
    let name = if let Some(path) = server_file(local) {
        path.rsplit('/').next()?.to_string()
    } else {
        Path::new(local).file_name()?.to_str()?.to_string()
    };
    let name = name.as_str();
    let ok = !name.is_empty() && !name.starts_with('.') && !name.starts_with('-') && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '@'));
    ok.then(|| name.to_string())
}

impl Pack {
    /// 读入并校验一个包。校验不过时把所有问题一次列出来
    pub fn load(dir: &Path) -> AppResult<Pack> {
        let file = dir.join("pack.toml");
        let text = std::fs::read_to_string(&file).map_err(|e| AppError::Invalid(format!("读不了 {}：{e}", file.display())))?;
        let mut pack: Pack = toml::from_str(&text).map_err(|e| AppError::Invalid(format!("pack.toml 格式有误：{e}")))?;
        pack.dir = dir.to_path_buf();
        let errs = pack.problems();
        if errs.is_empty() { Ok(pack) } else { Err(AppError::Invalid(format!("部署包「{}」的清单有 {} 处问题：\n{}", pack.meta.id, errs.len(), errs.join("\n")))) }
    }

    pub fn role(&self, id: &str) -> Option<&Role> {
        self.roles.iter().find(|r| r.id == id)
    }
    pub fn probe(&self, id: &str) -> Option<&Probe> {
        self.probes.iter().find(|p| p.id == id)
    }
    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.id == id)
    }
    pub fn command(&self, id: &str) -> Option<&Command> {
        self.commands.iter().find(|c| c.id == id)
    }

    /// 一种部署方式；包没写任何部署方式时，`cluster` 也查不到（调用方按「多机集群、没有预设」处理）
    pub fn layout(&self, id: &str) -> Option<&Layout> {
        self.layouts.iter().find(|l| l.id == id)
    }

    /// 这个包认不认这种部署方式
    pub fn has_layout(&self, id: &str) -> bool {
        if self.layouts.is_empty() { id == LAYOUT_CLUSTER } else { self.layout(id).is_some() }
    }

    fn layout_problems(&self) -> Vec<String> {
        let mut errs = Vec::new();
        let known = |id: &String| matches!(id.as_str(), "single" | "local" | LAYOUT_CLUSTER);
        for p in self.params.iter().filter(|p| !p.layouts.iter().all(known)) {
            errs.push(format!("参数 {}：layouts 里只能写 single / local / cluster", p.key));
        }
        for s in self.steps.iter().filter(|s| !s.layouts.iter().all(known)) {
            errs.push(format!("步骤 {}：layouts 里只能写 single / local / cluster", s.id));
        }
        for (i, c) in self.claims.iter().enumerate() {
            let at = format!("第 {} 条占用声明（[[claim]]）", i + 1);
            match (&c.value, &c.field) {
                (Some(_), Some(_)) | (None, None) => errs.push(format!("{at}：value 和 field 要写一个，也只能写一个")),
                (None, Some(f)) if !self.roles.iter().any(|r| r.fields.iter().any(|x| &x.key == f)) => errs.push(format!("{at}：没有哪个角色有字段 {f}")),
                _ => {}
            }
            if c.default.is_some() && c.field.is_none() {
                errs.push(format!("{at}：default 只和 field 一起用"));
            }
            if (c.offset != 0 || c.span > 1) && c.kind != ClaimKind::Port {
                errs.push(format!("{at}：offset / span 只对端口有意义"));
            }
            if !c.layouts.iter().all(known) {
                errs.push(format!("{at}：layouts 里只能写 single / local / cluster"));
            }
            for r in c.on.iter().filter(|r| self.role(r).is_none()) {
                errs.push(format!("{at}：on 里的角色 {r} 没有定义"));
            }
            // 值里不能出现密码和文件（文件是本机路径，对服务器没有意义）；
            // when / unless 只看「有没有值」，文件类型的可以用（选了证书才占 TLS 端口），密码不行（算占用时不解密）
            let in_value: Vec<String> = c.value.iter().flat_map(|v| placeholders(v)).collect();
            for (k, cond) in c.when.iter().chain(c.unless.iter()).map(|k| (k, true)).chain(in_value.iter().map(|k| (k, false))) {
                match self.params.iter().find(|p| &p.key == k) {
                    None => errs.push(format!("{at}：引用了不存在的参数 {k}")),
                    Some(p) if p.kind == ParamKind::Password || (p.kind == ParamKind::File && !cond) => errs.push(format!("{at}：不能引用密码或文件类型的参数 {k}")),
                    Some(_) => {}
                }
            }
        }
        for (i, e) in self.endpoints.iter().enumerate() {
            let at = format!("第 {} 个连接点（[[endpoint]]）", i + 1);
            if e.label.trim().is_empty() {
                errs.push(format!("{at}：缺少 label"));
            }
            if let Some(b) = &e.badge
                && (b.trim().is_empty() || b.contains('\n'))
            {
                errs.push(format!("{at}：badge 不能是空的，也不能换行"));
            }
            if e.port.trim().is_empty() {
                errs.push(format!("{at}：缺少 port"));
            }
            if !e.layouts.iter().all(known) {
                errs.push(format!("{at}：layouts 里只能写 single / local / cluster"));
            }
            for r in e.on.iter().filter(|r| self.role(r).is_none()) {
                errs.push(format!("{at}：on 里的角色 {r} 没有定义"));
            }
            if let Some(s) = &e.scheme
                && (s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-'))
            {
                errs.push(format!("{at}：scheme 只能是 http / mysql 这样的协议名"));
            }
            // 值里只能引用普通参数（密码不显示、文件是本机路径）；when / unless 只看有没有值，文件类型可以
            let in_value: Vec<String> = [Some(&e.port), e.user.as_ref(), e.path.as_ref()].into_iter().flatten().flat_map(|v| placeholders(v)).collect();
            for (k, cond) in e.when.iter().chain(e.unless.iter()).chain(e.vip.iter()).map(|k| (k, true)).chain(in_value.iter().map(|k| (k, false))) {
                match self.params.iter().find(|p| &p.key == k) {
                    None => errs.push(format!("{at}：引用了不存在的参数 {k}")),
                    Some(p) if p.kind == ParamKind::Password || (p.kind == ParamKind::File && !cond) => errs.push(format!("{at}：不能引用密码或文件类型的参数 {k}")),
                    Some(_) => {}
                }
            }
            if let Some(k) = &e.password {
                match self.params.iter().find(|p| &p.key == k) {
                    None => errs.push(format!("{at}：password 指的参数 {k} 不存在")),
                    Some(p) if p.kind != ParamKind::Password => errs.push(format!("{at}：password 要指一个密码类参数（{k} 不是）")),
                    Some(_) => {}
                }
            }
        }
        let mut seen = HashSet::new();
        for l in &self.layouts {
            let at = format!("部署方式 {}", l.id);
            if !matches!(l.id.as_str(), "single" | "local" | LAYOUT_CLUSTER) {
                errs.push(format!("{at}：id 只能是 single（单节点）、local（单机集群）或 cluster（多机集群）"));
            }
            if !seen.insert(&l.id) {
                errs.push(format!("{at}：id 重复"));
            }
            if l.label.trim().is_empty() {
                errs.push(format!("{at}：缺少 label"));
            }
            for (k, v) in &l.params {
                match self.params.iter().find(|p| &p.key == k) {
                    None => errs.push(format!("{at}：固定了不存在的参数 {k}")),
                    Some(p) if matches!(p.kind, ParamKind::Password | ParamKind::File) => errs.push(format!("{at}：不能固定密码或文件类型的参数 {k}")),
                    Some(p) => errs.extend(check_value(p, v).err().map(|e| format!("{at}：参数 {k} 固定的值不合规——{e}"))),
                }
            }
            if l.id == LAYOUT_CLUSTER {
                if !l.nodes.is_empty() {
                    errs.push(format!("{at}：多机集群由用户自己挑服务器，不能写预设的节点"));
                }
                continue;
            }
            if l.nodes.is_empty() {
                errs.push(format!("{at}：要写预设的节点（[[layout.node]]）：这种方式下用户只挑一台服务器"));
            }
            // 一台服务器上放多个节点：每个都要有自己的地址，而且互不相同
            let mut addrs = HashSet::new();
            for (i, n) in l.nodes.iter().enumerate() {
                let nat = format!("{at} 的第 {} 个预设节点", i + 1);
                match &n.address {
                    None if l.nodes.len() > 1 => errs.push(format!("{nat}：预设了多个节点时每个都要写 address（它们在同一台服务器上，得靠地址区分）")),
                    Some(a) if !addrs.insert(a.as_str()) => errs.push(format!("{nat}：address 和别的预设节点重复")),
                    _ => {}
                }
                for (k, v) in &n.params {
                    match self.params.iter().find(|p| &p.key == k) {
                        None => errs.push(format!("{nat}：覆盖了不存在的参数 {k}")),
                        Some(p) if matches!(p.kind, ParamKind::Password | ParamKind::File) => errs.push(format!("{nat}：不能覆盖密码或文件类型的参数 {k}")),
                        Some(_) => {}
                    }
                    let _ = v;
                }
                for text in n.address.iter().chain(n.params.values()) {
                    for name in placeholders(text) {
                        match self.params.iter().find(|p| p.key == name) {
                            None => errs.push(format!("{nat}：引用了不存在的参数 {name}")),
                            Some(p) if matches!(p.kind, ParamKind::Password | ParamKind::File) => errs.push(format!("{nat}：不能引用密码或文件类型的参数 {name}")),
                            Some(_) => {}
                        }
                    }
                }
            }
            // 预设的节点自己要过得了节点清单的检查（角色台数、奇偶、必填字段）
            let specs: Vec<NodeSpec> = l.nodes.iter().enumerate().map(|(i, n)| NodeSpec { host: format!("preset-{i}"), roles: n.roles.clone(), fields: n.fields.clone() }).collect();
            if !specs.is_empty() {
                errs.extend(self.check_nodes(&specs).into_iter().map(|e| format!("{at}：预设的节点不合规——{e}")));
            }
        }
        errs
    }

    /// 密码类参数的名字（全局的和各命令自己的）
    pub fn secret_keys(&self) -> HashSet<&str> {
        self.params.iter().chain(self.commands.iter().flat_map(|c| &c.params)).filter(|p| p.kind == ParamKind::Password).map(|p| p.key.as_str()).collect()
    }

    /// 这个包认得的每一个参数（全局的和各命令自己的），按名字找
    pub fn any_param(&self, key: &str) -> Option<&Param> {
        self.params.iter().chain(self.commands.iter().flat_map(|c| &c.params)).find(|p| p.key == key)
    }

    /// 去掉这个包不认识的参数。包改过之后老部署里会留着已经删掉 / 挪到命令上的参数名，
    /// 存的时候顺手丢掉，不然每存一次都报「没有这个参数」
    pub fn prune_params(&self, params: &mut BTreeMap<String, String>) {
        params.retain(|k, _| self.any_param(k).is_some());
    }

    /// 「文件」类型参数的名字（全局的和各命令自己的）
    pub fn file_keys(&self) -> HashSet<&str> {
        self.params.iter().chain(self.commands.iter().flat_map(|c| &c.params)).filter(|p| p.kind == ParamKind::File).map(|p| p.key.as_str()).collect()
    }

    fn file_problem(&self, rel: &str, want_dir: bool) -> Option<String> {
        if !is_inner_path(rel) {
            return Some(format!("路径「{rel}」必须是包内的相对路径（不能以 / 开头，不能有 ..）"));
        }
        let p = self.dir.join(rel);
        match (want_dir, p.is_dir(), p.is_file()) {
            (true, true, _) | (false, _, true) => None,
            (true, ..) => Some(format!("包里没有目录「{rel}」")),
            (false, ..) => Some(format!("包里没有文件「{rel}」")),
        }
    }

    /// 清单里的全部问题（空 = 没问题）
    pub fn problems(&self) -> Vec<String> {
        let mut errs = Vec::new();
        let m = &self.meta;
        if !is_id(&m.id) {
            errs.push("[pack] id 只能用小写字母、数字、连字符，且以字母开头".into());
        }
        if m.name.trim().is_empty() {
            errs.push("[pack] 缺少 name".into());
        }
        if m.version.trim().is_empty() {
            errs.push("[pack] 缺少 version".into());
        }

        let mut keys = HashSet::new();
        check_params(&self.params, &mut keys, "", &mut errs);
        for p in &self.params {
            for (k, values) in &p.show_when {
                if k == &p.key {
                    errs.push(format!("参数 {}：showWhen 不能引用自己", p.key));
                } else {
                    check_cond(&self.params, k, values, &format!("参数 {} 的 showWhen", p.key), &mut errs);
                }
            }
        }
        let global_keys = keys.clone();
        let secrets = self.secret_keys();
        let files = self.file_keys();

        let mut seen = HashSet::new();
        for r in &self.roles {
            let at = format!("角色 {}", r.id);
            if !is_id(&r.id) {
                errs.push(format!("{at}：id 只能用小写字母、数字、连字符，且以字母开头"));
            }
            if !seen.insert(&r.id) {
                errs.push(format!("{at}：id 重复"));
            }
            if r.max.is_some_and(|max| max < r.min) {
                errs.push(format!("{at}：max 比 min 小"));
            }
            let mut fseen = HashSet::new();
            for f in &r.fields {
                if !is_id(&f.key) {
                    errs.push(format!("{at} 的字段 {}：名字只能用小写字母、数字、连字符", f.key));
                }
                if !fseen.insert(&f.key) {
                    errs.push(format!("{at} 的字段 {}：重复", f.key));
                }
            }
        }
        // 同名字段在不同角色里类型要一致（节点表里它们占同一列）
        let mut kinds: BTreeMap<&str, FieldKind> = BTreeMap::new();
        for f in self.roles.iter().flat_map(|r| &r.fields) {
            if *kinds.entry(&f.key).or_insert(f.kind) != f.kind {
                errs.push(format!("字段 {} 在不同角色里类型不一样", f.key));
            }
        }
        if self.roles.is_empty() {
            errs.push("至少要定义一个角色（[[role]]）".into());
        }

        let mut seen = HashSet::new();
        for p in &self.probes {
            let at = format!("探测 {}", p.id);
            if !is_id(&p.id) {
                errs.push(format!("{at}：id 只能用小写字母、数字、连字符，且以字母开头"));
            }
            if !seen.insert(&p.id) {
                errs.push(format!("{at}：id 重复"));
            }
            if let Some(e) = self.file_problem(&p.script, false) {
                errs.push(format!("{at}：{e}"));
            }
            if p.timeout == 0 {
                errs.push(format!("{at}：timeout 不能是 0"));
            }
        }

        let all_keys: HashSet<&str> = self.params.iter().chain(self.commands.iter().flat_map(|c| &c.params)).map(|p| p.key.as_str()).collect();
        let mut seen = HashSet::new();
        for s in &self.steps {
            let at = format!("步骤 {}", s.id);
            if !is_id(&s.id) {
                errs.push(format!("{at}：id 只能用小写字母、数字、连字符，且以字母开头"));
            }
            if !seen.insert(&s.id) {
                errs.push(format!("{at}：id 重复"));
            }
            for r in &s.on {
                if self.role(r).is_none() {
                    errs.push(format!("{at}：on 里的角色 {r} 没有定义"));
                }
            }
            if s.timeout == 0 {
                errs.push(format!("{at}：timeout 不能是 0"));
            }
            let extra = |name: &str, present: bool, errs: &mut Vec<String>| {
                if present {
                    errs.push(format!("{at}：{name} 对这种 action 没有意义"));
                }
            };
            match s.action {
                Action::Run => {
                    match &s.script {
                        Some(f) => errs.extend(self.file_problem(f, false).map(|e| format!("{at}：{e}"))),
                        None => errs.push(format!("{at}：action = \"run\" 必须写 script")),
                    }
                    extra("src / dest", s.src.is_some() || s.dest.is_some(), &mut errs);
                    extra("probe", s.probe.is_some(), &mut errs);
                }
                Action::Upload => {
                    match &s.file {
                        Some(k) if files.contains(k.as_str()) => {}
                        Some(k) => errs.push(format!("{at}：file 要写一个 file 类型参数的名字，{k} 不是")),
                        None => errs.push(format!("{at}：action = \"upload\" 必须写 file（哪个 file 类型的参数）")),
                    }
                    match &s.dest {
                        Some(d) if d.starts_with('/') || d.starts_with("${") => {}
                        Some(_) => errs.push(format!("{at}：dest 必须是绝对路径")),
                        None => errs.push(format!("{at}：action = \"upload\" 必须写 dest（节点上的目标目录）")),
                    }
                    extra("script / args", s.script.is_some() || !s.args.is_empty(), &mut errs);
                    extra("src", s.src.is_some(), &mut errs);
                    extra("probe", s.probe.is_some(), &mut errs);
                }
                Action::Push => {
                    match &s.src {
                        Some(f) => errs.extend(self.file_problem(f, true).map(|e| format!("{at}：{e}"))),
                        None => errs.push(format!("{at}：action = \"push\" 必须写 src（包内目录）")),
                    }
                    match &s.dest {
                        Some(d) if d.starts_with('/') || d.starts_with("${") => {}
                        Some(_) => errs.push(format!("{at}：dest 必须是绝对路径")),
                        None => errs.push(format!("{at}：action = \"push\" 必须写 dest（节点上的目标目录）")),
                    }
                    extra("script / args", s.script.is_some() || !s.args.is_empty(), &mut errs);
                    extra("probe", s.probe.is_some(), &mut errs);
                }
                Action::Wait => {
                    match &s.probe {
                        Some(p) if self.probe(p).is_none() => errs.push(format!("{at}：探测 {p} 没有定义")),
                        Some(_) => {}
                        None => errs.push(format!("{at}：action = \"wait\" 必须写 probe")),
                    }
                    extra("script / args", s.script.is_some() || !s.args.is_empty(), &mut errs);
                    extra("src / dest", s.src.is_some() || s.dest.is_some(), &mut errs);
                }
            }
            if s.file.is_some() && s.action != Action::Upload {
                errs.push(format!("{at}：file 只在 action = \"upload\" 时有意义"));
            }
            if s.mode == Mode::Rolling && s.action != Action::Run {
                errs.push(format!("{at}：mode = \"rolling\" 只能配 action = \"run\""));
            }
            if s.gate.is_some() && s.mode != Mode::Rolling {
                errs.push(format!("{at}：gate 只在 mode = \"rolling\" 时有意义"));
            }
            if s.settle > 0 && s.mode != Mode::Rolling {
                errs.push(format!("{at}：settle 只在 mode = \"rolling\" 时有意义"));
            }
            if s.order.is_some() && s.mode != Mode::Rolling {
                errs.push(format!("{at}：order 只在 mode = \"rolling\" 时有意义"));
            }
            if let Some(p) = &s.order
                && self.probe(p).is_none()
            {
                errs.push(format!("{at}：order 指向的探测 {p} 没有定义"));
            }
            if !s.order_last.is_empty() && s.order.is_none() {
                errs.push(format!("{at}：orderLast 要和 order 一起用"));
            }
            if let Some(c) = &s.collect {
                if !is_param_key(c) {
                    errs.push(format!("{at}：collect 的名字只能用大写字母、数字、下划线，且以字母开头"));
                }
                if s.action != Action::Run {
                    errs.push(format!("{at}：collect 只能配 action = \"run\""));
                }
            }
            for (name, k) in [("when", &s.when), ("unless", &s.unless)] {
                if let Some(k) = k
                    && !global_keys.contains(k.as_str())
                {
                    errs.push(format!("{at}：{name} 引用了不存在的参数 {k}"));
                }
            }
            for (name, p) in [("precheck", &s.precheck), ("gate", &s.gate)] {
                if let Some(p) = p
                    && self.probe(p).is_none()
                {
                    errs.push(format!("{at}：{name} 指向的探测 {p} 没有定义"));
                }
            }
            for text in s.args.iter().chain(s.dest.iter()) {
                for name in placeholders(text) {
                    if !all_keys.contains(name.as_str()) {
                        errs.push(format!("{at}：引用了不存在的参数 {name}"));
                    } else if secrets.contains(name.as_str()) {
                        errs.push(format!("{at}：密码类参数 {name} 不能放进 args / dest（会出现在节点的进程列表里）；脚本里直接用环境变量 ${name}"));
                    } else if files.contains(name.as_str()) {
                        errs.push(format!("{at}：file 类型的参数 {name} 不能放进 args / dest（它是用户电脑上的路径）；脚本里用环境变量 ${name} 拿文件名"));
                    }
                }
            }
        }

        let mut seen = HashSet::new();
        for c in &self.commands {
            let at = format!("命令 {}", c.id);
            if !is_id(&c.id) {
                errs.push(format!("{at}：id 只能用小写字母、数字、连字符，且以字母开头"));
            }
            if !seen.insert(&c.id) {
                errs.push(format!("{at}：id 重复"));
            }
            if c.steps.is_empty() {
                errs.push(format!("{at}：steps 不能为空"));
            }
            let own: HashSet<&str> = c.params.iter().map(|p| p.key.as_str()).collect();
            for sid in &c.steps {
                match self.step(sid) {
                    None => errs.push(format!("{at}：步骤 {sid} 没有定义")),
                    // 步骤引用了别的命令才有的参数：这条命令跑到它时会拿不到值
                    Some(s) => {
                        for name in s.args.iter().chain(s.dest.iter()).flat_map(|t| placeholders(t)) {
                            if all_keys.contains(name.as_str()) && !global_keys.contains(&name) && !own.contains(name.as_str()) {
                                errs.push(format!("{at}：步骤 {sid} 用到了参数 {name}，但这条命令没有定义它"));
                            }
                        }
                    }
                }
            }
            if let Some(sv) = &c.saves {
                match c.params.iter().find(|p| p.key == sv.param) {
                    None => errs.push(format!("{at}：saves.param 指的 {} 不是这条命令自己的参数", sv.param)),
                    Some(p) if p.kind != ParamKind::Password => errs.push(format!("{at}：saves.param 要指一个密码类参数（{} 不是）", sv.param)),
                    Some(_) => {}
                }
                match c.params.iter().find(|p| p.key == sv.by) {
                    None => errs.push(format!("{at}：saves.by 指的 {} 不是这条命令自己的参数", sv.by)),
                    Some(p) if p.kind != ParamKind::Enum => errs.push(format!("{at}：saves.by 要指一个 enum 参数（{} 不是）", sv.by)),
                    Some(p) => {
                        for o in p.options.iter().filter(|o| !sv.to.contains_key(*o)) {
                            errs.push(format!("{at}：saves.to 里没有写选项 {o} 存到哪个密码"));
                        }
                    }
                }
                if sv.to.is_empty() {
                    errs.push(format!("{at}：saves.to 是空的"));
                }
                if let Some(step) = &sv.after
                    && !c.steps.contains(step)
                {
                    errs.push(format!("{at}：saves.after 指的步骤 {step} 不在这条命令里"));
                }
                for (k, target) in &sv.to {
                    match self.params.iter().find(|p| &p.key == target) {
                        None => errs.push(format!("{at}：saves.to.{k} 指的参数 {target} 不存在")),
                        Some(p) if p.kind != ParamKind::Password => errs.push(format!("{at}：saves.to.{k} 要指一个密码类参数（{target} 不是）")),
                        Some(_) => {}
                    }
                }
            }
            if !c.layouts.iter().all(|l| matches!(l.as_str(), "single" | "local" | LAYOUT_CLUSTER)) {
                errs.push(format!("{at}：layouts 里只能写 single / local / cluster"));
            }
            // 只在全局参数取这几个值时才能执行
            for (gk, values) in &c.only_when {
                check_cond(&self.params, gk, values, &format!("{at} 的 onlyWhen"), &mut errs);
            }
            if c.only_when_hint.as_deref().is_some_and(|h| h.trim().is_empty()) {
                errs.push(format!("{at}：onlyWhenHint 不能是空的"));
            }
            // 命令自己的参数不能和全局参数重名；不同命令之间可以重名
            let mut k = global_keys.clone();
            check_params(&c.params, &mut k, &format!("{at} 的"), &mut errs);
            // 命令自己的参数也能写 showWhen：可以引用全局参数，也可以引用这条命令自己的参数
            let pool: Vec<Param> = self.params.iter().chain(c.params.iter()).cloned().collect();
            for p in &c.params {
                for (gk, values) in &p.show_when {
                    if gk == &p.key {
                        errs.push(format!("{at} 的参数 {}：showWhen 不能引用自己", p.key));
                    } else {
                        check_cond(&pool, gk, values, &format!("{at} 的参数 {} 的 showWhen", p.key), &mut errs);
                    }
                }
            }
            // 做完之后的提醒：要指到一条存在的、别的命令上
            if let Some(f) = &c.follow_up {
                match f.command.as_deref() {
                    Some(next) if next == c.id => errs.push(format!("{at}：followUp 不能指向自己")),
                    Some(next) if self.command(next).is_none() => errs.push(format!("{at}：followUp 指的命令 {next} 没有定义")),
                    _ => {}
                }
                if f.text.trim().is_empty() {
                    errs.push(format!("{at}：followUp 要写 text（提醒用户接下来做什么）"));
                }
                if f.within == Some(0) {
                    errs.push(format!("{at}：followUp 的 within 要大于 0（不限时就别写）"));
                }
                if f.expired.is_some() && f.within.is_none() {
                    errs.push(format!("{at}：followUp 写了 expired 就要写 within（多少秒算过期）"));
                }
            }
            if c.pair.is_some() && c.after.is_none() {
                errs.push(format!("{at}：pair 说的是和 after 那条命令的关系，要和 after 一起写"));
            }
            // 紧挨着哪条命令显示：那条要存在、在同一组里、自己不能再挂在别人后面（只有一层）
            if let Some(a) = &c.after {
                match self.command(a) {
                    _ if a == &c.id => errs.push(format!("{at}：after 不能指向自己")),
                    None => errs.push(format!("{at}：after 指的命令 {a} 没有定义")),
                    Some(p) if p.after.is_some() => errs.push(format!("{at}：after 指的命令 {a} 自己也写了 after，只能挂一层")),
                    Some(p) if p.group != c.group => errs.push(format!("{at}：要和 after 指的命令 {a} 在同一个 group 里")),
                    Some(_) => {}
                }
            }
            if c.follow_up.as_ref().is_some_and(|f| f.if_output.as_deref().is_some_and(|t| t.trim().is_empty())) {
                errs.push(format!("{at}：followUp 的 ifOutput 不能是空的"));
            }
            // 点命令时摆出来的全局参数
            for k in &c.uses {
                match self.params.iter().find(|p| &p.key == k) {
                    None => errs.push(format!("{at}：uses 里的 {k} 不是全局参数")),
                    Some(p) if p.kind == ParamKind::Password => errs.push(format!("{at}：uses 里不能放密码类型的参数 {k}")),
                    Some(_) => {}
                }
            }
            for k in c.needs.iter().filter(|k| !c.uses.contains(k)) {
                errs.push(format!("{at}：needs 里的 {k} 要先写进 uses"));
            }
            // 选项到服务器上去问的参数
            for p in c.params.iter().filter(|p| p.options_from.is_some()) {
                let sid = p.options_from.as_deref().unwrap_or_default();
                let pat = format!("{at} 的参数 {}", p.key);
                if !matches!(p.kind, ParamKind::String | ParamKind::Multi) {
                    errs.push(format!("{pat}：optionsFrom 只能用在 string / multi 类型上"));
                }
                match self.step(sid) {
                    None => errs.push(format!("{pat}：optionsFrom 指的步骤 {sid} 没有定义")),
                    Some(s) if s.action != Action::Run => errs.push(format!("{pat}：optionsFrom 指的步骤 {sid} 必须是 action = \"run\"")),
                    Some(s) => {
                        // 这一步是在用户填参数之前执行的：不能用到命令自己的参数
                        for name in s.args.iter().flat_map(|t| placeholders(t)) {
                            if !global_keys.contains(&name) {
                                errs.push(format!("{pat}：optionsFrom 指的步骤 {sid} 用到了 {name}，它是在填参数之前执行的，只能用全局参数"));
                            }
                        }
                    }
                }
            }
        }
        for p in self.params.iter().filter(|p| p.options_from.is_some()) {
            errs.push(format!("参数 {}：optionsFrom 只能用在命令自己的参数上", p.key));
        }
        let mut seen_plans = HashSet::new();
        for p in &self.plans {
            let at = format!("顺序 {}", p.id);
            if !is_id(&p.id) {
                errs.push(format!("{at}：id 只能用小写字母、数字、连字符，且以字母开头"));
            }
            if !seen_plans.insert(&p.id) {
                errs.push(format!("{at}：id 重复"));
            }
            if p.label.trim().is_empty() {
                errs.push(format!("{at}：缺少 label"));
            }
            if p.commands.is_empty() {
                errs.push(format!("{at}：commands 不能为空"));
            }
            let mut listed = HashSet::new();
            for cid in &p.commands {
                if !listed.insert(cid.as_str()) {
                    errs.push(format!("{at}：命令 {cid} 列了两次"));
                }
                match self.command(cid) {
                    None => errs.push(format!("{at}：命令 {cid} 没有定义")),
                    // 一条一条自动往下做，中间没有机会弹参数框
                    Some(c) if !c.params.is_empty() => errs.push(format!("{at}：命令 {cid} 有自己的参数，不能放进顺序里（顺序里的命令是自动一条接一条做的）")),
                    Some(_) => {}
                }
            }
            for cid in &p.default {
                if !listed.contains(cid.as_str()) {
                    errs.push(format!("{at}：default 里的 {cid} 不在 commands 里"));
                }
            }
        }
        if self.commands.is_empty() {
            errs.push("至少要定义一条命令（[[command]]）".into());
        }
        errs.extend(self.layout_problems());
        errs
    }

    /// 节点表里字段的列顺序：按角色、字段的声明顺序，同名的只占一列
    pub fn field_columns(&self) -> Vec<&str> {
        let mut cols: Vec<&str> = Vec::new();
        for f in self.roles.iter().flat_map(|r| &r.fields) {
            if !cols.contains(&f.key.as_str()) {
                cols.push(&f.key);
            }
        }
        cols
    }

    /// 检查节点清单：角色数量、奇偶、字段。返回全部问题
    pub fn check_nodes(&self, nodes: &[NodeSpec]) -> Vec<String> {
        let mut errs = Vec::new();
        if nodes.is_empty() {
            errs.push("还没有选节点".into());
        }
        let mut hosts = HashSet::new();
        for n in nodes {
            if !hosts.insert(&n.host) {
                errs.push(format!("主机 {} 出现了多次；同一台主机担任多个角色时，在一行里勾多个角色", n.host));
            }
            if n.roles.is_empty() {
                errs.push(format!("{} 还没有指派角色", n.host));
            }
            for r in &n.roles {
                let Some(role) = self.role(r) else {
                    errs.push(format!("{}：这个包里没有角色 {r}", n.host));
                    continue;
                };
                for f in &role.fields {
                    match n.fields.get(&f.key).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                        None if f.required => errs.push(format!("{}：担任「{}」必须填「{}」", n.host, role.label, f.label)),
                        None => {}
                        Some(v) if f.kind == FieldKind::Int && v.parse::<u32>().is_err() => errs.push(format!("{}：「{}」必须是非负整数", n.host, f.label)),
                        // 字段会拼进一张用空白分列的表里交给节点脚本
                        Some(v) if v.chars().any(|c| c.is_whitespace()) || v == "-" => errs.push(format!("{}：「{}」不能含空白，也不能是单独一个 -", n.host, f.label)),
                        Some(_) => {}
                    }
                }
            }
        }
        for role in &self.roles {
            let members: Vec<&NodeSpec> = nodes.iter().filter(|n| n.roles.contains(&role.id)).collect();
            let c = members.len();
            if c < role.min {
                errs.push(format!("「{}」至少要 {} 台，现在 {c} 台", role.label, role.min));
            }
            if role.max.is_some_and(|m| c > m) {
                errs.push(format!("「{}」最多 {} 台，现在 {c} 台", role.label, role.max.unwrap_or_default()));
            }
            if role.odd && c > 0 && c.is_multiple_of(2) {
                errs.push(format!("「{}」的台数必须是奇数，现在 {c} 台", role.label));
            }
            for f in role.fields.iter().filter(|f| f.unique) {
                let mut seen = HashSet::new();
                for n in &members {
                    if let Some(v) = n.fields.get(&f.key).map(|v| v.trim()).filter(|v| !v.is_empty())
                        && !seen.insert(v)
                    {
                        errs.push(format!("「{}」的「{}」重复：{v}", role.label, f.label));
                    }
                }
            }
        }
        errs
    }

    /// 这条命令「至少要填一项」的设置是不是都空着：是的话返回给用户看的话
    pub fn unmet_needs(&self, command: &str, params: &[(String, String)]) -> Option<String> {
        let c = self.command(command)?;
        if c.needs.is_empty() || c.needs.iter().any(|k| params.iter().any(|(pk, v)| pk == k && !v.is_empty())) {
            return None;
        }
        let labels: Vec<String> = c.needs.iter().map(|k| format!("「{}」", self.params.iter().find(|p| &p.key == k).map_or(k.as_str(), |p| p.label.as_str()))).collect();
        Some(format!("「{}」还没有填设置：{}{}。没有执行", c.label, labels.join("、"), if labels.len() > 1 { "至少要填一项" } else { "不能为空" }))
    }

    /// 这条命令要求的参数取值（`onlyWhen`）对不对得上：对不上时返回给用户看的话（连服务器之前就用它拦下）
    pub fn unmet_requires(&self, command: &str, params: &[(String, String)]) -> Option<String> {
        let c = self.command(command)?;
        if c.only_when.is_empty() {
            return None;
        }
        let val_of = |k: &str| params.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.as_str()).unwrap_or("");
        let name = |p: &Param, v: &str| match p.kind {
            ParamKind::Enum => p.option_labels.get(p.options.iter().position(|o| o == v).unwrap_or(usize::MAX)).filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| v.to_string()),
            _ => v.to_string(),
        };
        for (k, allowed) in &c.only_when {
            let cur = val_of(k);
            if allowed.iter().any(|v| v == cur) {
                continue;
            }
            if let Some(h) = &c.only_when_hint {
                return Some(h.clone());
            }
            let p = self.params.iter().find(|p| &p.key == k).or_else(|| c.params.iter().find(|p| &p.key == k));
            let label = p.map_or(k.as_str(), |p| p.label.as_str());
            let want = allowed.iter().map(|v| format!("「{}」", p.map_or(v.clone(), |p| name(p, v)))).collect::<Vec<_>>().join("或");
            let now = if cur.is_empty() { "还没有填".to_string() } else { format!("现在是「{}」", p.map_or(cur.to_string(), |p| name(p, cur))) };
            return Some(format!("「{label}」{now}，这条命令只在{want}时能用"));
        }
        None
    }

    /// 把用户填的值整理成最终的参数表（补默认值、逐个校验）。`command` 给出时连同它自己的参数一起。
    /// 出错时返回全部问题。标了 `generate` 又没填的参数**不在这里生成**（生成一次后要存起来，由上层负责）
    #[cfg(test)]
    pub fn resolve_params(&self, command: Option<&str>, input: &BTreeMap<String, String>) -> Result<Vec<(String, String)>, Vec<String>> {
        self.resolve_params_without(command, input, &HashSet::new())
    }

    /// 同 `resolve_params`，但 `held` 里的参数当作「有值、不用查」：它们的值没拿出来
    /// （只想知道部署能不能执行时，不去解密保存的密码），结果里也不带它们
    pub fn resolve_params_without(&self, command: Option<&str>, input: &BTreeMap<String, String>, held: &HashSet<String>) -> Result<Vec<(String, String)>, Vec<String>> {
        let own = command.and_then(|c| self.command(c)).map(|c| c.params.as_slice()).unwrap_or_default();
        let mut errs = Vec::new();
        let mut out = Vec::new();
        for p in self.params.iter().chain(own) {
            if held.contains(&p.key) {
                continue;
            }
            let given = input.get(&p.key).filter(|v| !v.is_empty() && !p.retired.contains(v));
            // 点命令时填的设置（某条命令的 uses 里的）被用户明确清空了：就是空，不悄悄换回默认值
            // （否则「常用工具」这类带默认值的设置永远清不掉）。别的参数照旧：空 = 用默认值
            let cleared = given.is_none() && input.contains_key(&p.key) && !p.required && self.commands.iter().any(|c| c.uses.contains(&p.key));
            let v = match (given, &p.default) {
                _ if cleared => String::new(),
                (Some(v), _) => v.clone(),
                (None, Some(d)) => d.clone(),
                (None, None) if p.required || p.generate.is_some() => {
                    errs.push(format!("「{}」不能为空", p.label));
                    continue;
                }
                (None, None) => String::new(),
            };
            if !v.is_empty()
                && let Err(e) = check_value(p, &v)
            {
                errs.push(format!("「{}」{e}", p.label));
            }
            out.push((p.key.clone(), v));
        }
        // 不认识的键不报错：可能是别的命令自己的参数，也可能是包改过之后老部署里留下的（存的时候会被丢掉）
        if errs.is_empty() { Ok(out) } else { Err(errs) }
    }
}

/// 用户在界面上选的一个节点：哪台主机、担任什么角色、各角色要的字段
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeSpec {
    pub host: String,
    pub roles: Vec<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_failed_format_check_is_explained_in_plain_words() {
        // 认得出的写法：翻成大白话
        assert_eq!(describe_pattern("[A-Za-z0-9._/:@-]+").as_deref(), Some("只能有字母、数字和 . _ / : @ -"));
        assert_eq!(describe_pattern("[0-9]*").as_deref(), Some("只能有数字"));
        assert_eq!(describe_pattern("[a-z_][a-z0-9_-]{0,31}").as_deref(), Some("要以小写字母或 _ 开头，后面只能有小写字母、数字和 _ -，一共最多 32 个字符"));
        assert_eq!(describe_pattern("[A-Za-z][A-Za-z0-9_]{0,63}").as_deref(), Some("要以字母开头，后面只能有字母、数字和 _，一共最多 64 个字符"));
        assert_eq!(describe_pattern("[A-Za-z0-9_]{1,32}").as_deref(), Some("只能有字母、数字和 _，最多 32 个字符"));
        assert_eq!(describe_pattern("[A-Za-z0-9_.~-]{8,}").as_deref(), Some("只能有字母、数字和 _ . ~ -，至少 8 个字符"));
        // 认不出的（分组、或、转义、别的范围、三段以上、不是字符集）：不说，免得说错
        for pat in ["[0-9]+(KB|MB)", "([0-9]{1,5})?", "/[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*", "[^a]+", "[a-f0-9]+", "[\\w]+", "[a-z][0-9][a-z]", "abc", ".+"] {
            assert_eq!(describe_pattern(pat), None, "{pat}");
        }
        // 内置包里每一条格式要求：要么翻得出来，要么老实不翻（不能崩）；翻出来的不能是空话
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs");
        let mut plain_count = 0;
        for entry in std::fs::read_dir(&root).unwrap().flatten().filter(|e| e.path().is_dir()) {
            let pack = Pack::load(&entry.path()).unwrap();
            for p in pack.params.iter().chain(pack.commands.iter().flat_map(|c| &c.params)) {
                if let Some(plain) = p.pattern.as_deref().and_then(describe_pattern) {
                    assert!(plain.chars().count() > 4 && !plain.ends_with("只能有") && !plain.contains("只能有，"), "{} {}：{plain}", pack.meta.id, p.key);
                    plain_count += 1;
                }
            }
        }
        assert!(plain_count > 20, "内置包里应该有不少翻得出来的：{plain_count}");

        // 报错的写法：先说「格式不对」，再说要什么样的
        let with = |pattern: &str, hint: Option<&str>| -> Param {
            let mut p: Param = toml::from_str("key = \"X\"\nlabel = \"X\"\ntype = \"string\"").unwrap();
            p.pattern = Some(pattern.into());
            p.hint = hint.map(Into::into);
            p
        };
        assert_eq!(check_value(&with("[0-9]+", Some("端口")), "8o").unwrap_err(), "格式不对：只能有数字");
        assert_eq!(check_value(&with("[0-9]+(KB|MB)", Some("如 1MB、512KB")), "1G").unwrap_err(), "格式不对。如 1MB、512KB");
        assert_eq!(check_value(&with("[0-9]+(KB|MB)", None), "1G").unwrap_err(), "格式不对（要符合：[0-9]+(KB|MB)）");
        assert!(check_value(&with("[0-9]+(KB|MB)", None), "16MB").is_ok());
    }

    pub(crate) const DEMO: &str = r#"
[pack]
id = "demo"
name = "演示包"
version = "0.1.0"

[[param]]
key = "BASE_DIR"
label = "部署目录"
type = "string"
default = "/opt/demo"
pattern = "/[A-Za-z0-9_./-]+"
hint = "必须是绝对路径"

[[param]]
key = "ADMIN_PASSWORD"
label = "管理员密码"
type = "password"
generate = "password:24"

[[param]]
key = "HTTP_PORT"
label = "端口"
type = "int"
default = "8123"
min = 1
max = 65535

[[param]]
key = "TIER"
label = "规格"
type = "enum"
options = ["small", "large"]
default = "small"

[[role]]
id = "data"
label = "数据节点"
min = 2
[[role.field]]
key = "shard"
label = "分片号"
type = "int"
required = true

[[role]]
id = "keeper"
label = "协调节点"
min = 1
odd = true
[[role.field]]
key = "kid"
label = "编号"
type = "int"
required = true
unique = true

[[probe]]
id = "alive"
label = "存活"
script = "remote/alive.sh"

[[step]]
id = "push"
label = "分发文件"
action = "push"
src = "remote"
dest = "${BASE_DIR}/remote"

[[step]]
id = "start"
label = "启动"
on = ["data"]
action = "run"
script = "remote/start.sh"
args = ["${HTTP_PORT}"]

[[step]]
id = "restart"
label = "滚动重启"
on = ["data"]
mode = "rolling"
action = "run"
script = "remote/start.sh"
precheck = "alive"
gate = "alive"
settle = 1

[[step]]
id = "upgrade"
label = "换镜像"
on = ["data"]
action = "run"
script = "remote/start.sh"
args = ["${IMAGE}"]

[[command]]
id = "install"
label = "安装"
steps = ["push", "start"]

[[command]]
id = "restart"
label = "滚动重启"
steps = ["restart"]
danger = true

[[command]]
id = "upgrade"
label = "升级"
steps = ["upgrade"]
danger = true
[[command.param]]
key = "IMAGE"
label = "新镜像"
type = "string"
required = true
"#;

    pub(crate) fn write_pack(toml: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pack.toml"), toml).unwrap();
        for (path, body) in files {
            let p = dir.path().join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        dir
    }

    fn demo() -> (tempfile::TempDir, Pack) {
        let dir = write_pack(DEMO, &[("remote/alive.sh", "exit 0\n"), ("remote/start.sh", "echo start\n")]);
        let pack = Pack::load(dir.path()).unwrap();
        (dir, pack)
    }

    fn node(host: &str, roles: &[&str], fields: &[(&str, &str)]) -> NodeSpec {
        NodeSpec { host: host.into(), roles: roles.iter().map(|r| r.to_string()).collect(), fields: fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    #[test]
    fn loads_a_valid_pack() {
        let (_d, pack) = demo();
        assert_eq!(pack.meta.id, "demo");
        assert_eq!(pack.steps.len(), 4);
        assert_eq!(pack.step("start").unwrap().mode, Mode::Parallel);
        assert_eq!(pack.step("restart").unwrap().gate_timeout, 300);
        assert_eq!(pack.field_columns(), ["shard", "kid"]);
        assert_eq!(pack.secret_keys().into_iter().collect::<Vec<_>>(), ["ADMIN_PASSWORD"]);
    }

    /// 改坏清单里的一处，加载时要用中文指出来
    #[test]
    fn every_mistake_is_reported_in_plain_words() {
        let cases: &[(&str, &str, &str)] = &[
            ("id = \"demo\"", "id = \"Demo Pack\"", "[pack] id 只能用小写字母"),
            ("key = \"BASE_DIR\"", "key = \"base_dir\"", "参数名只能用大写字母"),
            ("key = \"BASE_DIR\"", "key = \"QIMEN_DIR\"", "留给引擎自己用"),
            ("key = \"HTTP_PORT\"", "key = \"BASE_DIR\"", "参数名重复"),
            ("default = \"8123\"", "default = \"abc\"", "默认值不合规——必须是整数"),
            ("default = \"8123\"", "default = \"70000\"", "必须在 1～65535 之间"),
            ("default = \"small\"", "default = \"huge\"", "只能是：small / large"),
            ("options = [\"small\", \"large\"]", "", "enum 类型必须给出 options"),
            ("generate = \"password:24\"", "generate = \"uuid\"", "generate 要写成"),
            ("generate = \"password:24\"", "default = \"123456\"", "密码不能在清单里写默认值"),
            ("script = \"remote/alive.sh\"", "script = \"remote/nope.sh\"", "包里没有文件「remote/nope.sh」"),
            ("script = \"remote/alive.sh\"", "script = \"../../etc/passwd\"", "必须是包内的相对路径"),
            ("on = [\"data\"]\naction = \"run\"\nscript = \"remote/start.sh\"\nargs = [\"${HTTP_PORT}\"]", "on = [\"nope\"]\naction = \"run\"\nscript = \"remote/start.sh\"", "角色 nope 没有定义"),
            ("src = \"remote\"", "src = \"missing\"", "包里没有目录「missing\""),
            ("dest = \"${BASE_DIR}/remote\"", "dest = \"relative/dir\"", "dest 必须是绝对路径"),
            ("dest = \"${BASE_DIR}/remote\"", "dest = \"${NOPE}/x\"", "引用了不存在的参数 NOPE"),
            ("dest = \"${BASE_DIR}/remote\"", "dest = \"/opt/${ADMIN_PASSWORD}\"", "密码类参数 ADMIN_PASSWORD 不能放进 args / dest"),
            ("precheck = \"alive\"", "precheck = \"ghost\"", "precheck 指向的探测 ghost 没有定义"),
            ("mode = \"rolling\"", "mode = \"serial\"", "gate 只在 mode = \"rolling\" 时有意义"),
            ("steps = [\"push\", \"start\"]", "steps = [\"push\", \"boom\"]", "步骤 boom 没有定义"),
            ("steps = [\"push\", \"start\"]", "steps = [\"push\", \"upgrade\"]", "步骤 upgrade 用到了参数 IMAGE，但这条命令没有定义它"),
            ("steps = [\"restart\"]", "steps = []", "steps 不能为空"),
        ];
        for (from, to, want) in cases {
            assert!(DEMO.contains(from), "测试用例过期了：{from}");
            let dir = write_pack(&DEMO.replacen(from, to, 1), &[("remote/alive.sh", ""), ("remote/start.sh", "")]);
            let err = Pack::load(dir.path()).err().unwrap_or_else(|| panic!("改成 {to} 应该报错")).to_string();
            assert!(err.contains(want.trim_end_matches('"')), "改成 {to}：\n{err}\n应包含：{want}");
        }
        // 写错字段名不会被悄悄忽略
        let dir = write_pack(&DEMO.replacen("settle = 1", "setle = 1", 1), &[("remote/alive.sh", ""), ("remote/start.sh", "")]);
        let err = Pack::load(dir.path()).unwrap_err().to_string();
        assert!(err.contains("setle"), "{err}");
        // 没有 pack.toml
        assert!(Pack::load(tempfile::tempdir().unwrap().path()).is_err());
    }

    #[test]
    fn node_inventory_rules() {
        let (_d, pack) = demo();
        let good = vec![node("10.0.0.1", &["data", "keeper"], &[("shard", "1"), ("kid", "1")]), node("10.0.0.2", &["data"], &[("shard", "1")])];
        assert_eq!(pack.check_nodes(&good), Vec::<String>::new());

        let has = |nodes: &[NodeSpec], want: &str| {
            let errs = pack.check_nodes(nodes);
            assert!(errs.iter().any(|e| e.contains(want)), "{errs:?} 应包含 {want}");
        };
        has(&[], "还没有选节点");
        has(&good[..1], "「数据节点」至少要 2 台，现在 1 台");
        has(&[good[0].clone(), good[0].clone()], "出现了多次");
        has(&[node("a", &[], &[])], "还没有指派角色");
        has(&[node("a", &["proxy"], &[])], "没有角色 proxy");
        has(&[node("a", &["data"], &[])], "必须填「分片号」");
        has(&[node("a", &["data"], &[("shard", "x")])], "必须是非负整数");
        // 协调节点必须奇数台、编号不能重复
        let two = vec![node("a", &["data", "keeper"], &[("shard", "1"), ("kid", "1")]), node("b", &["data", "keeper"], &[("shard", "1"), ("kid", "1")])];
        has(&two, "台数必须是奇数，现在 2 台");
        has(&two, "「编号」重复：1");
    }

    #[test]
    fn params_get_defaults_and_validation() {
        let (_d, pack) = demo();
        let input = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let ok = pack.resolve_params(Some("install"), &input(&[("ADMIN_PASSWORD", "s3cret-pass")])).unwrap();
        assert_eq!(ok, [("BASE_DIR", "/opt/demo"), ("ADMIN_PASSWORD", "s3cret-pass"), ("HTTP_PORT", "8123"), ("TIER", "small")].map(|(k, v)| (k.to_string(), v.to_string())));

        let errs = pack.resolve_params(Some("upgrade"), &input(&[("BASE_DIR", "relative"), ("HTTP_PORT", "0"), ("TIER", "x"), ("NOPE", "1")])).unwrap_err();
        for want in ["「部署目录」格式不对。必须是绝对路径", "「管理员密码」不能为空", "「端口」必须在 1～65535 之间", "「规格」只能是", "「新镜像」不能为空"] {
            assert!(errs.iter().any(|e| e.contains(want)), "{errs:?} 应包含 {want}");
        }
        // 保存时去掉包不认识的参数（包改过之后老部署里留下的），命令自己的参数留着
        let mut saved: BTreeMap<String, String> = input(&[("BASE_DIR", "/opt/x"), ("IMAGE", "ch:25.8"), ("OLD_KEY", "1")]);
        pack.prune_params(&mut saved);
        assert_eq!(saved.keys().cloned().collect::<Vec<_>>(), vec!["BASE_DIR".to_string(), "IMAGE".to_string()]);
        // 不认识的参数（包改过之后老部署里留下的、别的命令自己的）不报错，也不带出来
        assert!(!errs.iter().any(|e| e.contains("NOPE")), "{errs:?}");
        assert!(pack.resolve_params(Some("install"), &input(&[("ADMIN_PASSWORD", "x"), ("NOPE", "1")])).unwrap().iter().all(|(k, _)| k != "NOPE"));
        // 命令自己的参数只在那条命令里有
        let with = pack.resolve_params(Some("upgrade"), &input(&[("ADMIN_PASSWORD", "x"), ("IMAGE", "ch:25.8")])).unwrap();
        assert!(with.contains(&("IMAGE".to_string(), "ch:25.8".to_string())));
        // 另一条命令的参数在这条命令上也是「不认识的」：忽略（部署里存着所有命令的设置，执行时会一起送过来）
        assert!(pack.resolve_params(Some("install"), &input(&[("ADMIN_PASSWORD", "x"), ("IMAGE", "ch:25.8")])).unwrap().iter().all(|(k, _)| k != "IMAGE"));
    }

    /// 仓库里自带的 ClickHouse 包必须能通过全部校验（改包时这条测试守着）
    #[test]
    fn builtin_clickhouse_pack_is_valid() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/clickhouse");
        let pack = Pack::load(&dir).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(pack.meta.id, "clickhouse");
        assert!(pack.meta.verified.is_empty(), "没有真机验证过就不能标已验证");
        // 节点清单：2 分片 × 2 副本 + 3 keeper + 2 proxy，VIP 两个都填
        let fields = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let mut nodes = Vec::new();
        for (i, (shard, replica)) in [("1", "1"), ("2", "1"), ("1", "2"), ("2", "2")].iter().enumerate() {
            // 前 3 台兼做 keeper（keeper 必须是奇数台），第 4 台只做数据节点
            let mut roles = vec!["ch".to_string()];
            if i < 3 {
                roles.push("keeper".into());
            }
            nodes.push(NodeSpec { host: format!("10.0.0.{}", 11 + i), roles, fields: fields(&[("shard", shard), ("replica", replica), ("keeper-id", &(i + 1).to_string())]) });
        }
        nodes.push(NodeSpec { host: "10.0.0.21".into(), roles: vec!["proxy".into()], fields: BTreeMap::new() });
        nodes.push(NodeSpec { host: "10.0.0.22".into(), roles: vec!["proxy".into()], fields: BTreeMap::new() });
        assert_eq!(pack.check_nodes(&nodes), Vec::<String>::new());
        // 参数：密码类都要自动生成，其余按默认值，VIP 要成对填
        let got = pack.resolve_params(Some("install"), &BTreeMap::new()).unwrap_err();
        for want in ["「default 管理员密码」不能为空", "「VIP 网卡」"] {
            if want.contains("VIP") {
                assert!(!got.iter().any(|e| e.contains("VIP 网卡")), "VIP 留空时不该要求网卡：{got:?}");
            } else {
                assert!(got.iter().any(|e| e.contains(want)), "{got:?} 应包含 {want}");
            }
        }
        // 生成类参数填上之后，其余用默认值就能通过
        let mut input: BTreeMap<String, String> = BTreeMap::new();
        for p in pack.params.iter().filter(|p| p.generate.is_some()) {
            input.insert(p.key.clone(), "generated-pass-1234".into());
        }
        let ok = pack.resolve_params(Some("install"), &input).unwrap();
        assert!(ok.iter().any(|(k, v)| k == "CH_HTTP_PORT" && v == "8123"));
        // 升级命令只认自己的镜像参数
        assert!(pack.resolve_params(Some("upgrade-ch"), &input).is_err());
        input.insert("IMAGE".into(), "clickhouse/clickhouse-server:25.9".into());
        let up = pack.resolve_params(Some("upgrade-ch"), &input).unwrap();
        assert!(up.iter().any(|(k, v)| k == "IMAGE" && v == "clickhouse/clickhouse-server:25.9"));
        // 包里的脚本和清单里引用的文件都在
        for s in &pack.steps {
            if let Some(rel) = &s.script {
                assert!(dir.join(rel).is_file(), "缺脚本 {rel}");
            }
        }
        for p in &pack.probes {
            assert!(dir.join(&p.script).is_file(), "缺探测脚本 {}", p.script);
        }
    }

    #[test]
    fn file_params_and_upload_steps_are_checked() {
        let base = r#"
[pack]
id = "f"
name = "f"
version = "0"

[[param]]
key = "DIR"
label = "目录"
type = "string"
default = "/opt/x"

[[param]]
key = "PKG"
label = "安装包"
type = "file"

[[role]]
id = "a"
label = "a"

[[step]]
id = "up"
label = "上传"
action = "upload"
file = "PKG"
dest = "${DIR}/packages"

[[command]]
id = "install"
label = "安装"
steps = ["up"]
"#;
        let load = |toml: &str| Pack::load(write_pack(toml, &[("remote/x.sh", "true\n")]).path()).map_err(|e| e.to_string());
        let pack = load(base).unwrap();
        assert_eq!(pack.file_keys().into_iter().collect::<Vec<_>>(), ["PKG"]);
        // 值：要完整路径；文件名里不能有空白、引号、分号（目录里可以有）
        let p = &pack.params[1];
        assert!(check_value(p, "/Users/我/下载 目录/redis-7.4.tar").is_ok());
        assert!(check_value(p, "redis.tar").unwrap_err().contains("完整路径"));
        for bad in ["/tmp/my image.tar", "/tmp/a;b.tar", "/tmp/a'b.tar", "/tmp/.hidden", "/tmp/-rf", "/tmp/"] {
            assert!(check_value(p, bad).is_err(), "{bad}");
        }
        assert_eq!(file_name_of("/a/b/mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz").as_deref(), Some("mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz"));
        assert_eq!(file_name_of("/a/镜像包+v1@prod.tar").as_deref(), Some("镜像包+v1@prod.tar"));
        assert_eq!(file_name_of(""), None);
        // 没选也可以（不是必填）：解析出来是空的
        assert!(pack.resolve_params(Some("install"), &BTreeMap::new()).unwrap().contains(&("PKG".to_string(), String::new())));

        for (from, to, want) in [
            ("file = \"PKG\"\n", "", "必须写 file"),
            ("file = \"PKG\"", "file = \"DIR\"", "DIR 不是"),
            ("file = \"PKG\"", "file = \"NOPE\"", "NOPE 不是"),
            ("dest = \"${DIR}/packages\"\n", "", "必须写 dest"),
            ("dest = \"${DIR}/packages\"", "dest = \"relative\"", "dest 必须是绝对路径"),
            ("dest = \"${DIR}/packages\"", "dest = \"${PKG}/x\"", "不能放进 args / dest"),
            ("dest = \"${DIR}/packages\"", "dest = \"${DIR}/packages\"\nscript = \"remote/x.sh\"", "script / args 对这种 action 没有意义"),
            ("type = \"file\"", "type = \"file\"\ndefault = \"/tmp/x.tar\"", "不能写 default / pattern"),
            ("action = \"upload\"\nfile = \"PKG\"\ndest = \"${DIR}/packages\"", "action = \"run\"\nscript = \"remote/x.sh\"\nfile = \"PKG\"", "file 只在 action = \"upload\" 时有意义"),
        ] {
            assert!(base.contains(from), "{from}");
            let e = load(&base.replacen(from, to, 1)).unwrap_err();
            assert!(e.contains(want), "把 {from:?} 换成 {to:?} 应该报「{want}」，实际：{e}");
        }
    }

    #[test]
    fn plans_groups_and_remote_options_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("remote")).unwrap();
        std::fs::write(dir.path().join("remote/a.sh"), "true\n").unwrap();
        let base = r#"
[pack]
id = "t"
name = "t"
version = "1"
description = "d"

[[param]]
key = "G"
label = "全局"
type = "string"

[[role]]
id = "host"
label = "服务器"
min = 1

[[step]]
id = "list"
label = "列出"
action = "run"
script = "remote/a.sh"
args = ["${G}"]

[[step]]
id = "do"
label = "做"
action = "run"
script = "remote/a.sh"
args = ["${WHICH}"]

[[command]]
id = "plain"
label = "不用填参数的"
group = "第一组"
steps = ["list"]

[[command]]
id = "pick"
label = "要挑一个的"
steps = ["do"]
uses = ["G"]
needs = ["G"]
[command.followUp]
command = "plain"
within = 300
text = "接下来点「不用填参数的」"
expired = "来不及了"
[[command.param]]
key = "WHICH"
label = "哪一个"
type = "string"
optionsFrom = "list"

[[plan]]
id = "all"
label = "按顺序"
commands = ["plain"]
default = ["plain"]
"#;
        let load = |toml: &str| {
            std::fs::write(dir.path().join("pack.toml"), toml).unwrap();
            Pack::load(dir.path())
        };
        let pack = load(base).unwrap();
        assert_eq!(pack.command("plain").unwrap().group.as_deref(), Some("第一组"));
        assert_eq!(pack.command("pick").unwrap().params[0].options_from.as_deref(), Some("list"));
        assert_eq!((pack.plans[0].commands.clone(), pack.plans[0].default.clone()), (vec!["plain".to_string()], vec!["plain".to_string()]));
        // 界面拿到的字段名
        let json = serde_json::to_value(&pack).unwrap();
        assert_eq!(json["plans"][0]["commands"][0], "plain");
        assert_eq!(json["commands"][1]["params"][0]["optionsFrom"], "list");
        assert_eq!(json["commands"][0]["group"], "第一组");
        assert_eq!(json["commands"][1]["followUp"], serde_json::json!({ "command": "plain", "text": "接下来点「不用填参数的」", "within": 300, "expired": "来不及了", "ifOutput": null }));
        assert!(json["commands"][0]["followUp"].is_null());
        assert_eq!((json["commands"][1]["uses"].clone(), json["commands"][1]["needs"].clone()), (serde_json::json!(["G"]), serde_json::json!(["G"])));
        // 至少要填一项的设置都空着：说出是哪条命令、缺什么；填了、或者这条命令没有这种要求，就没事
        let msg = pack.unmet_needs("pick", &[("G".into(), String::new())]).unwrap();
        assert!(msg.contains("「要挑一个的」还没有填设置") && msg.contains("不能为空"), "{msg}");
        assert_eq!(pack.unmet_needs("pick", &[("G".into(), "c1".into())]), None);
        assert_eq!(pack.unmet_needs("plain", &[]), None);
        // 别的命令自己的参数、包改过之后留下的旧参数：不报错，也不带出来
        let got = pack.resolve_params(None, &BTreeMap::from([("GHOST".to_string(), "x".to_string())])).unwrap();
        assert!(got.iter().all(|(k, _)| k != "GHOST"));
        // 明确清空的可选参数就是空；没提到的才用默认值
        let with_default = load(&base.replace("key = \"G\"\nlabel = \"全局\"\ntype = \"string\"", "key = \"G\"\nlabel = \"全局\"\ntype = \"string\"\ndefault = \"dflt\"")).unwrap();
        let g = |input: &[(&str, &str)]| {
            let input: BTreeMap<String, String> = input.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            with_default.resolve_params(None, &input).unwrap().into_iter().find(|(k, _)| k == "G").unwrap().1
        };
        assert_eq!((g(&[]), g(&[("G", "")]), g(&[("G", "x")])), ("dflt".to_string(), String::new(), "x".to_string()));
        // 只对点命令时填的设置这样；别的参数清空了还是用默认值（集群包的参数没有「清空」这回事）
        let plain = load(&base.replace("key = \"G\"\nlabel = \"全局\"\ntype = \"string\"", "key = \"G\"\nlabel = \"全局\"\ntype = \"string\"\n\n[[param]]\nkey = \"H\"\nlabel = \"别的\"\ntype = \"string\"\ndefault = \"dflt\"")).unwrap();
        let input: BTreeMap<String, String> = [("H".to_string(), String::new())].into();
        assert_eq!(plain.resolve_params(None, &input).unwrap().into_iter().find(|(k, _)| k == "H").unwrap().1, "dflt");

        // 挂在另一条后面的命令：和那条是什么关系（不写 = 下一步）
        let paired = load(&base.replace("steps = [\"do\"]", "steps = [\"do\"]\ngroup = \"第一组\"\nafter = \"plain\"\npair = \"reverse\"")).unwrap();
        assert_eq!(paired.command("pick").unwrap().pair, Some(Pair::Reverse));
        assert_eq!(serde_json::to_value(&paired).unwrap()["commands"][1]["pair"], "reverse");
        assert!(json["commands"][1]["pair"].is_null());
        // 多选：存的是勾中的几个值、用空格隔开；可以一个都不勾；有不认识的就说出是哪个
        let multi = load(&base.replace("label = \"全局\"\ntype = \"string\"", "label = \"全局\"\ntype = \"multi\"\noptions = [\"a\", \"b\", \"c\"]\noptionLabels = [\"甲\", \"乙\", \"丙\"]\ndefault = \"a c\"")).unwrap();
        let p = &multi.params[0];
        assert_eq!((p.kind, serde_json::to_value(p).unwrap()["type"].clone()), (ParamKind::Multi, serde_json::json!("multi")));
        for ok in ["", "a", "c a", "a  b   c"] {
            assert_eq!(check_value(p, ok), Ok(()), "{ok}");
        }
        assert_eq!(check_value(p, "a d").unwrap_err(), "里面有不认识的选项「d」（可以选的：a / b / c）");
        assert_eq!(check_value(p, "a,b").unwrap_err(), "里面有不认识的选项「a,b」（可以选的：a / b / c）");

        for (from, to, want) in [
            ("optionsFrom = \"list\"", "optionsFrom = \"nope\"", "optionsFrom 指的步骤 nope 没有定义"),
            // 列选项的那一步是在填参数之前执行的：不能用到命令自己的参数
            ("optionsFrom = \"list\"", "optionsFrom = \"do\"", "只能用全局参数"),
            ("type = \"string\"\noptionsFrom", "type = \"int\"\noptionsFrom", "optionsFrom 只能用在 string / multi 类型上"),
            ("label = \"全局\"\ntype = \"string\"", "label = \"全局\"\ntype = \"string\"\noptionsFrom = \"list\"", "optionsFrom 只能用在命令自己的参数上"),
            ("commands = [\"plain\"]", "commands = [\"plain\", \"pick\"]", "有自己的参数，不能放进顺序里"),
            ("commands = [\"plain\"]", "commands = [\"plain\", \"ghost\"]", "命令 ghost 没有定义"),
            ("commands = [\"plain\"]", "commands = [\"plain\", \"plain\"]", "列了两次"),
            ("commands = [\"plain\"]", "commands = []", "commands 不能为空"),
            ("default = [\"plain\"]", "default = [\"pick\"]", "default 里的 pick 不在 commands 里"),
            ("id = \"all\"", "id = \"All\"", "id 只能用小写字母"),
            ("command = \"plain\"\nwithin", "command = \"ghost\"\nwithin", "followUp 指的命令 ghost 没有定义"),
            ("command = \"plain\"\nwithin", "command = \"pick\"\nwithin", "followUp 不能指向自己"),
            ("within = 300", "within = 0", "within 要大于 0"),
            ("within = 300", "within = 300\nifOutput = \" \"", "ifOutput 不能是空的"),
            ("steps = [\"do\"]", "steps = [\"do\"]\nafter = \"ghost\"", "after 指的命令 ghost 没有定义"),
            ("steps = [\"do\"]", "steps = [\"do\"]\nafter = \"pick\"", "after 不能指向自己"),
            ("steps = [\"do\"]", "steps = [\"do\"]\nafter = \"plain\"", "要和 after 指的命令 plain 在同一个 group 里"),
            ("steps = [\"do\"]", "steps = [\"do\"]\npair = \"reverse\"", "pair 说的是和 after 那条命令的关系"),
            ("steps = [\"do\"]", "steps = [\"do\"]\ngroup = \"第一组\"\nafter = \"plain\"\npair = \"sideways\"", "sideways"),
            // 多选
            ("label = \"全局\"\ntype = \"string\"", "label = \"全局\"\ntype = \"multi\"", "multi 类型必须给出 options"),
            ("label = \"全局\"\ntype = \"string\"", "label = \"全局\"\ntype = \"multi\"\noptions = [\"a\", \"b c\"]", "multi 类型的选项不能是空的、不能带空白"),
            ("label = \"全局\"\ntype = \"string\"", "label = \"全局\"\ntype = \"multi\"\noptions = [\"a\", \"a\"]", "multi 类型的选项有重复的"),
            ("label = \"全局\"\ntype = \"string\"", "label = \"全局\"\ntype = \"multi\"\noptions = [\"a\", \"b\"]\ndefault = \"a c\"", "默认值不合规——里面有不认识的选项「c」"),
            ("label = \"全局\"\ntype = \"string\"", "label = \"全局\"\ntype = \"string\"\noptions = [\"a\"]", "只有 enum / multi 类型才能写 options"),
            ("uses = [\"G\"]", "uses = [\"GHOST\"]", "uses 里的 GHOST 不是全局参数"),
            ("uses = [\"G\"]", "uses = []", "needs 里的 G 要先写进 uses"),
            ("within = 300\n", "", "写了 expired 就要写 within"),
            ("text = \"接下来点「不用填参数的」\"", "text = \" \"", "followUp 要写 text"),
        ] {
            let bad = base.replacen(from, to, 1);
            assert_ne!(bad, base, "{from}");
            let e = load(&bad).unwrap_err().to_string();
            assert!(e.contains(want), "把「{from}」改成「{to}」应该报「{want}」，实际：{e}");
        }
    }

    /// 连接点（[[endpoint]]）：写错了要报出来；每个能装服务的内置包都要有，界面的「连接信息」靠它
    #[test]
    fn endpoints_are_checked_and_every_service_pack_has_some() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs");
        for id in ["clickhouse", "emqx", "kafka", "minio", "mysql", "nginx", "rabbitmq", "redis", "rocketmq"] {
            let pack = Pack::load(&root.join(id)).unwrap();
            assert!(pack.endpoints.iter().any(|e| e.kind == EndpointKind::Service), "{id}：没有声明给业务系统连的端口");
            // 每种部署方式下至少有一个连得到的服务端口
            for l in ["single", "local", "cluster"] {
                assert!(pack.endpoints.iter().any(|e| e.kind == EndpointKind::Service && (e.layouts.is_empty() || e.layouts.iter().any(|x| x == l))), "{id}：{l} 下没有服务端口");
            }
        }
        assert!(Pack::load(&root.join("server")).unwrap().endpoints.is_empty(), "「服务器准备」不是一个服务，没有连接点");
        let dir = root.join("minio");
        let text = std::fs::read_to_string(dir.join("pack.toml")).unwrap();
        let problems = |from: &str, to: &str| {
            let bad = text.replacen(from, to, 1);
            assert_ne!(bad, text, "没有找到要替换的 {from}");
            let mut p: Pack = toml::from_str(&bad).unwrap();
            p.dir = dir.clone();
            p.problems().join("\n")
        };
        assert!(problems("port = \"${API_PORT}\"\n", "port = \"${NOPE}\"\n").contains("引用了不存在的参数 NOPE"));
        assert!(problems("password = \"ROOT_PASSWORD\"", "password = \"ROOT_USER\"").contains("password 要指一个密码类参数"));
        assert!(problems("user = \"${ROOT_USER}\"", "user = \"${ROOT_PASSWORD}\"").contains("不能引用密码或文件类型的参数 ROOT_PASSWORD"));
        assert!(problems("label = \"S3 接口\"\nkind = \"service\"\non = [\"minio\"]", "label = \"S3 接口\"\nkind = \"service\"\non = [\"nope\"]").contains("on 里的角色 nope 没有定义"));
    }

    /// 作废的旧默认值：老部署里存的正好是它时，执行时自动换成现在的默认值（用户不用挨个去改）
    #[test]
    fn retired_defaults_are_replaced_by_the_current_one() {
        let pack = Pack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/minio")).unwrap();
        let p = pack.params.iter().find(|p| p.key == "MINIO_IMAGE").unwrap();
        let now = p.default.clone().unwrap();
        assert!(p.retired.iter().any(|r| r.starts_with("minio/minio:")), "官方镜像已经从 Docker Hub 撤掉，旧默认值要标成作废");
        let mut input: BTreeMap<String, String> = BTreeMap::new();
        for q in pack.params.iter().filter(|q| q.generate.is_some()) {
            input.insert(q.key.clone(), "Abcdefgh12345678".into());
        }
        let image = |input: &BTreeMap<String, String>| pack.resolve_params_without(None, input, &HashSet::new()).unwrap().into_iter().find(|(k, _)| k == "MINIO_IMAGE").unwrap().1;
        // 存的是作废的旧默认值：换成现在的
        input.insert("MINIO_IMAGE".into(), p.retired[0].clone());
        assert_eq!(image(&input), now);
        // 用户自己填的别的镜像：原样用
        input.insert("MINIO_IMAGE".into(), "registry.local/minio:custom".into());
        assert_eq!(image(&input), "registry.local/minio:custom");
        // 清单写错了要报出来
        let text = std::fs::read_to_string(pack.dir.join("pack.toml")).unwrap();
        let bad = text.replacen(&format!("retired = [\"{}\"]", p.retired[0]), &format!("retired = [\"{now}\"]"), 1);
        assert_ne!(bad, text);
        let mut broken: Pack = toml::from_str(&bad).unwrap();
        broken.dir = pack.dir.clone();
        assert!(broken.problems().iter().any(|e| e.contains("retired 里不能有现在的默认值")), "{:?}", broken.problems());
    }

    /// 命令可以只在某几种部署方式下有（MySQL：单节点是 Docker 里的一个实例，没有切主这些；集群没有「重启」）
    #[test]
    fn commands_can_be_limited_to_some_layouts() {
        let pack = Pack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/mysql")).unwrap();
        assert_eq!(pack.command("restart").unwrap().layouts, ["single"]);
        assert_eq!(pack.command("switchover").unwrap().layouts, ["local", "cluster"]);
        assert!(pack.command("install").unwrap().layouts.is_empty(), "安装三种方式都有，靠步骤上的 layouts 分开做法");
        // 单节点下：集群那一套的步骤一步都不做，Docker 的步骤只在单节点下做
        for s in &pack.steps {
            if s.id.starts_with("d-") {
                assert!(s.script.as_deref().is_none_or(|x| x.ends_with("docker.sh")), "{}", s.id);
                assert_eq!(s.layouts, ["single"], "{}", s.id);
            } else if s.id != "uninstall-legacy" {
                assert_eq!(s.layouts, ["local", "cluster"], "{}", s.id);
            }
        }
        // 写错了部署方式的名字要报出来
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/mysql/pack.toml")).unwrap();
        let bad = text.replacen("id = \"restart\"\nlabel = \"重启\"\nlayouts = [\"single\"]", "id = \"restart\"\nlabel = \"重启\"\nlayouts = [\"singel\"]", 1);
        assert_ne!(bad, text);
        let mut broken: Pack = toml::from_str(&bad).unwrap();
        broken.dir = pack.dir.clone();
        let errs = broken.problems();
        assert!(errs.iter().any(|e| e.contains("layouts 里只能写 single / local / cluster")), "{errs:?}");
    }

    /// 命令只在某个参数取特定值时才能做（Nginx 的「发布网站文件」只给静态网站）：别的值时不连接服务器就拒绝
    #[test]
    fn commands_can_depend_on_another_params_value() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"
[pack]
id = "c"
name = "c"
version = "0"

[[param]]
key = "KIND"
label = "类型"
type = "enum"
options = ["a", "b"]
optionLabels = ["甲", "乙"]
default = "a"

[[param]]
key = "A_ONLY"
label = "只有甲用"
type = "string"
showWhen = { KIND = ["a"] }

[[param]]
key = "PW"
label = "密码"
type = "password"

[[role]]
id = "web"
label = "节点"
min = 1

[[step]]
id = "go"
label = "做"
action = "run"
script = "remote/agent.sh"
args = ["go"]

[[command]]
id = "plain"
label = "普通"
steps = ["go"]

[[command]]
id = "only-b"
label = "只有乙能做"
steps = ["go"]
onlyWhen = { KIND = ["b"] }
onlyWhenHint = "先把类型改成乙，保存后再点"

[[command]]
id = "auto"
label = "只有乙能做（自动说明）"
steps = ["go"]
onlyWhen = { KIND = ["b"] }
"#;
        std::fs::create_dir_all(dir.path().join("remote")).unwrap();
        std::fs::write(dir.path().join("remote/agent.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(dir.path().join("pack.toml"), text).unwrap();
        let pack = Pack::load(dir.path()).unwrap();
        assert_eq!(pack.params.iter().find(|p| p.key == "A_ONLY").unwrap().show_when, BTreeMap::from([("KIND".to_string(), vec!["a".to_string()])]));
        // 界面拿到的字段名
        let json = serde_json::to_value(&pack).unwrap();
        assert_eq!(json["commands"][1]["onlyWhen"], serde_json::json!({ "KIND": ["b"] }));
        assert_eq!(json["commands"][1]["onlyWhenHint"], "先把类型改成乙，保存后再点");
        assert_eq!(json["params"][1]["showWhen"], serde_json::json!({ "KIND": ["a"] }));
        // 对得上就能做；对不上用 onlyWhenHint，没写就自动拼一句（用选项的中文名）
        let p = |kind: &str| vec![("KIND".to_string(), kind.to_string())];
        assert_eq!(pack.unmet_requires("plain", &p("a")), None);
        assert_eq!(pack.unmet_requires("only-b", &p("b")), None);
        assert_eq!(pack.unmet_requires("only-b", &p("a")).unwrap(), "先把类型改成乙，保存后再点");
        assert_eq!(pack.unmet_requires("auto", &p("a")).unwrap(), "「类型」现在是「甲」，这条命令只在「乙」时能用");
        assert_eq!(pack.unmet_requires("auto", &[]).unwrap(), "「类型」还没有填，这条命令只在「乙」时能用");
        // 写错了要报出来
        let errs = |from: &str, to: &str| -> String {
            let bad = text.replacen(from, to, 1);
            assert_ne!(bad, text, "没有找到要替换的 {from}");
            let mut p: Pack = toml::from_str(&bad).unwrap();
            p.dir = pack.dir.clone();
            p.problems().join("\n")
        };
        assert!(errs("onlyWhen = { KIND = [\"b\"] }\nonlyWhenHint", "onlyWhen = { NOPE = [\"b\"] }\nonlyWhenHint").contains("引用了不存在的参数 NOPE"));
        assert!(errs("onlyWhen = { KIND = [\"b\"] }\nonlyWhenHint", "onlyWhen = { KIND = [\"c\"] }\nonlyWhenHint").contains("不能取「c」"));
        assert!(errs("onlyWhen = { KIND = [\"b\"] }\nonlyWhenHint", "onlyWhen = { PW = [\"b\"] }\nonlyWhenHint").contains("不能引用密码或文件类型的参数 PW"));
        assert!(errs("onlyWhen = { KIND = [\"b\"] }\nonlyWhenHint", "onlyWhen = { KIND = [] }\nonlyWhenHint").contains("没有写可以取哪些值"));
        assert!(errs("onlyWhenHint = \"先把类型改成乙，保存后再点\"", "onlyWhenHint = \" \"").contains("onlyWhenHint 不能是空的"));
        assert!(errs("showWhen = { KIND = [\"a\"] }", "showWhen = { PW = [\"a\"] }").contains("不能引用密码或文件类型的参数 PW"));
        assert!(errs("showWhen = { KIND = [\"a\"] }", "showWhen = { A_ONLY = [\"x\"] }").contains("showWhen 不能引用自己"));
    }

    /// Nginx：没有「站点类型」这一项（按填了什么推断）；「发布网站文件」在上传压缩包之前先跑 publish-check 拦下反向代理 / 跳转
    #[test]
    fn nginx_has_no_site_type_and_publish_checks_before_uploading() {
        let pack = Pack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/nginx")).unwrap();
        // 没有「站点类型」这一项了：是哪种按填了什么来定（脚本里的 site_mode），所以参数都不按类型藏
        assert!(pack.params.iter().all(|p| p.key != "SITE_TYPE"));
        assert!(pack.params.iter().all(|p| p.show_when.is_empty()), "nginx 的参数不该再有 showWhen");
        for key in ["BACKENDS", "API_PATH", "SITE_ROOT", "REDIRECT_URL", "LB_METHOD"] {
            assert!(pack.params.iter().any(|p| p.key == key), "少了参数 {key}");
        }
        // 负载均衡那几项和「接口路径」挨在一起（反向代理 / 静态网站 + 接口转发都用同一组）
        let keys: Vec<&str> = pack.params.iter().map(|p| p.key.as_str()).collect();
        let at = |k: &str| keys.iter().position(|x| *x == k).unwrap();
        assert!(at("BACKENDS") < at("API_PATH") && at("API_PATH") < at("BACKENDS") + 3);
        // 发布网站文件：不再用 onlyWhen（浏览器 / 引擎不知道是哪种），改成上传压缩包之前先跑一次 publish-check
        let publish = pack.command("publish").unwrap();
        assert!(publish.only_when.is_empty());
        assert_eq!(publish.steps.first().map(String::as_str), Some("publish-check"));
        let check = pack.steps.iter().find(|s| s.id == "publish-check").unwrap();
        assert_eq!(check.args, ["publish-check"]);
        assert!(check.single, "只在一台上确认一次");
        let steps: Vec<&str> = pack.steps.iter().map(|x| x.id.as_str()).collect();
        let step_at = |k: &str| steps.iter().position(|x| *x == k).unwrap();
        assert!(step_at("publish-check") < step_at("package-upload"), "预检要在上传压缩包之前");
        // VIP 只在多机集群下出现
        assert_eq!(pack.params.iter().find(|p| p.key == "VIP").unwrap().layouts, ["cluster"]);
    }

    #[test]
    fn layouts_are_checked() {
        let base = r#"
[pack]
id = "l"
name = "l"
version = "0"

[[param]]
key = "REPLICAS"
label = "副本数"
type = "int"
default = "3"
min = 1

[[param]]
key = "PW"
label = "密码"
type = "password"

[[role]]
id = "db"
label = "数据库"
min = 1
odd = true
[[role.field]]
key = "shard"
label = "分片"
type = "int"
required = true

[[role]]
id = "ui"
label = "界面"

[[step]]
id = "go"
label = "做"
action = "run"
script = "remote/x.sh"

[[command]]
id = "install"
label = "安装"
steps = ["go"]

[[layout]]
id = "single"
label = "单节点"
[layout.params]
REPLICAS = "1"
[[layout.node]]
roles = ["db", "ui"]
[layout.node.fields]
shard = "1"

[[layout]]
id = "cluster"
label = "多机集群"
"#;
        let load = |toml: &str| Pack::load(write_pack(toml, &[("remote/x.sh", "true\n")]).path()).map_err(|e| e.to_string());
        let pack = load(base).unwrap();
        assert!(pack.has_layout("single") && pack.has_layout("cluster") && !pack.has_layout("local") && !pack.has_layout("nope"));
        let single = pack.layout("single").unwrap();
        assert_eq!((single.params["REPLICAS"].as_str(), single.nodes[0].roles.as_slice(), single.nodes[0].fields["shard"].as_str()), ("1", ["db".to_string(), "ui".to_string()].as_slice(), "1"));
        // 一台服务器上预设三个节点：各有各的地址和目录
        let three = base.replacen(
            "[[layout]]\nid = \"cluster\"",
            "[[layout]]\nid = \"local\"\nlabel = \"单机集群\"\n\
             [[layout.node]]\nroles = [\"db\", \"ui\"]\naddress = \"172.30.0.11\"\n[layout.node.params]\nREPLICAS = \"2\"\n[layout.node.fields]\nshard = \"1\"\n\
             [[layout.node]]\nroles = [\"db\"]\naddress = \"172.30.0.12\"\n[layout.node.fields]\nshard = \"1\"\n\
             [[layout.node]]\nroles = [\"db\"]\naddress = \"172.30.0.13\"\n[layout.node.fields]\nshard = \"2\"\n\n\
             [[layout]]\nid = \"cluster\"",
            1,
        );
        let p3 = load(&three).unwrap();
        assert_eq!(p3.layout("local").unwrap().nodes.len(), 3);
        assert!(load(&three.replacen("172.30.0.12", "172.30.0.11", 1)).unwrap_err().contains("address 和别的预设节点重复"));
        // 三个里去掉一个 db 就成了偶数台：预设也得守角色的规矩
        assert!(load(&three.replacen("roles = [\"db\"]\naddress = \"172.30.0.13\"", "roles = [\"ui\"]\naddress = \"172.30.0.13\"", 1)).unwrap_err().contains("预设的节点不合规"));

        // 没写任何部署方式的包：只有多机集群
        let plain = load(&base[..base.find("[[layout]]").unwrap()]).unwrap();
        assert!(plain.has_layout("cluster") && !plain.has_layout("single") && plain.layout("cluster").is_none());

        for (from, to, want) in [
            ("id = \"single\"", "id = \"solo\"", "id 只能是 single"),
            ("id = \"cluster\"\nlabel = \"多机集群\"", "id = \"single\"\nlabel = \"又一个\"\n[[layout.node]]\nroles = [\"db\"]\n[layout.node.fields]\nshard = \"1\"", "id 重复"),
            ("label = \"单节点\"", "label = \" \"", "缺少 label"),
            ("REPLICAS = \"1\"", "NOPE = \"1\"", "固定了不存在的参数 NOPE"),
            ("REPLICAS = \"1\"", "REPLICAS = \"0\"", "固定的值不合规"),
            ("REPLICAS = \"1\"", "PW = \"secret123\"", "不能固定密码或文件类型的参数 PW"),
            ("[[layout.node]]\nroles = [\"db\", \"ui\"]\n[layout.node.fields]\nshard = \"1\"\n", "", "要写预设的节点"),
            ("roles = [\"db\", \"ui\"]", "roles = [\"db\", \"ghost\"]", "没有角色 ghost"),
            ("shard = \"1\"\n\n[[layout]]", "\n[[layout]]", "必须填「分片」"),
            ("roles = [\"db\", \"ui\"]", "roles = [\"ui\"]", "预设的节点不合规"),
            ("id = \"cluster\"\nlabel = \"多机集群\"", "id = \"cluster\"\nlabel = \"多机集群\"\n[[layout.node]]\nroles = [\"db\"]", "不能写预设的节点"),
            ("[layout.node.fields]\nshard = \"1\"", "[layout.node.fields]\nshard = \"1\"\n[[layout.node]]\nroles = [\"ui\"]", "预设了多个节点时每个都要写 address"),
            ("roles = [\"db\", \"ui\"]", "roles = [\"db\", \"ui\"]\naddress = \"${NOPE}.1\"", "引用了不存在的参数 NOPE"),
            ("roles = [\"db\", \"ui\"]", "roles = [\"db\", \"ui\"]\naddress = \"${PW}.1\"", "不能引用密码或文件类型的参数 PW"),
            ("[layout.node.fields]\nshard = \"1\"", "[layout.node.params]\nPW = \"x\"\n[layout.node.fields]\nshard = \"1\"", "不能覆盖密码或文件类型的参数 PW"),
            ("[layout.node.fields]\nshard = \"1\"", "[layout.node.params]\nNOPE = \"x\"\n[layout.node.fields]\nshard = \"1\"", "覆盖了不存在的参数 NOPE"),
            ("action = \"run\"\nscript", "layouts = [\"locall\"]\naction = \"run\"\nscript", "步骤 go：layouts 里只能写"),
            ("default = \"3\"", "default = \"3\"\nlayouts = [\"big\"]", "参数 REPLICAS：layouts 里只能写"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"port\"\n\n[[layout]]\nid = \"single\"", "value 和 field 要写一个"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"port\"\nvalue = \"1\"\nfield = \"shard\"\n\n[[layout]]\nid = \"single\"", "value 和 field 要写一个"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"port\"\nfield = \"nope\"\n\n[[layout]]\nid = \"single\"", "没有哪个角色有字段 nope"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"port\"\nvalue = \"${NOPE}\"\n\n[[layout]]\nid = \"single\"", "占用声明（[[claim]]）：引用了不存在的参数 NOPE"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"dir\"\nvalue = \"/x/${PW}\"\n\n[[layout]]\nid = \"single\"", "不能引用密码或文件类型的参数 PW"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"dir\"\nvalue = \"/x\"\noffset = 5\n\n[[layout]]\nid = \"single\"", "offset / span 只对端口有意义"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"port\"\nvalue = \"1\"\non = [\"ghost\"]\n\n[[layout]]\nid = \"single\"", "on 里的角色 ghost 没有定义"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"port\"\nvalue = \"1\"\nwhen = \"NOPE\"\n\n[[layout]]\nid = \"single\"", "引用了不存在的参数 NOPE"),
            ("[[layout]]\nid = \"single\"", "[[claim]]\nkind = \"socket\"\nvalue = \"1\"\n\n[[layout]]\nid = \"single\"", "pack.toml 格式有误"),
        ] {
            assert!(base.contains(from), "{from}");
            let e = load(&base.replacen(from, to, 1)).unwrap_err();
            assert!(e.contains(want), "把 {from:?} 换成 {to:?} 应该报「{want}」，实际：{e}");
        }
        // 占用声明的 when / unless 只看「有没有值」：文件类型的参数可以用（选了证书才占 TLS 端口）；
        // 值里仍然不许出现文件，密码两处都不许
        let anchor = "[[layout]]\nid = \"single\"";
        let with = |claim: &str| base.replacen(anchor, &format!("[[param]]\nkey = \"CERT\"\nlabel = \"证书\"\ntype = \"file\"\n\n[[claim]]\nkind = \"port\"\n{claim}\n\n{anchor}"), 1);
        let ok = load(&with("value = \"8883\"\nwhen = \"CERT\"")).unwrap();
        assert_eq!(ok.claims.last().unwrap().when.as_deref(), Some("CERT"));
        load(&with("value = \"8883\"\nunless = \"CERT\"")).unwrap();
        for (claim, want) in [("value = \"${CERT}\"", "不能引用密码或文件类型的参数 CERT"), ("value = \"8883\"\nwhen = \"PW\"", "不能引用密码或文件类型的参数 PW"), ("value = \"8883\"\nunless = \"PW\"", "不能引用密码或文件类型的参数 PW")] {
            let e = load(&with(claim)).unwrap_err();
            assert!(e.contains(want), "{claim:?} 应该报「{want}」，实际：{e}");
        }
    }

    /// 仓库里自带的每一个包都要能通过全部校验，引用的脚本都在，而且没有冒充「已经真机验证」
    #[test]
    fn every_builtin_pack_is_valid() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs");
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(&root).unwrap().flatten().filter(|e| e.path().is_dir()) {
            let dir = entry.path();
            let pack = Pack::load(&dir).unwrap_or_else(|e| panic!("{}：{e}", dir.display()));
            assert_eq!(Some(pack.meta.id.as_str()), dir.file_name().and_then(|n| n.to_str()), "包的 id 要和目录名一致");
            assert!(pack.meta.verified.is_empty(), "{}：没有真机验证过就不能标已验证", pack.meta.id);
            assert!(dir.join("README.md").is_file(), "{}：缺 README.md", pack.meta.id);
            // 每个命令都要能在「只填了自动生成的密码、其余用默认值」的情况下通过参数校验（命令自己的必填参数除外）
            let mut input: BTreeMap<String, String> = BTreeMap::new();
            // 用真的生成器：生成出来的值必须能通过这个参数自己的格式要求
            for p in pack.params.iter().filter(|p| p.generate.is_some()) {
                input.insert(p.key.clone(), crate::deploy::generate_secret(p.generate.as_deref().unwrap()).unwrap());
            }
            for c in &pack.commands {
                let mut with = input.clone();
                for p in c.params.iter().filter(|p| p.required && p.default.is_none()) {
                    // 必填的命令参数：新镜像、「哪个实例」（MySQL 的切主 / 移除）、公钥和新密码（服务器准备）
                    let sample = match p.key.as_str() {
                        "TARGET" => "10.0.0.11:3306",
                        "DISK_DEVICE" => "/dev/sdb1",
                        "DISK_MOUNT_POINT" => "/data",
                        "OFFLINE_PKGS" => "/tmp/pkgs.tar.gz",
                        "SSH_PUBKEY" => "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample me@laptop",
                        // 服务器准备：用户管理（锁定 / 解锁 / 删除 / sudo 免密）
                        "TARGET_USER" => "deploy",
                        "NEW_USER" => "deploy",
                        "NEW_USER_GROUPS" => "sudo docker",
                        "CLEAN_ITEMS" => "journal pkgcache docker",
                        _ => "emqx/emqx:5.8.9",
                    };
                    with.insert(p.key.clone(), sample.into());
                }
                if let Err(e) = pack.resolve_params(Some(&c.id), &with) {
                    panic!("{} 的命令 {}：默认参数通不过校验：{e:?}", pack.meta.id, c.id);
                }
            }
            // 每个内置包都要能单节点装、多机集群装（单机集群装还在逐个包地做）
            for want in ["single", LAYOUT_CLUSTER] {
                assert!(pack.layout(want).is_some(), "{}：缺部署方式 {want}", pack.meta.id);
            }
            ids.push(pack.meta.id.clone());
        }
        ids.sort();
        assert_eq!(ids, ["clickhouse", "emqx", "kafka", "minio", "mysql", "nginx", "rabbitmq", "redis", "rocketmq", "server"]);
    }

    /// EMQX 包：节点清单的规则
    #[test]
    fn builtin_emqx_pack_inventory() {
        let pack = Pack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/emqx")).unwrap_or_else(|e| panic!("{e}"));
        let node = |host: &str, roles: &[&str], ty: Option<&str>| NodeSpec { host: host.into(), roles: roles.iter().map(|r| r.to_string()).collect(), fields: ty.map(|t| ("type".to_string(), t.to_string())).into_iter().collect() };
        // 类型可以不填（按 core）；入口节点可以没有
        let nodes = vec![node("10.0.0.11", &["emqx", "lb"], None), node("10.0.0.12", &["emqx", "lb"], Some("core")), node("10.0.0.13", &["emqx"], Some("replicant"))];
        assert_eq!(pack.check_nodes(&nodes), Vec::<String>::new());
        assert_eq!(pack.field_columns(), ["type"]);
        assert!(pack.check_nodes(&[node("10.0.0.21", &["lb"], None)]).iter().any(|e| e.contains("「EMQX 节点」至少要 1 台")));
        // 滚动重建：先 replicant、再 core、种子最后；每台之后要等集群齐全
        let roll = pack.step("roll-emqx").unwrap();
        assert_eq!((roll.mode, roll.gate.as_deref(), roll.order.as_deref()), (Mode::Rolling, Some("cluster-formed"), Some("identity")));
        assert_eq!(roll.order_last, ["core", "seed"]);
        // 渲染之前必须先采集硬件
        for c in pack.commands.iter().filter(|c| c.steps.iter().any(|s| s == "render")) {
            let hw = c.steps.iter().position(|s| s == "hw").unwrap_or_else(|| panic!("命令 {} 渲染前没有采集硬件", c.id));
            assert!(hw < c.steps.iter().position(|s| s == "render").unwrap());
        }
        assert_eq!(pack.step("hw").unwrap().collect.as_deref(), Some("HW"));
    }

    #[test]
    fn substitution_never_leaves_a_placeholder_behind() {
        let vars = vec![("A".to_string(), "1".to_string()), ("B_C".to_string(), "x y".to_string())];
        assert_eq!(substitute("/opt/${A}/${B_C}/end", &vars).unwrap(), "/opt/1/x y/end");
        assert_eq!(substitute("plain", &vars).unwrap(), "plain");
        assert!(substitute("${NOPE}", &vars).is_err());
        assert!(substitute("${A", &vars).is_err());
        assert_eq!(placeholders("${A}-${B_C}-$X-${"), ["A", "B_C"]);
    }
}
