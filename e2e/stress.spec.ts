import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 压测工作区：一个三级菜单「整机模拟压测」，共用 Broker 和 A 板参数，下面按步骤切 ① 整机模拟（A 板参数面板、B 板状态、云端调试、运行中改参数）、② 并发压测（N 台假设备连 MQTT —— 用同一套 A 板参数、统计、曲线、日志、停止）、切走再回来状态还在
const mock = (page: Page) => page.evaluate(() => JSON.parse(JSON.stringify((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, (k, v) => (k === "events" || v instanceof Set ? undefined : v))) as Record<string, unknown>);
const setMock = (page: Page, patch: Record<string, unknown>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: object }).__QIMEN_MOCK__, p), patch);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const ws = (page: Page) => page.locator("[data-stress-workspace]");
const openStress = (page: Page) => (async () => { await page.locator("[data-workspace-switch]").getByRole("button", { name: "工具", exact: true }).click(); await page.locator("[data-workspace-switch]").getByRole("button", { name: "压测", exact: true }).click(); })();
const backToConn = (page: Page) => (async () => { await page.locator("[data-workspace-switch]").getByRole("button", { name: "服务器", exact: true }).click(); await page.locator("[data-workspace-switch]").getByRole("button", { name: "连接", exact: true }).click(); })();
const pageOf = (page: Page, name: "load" | "device") => page.locator(`[data-stress-page="${name}"]`);
const step = (page: Page, name: "load" | "device") => ws(page).locator(`[data-stress-step="${name}"]`).click();

test("压测：并发测试——MAC 范围、校验、开始后在线数上涨并画出曲线、停止、清空", async ({ page }) => {
  await openStress(page);
  await expect(ws(page)).toBeVisible();
  await expect.poll(() => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { windowTitle?: string } }).__QIMEN_MOCK__.windowTitle)).toBe("压测 — Qimen");
  // 左侧只有一个三级菜单「整机模拟压测」；默认停在第一步「整机模拟」
  await expect(ws(page).getByRole("navigation", { name: "压测" }).getByRole("button")).toHaveCount(1);
  await expect(ws(page).getByRole("navigation", { name: "压测" })).toContainText("整机模拟压测");
  await expect(pageOf(page, "device")).toBeVisible();
  await expect(pageOf(page, "load")).toBeHidden();
  // 共用的 Broker 设置
  await expect(ws(page).getByLabel("Broker 地址")).toHaveValue("broker.example.com");
  await expect(ws(page).getByLabel("端口")).toHaveValue("1883");
  await expect(ws(page).getByLabel("用户名")).toHaveValue("admin");
  await expect(ws(page).getByLabel("密码")).toHaveValue("public");
  await step(page, "load");
  const load = pageOf(page, "load");
  await expect(load).toBeVisible();
  await expect(pageOf(page, "device")).toBeHidden();
  // 默认值（照 DeskBoxSim）
  await expect(load.getByLabel("客户端数量")).toHaveValue("100");
  await expect(load.getByLabel("起始MAC(12位十六进制)")).toHaveValue("000000000000");
  await expect(load.locator("[data-mac-range]")).toHaveText("000000000000 ~ 000000000063（共 100 台）");
  await expect(load.locator("[data-load-sensor-hint]")).toContainText("呼吸率 16");

  // 起始 MAC 不对：不许开始，说清原因
  await load.getByLabel("起始MAC(12位十六进制)").fill("xyz");
  await expect(load.locator("[data-mac-range]")).toContainText("起始 MAC 不对");
  await load.getByRole("button", { name: "开始并发测试" }).click();
  await expect(load.locator("[data-load-error]")).toContainText("起始 MAC 不对");
  expect((await mock(page)).stressLoads).toBeUndefined();

  // 先在上面共用的 A 板参数和 Broker 里改两处：并发压测要原样用上（先调参数、再压测）
  await ws(page).getByLabel("呼吸率 rate", { exact: true }).fill("21");
  await ws(page).getByLabel("Broker 地址").fill("broker2.example.com");
  await expect(load.locator("[data-load-sensor-hint]")).toContainText("呼吸率 21");

  // 改 3 台、起始 MAC 带小写和冒号也认
  await load.getByLabel("起始MAC(12位十六进制)").fill("00:00:00:00:00:0a");
  await load.getByLabel("客户端数量").fill("3");
  await expect(load.locator("[data-mac-range]")).toHaveText("00000000000A ~ 00000000000C（共 3 台）");
  await load.getByRole("button", { name: "开始并发测试" }).click();
  await expect(load.locator('[data-stat="online"] [data-stat-value]')).toHaveText("3");
  await expect(load.locator("[data-stress-log]")).toContainText("开始并发测试: 客户端数=3 起始MAC=00000000000A 结束MAC=00000000000C Broker=broker2.example.com:1883 上报间隔=2000ms");
  await expect(load.locator("[data-stress-log]")).toContainText("客户端上线 3/3 (MAC=00000000000A)");
  // 发出去的配置：小写 + 冒号规整成大写 12 位；共用的 Broker 和 A 板参数跟着带上
  const loads = (await mock(page)).stressLoads as Record<string, unknown>[];
  expect(loads).toHaveLength(1);
  expect(loads[0]).toMatchObject({ host: "broker2.example.com", port: 1883, count: 3, startMac: "00000000000A", reportIntervalMs: 2000, connectIntervalMs: 50, deviceInfo: true, heartbeat: true, replyQuery: true, durationSecs: 0 });
  expect((loads[0].sensor as Record<string, unknown>).rate).toBe(21);
  // 曲线有了点（在线数 + 消息速率两张图）
  await expect(load.locator('[data-chart="online"] [data-series="online"]')).toHaveCount(1);
  await expect(load.locator('[data-chart="rate"] [data-series="sendRate"]')).toHaveCount(1);
  await expect(load.locator('[data-chart="rate"] [data-series="recvRate"]')).toHaveCount(1);
  await expect(load.locator('[data-stat="sent"] [data-stat-value]')).not.toHaveText("0");
  // 运行中配置锁住
  await expect(load.getByLabel("客户端数量")).toBeDisabled();

  // 停止
  await load.getByRole("button", { name: "停止并发测试" }).click();
  await expect(load.locator("[data-stress-log]")).toContainText("并发测试已停止");
  await expect(load.getByRole("button", { name: "开始并发测试" })).toBeVisible();
  await expect(load.getByLabel("客户端数量")).toBeEnabled();
  const fin = (await mock(page)).stressStats as Record<string, unknown>;
  expect(fin.running).toBe(false);
  expect(fin.online).toBe(3);
  // 切走再回来：日志和统计还在（store 不随页面卸载丢）
  await backToConn(page);
  await openStress(page);
  await expect(load.locator("[data-stress-log]")).toContainText("并发测试已停止");
  // 清空统计：日志、曲线、统计都清掉，配置还在
  await load.getByRole("button", { name: "清空统计" }).click();
  await expect(load.locator("[data-stress-log]")).toContainText("（还没有输出）");
  await expect(load.locator('[data-chart="online"] [data-series="online"]')).toHaveCount(0);
  await expect(load.locator('[data-stat="sent"] [data-stat-value]')).toHaveText("0");
  await expect(load.getByLabel("客户端数量")).toHaveValue("3");
});

