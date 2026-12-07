import { expect, test } from "@playwright/test";
import path from "node:path";

type MockDb = { connections: Record<string, unknown>[] & { id: string }[] };

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

test("新建分组和 SSH 连接（含私钥文件选择），打开标签", async ({ page }) => {
  await expect(page.getByText("还没有连接")).toBeVisible();
  await page.screenshot({ path: "e2e/shots/1-empty.png" });

  await page.getByTitle("新建分组").click();
  await page.getByRole("dialog").getByRole("textbox").fill("生产环境");
  await page.getByRole("button", { name: "确定" }).click();
  await expect(page.getByRole("treeitem", { name: /生产环境/ })).toBeVisible();

  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("web-01");
  await dlg.locator("select").nth(1).selectOption({ label: "生产环境" });
  await dlg.getByText("生产环境（危险操作需二次确认）").click();
  await dlg.getByPlaceholder("IP 或域名").fill("10.0.0.8");
  await dlg.locator("select").nth(2).selectOption("key");
  await dlg.getByRole("button", { name: "浏览…" }).click();
  await expect(dlg.getByPlaceholder("~/.ssh/id_ed25519")).toHaveValue("/Users/test/.ssh/id_ed25519");
  await page.screenshot({ path: "e2e/shots/2-ssh-dialog.png" });
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  // 分组默认收起，但新建的连接所在分组会自动展开；生产连接带「生产」标记
  const row = page.getByRole("treeitem", { name: /web-01/ });
  await expect(row).toBeVisible();
  await expect(row).toContainText("生产");
  // 一键收起 / 展开
  await page.getByRole("button", { name: "收起全部分组" }).click();
  await expect(row).toHaveCount(0);
  await page.getByRole("button", { name: "展开全部分组" }).click();
  await expect(row).toBeVisible();
  await row.dblclick();
  await expect(page.getByRole("tab", { name: /web-01/ })).toBeVisible();
  // SSH 标签直接进入终端并开始连接（mock 中首次连接会询问指纹）
  await expect(page.getByRole("dialog", { name: "首次连接，请确认服务器指纹" })).toBeVisible();
  await page.getByRole("button", { name: "取消" }).click();
  await page.screenshot({ path: "e2e/shots/3-tab.png" });

  const conn = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__.connections[0]);
  expect(conn).toMatchObject({ kind: "ssh", env: "prod", port: 22, username: "root", options: { auth: "key", privateKeyPath: "/Users/test/.ssh/id_ed25519" } });
});

test("Redis 经由 SSH 隧道，密码加密保存后不回显", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  let dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("jump");
  await dlg.getByPlaceholder("IP 或域名").fill("1.2.3.4");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  await page.getByTitle("新建连接").click();
  dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("127.0.0.1");
  await dlg.locator('input[type="password"]').fill("s3cret");
  await dlg.locator("select").last().selectOption({ label: "jump（root@1.2.3.4）" });
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  await page.getByRole("treeitem", { name: /cache/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "编辑…" }).click();
  dlg = page.getByRole("dialog");
  await expect(dlg.getByText("已加密保存；留空则保持不变")).toBeVisible();
  await expect(dlg.locator('input[type="password"]')).toHaveValue("");
  await page.screenshot({ path: "e2e/shots/4-redis-edit.png" });

  const db = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__);
  expect(db.connections[1]).toMatchObject({ kind: "redis", port: 6379, username: "", tunnelId: db.connections[0].id });
});

test("⌘K 快速打开", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("order-db");
  await dlg.getByPlaceholder("IP 或域名").fill("db.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  await page.keyboard.press("Meta+k");
  await page.keyboard.type("order");
  await page.screenshot({ path: "e2e/shots/5-quick-open.png" });
  await page.keyboard.press("Enter");
  await expect(page.getByRole("tab", { name: /order-db/ })).toBeVisible();
  await page.keyboard.press("Meta+w");
  await expect(page.getByRole("tab")).toHaveCount(0);
});

test("连接树：同一个分组里名字有长有短，图标左边对齐", async ({ page }) => {
  for (const name of ["短", "a-very-long-connection-name.example-industry.internal", "中等长度的名字-01"]) {
    await page.getByTitle("新建连接").click();
    const dlg = page.getByRole("dialog");
    await dlg.getByPlaceholder("例如：生产-订单库").fill(name);
    await dlg.getByPlaceholder("IP 或域名").fill("10.0.0.9");
    if (name.startsWith("a-very")) await dlg.getByText("生产环境（危险操作需二次确认）").click();
    await dlg.getByRole("button", { name: "保存" }).click();
    await expect(dlg).toBeHidden();
  }
  // 每一行里类型图标（带 title 的那个小方块）的左边位置要一样；名字长的那行以前会被挤得偏左
  const lefts = await page.getByRole("treeitem").evaluateAll((rows) => rows.map((r) => Math.round(r.querySelector("span[title='SSH']")!.getBoundingClientRect().left)));
  expect(lefts).toHaveLength(3);
  expect(new Set(lefts).size).toBe(1);
});
