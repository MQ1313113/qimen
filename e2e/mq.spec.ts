// 工具 › MQ 调试：连接设置、订阅、发布、收消息、断开、保存的连接。
import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type MqMock = {
  sessions: Record<string, { config: Record<string, unknown>; kind: string; clientId: string; subs: Record<string, unknown> }>;
  connects: Record<string, unknown>[];
  published: { topic: string; payload: string; format: string; qos: number; retain: boolean; exchange?: string; tag?: string; key?: string }[];
  subscribed: { topic: string; qos: number; tag?: string }[];
  unsubscribed: { topic: string }[];
  disconnected: string[];
};
type M = { mq?: MqMock; [k: string]: unknown };

const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
const setMock = (page: Page, patch: Record<string, unknown>) =>
  page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__, p), patch);
const mq = async (page: Page) => (await mock(page)).mq!;

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const sw = (page: Page) => page.locator("[data-workspace-switch]");
async function openMq(page: Page) {
  await sw(page).getByRole("button", { name: "工具", exact: true }).click();
  await sw(page).getByRole("button", { name: "MQ 调试", exact: true }).click();
  await expect(page.locator("[data-mq-workspace]")).toBeVisible();
}
const status = (page: Page) => page.locator("[data-mq-status]");
const connect = async (page: Page) => {
  await page.locator("[data-mq-connect]").click();
  await expect(status(page)).toHaveAttribute("data-mq-status", "connected");
};

