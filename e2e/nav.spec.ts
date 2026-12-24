import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 大菜单：一级「服务器 / 工具」，二级按分组换；每个分组记住上次的页；后台在跑时一级按钮上有小圆点；「全部」是工具箱
test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const sw = (page: Page) => page.locator("[data-workspace-switch]");
const btn = (page: Page, name: string) => sw(page).getByRole("button", { name, exact: true });
const title = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { windowTitle?: string } }).__QIMEN_MOCK__.windowTitle);

test("大菜单：两级切换、记住上次的页、工具箱、后台在跑的小圆点", async ({ page }) => {
  // 一开始在「服务器 › 连接」，二级只有连接 / 部署
  await expect(btn(page, "服务器")).toHaveAttribute("aria-pressed", "true");
  await expect(btn(page, "连接")).toHaveAttribute("aria-pressed", "true");
  await expect(btn(page, "部署")).toBeVisible();
  await expect(btn(page, "烧录")).toHaveCount(0);

  // 工具：第一次去的是烧录；二级换成烧录 / 压测 / 全部
  await btn(page, "工具").click();
  await expect(page.locator("[data-flash-workspace]")).toBeVisible();
  await expect(btn(page, "烧录")).toHaveAttribute("aria-pressed", "true");
  await expect(btn(page, "连接")).toHaveCount(0);
  await btn(page, "压测").click();
  await expect(page.locator("[data-stress-workspace]")).toBeVisible();

  // 回服务器、进部署；再点「工具」回到上次的压测，再点「服务器」回到部署
  await btn(page, "服务器").click();
  await expect(btn(page, "连接")).toHaveAttribute("aria-pressed", "true");
  await btn(page, "部署").click();
  await expect(page.locator("[data-deploy-workspace]")).toBeVisible();
  await btn(page, "工具").click();
  await expect(page.locator("[data-stress-workspace]")).toBeVisible();
  await btn(page, "服务器").click();
  await expect(page.locator("[data-deploy-workspace]")).toBeVisible();
  await expect.poll(() => title(page)).toBe("部署 — Qimen");

  // 工具箱：每个工具一张卡片 + 一张待集成；点卡片打开
  await btn(page, "工具").click();
  await btn(page, "全部").click();
  const home = page.locator("[data-tools-home]");
  await expect(home).toBeVisible();
  await expect.poll(() => title(page)).toBe("工具 — Qimen");
  await expect(home.locator("[data-tool-card]")).toHaveCount(3);
  await expect(home.locator('[data-tool-card="pending"]')).toContainText("待集成");
  await home.locator('[data-tool-card="flash"]').click();
  await expect(page.locator("[data-flash-workspace]")).toBeVisible();
  await expect(btn(page, "烧录")).toHaveAttribute("aria-pressed", "true");

  // 压测在跑、人在「服务器」那边：「工具」上有小圆点，压测页签上转圈
  await btn(page, "压测").click();
  await page.locator('[data-stress-step="load"]').click();
  const load = page.locator('[data-stress-page="load"]');
  await load.getByLabel("客户端数量").fill("2");
  await load.getByRole("button", { name: "开始并发测试" }).click();
  await expect(sw(page).locator("[data-stress-busy]")).toBeVisible();
  await expect(btn(page, "工具").locator("[data-nav-dot]")).toHaveCount(0);
  await btn(page, "服务器").click();
  await expect(btn(page, "工具").locator("[data-nav-dot]")).toBeVisible();
  await btn(page, "工具").click();
  await load.getByRole("button", { name: "停止并发测试" }).click();
  await expect(sw(page).locator("[data-stress-busy]")).toHaveCount(0);
});
