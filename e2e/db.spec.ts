import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type Mock = {
  dbConnected: string[];
  dbQueries: string[];
  dbCancelled?: number;
  dbLastPage?: { sort: { column: string; desc: boolean } | null; filters: { column: string; op: string; value: string | null }[]; limit: number; offset: number };
  sql: Record<string, Record<string, unknown>>;
};
const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Mock }).__QIMEN_MOCK__);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

async function openMysql(page: Page, opts: { name?: string; env?: "local" | "prod"; readOnly?: boolean; database?: string } = {}) {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("mysql");
  await dlg.getByPlaceholder("例如：生产-订单库").fill(opts.name ?? "shop-db");
  await dlg.getByPlaceholder("IP 或域名").fill("db.local");
  if (opts.database) await dlg.getByPlaceholder("可留空").fill(opts.database);
  if (opts.env === "prod") await dlg.getByText("生产环境（危险操作需二次确认）").click();
  if (opts.readOnly) await dlg.getByText("只读模式（禁止写操作）").click();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: new RegExp(opts.name ?? "shop-db") }).dblclick();
  // 多个连接同时打开时隐藏的视图也在 DOM 里，只看最新（最后）那个
  await expect(page.getByText("MySQL 8.0.36").last()).toBeVisible();
}

test("数据库：对象树、表数据网格（排序 / 分页 / 筛选 / 复制）、结构页", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  // 库默认收起：点开 shop；表带行数估计；系统库默认隐藏
  await expect(tree.getByRole("treeitem", { name: "shop" })).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: "shop.users" })).toHaveCount(0);
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await expect(tree.getByRole("treeitem", { name: "shop.users" })).toBeVisible();
  // 一键收起 / 展开
  await page.getByRole("button", { name: "收起全部库" }).click();
  await expect(tree.getByRole("treeitem", { name: "shop.users" })).toHaveCount(0);
  await page.getByRole("button", { name: "展开全部库" }).click();
  await expect(tree.getByRole("treeitem", { name: "shop.users" })).toBeVisible();
  await expect(tree.getByText("空库")).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: "shop.v_users" })).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: "mysql" })).toHaveCount(0);
  await page.getByRole("button", { name: "系统库" }).click();
  await expect(tree.getByRole("treeitem", { name: "mysql" })).toBeVisible();
  // 搜索表
  await page.getByPlaceholder("搜索表").fill("ord");
  await expect(tree.getByRole("treeitem", { name: "shop.orders" })).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: "shop.users" })).toHaveCount(0);
  await page.getByPlaceholder("搜索表").fill("");

  // 双击打开数据：网格、总数、分页
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  const grid = page.locator("[data-grid]");
  await expect(grid.getByRole("columnheader", { name: /^name/ })).toBeVisible();
  await expect(page.locator("[data-range]")).toHaveText("第 1–500 行，共 1,234 行");
  // 虚拟滚动：1234 行只渲染一部分
  const rendered = await grid.getByRole("row").count();
  expect(rendered).toBeLessThan(120);
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  // NULL 显示
  await expect(grid.getByText("NULL").first()).toBeVisible();

  // 排序：点表头 → 服务端排序参数
  await grid.getByRole("columnheader", { name: /^score/ }).click();
  await expect(grid.getByRole("columnheader", { name: /^score/ })).toHaveAttribute("aria-sort", "ascending");
  let m = await mock(page);
  expect(m.dbLastPage?.sort).toEqual({ column: "score", desc: false });
  await grid.getByRole("columnheader", { name: /^score/ }).click();
  await expect(grid.getByRole("columnheader", { name: /^score/ })).toHaveAttribute("aria-sort", "descending");
  await grid.getByRole("columnheader", { name: /^score/ }).click();
  await expect(grid.getByRole("columnheader", { name: /^score/ })).toHaveAttribute("aria-sort", "none");

  // 分页
  await page.getByRole("button", { name: "下一页" }).click();
  await expect(page.locator("[data-range]")).toHaveText("第 501–1000 行，共 1,234 行");
  await page.getByRole("button", { name: "下一页" }).click();
  await expect(page.locator("[data-range]")).toHaveText("第 1001–1234 行，共 1,234 行");
  await expect(page.getByRole("button", { name: "下一页" })).toBeDisabled();
  await page.locator("[data-pager] select").selectOption("100");
  await expect(page.locator("[data-range]")).toHaveText("第 1–100 行，共 1,234 行");

  // 筛选：score >= 90 且 email 非空
  await page.getByRole("button", { name: /^筛选/ }).click();
  const bar = page.locator("[data-filter-bar]");
  await bar.locator("select").nth(0).selectOption("score");
  await bar.locator("select").nth(1).selectOption(">=");
  await bar.getByPlaceholder("值").fill("90");
  await bar.getByRole("button", { name: "条件", exact: true }).click();
  await bar.locator("select").nth(2).selectOption("email");
  await bar.locator("select").nth(3).selectOption("isNotNull");
  await bar.getByRole("button", { name: "应用" }).click();
  m = await mock(page);
  expect(m.dbLastPage?.filters).toEqual([
    { column: "score", op: ">=", value: "90" },
    { column: "email", op: "isNotNull", value: "" },
  ]);
  const expected = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { sql: { shop: { users: { rows: (string | number | null)[][] } } } } }).__QIMEN_MOCK__.sql.shop.users.rows.filter((r) => Number(r[3]) >= 90 && r[2] != null).length);
  await expect(page.locator("[data-range]")).toContainText(`共 ${expected.toLocaleString()} 行`);
  await expect(page.getByText(/WHERE `score` >= 90 AND `email` isNotNull/)).toBeVisible();
  await bar.getByRole("button", { name: "清除" }).click();
  await expect(page.locator("[data-range]")).toHaveText("第 1–100 行，共 1,234 行");

  // 双击单元格看完整值（JSON 自动格式化）
  await tree.getByRole("treeitem", { name: "shop.orders" }).dblclick();
  const grid2 = page.locator("[data-grid]").last();
  await expect(grid2.getByText("0xdeadbeef")).toBeVisible();
  await grid2.getByRole("gridcell", { name: /"items"/ }).dblclick();
  const detail = page.getByRole("dialog");
  await expect(detail.locator("pre")).toContainText('"total": 9.5');
  await page.keyboard.press("Escape");
  await expect(detail).toBeHidden();

  // 结构页
  await page.getByRole("button", { name: "结构", exact: true }).click();
  const st = page.locator("[data-structure]");
  await expect(st.getByText("字段（3）")).toBeVisible();
  await expect(st.getByText("索引（1）")).toBeVisible();
  await expect(st.locator("pre")).toContainText("CREATE TABLE `orders`");

  // 两个内部标签都在；中键 / 关闭按钮关掉一个
  const tabs = page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab");
  await expect(tabs).toHaveCount(2);
  await tabs.nth(0).hover();
  await tabs.nth(0).getByLabel("关闭").click();
  await expect(tabs).toHaveCount(1);
  await page.screenshot({ path: "e2e/shots/19-db-grid.png" });
});