test("MQ：连接、订阅、发布、收到消息、HEX 显示、暂停 / 搜索 / 清空、断开", async ({ page }) => {
  await openMq(page);
  await expect(status(page)).toHaveAttribute("data-mq-status", "disconnected");
  // 没连上时发布按钮是灰的
  await expect(page.locator("[data-mq-pub-send]")).toBeDisabled();
  await expect(page.locator("[data-mq-empty]")).toContainText("还没有消息");

  // 连接设置：服务器地址带 mqtt:// 前缀会被拆开；TLS 跟着端口走
  const host = page.locator("[data-mq-host]");
  await host.fill("broker.example.com");
  await expect(page.locator("[data-mq-port]")).toHaveValue("1883");
  await page.getByLabel("用户名", { exact: true }).fill("app");
  await page.getByLabel("密码", { exact: true }).fill("secret");
  await setMock(page, { mqEcho: true });
  await connect(page);
  // 连上之后表单收起，顶栏显示协议和客户端 ID
  await expect(page.locator("[data-mq-form]")).toHaveCount(0);
  await expect(page.locator("[data-mq-info]")).toContainText("MQTT 3.1.1");
  await expect(page.locator("[data-mq-info]")).toContainText("客户端 qimen-");
  const first = (await mq(page)).connects[0];
  expect(first).toMatchObject({ host: "broker.example.com", port: 1883, username: "app", password: "secret", version: 4, tls: false, keepAlive: 60, cleanSession: true });
  // 连上之后设置锁住
  await page.locator("[data-mq-toggle-form]").click();
  await expect(page.locator("[data-mq-form]")).toBeVisible();
  await expect(page.locator("[data-mq-host]")).toBeDisabled();
  await page.locator("[data-mq-toggle-form]").click();

  // 订阅（带通配符、QoS 1），连上时马上发给服务器
  await page.locator("[data-mq-sub-topic]").fill("sensors/+/temp");
  await page.getByLabel("订阅 QoS").selectOption("1");
  await page.locator("[data-mq-sub-add]").click();
  const sub = page.locator('[data-mq-sub="sensors/+/temp"]');
  await expect(sub).toContainText("Q1");
  await expect(sub.locator("[data-mq-sub-state]")).toHaveAttribute("data-mq-sub-state", "ok");
  expect((await mq(page)).subscribed).toEqual([expect.objectContaining({ topic: "sensors/+/temp", qos: 1 })]);
  // 同一个主题不能重复订阅
  await page.locator("[data-mq-sub-topic]").fill("sensors/+/temp");
  await page.locator("[data-mq-sub-add]").click();
  await expect(page.locator("[data-mq-sub-error]")).toContainText("已经在订阅列表里");

  // 发布：自己的那条（发）+ 服务器回送的那条（收）
  await page.locator("[data-mq-pub-topic]").fill("sensors/1/temp");
  await page.locator("[data-mq-pub-payload]").fill('{"t":23.5}');
  await page.getByLabel("发布 QoS").selectOption("1");
  await page.getByText("保留消息（Retain）").click();
  await page.locator("[data-mq-pub-send]").click();
  await expect(page.locator('[data-mq-msg="out"]')).toHaveCount(1);
  await expect(page.locator('[data-mq-msg="in"]')).toHaveCount(1);
  const out = page.locator('[data-mq-msg="out"]');
  await expect(out.locator("[data-mq-msg-topic]")).toHaveText("sensors/1/temp");
  await expect(out).toContainText("QoS 1");
  await expect(out).toContainText("RETAIN");
  await expect(out.locator("[data-mq-msg-payload]")).toHaveText('{\n  "t": 23.5\n}');
  // 收到的消息匹配订阅，计数 +1
  await expect(sub.locator("[data-mq-sub-count]")).toHaveText("1 条");
  expect((await mq(page)).published[0]).toMatchObject({ topic: "sensors/1/temp", payload: '{"t":23.5}', format: "json", qos: 1, retain: true });

  // HEX 显示：内容是 UTF-8 字节
  await page.getByText("HEX 显示").click();
  await expect(out.locator("[data-mq-msg-payload]")).toHaveText("7b 22 74 22 3a 32 33 2e 35 7d");
  await page.getByText("HEX 显示").click();
  // 不是 JSON 的内容不格式化
  await page.locator("[data-mq-pub-payload]").fill("plain hello");
  await page.locator("[data-mq-pub-send]").click();
  await expect(page.locator('[data-mq-msg="out"]').nth(1).locator("[data-mq-msg-payload]")).toHaveText("plain hello");

  // 搜索
  await page.locator("[data-mq-search]").fill("plain");
  await expect(page.locator("[data-mq-msg]")).toHaveCount(2); // 发 + 收 各一条
  await expect(page.locator("[data-mq-msg-count]")).toContainText("共 2 条");
  await page.locator("[data-mq-search]").fill("nothing-here");
  await expect(page.locator("[data-mq-empty]")).toContainText("没有匹配的消息");
  await page.locator("[data-mq-search]").fill("");

  // 暂停：新消息先攒着，继续之后才出现
  await page.locator("[data-mq-pause]").click();
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { mqDeliver: (t: string, x: string) => void } }).__QIMEN_MOCK__.mqDeliver("sensors/2/temp", "42"));
  await expect(page.locator("[data-mq-msg-count]")).toContainText("已暂停，暂存 1 条");
  await expect(page.locator('[data-mq-msg="in"]')).toHaveCount(2);
  await page.locator("[data-mq-pause]").click();
  await expect(page.locator('[data-mq-msg="in"]')).toHaveCount(3);
  await expect(page.locator('[data-mq-msg="in"]').last().locator("[data-mq-msg-payload]")).toHaveText("42");

  // 取消订阅
  await sub.getByTitle("取消订阅").click();
  await expect(page.locator('[data-mq-sub="sensors/+/temp"]')).toHaveCount(0);
  expect((await mq(page)).unsubscribed).toEqual([expect.objectContaining({ topic: "sensors/+/temp" })]);

  // 清空
  await page.locator("[data-mq-clear]").click();
  await expect(page.locator("[data-mq-empty]")).toBeVisible();

  // 断开：告诉后端，状态回到未连接
  const sid = Object.keys((await mq(page)).sessions)[0];
  await page.locator("[data-mq-disconnect]").click();
  await expect(status(page)).toHaveAttribute("data-mq-status", "disconnected");
  await expect.poll(async () => (await mq(page)).disconnected).toContain(sid);
  await expect(page.locator("[data-mq-connect]")).toBeVisible();
});