test("压测：整机模拟——A 板参数面板、B 板连接与上报、运行中改参数、云端调试、停止", async ({ page }) => {
  await openStress(page);
  // 默认就在第 1 步「整机模拟」
  const dev = pageOf(page, "device");
  await expect(dev).toBeVisible();
  await expect(ws(page).locator('[data-stress-step="device"]')).toHaveAttribute("aria-selected", "true");
  await expect(dev.getByLabel("设备ID(MAC)")).toHaveValue("000000000001");
  await expect(dev.getByLabel("订阅 Topic")).toHaveAttribute("placeholder", "/sensor/000000000001");
  await expect(dev.getByLabel("发布 Topic")).toHaveValue("/server/4g");
  // 没开始：云端调试发不了
  await expect(dev.getByRole("button", { name: "发送到设备" })).toBeDisabled();
  await expect(dev.locator("[data-device-phase]")).toHaveText("未运行");

  // 设备 ID 不对：不许开始
  await dev.getByLabel("设备ID(MAC)").fill("abc");
  await dev.getByRole("button", { name: "开始整机模拟" }).click();
  await expect(dev.locator("[data-device-error]")).toContainText("设备 ID（MAC）不对");
  await dev.getByLabel("设备ID(MAC)").fill("aabbccddeeff");

  // A 板面板（两步共用，在步骤上面）：改呼吸率和合并报警（用 label 里的字段名找）
  await ws(page).getByLabel("呼吸率 rate", { exact: true }).fill("21");
  await ws(page).getByLabel("合并报警 merged_alarm").fill("10");
  await ws(page).getByLabel("压力矩阵图案").selectOption("side");
  await ws(page).getByLabel("MCU 版本第 2 位").fill("2");

  await dev.getByRole("button", { name: "开始整机模拟" }).click();
  await expect(dev.locator("[data-device-phase]")).toHaveText("在线");
  await expect(dev.locator("[data-device-mac]")).toHaveText("AABBCCDDEEFF");
  await expect(dev.locator("[data-device-sub]")).toHaveText("/sensor/AABBCCDDEEFF");
  const log = dev.locator("[data-stress-log]");
  await expect(log).toContainText("MQTT 正在连接 broker.example.com:1883 (ClientID=AABBCCDDEEFF)");
  await expect(log).toContainText("MQTT CONNACK 成功");
  await expect(log).toContainText("MQTT 订阅: /sensor/AABBCCDDEEFF");
  await expect(log).toContainText("已上报设备信息(0x25)");
  await expect(log).toContainText("实时帧 56B 呼吸=21 在床=1 体动=1 报警=10");
  await expect(dev.locator("[data-device-last]")).toContainText("实时帧 56B");
  await expect.poll(async () => Number(await dev.locator("[data-device-frames]").textContent().then((t) => (t ?? "").replace(/\D/g, "")))).toBeGreaterThan(0);

  // 开始时送出去的配置：MAC 转大写、带 A 板参数
  const devices = (await mock(page)).stressDevices as Record<string, unknown>[];
  expect(devices).toHaveLength(1);
  expect(devices[0]).toMatchObject({ mac: "AABBCCDDEEFF", host: "broker.example.com", port: 1883, reportIntervalMs: 2000, minuteIntervalMs: 60000, autoRealtime: true, autoMinute: true });
  expect(devices[0].sensor).toMatchObject({ rate: 21, mergedAlarm: 10, pattern: "side", version: [5, 2, 2], bedType: 66 });

  // 运行中改面板参数：推给后端，之后发的帧用新值
  await ws(page).getByLabel("呼吸率 rate", { exact: true }).fill("27");
  await expect.poll(async () => ((await mock(page)).stressSensors as Record<string, unknown>[] | undefined)?.at(-1)).toMatchObject({ rate: 27 });
  await expect(log).toContainText("实时帧 56B 呼吸=27");
  // 面板参数存进 localStorage
  const saved = await page.evaluate(() => JSON.parse(localStorage.getItem("qimen.stress.device") ?? "{}"));
  expect(saved.sensor.rate).toBe(27);
  expect(saved.sensor.version).toEqual([5, 2, 2]);

  // 云端调试：查询 0x25
  await expect(dev.getByRole("button", { name: "发送到设备" })).toBeEnabled();
  await dev.getByRole("button", { name: "查询设备信息 (0x25)" }).click();
  await expect(dev.getByLabel("下发给设备的报文")).toHaveValue('{"PkgType":"NonPassthrough","Command":"0x25","Seq":"1","DataSum":""}');
  await dev.getByRole("button", { name: "发送到设备" }).click();
  await expect(log).toContainText("收到云端查询 0x25");
  await expect.poll(async () => ((await mock(page)).stressPublished as string[] | undefined)?.length).toBe(1);

  // 参数下发（FC id val）：breath_th = 9
  await dev.getByRole("button", { name: "参数下发示例 (FC 16 06)" }).click();
  await dev.getByRole("button", { name: "发送到设备" }).click();
  await expect(dev.locator("[data-device-params]")).toContainText("breath_th = 6");
  await dev.getByLabel("下发给设备的报文").fill('{"PkgType":"Passthrough","Command":"0x30","Seq":"1","DataSum":"FC1609"}');
  await dev.getByRole("button", { name: "发送到设备" }).click();
  await expect(dev.locator("[data-device-params]")).toContainText("breath_th = 9");
  // 不是 JSON 的报文：报错显示在下面
  await dev.getByLabel("下发给设备的报文").fill("not json");
  await dev.getByRole("button", { name: "发送到设备" }).click();
  await expect(dev.locator("[data-device-send-error]")).toContainText("报文不是合法的 JSON");

  // 停止
  await dev.getByRole("button", { name: "停止整机模拟" }).click();
  await expect(dev.locator("[data-device-phase]")).toHaveText("已停止");
  await expect(dev.getByRole("button", { name: "开始整机模拟" })).toBeVisible();
  await expect(dev.getByRole("button", { name: "发送到设备" })).toBeDisabled();
  // 切到第 2 步再切回来，日志还在（两步的面板都挂着只隐藏）
  await step(page, "load");
  await expect(pageOf(page, "load")).toBeVisible();
  await expect(pageOf(page, "device")).toBeHidden();
  await step(page, "device");
  await expect(dev).toBeVisible();
  await expect(log).toContainText("MQTT CONNACK 成功");
});

test("压测：开始失败了——原因写进日志，按钮回到可以再点的样子", async ({ page }) => {
  await openStress(page);
  await setMock(page, { stressFail: "Broker 地址解析不了" });
  await step(page, "load");
  const load = pageOf(page, "load");
  await load.getByRole("button", { name: "开始并发测试" }).click();
  await expect(load.locator("[data-stress-log]")).toContainText("没有开始：Broker 地址解析不了");
  await expect(load.getByRole("button", { name: "开始并发测试" })).toBeVisible();
  await expect(load.locator('[data-stat="online"] [data-stat-value]')).toHaveText("0");

  await step(page, "device");
  const dev = pageOf(page, "device");
  await dev.getByRole("button", { name: "开始整机模拟" }).click();
  await expect(dev.locator("[data-stress-log]")).toContainText("没有开始：Broker 地址解析不了");
  await expect(dev.getByRole("button", { name: "开始整机模拟" })).toBeVisible();
  await expect(dev.locator("[data-device-phase]")).toHaveText("未运行");
});
