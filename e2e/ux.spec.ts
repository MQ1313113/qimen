// 第一轮体验打磨的界面测试：统一提示（Toast）+ 复制反馈、确认框颜色（危险 / 普通）、
// 对话框关闭后焦点归还、键盘焦点框、对象列表键盘操作、标签拖动排序、等输入 / 后台任务完成的系统通知。
import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type Conn = { id: string; name: string; kind: string; host: string; port: number | null };
type M = { connections: Conn[]; clipboard?: string; clipboardFail?: boolean; notifications: { title: string; body: string }[]; answers: unknown[] };
const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
const invoke = <T,>(page: Page, cmd: string, args: unknown) =>
  page.evaluate(([c, a]) => (window as unknown as { __TAURI_INTERNALS__: { invoke: (c: string, a: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__.invoke(c as string, a), [cmd, args] as const) as Promise<T>;
const setMock = (page: Page, patch: Record<string, unknown>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: object }).__QIMEN_MOCK__, p), patch);

const PORTS: Record<string, number> = { ssh: 22, mysql: 3306, redis: 6379, postgres: 5432 };
const conn = (page: Page, name: string, kind: string, host: string, extra: Record<string, unknown> = {}) =>
  invoke<Conn>(page, "create_connection", {
    input: { groupId: null, kind, name, host, port: PORTS[kind], username: kind === "ssh" ? "root" : "", env: "local", driverMode: "native", tunnelId: null, options: {}, ...extra },
  });

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

/** 窗口假装不在前台：这时才会发系统通知 */
const inBackground = (page: Page) => page.evaluate(() => Object.defineProperty(document, "hasFocus", { value: () => false, configurable: true }));

const quickConnect = async (page: Page, host: string) => {
  await page.getByPlaceholder("快速连接：user@host:port").fill(host);
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.locator("[data-pane-id]:visible").getByText("已连接", { exact: true })).toBeVisible();
};

test("复制到剪贴板：右下角说「已复制」，剪贴板不可用时说没复制上；提示能点叉关掉", async ({ page }) => {
  await conn(page, "jump", "ssh", "203.0.113.9", { port: 2222 });
  await page.reload();
  const row = page.getByRole("tree", { name: "连接" }).getByRole("treeitem", { name: /jump/ });

  await row.click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制地址" }).click();
  const ok = page.locator('[data-toast="success"]');
  await expect(ok).toContainText("已复制");
  expect((await mock(page)).clipboard).toBe("203.0.113.9:2222");
  await ok.getByRole("button", { name: "关闭提示" }).click();
  await expect(ok).toHaveCount(0);

  // 剪贴板写不进去：说清楚，不说「已复制」
  await setMock(page, { clipboardFail: true });
  // 浏览器自带的剪贴板也写不进去（真的应用里插件失败时退到它，两边都不行才算没复制上）
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { value: { writeText: () => Promise.reject(new Error("no clipboard")) }, configurable: true }));
  await row.click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制地址" }).click();
  const bad = page.locator('[data-toast="error"]');
  await expect(bad).toContainText("没能复制到剪贴板");
  await expect(page.locator('[data-toast="success"]')).toHaveCount(0);
  await bad.getByRole("button", { name: "关闭提示" }).click();
  await expect(bad).toHaveCount(0);
});

test("确认框：关会话用普通的主色按钮；删除连接仍是实心红的危险按钮", async ({ page }) => {
  await conn(page, "web-01", "ssh", "web.local");
  await page.reload();
  const row = page.getByRole("tree", { name: "连接" }).getByRole("treeitem", { name: /web-01/ });
  await row.dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.locator("[data-pane-id]:visible").getByText("已连接", { exact: true })).toBeVisible();

  // 关闭还连着的会话：不丢东西，用主色按钮
  await page.keyboard.press("Meta+w");
  let dlg = page.getByRole("dialog", { name: "关闭会话" });
  await expect(dlg).toBeVisible();
  // 右上角的叉也叫「关闭」，底栏的按钮按文字找
  const closeBtn = dlg.getByText("关闭", { exact: true });
  await expect(closeBtn).toHaveClass(/\bbg-accent\b/);
  await expect(closeBtn).not.toHaveClass(/\bbg-danger\b/);
  await closeBtn.click();
  await expect(dlg).toHaveCount(0);
  await expect(page.getByRole("tab")).toHaveCount(0);

  // 删除连接：会连带删密码 / 标签，实心红
  await row.click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除", exact: true }).click();
  dlg = page.getByRole("dialog", { name: "删除连接" });
  await expect(dlg).toBeVisible();
  const delBtn = dlg.getByText("删除", { exact: true });
  await expect(delBtn).toHaveClass(/\bbg-danger\b/);
  await expect(delBtn).not.toHaveClass(/\bbg-accent\b/);
  await dlg.getByRole("button", { name: "取消" }).click();
});