test("MQ：连接失败、订阅被拒、服务器断开、MQTT 5.0 和 TLS", async ({ page }) => {
  await openMq(page);
  // 连接失败：原因显示在顶栏下面，表单还在
  await setMock(page, { mqFail: "连接被拒绝：服务器没有在 1883 端口上监听" });
  await page.locator("[data-mq-connect]").click();
  await expect(page.locator("[data-mq-connect-error]")).toContainText("连接被拒绝：服务器没有在 1883 端口上监听");
  await expect(status(page)).toHaveAttribute("data-mq-status", "disconnected");
  await expect(page.locator("[data-mq-form]")).toBeVisible();
  await setMock(page, { mqFail: undefined });

  // MQTT 5.0 + TLS：端口自动换成 8883，多出「校验证书」和「CA 证书」
  await page.getByLabel("MQTT 版本").selectOption("5");
  await page.getByText("使用 TLS").click();
  await expect(page.locator("[data-mq-port]")).toHaveValue("8883");
  await expect(page.getByText("校验证书")).toBeVisible();
  await page.getByLabel("CA 证书", { exact: true }).fill("~/certs/ca.pem");
  await connect(page);
  await expect(page.locator("[data-mq-info]")).toContainText("MQTT 5.0");
  expect((await mq(page)).connects.at(-1)).toMatchObject({ version: 5, tls: true, tlsVerify: true, tlsCaPath: "~/certs/ca.pem", port: 8883 });

  // 订阅被服务器拒绝：原因写在订阅列表上面，那一行标「失败」
  await setMock(page, { mqSubDeny: true });
  await page.locator("[data-mq-sub-topic]").fill("admin/#");
  await page.locator("[data-mq-sub-add]").click();
  await expect(page.locator("[data-mq-sub-error]")).toContainText("服务器拒绝订阅（没有权限订阅这个主题）");
  await expect(page.locator('[data-mq-sub="admin/#"] [data-mq-sub-state]')).toHaveAttribute("data-mq-sub-state", "error");
  await setMock(page, { mqSubDeny: undefined });

  // 发布失败：原因显示在发布按钮上面
  await page.locator("[data-mq-pub-topic]").fill("a/b");
  await setMock(page, { mqPubFail: "服务器没有接受这次发布：没有权限" });
  await page.locator("[data-mq-pub-send]").click();
  await expect(page.locator("[data-mq-pub-error]")).toContainText("服务器没有接受这次发布：没有权限");
  await setMock(page, { mqPubFail: undefined });

  // 服务器主动断开：状态回到未连接，说明原因
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { mqDrop: (r?: string) => void } }).__QIMEN_MOCK__.mqDrop("服务器正在关闭"));
  await expect(status(page)).toHaveAttribute("data-mq-status", "disconnected");
  await expect(page.locator("[data-mq-closed]")).toContainText("连接已断开：服务器正在关闭");
});

test("MQ：保存多个连接、刷新还在、删除要确认", async ({ page }) => {
  await openMq(page);
  // 默认有一个「本地 MQTT」
  await expect(page.locator('[data-mq-profile="本地 MQTT"]')).toBeVisible();

  // 新建：名称、地址（带 mqtts:// 会拆出主机、端口并打开 TLS）
  await page.locator("[data-mq-new]").click();
  await page.getByLabel("名称", { exact: true }).fill("测试服务器");
  await page.locator("[data-mq-host]").fill("mqtts://mq.example.com:8884");
  await expect(page.locator("[data-mq-port]")).toHaveValue("8884");
  await expect(page.locator("[data-mq-form]").getByRole("checkbox", { name: "使用 TLS" })).toBeChecked();
  // 订阅先加一个（没连也记着，连上自动订阅）
  await page.locator("[data-mq-sub-topic]").fill("devices/#");
  await page.locator("[data-mq-sub-add]").click();
  await expect(page.locator('[data-mq-sub="devices/#"]')).toBeVisible();
  // 切回默认连接再切回来：保存的值都在
  await page.locator('[data-mq-profile="本地 MQTT"]').click();
  await expect(page.getByLabel("名称", { exact: true })).toHaveValue("本地 MQTT");
  await page.locator('[data-mq-profile="测试服务器"]').click();
  await expect(page.locator("[data-mq-host]")).toHaveValue("mq.example.com");

  // 刷新页面后：连接和订阅都还在；进 MQ 调试回到上次那个连接
  await page.reload();
  await sw(page).getByRole("button", { name: "工具", exact: true }).click();
  await expect(page.locator("[data-mq-workspace]")).toBeVisible();
  await expect(page.locator('[data-mq-profile="测试服务器"]')).toBeVisible();
  await expect(page.getByLabel("名称", { exact: true })).toHaveValue("测试服务器");
  await expect(page.locator('[data-mq-sub="devices/#"]')).toBeVisible();
  await setMock(page, { mqEcho: true });
  // 连上之后自动订阅保存的主题
  await connect(page);
  await expect.poll(async () => (await mq(page)).subscribed).toEqual([expect.objectContaining({ topic: "devices/#", qos: 0 })]);

  // 删除：先确认，取消不删，确认才删
  await page.locator('[data-mq-profile="测试服务器"]').getByTitle("删除这个连接").click();
  await expect(page.getByText("删除这个连接？")).toBeVisible();
  await page.getByRole("button", { name: "取消", exact: true }).click();
  await expect(page.locator('[data-mq-profile="测试服务器"]')).toBeVisible();
  await page.locator('[data-mq-profile="测试服务器"]').getByTitle("删除这个连接").click();
  await page.locator('[role="dialog"]').getByRole("button", { name: "删除", exact: true }).click();
  await expect(page.locator('[data-mq-profile="测试服务器"]')).toHaveCount(0);
  await expect(page.locator('[data-mq-profile="本地 MQTT"]')).toBeVisible();
  // 删掉正在用的连接会先断开
  await expect.poll(async () => (await mq(page)).disconnected.length).toBeGreaterThan(0);
  await expect(status(page)).toHaveAttribute("data-mq-status", "disconnected");
});

