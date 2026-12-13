import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 终端底部的服务器状态栏：系统、CPU、内存、硬盘、网络（后端另开通道取样，这里测换算和显示）
test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const sample = (over: Record<string, unknown>) => ({
  os: "Rocky Linux 9.4 (Blue Onyx)",
  kernel: "Linux 5.14.0",
  hostname: "db-prod-01",
  cores: 8,
  cpuTotal: 10000,
  cpuIdle: 8000,
  load1: 0.52,
  memTotalKb: 16 * 1024 * 1024,
  memAvailKb: 4 * 1024 * 1024,
  swapTotalKb: 4 * 1024 * 1024,
  swapFreeKb: 4 * 1024 * 1024,
  uptimeSecs: 12 * 86400 + 3 * 3600,
  netRx: 1_000_000,
  netTx: 500_000,
  disks: [
    { mount: "/", totalKb: 50 * 1024 * 1024, usedKb: 20 * 1024 * 1024 },
    { mount: "/boot", totalKb: 1024 * 1024, usedKb: 256 * 1024 },
    { mount: "/data", totalKb: 200 * 1024 * 1024, usedKb: 184 * 1024 * 1024 },
    { mount: "/backup", totalKb: 100 * 1024 * 1024, usedKb: 10 * 1024 * 1024 },
  ],
  users: 2,
  atMs: 1_000_000,
  ...over,
});

async function openTerminal(page: Page, name: string) {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill(name);
  await dlg.getByPlaceholder("IP 或域名").fill(`${name}.local`);
  await dlg.locator("select").nth(2).selectOption("key");
  await dlg.getByRole("button", { name: "浏览…" }).click();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: new RegExp(name) }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
}

const item = (page: Page, name: string) => page.locator(`[data-monitor-bar] [data-monitor="${name}"]`);

test("显示系统、内存、硬盘；CPU 和网速要等第二次取样才算得出来", async ({ page }) => {
  await page.evaluate(
    ([a, step]) => {
      Object.assign((window as unknown as { __QIMEN_MOCK__: object }).__QIMEN_MOCK__, { monitor: a, monitorStep: step });
    },
    // 每取一次：过了 3 秒，CPU 多了 1000 个时间片、其中 250 个空闲（75%）；收了 3MB、发了 30KB
    [sample({}), { atMs: 3000, cpuTotal: 1000, cpuIdle: 250, netRx: 3 * 1024 * 1024, netTx: 30 * 1024 }],
  );
  await openTerminal(page, "mon-a");
  const bar = page.locator("[data-monitor-bar]");
  await expect(bar).toBeVisible();
  await expect(item(page, "os")).toContainText("Rocky Linux 9.4");
  await expect(item(page, "os")).toContainText("db-prod-01");
  // 内存：共 16G、可用 4G → 用了 12G（75%，黄色）
  await expect(item(page, "mem")).toContainText("12.0G / 16.0G（75%）");
  await expect(item(page, "mem")).toHaveClass(/text-amber-500/);
  await expect(item(page, "load")).toContainText("0.52");
  // 硬盘：根目录在前，其余挑最满的两个，剩下的记个数；全部的在悬停说明里
  await expect(item(page, "disk")).toContainText("/ 40%");
  await expect(item(page, "disk")).toContainText("/data 92%");
  await expect(item(page, "disk")).toContainText("/boot 25%");
  await expect(item(page, "disk")).toContainText("+1");
  await expect(item(page, "disk")).not.toContainText("/backup");
  expect(await item(page, "disk").getAttribute("title")).toContain("/backup：10.0G / 100.0G（10%）");
  await expect(item(page, "uptime")).toContainText("12 天 3 小时");
  await expect(item(page, "users")).toContainText("2 人");
  // 交换分区没用就不显示
  await expect(item(page, "swap")).toHaveCount(0);
  // 硬盘读得出来：没有「读不出来」那一项
  await expect(item(page, "disk-stuck")).toHaveCount(0);
  // 第二次取样之后
  await expect(item(page, "cpu")).toContainText("75%", { timeout: 8000 });
  await expect(item(page, "cpu")).toContainText("8 核");
  await expect(item(page, "net")).toContainText("↓ 1.0 MB/s");
  await expect(item(page, "net")).toContainText("↑ 10.0 KB/s");
});