test("对话框关掉后焦点回到打开它的按钮；键盘聚焦时看得出焦点框", async ({ page }) => {
  const settingsBtn = page.getByRole("button", { name: "设置" });
  await settingsBtn.click();
  const dlg = page.getByRole("dialog", { name: "设置" });
  await expect(dlg).toBeVisible();
  // 打开时焦点在对话框里面
  expect(await page.evaluate(() => !!document.activeElement?.closest('[role="dialog"]'))).toBe(true);
  await page.keyboard.press("Escape");
  await expect(dlg).toHaveCount(0);
  await expect(settingsBtn).toBeFocused();

  // 再开一次、点「完成」关掉：焦点也回到原处
  await settingsBtn.click();
  await expect(dlg).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();
  await expect(dlg).toHaveCount(0);
  await expect(settingsBtn).toBeFocused();

  // 键盘聚焦到按钮上有清楚的焦点框（2px 主色实线）；菜单项不算
  await page.keyboard.press("Tab");
  const ring = await settingsBtn.evaluate((el) => {
    el.focus();
    el.blur();
    el.focus();
    const cs = getComputedStyle(el);
    return { visible: el.matches(":focus-visible"), style: cs.outlineStyle, width: cs.outlineWidth };
  });
  expect(ring.visible).toBe(true);
  expect(ring.style).toBe("solid");
  expect(ring.width).toBe("2px");
});

test("对象列表能用键盘走：筛选框按 ↓ 进列表，↑ ↓ Home End 选行，回车打开，Esc 取消选中", async ({ page }) => {
  await conn(page, "shop-db", "mysql", "db.local", { database: "shop" });
  await page.reload();
  await page.getByRole("tree", { name: "连接" }).getByRole("treeitem", { name: /shop-db/ }).dblclick();
  await expect(page.getByText("MySQL 8.0.36").last()).toBeVisible();
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "对象列表" }).click();
  const ol = page.locator("[data-object-list]");
  await expect(ol.locator("[data-object-summary]")).toBeVisible();
  const list = ol.locator("[data-own-keys]");
  const cursorRow = ol.locator("[data-object-cursor]");
  const names = await ol.locator("tbody tr").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-object")));

  // 筛选框里按 ↓：焦点进列表，选第一行
  const filter = ol.getByPlaceholder("按名称或注释筛选");
  await filter.click();
  await filter.press("ArrowDown");
  await expect(list).toBeFocused();
  await expect(cursorRow).toHaveCount(1);
  await expect(cursorRow).toHaveAttribute("data-object", names[0]);
  await expect(ol.locator(`[data-object="${names[0]}"]`)).toHaveAttribute("aria-selected", "true");

  await page.keyboard.press("ArrowDown");
  await expect(cursorRow).toHaveAttribute("data-object", names[1]);
  await page.keyboard.press("End");
  await expect(cursorRow).toHaveAttribute("data-object", names[names.length - 1]);
  await page.keyboard.press("Home");
  await expect(cursorRow).toHaveAttribute("data-object", names[0]);
  // 回车打开这一行的数据
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-grid]")).toBeVisible();
  // 回到对象列表页，Esc 取消选中
  await page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab").nth(0).click();
  await expect(ol).toBeVisible();
  await list.click({ position: { x: 40, y: 10 } }).catch(() => {});
  await list.focus();
  await page.keyboard.press("ArrowDown");
  await expect(cursorRow).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(cursorRow).toHaveCount(0);
});