test("数据库：SQL 编辑器执行、多结果集、错误、历史、只读与生产保护", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  const editor = q.locator(".cm-content");
  await editor.click();
  await page.keyboard.type("SELECT 1;\nSELECT * FROM users;\nUPDATE users SET score = 0 WHERE id = 1");
  // ⌘↵ 执行光标所在语句（最后一句）
  await page.keyboard.press(process.platform === "darwin" ? "Meta+Enter" : "Control+Enter");
  await expect(q.locator("[data-result-status]")).toHaveText("影响 1234 行 · 2 ms");
  let m = await mock(page);
  expect(m.dbQueries.at(-1)).toBe("UPDATE users SET score = 0 WHERE id = 1");
  // 执行全部：三个结果集
  await q.getByRole("button", { name: "执行全部" }).click();
  const bar = q.locator("[data-result-bar]");
  await expect(bar.getByRole("button", { name: "结果 1" })).toBeVisible();
  await expect(bar.getByRole("button", { name: "结果 2" })).toBeVisible();
  await expect(bar.getByRole("button", { name: "消息 3" })).toBeVisible();
  await bar.getByRole("button", { name: "结果 2" }).click();
  await expect(q.locator("[data-result-status]")).toContainText("500 行（只取了前 500 行）");
  await expect(q.locator("[data-grid]").getByRole("columnheader", { name: /^email/ })).toBeVisible();
  // 错误：在结果区红字显示，前面的结果保留
  await editor.click();
  await page.keyboard.press(process.platform === "darwin" ? "Meta+a" : "Control+a");
  await page.keyboard.type("SELECT 1; SELECT * FROM nope");
  await q.getByRole("button", { name: "执行全部" }).click();
  await expect(q.locator("[data-result-error]")).toContainText("1146");
  await expect(bar.getByRole("button", { name: "结果 1" })).toBeVisible();
  // 历史里有刚才的语句，选中回填编辑器
  await q.getByRole("button", { name: "查询历史" }).click();
  const menu = page.getByRole("menu");
  await expect(menu.getByText("SELECT 1; SELECT * FROM nope")).toBeVisible();
  await menu.getByText("UPDATE users SET score = 0 WHERE id = 1", { exact: true }).click();
  await expect(editor).toContainText("UPDATE users SET score");
  // 停止按钮在空闲时禁用
  await expect(q.getByRole("button", { name: /停止/ })).toBeDisabled();

  // 只读连接：写语句被拒
  await openMysql(page, { name: "ro-db", readOnly: true, database: "shop" });
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q2 = page.locator("[data-query-tab]").last();
  await q2.locator(".cm-content").click();
  await page.keyboard.type("DELETE FROM users WHERE id = 1");
  await q2.getByRole("button", { name: "执行", exact: true }).click();
  await expect(q2.locator("[data-result-error]")).toContainText("只读模式");
  await expect(page.getByText("只读", { exact: true })).toBeVisible();

  // 生产连接：DROP 需确认；取消不执行，确认后执行
  await openMysql(page, { name: "prod-db", env: "prod", database: "shop" });
  await expect(page.getByText("生产保护")).toBeVisible();
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q3 = page.locator("[data-query-tab]").last();
  await q3.locator(".cm-content").click();
  await page.keyboard.type("DROP TABLE users");
  await q3.getByRole("button", { name: "执行", exact: true }).click();
  const confirm = page.getByRole("dialog", { name: /确认执行危险语句/ });
  await expect(confirm).toContainText("DROP TABLE users");
  await confirm.getByRole("button", { name: "取消" }).click();
  m = await mock(page);
  expect(m.sql.shop.users).toBeTruthy();
  await q3.getByRole("button", { name: "执行", exact: true }).click();
  await confirm.getByRole("button", { name: "执行" }).click();
  await expect(q3.locator("[data-result-status]")).toContainText("影响 1 行");
  m = await mock(page);
  expect(m.sql.shop.users).toBeUndefined();
  await page.screenshot({ path: "e2e/shots/20-db-query.png" });

  // 关闭标签 → 断开
  await page.getByRole("tab", { name: /prod-db/ }).getByLabel("关闭标签").click();
  await expect.poll(async () => (await mock(page)).dbConnected.length).toBe(2);
});