test("取不到的项不显示；整个取不到时说明原因；设置里可以关掉", async ({ page }) => {
  // 不是 Linux：没有 CPU 计数、可用内存、网络、运行时长
  await page.evaluate((s) => {
    (window as unknown as { __QIMEN_MOCK__: { monitor: unknown } }).__QIMEN_MOCK__.monitor = s;
  }, sample({ os: "Darwin 25.3.0", cpuTotal: null, cpuIdle: null, memAvailKb: null, swapTotalKb: null, swapFreeKb: null, netRx: null, netTx: null, uptimeSecs: null, users: null }));
  await openTerminal(page, "mon-b");
  await expect(item(page, "os")).toContainText("Darwin 25.3.0");
  await expect(item(page, "cores")).toContainText("8 核");
  await expect(item(page, "mem")).toContainText("共 16.0G");
  for (const n of ["cpu", "net", "uptime", "users", "swap"]) await expect(item(page, n)).toHaveCount(0);

  // 设置里关掉：栏消失，也不再去取
  await page.getByRole("button", { name: "设置" }).click();
  const dlg = page.getByRole("dialog", { name: "设置" });
  await dlg.getByLabel(/终端底部显示服务器状态/).uncheck();
  await dlg.getByRole("button", { name: "完成" }).click();
  await expect(page.locator("[data-monitor-bar]")).toHaveCount(0);
  const calls = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { monitorCalls: number } }).__QIMEN_MOCK__.monitorCalls);
  const before = await calls();
  await page.waitForTimeout(3500);
  expect(await calls()).toBe(before);

  // 再打开，这次服务器不让执行命令：说明原因，不显示旧数据
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: { monitor: unknown } }).__QIMEN_MOCK__.monitor = null;
  });
  await page.getByRole("button", { name: "设置" }).click();
  await dlg.getByLabel(/终端底部显示服务器状态/).check();
  await dlg.getByRole("button", { name: "完成" }).click();
  // 原因说一遍就够（原来是「服务器状态取不到：…取不到运行状态」）
  await expect(page.locator("[data-monitor-bar]")).toContainText("这台服务器不能执行命令（受限的 shell？），取不到运行状态");
  await expect(page.locator("[data-monitor-bar]")).not.toContainText("服务器状态取不到：");
  await expect(item(page, "os")).toHaveCount(0);
  // 这台服务器就是取不到的话，可以让这一栏在这次连接里不再占着一行
  await page.locator("[data-monitor-bar]").getByRole("button", { name: "不再显示" }).click();
  await expect(page.locator("[data-monitor-bar]")).toHaveCount(0);
});

test("硬盘用量读不出来（服务器上的 df 卡住了）时直说，别的照常显示；等到时限才回来的那一次之后放慢，不去催一台不对劲的服务器", async ({ page }) => {
  // 服务器上挂着的网络盘断了：df 一直不回来。后端等到时限、把读到的那部分给过来（硬盘是空的，diskStuck / timedOut）
  await page.evaluate((s) => {
    (window as unknown as { __QIMEN_MOCK__: { monitor: unknown } }).__QIMEN_MOCK__.monitor = s;
  }, sample({ disks: [], diskStuck: true, timedOut: true }));
  await openTerminal(page, "mon-c");
  await expect(item(page, "os")).toContainText("Rocky Linux 9.4");
  await expect(item(page, "mem")).toContainText("12.0G / 16.0G（75%）");
  await expect(item(page, "load")).toContainText("0.52");
  // 硬盘那一项：不是悄悄不显示，而是说读不出来，悬停说明里有原因和怎么查
  await expect(item(page, "disk")).toHaveCount(0);
  await expect(item(page, "disk-stuck")).toHaveText("硬盘 读不出来");
  expect(await item(page, "disk-stuck").getAttribute("title")).toContain("网络盘");
  // 平时 3 秒取一次；这一次是等到时限才回来的，接下来放慢（30 秒）：3.6 秒里没有再取
  const calls = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { monitorCalls: number } }).__QIMEN_MOCK__.monitorCalls);
  await page.waitForTimeout(400);
  const before = await calls();
  await page.waitForTimeout(3600);
  expect(await calls()).toBe(before);
});