test("标签可以按住拖动换位置（拖到第一个标签上就排到最前）", async ({ page }) => {
  await quickConnect(page, "s1.local");
  await quickConnect(page, "s2.local");
  await quickConnect(page, "s3.local");
  const tabs = page.getByRole("tablist").first().getByRole("tab");
  const titles = () => tabs.evaluateAll((els) => els.map((e) => e.querySelector("span.truncate")?.textContent ?? ""));
  await expect.poll(titles).toEqual(["s1.local", "s2.local", "s3.local"]);

  const third = await tabs.nth(2).boundingBox();
  const first = await tabs.nth(0).boundingBox();
  expect(third && first).toBeTruthy();
  await page.mouse.move(third!.x + third!.width / 2, third!.y + third!.height / 2);
  await page.mouse.down();
  // 分几步挪过去，超过 6 像素才算开始拖
  await page.mouse.move(first!.x + first!.width / 2, third!.y + third!.height / 2, { steps: 12 });
  await page.mouse.up();
  await expect.poll(titles).toEqual(["s3.local", "s1.local", "s2.local"]);
  // 拖完不弹出确认框，标签也没被关掉
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(tabs).toHaveCount(3);
});

test("系统通知：窗口不在前台时，等输入 / 压测跑完会发通知；设置里关掉就不发", async ({ page }) => {
  await inBackground(page);

  // 快速连接需要密码的服务器：密码框弹出来时发一条通知
  await page.getByPlaceholder("快速连接：user@host:port").fill("pw.local:2200");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "仅本次接受" }).click();
  const pw = page.getByRole("dialog", { name: "输入密码" });
  await expect(pw).toBeVisible();
  await expect.poll(async () => (await mock(page)).notifications.map((n) => n.title)).toContain("有会话在等你输入密码");
  const n = (await mock(page)).notifications.find((x) => x.title === "有会话在等你输入密码")!;
  expect(n.body).toBe("root@pw.local");
  await pw.getByRole("button", { name: "取消" }).click();

  // 压测到点自己停：右下角提示 + 通知；点「查看」回到压测页
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "工具", exact: true }).click();
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "压测", exact: true }).click();
  await page.locator('[data-stress-step="load"]').click();
  const load = page.locator('[data-stress-page="load"]');
  await load.getByLabel("客户端数量").fill("3");
  await load.getByLabel("运行时长（秒，0 = 手动停止）").fill("1");
  await load.getByRole("button", { name: "开始并发测试" }).click();
  // 切回连接页，让它在后台跑
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "服务器", exact: true }).click();
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "连接", exact: true }).click();
  const done = page.locator('[data-toast="success"]').filter({ hasText: "并发测试跑完了" });
  await expect(done).toBeVisible({ timeout: 8000 });
  await expect.poll(async () => (await mock(page)).notifications.map((x) => x.title)).toContain("压测完成");
  await done.locator("[data-toast-action]").click();
  await expect(page.locator("[data-stress-workspace]")).toBeVisible();
  await expect(page.locator("[data-stress-page='load']")).toBeVisible();

  // 用户自己点「停止」：不提示、不通知
  const before = (await mock(page)).notifications.length;
  await load.getByLabel("运行时长（秒，0 = 手动停止）").fill("0");
  const dlg = page.getByRole("dialog");
  if (await dlg.isVisible().catch(() => false)) await dlg.getByRole("button", { name: "取消" }).click().catch(() => {});
  await load.getByRole("button", { name: "开始并发测试" }).click();
  await expect(load.getByRole("button", { name: "停止并发测试" })).toBeVisible();
  await load.getByRole("button", { name: "停止并发测试" }).click();
  await expect(load.getByRole("button", { name: "开始并发测试" })).toBeVisible();
  await page.waitForTimeout(400);
  expect(await mock(page)).toMatchObject({});
  expect((await mock(page)).notifications.length).toBe(before);
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "并发测试跑完了" })).toHaveCount(0);

  // 设置里关掉「窗口不在前台时发系统通知并响一声」：再等输入也不发
  await page.getByRole("button", { name: "设置" }).click();
  const settings = page.getByRole("dialog", { name: "设置" });
  await settings.getByLabel(/窗口不在前台时发系统通知并响一声/).uncheck();
  await page.keyboard.press("Escape");
  await expect(settings).toHaveCount(0);
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "服务器", exact: true }).click();
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "连接", exact: true }).click();
  await page.getByPlaceholder("快速连接：user@host:port").fill("pw2.local:2200");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "仅本次接受" }).click();
  await expect(page.getByRole("dialog", { name: "输入密码" })).toBeVisible();
  await page.waitForTimeout(300);
  expect((await mock(page)).notifications.length).toBe(before);
});
