import { expect, test, type Locator, type Page } from "@playwright/test";
import path from "node:path";

// 部署编排：新建部署（选包 / 参数 / 服务器与角色）、执行命令看进度和输出、危险命令确认、取消、密码复制
type RunReq = { deployId: string; command: string; params: Record<string, string>; force: boolean; confirmed: boolean };
type MockDb = { clipboard?: string; deployRuns?: RunReq[]; deployments?: { name: string; prod: boolean; params: Record<string, string>; nodes: { address: string | null; roles: string[]; fields: Record<string, string> }[] }[] };
const mock = (page: Page) => page.evaluate(() => JSON.parse(JSON.stringify((window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__, (k, v) => (v instanceof Set ? undefined : v))) as MockDb);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

/**
 * 给项目配一台部署服务器（部署只能选本项目的服务器）。直接经模拟的后端建好再刷新页面——
 * 界面上的配置流程另有专门的测试（「部署服务器绑定项目」那条）。要在新建任何部署之前调（刷新会清掉模拟的部署）
 */
async function newSshConn(page: Page, name: string, host: string, project = "默认", env: "local" | "prod" = "local") {
  await page.evaluate(
    async ([name, host, project, env]) => {
      const ipc = (window as unknown as { __TAURI_INTERNALS__: { invoke: (cmd: string, args: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__;
      await ipc.invoke("create_connection", {
        input: { groupId: null, kind: "ssh", name, host, port: 22, username: "root", env, driverMode: "native", tunnelId: null, options: { auth: "key", privateKeyPath: "/Users/me/.ssh/id_ed25519" }, deployProject: project },
      });
    },
    [name, host, project, env],
  );
  await page.reload();
}

const workspace = (page: Page) => page.locator("[data-deploy-workspace]");

/** 在部署页面里给项目添加一台服务器（项目标题上的服务器按钮 → 添加服务器），用户实际的做法 */
async function addServer(page: Page, project: string, name: string, host: string, prod = false) {
  await page.locator(`[data-project-group="${project}"]`).locator(":scope > div").first().getByRole("button", { name: "部署服务器" }).click();
  const srv = page.getByRole("dialog", { name: `部署服务器 · ${project}` });
  await srv.getByRole("button", { name: "添加服务器" }).click();
  const conn = page.getByRole("dialog", { name: "新建连接" });
  await expect(conn.locator("[data-deploy-server-note]")).toContainText(`项目「${project}」`);
  await conn.getByPlaceholder("例如：生产-订单库").fill(name);
  await conn.getByPlaceholder("IP 或域名").fill(host);
  await conn.locator("select").filter({ has: page.locator('option[value="key"]') }).selectOption("key");
  await conn.getByRole("button", { name: "浏览…" }).click();
  if (prod) await conn.getByLabel(/生产环境/).check();
  await conn.getByRole("button", { name: "保存" }).click();
  await expect(conn).toBeHidden();
  await expect(srv.locator(`[data-deploy-server="${name}"]`)).toBeVisible();
  await srv.getByText("关闭", { exact: true }).click();
  await expect(srv).toBeHidden();
}
// 侧栏最上面的「连接 / 部署」开关。部署页面打开时，用的是部署页面里的那一个（下面被盖住的那个不可操作）
const openDeploy = (page: Page) => (async () => { await page.locator("[data-workspace-switch]").getByRole("button", { name: "服务器", exact: true }).click(); await page.locator("[data-workspace-switch]").getByRole("button", { name: "部署", exact: true }).click(); })();
const closeDeploy = (page: Page) => workspace(page).locator("[data-workspace-switch]").getByRole("button", { name: "连接", exact: true }).click();
const runPanel = (page: Page) => page.locator("[data-deploy-run]");
const step = (page: Page, id: string) => page.locator(`[data-step="${id}"]`);
const log = (page: Page) => page.getByRole("log", { name: "命令输出" });

/**
 * 这个元素是不是真的画在最上面（没有被别的东西盖住）。
 * 对话框打开时页面其余部分不接收鼠标，Playwright 的点击检查会「穿过」盖在上面的东西照常点到对话框，
 * 所以「看不见但测试能点」的情况要单独查：临时让所有元素都参与命中判断，再看正中间那一点落在谁身上。
 */
async function expectOnTop(target: Locator) {
  const onTop = await target.evaluate((el) => {
    const style = document.createElement("style");
    style.textContent = "* { pointer-events: auto !important; }";
    document.head.append(style);
    const r = el.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + 12);
    style.remove();
    return !!hit && el.contains(hit);
  });
  expect(onTop, "对话框被别的东西盖住了，用户看不到").toBe(true);
}

interface NodePlan {
  conn: string;
  roles: string[];
  fields?: Record<string, string>;
  address?: string;
}

/** 在编辑对话框里把服务器加进来，并指派角色、填字段 */
async function fillNodes(dlg: Locator, nodes: NodePlan[]) {
  for (const n of nodes) {
    const row = dlg.locator(`tr[data-node="${n.conn}"]`);
    if ((await row.count()) === 0) {
      // 「添加服务器」旁边的下拉框里按名字挑这条连接
      const picker = dlg.locator("[data-node-picker] select");
      const value = await picker.locator("option").filter({ hasText: `${n.conn}（` }).first().getAttribute("value");
      await picker.selectOption(value!);
      await dlg.getByRole("button", { name: "添加服务器" }).click();
    }
    await expect(row).toBeVisible();
    for (const r of n.roles) await row.getByLabel(r, { exact: true }).check();
    for (const [label, value] of Object.entries(n.fields ?? {})) await row.getByLabel(`${n.conn} 的${label}`).fill(value);
    if (n.address) await row.getByLabel(`${n.conn} 的内网地址`).fill(n.address);
  }
}

async function createDeployment(page: Page, name: string, nodes: NodePlan[], project?: string) {
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  if (project !== undefined) await dlg.getByLabel("项目").fill(project);
  if (name) await dlg.getByLabel("部署名称").fill(name);
  await fillNodes(dlg, nodes);
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  if (name) await expect(page.locator(`[data-deployment="${name}"]`)).toBeVisible();
}

const three: NodePlan[] = [
  { conn: "node-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } },
  { conn: "node-2", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "2", "Keeper 编号": "2" } },
  { conn: "node-3", roles: ["数据节点", "协调节点", "入口节点"], fields: { 分片号: "2", 副本号: "1", "Keeper 编号": "3" }, address: "172.16.0.13" },
];

test("部署：新建（草稿 → 补齐）、参数校验、安装的进度和输出、复制密码", async ({ page }) => {
  await newSshConn(page, "node-1", "10.0.0.11");
  await newSshConn(page, "node-2", "10.0.0.12");
  await newSshConn(page, "node-3", "10.0.0.13");

  await openDeploy(page);
  const ws = workspace(page);
  await expect(ws.getByText("先给项目配置服务器（项目标题上的服务器图标）", { exact: false })).toBeVisible();
  await page.screenshot({ path: "e2e/shots/19-deploy-empty.png" });
  // 清单写坏的包不会悄悄消失：列出来并说明原因
  await expect(ws.locator("[data-broken-packs]")).toContainText("1 个部署包没有加载");
  await expect(ws.locator("[data-broken-packs]")).toContainText("my-kafka");

  // 先只起个名字、加上服务器就保存：允许存草稿，但会告诉用户还差什么，命令点不了
  await ws.getByRole("button", { name: "新建部署" }).first().click();
  let dlg = page.getByRole("dialog", { name: "新建部署" });
  // 对话框要真的显示在部署页面上面（曾经被盖在下面：点了「新建部署」看着没反应）
  await expectOnTop(dlg);
  // 名称不用填（留空按部署类型起名），所以只要有部署包就能存
  await expect(dlg.getByRole("button", { name: "保存" })).toBeEnabled();
  await dlg.getByLabel("部署名称").fill("订单集群");
  for (let i = 0; i < 3; i++) await dlg.getByRole("button", { name: "添加服务器" }).click();
  await expect(dlg.locator("tr[data-node]")).toHaveCount(3);
  await expect(dlg.getByRole("button", { name: "添加服务器" })).toBeDisabled();
  await expect(dlg.locator("[data-role-counts]")).toContainText("数据节点 0 台（至少 1）");
  // 没勾角色时，它的字段不能填
  await expect(dlg.getByLabel("node-1 的分片号")).toBeDisabled();
  // 密码不用自己想：留空会自动生成
  await expect(dlg.getByLabel("业务账号密码")).toHaveAttribute("placeholder", "留空 = 自动生成");
  // 「文件」类型的参数：点「浏览…」从这台电脑上选，也可以直接粘贴路径
  await expect(dlg.getByLabel("离线镜像包")).toHaveValue("");
  await page.evaluate(() => Object.assign((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, { nextOpenPath: "/Users/test/Downloads/clickhouse-images.tar" }));
  // 证书那几栏也有「浏览…」，第一项是离线镜像包
  await dlg.getByRole("button", { name: "浏览…" }).first().click();
  await expect(dlg.getByLabel("离线镜像包")).toHaveValue("/Users/test/Downloads/clickhouse-images.tar");
  await page.evaluate(() => Object.assign((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, { nextOpenPath: null }));
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  const detail = page.locator('[data-deployment="订单集群"]');
  await expect(detail.locator("[data-deploy-problems]")).toContainText("node-1 还没有指派角色");
  await expect(detail.locator("[data-deploy-problems]")).toContainText("「数据节点」至少要 1 台，现在 0 台");
  await expect(detail.getByRole("button", { name: "安装" })).toBeDisabled();

  // 编辑：指派角色、填字段；参数不合规时留在对话框里说明原因
  await detail.getByRole("button", { name: "编辑部署" }).click();
  dlg = page.getByRole("dialog", { name: "编辑部署「订单集群」" });
  await fillNodes(dlg, three);
  await expect(dlg.getByLabel("node-1 的分片号")).toBeEnabled();
  // 入口节点没有字段：只当入口的话字段格子都是灰的
  await expect(dlg.locator("[data-role-counts]")).toContainText("协调节点 3 台（至少 1，奇数台）");
  await dlg.getByLabel("管理员密码").fill("My-Pass-123");
  // 存草稿时密码已经自动生成过了：这里提示的是「已保存」，不填就保持不变
  await expect(dlg.getByLabel("业务账号密码")).toHaveAttribute("placeholder", "已保存（留空 = 保持不变）");
  await dlg.getByLabel("集群名", { exact: true }).fill("Bad Name");
  await dlg.getByRole("button", { name: "保存" }).click();
  // 先说是格式不对，再说要什么样的（原来只有那一项的说明原文，看不出是格式的问题）
  await expect(dlg.getByRole("alert")).toContainText("「集群名」格式不对。小写字母开头");
  await dlg.getByLabel("集群名", { exact: true }).fill("orders");
  await dlg.getByLabel("日志级别").selectOption("debug");
  await dlg.getByLabel("开启 Prometheus 指标端口").uncheck();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await expect(detail.locator("[data-deploy-problems]")).toHaveCount(0);

  const saved = (await mock(page)).deployments![0];
  expect(saved.params).toMatchObject({ CLUSTER_NAME: "orders", LOG_LEVEL: "debug", METRICS: "false", CH_HTTP_PORT: "8123" });
  // 密码不在普通参数里
  expect(Object.keys(saved.params)).not.toContain("DEFAULT_PASSWORD");
  expect(saved.nodes[2]).toMatchObject({ address: "172.16.0.13", roles: ["ch", "keeper", "proxy"], fields: { shard: "2", replica: "1", "keeper-id": "3" } });
  expect(saved.nodes[0].address).toBeNull();

  // 再打开：密码框不回填，只提示已保存
  await detail.getByRole("button", { name: "编辑部署" }).click();
  await expect(dlg.getByLabel("管理员密码")).toHaveValue("");
  await expect(dlg.getByLabel("管理员密码")).toHaveAttribute("placeholder", "已保存（留空 = 保持不变）");
  await expect(dlg.getByLabel("集群名", { exact: true })).toHaveValue("orders");
  await dlg.getByRole("button", { name: "取消" }).click();

  // 安装：先连接节点，再按清单一步步做；每一步在哪些服务器上做、做成什么样都看得到
  await detail.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(runPanel(page).getByRole("status")).toContainText("已完成");
  for (const id of ["connect", "check", "render", "up-keeper", "up-ch", "up-proxy"]) await expect(step(page, id)).toHaveAttribute("data-step-ok", "true");
  await expect(step(page, "connect")).toContainText("连接节点");
  await expect(step(page, "up-ch").locator("[data-node-state='ok']")).toHaveCount(3);
  // 只有入口节点做「启动 HAProxy」
  await expect(step(page, "up-proxy").locator("[data-node-state]")).toHaveCount(1);
  await expect(step(page, "up-proxy")).toContainText("node-3");
  await expect(log(page)).toContainText("[node-1] [check] 在 10.0.0.11 上执行");
  // 填了内网地址的节点，脚本拿到的是那个地址；密码在输出里是打码的
  await expect(log(page)).toContainText("[node-3] [up-proxy] 在 172.16.0.13 上执行");
  await expect(log(page)).toContainText("管理员密码 ******");
  await expect(log(page)).not.toContainText("My-Pass-123");
  await page.screenshot({ path: "e2e/shots/20-deploy-run.png" });

  // 点一台服务器只看它的输出
  await step(page, "check").getByRole("button", { name: "node-2" }).click();
  await expect(log(page)).not.toContainText("[node-1]");
  await expect(log(page)).toContainText("[node-2] [up-ch]");
  await step(page, "check").getByRole("button", { name: "node-2" }).click();
  await expect(log(page)).toContainText("[node-1]");

  // 复制密码：值由后端直接放进剪贴板，界面上不出现
  // 密码那一行放的是别的服务连它用得上的那几个，写明是哪个入口、哪个账号（原来是按清单把所有密码排成一行，最常用的夹在中间）
  const secrets = detail.locator("[data-deploy-secrets]");
  await expect(secrets.locator("[data-secret]")).toHaveText(["HTTP 接口（账号 app）", "网页查询界面（账号 default）"]);
  await secrets.getByRole("button", { name: "网页查询界面（账号 default）" }).click();
  await expect(secrets.getByRole("status")).toContainText("已复制「管理员密码」，30 秒后自动清空剪贴板");
  // 「连接信息」在部署页面上就有入口（原来只能从项目的右键菜单或拓扑图里进）
  await detail.getByRole("button", { name: "连接信息", exact: true }).click();
  const info = page.getByRole("dialog", { name: "「订单集群」的连接信息" });
  // 有入口节点：主接口是入口；节点直连的 HTTP 接口（同一个业务账号的另一个接口）也直接列出来，不再折叠
  await expect(info.locator("[data-conn-primary]")).toHaveAttribute("data-conn-row", "HTTP 接口（入口）");
  await expect(info.locator("[data-conn-primary]")).toContainText("http://10.0.0.13:8123");
  await expect(info.locator("[data-conn-more]")).toHaveCount(0);
  const directHttp = info.locator('[data-conn-row="HTTP 接口"]');
  await expect(directHttp).toContainText("http://10.0.0.11:8123");
  await expect(directHttp.locator("[data-conn-badge]")).toHaveText("服务接口");
  await expect(info.locator('[data-conn-row="网页查询界面"] [data-conn-badge]')).toHaveText("管理界面");
  await info.getByText("关闭", { exact: true }).click();
  await expect(info).toBeHidden();
  // 输出按步骤分段：换了一步有一行步骤名
  await expect(log(page).locator('[data-log-step="check"]')).toHaveText("── 检查每台节点 ──");
  await expect(log(page).locator("[data-log-step]")).toHaveCount(5);
  // 「账号和密码」：服务器地址、账号、密码放在一处查（给别的服务连接用）；密码不显示明文，只能复制
  await detail.getByRole("button", { name: "账号和密码", exact: true }).click();
  const acc = page.getByRole("dialog", { name: "「订单集群」的账号和密码" });
  await expect(acc.locator("[data-account-server]")).toHaveCount(3);
  await expect(acc.locator('[data-account-server="node-3"]')).toContainText("172.16.0.13");
  await expect(acc.locator('[data-account-server="node-1"]')).toContainText("10.0.0.11");
  const group = acc.locator('[data-account-group="账号"]');
  await expect(group.locator('[data-account-item="业务账号"]')).toContainText("app");
  await expect(group.locator('[data-account-item="管理员密码"]')).toContainText("••••••••");
  await group.locator('[data-account-item="管理员密码"]').getByRole("button", { name: "复制" }).click();
  await expect(acc.getByRole("status")).toContainText("已复制「管理员密码」，30 秒后自动清空剪贴板");
  const after = await mock(page);
  expect(after.clipboard).toBe(after.deploySecrets![after.deployments![0].id].DEFAULT_PASSWORD);
  // 留空自动生成的那个也查得到（有「复制」按钮）
  await expect(group.locator('[data-account-item="业务账号密码"]').getByRole("button", { name: "复制" })).toBeVisible();
  // 明文不在页面上
  await expect(acc).not.toContainText(after.clipboard!);
  // 没有密码的那几组（基础、端口…）不在这里
  await expect(acc.locator('[data-account-group="基础"]')).toHaveCount(0);
  await acc.getByRole("button", { name: "关闭" }).click();
  expect((await mock(page)).clipboard).toBe("My-Pass-123");
  await secrets.getByRole("button", { name: "HTTP 接口（账号 app）" }).click();
  await expect.poll(async () => (await mock(page)).clipboard).toMatch(/^gen-APP_PASSWORD-/);
  await expect(page.locator("body")).not.toContainText("My-Pass-123");

  const runs = (await mock(page)).deployRuns!;
  expect(runs).toHaveLength(1);
  expect(runs[0]).toMatchObject({ command: "install", force: false, confirmed: false, params: {} });

  // 关掉部署工作区回到连接；再打开时选中的部署和上次的执行记录都还在
  await closeDeploy(page);
  await expect(ws).toHaveCount(0);
  // 部署服务器只在部署页面里，不进连接树
  await expect(page.locator("[data-workspace-switch]")).toBeVisible();
  await expect(page.locator('[role="treeitem"]').filter({ hasText: "node-1" })).toHaveCount(0);
  await openDeploy(page);
  await expect(ws.locator("[data-workspace-switch]").getByRole("button", { name: "部署", exact: true })).toHaveAttribute("aria-pressed", "true");
  // 被盖住的连接树不接收键盘和鼠标
  await expect(page.getByRole("treeitem", { name: /node-1/ })).toHaveCount(0);
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
});

test("部署：危险命令先确认、检查没过一台都不动、跳过检查、带参数的命令", async ({ page }) => {
  await newSshConn(page, "n1", "10.0.0.1");
  await newSshConn(page, "n2", "sick.local");
  await openDeploy(page);
  await createDeployment(page, "订单集群", [
    { conn: "n1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } },
    { conn: "n2", roles: ["数据节点"], fields: { 分片号: "1", 副本号: "2" } },
  ]);
  const detail = page.locator('[data-deployment="订单集群"]');
  const confirm = page.getByRole("dialog", { name: "滚动重启", exact: true });

  // 没确认：什么都不做
  await expect(detail.getByRole("button", { name: "副本再均衡" })).toBeVisible(); // 多机集群下有这条命令
  await detail.getByRole("button", { name: "滚动重启" }).click();
  // 写明要动的是哪几台（原来只有「2 台节点」，点「继续」之前没法核对）
  await expect(confirm).toContainText("订单集群（2 台服务器：n1（root@10.0.0.1）、n2（root@sick.local））");
  await expectOnTop(confirm);
  await expect(confirm).toContainText("会逐台重启 Keeper 和 ClickHouse");
  await confirm.getByRole("button", { name: "取消" }).click();
  await expect(runPanel(page)).toHaveCount(0);
  await expect(detail.getByText("点上面的命令开始")).toBeVisible();

  // 确认后执行：开始前的检查发现 n2 不健康，一台都不动，并说清楚是哪台、为什么
  await detail.getByRole("button", { name: "滚动重启" }).click();
  await confirm.getByRole("button", { name: "继续" }).click();
  await expect(confirm).toBeHidden();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await expect(runPanel(page).locator("[data-run-error]")).toContainText("一台都没有动：n2（不健康：复制延迟 99 秒）");
  await expect(step(page, "restart-keeper")).toHaveAttribute("data-step-ok", "true");
  await expect(step(page, "restart-ch")).toHaveAttribute("data-step-ok", "false");
  await expect(step(page, "restart-ch").locator("[data-node-state='ok']")).toHaveCount(0);

  // 勾「跳过开始前的检查」再来
  await detail.getByRole("button", { name: "滚动重启" }).click();
  await confirm.getByLabel("跳过开始前的检查（有节点不健康也继续，风险自负）").check();
  await confirm.getByRole("button", { name: "继续" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(step(page, "restart-ch").locator("[data-node-state='ok']")).toHaveCount(2);
  let runs = (await mock(page)).deployRuns!;
  expect(runs.map((r) => [r.command, r.confirmed, r.force])).toEqual([
    ["restart", false, false],
    ["restart", false, false],
    ["restart", true, false],
    ["restart", false, false],
    ["restart", true, true],
  ]);
  // 这套部署没有入口节点：「安装」里「启动 HAProxy」那一步其实没做事——不打绿勾（灰色横线 + 说明），和真做了的分得开
  await detail.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(step(page, "up-proxy")).toHaveAttribute("data-step-skipped", "");
  await expect(step(page, "up-proxy").getByLabel("没有做（这次用不到）")).toBeVisible();
  await expect(step(page, "up-proxy")).toContainText("没有需要做的节点");
  await expect(step(page, "up-ch")).not.toHaveAttribute("data-step-skipped");
  await expect(step(page, "up-ch").getByLabel("完成")).toBeVisible();
  // 危险的命令是红字红边框，不是一排实心红
  await expect(detail.getByRole("button", { name: "滚动重启" })).toHaveClass(/text-danger/);
  await expect(detail.getByRole("button", { name: "滚动重启" })).not.toHaveClass(/(^| )bg-danger( |$)/);
  // 上一次勾的「跳过检查」不会带到下一次
  await detail.getByRole("button", { name: "滚动重启" }).click();
  await expect(confirm.getByLabel("跳过开始前的检查（有节点不健康也继续，风险自负）")).not.toBeChecked();
  await confirm.getByRole("button", { name: "取消" }).click();
  // 取消确认不影响上一次执行的记录
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");

  // 生产环境：确认框里醒目标出
  await detail.getByRole("button", { name: "编辑部署" }).click();
  const edit = page.getByRole("dialog", { name: "编辑部署「订单集群」" });
  await edit.getByLabel("生产环境（危险操作的确认框里会醒目标出）").check();
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await expect(detail.getByText("生产", { exact: true })).toBeVisible();
  await detail.getByRole("button", { name: "滚动重启" }).click();
  await expect(confirm).toContainText("【生产环境】订单集群（2 台服务器：n1（root@10.0.0.1）、n2（root@sick.local））");
  await confirm.getByRole("button", { name: "取消" }).click();
  // 生产环境上的「安装」不是危险命令，也先问一句（一点就跑几十步，手滑点到要有个拦的）；取消就什么都不做
  const before = (await mock(page)).deployRuns!.length;
  await detail.getByRole("button", { name: "安装" }).click();
  const confirmInstall = page.getByRole("dialog", { name: "安装", exact: true });
  await expect(confirmInstall).toContainText("【生产环境】订单集群（2 台服务器：n1（root@10.0.0.1）、n2（root@sick.local））");
  await expect(confirmInstall).toContainText("这套部署标着「生产环境」。确认执行「安装」？");
  await confirmInstall.getByRole("button", { name: "取消" }).click();
  await expect(confirmInstall).toBeHidden();
  expect((await mock(page)).deployRuns!.slice(before).map((r) => [r.command, r.confirmed])).toEqual([["install", false]]);
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(runPanel(page)).toContainText("安装");

  // 带参数的危险命令：先填参数（必填的没填不能执行），再确认
  await detail.getByRole("button", { name: "滚动升级 ClickHouse" }).click();
  const ask = page.getByRole("dialog", { name: "滚动升级 ClickHouse" });
  await expect(ask.getByRole("button", { name: "执行" })).toBeDisabled();
  // 格式不对：还没开始就被拒绝——框留着、原因在框里、填的东西都还在；
  // 上一次执行的结果和输出原样留着（原来框先关掉，右边多出一次「失败：参数无效」，重新点开要全部重填）
  await ask.getByLabel("新镜像").fill("bad image!");
  await ask.getByRole("button", { name: "执行" }).click();
  await expect(ask.getByRole("alert")).toContainText("「新镜像」格式不对");
  await expect(ask.getByLabel("新镜像")).toHaveValue("bad image!");
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(runPanel(page)).toContainText("安装");
  await expect(page.locator("[data-run-error]")).toHaveCount(0);
  await ask.getByLabel("新镜像").fill("clickhouse/clickhouse-server:25.9");
  await ask.getByRole("button", { name: "执行" }).click();
  // 要确认的：确认框叠在上面，写明这次填了什么（下面那个填好的框被它盖着，按角色找只找得到上面这个）
  const confirmUp = page.getByRole("dialog", { name: "滚动升级 ClickHouse" });
  await expect(confirmUp).toContainText("会按新镜像逐台重建 ClickHouse 容器");
  await expect(confirmUp.locator("[data-confirm-values]")).toContainText("新镜像：clickhouse/clickhouse-server:25.9");
  await expectOnTop(confirmUp);
  // 在确认框里点「取消」：回到填好的框，不用重填
  await confirmUp.getByRole("button", { name: "取消" }).click();
  await expect(page.locator("[data-confirm-values]")).toHaveCount(0);
  await expect(ask.getByLabel("新镜像")).toHaveValue("clickhouse/clickhouse-server:25.9");
  await ask.getByRole("button", { name: "执行" }).click();
  await confirmUp.getByLabel("跳过开始前的检查（有节点不健康也继续，风险自负）").check();
  await confirmUp.getByRole("button", { name: "继续" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  // 真的开始执行了：确认框和下面的命令框一起关
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(log(page)).toContainText("镜像改为 clickhouse/clickhouse-server:25.9");

  // 带参数的普通命令：填完直接执行，不再确认
  await detail.getByRole("button", { name: "冒烟测试" }).click();
  const smoke = page.getByRole("dialog", { name: "冒烟测试" });
  await smoke.getByLabel("测试完不清理").check();
  await smoke.getByRole("button", { name: "执行" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(runPanel(page)).toContainText("冒烟测试");
  runs = (await mock(page)).deployRuns!;
  expect(runs.at(-1)).toMatchObject({ command: "smoke", confirmed: false, params: { SMOKE_KEEP: "true" } });
  expect(runs.at(-2)).toMatchObject({ command: "upgrade-ch", confirmed: true, force: true, params: { IMAGE: "clickhouse/clickhouse-server:25.9" } });
});

test("部署：执行中可以取消、连不上节点时什么都不做、删除只删记录", async ({ page }) => {
  await newSshConn(page, "ok-1", "10.0.0.1");
  await newSshConn(page, "slow-1", "slow.local");
  await newSshConn(page, "down-1", "down.local");
  await openDeploy(page);
  const one = (conn: string): NodePlan[] => [{ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "慢集群", one("slow-1"));
  await createDeployment(page, "坏集群", [...one("ok-1"), { conn: "down-1", roles: ["数据节点"], fields: { 分片号: "1", 副本号: "2" } }]);

  // 连不上：停在「连接节点」，后面的步骤一个都没有开始
  const bad = page.locator('[data-deployment="坏集群"]');
  await bad.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await expect(runPanel(page).locator("[data-run-error]")).toContainText("连不上 down-1：连接被拒绝");
  await expect(runPanel(page).locator("[data-run-error]")).toContainText("还没有在任何节点上执行操作");
  await expect(step(page, "connect")).toHaveAttribute("data-step-ok", "false");
  await expect(step(page, "connect").locator("[data-node-state='ok']")).toHaveCount(1);
  await expect(step(page, "connect").locator("[data-node-state='failed']")).toHaveCount(1);
  await expect(page.locator("[data-step]")).toHaveCount(1);

  // 执行中：列表里有转圈，不能编辑 / 删除 / 再点命令；取消后如实显示
  await page.getByRole("option", { name: /慢集群/ }).click();
  const slow = page.locator('[data-deployment="慢集群"]');
  await slow.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "running");
  await expect(step(page, "check")).toHaveAttribute("data-step-ok", "running");
  await expect(page.getByRole("option", { name: /慢集群/ }).getByLabel("正在执行")).toBeVisible();
  await expect(slow.getByRole("button", { name: "编辑部署" })).toBeDisabled();
  await expect(slow.getByRole("button", { name: "删除部署" })).toBeDisabled();
  await expect(slow.getByRole("button", { name: "状态" })).toBeDisabled();
  // 切到别的部署再切回来，进度还在
  await page.getByRole("option", { name: /坏集群/ }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await page.getByRole("option", { name: /慢集群/ }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "running");
  await runPanel(page).getByRole("button", { name: "取消" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "cancelled");
  await expect(runPanel(page).getByRole("status")).toContainText("已取消（已经做完的步骤不会撤销）");
  await expect(page.getByRole("option", { name: /慢集群/ }).getByLabel("正在执行")).toHaveCount(0);
  await expect(slow.getByRole("button", { name: "编辑部署" })).toBeEnabled();

  // 同一个项目里重名：不报错，自动加编号
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  await dlg.getByLabel("部署名称").fill("慢集群");
  await fillNodes(dlg, one("ok-1"));
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await expect(page.getByRole("option", { name: /慢集群 2/ })).toBeVisible();
  await page.getByRole("option", { name: /慢集群 2/ }).click();
  await page.locator('[data-deployment="慢集群 2"]').getByRole("button", { name: "删除部署" }).click();
  await page.getByRole("dialog", { name: "删除部署" }).getByRole("button", { name: "删除", exact: true }).click();
  await page.getByRole("option", { name: /慢集群/ }).click();

  // 删除：说明只删记录，不动服务器
  await slow.getByRole("button", { name: "删除部署" }).click();
  const del = page.getByRole("dialog", { name: "删除部署" });
  await expect(del).toContainText("服务器上已经部署的东西不会动");
  await del.getByRole("button", { name: "删除", exact: true }).click();
  await expect(del).toBeHidden();
  await expect(page.getByRole("option", { name: /慢集群/ })).toHaveCount(0);
  await expect(page.getByRole("option", { name: /坏集群/ })).toBeVisible();
  expect((await mock(page)).deployments!.map((d) => d.name)).toEqual(["坏集群"]);
});

test("部署：跟着备份走——导出带部署和密码，删掉后恢复回来；重名的不覆盖本机的", async ({ page }) => {
  await newSshConn(page, "node-1", "10.0.0.11");
  await openDeploy(page);
  const one: NodePlan[] = [{ conn: "node-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "订单集群", one);
  const before = (await mock(page)) as unknown as { deploySecrets: Record<string, Record<string, string>> };
  const savedPw = Object.values(before.deploySecrets)[0].DEFAULT_PASSWORD;
  expect(savedPw).toBeTruthy();
  await closeDeploy(page);

  // 导出：摘要里有部署，凭据数算上了部署的密码
  await page.getByRole("button", { name: "设置" }).click();
  const settings = page.getByRole("dialog", { name: "设置" });
  await expect(settings).toContainText("部署（连同它们的密码）");
  await settings.getByRole("button", { name: "导出备份…" }).click();
  let dlg = page.getByRole("dialog", { name: "导出备份" });
  await dlg.getByRole("radio", { name: /用口令加密/ }).check();
  await dlg.locator('input[type="password"]').nth(0).fill("secret-1");
  await dlg.locator('input[type="password"]').nth(1).fill("secret-1");
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText(/已导出 1 个连接、0 个分组、1 个部署、0 条查询收藏、0 个命令片段、2 项凭据/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();
  await settings.getByRole("button", { name: "完成" }).click();

  // 把部署删掉，再建一个同名但不是同一个的
  await openDeploy(page);
  await page.locator('[data-deployment="订单集群"]').getByRole("button", { name: "删除部署" }).click();
  await page.getByRole("dialog", { name: "删除部署" }).getByRole("button", { name: "删除", exact: true }).click();
  await expect(page.getByRole("option", { name: /订单集群/ })).toHaveCount(0);
  await createDeployment(page, "订单集群", one);
  await closeDeploy(page);

  // 恢复：备份里的那个回来了，名字后面加了「（来自备份）」，本机新建的那个不动
  await page.getByRole("button", { name: "设置" }).click();
  await settings.getByRole("button", { name: "从备份恢复…" }).click();
  dlg = page.getByRole("dialog", { name: "从备份恢复" });
  await dlg.getByRole("button", { name: "浏览…" }).click();
  await dlg.locator('input[type="password"]').fill("secret-1");
  await dlg.getByRole("button", { name: "校验" }).click();
  await expect(dlg.getByText(/1 个连接、0 个分组、1 个部署、0 条查询收藏、0 个命令片段、2 项凭据/)).toBeVisible();
  await dlg.getByRole("button", { name: "恢复" }).click();
  await expect(dlg.getByText(/新增 0 个连接、0 个分组、1 个部署/)).toBeVisible();
  await expect(dlg.getByText(/跳过 1 个已存在的/)).toBeVisible();
  await expect(dlg.locator("[data-renamed]")).toContainText("「订单集群（来自备份）」");
  await dlg.getByRole("button", { name: "完成" }).click();
  await settings.getByRole("button", { name: "完成" }).click();

  // 不用刷新页面，部署列表里就有两个；恢复回来的那个带着原来的密码
  await openDeploy(page);
  await expect(page.getByRole("option", { name: /订单集群/ })).toHaveCount(2);
  await page.getByRole("option", { name: /订单集群（来自备份）/ }).click();
  await expect(page.locator('[data-deployment="订单集群（来自备份）"]')).toBeVisible();
  const after = (await mock(page)) as unknown as { deployments: { id: string; name: string }[]; deploySecrets: Record<string, Record<string, string>> };
  const restored = after.deployments.find((d) => d.name === "订单集群（来自备份）")!;
  expect(after.deploySecrets[restored.id].DEFAULT_PASSWORD).toBe(savedPw);
  const mine = after.deployments.find((d) => d.name === "订单集群")!;
  expect(after.deploySecrets[mine.id].DEFAULT_PASSWORD).not.toBe(savedPw);
});

test("部署：执行记录——以前的执行能回头看（步骤、输出、失败原因），删除部署时一起删", async ({ page }) => {
  await newSshConn(page, "ok-1", "10.0.0.1");
  await newSshConn(page, "down-1", "down.local");
  await openDeploy(page);
  const one = (conn: string): NodePlan[] => [{ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "好集群", one("ok-1"));
  const good = page.locator('[data-deployment="好集群"]');
  const historyDlg = page.getByRole("dialog", { name: "执行记录「好集群」" });

  // 还没执行过
  await good.getByRole("button", { name: "执行记录" }).click();
  await expectOnTop(historyDlg);
  await expect(historyDlg).toContainText("还没有执行记录");
  await expect(historyDlg).toContainText("已去掉密码");
  await historyDlg.getByRole("button", { name: "关闭" }).first().click();

  // 执行两条命令：安装、状态
  await good.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  const installSteps = await page.locator("[data-step]").count();
  expect(installSteps).toBeGreaterThan(3);
  await good.getByRole("button", { name: "状态", exact: true }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(runPanel(page)).toContainText("状态");
  // 刚执行完的这一次不是「以前的记录」
  await expect(page.locator("[data-run-past]")).toHaveCount(0);

  // 记录里两条都在，新的在前；点「安装」那条，当时的步骤和输出回到右边
  await good.getByRole("button", { name: "执行记录" }).click();
  const rows = historyDlg.locator("[data-run-record]");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0)).toContainText("状态");
  await expect(rows.nth(1)).toContainText("安装");
  await expect(rows.nth(1)).toContainText("完成");
  await page.screenshot({ path: "e2e/shots/21-deploy-history.png" });
  await rows.nth(1).click();
  await expect(historyDlg).toBeHidden();
  await expect(page.locator("[data-run-past]")).toContainText("以前的记录");
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(page.locator("[data-step]")).toHaveCount(installSteps);
  await expect(step(page, "connect")).toHaveAttribute("data-step-ok", "true");
  await expect(log(page)).toContainText("[render] 在 10.0.0.1 上执行");
  await expect(log(page)).toContainText("管理员密码 ******");
  // 能找到完整的记录文件
  await page.locator("[data-run-past]").getByRole("button", { name: "记录文件" }).click();
  await expect.poll(async () => ((await mock(page)) as unknown as { revealed?: string }).revealed ?? "").toMatch(/deploy-runs\/.+\.jsonl$/);
  // 看着以前的记录也能直接再点命令：换成新的这一次
  await good.getByRole("button", { name: "状态", exact: true }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(page.locator("[data-run-past]")).toHaveCount(0);

  // 失败的执行：记录里有原因，点开后停在哪一步、哪台失败都在
  await createDeployment(page, "坏集群", [...one("ok-1"), { conn: "down-1", roles: ["数据节点"], fields: { 分片号: "1", 副本号: "2" } }]);
  const bad = page.locator('[data-deployment="坏集群"]');
  await bad.getByRole("button", { name: "安装" }).click();
  // 它和「好集群」共用 ok-1、端口也一样：安装前先提醒撞了，这里坚持继续
  const clash = page.getByRole("alertdialog").or(page.getByRole("dialog", { name: "安装" }));
  await expect(clash).toContainText("部署「好集群」");
  await clash.getByRole("button", { name: "继续" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await bad.getByRole("button", { name: "状态", exact: true }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await bad.getByRole("button", { name: "执行记录" }).click();
  const badDlg = page.getByRole("dialog", { name: "执行记录「坏集群」" });
  await expect(badDlg.locator('[data-run-record="failed"]')).toHaveCount(2);
  await expect(badDlg.locator("[data-run-record]").nth(1)).toContainText("连不上 down-1");
  await badDlg.locator("[data-run-record]").nth(1).click();
  await expect(runPanel(page).locator("[data-run-error]")).toContainText("还没有在任何节点上执行操作");
  await expect(step(page, "connect").locator("[data-node-state='failed']")).toHaveCount(1);
  await expect(page.locator("[data-run-past]")).toBeVisible();

  // 删除部署：它的记录一起删（另一个部署的不受影响）
  await bad.getByRole("button", { name: "删除部署" }).click();
  await page.getByRole("dialog", { name: "删除部署" }).getByRole("button", { name: "删除", exact: true }).click();
  await expect(page.getByRole("option", { name: /坏集群/ })).toHaveCount(0);
  const left = (await mock(page)) as unknown as { deployHistory: Record<string, unknown[]> };
  expect(Object.values(left.deployHistory).map((l) => l.length)).toEqual([3]);
});

test("部署：重新打开后，最近一次执行的记录自动放回来；中断的执行如实标出", async ({ page }) => {
  await newSshConn(page, "ok-1", "10.0.0.1");
  await openDeploy(page);
  await createDeployment(page, "订单集群", [{ conn: "ok-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  const detail = page.locator('[data-deployment="订单集群"]');
  await expect(detail).toContainText("点上面的命令开始");

  // 模拟「上次打开 Qimen 时执行过、执行到一半程序退出了」：配置库里有一条没有结果的记录，界面上没有任何执行
  await page.evaluate(() => {
    const m = (window as unknown as { __QIMEN_MOCK__: { deployments: { id: string; nodes: { connId: string }[] }[]; deployHistory?: Record<string, unknown[]> } }).__QIMEN_MOCK__;
    const d = m.deployments[0];
    const node = d.nodes[0].connId;
    m.deployHistory = {
      [d.id]: [
        {
          summary: { runId: "old-run-1", command: "install", label: "安装", deployment: "订单集群", status: "interrupted", error: null, startedAt: Date.now() - 3600_000, endedAt: null, nodes: [{ id: node, name: "ok-1", host: "10.0.0.1" }], path: "/x/deploy-runs/d/1-old-run-1.jsonl" },
          events: [
            { type: "stepStart", step: "connect", label: "连接节点", nodes: [node] },
            { type: "node", step: "connect", node, state: "ok", message: null },
            { type: "stepEnd", step: "connect", ok: true, message: null },
            { type: "stepStart", step: "pull", label: "拉取镜像", nodes: [node] },
            { type: "node", step: "pull", node, state: "running", message: null },
            { type: "line", step: "pull", node, stream: "out", text: "拉到一半 …" },
          ],
          dropped: 37,
          capped: true,
        },
      ],
    };
  });
  // 切到别处再切回来（相当于重新打开这个部署）
  await closeDeploy(page);
  await openDeploy(page);
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "interrupted");
  await expect(runPanel(page).getByRole("status")).toContainText("中断：执行到一半 Qimen 退出了，结果未知");
  await expect(page.locator("[data-run-past]")).toBeVisible();
  // 没做完的那一步不再转圈，标成没做完
  await expect(step(page, "connect")).toHaveAttribute("data-step-ok", "true");
  await expect(step(page, "pull")).toHaveAttribute("data-step-ok", "false");
  await expect(log(page)).toContainText("拉到一半 …");
  await expect(detail).toContainText("更早的 37 行已省略");
  await expect(detail).toContainText("输出太多，后面的当时没有记");
  // 命令按钮照常能点（中断的记录不占着「正在执行」）
  await expect(detail.getByRole("button", { name: "安装" })).toBeEnabled();
  await detail.getByRole("button", { name: "执行记录" }).click();
  await expect(page.locator('[data-run-record="interrupted"]')).toContainText("中断（结果未知）");
});

test("部署方式：单节点只挑一台服务器，角色自动安排、固定的参数不用填；建好后不能改方式", async ({ page }) => {
  await newSshConn(page, "solo-1", "10.0.0.31");
  await newSshConn(page, "solo-2", "10.0.0.32");
  await openDeploy(page);
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  let dlg = page.getByRole("dialog", { name: "新建部署" });
  await dlg.getByLabel("部署名称").fill("开发用 ClickHouse");

  // 默认是多机集群：有服务器与角色的表、有 VIP 参数
  const modes = dlg.getByRole("radiogroup", { name: "部署方式" });
  await expect(modes.getByRole("radio", { name: "多机集群" })).toHaveAttribute("aria-checked", "true");
  await expect(dlg.locator("[data-deploy-nodes]")).toBeVisible();
  await expect(dlg.getByLabel("VIP 地址")).toBeVisible();
  await dlg.getByRole("button", { name: "添加服务器" }).click();
  await dlg.getByRole("button", { name: "添加服务器" }).click();
  await expect(dlg.locator("tr[data-node]")).toHaveCount(2);

  // 换成单节点：表没了，只剩「装在哪台」；先前加的服务器留下第一台；角色写明是自动安排的；固定的参数从表单里消失
  await modes.getByRole("radio", { name: "单节点" }).click();
  await expect(dlg.locator("[data-deploy-nodes]")).toHaveCount(0);
  await expect(dlg.getByRole("button", { name: "添加服务器" })).toHaveCount(0);
  const single = dlg.locator("[data-deploy-single]");
  await expect(single.locator("select")).toHaveValue(/.+/);
  await expect(single.locator("select option:checked")).toHaveText("solo-1（10.0.0.31）");
  await expect(dlg.locator("[data-preset-roles]")).toContainText("这台服务器上会装：数据节点、协调节点");
  await expect(dlg.locator("[data-fixed-params]")).toContainText("VIP 地址");
  await expect(dlg.getByLabel("VIP 地址")).toHaveCount(0);
  await expect(dlg).toContainText("没有副本；适合开发、测试");
  await page.screenshot({ path: "e2e/shots/22-deploy-single.png" });
  // 换一台、填内网地址
  await single.locator("select").selectOption({ label: "solo-2（10.0.0.32）" });
  await dlg.getByLabel("内网地址").fill("172.16.0.32");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  // 存下来的：一台服务器，角色和字段是包里预设的，固定的参数没有存；详情里标着「单节点」，直接就能装
  const saved = ((await mock(page)).deployments as unknown as { name: string; layout: string; params: Record<string, string>; nodes: { address: string | null; roles: string[]; fields: Record<string, string> }[] }[]).find((d) => d.name === "开发用 ClickHouse")!;
  expect(saved.layout).toBe("single");
  expect(saved.nodes).toHaveLength(1);
  expect(saved.nodes[0]).toMatchObject({ address: "172.16.0.32", roles: ["ch", "keeper"], fields: { shard: "1", replica: "1", "keeper-id": "1" } });
  expect(Object.keys(saved.params)).not.toContain("VIP");
  const detail = page.locator('[data-deployment="开发用 ClickHouse"]');
  // 标题里写的是哪台服务器，不是「1 台服务器」
  await expect(detail.locator("header")).toContainText("单节点 · solo-2");
  await expect(detail.locator("[data-deploy-problems]")).toHaveCount(0);
  // 命令写了「只在某几种部署方式下有」的：单节点下不出现（别的命令照常在）
  await expect(detail.getByRole("button", { name: "状态", exact: true })).toBeVisible();
  await expect(detail.getByRole("button", { name: "副本再均衡" })).toHaveCount(0);
  await detail.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(log(page)).toContainText("在 172.16.0.32 上执行");

  // 编辑：部署方式定死了，别的方式点不了；服务器还能换
  await detail.getByRole("button", { name: "编辑部署" }).click();
  dlg = page.getByRole("dialog", { name: "编辑部署「开发用 ClickHouse」" });
  await expect(dlg.getByRole("radio", { name: "单节点" })).toHaveAttribute("aria-checked", "true");
  await expect(dlg.getByRole("radio", { name: "多机集群" })).toBeDisabled();
  await expect(dlg).toContainText("已有的部署不能改部署方式");
  await expect(dlg.locator("[data-deploy-single] select option:checked")).toHaveText("solo-2（10.0.0.32）");
  await expect(dlg.getByLabel("内网地址")).toHaveValue("172.16.0.32");
  await dlg.getByRole("button", { name: "取消" }).click();

  // 单节点还没挑服务器也能先存；这时命令点不了，原因写在上面
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  dlg = page.getByRole("dialog", { name: "新建部署" });
  await dlg.getByLabel("部署名称").fill("还没挑机器");
  await dlg.getByRole("radio", { name: "单节点" }).click();
  await expect(dlg.getByLabel("内网地址")).toBeDisabled();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  const draft = page.locator('[data-deployment="还没挑机器"]');
  await expect(draft.locator("[data-deploy-problems]")).toContainText("还没有选节点");
  await expect(draft.getByRole("button", { name: "安装" })).toBeDisabled();
});

test("部署方式：单机集群——一台服务器上起多个节点，各有内部地址；内部网段只在这种方式下出现", async ({ page }) => {
  await newSshConn(page, "box-1", "10.0.0.41");
  await openDeploy(page);
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  await dlg.getByLabel("部署名称").fill("测试用 ClickHouse 集群");
  // 多机集群、单节点下没有「内部网段」这个参数
  await expect(dlg.getByLabel("内部网段")).toHaveCount(0);
  await dlg.getByRole("radio", { name: "单节点" }).click();
  await expect(dlg.getByLabel("内部网段")).toHaveCount(0);
  await dlg.getByRole("radio", { name: "单机集群" }).click();
  await expect(dlg.getByLabel("内部网段")).toHaveValue("172.30.71");
  await expect(dlg).toContainText("对外只开入口的端口");
  // 只挑一台服务器；上面会起哪几个节点写得明明白白
  await expect(dlg.locator("[data-deploy-nodes]")).toHaveCount(0);
  const roles = dlg.locator("[data-preset-roles]");
  await expect(roles).toContainText("这台服务器上会起 4 个节点");
  await expect(roles).toContainText("节点 1：数据节点、协调节点");
  await expect(roles).toContainText("节点 3：协调节点");
  await expect(roles).toContainText("节点 4：入口节点");
  await dlg.locator("[data-deploy-single] select").selectOption({ label: "box-1（10.0.0.41）" });
  await dlg.getByLabel("内部网段").fill("172.31.5");
  await page.screenshot({ path: "e2e/shots/23-deploy-local.png" });
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  const saved = ((await mock(page)).deployments as unknown as { name: string; layout: string; params: Record<string, string>; nodes: { roles: string[] }[] }[]).find((d) => d.name === "测试用 ClickHouse 集群")!;
  expect(saved.layout).toBe("local");
  expect(saved.nodes).toHaveLength(1);
  expect(saved.params.LOCAL_SUBNET).toBe("172.31.5");

  // 安装：四个节点都在这一台服务器上，名字带序号；输出里是各自的内部地址
  const detail = page.locator('[data-deployment="测试用 ClickHouse 集群"]');
  await expect(detail.locator("header")).toContainText("单机集群 · box-1");
  await expect(detail.locator("[data-deploy-problems]")).toHaveCount(0);
  await detail.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  const chips = step(page, "connect").locator("[data-node-state='ok']");
  await expect(chips).toHaveCount(4);
  await expect(chips.nth(0)).toHaveText("box-1 #1");
  await expect(chips.nth(3)).toHaveText("box-1 #4");
  // 入口那一步只在第 4 个节点上做
  await expect(step(page, "up-proxy").locator("[data-node-state='ok']")).toHaveText("box-1 #4");
  await expect(log(page)).toContainText("[box-1 #2] [up-ch] 在 172.31.5.12 上执行");
  await expect(log(page)).toContainText("[box-1 #4] [up-proxy] 在 172.31.5.14 上执行");
  // 输出可以按节点筛（不是按服务器）：只看第 2 个节点
  await chips.nth(1).click();
  await expect(log(page)).toContainText("[box-1 #2]");
  await expect(log(page)).not.toContainText("[box-1 #4]");
  await expect(detail.locator("select").last().locator("option")).toHaveText(["全部服务器", "box-1 #1", "box-1 #2", "box-1 #3", "box-1 #4"]);
  // 执行记录里也是带序号的名字
  await detail.getByRole("button", { name: "执行记录" }).click();
  await expect(page.locator("[data-run-record]").first()).toContainText("4 台");
});

test("部署：和同一台服务器上别的部署撞了——详情里提醒，安装前要确认；错开之后提醒消失", async ({ page }) => {
  await newSshConn(page, "shared-1", "10.0.0.51");
  await newSshConn(page, "other-1", "10.0.0.52");
  await openDeploy(page);
  const one = (conn: string): NodePlan[] => [{ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "甲集群", one("shared-1"));
  const a = page.locator('[data-deployment="甲集群"]');
  // 只有一套：没有提醒，安装不用确认
  await expect(a.locator("[data-deploy-conflicts]")).toHaveCount(0);
  await a.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");

  // 第二套装在同一台服务器上、端口一样
  await createDeployment(page, "乙集群", one("shared-1"));
  const b = page.locator('[data-deployment="乙集群"]');
  const warn = b.locator("[data-deploy-conflicts]");
  await expect(warn).toContainText("和别的部署撞了");
  await expect(warn).toContainText("服务器 shared-1 上：这里的「HTTP 端口」（端口 8123），和部署「甲集群」的「HTTP 端口」（端口 8123）撞了");
  await page.screenshot({ path: "e2e/shots/24-deploy-conflicts.png" });
  // 不拦着看状态这类命令；安装要先确认，确认框里说清楚撞在哪
  await b.getByRole("button", { name: "状态", exact: true }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await b.getByRole("button", { name: "安装" }).click();
  const confirm = page.getByRole("alertdialog").or(page.getByRole("dialog", { name: "安装" }));
  await expect(confirm).toContainText("和 Qimen 里别的部署撞了");
  await expect(confirm).toContainText("部署「甲集群」的「HTTP 端口」（端口 8123）撞了");
  await expect(confirm).toContainText("建议先取消");
  await confirm.getByRole("button", { name: "取消" }).click();
  // 取消了就什么都没做：最近一次执行还是刚才的「状态」
  await expect(runPanel(page)).toContainText("状态");
  let runs = (await mock(page)).deployRuns!;
  expect(runs.filter((r) => r.command === "install" && r.confirmed).length).toBe(0);
  // 坚持要装：确认后照常执行
  await b.getByRole("button", { name: "安装" }).click();
  await confirm.getByRole("button", { name: "继续" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  runs = (await mock(page)).deployRuns!;
  expect(runs.at(-1)).toMatchObject({ command: "install", confirmed: true });
  // 对方那一边也看得到提醒
  await page.getByRole("option", { name: /甲集群/ }).click();
  await expect(a.locator("[data-deploy-conflicts]")).toContainText("部署「乙集群」");

  // 把乙的端口错开：两边的提醒都没了，安装也不用再确认
  await page.getByRole("option", { name: /乙集群/ }).click();
  await b.getByRole("button", { name: "编辑部署" }).click();
  const dlg = page.getByRole("dialog", { name: "编辑部署「乙集群」" });
  await dlg.getByLabel("HTTP 端口").fill("8124");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await expect(b.locator("[data-deploy-conflicts]")).toHaveCount(0);
  await b.getByRole("button", { name: "安装" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await page.getByRole("option", { name: /甲集群/ }).click();
  await expect(a.locator("[data-deploy-conflicts]")).toHaveCount(0);

  // 装在另一台服务器上的不相干
  await createDeployment(page, "丙集群", one("other-1"));
  await expect(page.locator('[data-deployment="丙集群"]').locator("[data-deploy-conflicts]")).toHaveCount(0);
});

test("部署：登录的不是 root、sudo 要密码——问密码（说明原因），输错重问，记住后不再问，取消就什么都不做", async ({ page }) => {
  await newSshConn(page, "ws-1", "sudo.local");
  // 这条连接用普通账号登录；服务器上对的 sudo 密码是 right-pw
  await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: { connections: { username: string }[]; sudoPassword: string } }).__QIMEN_MOCK__;
    db.connections[0].username = "ops";
    db.sudoPassword = "right-pw";
  });
  await openDeploy(page);
  await createDeployment(page, "工作站", [{ conn: "ws-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  const d = page.locator('[data-deployment="工作站"]');

  // 取消：停在「连接节点」，没有开始任何步骤
  await d.getByRole("button", { name: "状态" }).click();
  const ask = page.getByRole("dialog", { name: "需要 sudo 密码" });
  await expect(ask).toContainText("ops@sudo.local 不是 root 账号");
  await expect(ask).toContainText("通常就是这个账号的登录密码");
  await expectOnTop(ask);
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "cancelled");
  await expect(page.locator("[data-step]")).toHaveCount(1);

  // 输错一次 → 再问（标题说明不对）→ 输对并勾记住 → 命令做完
  await d.getByRole("button", { name: "状态" }).click();
  await ask.getByRole("textbox").fill("wrong-pw");
  await ask.getByRole("button", { name: "确定" }).click();
  const again = page.getByRole("dialog", { name: "sudo 密码不对，请重新输入" });
  await again.getByRole("textbox").fill("right-pw");
  await again.getByRole("checkbox", { name: "Qimen 退出之前记住（只放在内存里，不保存）" }).check();
  await again.getByRole("button", { name: "确定" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(step(page, "connect")).toHaveAttribute("data-step-ok", "true");

  // 记住了：再点不问
  await d.getByRole("button", { name: "状态" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(page.getByRole("dialog")).toHaveCount(0);

  // 密码只进不出：页面上、输出里都没有它
  await expect(page.locator("body")).not.toContainText("right-pw");
});

test("部署：参数的可选值到服务器上去读——打开就列出来、选中执行；读不出来能重试、能手填", async ({ page }) => {
  await newSshConn(page, "disk-1", "10.0.0.1");
  await newSshConn(page, "down-1", "down.local");
  await openDeploy(page);
  const one = (conn: string): NodePlan[] => [{ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "有盘的", one("disk-1"));
  await createDeployment(page, "连不上的", one("down-1"));

  // 打开命令的参数框：不用先去「查看磁盘」，自己读出来放进下拉框
  await page.getByRole("option", { name: /有盘的/ }).click();
  await page.locator('[data-deployment="有盘的"]').getByRole("button", { name: "挂载数据盘" }).click();
  const dlg = page.getByRole("dialog", { name: "挂载数据盘" });
  const field = dlg.locator('[data-remote-param="DISK_DEVICE"]');
  await expect(field.getByRole("status")).toContainText("正在从服务器上读取");
  const select = field.locator("select");
  await expect(select.locator("option")).toHaveText(["请选择…", /\/dev\/sdb1.*ext4（已有文件系统/, /\/dev\/sdc.*空盘/]);
  // 没选之前不能执行（这个参数是必填的）
  await expect(dlg.getByRole("button", { name: "执行" })).toBeDisabled();
  await select.selectOption("/dev/sdc");
  await expect(dlg.getByRole("button", { name: "执行" })).toBeEnabled();
  // 别的参数照常是普通输入框
  await expect(dlg.getByLabel("挂载点")).toHaveValue("/data");
  await dlg.getByRole("button", { name: "执行" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  const sent = (await mock(page)).deployRuns!.at(-1)!;
  expect(sent).toMatchObject({ command: "mount", params: { DISK_DEVICE: "/dev/sdc", DISK_MOUNT_POINT: "/data" } });

  // 重新读取：服务器上的情况变了，列表跟着变；列表里没有的可以手填
  await page.locator('[data-deployment="有盘的"]').getByRole("button", { name: "挂载数据盘" }).click();
  await expect(select.locator("option")).toHaveCount(3);
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: { paramOptions: { value: string; label: string }[] } }).__QIMEN_MOCK__.paramOptions = [{ value: "/dev/vdb", label: "/dev/vdb　1T　xfs" }];
  });
  await dlg.getByRole("button", { name: "重新读取设备" }).click();
  await expect(select.locator("option")).toHaveText(["请选择…", /\/dev\/vdb/]);
  await dlg.getByRole("button", { name: "列表里没有？手动填写" }).click();
  await dlg.getByRole("textbox", { name: "设备" }).fill("/dev/mapper/vg-data");
  await dlg.getByRole("button", { name: "从列表里选" }).click();
  await expect(select).toBeVisible();
  // 服务器上一个可选的都没有：说明白，并给手填的框
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: { paramOptions: unknown[] } }).__QIMEN_MOCK__.paramOptions = [];
  });
  await dlg.getByRole("button", { name: "重新读取设备" }).click();
  await expect(field).toContainText("服务器上没有找到可以选的");
  await expect(dlg.getByRole("textbox", { name: "设备" })).toBeVisible();
  await dlg.getByRole("button", { name: "取消" }).click();

  // 读不出来（连不上）：说出原因，可以手填，也可以重试
  await page.getByRole("option", { name: /连不上的/ }).click();
  await page.locator('[data-deployment="连不上的"]').getByRole("button", { name: "挂载数据盘" }).click();
  await expect(field).toContainText("没能从服务器上读出来：连不上 down-1：连接被拒绝");
  await dlg.getByRole("textbox", { name: "设备" }).fill("/dev/sdz1");
  await expect(dlg.getByRole("button", { name: "执行" })).toBeEnabled();
  await dlg.getByRole("button", { name: "取消" }).click();
});

test("部署：按顺序做一遍——勾选要做的，一条一条执行；失败的不耽误后面的，取消就停下", async ({ page }) => {
  await newSshConn(page, "ok-1", "10.0.0.1");
  await newSshConn(page, "sick-1", "sick.local");
  await newSshConn(page, "slow-1", "slow.local");
  await openDeploy(page);
  const one = (conn: string): NodePlan[] => [{ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "好的", one("ok-1"));
  await createDeployment(page, "有病的", one("sick-1"));
  await createDeployment(page, "慢的", one("slow-1"));
  const plan = page.locator("[data-deploy-plan]");
  const item = (id: string) => plan.locator(`[data-plan-item="${id}"]`);
  const commands = async () => (await mock(page)).deployRuns!.map((r) => r.command);

  // 命令按组摆放：没写组的一排，「数据盘」单独一排
  await page.getByRole("option", { name: /好的/ }).click();
  const good = page.locator('[data-deployment="好的"]');
  await expect(good.locator('[data-command-group="数据盘"]').getByRole("button")).toHaveText(["挂载数据盘", "卸载数据盘"]);

  // 打开：按顺序列出来，默认勾上的是清单里写的那几条；要填参数的命令不在里面
  await good.getByRole("button", { name: "按顺序做一遍…" }).click();
  const dlg = page.getByRole("dialog", { name: "按顺序做一遍" });
  await expectOnTop(dlg);
  await expect(dlg.locator("[data-plan-option]")).toHaveCount(3);
  await expect(dlg.locator("[data-plan-option]").nth(0)).toContainText("1.");
  await expect(dlg.getByLabel("安装", { exact: true })).toBeChecked();
  await expect(dlg.getByLabel("滚动重启", { exact: true })).not.toBeChecked();
  await expect(dlg.getByLabel("状态", { exact: true })).toBeChecked();
  await expect(dlg.getByRole("button", { name: "开始（2 条）" })).toBeEnabled();
  // 勾上有风险的那一条：把后果写出来（点「开始」就算确认过）
  await dlg.getByLabel("滚动重启", { exact: true }).check();
  await expect(dlg.locator('[data-plan-option="restart"]')).toContainText("会逐台重启 Keeper 和 ClickHouse");
  await dlg.getByRole("button", { name: "全不选" }).click();
  await expect(dlg.getByRole("button", { name: "开始（0 条）" })).toBeDisabled();
  await dlg.getByRole("button", { name: "全选" }).click();
  await dlg.getByLabel("滚动重启", { exact: true }).uncheck();
  await dlg.getByRole("button", { name: "开始（2 条）" }).click();
  // 只做勾上的，按清单里的先后；都按「已确认」执行，中间不再弹确认框
  await expect(plan).toHaveAttribute("data-deploy-plan", "done");
  await expect(plan.getByRole("status")).toHaveText("做完了：2 条成功");
  expect(await commands()).toEqual(["install", "status"]);
  expect((await mock(page)).deployRuns!.every((r) => r.confirmed)).toBe(true);
  await expect(item("install")).toHaveAttribute("data-plan-state", "ok");
  await expect(item("status")).toHaveAttribute("data-plan-state", "ok");
  // 做完之后点某一条，看它那一次的输出
  await item("install").getByRole("button").click();
  await expect(step(page, "up-keeper")).toBeVisible();
  await item("status").getByRole("button").click();
  await expect(step(page, "up-keeper")).toHaveCount(0);
  await plan.getByRole("button", { name: "收起这次的结果" }).click();
  await expect(plan).toHaveCount(0);

  // 中间一条失败：记下来，接着做后面的
  await page.getByRole("option", { name: /有病的/ }).click();
  const sick = page.locator('[data-deployment="有病的"]');
  await sick.getByRole("button", { name: "按顺序做一遍…" }).click();
  await dlg.getByRole("button", { name: "全选" }).click();
  await dlg.getByRole("button", { name: "开始（3 条）" }).click();
  await expect(plan).toHaveAttribute("data-deploy-plan", "done");
  await expect(plan.getByRole("status")).toHaveText("做完了：2 条成功，1 条失败");
  await expect(item("install")).toHaveAttribute("data-plan-state", "ok");
  await expect(item("restart")).toHaveAttribute("data-plan-state", "failed");
  await expect(item("status")).toHaveAttribute("data-plan-state", "ok");
  await expect(plan.locator('[data-plan-error="restart"]')).toContainText("滚动重启：");
  await expect(plan.locator('[data-plan-error="restart"]')).toContainText("开始前的检查没有全部通过");
  expect((await commands()).slice(-3)).toEqual(["install", "restart", "status"]);

  // 取消：停在那里，后面的不做；做的过程中别的命令点不了
  await page.getByRole("option", { name: /慢的/ }).click();
  const slow = page.locator('[data-deployment="慢的"]');
  const before = (await commands()).length;
  await slow.getByRole("button", { name: "按顺序做一遍…" }).click();
  await dlg.getByRole("button", { name: "开始（2 条）" }).click();
  await expect(plan).toHaveAttribute("data-deploy-plan", "running");
  await expect(plan.getByRole("status")).toHaveText("第 1 / 2 条");
  await expect(item("install")).toHaveAttribute("data-plan-state", "running");
  await expect(slow.getByRole("button", { name: "状态", exact: true })).toBeDisabled();
  await expect(slow.getByRole("button", { name: "按顺序做一遍…" })).toBeDisabled();
  await runPanel(page).getByRole("button", { name: "取消" }).click();
  await expect(plan).toHaveAttribute("data-deploy-plan", "done");
  await expect(plan.getByRole("status")).toHaveText("做完了：0 条成功，1 条取消，1 条没有做");
  await expect(item("status")).toHaveAttribute("data-plan-state", "skipped");
  expect((await commands()).length).toBe(before + 1);
  await expect(slow.getByRole("button", { name: "状态", exact: true })).toBeEnabled();
});

test("部署：分两步的命令——做完第一步常驻一条提醒（记在本机）；做了第二步才消失；限时的倒计时，过期换一句话", async ({ page }) => {
  await newSshConn(page, "two-1", "10.0.0.1");
  await openDeploy(page);
  await createDeployment(page, "两步的", [{ conn: "two-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  const detail = page.locator('[data-deployment="两步的"]');
  const banner = detail.locator("[data-deploy-followup]");
  await page.getByRole("option", { name: /两步的/ }).click();
  await expect(banner).toHaveCount(0);

  // 不限时的：做完第一步出现提醒，说清接下来做什么，带着去做的按钮
  await detail.getByRole("button", { name: "加新端口" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(banner).toHaveAttribute("data-deploy-followup", "waiting");
  await expect(banner).toContainText("「加新端口」还有一步没做");
  await expect(banner).toContainText("改好连接端口后点「关掉旧端口」");
  await expect(banner.locator("[data-followup-left]")).toHaveCount(0);
  // 做别的命令不会让它消失
  await detail.locator("[data-deploy-commands]").getByRole("button", { name: "状态", exact: true }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(banner).toBeVisible();
  // 提醒记在本机（关掉重开 Qimen 还在：用户多半要先去改连接设置）。模拟的后端重开后不留部署，所以这里直接看存下来的东西
  const saved = () => page.evaluate(() => JSON.parse(localStorage.getItem("qimen.deploy.followUps") ?? "{}") as Record<string, { from: string; command: string }>);
  expect(Object.values(await saved())).toMatchObject([{ from: "port-add", command: "port-drop" }]);
  // 点提醒里的按钮 = 执行第二步；做成了提醒消失
  await banner.getByRole("button", { name: "关掉旧端口" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  expect((await mock(page)).deployRuns!.at(-1)!).toMatchObject({ command: "port-drop" });
  await expect(banner).toHaveCount(0);
  expect(await saved()).toEqual({});

  // 限时的：显示还剩多久；过了时限换成「来不及了」那句话，不再倒计时
  await detail.getByRole("button", { name: "换新地址" }).click();
  await expect(banner).toHaveAttribute("data-deploy-followup", "waiting");
  await expect(banner.locator("[data-followup-left]")).toContainText(/还剩 0:0\d/);
  await expect(banner).toContainText("地址已经换了，还没有确认。");
  await expect(banner).toHaveAttribute("data-deploy-followup", "expired", { timeout: 8000 });
  await expect(banner).toContainText("超过时限没有确认：服务器已经自己改回去了。");
  await expect(banner.locator("[data-followup-left]")).toHaveCount(0);
  await banner.getByRole("button", { name: "知道了" }).click();
  await expect(banner).toHaveCount(0);

  // 用户自己收起
  await detail.getByRole("button", { name: "加新端口" }).click();
  await expect(banner).toBeVisible();
  await banner.getByRole("button", { name: "不用提醒了" }).click();
  await expect(banner).toHaveCount(0);
  expect(await saved()).toEqual({});
});

test("部署：命令自己的设置——点命令时摆出来填（记住上次的），没填不让执行；编辑部署里不出现；按顺序做时也能改", async ({ page }) => {
  await newSshConn(page, "set-1", "10.0.0.1");
  await openDeploy(page);
  await createDeployment(page, "带设置的", [{ conn: "set-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  const detail = page.locator('[data-deployment="带设置的"]');
  await page.getByRole("option", { name: /带设置的/ }).click();
  const saved = async () => (await mock(page)).deployments!.find((x) => x.name === "带设置的")!.params;

  // 编辑部署的表单里没有这几项，只有一句说明
  await detail.getByRole("button", { name: "编辑部署" }).click();
  const editor = page.locator("[data-deploy-editor]");
  await expect(editor.getByLabel("集群名")).toBeVisible();
  await expect(editor.getByLabel("swap 大小")).toHaveCount(0);
  await expect(editor.getByLabel("常用工具")).toHaveCount(0);
  await expect(editor.locator("[data-per-command-note]")).toContainText("共 3 项");
  await page.getByRole("dialog").getByRole("button", { name: "取消" }).click();

  // 点命令：弹出它的设置。必须填的还空着时不能执行，并说明缺什么
  await detail.getByRole("button", { name: "配置 swap" }).click();
  const dlg = page.getByRole("dialog", { name: "配置 swap" });
  await expect(dlg.getByLabel("swap 大小")).toHaveValue("");
  await expect(dlg.getByRole("button", { name: "执行" })).toBeDisabled();
  // 不是一打开就红字报错：必须填的那一项标了星号，下面一句平常的说明
  await expect(dlg.locator("[data-settings-note]")).toHaveText("带 * 的必须填。这里填的会记住，下次点开还在。");
  await expect(dlg.locator("label", { hasText: "swap 大小 *" })).toBeVisible();
  await expect(dlg.locator(".text-danger")).toHaveCount(0);
  await dlg.getByLabel("swap 大小").fill("4G");
  await dlg.getByRole("button", { name: "执行" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  // 填的值存进了部署；这条命令没有自己的参数，所以执行时不另外带参数
  expect(await saved()).toMatchObject({ SWAP_SIZE: "4G" });
  expect((await mock(page)).deployRuns!.at(-1)!).toMatchObject({ command: "swap", params: {} });
  // 再点开：上次填的还在
  await detail.getByRole("button", { name: "配置 swap" }).click();
  await expect(dlg.getByLabel("swap 大小")).toHaveValue("4G");
  await dlg.getByRole("button", { name: "取消" }).click();

  // 带默认值的设置：点开就是默认值；清空了就是空（不悄悄换回默认值），两项都空时不能执行
  await detail.getByRole("button", { name: "配工具" }).click();
  const tools = page.getByRole("dialog", { name: "配工具" });
  await expect(tools.getByLabel("常用工具")).toHaveValue("nano htop");
  await expect(tools.getByRole("button", { name: "执行" })).toBeEnabled();
  await tools.getByLabel("常用工具").fill("");
  await expect(tools.getByRole("button", { name: "执行" })).toBeDisabled();
  await expect(tools.locator("[data-settings-note]")).toContainText("带 * 的至少填一项。");
  // 「工具组」是一组勾选框（原来是文本框，要照着说明手打英文词）；名字是空的那个旧选项不摆出来
  const groups = tools.getByRole("group", { name: "工具组" });
  await expect(groups.getByRole("checkbox")).toHaveCount(3);
  await groups.getByLabel("运维（tmux jq）").check();
  await groups.getByLabel("基础（curl wget）").check();
  await tools.getByRole("button", { name: "执行" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  // 存下来的是勾中的几个值，用空格隔开，照清单里的先后排（节点脚本拿到的还是原来那种写法）
  expect(await saved()).toMatchObject({ SWAP_SIZE: "4G", TOOL_GROUPS: "basic ops", TOOLS: "" });
  await detail.getByRole("button", { name: "配工具" }).click();
  await expect(tools.getByLabel("常用工具")).toHaveValue("");
  await expect(groups.getByLabel("基础（curl wget）")).toBeChecked();
  await expect(groups.getByLabel("编译开发（git gcc）")).not.toBeChecked();
  // 取消：改了也不存
  await groups.getByLabel("基础（curl wget）").uncheck();
  await tools.getByRole("button", { name: "取消" }).click();
  expect(await saved()).toMatchObject({ TOOL_GROUPS: "basic ops" });

  // 按顺序做：勾上的每一条下面能看 / 改它的设置；设置空着的那条拦住「开始」，去掉勾或者填上才能开始
  await createDeployment(page, "新的", [{ conn: "set-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  const fresh = page.locator('[data-deployment="新的"]');
  await page.getByRole("option", { name: /新的/ }).click();
  await fresh.getByRole("button", { name: "按顺序准备…" }).click();
  const plan = page.getByRole("dialog", { name: "按顺序准备" });
  const opt = (id: string) => plan.locator(`[data-plan-option="${id}"]`);
  // 默认勾上的里面，设置还空着、做不了的（swap）先不勾；别的照常勾着
  await expect(opt("status").getByRole("checkbox")).toBeChecked();
  await expect(opt("swap").getByRole("checkbox")).not.toBeChecked();
  await expect(opt("tools").getByRole("checkbox")).toBeChecked();
  await expect(plan.getByRole("button", { name: "开始（2 条）" })).toBeEnabled();
  // 没有设置的命令下面不出现设置；有设置、已经填了的收着，点一下才展开
  await expect(opt("status").locator("[data-plan-settings]")).toHaveCount(0);
  await expect(opt("tools").getByRole("textbox", { name: "常用工具" })).toHaveCount(0);
  await opt("tools").getByRole("button", { name: "看 / 改它的设置（2 项）" }).click();
  await expect(opt("tools").getByRole("textbox", { name: "常用工具" })).toHaveValue("nano htop");
  // 勾上设置空着的那条：直接展开让填，没填之前不能开始
  await opt("swap").getByRole("checkbox").check();
  await expect(opt("swap")).toContainText("「swap 大小」还没有填，填了才能做");
  await expect(plan.getByRole("button", { name: "开始（3 条）" })).toBeDisabled();
  await opt("swap").getByLabel("swap 大小").fill("2G");
  await opt("tools").getByRole("textbox", { name: "常用工具" }).fill("nano tree");
  await plan.getByRole("button", { name: "开始（3 条）" }).click();
  await expect(fresh.locator("[data-deploy-plan]")).toHaveAttribute("data-deploy-plan", "done");
  // 改的设置先存进部署，再一条一条做
  expect((await mock(page)).deployments!.find((x) => x.name === "新的")!.params).toMatchObject({ SWAP_SIZE: "2G", TOOLS: "nano tree" });
  expect((await mock(page)).deployRuns!.slice(-3).map((r) => r.command)).toEqual(["status", "swap", "tools"]);
  // 没勾的那条，设置改了也不存
  await fresh.locator("[data-deploy-plan]").getByRole("button", { name: "收起这次的结果" }).click();
  await fresh.getByRole("button", { name: "按顺序准备…" }).click();
  await opt("swap").getByRole("button", { name: "看 / 改它的设置（1 项）" }).click();
  await opt("swap").getByLabel("swap 大小").fill("64G");
  await opt("swap").getByRole("checkbox").uncheck();
  await plan.getByRole("button", { name: "开始（2 条）" }).click();
  await expect.poll(async () => (await mock(page)).deployRuns!.at(-1)!.command).toBe("tools");
  expect((await mock(page)).deployments!.find((x) => x.name === "新的")!.params).toMatchObject({ SWAP_SIZE: "2G" });
});

test("部署：只是提醒的后续（没有下一条命令）；几台服务器时，可选的值只能选每台都有的", async ({ page }) => {
  await newSshConn(page, "m-1", "10.0.0.1");
  await openDeploy(page);
  await createDeployment(page, "提醒的", [{ conn: "m-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  const detail = page.locator('[data-deployment="提醒的"]');
  await page.getByRole("option", { name: /提醒的/ }).click();
  const banner = detail.locator("[data-deploy-followup]");
  await detail.getByRole("button", { name: "开启 root 登录" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  // 提醒里没有去执行什么的按钮；要去改连接设置的，直接在这里打开那台服务器的连接设置
  // （原来得切到「连接」那边找到这台、改完再切回来找这套部署）；做别的命令不会让提醒消失
  await expect(banner).toContainText("到连接设置里把登录用户名改成 root。");
  await expect(banner.getByRole("button")).toHaveText(["改「m-1」的连接设置…", "不用提醒了"]);
  // 左边的列表上看得出这套还挂着一条提醒
  await expect(page.locator('[data-deploy-row="提醒的"] [data-row-reminder]')).toBeVisible();
  await banner.getByRole("button", { name: "改「m-1」的连接设置…" }).click();
  const editConn = page.getByRole("dialog", { name: "编辑连接 · m-1" });
  await expectOnTop(editConn);
  // 打开的就是这套部署的那台服务器
  await expect(editConn.getByPlaceholder("IP 或域名")).toHaveValue("10.0.0.1");
  await editConn.getByRole("button", { name: "取消" }).click();
  await expect(editConn).toBeHidden();
  await expect(banner).toBeVisible();
  await detail.locator("[data-deploy-commands]").getByRole("button", { name: "状态", exact: true }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(banner).toBeVisible();
  await banner.getByRole("button", { name: "不用提醒了" }).click();
  await expect(banner).toHaveCount(0);
  await expect(page.locator('[data-deploy-row="提醒的"] [data-row-reminder]')).toHaveCount(0);

  // 同一条命令有时要下一步、有时不要：这次的输出里有约定的那句话才提醒
  await detail.getByRole("button", { name: "这次不用" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(runPanel(page)).toContainText("上执行");
  await expect(banner).toHaveCount(0);
  await detail.getByRole("button", { name: "有时要下一步" }).click();
  await expect(banner).toContainText("这次要下一步。");
  await banner.getByRole("button", { name: "不用提醒了" }).click();

  // 一件事的两个按钮框在一起（做 → 下一步），不和别的按钮混着摆；单独的命令不带框
  const family = detail.locator('[data-command-family="port-add"]');
  await expect(family.getByRole("button")).toHaveText(["加新端口", "关掉旧端口"]);
  await expect(detail.locator('[data-command-family="ip-change"]').getByRole("button")).toHaveText(["换新地址", "确认新地址"]);
  await expect(detail.locator("[data-command-family]")).toHaveCount(3);
  // 先后两步的画「›」，反过来做的一对画「⇄」（原来一律是「›」，「挂载 › 卸载」读起来像先后两步）
  await expect(family.locator("[data-pair]")).toHaveAttribute("data-pair", "next");
  const mounts = detail.locator('[data-command-family="mount"]');
  await expect(mounts.getByRole("button")).toHaveText(["挂载数据盘", "卸载数据盘"]);
  await expect(mounts.locator("[data-pair]")).toHaveAttribute("data-pair", "reverse");
  await expect(detail.locator('[data-command-group="分两步的"]').getByRole("button")).toHaveText(["开启 root 登录", "有时要下一步", "这次不用", "加新端口", "关掉旧端口", "换新地址", "确认新地址"]);

  // 几台服务器一起做：有的服务器上没有的值灰掉、选不了，并说明原因
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: { paramOptions: unknown[] } }).__QIMEN_MOCK__.paramOptions = [
      { value: "/dev/sdb", label: "/dev/sdb　100G　空盘" },
      { value: "/dev/sdc", label: "/dev/sdc　500G　空盘", missing: ["web-2", "web-3"] },
    ];
  });
  await detail.getByRole("button", { name: "挂载数据盘" }).click();
  const dlg = page.getByRole("dialog", { name: "挂载数据盘" });
  const select = dlg.locator('[data-remote-param="DISK_DEVICE"]').getByRole("combobox");
  await expect(select.locator("option")).toHaveText(["请选择…", "/dev/sdb　100G　空盘", "/dev/sdc　500G　空盘（web-2、web-3 上没有）"]);
  await expect(select.locator("option").nth(2)).toBeDisabled();
  await expect(select.locator("option").nth(1)).toBeEnabled();
  await expect(dlg.locator("[data-options-partial]")).toContainText("只能选每台都有的");
  await select.selectOption("/dev/sdb");
  await expect(dlg.getByRole("button", { name: "执行" })).toBeEnabled();
});

test("部署：左侧按项目分组，同名分在不同项目；名称不用填，按部署类型自动起", async ({ page }) => {
  // 服务器绑定项目：每个项目各配各的
  await newSshConn(page, "p-1", "10.0.0.1", "项目甲");
  await newSshConn(page, "p-3", "10.0.0.3", "项目乙");
  await openDeploy(page);
  const one: NodePlan[] = [{ conn: "p-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  const oneB: NodePlan[] = [{ conn: "p-3", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  // 名称留空：按部署包的名字自动起
  await createDeployment(page, "", one, "项目甲");
  const auto = await mock(page);
  expect(auto.deployments!.map((d) => [d.project, d.name])).toEqual([["项目甲", "ClickHouse 高可用集群"]]);
  // 同一个项目里再来一套、也不填名字：自动加编号
  await createDeployment(page, "", one, "项目甲");
  expect((await mock(page)).deployments!.map((d) => d.name)).toEqual(["ClickHouse 高可用集群", "ClickHouse 高可用集群 2"]);
  // 换一个项目、名字也不填：各自从类型名开始（不同项目可以同名）
  await createDeployment(page, "", oneB, "项目乙");
  const groups = page.locator("[data-project-group]");
  await expect(groups).toHaveCount(2);
  await expect(groups.nth(0)).toContainText("项目甲");
  await expect(groups.nth(1)).toContainText("项目乙");
  await expect(groups.nth(1).getByRole("option")).toHaveText([/ClickHouse 高可用集群/]);
  // 收起一个项目：里面的部署不显示了，展开又回来
  await groups.nth(0).getByRole("button", { name: /项目甲/ }).click();
  await expect(groups.nth(0)).not.toContainText("ClickHouse 高可用集群 2");
  await groups.nth(0).getByRole("button", { name: /项目甲/ }).click();
  await expect(groups.nth(0)).toContainText("ClickHouse 高可用集群 2");
  // 编辑时可以改项目；改到别的项目里、名字撞了也不报错
  await page.getByRole("option", { name: /ClickHouse 高可用集群 2/ }).click();
  await page.locator('[data-deployment="ClickHouse 高可用集群 2"]').getByRole("button", { name: "编辑部署" }).click();
  const dlg = page.getByRole("dialog", { name: /编辑部署/ });
  await expect(dlg.getByLabel("项目")).toHaveValue("项目甲");
  await dlg.getByLabel("项目").fill("项目乙");
  await dlg.getByLabel("部署名称").fill("ClickHouse 高可用集群");
  // 换项目了：原来的服务器属于项目甲，不能再选；移走，换成项目乙的服务器
  await expect(dlg.locator("[data-foreign-servers]")).toContainText("p-1");
  await dlg.getByRole("button", { name: "移除 p-1" }).click();
  await fillNodes(dlg, oneB);
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  const moved = (await mock(page)).deployments!.filter((d) => d.project === "项目乙").map((d) => d.name).sort();
  expect(moved).toEqual(["ClickHouse 高可用集群", "ClickHouse 高可用集群 2"]);
});

test("部署：项目管理——新建、改名（部署跟着改）、上移下移、删除（部署挪到「默认」）", async ({ page }) => {
  // 两个项目各配一台服务器（配置服务器时项目自动建出来）
  await newSshConn(page, "pm-a", "10.0.0.1", "项目甲");
  await newSshConn(page, "pm-b", "10.0.0.2", "项目乙");
  await openDeploy(page);
  const groups = page.locator("[data-project-group]");
  const names = async () => (await groups.evaluateAll((els) => els.map((e) => e.getAttribute("data-project-group")))) ?? [];
  expect(await names()).toEqual(["项目甲", "项目乙"]);

  // 各自建一套部署（名称留空 = 按部署类型起）
  const one: NodePlan[] = [{ conn: "pm-a", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  const oneB: NodePlan[] = [{ conn: "pm-b", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "", one, "项目甲");
  await createDeployment(page, "", oneB, "项目乙");
  await expect(groups.filter({ hasText: "项目甲" })).toContainText("ClickHouse 高可用集群");
  await expect(groups.filter({ hasText: "项目乙" })).toContainText("ClickHouse 高可用集群");

  // 右键项目：上移
  await groups.filter({ hasText: "项目乙" }).getByRole("button", { name: /项目乙/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "上移" }).click();
  await expect.poll(names).toEqual(["项目乙", "项目甲"]);

  // 改名：里面的部署跟着改
  await groups.filter({ hasText: "项目甲" }).getByRole("button", { name: /项目甲/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  const rename = page.getByRole("dialog", { name: "重命名项目" });
  await expect(rename.getByRole("textbox")).toHaveValue("项目甲");
  await rename.getByRole("textbox").fill("生产");
  await rename.getByRole("button", { name: "确定" }).click();
  await expect(groups.filter({ hasText: "生产" })).toHaveCount(1);
  await expect(groups.filter({ hasText: "项目甲" })).toHaveCount(0);
  expect((await mock(page)).deployments!.filter((d) => d.project === "生产").map((d) => d.name)).toEqual(["ClickHouse 高可用集群"]);

  // 里面还有部署：删除是灰的，并说明原因
  const other = page.locator('[data-project-group="项目乙"]');
  await other.getByRole("button", { name: /项目乙/ }).click({ button: "right" });
  const delItem = page.getByRole("menuitem", { name: "删除项目" });
  await expect(delItem).toHaveAttribute("data-disabled");
  // 为什么不能删直接写在菜单项上（灰掉的项收不到鼠标，悬停说明出不来）
  await expect(delItem).toContainText("里面还有 1 个部署");
  await page.keyboard.press("Escape");

  // 把里面的部署删掉之后就能删项目；不会平白多出「默认」
  await other.getByRole("option").click();
  await page.locator('[data-deployment="ClickHouse 高可用集群"]').getByRole("button", { name: "删除部署" }).click();
  await page.getByRole("dialog", { name: "删除部署" }).getByRole("button", { name: "删除", exact: true }).click();
  // 部署没了、服务器还在：也不许删
  await other.getByRole("button", { name: /项目乙/ }).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "删除项目" })).toContainText("里面还有 1 台服务器");
  await page.keyboard.press("Escape");
  // 从项目标题上的服务器按钮进去删掉那台服务器
  await other.locator('button[aria-label="部署服务器"]').click();
  const srv = page.getByRole("dialog", { name: "部署服务器 · 项目乙" });
  await expect(srv.locator("[data-deploy-server]")).toHaveCount(1);
  await srv.getByRole("button", { name: "删除 pm-b" }).click();
  const sdel = page.getByRole("dialog", { name: "删除服务器" });
  await sdel.getByRole("button", { name: "删除" }).click();
  await expect(sdel).toBeHidden();
  await srv.getByText("关闭", { exact: true }).click();
  await other.getByRole("button", { name: /项目乙/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除项目" }).click();
  const del = page.getByRole("dialog", { name: "删除项目" });
  await expect(del).toContainText("它的子项目会挪到上一级");
  await del.getByRole("button", { name: "删除", exact: true }).click();
  await expect(page.locator('[data-project-group="项目乙"]')).toHaveCount(0);
  expect(await names()).toEqual(["生产"]);
  expect((await mock(page)).deployments!.map((d) => d.project)).toEqual(["生产"]);
});

test("部署：列表空白处右键就是新建项目 / 新建部署（不是浏览器的菜单）", async ({ page }) => {
  await newSshConn(page, "bl-1", "10.0.0.1");
  await openDeploy(page);
  const blank = page.locator("[data-deploy-blank]");
  await blank.click({ button: "right" });
  const menu = page.getByRole("menu");
  await expect(menu).toContainText("新建项目…");
  await expect(menu).toContainText("新建部署…");
  await menu.getByRole("menuitem", { name: "新建项目…" }).click();
  const dlg = page.getByRole("dialog", { name: "新建项目" });
  await dlg.getByLabel("项目名称").fill("右键建的");
  await dlg.getByRole("button", { name: "确定" }).click();
  await expect(page.locator('[data-project-group="右键建的"]')).toBeVisible();
  // 再来一次，点「新建部署…」直接打开新建部署的对话框
  await blank.click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建部署…" }).click();
  const editor = page.getByRole("dialog", { name: "新建部署" });
  await expect(editor).toBeVisible();
  await expect(editor.getByLabel("项目")).toHaveValue("默认");
  await editor.getByRole("button", { name: "取消" }).click();
});

test("部署：项目右键可以新建部署、新建子项目；子项目缩进显示，有部署时不许删项目", async ({ page }) => {
  await newSshConn(page, "sp-1", "10.0.0.1", "数据平台");
  await openDeploy(page);
  const parent = page.locator('[data-project-group="数据平台"]');
  const child = page.locator('[data-project-group="消息队列"]');
  const one: NodePlan[] = [{ conn: "sp-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];

  // 项目右键：新建部署… / 新建子项目…
  await parent.getByRole("button", { name: /数据平台/ }).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "新建部署…" })).toBeVisible();
  await page.getByRole("menuitem", { name: "新建子项目…" }).click();
  const sub = page.getByRole("dialog", { name: "新建子项目" });
  await sub.getByLabel("项目名称").fill("消息队列");
  await sub.getByRole("button", { name: "确定" }).click();
  await expect(child).toHaveAttribute("data-project-depth", "1");
  expect((await mock(page)).deployProjects!.find((p) => p.name === "消息队列")!.parentId).toBeTruthy();

  // 在「数据平台」上右键「新建部署…」：项目一栏自动是它；名称留空
  await parent.getByRole("button", { name: /数据平台/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建部署…" }).click();
  const editor = page.getByRole("dialog", { name: "新建部署" });
  await expect(editor.getByLabel("项目")).toHaveValue("数据平台");
  await fillNodes(editor, one);
  await editor.getByRole("button", { name: "保存" }).click();
  await expect(editor).toBeHidden();
  expect((await mock(page)).deployments!.filter((d) => d.project === "数据平台").map((d) => d.name)).toEqual(["ClickHouse 高可用集群"]);
  // 它挂在这个项目下面（直接子项，不是子项目里）
  await expect(parent.locator(":scope > button[role='option']")).toHaveCount(1);

  // 再建一个子项目；上移下移只和同级换
  await parent.getByRole("button", { name: /数据平台/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建子项目…" }).click();
  await page.getByRole("dialog", { name: "新建子项目" }).getByLabel("项目名称").fill("缓存");
  await page.getByRole("dialog", { name: "新建子项目" }).getByRole("button", { name: "确定" }).click();
  const subOrder = async () => (await mock(page)).deployProjects!.filter((p) => p.parentId).sort((a, b) => a.sort - b.sort).map((p) => p.name);
  await expect.poll(subOrder).toEqual(["消息队列", "缓存"]);
  await page.locator('[data-project-group="缓存"]').getByRole("button", { name: /缓存/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "上移" }).click();
  await expect.poll(subOrder).toEqual(["缓存", "消息队列"]);

  // 里面有部署：不许删，菜单项是灰的并说明原因
  await parent.getByRole("button", { name: /数据平台/ }).click({ button: "right" });
  const delItem = page.getByRole("menuitem", { name: "删除项目" });
  await expect(delItem).toHaveAttribute("data-disabled");
  // 为什么不能删直接写在菜单项上（灰掉的项收不到鼠标，悬停说明出不来）
  await expect(delItem).toContainText("里面还有 1 个部署");
  await page.keyboard.press("Escape");

  // 把部署和服务器都删掉之后就能删；子项目升到顶层（depth 0）
  await parent.locator(":scope > button[role='option']").first().click();
  await page.locator('[data-deployment="ClickHouse 高可用集群"]').getByRole("button", { name: "删除部署" }).click();
  await page.getByRole("dialog", { name: "删除部署" }).getByRole("button", { name: "删除", exact: true }).click();
  await parent.locator(":scope > div").first().getByRole("button", { name: "部署服务器" }).click();
  const srv = page.getByRole("dialog", { name: "部署服务器 · 数据平台" });
  await srv.getByRole("button", { name: "删除 sp-1" }).click();
  await page.getByRole("dialog", { name: "删除服务器" }).getByRole("button", { name: "删除" }).click();
  await srv.getByText("关闭", { exact: true }).click();
  await parent.getByRole("button", { name: /数据平台/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除项目" }).click();
  await page.getByRole("dialog", { name: "删除项目" }).getByRole("button", { name: "删除", exact: true }).click();
  await expect(page.locator('[data-project-group="数据平台"]')).toHaveCount(0);
  await expect(child).toHaveAttribute("data-project-depth", "0");
  expect((await mock(page)).deployments).toEqual([]);
});

test("部署：保存报错时自动滚回顶部，错误一眼能看到", async ({ page }) => {
  await newSshConn(page, "sc-1", "10.0.0.1");
  await openDeploy(page);
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  // 填一个不合规的值，然后把表单滚到最下面（用户通常是填完最后一项就点保存）
  await dlg.getByLabel("集群名").fill("BAD NAME");
  const last = dlg.getByLabel("VIP 地址");
  await last.scrollIntoViewIfNeeded();
  await expect(dlg.getByLabel("部署名称")).not.toBeInViewport();
  await dlg.getByRole("button", { name: "保存" }).click();
  const alert = dlg.getByRole("alert");
  await expect(alert).toContainText("集群名");
  await expect(alert).toBeInViewport();
  // 改了再存、还是不对：新的报错同样滚进视野
  await last.scrollIntoViewIfNeeded();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(alert).toBeInViewport();
});

test("部署：项目的架构拓扑图——哪些服务器、每台上装了什么、哪套部署用到哪台；点部署直接打开", async ({ page }) => {
  await newSshConn(page, "tp-1", "10.0.0.1", "平台");
  await newSshConn(page, "tp-2", "10.0.0.2", "平台");
  await openDeploy(page);
  const role = (conn: string, replica: string, kid: string): NodePlan => ({ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: replica, "Keeper 编号": kid } });
  // 「平台」：一套跨两台的；子项目「缓存」里一套只在 tp-2 上的
  await createDeployment(page, "订单库", [role("tp-1", "1", "1"), role("tp-2", "2", "2"), { conn: "tp-2", roles: [], fields: {} }].slice(0, 2), "平台");
  const parent = page.locator('[data-project-group="平台"]');
  await parent.getByRole("button", { name: /平台/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建子项目…" }).click();
  await page.getByRole("dialog", { name: "新建子项目" }).getByLabel("项目名称").fill("缓存");
  await page.getByRole("dialog", { name: "新建子项目" }).getByRole("button", { name: "确定" }).click();
  // 子项目有自己的服务器：在它标题上的服务器按钮里添加
  await addServer(page, "缓存", "tp-3", "10.0.0.3");
  await createDeployment(page, "日志库", [role("tp-3", "1", "1")], "缓存");

  // 项目标题旁边的按钮打开拓扑图：画的是整棵子树
  await parent.locator(":scope > div").first().getByRole("button", { name: "架构拓扑图" }).click();
  const dlg = page.getByRole("dialog", { name: "「平台」的架构拓扑图" });
  const topo = dlg.locator("[data-topology]");
  await expect(topo).toContainText("2 套部署、3 台服务器");
  await expect(topo.locator("[data-topo-deploy]")).toHaveCount(2);
  await expect(topo.locator("[data-topo-server]")).toHaveCount(3);
  // 每台服务器的框里：地址 + 上面装了什么、担任什么角色
  const s1 = topo.locator('[data-topo-server="tp-1"]');
  const s2 = topo.locator('[data-topo-server="tp-2"]');
  await expect(s1).toContainText("10.0.0.1");
  await expect(s1.locator("[data-topo-item]")).toHaveCount(1);
  await expect(s1).toContainText("订单库（ClickHouse 高可用集群）");
  await expect(s1).toContainText("数据节点、协调节点");
  await expect(s2.locator("[data-topo-item]")).toHaveCount(1);
  const s3 = topo.locator('[data-topo-server="tp-3"]');
  await expect(s3).toContainText("日志库（ClickHouse 高可用集群）");
  // 连线：订单库连 tp-1、tp-2，日志库只连 tp-3
  await expect(topo.locator("[data-topo-edge]")).toHaveCount(3);
  await expect(topo.locator('[data-topo-edge="订单库→tp-1"]')).toHaveCount(1);
  await expect(topo.locator('[data-topo-edge="订单库→tp-2"]')).toHaveCount(1);
  await expect(topo.locator('[data-topo-edge="日志库→tp-3"]')).toHaveCount(1);
  await page.screenshot({ path: "e2e/shots/20-deploy-topology.png" });
  // 线连到服务器框里它自己那一行（左右两列，不是上下两排）：部署在左，服务器在右
  const dBox = (await topo.locator('[data-topo-deploy="订单库"]').boundingBox())!;
  const sBox = (await s1.boundingBox())!;
  expect(dBox.x + dBox.width).toBeLessThan(sBox.x);

  // 放大缩小：图不大时一打开是 100%；点「放大」「缩小」按档位变，画布跟着真的变大变小；「适应窗口」回到一打开的大小
  const zoomBar = topo.locator("[data-topo-zoom]");
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "100");
  const widthNow = async () => (await topo.locator('[data-topo-deploy="订单库"]').boundingBox())!.width;
  const w100 = await widthNow();
  await zoomBar.getByRole("button", { name: "放大" }).click();
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "125");
  expect(Math.round((await widthNow()) / w100 * 100)).toBe(125);
  await zoomBar.getByRole("button", { name: "缩小" }).click();
  await zoomBar.getByRole("button", { name: "缩小" }).click();
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "90");
  expect(Math.round((await widthNow()) / w100 * 100)).toBe(90);
  await zoomBar.getByRole("button", { name: "缩放比例" }).click();
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "100");
  for (let i = 0; i < 8; i++) await zoomBar.getByRole("button", { name: "缩小" }).click({ force: true }).catch(() => {});
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "40");
  await expect(zoomBar.getByRole("button", { name: "缩小" })).toBeDisabled(); // 到头了
  await zoomBar.getByRole("button", { name: "适应窗口" }).click();
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "100");
  // 按住 Ctrl 滚滚轮也能缩放；不按 Ctrl 只是滚动
  await topo.locator("[data-topo-canvas]").hover();
  await page.mouse.wheel(0, -100);
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "100");
  await page.keyboard.down("Control");
  await page.mouse.wheel(0, -100);
  await page.keyboard.up("Control");
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "125");
  await zoomBar.getByRole("button", { name: "适应窗口" }).click();
  // 缩小之后点部署照样点得中（位置是跟着缩放算的）
  await zoomBar.getByRole("button", { name: "缩小" }).click();
  await zoomBar.getByRole("button", { name: "缩小" }).click();

  // 「连接信息」那一页：这个项目里每套部署连哪个地址、端口、账号；密码只给复制
  await dlg.getByRole("tab", { name: "连接信息" }).click();
  const info = dlg.locator("[data-conn-info]");
  await expect(info.locator("[data-conn-deploy]")).toHaveCount(2);
  const orders = info.locator('[data-conn-deploy="订单库"]');
  // 订单库在 tp-1、tp-2 上都是数据节点：HTTP 接口两台都列；没有入口节点所以没有「入口」那一行；只在单机集群下有的也不列
  const http = orders.locator('[data-conn-row="HTTP 接口"]');
  await expect(http).toContainText("端口 8123");
  await expect(http.locator("[data-conn-addr]")).toHaveText([/http:\/\/10\.0\.0\.1:8123.*tp-1/, /http:\/\/10\.0\.0\.2:8123.*tp-2/]);
  await expect(http.locator("[data-conn-user]")).toHaveText("app");
  await expect(orders.locator('[data-conn-row="HTTP 接口（入口）"]')).toHaveCount(0);
  await expect(orders.locator('[data-conn-row="只有集群才有的"]')).toHaveCount(0);
  // 管理界面：带路径，账号是固定的
  const play = orders.locator('[data-conn-row="网页查询界面"]');
  await expect(play).toContainText("管理界面");
  await expect(play.locator("[data-conn-addr]").first()).toContainText("http://10.0.0.1:8123/play");
  await expect(play.locator("[data-conn-user]")).toHaveText("default");
  // 密码不显示：页面上没有明文，点「复制密码」由后端放进剪贴板
  const secrets = await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: { deployments: { id: string; name: string }[]; deploySecrets: Record<string, Record<string, string>> } }).__QIMEN_MOCK__;
    return db.deploySecrets[db.deployments.find((d) => d.name === "订单库")!.id];
  });
  expect(secrets.APP_PASSWORD.length).toBeGreaterThan(8);
  await expect(info).not.toContainText(secrets.APP_PASSWORD);
  await expect(info).not.toContainText(secrets.DEFAULT_PASSWORD);
  await http.getByRole("button", { name: "复制密码" }).click();
  await expect(info.locator("[data-conn-note]")).toContainText("已复制「订单库」的「业务账号密码」");
  expect(await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { clipboard: string } }).__QIMEN_MOCK__.clipboard)).toBe(secrets.APP_PASSWORD);
  await play.getByRole("button", { name: "复制密码" }).click();
  expect(await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { clipboard: string } }).__QIMEN_MOCK__.clipboard)).toBe(secrets.DEFAULT_PASSWORD);
  await page.screenshot({ path: "e2e/shots/21-deploy-conn-info.png" });
  // 回到拓扑图：缩放还是刚才的 75%
  await dlg.getByRole("tab", { name: "拓扑图" }).click();
  await expect(zoomBar).toHaveAttribute("data-topo-zoom", "75");
  // 点上面的部署：关掉图、直接打开那套部署
  await topo.locator('[data-topo-deploy="日志库"]').click();
  await expect(dlg).toBeHidden();
  await expect(page.locator('[data-deployment="日志库"]')).toBeVisible();

  // 子项目自己的图只有它里面的；右键菜单也能进
  await page.locator('[data-project-group="缓存"]').getByRole("button", { name: /缓存/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "架构拓扑图…" }).click();
  const sub = page.getByRole("dialog", { name: "「缓存」的架构拓扑图" });
  await expect(sub.locator("[data-topo-deploy]")).toHaveCount(1);
  await expect(sub.locator("[data-topo-server]")).toHaveText([/tp-3/]);
  await sub.getByRole("button", { name: "关闭" }).click();
  // 右键菜单的「连接信息…」直接打开那一页
  await page.locator('[data-project-group="缓存"]').getByRole("button", { name: /缓存/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "连接信息…" }).click();
  const sub2 = page.getByRole("dialog", { name: "「缓存」的架构拓扑图" });
  await expect(sub2.getByRole("tab", { name: "连接信息" })).toHaveAttribute("aria-selected", "true");
  await expect(sub2.locator("[data-conn-deploy]")).toHaveText([/日志库/]);
  await sub2.getByRole("button", { name: "关闭" }).click();

  // 空项目：说明一句
  await workspace(page).getByRole("button", { name: "新建项目" }).click();
  await page.getByRole("dialog", { name: "新建项目" }).getByLabel("项目名称").fill("空的");
  await page.getByRole("dialog", { name: "新建项目" }).getByRole("button", { name: "确定" }).click();
  await page.locator('[data-project-group="空的"]').getByRole("button", { name: "架构拓扑图" }).click();
  await expect(page.getByRole("dialog", { name: "「空的」的架构拓扑图" })).toContainText("还没有部署");
});

test("部署：修改账号密码——选哪个账号、新密码可以留空自动生成；改成了才更新保存的密码，没改成不动", async ({ page }) => {
  await newSshConn(page, "pw-1", "10.0.0.31");
  await newSshConn(page, "pw-bad", "pwfail.example");
  await openDeploy(page);
  const node = (conn: string): NodePlan => ({ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } });
  await createDeployment(page, "改密码的", [node("pw-1")]);
  const detail = page.locator('[data-deployment="改密码的"]');
  const id = (await mock(page)).deployments!.find((d) => d.name === "改密码的")!.id;
  const before = (await mock(page)).deploySecrets![id];

  await detail.locator("[data-deploy-commands]").getByRole("button", { name: "修改账号密码" }).click();
  const dlg = page.getByRole("dialog", { name: "修改账号密码" });
  // 选项显示的是给人看的名字，不是内部的值
  // 名字里带着这个部署实际的账号名
  await expect(dlg.locator("option")).toHaveText(["管理员（default）", "连接账号 app（业务系统用）"]);
  await expect(dlg.locator("[data-saves-note]")).toContainText("服务里改成了，新密码才会保存到这个部署");
  await expect(dlg.getByLabel("新密码")).toHaveAttribute("placeholder", "留空 = 自动生成");
  // 密码只打一遍：打了字之后可以点小眼睛看看打得对不对（空着的时候没有这个按钮——已保存的密码不在框里，看不到）
  await expect(dlg.getByRole("button", { name: "显示刚打的内容" })).toHaveCount(0);
  await dlg.getByLabel("新密码").fill("Brand-New-9");
  await expect(dlg.getByLabel("新密码")).toHaveAttribute("type", "password");
  await dlg.getByRole("button", { name: "显示刚打的内容" }).click();
  await expect(dlg.getByLabel("新密码")).toHaveAttribute("type", "text");
  await expect(dlg.getByLabel("新密码")).toHaveValue("Brand-New-9");
  await dlg.getByRole("button", { name: "不显示刚打的内容" }).click();
  await expect(dlg.getByLabel("新密码")).toHaveAttribute("type", "password");
  await dlg.getByRole("button", { name: "执行" }).click();
  const confirm = page.getByRole("dialog", { name: "修改账号密码" });
  await expect(confirm).toContainText("正在用旧密码的业务系统要跟着改");
  await confirm.getByRole("button", { name: "继续" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(step(page, "save-secret")).toBeVisible();
  let now = (await mock(page)).deploySecrets![id];
  expect(now.APP_PASSWORD).toBe("Brand-New-9");
  expect(now.DEFAULT_PASSWORD).toBe(before.DEFAULT_PASSWORD);
  // 明文不在页面上
  await expect(page.locator("body")).not.toContainText("Brand-New-9");

  // 改不成的服务器：保存的密码不动
  await createDeployment(page, "改不成的", [node("pw-bad")]);
  const bad = page.locator('[data-deployment="改不成的"]');
  const badId = (await mock(page)).deployments!.find((d) => d.name === "改不成的")!.id;
  const badBefore = { ...(await mock(page)).deploySecrets![badId] };
  await bad.locator("[data-deploy-commands]").getByRole("button", { name: "修改账号密码" }).click();
  await page.getByRole("dialog", { name: "修改账号密码" }).getByRole("button", { name: "执行" }).click();
  await page.getByRole("dialog", { name: "修改账号密码" }).getByRole("button", { name: "继续" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await expect(runPanel(page)).toContainText("密码没有改");
  now = (await mock(page)).deploySecrets![badId];
  expect(now).toEqual(badBefore);
});

test("部署：执行中要问 sudo 密码时，人已经切到「连接」那边了——提问照样弹出来，并说明是哪套部署、哪条命令在问", async ({ page }) => {
  await newSshConn(page, "ws-1", "sudo.local");
  await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: { connections: { username: string }[]; sudoPassword: string; sudoDelay: number } }).__QIMEN_MOCK__;
    db.connections[0].username = "ops";
    db.sudoPassword = "right-pw";
    // 提问晚一点出来：留出时间切到别的界面
    db.sudoDelay = 700;
  });
  await openDeploy(page);
  await createDeployment(page, "工作站", [{ conn: "ws-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  await page.locator('[data-deployment="工作站"]').getByRole("button", { name: "状态" }).click();
  // 点完就切回「连接」（原来这样提问就弹不出来了：命令一直等着，最后超时失败，用户不知道为什么）
  await closeDeploy(page);
  await expect(workspace(page)).toBeHidden();
  // 「部署」那个开关上有个转圈：有命令在执行
  const busy = page.locator("[data-workspace-switch] [data-deploy-busy]");
  await expect(busy).toBeVisible();

  const ask = page.getByRole("dialog", { name: "需要 sudo 密码" });
  await expect(ask).toBeVisible();
  await expect(ask.locator("[data-prompt-origin]")).toContainText("部署「工作站」正在执行「状态」");
  await expectOnTop(ask);
  await ask.getByRole("textbox").fill("right-pw");
  await ask.getByRole("button", { name: "确定" }).click();
  await expect(ask).toBeHidden();
  // 做完了：转圈消失；回到部署页面，这次执行是成功的
  await expect(busy).toHaveCount(0);
  await openDeploy(page);
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(page.locator("body")).not.toContainText("right-pw");
});

test("部署：一点就做的命令没执行成，原因显示在按钮上方、上一次的输出不动；失败的节点下面直接有它的报错；输出能只看报错、能筛选、能复制", async ({ page }) => {
  type Knobs = { deployRefuse?: string; deployHistory?: Record<string, unknown[]> };
  const knobs = (fn: (db: Knobs) => void) => page.evaluate(`(${fn.toString()})(window.__QIMEN_MOCK__)`);
  await newSshConn(page, "ok-1", "10.0.0.1");
  await newSshConn(page, "bad-1", "boom.local");
  await openDeploy(page);
  const one = (conn: string): NodePlan[] => [{ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "甲", one("ok-1"));
  await createDeployment(page, "乙", one("bad-1"));
  const detail = page.locator('[data-deployment="乙"]');
  const status = detail.locator("[data-deploy-commands]").getByRole("button", { name: "状态", exact: true });

  // 乙的那台服务器上脚本会失败
  await status.click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  // 失败的节点下面直接是它最后几行报错（原来只有一句「脚本 … 失败（退出码 1）」，为什么失败得去右边的流水里翻）
  const tail = step(page, "status").locator('[data-node-stderr="bad-1"]');
  await expect(tail).toContainText("端口 8123 已经被别的程序占着（nginx，进程 812）");
  await expect(tail).toContainText("没有改动任何东西");
  await expect(tail).not.toContainText("正在检查端口");
  // 报错能选中（好贴给别人）
  for (const el of [tail, page.locator("[data-run-error]")]) expect(await el.evaluate((n) => getComputedStyle(n).getPropertyValue("-webkit-user-select"))).toBe("text");
  // 失败的也写用了多久
  await expect(runPanel(page).locator("[data-run-elapsed]")).toHaveText(/^用了 \d+ 秒$/);
  // 只看报错；复制的是现在显示的这些
  await expect(page.locator("[data-log-count]")).toHaveText("4 行");
  await page.getByLabel("只看报错").check();
  await expect(page.locator("[data-log-count]")).toHaveText("2 行（共 4 行）");
  await expect(log(page)).not.toContainText("正在检查端口");
  await page.getByRole("button", { name: "复制输出" }).click();
  await expect.poll(async () => (await mock(page)).clipboard).toBe("[bad-1] 端口 8123 已经被别的程序占着（nginx，进程 812）\n[bad-1] 没有改动任何东西\n");
  await page.getByLabel("只看报错").uncheck();
  // 筛选：只留包含这些字的行
  await page.getByLabel("筛选输出").fill("检查端口");
  await expect(page.locator("[data-log-count]")).toHaveText("1 行（共 4 行）");
  await page.getByLabel("筛选输出").fill("没有这样的字");
  await expect(log(page)).toContainText("没有符合筛选条件的输出");
  await page.getByLabel("筛选输出").fill("");
  await expect(page.locator("[data-log-count]")).toHaveText("4 行");
  // 点左边某台服务器只看它，再点一次执行：筛选不带到下一次
  await step(page, "status").getByRole("button", { name: "bad-1" }).click();
  await status.click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await expect(runPanel(page).locator("select")).toHaveValue("");

  // 列表里看得出哪套上一次失败了；每行写的是哪台服务器（原来只有「1 台」，分不出各是哪台）
  await expect(page.locator('[data-deploy-row="乙"] [data-row-failed]')).toBeVisible();
  await expect(page.locator('[data-deploy-row="甲"] [data-row-failed]')).toHaveCount(0);
  await expect(page.locator('[data-deploy-row="乙"] [data-row-servers]')).toHaveText("ClickHouse 高可用集群 · bad-1");
  await expect(detail.locator("[data-detail-servers]")).toHaveText("bad-1");

  // 一点就做的命令还没开始就被拒绝：原因显示在命令按钮上方；上一次执行的结果和输出原样留着，也不多出一条执行记录
  const recorded = await page.evaluate(() => Object.values((window as unknown as { __QIMEN_MOCK__: Knobs }).__QIMEN_MOCK__.deployHistory ?? {}).flat().length);
  await knobs((db) => void (db.deployRefuse = "要传的文件在这台电脑上找不到了：/Users/x/images.tar"));
  await status.click();
  const refused = detail.locator("[data-deploy-refused]");
  await expect(refused).toContainText("「状态」没有执行：要传的文件在这台电脑上找不到了：/Users/x/images.tar");
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await expect(tail).toContainText("端口 8123");
  expect(await page.evaluate(() => Object.values((window as unknown as { __QIMEN_MOCK__: Knobs }).__QIMEN_MOCK__.deployHistory ?? {}).flat().length)).toBe(recorded);
  await refused.getByRole("button", { name: "知道了" }).click();
  await expect(refused).toHaveCount(0);
  // 再点一条能执行的命令，上一条「没有执行」的话会自己收掉
  await status.click();
  await expect(refused).toBeVisible();
  await knobs((db) => void delete db.deployRefuse);
  await status.click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "failed");
  await expect(refused).toHaveCount(0);
});

test("部署：切到「连接」再回来，选中的部署和收起的项目都还在；部署行右键能编辑、挪到别的项目、删除；项目重名直接说", async ({ page }) => {
  await newSshConn(page, "s-1", "10.0.0.1");
  await newSshConn(page, "s-2", "10.0.0.2", "归档");
  await openDeploy(page);
  const one: NodePlan[] = [{ conn: "s-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "甲", one);
  await createDeployment(page, "乙", one);
  await createDeployment(page, "丙", [{ ...one[0], conn: "s-2" }], "归档");
  const row = (name: string) => page.locator(`[data-deploy-row="${name}"]`);
  const archive = page.locator('[data-project-group="归档"]');

  // 选中乙（排在甲后面），收起「归档」
  await row("乙").click();
  await expect(page.locator('[data-deployment="乙"]')).toBeVisible();
  await archive.getByRole("button", { name: /归档/ }).click();
  await expect(row("丙")).toHaveCount(0);
  // 去「连接」那边转一圈再回来（这个页面是重新画的）：还停在乙上、「归档」还收着（原来跳回排第一的那套、项目全展开）
  await closeDeploy(page);
  await expect(workspace(page)).toHaveCount(0);
  await openDeploy(page);
  await expect(page.locator('[data-deployment="乙"]')).toBeVisible();
  await expect(row("乙")).toHaveAttribute("aria-selected", "true");
  await expect(row("丙")).toHaveCount(0);
  await archive.getByRole("button", { name: /归档/ }).click();
  await expect(row("丙")).toBeVisible();

  // 右键：挪到别的项目（原来只能进编辑框改「项目」那个文本框）。
  // 服务器是绑定项目的：甲用的是「默认」的 s-1，挪到「归档」会被拦下并说明原因，部署留在原地
  await row("甲").click({ button: "right" });
  await page.getByRole("menuitem", { name: "移到项目" }).click();
  await expect(page.getByRole("menuitem", { name: /^默认/ })).toHaveAttribute("data-disabled");
  await page.getByRole("menuitem", { name: "归档", exact: true }).click();
  await expect(page.locator("[data-deploy-list-error]")).toContainText("「s-1」是项目「默认」的服务器");
  expect(((await mock(page)).deployments as unknown as { name: string; project: string }[]).find((d) => d.name === "甲")!.project).toBe("默认");
  await expect(page.locator('[data-project-group="默认"] [data-deploy-row="甲"]')).toBeVisible();

  // 新建项目：用了已有的名字直接说（原来框照常关掉，却什么也没多出来）；换个名字建成
  await workspace(page).getByRole("button", { name: "新建项目" }).click();
  const np = page.getByRole("dialog", { name: "新建项目" });
  await np.getByRole("textbox").fill("归档");
  await np.getByRole("button", { name: "确定" }).click();
  await expect(np.getByRole("alert")).toContainText("已经有一个叫「归档」的项目了");
  await np.getByRole("textbox").fill("空项目");
  await np.getByRole("button", { name: "确定" }).click();
  await expect(np).toBeHidden();
  await expect(page.locator('[data-project-group="空项目"]')).toBeVisible();
  // 改名改成已有的名字：原因显示在框里（原来框停着不动、一个字不说）
  await page.locator('[data-project-group="空项目"]').getByRole("button", { name: /空项目/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  const rename = page.getByRole("dialog", { name: "重命名项目" });
  await rename.getByRole("textbox").fill("归档");
  await rename.getByRole("button", { name: "确定" }).click();
  await expect(rename.getByRole("alert")).toContainText("已经有一个叫「归档」的项目");
  await rename.getByRole("button", { name: "取消" }).click();

  // 右键：编辑。「项目」那一栏的候选里有刚建的空项目（原来只列已经有部署的项目，想放进新项目只能手打）
  await row("乙").click({ button: "right" });
  await page.getByRole("menuitem", { name: "编辑部署…" }).click();
  const edit = page.getByRole("dialog", { name: "编辑部署「乙」" });
  await expect(edit.locator('datalist#deploy-projects option[value="空项目"]')).toHaveCount(1);
  await edit.getByRole("button", { name: "取消" }).click();

  // 右键：删除（和详情里的删除是同一个确认）
  await row("丙").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除部署…" }).click();
  const del = page.getByRole("dialog", { name: "删除部署" });
  await expect(del).toContainText("删除「丙」？");
  await del.getByRole("button", { name: "删除" }).click();
  await expect(del).toBeHidden();
  await expect(row("丙")).toHaveCount(0);
  expect((await mock(page)).deployments!.map((d) => d.name).sort()).toEqual(["乙", "甲"].sort());
});

test("部署：命令区能收起并记住；按钮的说明悬停就出来、不伸到窗口外面；填过的表单按 Esc 先提醒一句；换部署方式不丢选好的服务器；编辑框上直接新建 SSH 连接", async ({ page }) => {
  await newSshConn(page, "t-1", "10.0.0.1");
  await newSshConn(page, "t-2", "10.0.0.2");
  await openDeploy(page);
  const ws = workspace(page);
  await ws.getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  await expect(dlg).toBeVisible();
  // 什么都没动：按 Esc 直接关
  await page.keyboard.press("Escape");
  await expect(dlg).toBeHidden();

  await ws.getByRole("button", { name: "新建部署" }).first().click();
  await dlg.getByLabel("部署名称").fill("试试");
  await fillNodes(dlg, [
    { conn: "t-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } },
    { conn: "t-2", roles: ["数据节点"], fields: { 分片号: "1", 副本号: "2" } },
  ]);
  // 填过东西了：输入法选字时按的 Esc 不算；真按一次 Esc 也不关，先提醒一句（原来一按就关，填的全丢）
  await page.evaluate(() => document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true, isComposing: true })));
  // （等界面画完再数一次，不用会自动重试的断言：那句提醒 4 秒后自己会消失，重试着等就测不出来了）
  await page.waitForTimeout(200);
  await expect(dlg).toBeVisible();
  expect(await dlg.locator("[data-close-armed]").count()).toBe(0);
  await page.keyboard.press("Escape");
  await expect(dlg).toBeVisible();
  await expect(dlg.locator("[data-close-armed]")).toContainText("再按一次 Esc");
  await expect(dlg.getByLabel("部署名称")).toHaveValue("试试");

  // 换到「单节点」看一眼再换回来：两台服务器和勾的角色都还在（原来只剩 1 台、角色清空）
  await dlg.getByRole("radio", { name: "单节点" }).click();
  await expect(dlg.locator("[data-deploy-single]")).toBeVisible();
  await dlg.getByRole("radio", { name: "多机集群" }).click();
  await expect(dlg.locator("tr[data-node]")).toHaveCount(2);
  await expect(dlg.locator('tr[data-node="t-2"]').getByLabel("数据节点", { exact: true })).toBeChecked();
  await expect(dlg.getByLabel("t-2 的副本号")).toHaveValue("2");

  // 要用的服务器还不在连接里：在这个框上面直接新建（原来只能先取消、丢掉填了一半的东西）
  await dlg.getByRole("button", { name: "新建服务器…" }).click();
  const conn = page.getByRole("dialog", { name: "新建连接" });
  await expectOnTop(conn);
  await conn.getByPlaceholder("例如：生产-订单库").fill("t-3");
  await conn.getByPlaceholder("IP 或域名").fill("10.0.0.3");
  // 部署服务器固定是 SSH、不进分组：没有类型和分组这两个下拉框
  await expect(conn.locator("[data-deploy-server-note]")).toContainText("项目「默认」");
  await conn.locator("select").filter({ has: page.locator('option[value="key"]') }).selectOption("key");
  await conn.getByRole("button", { name: "浏览…" }).click();
  await conn.getByRole("button", { name: "保存" }).click();
  await expect(conn).toBeHidden();
  await expect(dlg.getByLabel("部署名称")).toHaveValue("试试");
  await expect(dlg.locator("[data-node-picker] select option")).toHaveText(["t-3（10.0.0.3）"]);
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  const detail = page.locator('[data-deployment="试试"]');
  // 悬停命令按钮：说明用应用自己的提示（原来挂在按钮外面那层上，自己的提示认不出来，只能等系统的慢提示）
  await detail.locator("[data-deploy-commands]").getByRole("button", { name: "安装", exact: true }).hover();
  await expect(page.getByRole("tooltip")).toContainText("校验 → 生成配置");
  // 靠窗口右边的按钮：提示整条都在窗口里（原来以按钮为中心，一半伸到窗口外面被切掉）
  await detail.getByRole("button", { name: "删除部署" }).hover();
  const tip = page.getByRole("tooltip");
  await expect(tip).toHaveText("删除部署");
  await expect(tip).toBeVisible();
  const box = (await tip.boundingBox())!;
  const vw = page.viewportSize()!.width;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(vw);
  // 四个字的提示就是一行（原来靠右边时被挤成一个字一行的窄条）
  expect(box.height).toBeLessThan(30);
  await page.mouse.move(300, 300);

  // 命令多的包可以把命令区收起来，把地方让给下面的进度和输出；记得住
  await detail.locator("[data-commands-toggle]").click();
  await expect(detail.locator("[data-deploy-commands]")).toHaveCount(0);
  await expect(detail.locator("[data-commands-toggle]")).toContainText("展开命令（");
  await closeDeploy(page);
  await openDeploy(page);
  await expect(detail.locator("[data-commands-toggle]")).toContainText("展开命令（");
  await expect(detail.locator("[data-deploy-commands]")).toHaveCount(0);
  await detail.locator("[data-commands-toggle]").click();
  await expect(detail.locator("[data-deploy-commands]")).toBeVisible();
});

test("部署：项目右键「导出…」——项目连同子项目里的部署、它们用到的服务器连接", async ({ page }) => {
  await newSshConn(page, "node-1", "10.0.0.11", "项目甲");
  await newSshConn(page, "node-2", "10.0.0.12", "项目乙");
  await openDeploy(page);
  await createDeployment(page, "甲的集群", [{ conn: "node-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }], "项目甲");
  await createDeployment(page, "乙的集群", [{ conn: "node-2", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }], "项目乙");
  await page.locator('[data-project-group="项目甲"]').getByRole("button", { name: /项目甲/ }).first().click({ button: "right" });
  await page.getByRole("menuitem", { name: "导出…" }).click();
  const dlg = page.getByRole("dialog", { name: "导出项目「项目甲」" });
  await expect(dlg.locator('[data-export-scope="project"]')).toContainText("部署用到的服务器连接");
  await dlg.getByRole("radio", { name: /用口令加密/ }).check();
  await dlg.locator('input[type="password"]').nth(0).fill("secret-1");
  await dlg.locator('input[type="password"]').nth(1).fill("secret-1");
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText(/已导出 1 个连接、0 个分组、1 个部署/)).toBeVisible();
  const b = (await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { backup: { scope: unknown; deployments: { name: string }[]; connections: { name: string }[]; projects: { name: string }[] } } }).__QIMEN_MOCK__.backup));
  expect(b.scope).toEqual({ kind: "project", id: expect.any(String) });
  expect(b.deployments.map((d) => d.name)).toEqual(["甲的集群"]);
  expect(b.connections.map((c) => c.name)).toEqual(["node-1"]);
  expect(b.projects.map((p) => p.name)).toEqual(["项目甲"]);
});

test("部署：证书直接用服务器上签好的 IP 证书；按网卡勾地址（多选的可选值从服务器上读）", async ({ page }) => {
  await newSshConn(page, "cert-1", "10.0.0.1");
  await openDeploy(page);
  await createDeployment(page, "带证书的", [{ conn: "cert-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  const detail = page.locator('[data-deployment="带证书的"]');

  // 「给 IP 签证书」：网卡的地址是到服务器上读出来的，勾几个就是几个（空格隔开）
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: { paramOptions: unknown[] } }).__QIMEN_MOCK__.paramOptions = [
      { value: "10.0.0.1", label: "网卡 eth0　10.0.0.1/24（内网，默认路由走这块）" },
      { value: "203.0.113.9", label: "网卡 eth1　203.0.113.9/28（公网）" },
      { value: "127.0.0.1", label: "本机回环" },
    ];
  });
  await detail.getByRole("button", { name: "给 IP 签证书" }).click();
  const cdlg = page.getByRole("dialog", { name: "给 IP 签证书" });
  const boxes = cdlg.locator('[data-multi="IPCERT_IPS"]');
  await expect(boxes.getByRole("checkbox")).toHaveCount(3);
  await boxes.getByLabel(/203\.0\.113\.9/).check();
  await boxes.getByLabel(/eth0/).check();
  await cdlg.getByRole("button", { name: "执行" }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  // 按列表的先后，不按勾的先后
  expect((await mock(page)).deployRuns!.at(-1)!).toMatchObject({ command: "ipcert", params: { IPCERT_IPS: "10.0.0.1 203.0.113.9" } });

  // 编辑部署：证书那一栏点一下，证书、私钥、CA 三项一起换成服务器上的
  await detail.getByRole("button", { name: "编辑" }).click();
  const dlg = page.getByRole("dialog", { name: /编辑部署/ });
  await dlg.locator('[data-use-ip-cert="TLS_CERT"]').click();
  await expect(dlg.getByLabel("TLS 证书", { exact: true })).toHaveValue("服务器上的 /etc/qimen/ip-cert/fullchain.pem");
  await expect(dlg.getByLabel("证书的私钥", { exact: true })).toHaveValue("服务器上的 /etc/qimen/ip-cert/server.key");
  await expect(dlg.getByLabel("CA 证书", { exact: true })).toHaveValue("服务器上的 /etc/qimen/ip-cert/ca.crt");
  await expect(dlg.locator("[data-use-ip-cert]")).toHaveCount(0);
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  const saved = (await mock(page)).deployments!.find((d) => d.name === "带证书的")!;
  expect(saved.params).toMatchObject({ TLS_CERT: "server:/etc/qimen/ip-cert/fullchain.pem", TLS_KEY: "server:/etc/qimen/ip-cert/server.key", TLS_CA: "server:/etc/qimen/ip-cert/ca.crt" });

  // 「不用了」：三项一起清掉
  await detail.getByRole("button", { name: "编辑" }).click();
  await dlg.getByRole("button", { name: "不用了" }).first().click();
  await expect(dlg.locator("[data-server-file]")).toHaveCount(0);
  await expect(dlg.locator("[data-use-ip-cert]")).toHaveCount(3);
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  const cleared = (await mock(page)).deployments!.find((d) => d.name === "带证书的")!;
  expect(cleared.params.TLS_CERT ?? "").toBe("");
  expect(cleared.params.TLS_CA ?? "").toBe("");
});

test("部署：服务之间走内网、对外给外网——选服务器时自动识别网卡填内网地址，内外网都能改", async ({ page }) => {
  await newSshConn(page, "nat-1", "203.0.113.5");
  await newSshConn(page, "nat-2", "8.8.8.8");
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__.nodeNetworks = {
      "nat-1": {
        lan: "192.168.1.10",
        nics: [
          { name: "eth0", address: "192.168.1.10", cidr: "192.168.1.10/24", private: true, default: true },
          { name: "eth1", address: "203.0.113.5", cidr: "203.0.113.5/28", private: false, default: false },
        ],
      },
    };
  });
  await openDeploy(page);
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  await dlg.getByLabel("部署名称").fill("内外网");
  const row = dlg.locator('tr[data-node="nat-1"]');
  const picker = dlg.locator("[data-node-picker] select");
  await picker.selectOption(await picker.locator("option").filter({ hasText: "nat-1（" }).first().getAttribute("value")!);
  await dlg.getByRole("button", { name: "添加服务器" }).click();
  await expect(row).toBeVisible();
  // 加上去就读了这台服务器的网卡：内网地址自动填成私有网段那张网卡的地址；外网地址不填（默认是连接地址）
  await expect(row.getByLabel("nat-1 的内网地址")).toHaveValue("192.168.1.10");
  await expect(row.getByLabel("nat-1 的外网地址")).toHaveValue("");
  await expect(row.getByLabel("nat-1 的外网地址")).toHaveAttribute("placeholder", "203.0.113.5");
  await expect(row.locator("[data-nic-line]")).toContainText("eth0 192.168.1.10（内网，默认路由）");
  await expect(row.locator("[data-nic-line]")).toContainText("eth1 203.0.113.5（公网）");
  expect((await mock(page)).nodeNetworkCalls).toEqual(["nat-1"]);

  // 点网卡上认出来的地址：公网的点进外网地址，内网的点进内网地址
  await row.locator('[data-nic="203.0.113.5"]').click();
  await expect(row.getByLabel("nat-1 的外网地址")).toHaveValue("203.0.113.5");
  await row.locator('[data-nic="192.168.1.10"]').click();
  await expect(row.getByLabel("nat-1 的内网地址")).toHaveValue("192.168.1.10");
  await row.getByLabel("数据节点", { exact: true }).check();
  await row.getByLabel("nat-1 的分片号").fill("1");
  await row.getByLabel("nat-1 的副本号").fill("1");
  await row.getByLabel("协调节点", { exact: true }).check();
  await row.getByLabel("nat-1 的Keeper 编号").fill("1");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  const saved = ((await mock(page)).deployments as unknown as { name: string; nodes: { address: string | null; publicAddress: string | null }[] }[]).find((d) => d.name === "内外网")!;
  expect(saved.nodes[0]).toMatchObject({ address: "192.168.1.10", publicAddress: "203.0.113.5" });

  // 执行：节点脚本拿到的是内网地址（服务之间一律用内网）
  const detail = page.locator('[data-deployment="内外网"]');
  await detail.getByRole("button", { name: "状态", exact: true }).click();
  await expect(runPanel(page)).toHaveAttribute("data-deploy-run", "ok");
  await expect(log(page)).toContainText("[nat-1] [status] 在 192.168.1.10 上执行");

  // 连接信息：给外面用的写外网地址，另列内网地址
  await detail.getByRole("button", { name: "连接信息", exact: true }).click();
  const info = page.getByRole("dialog", { name: "「内外网」的连接信息" });
  await expect(info.locator('[data-conn-row="HTTP 接口"]')).toContainText(/外网\s*http:\/\/203\.0\.113\.5:8123\s*nat-1/);
  await expect(info.locator('[data-conn-row="HTTP 接口"]')).toContainText(/内网\s*http:\/\/192\.168\.1\.10:8123\s*nat-1/);
  await info.getByText("关闭", { exact: true }).click();

  // 外网地址可以改（云主机的公网 IP 不在网卡上，要自己填）；改成和连接地址不同也能用
  await detail.getByRole("button", { name: "编辑部署" }).click();
  const edit = page.getByRole("dialog", { name: "编辑部署「内外网」" });
  await edit.getByLabel("nat-1 的外网地址").fill("198.51.100.7");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await detail.getByRole("button", { name: "连接信息", exact: true }).click();
  await expect(info.locator('[data-conn-row="HTTP 接口"]')).toContainText(/外网\s*http:\/\/198\.51\.100\.7:8123\s*nat-1/);
  await info.getByText("关闭", { exact: true }).click();

  // 单节点：也是内网 + 外网两个地址；换一台服务器会重新识别网卡
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: { nodeNetworks: Record<string, unknown> } }).__QIMEN_MOCK__.nodeNetworks["nat-2"] = {
      lan: "172.16.5.6",
      nics: [{ name: "eno1", address: "172.16.5.6", cidr: "172.16.5.6/16", private: true, default: true }],
    };
  });
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  const d2 = page.getByRole("dialog", { name: "新建部署" });
  await d2.getByLabel("部署名称").fill("单机内外网");
  await d2.getByRole("radio", { name: "单节点" }).click();
  const single = d2.locator("[data-deploy-single]");
  await expect(d2.getByLabel("内网地址")).toBeDisabled();
  await single.locator("select").selectOption({ label: "nat-1（203.0.113.5）" });
  await expect(d2.getByLabel("内网地址")).toHaveValue("192.168.1.10");
  await single.locator("select").selectOption({ label: "nat-2（8.8.8.8）" });
  // 换了服务器：上一个地址不带过来，填新那台的
  await expect(d2.getByLabel("内网地址")).toHaveValue("172.16.5.6");
  await expect(d2.getByLabel("外网地址")).toHaveValue("");
  await expect(d2.getByLabel("外网地址")).toHaveAttribute("placeholder", "8.8.8.8");
  await d2.getByLabel("外网地址").fill("1.1.1.1");
  await d2.getByRole("button", { name: "保存" }).click();
  await expect(d2).toBeHidden();
  const one = ((await mock(page)).deployments as unknown as { name: string; nodes: { address: string | null; publicAddress: string | null }[] }[]).find((d) => d.name === "单机内外网")!;
  expect(one.nodes[0]).toMatchObject({ address: "172.16.5.6", publicAddress: "1.1.1.1" });
});

test("部署：服务器按项目配置、绑定项目——不在连接树里，部署只能选本项目的；没配服务器不能新建；生产服务器自动按生产确认", async ({ page }) => {
  // 两个项目各一台服务器（配置服务器时项目自动建出来）
  await newSshConn(page, "other-1", "10.0.0.9", "别的项目");
  await newSshConn(page, "mine-1", "10.0.0.1", "我的项目");
  // 部署服务器不进连接树
  await expect(page.locator('[role="treeitem"]').filter({ hasText: "mine-1" })).toHaveCount(0);
  await expect(page.locator('[role="treeitem"]').filter({ hasText: "别的项目" })).toHaveCount(0);

  await openDeploy(page);
  const ws = workspace(page);

  // 新项目还没配服务器：能打开新建部署，但保存被拦下，说清要先配置服务器
  await ws.getByRole("button", { name: "新建项目" }).click();
  const np = page.getByRole("dialog", { name: "新建项目" });
  await np.getByLabel("项目名称").fill("空项目");
  await np.getByRole("button", { name: "确定" }).click();
  await ws.getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  await dlg.getByLabel("项目").fill("空项目");
  await dlg.getByLabel("部署名称").fill("不该建成的");
  await expect(dlg.locator("[data-no-servers]")).toContainText("还没有配置服务器");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByRole("alert")).toContainText("还没有配置服务器");
  await expect(dlg).toBeVisible();
  await dlg.getByRole("button", { name: "取消" }).click();

  // 我的项目：候选里只有本项目的服务器，别的项目的看不到
  await ws.getByRole("button", { name: "新建部署" }).first().click();
  const d2 = page.getByRole("dialog", { name: "新建部署" });
  await d2.getByLabel("项目").fill("我的项目");
  const picker = d2.locator("[data-node-picker] select");
  await expect(picker.locator("option")).toHaveText(["mine-1（10.0.0.1）"]);
  await d2.getByRole("button", { name: "取消" }).click();

  // 在项目的服务器对话框里加一台生产服务器：列表里标出来
  await addServer(page, "我的项目", "prod-1", "10.0.0.2", true);
  await page.locator('[data-project-group="我的项目"]').locator(":scope > div").first().getByRole("button", { name: "部署服务器" }).click();
  const srv = page.getByRole("dialog", { name: "部署服务器 · 我的项目" });
  await expect(srv.locator('[data-deploy-server="prod-1"]')).toContainText("生产环境");
  await expect(srv.locator('[data-deploy-server="mine-1"]')).toContainText("普通");
  await srv.getByText("关闭", { exact: true }).click();

  // 用生产服务器建一套部署（部署本身没勾生产）：安装也要先确认，确认框写明是生产环境、哪台、什么账号和地址
  await createDeployment(page, "生产库", [{ conn: "prod-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }], "我的项目");
  const detail = page.locator('[data-deployment="生产库"]');
  await detail.getByRole("button", { name: "安装" }).click();
  const confirm = page.getByRole("dialog", { name: "安装", exact: true });
  await expect(confirm).toContainText("【生产环境】生产库（1 台服务器：prod-1（root@10.0.0.2））");
  await expect(confirm).toContainText("prod-1 在连接设置里标着「生产环境」");
  await confirm.getByRole("button", { name: "取消" }).click();
});

test("部署：左侧列表能拖着换位置——项目在同一级里拖、部署在项目里拖，部署还能拖到别的项目（服务器绑定项目的照样拦下）", async ({ page }) => {
  await newSshConn(page, "dr-a", "10.0.0.1", "项目甲");
  await newSshConn(page, "dr-b", "10.0.0.2", "项目乙");
  await openDeploy(page);
  const one: NodePlan[] = [{ conn: "dr-a", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  const oneB: NodePlan[] = [{ conn: "dr-b", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }];
  await createDeployment(page, "甲一", one, "项目甲");
  await createDeployment(page, "甲二", one, "项目甲");
  await createDeployment(page, "乙一", oneB, "项目乙");
  // 草稿（还没选服务器）：可以挪到别的项目里
  await createDeployment(page, "草稿甲", [], "项目甲");
  const groups = page.locator("[data-project-group]");
  const groupNames = async () => (await groups.evaluateAll((els) => els.map((e) => e.getAttribute("data-project-group")))) ?? [];
  const rowNames = async (project: string) =>
    (await page.locator(`[data-project-group="${project}"] [data-deploy-row]`).evaluateAll((els) => els.map((e) => e.getAttribute("data-deploy-row")))) ?? [];
  const rowIn = (project: string, name: string) => page.locator(`[data-project-group="${project}"] [data-deploy-row="${name}"]`);
  const headerOf = (project: string) => page.locator(`[data-project-group="${project}"] > div`).first();
  expect(await groupNames()).toEqual(["项目甲", "项目乙"]);
  expect(await rowNames("项目甲")).toEqual(["甲一", "甲二", "草稿甲"]);
  expect(await rowNames("项目乙")).toEqual(["乙一"]);

  /** 从 from 拖到 to 的上半 / 下半；松手前确认指示线画在了该画的地方 */
  const drag = async (from: Locator, to: Locator, part: "top" | "bottom") => {
    const a = (await from.boundingBox())!;
    const b = (await to.boundingBox())!;
    await page.mouse.move(a.x + a.width / 2, a.y + a.height / 2);
    await page.mouse.down();
    await page.mouse.move(a.x + a.width / 2 + 12, a.y + a.height / 2 + 16, { steps: 3 });
    await page.mouse.move(b.x + b.width / 2, part === "top" ? b.y + 3 : b.y + b.height - 3, { steps: 8 });
    await expect(page.locator(`[data-drop-edge="${part}"]`)).toHaveCount(1);
    await page.mouse.up();
  };

  // 部署拖到另一套部署的前面 / 后面（同一个项目里）
  await drag(rowIn("项目甲", "甲二"), rowIn("项目甲", "甲一"), "top");
  await expect.poll(() => rowNames("项目甲")).toEqual(["甲二", "甲一", "草稿甲"]);
  await drag(rowIn("项目甲", "甲二"), rowIn("项目甲", "草稿甲"), "bottom");
  await expect.poll(() => rowNames("项目甲")).toEqual(["甲一", "草稿甲", "甲二"]);
  const sorts = (await mock(page)).deployments as unknown as { name: string; sort: number }[];
  // 存下来的先后（不是只在界面上排了一下）
  expect(Object.fromEntries(sorts.filter((d) => ["甲一", "草稿甲", "甲二"].includes(d.name)).map((d) => [d.name, d.sort]))).toEqual({ 甲一: 0, 草稿甲: 1, 甲二: 2 });

  // 部署拖到别的项目标题上 = 放到那个项目的最后
  await drag(rowIn("项目甲", "草稿甲"), headerOf("项目乙"), "bottom");
  await expect.poll(() => rowNames("项目乙")).toEqual(["乙一", "草稿甲"]);
  expect(await rowNames("项目甲")).toEqual(["甲一", "甲二"]);
  const moved = (await mock(page)).deployments as unknown as { name: string; project: string }[];
  expect(moved.find((d) => d.name === "草稿甲")!.project).toBe("项目乙");

  // 服务器属于原项目的部署拖不过去：和右键「移到项目」一样拦下并说明原因，原地不动
  await drag(rowIn("项目乙", "乙一"), headerOf("项目甲"), "bottom");
  await expect(page.locator("[data-deploy-list-error]")).toContainText("「dr-b」是项目「项目乙」的服务器，不能用到项目「项目甲」的部署里");
  expect(await rowNames("项目甲")).toEqual(["甲一", "甲二"]);
  expect(await rowNames("项目乙")).toEqual(["乙一", "草稿甲"]);

  // 项目拖到同级另一个项目的上面 / 下面；拖到列表空白处 = 放到最后
  await drag(headerOf("项目乙"), headerOf("项目甲"), "top");
  await expect.poll(groupNames).toEqual(["项目乙", "项目甲"]);
  // 拖完不会误触项目标题的点击（没有把项目收起）
  await expect(rowIn("项目甲", "甲一")).toBeVisible();
  await drag(headerOf("项目乙"), headerOf("项目甲"), "bottom");
  await expect.poll(groupNames).toEqual(["项目甲", "项目乙"]);
  // 空白处的落点指示线画在空白区顶上（edge 记的是 bottom，和项目标题下半部分一样 = 放到最后）
  await drag(headerOf("项目甲"), page.locator("[data-deploy-blank]"), "bottom");
  await expect.poll(groupNames).toEqual(["项目乙", "项目甲"]);
});

test("部署：命令只在某类站点下可用时按钮灰掉并写明原因；表单按所选类型只显示用得上的项", async ({ page }) => {
  await newSshConn(page, "node-1", "10.0.0.11");
  // 给演示包加一个「站点类型」（默认 proxy）、一个只在 static 时显示的参数、一条只在 static 时才能做的命令（和 Nginx 的「发布网站文件」一样）
  await page.evaluate(async () => {
    const ipc = (window as unknown as { __TAURI_INTERNALS__: { invoke: (cmd: string, args: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__;
    const packs = (await ipc.invoke("deploy_packs", {})) as { id: string; pack: { params: Record<string, unknown>[]; commands: Record<string, unknown>[] } }[];
    const ck = packs.find((e) => e.id === "clickhouse")!.pack;
    const base = { default: null, required: false, pattern: null, min: null, max: null, options: [], optionLabels: [], group: "站点", hint: null, generate: null, layouts: [], optionsFrom: null };
    ck.params.push({ ...base, key: "SITE_TYPE", label: "站点类型", type: "enum", default: "proxy", required: true, options: ["proxy", "static"], optionLabels: ["反向代理", "静态网站"] });
    ck.params.push({ ...base, key: "SITE_ROOT", label: "网站目录", type: "string", default: "", showWhen: { SITE_TYPE: ["static"] } });
    ck.commands.push({
      id: "publish",
      label: "发布网站文件",
      steps: ["status"],
      hint: "静态网站用",
      danger: false,
      confirm: null,
      params: [],
      onlyWhen: { SITE_TYPE: ["static"] },
      onlyWhenHint: "这个站点的类型不是「静态网站」，用不上网站文件。先点「编辑部署」把「站点类型」改成「静态网站」并保存",
    });
    (window as unknown as { __QIMEN_MOCK__: { deployPacks?: unknown } }).__QIMEN_MOCK__.deployPacks = packs;
  });
  await openDeploy(page);
  await workspace(page).getByRole("button", { name: "新建部署" }).first().click();
  const dlg = page.getByRole("dialog", { name: "新建部署" });
  // 默认是反向代理：看得到「站点类型」，看不到「网站目录」
  await expect(dlg.getByLabel("站点类型")).toHaveValue("proxy");
  await expect(dlg.getByLabel("网站目录")).toHaveCount(0);
  // 改成静态网站：「网站目录」出来了
  await dlg.getByLabel("站点类型").selectOption("static");
  await expect(dlg.getByLabel("网站目录")).toBeVisible();
  // 改回反向代理再保存：建一套反向代理站点
  await dlg.getByLabel("站点类型").selectOption("proxy");
  await dlg.getByLabel("部署名称").fill("反向代理站");
  await fillNodes(dlg, [{ conn: "node-1", roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }]);
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  const detail = page.locator('[data-deployment="反向代理站"]');
  const pub = detail.getByRole("button", { name: "发布网站文件" });
  // 按钮是灰的，包着它的那层（悬停提示）写着原因
  await expect(pub).toBeDisabled();
  await expect(pub).toHaveAttribute("data-command-blocked", "true");
  await expect(pub.locator("..")).toHaveAttribute("title", /不是「静态网站」.*编辑部署/);
  // 命令区下面也有一行写明为什么、该怎么办（不悬停、不点也看得到）
  const note = detail.locator('[data-command-blocked-note="publish"]');
  await expect(note).toBeVisible();
  await expect(note).toContainText("「发布网站文件」现在用不了：这个站点的类型不是「静态网站」");
  // 别的命令照常能点
  await expect(detail.getByRole("button", { name: "状态", exact: true })).toBeEnabled();
  // 后端也拦（模拟后端和真的后端一样）：就算绕过界面直接发起，还没开始就拒绝，原因就是那句提示
  const refusal = await page.evaluate(async (name) => {
    const ipc = (window as unknown as { __TAURI_INTERNALS__: { invoke: (cmd: string, args: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__;
    const list = (await ipc.invoke("deploy_list", {})) as { id: string; name: string }[];
    const dep = list.find((x) => x.name === name)!;
    try {
      await ipc.invoke("deploy_run", { request: { deployId: dep.id, runId: "run-x", command: "publish", params: {}, force: false, confirmed: false } });
      return null;
    } catch (e) {
      return e as { code?: string; message?: string };
    }
  }, "反向代理站");
  expect(refusal?.code).toBe("not_started");
  expect(refusal?.message).toContain("不是「静态网站」");

  // 把站点类型改成静态网站并保存：按钮能点了
  await detail.getByRole("button", { name: "编辑部署" }).click();
  const edit = page.getByRole("dialog", { name: /编辑部署/ });
  await expect(edit.getByLabel("网站目录")).toHaveCount(0);
  await edit.getByLabel("站点类型").selectOption("static");
  await expect(edit.getByLabel("网站目录")).toBeVisible();
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await expect(pub).toBeEnabled();
  await expect(pub).not.toHaveAttribute("data-command-blocked", "true");
  await expect(note).toHaveCount(0);
  await pub.click();
  await expect(runPanel(page)).toBeVisible();
});

test("部署：连接信息——每套先给一个「应用连这个」，每个接口 / 账号都直接列出来（不再折叠），没地址的内部账号和密钥也不漏，重复的合并，VIP 优先、节点直连折起来", async ({ page }) => {
  await newSshConn(page, "ci-1", "10.0.0.21", "连接信息");
  await newSshConn(page, "ci-2", "10.0.0.22", "连接信息");
  await newSshConn(page, "ci-3", "10.0.0.23", "连接信息");
  // 给演示包加几项没挂在连接点上的密码（内部密钥、配对的账号 / 密码、只属于别的部署方式的）和一条带「管理员账号」标签的连接点
  await page.evaluate(async () => {
    const ipc = (window as unknown as { __TAURI_INTERNALS__: { invoke: (cmd: string, args: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__;
    const packs = (await ipc.invoke("deploy_packs", {})) as { id: string; pack: { params: Record<string, unknown>[]; endpoints: Record<string, unknown>[] } }[];
    const ck = packs.find((e) => e.id === "clickhouse")!.pack;
    const base = { default: null, required: false, pattern: null, min: null, max: null, options: [], optionLabels: [], group: "账号", hint: null, generate: null, layouts: [], optionsFrom: null };
    ck.params.push({ ...base, key: "CLUSTER_SECRET", label: "集群节点间认证密钥", type: "password", generate: "alnum:16", hint: "节点之间互相认证用，自动生成即可" });
    ck.params.push({ ...base, key: "ROUTER_USER", label: "Router 账号", type: "string", default: "mysqlrouter" });
    ck.params.push({ ...base, key: "ROUTER_PASSWORD", label: "Router 账号密码", type: "password", generate: "password:24", hint: "留空会自动生成" });
    ck.params.push({ ...base, key: "AUTH_USER", label: "访问要输入的账号", type: "string", default: "", group: "访问控制" });
    ck.params.push({ ...base, key: "AUTH_PASSWORD", label: "访问要输入的密码", type: "password", generate: "alnum:16", group: "访问控制", hint: "填了上面的账号才用。留空自动生成" });
    ck.params.push({ ...base, key: "LOCAL_PW", label: "只在单机集群里的口令", type: "password", generate: "alnum:12", layouts: ["local"] });
    ck.params.push({ ...base, key: "PROXY_PW", label: "入口专用口令", type: "password", generate: "alnum:12" });
    ck.endpoints.push({ label: "管理接口（管理员账号）", kind: "console", scheme: "http", port: "${CH_HTTP_PORT}", path: null, on: ["ch"], layouts: [], user: "admin", password: "DEFAULT_PASSWORD", vip: null, when: null, unless: null, note: "超级管理员", badge: "管理员账号" });
    // 挂在连接点上、但只有「入口节点」才有的口令：没有入口的部署里它落到「其它账号和密钥」，有入口的在连接点那一行、不重复列
    ck.endpoints.push({ label: "入口专用接口", kind: "console", scheme: "http", port: "${CH_HTTP_PORT}", path: null, on: ["proxy"], layouts: [], user: "proxyadmin", password: "PROXY_PW", vip: null, when: null, unless: null, note: null, badge: "入口账号" });
    (window as unknown as { __QIMEN_MOCK__: { deployPacks?: unknown } }).__QIMEN_MOCK__.deployPacks = packs;
  });
  await openDeploy(page);
  const ch = (conn: string, replica: string, kid: string): NodePlan => ({ conn, roles: ["数据节点", "协调节点"], fields: { 分片号: "1", 副本号: replica, "Keeper 编号": kid } });
  await createDeployment(page, "双节点", [ch("ci-1", "1", "1"), ch("ci-2", "2", "2")], "连接信息");
  await createDeployment(page, "带入口", [ch("ci-1", "1", "1"), { conn: "ci-2", roles: ["入口节点"], fields: {} }], "连接信息");
  await createDeployment(page, "单机合并", [{ conn: "ci-3", roles: ["数据节点", "协调节点", "入口节点"], fields: { 分片号: "1", 副本号: "1", "Keeper 编号": "1" } }], "连接信息");

  const openTopo = async () => {
    await page.locator('[data-project-group="连接信息"]').locator(":scope > div").first().getByRole("button", { name: "架构拓扑图" }).click();
    const d = page.getByRole("dialog", { name: "「连接信息」的架构拓扑图" });
    await d.getByRole("tab", { name: "连接信息" }).click();
    return d;
  };
  let dlg = await openTopo();
  const info = dlg.locator("[data-conn-info]");

  // 双节点（只有数据节点）：主接口是 HTTP 接口，两台节点的地址都列出来；管理界面单独一行；没有其它接口
  const two = info.locator('[data-conn-deploy="双节点"]');
  const primary = two.locator("[data-conn-primary]");
  await expect(primary).toHaveAttribute("data-conn-row", "HTTP 接口");
  await expect(primary).toContainText("应用连这个");
  await expect(primary.locator("[data-conn-addr]")).toHaveText([/http:\/\/10\.0\.0\.21:8123.*ci-1/, /http:\/\/10\.0\.0\.22:8123.*ci-2/]);
  await expect(primary.locator("[data-conn-user]")).toHaveText("app");
  await expect(two.locator('[data-conn-row="网页查询界面"]')).toContainText("管理界面");
  await expect(two.locator('[data-conn-row="网页查询界面"] [data-conn-badge]')).toHaveText("管理界面");
  // 一个账号一行：清单里写了 badge 的（只读账号）直接列出来，标签写的就是哪种账号
  const ro = two.locator('[data-conn-row="只读账号接口"]');
  await expect(ro.locator("[data-conn-badge]")).toHaveText("只读账号");
  await expect(ro.locator("[data-conn-user]")).toHaveText("reader");
  await expect(two.locator("[data-conn-more]")).toHaveCount(0);
  // 清单里带 badge 的连接点（管理员账号）：标签就写「管理员账号」
  const adminRow = two.locator('[data-conn-row="管理接口（管理员账号）"]');
  await expect(adminRow.locator("[data-conn-badge]")).toHaveText("管理员账号");
  await expect(adminRow).toContainText("超级管理员");
  // 没挂在连接点上的密码参数也列出来（「其它账号和密钥」）：配对的账号显示出来（PASSWORD ↔ 同名的 USER 参数），没填账号的写明现在用不上，只属于别的部署方式的不列；
  // 挂在连接点上、但只有入口节点才有的「入口专用口令」，这里没有入口节点 → 落到这里，不漏
  const sec = two.locator("[data-conn-secrets]");
  await expect(sec.locator("[data-conn-secret]")).toHaveCount(4);
  await expect(sec.locator('[data-conn-secret="入口专用口令"] [data-conn-badge]')).toHaveText("密钥");
  await expect(two.locator('[data-conn-row="入口专用接口"]')).toHaveCount(0);
  const keyRow = sec.locator('[data-conn-secret="集群节点间认证密钥"]');
  await expect(keyRow.locator("[data-conn-badge]")).toHaveText("密钥");
  await expect(keyRow).toContainText("节点之间互相认证用");
  const routerRow = sec.locator('[data-conn-secret="Router 账号密码"]');
  await expect(routerRow.locator("[data-conn-badge]")).toHaveText("账号");
  await expect(routerRow.locator("[data-conn-user]")).toHaveText("mysqlrouter");
  await expect(sec.locator('[data-conn-secret="访问要输入的密码"]')).toContainText("还没有填「访问要输入的账号」，这个现在用不上");
  await expect(sec.locator('[data-conn-secret="只在单机集群里的口令"]')).toHaveCount(0);
  // 复制密码：复制的是部署里保存的那个，不在界面上显示
  await routerRow.getByRole("button", { name: "复制密码" }).click();
  await expect(info.locator("[data-conn-note]")).toContainText("已复制「双节点」的「Router 账号密码」");
  const copied = await mock(page);
  const twoDep = copied.deployments!.find((d) => d.name === "双节点")!;
  expect(copied.clipboard).toBe(copied.deploySecrets![twoDep.id].ROUTER_PASSWORD);
  await expect(two).not.toContainText(copied.clipboard!);
  // 「复制全部」的文字版里也有这一段（不含密码）
  await info.getByRole("button", { name: "复制全部（不含密码）" }).click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { clipboard: string } }).__QIMEN_MOCK__.clipboard))
    .toContain("其它账号和密钥");
  const allText = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { clipboard: string } }).__QIMEN_MOCK__.clipboard);
  expect(allText).toContain("Router 账号密码（账号：mysqlrouter）");

  // 带入口（没有 VIP）：主接口是入口；节点直连的 HTTP 接口（同一个业务账号）直接列在下面，不用点开
  const viaProxy = info.locator('[data-conn-deploy="带入口"]');
  await expect(viaProxy.locator("[data-conn-primary]")).toHaveAttribute("data-conn-row", "HTTP 接口（入口）");
  await expect(viaProxy.locator("[data-conn-primary]")).toContainText("http://10.0.0.22:8123");
  await expect(viaProxy.locator("[data-conn-more]")).toHaveCount(0);
  await expect(viaProxy.locator('[data-conn-row="HTTP 接口"]')).toContainText("http://10.0.0.21:8123");
  await expect(viaProxy.locator('[data-conn-row="HTTP 接口"] [data-conn-badge]')).toHaveText("服务接口");
  // 有入口节点的部署：挂在入口节点上的账号在连接点那一行列出来（带标签），不会又出现在「其它账号和密钥」里
  await expect(viaProxy.locator('[data-conn-row="入口专用接口"] [data-conn-badge]')).toHaveText("入口账号");
  await expect(viaProxy.locator('[data-conn-row="入口专用接口"] [data-conn-user]')).toHaveText("proxyadmin");
  await expect(viaProxy.locator('[data-conn-secret="入口专用口令"]')).toHaveCount(0);

  // 单机合并：同一台机器上既是数据节点又是入口节点，「HTTP 接口」和「HTTP 接口（入口）」地址、端口、账号完全一样 → 只留一行
  const one = info.locator('[data-conn-deploy="单机合并"]');
  await expect(one.locator('[data-conn-row="HTTP 接口（入口）"]')).toHaveCount(0);
  await expect(one.locator('[data-conn-row="HTTP 接口"]')).toHaveCount(1);
  await expect(one.locator("[data-conn-primary]")).toHaveAttribute("data-conn-row", "HTTP 接口");
  await expect(one.locator("[data-conn-more]")).toHaveCount(0);
  await page.screenshot({ path: "e2e/shots/21b-deploy-conn-info-arranged.png" });
  await dlg.getByRole("button", { name: "关闭" }).click();

  // 给「带入口」填上 VIP：主接口显示 VIP，节点直连的地址折起来（点开才看得到）
  await page.locator('[data-deploy-row="带入口"]').click();
  await page.locator('[data-deployment="带入口"]').getByRole("button", { name: "编辑部署" }).click();
  const edit = page.getByRole("dialog", { name: "编辑部署「带入口」" });
  await edit.getByLabel("VIP 地址").fill("10.0.0.100");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  dlg = await openTopo();
  const viaVip = dlg.locator('[data-conn-deploy="带入口"]');
  const vipPrimary = viaVip.locator("[data-conn-primary]");
  await expect(vipPrimary.locator('[data-conn-addr="VIP"]')).toContainText("http://10.0.0.100:8123");
  await expect(vipPrimary.locator("[data-conn-addr]")).toHaveCount(1);
  await expect(viaVip.locator("[data-conn-direct]")).toContainText("各节点直连（1 个地址）");
  await viaVip.locator("[data-conn-direct]").click();
  await expect(vipPrimary.locator("[data-conn-addr]")).toHaveCount(2);
  await expect(vipPrimary.locator("[data-conn-addr]").nth(1)).toContainText("http://10.0.0.22:8123");
  await dlg.getByRole("button", { name: "关闭" }).click();
});
