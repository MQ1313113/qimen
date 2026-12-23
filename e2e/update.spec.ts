import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 版本号与自动更新：设置页显示版本、检查更新（已是最新 / 有新版本 / 失败）、下载安装带进度、装好后重启；
// 后台自动检查：一天最多一次，查到了底栏提示，关掉开关就不查
type Db = { updateChecks?: number; installed?: boolean; restarted?: boolean };
const mock = (page: Page) => page.evaluate(() => JSON.parse(JSON.stringify((window as unknown as { __QIMEN_MOCK__: Db }).__QIMEN_MOCK__, (_k, v) => (v instanceof Set ? undefined : v))) as Db);
const setMock = (page: Page, patch: Record<string, unknown>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: object }).__QIMEN_MOCK__, p), patch);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
});

const openSettings = async (page: Page) => {
  await page.getByRole("button", { name: "设置" }).click();
  return page.getByRole("dialog", { name: "设置" }).locator("[data-update-section]");
};

test("设置页：版本号、检查更新、下载安装、重启", async ({ page }) => {
  await page.goto("/");
  await setMock(page, { appVersion: "0.3.1" });
  const box = await openSettings(page);
  await expect(box.locator("[data-app-version]")).toHaveText("Qimen v0.3.1");

  // 已是最新
  await box.getByRole("button", { name: "检查更新" }).click();
  await expect(box.locator('[data-update-status="latest"]')).toHaveText("已经是最新版本。");

  // 检查失败：原因说出来
  await setMock(page, { updateFail: "连不上更新服务器，请检查网络后重试" });
  await box.getByRole("button", { name: "检查更新" }).click();
  await expect(box.locator('[data-update-status="error"]')).toContainText("连不上更新服务器");

  // 有新版本：版本号、说明；点了才下载
  await setMock(page, { updateFail: null, update: { version: "0.4.0", notes: "· 部署服务器绑定项目\n· 自动更新", date: 1798000000 }, updateStepMs: 150 });
  await box.getByRole("button", { name: "检查更新" }).click();
  await expect(box.locator('[data-update-status="found"]')).toContainText("发现新版本 v0.4.0");
  await expect(box.locator("[data-update-notes]")).toContainText("部署服务器绑定项目");
  expect((await mock(page)).installed).toBeFalsy();

  await box.getByRole("button", { name: "下载并安装" }).click();
  await expect(box.locator("[data-update-progress]")).toBeVisible();
  await expect(box.locator('[data-update-status="downloading"]')).toContainText("/ 3.0 MB");
  // 下载中不能再点检查
  await expect(box.getByRole("button", { name: /检查/ })).toBeDisabled();
  await expect(box.locator('[data-update-status="installed"]')).toContainText("重启 Qimen 之后生效");
  expect((await mock(page)).installed).toBe(true);
  await box.getByRole("button", { name: "立即重启" }).click();
  await expect.poll(async () => (await mock(page)).restarted).toBe(true);
});

test("安装失败可以重试；底栏的新版本提示点进设置", async ({ page }) => {
  await page.goto("/");
  await setMock(page, { update: { version: "0.5.0", notes: null, date: null }, updateInstallFail: "更新包的签名校验没有通过，已取消安装", updateStepMs: 10 });
  const box = await openSettings(page);
  await box.getByRole("button", { name: "检查更新" }).click();
  await box.getByRole("button", { name: "下载并安装" }).click();
  await expect(box.locator('[data-update-status="error"]')).toContainText("签名校验没有通过");

  // 底栏一直提示着新版本
  await page.getByRole("dialog", { name: "设置" }).getByText("完成", { exact: true }).click();
  const badge = page.locator("[data-update-badge]");
  await expect(badge).toHaveText("新版本 v0.5.0");
  await setMock(page, { updateInstallFail: null });
  await badge.click();
  const again = page.getByRole("dialog", { name: "设置" }).locator("[data-update-section]");
  await again.getByRole("button", { name: "重试安装 v0.5.0" }).click();
  await expect(again.locator('[data-update-status="installed"]')).toBeVisible();
});

test("后台自动检查：启动后查一次、一天之内不重复查；关掉开关就不查", async ({ page }) => {
  await page.clock.install();
  await page.goto("/");
  await setMock(page, { update: { version: "0.9.0", notes: null, date: null } });
  await expect(page.locator("[data-update-badge]")).toHaveCount(0);
  await page.clock.fastForward(31_000);
  await expect(page.locator("[data-update-badge]")).toHaveText("新版本 v0.9.0");
  expect((await mock(page)).updateChecks).toBe(1);

  // 6 小时后的那一次：不到一天，不查
  await page.clock.fastForward(6 * 3600_000 + 1000);
  expect((await mock(page)).updateChecks).toBe(1);

  // 关掉自动检查，重开：过了一天也不查
  const box = await openSettings(page);
  await box.getByLabel(/启动时自动检查更新/).uncheck();
  await page.evaluate(() => localStorage.setItem("qimen.update.lastCheck", "0"));
  await page.reload();
  await page.clock.fastForward(7 * 3600_000);
  expect((await mock(page)).updateChecks ?? 0).toBe(0);
});