test("MQ：RabbitMQ（AMQP）—— 类型切换、队列订阅、路由键 / 交换机发布、消息详情、提醒", async ({ page }) => {
  await openMq(page);
  const bind = (patch: Record<string, unknown>) =>
    page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__, p), patch);
  // 切成 RabbitMQ：端口、默认账号、虚拟主机跟着换，MQTT 才有的字段不显示
  await page.getByLabel("类型").selectOption("rabbitmq");
  await expect(page.locator("[data-mq-port]")).toHaveValue("5672");
  await expect(page.getByLabel("用户名", { exact: true })).toHaveValue("guest");
  await expect(page.getByLabel("密码", { exact: true })).toHaveValue("guest");
  await expect(page.locator("[data-mq-vhost]")).toHaveValue("/");
  await expect(page.getByLabel("MQTT 版本")).toHaveCount(0);
  await expect(page.getByLabel("订阅 QoS")).toHaveCount(0);
  // TLS 端口跟着变；地址里带 amqp:// 也能拆，协议名用 amqp
  await page.getByText("使用 TLS").click();
  await expect(page.locator("[data-mq-port]")).toHaveValue("5671");
  await page.getByText("使用 TLS").click();
  await expect(page.locator("[data-mq-port]")).toHaveValue("5672");
  await page.locator("[data-mq-host]").fill("amqp://rabbit.example.com");
  await expect(page.locator("[data-mq-host]")).toHaveValue("rabbit.example.com");
  await expect(page.locator("[data-mq-profile]").first()).toContainText("amqp://rabbit.example.com:5672");

  await bind({ mqEcho: true, mqBindTo: "orders" });
  await connect(page);
  await expect(page.locator("[data-mq-info]")).toContainText("AMQP 0-9-1");
  await expect(page.locator("[data-mq-info]")).toContainText("RabbitMQ 4.4.2 (mock)");
  await expect(page.locator("[data-mq-info]")).toContainText("虚拟主机 /");
  expect((await mq(page)).connects[0]).toMatchObject({ kind: "rabbitmq", host: "rabbit.example.com", port: 5672, username: "guest", password: "guest", vhost: "/", tls: false });

  // 订阅队列（不需要 QoS）
  await page.getByLabel("订阅队列").fill("orders");
  await page.locator("[data-mq-sub-add]").click();
  const sub = page.locator('[data-mq-sub="orders"]');
  await expect(sub.locator("[data-mq-sub-state]")).toHaveAttribute("data-mq-sub-state", "ok");
  expect((await mq(page)).subscribed).toEqual([expect.objectContaining({ topic: "orders", qos: 0 })]);

  // 服务器发来的提醒：显示在顶上，可以关掉
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { mqNotice: (t: string) => void } }).__QIMEN_MOCK__.mqNotice("队列 orders 有 12 条积压"));
  await expect(page.locator("[data-mq-notice]")).toContainText("队列 orders 有 12 条积压");
  await page.locator("[data-mq-notice]").getByTitle("关闭提示").click();
  await expect(page.locator("[data-mq-notice]")).toHaveCount(0);

  // 路由键不能为空
  await page.locator("[data-mq-pub-send]").click();
  await expect(page.locator("[data-mq-pub-error]")).toContainText("路由键不能为空");

  // 默认交换机：路由键 = 队列名
  await page.getByLabel("路由键").fill("orders");
  await page.locator("[data-mq-pub-payload]").fill('{"id":1}');
  await page.locator("[data-mq-pub-send]").click();
  const out = page.locator('[data-mq-msg="out"]');
  await expect(out).toHaveCount(1);
  await expect(out.locator("[data-mq-msg-detail]")).toContainText("交换机 (默认)");
  await expect(out.locator("[data-mq-msg-detail]")).toContainText("路由键 orders");
  await expect(out.locator("[data-mq-msg-detail]")).toContainText("队列 orders");
  await expect(out).not.toContainText("RETAIN");
  await expect(out).not.toContainText("QoS");
  // 收到的消息：队列名匹配订阅，计数 +1；详情写着队列和投递标签
  const inc = page.locator('[data-mq-msg="in"]');
  await expect(inc).toHaveCount(1);
  await expect(inc.locator("[data-mq-msg-topic]")).toHaveText("orders");
  await expect(inc.locator("[data-mq-msg-detail]")).toContainText("队列 orders");
  await expect(inc.locator("[data-mq-msg-detail]")).toContainText("投递标签");
  await expect(sub.locator("[data-mq-sub-count]")).toHaveText("1 条");
  expect((await mq(page)).published[0]).toMatchObject({ topic: "orders", exchange: "", payload: '{"id":1}' });

  // 指定交换机：消息投到绑定的队列，路由键单独记下
  await page.locator("[data-mq-pub-exchange]").fill("events");
  await page.getByLabel("路由键").fill("order.created");
  await page.locator("[data-mq-pub-payload]").fill("created");
  await page.locator("[data-mq-pub-send]").click();
  await expect(out).toHaveCount(2);
  await expect(out.nth(1).locator("[data-mq-msg-detail]")).toContainText("交换机 events");
  await expect(out.nth(1).locator("[data-mq-msg-detail]")).toContainText("路由键 order.created");
  await expect(page.locator('[data-mq-msg="in"]')).toHaveCount(2);
  expect((await mq(page)).published[1]).toMatchObject({ topic: "order.created", exchange: "events" });

  // 没有队列可路由：原因显示在发布按钮上面
  await page.locator("[data-mq-pub-exchange]").fill("");
  await bind({ mqUnroutable: true });
  await page.locator("[data-mq-pub-send]").click();
  await expect(page.locator("[data-mq-pub-error]")).toContainText("消息没有路由到任何队列");
  await expect(out).toHaveCount(2);
});

test("MQ：RocketMQ —— 标签 / 键、按标签过滤订阅；EMQX 仍是 MQTT", async ({ page }) => {
  await openMq(page);
  // RocketMQ：没有用户名 / 密码 / TLS，只有消费组；端口 9876
  await page.getByLabel("类型").selectOption("rocketmq");
  await expect(page.locator("[data-mq-port]")).toHaveValue("9876");
  await expect(page.locator("[data-mq-group]")).toHaveValue("qimen-debug");
  await expect(page.getByLabel("用户名", { exact: true })).toHaveCount(0);
  await expect(page.getByText("使用 TLS")).toHaveCount(0);
  await expect(page.locator("[data-mq-pub-exchange]")).toHaveCount(0);
  await page.locator("[data-mq-host]").fill("rocket.example.com");
  await expect(page.locator("[data-mq-profile]").first()).toContainText("rocketmq://rocket.example.com:9876");

  await setMock(page, { mqEcho: true });
  await connect(page);
  await expect(page.locator("[data-mq-info]")).toContainText("RocketMQ · NameServer rocket.example.com:9876 · 消费组 qimen-debug");
  expect((await mq(page)).connects.at(-1)).toMatchObject({ kind: "rocketmq", host: "rocket.example.com", port: 9876, group: "qimen-debug", tls: false });

  // 订阅：标签填 t2，列表里写着标签
  await page.getByLabel("订阅主题").fill("orders-topic");
  await page.locator("[data-mq-sub-tag]").fill("t2");
  await page.locator("[data-mq-sub-add]").click();
  const sub = page.locator('[data-mq-sub="orders-topic"]');
  await expect(sub.locator("[data-mq-sub-tag-label]")).toHaveText("标签 t2");
  await expect(sub.locator("[data-mq-sub-state]")).toHaveAttribute("data-mq-sub-state", "ok");
  expect((await mq(page)).subscribed).toEqual([expect.objectContaining({ topic: "orders-topic", qos: 0, tag: "t2" })]);

  // 发布：带标签 t1 —— 自己这边记下来，订阅只要 t2，不送回来
  await page.getByLabel("发布主题").fill("orders-topic");
  await page.locator("[data-mq-pub-tag]").fill("t1");
  await page.locator("[data-mq-pub-key]").fill("k1");
  await page.locator("[data-mq-pub-payload]").fill("one");
  await page.locator("[data-mq-pub-send]").click();
  const out = page.locator('[data-mq-msg="out"]');
  await expect(out).toHaveCount(1);
  await expect(out.locator("[data-mq-msg-detail]")).toContainText("标签 t1");
  await expect(out.locator("[data-mq-msg-detail]")).toContainText("键 k1");
  await expect(out.locator("[data-mq-msg-detail]")).toContainText("队列 0");
  await expect(out.locator("[data-mq-msg-detail]")).toContainText("msgId");
  await expect(out).not.toContainText("RETAIN");
  await page.waitForTimeout(150);
  await expect(page.locator('[data-mq-msg="in"]')).toHaveCount(0);

  // 发布：带标签 t2 —— 订阅匹配，收到；详情写着标签
  await page.locator("[data-mq-pub-tag]").fill("t2");
  await page.locator("[data-mq-pub-key]").fill("order-1");
  await page.locator("[data-mq-pub-payload]").fill("two");
  await page.locator("[data-mq-pub-send]").click();
  const inc = page.locator('[data-mq-msg="in"]');
  await expect(inc).toHaveCount(1);
  await expect(inc.locator("[data-mq-msg-payload]")).toHaveText("two");
  await expect(inc.locator("[data-mq-msg-detail]")).toContainText("标签 t2");
  await expect(inc.locator("[data-mq-msg-detail]")).toContainText("队列 0");
  await expect(sub.locator("[data-mq-sub-count]")).toHaveText("1 条");
  expect((await mq(page)).published.at(-1)).toMatchObject({ topic: "orders-topic", tag: "t2", key: "order-1", payload: "two" });

  // 提醒条（RocketMQ 拉取出问题时的「提醒」走同一个口）
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { mqNotice: (t: string) => void } }).__QIMEN_MOCK__.mqNotice("拉取消息失败（orders-topic 队列 0 拉不了消息）"));
  await expect(page.locator("[data-mq-notice]")).toContainText("orders-topic");
  await page.locator("[data-mq-disconnect]").click();
  await expect(page.locator("[data-mq-notice]")).toHaveCount(0);
  await expect(status(page)).toHaveAttribute("data-mq-status", "disconnected");

  // EMQX 还是 MQTT：字段、端口照旧，只是把类型记成 emqx（连接后设置是收起的，先展开）
  await page.locator("[data-mq-toggle-form]").click();
  await page.getByLabel("类型").selectOption("emqx");
  await expect(page.locator("[data-mq-port]")).toHaveValue("1883");
  await expect(page.locator("[data-mq-group]")).toHaveCount(0);
  await expect(page.getByLabel("MQTT 版本")).toBeVisible();
  await page.locator("[data-mq-host]").fill("emqx.example.com");
  await connect(page);
  await expect(page.locator("[data-mq-info]")).toContainText("MQTT 3.1.1");
  expect((await mq(page)).connects.at(-1)).toMatchObject({ kind: "emqx", host: "emqx.example.com", port: 1883 });
});
