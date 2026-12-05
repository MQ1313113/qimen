import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type Mock = {
  dbConnected: string[];
  dbQueries: string[];
  dbCancelled?: number;
  dbEdits?: { schema: string; table: string; edits: unknown[]; confirmed: boolean }[];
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
  // 二进制格子不能改：双击是查看完整值
  await grid2.getByText("0xdeadbeef").dblclick();
  const detail = page.getByRole("dialog");
  await expect(detail.locator("pre")).toContainText("deadbeef");
  await page.keyboard.press("Escape");
  await expect(detail).toBeHidden();
  // 能改的格子：右键打开完整值，JSON 可以一键排版（不点就保持原样）
  await grid2.getByRole("gridcell", { name: /"items"/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "查看 / 编辑完整值…" }).click();
  await expect(detail.getByLabel("完整值")).toHaveValue('{"items":[1,2],"total":9.5}');
  await detail.getByRole("button", { name: "格式化 JSON" }).click();
  await expect(detail.getByLabel("完整值")).toHaveValue(/"total": 9\.5/);
  await page.keyboard.press("Escape");
  await expect(detail).toBeHidden();
  await expect(page.locator("[data-pending]")).toHaveCount(0);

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

test("数据库：行内编辑（改 / 删 / 增、预览 SQL、提交、失败回滚提示、关闭前确认）", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  const grid = page.locator("[data-grid]");
  const pending = page.locator("[data-pending]");
  const rowOf = (text: string) => grid.getByRole("row").filter({ has: page.getByRole("gridcell", { name: text, exact: true }) });
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await expect(pending).toHaveCount(0);

  // 双击改单元格：回车确认，格子标色，出现「未提交」条；翻页 / 刷新 / 排序被锁住
  await grid.getByRole("gridcell", { name: "user1", exact: true }).dblclick();
  const input = grid.getByLabel("编辑 name");
  await expect(input).toHaveValue("user1");
  await input.fill("alice");
  await input.press("Enter");
  await expect(grid.getByRole("gridcell", { name: "alice", exact: true })).toHaveAttribute("data-changed", "");
  await expect(pending).toContainText("1 处修改未提交");
  await expect(page.getByRole("button", { name: "下一页" })).toBeDisabled();
  await expect(page.getByRole("button", { name: "刷新数据" })).toBeDisabled();
  await grid.getByRole("columnheader", { name: /^score/ }).click();
  await expect(grid.getByRole("columnheader", { name: /^score/ })).toHaveAttribute("aria-sort", "none");

  // Esc 放弃这次输入；改回原值不算改动
  await grid.getByRole("gridcell", { name: "user4", exact: true }).dblclick();
  await grid.getByLabel("编辑 name").fill("nope");
  await grid.getByLabel("编辑 name").press("Escape");
  await expect(grid.getByRole("gridcell", { name: "user4", exact: true })).toBeVisible();
  await expect(pending).toContainText("1 处修改未提交");
  await grid.getByRole("gridcell", { name: "user4", exact: true }).dblclick();
  await grid.getByLabel("编辑 name").fill("temp");
  await grid.getByLabel("编辑 name").press("Enter");
  await expect(pending).toContainText("2 处修改未提交");
  await grid.getByRole("gridcell", { name: "temp", exact: true }).dblclick();
  await grid.getByLabel("编辑 name").fill("user4");
  await grid.getByLabel("编辑 name").press("Enter");
  await expect(pending).toContainText("1 处修改未提交");

  // 右键：删除行（可恢复）、设为 NULL
  await rowOf("user2").getByRole("gridcell", { name: "user2", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除这一行" }).click();
  await expect(rowOf("user2")).toHaveAttribute("data-row-state", "deleted");
  await expect(pending).toContainText("2 处修改未提交");
  await rowOf("user5").getByRole("gridcell", { name: "user5", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除这一行" }).click();
  await rowOf("user5").getByRole("gridcell", { name: "user5", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "恢复这一行" }).click();
  await expect(rowOf("user5")).not.toHaveAttribute("data-row-state", "deleted");
  await grid.getByRole("gridcell", { name: "u3@example.com", exact: true }).click();
  await grid.getByRole("gridcell", { name: "u3@example.com", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "设为 NULL" }).click();
  await expect(rowOf("user3").locator("[data-changed]")).toHaveText("NULL");
  await expect(pending).toContainText("3 处修改未提交");

  // 新增行：出现在最后并滚到可见；没填的列显示「默认值」
  await page.getByRole("button", { name: "新增行" }).click();
  const fresh = grid.locator('[data-row-state="new"]');
  await expect(fresh).toBeVisible();
  await expect(fresh.getByText("默认值")).toHaveCount(5);
  await fresh.getByRole("gridcell").nth(1).dblclick();
  await grid.getByLabel("编辑 name").fill("it's new");
  await grid.getByLabel("编辑 name").press("Tab"); // Tab 确认并跳到下一格
  await grid.getByLabel("编辑 email").press("Escape");
  await fresh.getByRole("gridcell").nth(3).dblclick();
  await grid.getByLabel("编辑 score").fill("77");
  await grid.getByLabel("编辑 score").press("Enter");
  await expect(pending).toContainText("4 处修改未提交");
  await page.screenshot({ path: "e2e/shots/21-db-inline-edit.png" });

  // 提交：先看到 SQL（先删、再改、最后增），确认后才执行
  await pending.getByRole("button", { name: "提交" }).click();
  const dlg = page.getByRole("dialog");
  await expect(dlg.locator("pre")).toHaveText(
    [
      "DELETE FROM `shop`.`users` WHERE `id` = 2;",
      "UPDATE `shop`.`users` SET `name` = 'alice' WHERE `id` = 1;",
      "UPDATE `shop`.`users` SET `email` = NULL WHERE `id` = 3;",
      "INSERT INTO `shop`.`users` (`name`, `score`) VALUES ('it\\'s new', 77);",
    ].join("\n"),
  );
  await expect(dlg).toContainText("任何一条失败，全部回滚");
  expect((await mock(page)).dbEdits ?? []).toHaveLength(0);
  await page.screenshot({ path: "e2e/shots/22-db-commit-preview.png" });
  await dlg.getByRole("button", { name: "执行 4 条语句" }).click();
  await expect(dlg).toBeHidden();
  await expect(page.locator("[data-edit-notice]")).toContainText("已提交 4 条语句");
  await expect(pending).toHaveCount(0);
  // 重新读了数据：改动生效，标色消失，总数不变（删 1 增 1）
  await grid.getByRole("grid").evaluate((el) => (el.scrollTop = 0));
  await expect(grid.getByRole("gridcell", { name: "alice", exact: true })).toBeVisible();
  await expect(grid.locator("[data-changed]")).toHaveCount(0);
  await expect(grid.getByRole("gridcell", { name: "user2", exact: true })).toHaveCount(0);
  await expect(page.locator("[data-range]")).toHaveText("第 1–500 行，共 1,234 行");
  const rows = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { sql: { shop: { users: { rows: (string | number | null)[][] } } } } }).__QIMEN_MOCK__.sql.shop.users.rows);
  expect(rows.find((r) => r[0] === 1)?.[1]).toBe("alice");
  expect(rows.find((r) => r[0] === 3)?.[2]).toBeNull();
  expect(rows.at(-1)).toEqual([1235, "it's new", null, 77, null]);
  expect((await mock(page)).dbEdits).toHaveLength(1);

  // ⌘S / Ctrl+S 也能提交；失败时预览框留着并显示原因，改动不丢
  await grid.getByRole("gridcell", { name: "alice", exact: true }).dblclick();
  await grid.getByLabel("编辑 name").fill("boom");
  await grid.getByLabel("编辑 name").press("Enter");
  await page.keyboard.press("ControlOrMeta+s");
  await expect(dlg.locator("pre")).toContainText("SET `name` = 'boom'");
  await dlg.getByRole("button", { name: "执行 1 条语句" }).click();
  await expect(dlg.locator("[data-commit-error]")).toContainText("全部修改已回滚");
  await expect(dlg.locator("[data-commit-error]")).toContainText("Duplicate entry");
  await dlg.getByRole("button", { name: "取消" }).click();
  await expect(pending).toContainText("1 处修改未提交");

  // 带着未提交的修改关标签：先问
  const tabs = page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab");
  await tabs.nth(0).getByLabel("关闭").click();
  await expect(dlg).toContainText("放弃未提交的修改？");
  await dlg.getByRole("button", { name: "取消" }).click();
  await expect(tabs).toHaveCount(1);
  // 「放弃」后恢复原值，关标签不再问
  await pending.getByRole("button", { name: "放弃" }).click();
  await expect(grid.getByRole("gridcell", { name: "alice", exact: true })).toBeVisible();
  await expect(pending).toHaveCount(0);
  await tabs.nth(0).getByLabel("关闭").click();
  await expect(tabs).toHaveCount(0);

  // 没有主键的表：只能新增，双击是查看而不是修改
  await tree.getByRole("treeitem", { name: "shop.logs" }).dblclick();
  const g2 = page.locator("[data-grid]").last();
  await expect(page.locator("[data-edit-hint]")).toHaveText("只能新增行");
  await expect(page.locator("[data-edit-hint]")).toHaveAttribute("title", /没有主键/);
  await g2.getByRole("gridcell", { name: "boot", exact: true }).dblclick();
  await expect(g2.getByLabel("编辑 msg")).toHaveCount(0);
  await expect(dlg.locator("pre")).toHaveText("boot");
  await page.keyboard.press("Escape");
  await g2.getByRole("gridcell", { name: "boot", exact: true }).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "删除这一行" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "新增行" }).last().click();
  await g2.locator('[data-row-state="new"]').getByRole("gridcell").nth(0).dblclick();
  await g2.getByLabel("编辑 msg").fill("hello");
  await g2.getByLabel("编辑 msg").press("Enter");
  await page.locator("[data-pending]").last().getByRole("button", { name: "提交" }).click();
  await expect(dlg.locator("pre")).toHaveText("INSERT INTO `shop`.`logs` (`msg`) VALUES ('hello');");
  await dlg.getByRole("button", { name: "执行 1 条语句" }).click();
  await expect(g2.getByRole("gridcell", { name: "hello", exact: true })).toBeVisible();

  // 视图不能改
  await tree.getByRole("treeitem", { name: "shop.v_users" }).dblclick();
  await expect(page.locator("[data-grid]").last().getByRole("columnheader", { name: /^id/ })).toBeVisible();
  await expect(page.getByRole("button", { name: "新增行" }).last()).toBeHidden();
});

test("数据库：只读连接不能行内编辑；生产连接提交时有醒目提示", async ({ page }) => {
  await openMysql(page, { name: "ro-db", readOnly: true, database: "shop" });
  let tree = page.getByRole("tree", { name: "数据库对象" }).last();
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  let grid = page.locator("[data-grid]").last();
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "新增行" })).toHaveCount(0);
  await grid.getByRole("gridcell", { name: "user1", exact: true }).dblclick();
  await expect(page.getByRole("dialog").locator("pre")).toHaveText("user1");
  await page.keyboard.press("Escape");

  await openMysql(page, { name: "prod-db", env: "prod", database: "shop" });
  tree = page.getByRole("tree", { name: "数据库对象" }).last();
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  grid = page.locator("[data-grid]").last();
  await grid.getByRole("gridcell", { name: "user1", exact: true }).dblclick();
  await grid.getByLabel("编辑 name").fill("p1");
  await grid.getByLabel("编辑 name").press("Enter");
  await page.locator("[data-pending]").last().getByRole("button", { name: "提交" }).click();
  const dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("这是生产环境的连接");
  await dlg.getByRole("button", { name: "执行 1 条语句" }).click();
  await expect(dlg).toBeHidden();
  const m = await mock(page);
  expect(m.dbEdits?.at(-1)?.confirmed).toBe(true);
});

test("连接对话框：测试连接（成功 / 失败 / 用已保存的密码 / 不保存任何东西）", async ({ page }) => {
  type T = { editingId: string | null; input: { kind: string; host: string; name: string }; password: string | null; cleared: string[] };
  const tests = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { connTests?: T[]; connections: unknown[] } }).__QIMEN_MOCK__.connTests ?? []);
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  const result = dlg.locator("[data-test-result]");
  await dlg.locator("select").first().selectOption("mysql");

  // 没填主机：提示补全，不发请求
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(dlg.getByText("请填写主机地址")).toBeVisible();
  expect(await tests()).toHaveLength(0);

  // 不用先起名字就能测；成功显示版本和耗时
  await dlg.getByPlaceholder("IP 或域名").fill("db.local");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toHaveAttribute("data-test-result", "ok");
  await expect(result).toHaveText("连接成功：MySQL 8.0.36（42 ms）");
  // 改了设置，旧结果不再显示（免得误以为新设置也通）
  await dlg.getByPlaceholder("IP 或域名").fill("fail.local");
  await expect(result).toHaveCount(0);
  // 失败显示原因
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toHaveAttribute("data-test-result", "fail");
  await expect(result).toContainText("连接失败：连接被拒绝");
  // 密码错 → 填对再测
  await dlg.getByPlaceholder("IP 或域名").fill("auth.local");
  await dlg.locator('input[type="password"]').fill("wrong");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toContainText("认证失败");
  await dlg.locator('input[type="password"]').fill("right");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toHaveAttribute("data-test-result", "ok");
  await page.screenshot({ path: "e2e/shots/23-test-connection.png" });
  // 测试不保存任何东西
  expect(await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { connections: unknown[] } }).__QIMEN_MOCK__.connections.length)).toBe(0);

  // 保存后再编辑：密码框是空的，测试用已保存的密码；勾「清除」后就不用了
  await dlg.getByPlaceholder("例如：生产-订单库").fill("auth-db");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /auth-db/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: /编辑/ }).click();
  await expect(dlg.locator('input[type="password"]')).toHaveValue("");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toHaveAttribute("data-test-result", "ok");
  const last = (await tests()).at(-1)!;
  expect(last.password).toBeNull();
  expect(last.editingId).toBeTruthy();
  await dlg.getByText("清除已保存的密码").click();
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toContainText("认证失败");
  expect((await tests()).at(-1)!.cleared).toEqual(["password"]);

  // SSH 和 Redis 也能测
  await dlg.getByRole("button", { name: "取消" }).click();
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("IP 或域名").fill("cache.local");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toContainText("连接成功：Redis 7.2.4");
  await dlg.locator("select").first().selectOption("ssh");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toContainText("登录成功");
});

test("数据库：导出（整表 / 按筛选 / 查询结果 / 取消）与导入 CSV（列对应 / 回滚提示 / 生产提示）", async ({ page }) => {
  type Exp = { path: string; options: { format: string; bom: boolean; includeDdl: boolean }; table?: string; name?: string; filters?: unknown[]; sort?: unknown; rows: number; columns?: string[] };
  type M = { exports?: Exp[]; imports?: { table: string; options: { mapping: (string | null)[]; header: boolean; emptyAsNull: boolean; delimiter: string }; confirmed: boolean }[]; revealed?: string; sql: { shop: { users: { rows: (string | number | null)[][] } } } };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
  const setMock = (patch: Record<string, unknown>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, p), patch);

  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  const grid = page.locator("[data-grid]");
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  const dlg = page.getByRole("dialog");

  // 整表导出 CSV：导的是全部 1234 行，不是当前页的 500 行
  await page.getByRole("button", { name: "导出", exact: true }).click();
  await expect(page.getByText("导出整张表（不只是这一页）")).toBeVisible();
  await page.getByRole("menuitem", { name: /^CSV/ }).click();
  await expect(dlg.locator("[data-export]")).toHaveAttribute("data-export", "done");
  await expect(dlg).toContainText("导出完成：1,234 行");
  await expect(dlg).toContainText("/Users/test/Downloads/users.csv");
  let e = (await m()).exports!.at(-1)!;
  expect([e.table, e.rows, e.options.format, e.options.bom, e.filters, e.sort]).toEqual(["users", 1234, "csv", true, [], null]);
  await dlg.getByRole("button", { name: "在文件夹中显示" }).click();
  await expect.poll(async () => (await m()).revealed).toBe("/Users/test/Downloads/users.csv");
  await dlg.getByText("关闭", { exact: true }).click();
  await expect(dlg).toBeHidden();

  // 带筛选和排序：导出跟着当前筛选走；Excel 格式
  await page.getByRole("button", { name: /^筛选/ }).click();
  const bar = page.locator("[data-filter-bar]");
  await bar.locator("select").nth(0).selectOption("score");
  await bar.locator("select").nth(1).selectOption(">=");
  await bar.getByPlaceholder("值").fill("90");
  await bar.getByRole("button", { name: "应用" }).click();
  await grid.getByRole("columnheader", { name: /^score/ }).click();
  await page.getByRole("button", { name: "导出", exact: true }).click();
  await expect(page.getByText("导出符合当前筛选的全部行（不只是这一页）")).toBeVisible();
  await page.getByRole("menuitem", { name: /^Excel/ }).click();
  await expect(dlg.locator("[data-export]")).toHaveAttribute("data-export", "done");
  e = (await m()).exports!.at(-1)!;
  const expected = (await m()).sql.shop.users.rows.filter((r) => Number(r[3]) >= 90).length;
  expect([e.path, e.rows, e.options.format, e.filters, e.sort]).toEqual(["/Users/test/Downloads/users.xlsx", expected, "xlsx", [{ column: "score", op: ">=", value: "90" }], { column: "score", desc: false }]);
  await dlg.getByText("关闭", { exact: true }).click();
  await bar.getByRole("button", { name: "清除" }).click();

  // 导出失败：说明没有生成文件
  await setMock({ nextOpenPath: null });
  await page.evaluate(() => delete (window as unknown as { __QIMEN_MOCK__: { sql: { shop: Record<string, unknown> } } }).__QIMEN_MOCK__.sql.shop.orders);
  // （orders 表已从模拟库删除，但树上还在）
  await tree.getByRole("treeitem", { name: "shop.slow_big" }).dblclick();
  const g2 = page.locator("[data-grid]").last();
  await expect(g2.getByRole("columnheader", { name: /^id/ })).toBeVisible();
  // 慢表：导出中显示进度，点取消后对话框关闭、没有导出记录
  const before = (await m()).exports!.length;
  await page.getByRole("button", { name: "导出", exact: true }).last().click();
  await page.getByRole("menuitem", { name: /^SQL/ }).click();
  await expect(dlg.locator("[data-export]")).toHaveAttribute("data-export", "running");
  await expect(dlg).toContainText(/已写入 [1-9][\d,]* 行/);
  await page.keyboard.press("Escape"); // 进行中不能用 Esc 关掉
  await expect(dlg).toBeVisible();
  await dlg.getByRole("button", { name: "取消导出" }).click();
  await expect(dlg).toBeHidden();
  expect((await m()).exports!.length).toBe(before);

  // 查询结果导出
  await page.getByRole("button", { name: "新建查询" }).click();
  const q = page.locator("[data-query-tab]").last();
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT * FROM users");
  await q.getByRole("button", { name: "执行", exact: true }).click();
  await expect(q.locator("[data-result-status]")).toContainText("500 行");
  await q.getByRole("button", { name: "导出", exact: true }).click();
  await expect(page.getByText("只导出已取回的 500 行（结果被截断了）")).toBeVisible();
  await page.getByRole("menuitem", { name: /^CSV/ }).click();
  await expect(dlg).toContainText("导出完成：500 行");
  e = (await m()).exports!.at(-1)!;
  expect([e.name, e.rows, e.columns]).toEqual(["result", 500, ["id", "name", "email", "score", "created_at"]]);
  await dlg.getByText("关闭", { exact: true }).click();

  // ---- 导入 ----
  await setMock({
    nextOpenPath: "/tmp/people.csv",
    csvFiles: {
      "/tmp/people.csv": { text: "NAME;remark;score\nimp1;x;11\nimp2;y;\nimp3;z;33", delimiter: ";", encoding: "GBK" },
      "/tmp/bad.csv": { text: "name,score\nok,1\nboom,2", delimiter: ",", encoding: "UTF-8" },
    },
  });
  await page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab", { name: /users/ }).click();
  await page.getByRole("button", { name: "导入", exact: true }).first().click();
  await expect(dlg).toContainText("导入 CSV → shop.users");
  await expect(dlg).toContainText("识别为 GBK、分隔符「;」，共 3 行数据");
  await expect(dlg).toContainText("任何一行失败，全部回滚");
  // 列名不分大小写自动对上；对不上的默认不导入
  const map = dlg.locator("[data-import-map] tbody tr");
  await expect(map).toHaveCount(3);
  await expect(map.nth(0).locator("select")).toHaveValue("name");
  await expect(map.nth(1).locator("select")).toHaveValue("");
  await expect(map.nth(2).locator("select")).toHaveValue("score");
  await expect(map.nth(0)).toContainText("imp1");
  // 两列对到同一个表列：不让导
  await map.nth(1).locator("select").selectOption("name");
  await expect(dlg.getByText("表的列「name」被对应了两次")).toBeVisible();
  await expect(dlg.getByRole("button", { name: /^导入 3 行/ })).toBeDisabled();
  await map.nth(1).locator("select").selectOption("");
  await page.screenshot({ path: "e2e/shots/24-db-import.png" });
  await dlg.getByRole("button", { name: /^导入 3 行/ }).click();
  await expect(dlg.locator("[data-import-status]")).toContainText("导入完成：3 行");
  const imp = (await m()).imports!.at(-1)!;
  expect([imp.table, imp.options.mapping, imp.options.header, imp.options.emptyAsNull, imp.options.delimiter]).toEqual(["users", ["name", null, "score"], true, true, ";"]);
  await dlg.getByRole("button", { name: "完成" }).click();
  await expect(dlg).toBeHidden();
  // 表自动刷新：总数多了 3 行
  await expect(page.locator("[data-range]").first()).toHaveText("第 1–500 行，共 1,237 行");
  const tail = (await m()).sql.shop.users.rows.slice(-3);
  expect(tail.map((r) => [r[1], r[2], r[3]])).toEqual([["imp1", null, 11], ["imp2", null, null], ["imp3", null, 33]]);

  // 导入失败：显示原因和「已全部回滚」，表没变
  await setMock({ nextOpenPath: "/tmp/bad.csv" });
  await page.getByRole("button", { name: "导入", exact: true }).first().click();
  await dlg.getByRole("button", { name: /^导入 2 行/ }).click();
  await expect(dlg.locator("[data-import-status]")).toContainText("Duplicate entry");
  await expect(dlg.locator("[data-import-status]")).toContainText("已全部回滚");
  await dlg.getByRole("button", { name: "取消" }).click();
  expect((await m()).sql.shop.users.rows.length).toBe(1237);

  // 文件读不了：对话框里说明原因，不能导
  await setMock({ nextOpenPath: "/tmp/missing.csv" });
  await page.getByRole("button", { name: "导入", exact: true }).first().click();
  await expect(dlg).toContainText("无法读取文件");
  await expect(dlg.getByRole("button", { name: /^导入/ })).toBeDisabled();
  await dlg.getByRole("button", { name: "取消" }).click();

  // 有未提交的修改时不能导入（导入后会刷新，改动会丢）
  await grid.getByRole("gridcell", { name: "user1", exact: true }).dblclick();
  await grid.getByLabel("编辑 name").fill("zz");
  await grid.getByLabel("编辑 name").press("Enter");
  await expect(page.getByRole("button", { name: "导入", exact: true }).first()).toBeDisabled();
  await page.locator("[data-pending]").getByRole("button", { name: "放弃" }).click();

  // 视图没有导入按钮，但能导出
  await tree.getByRole("treeitem", { name: "shop.v_users" }).dblclick();
  await expect(page.locator("[data-grid]").last().getByRole("columnheader", { name: /^id/ })).toBeVisible();
  await expect(page.getByRole("button", { name: "导入", exact: true }).last()).toBeHidden();
  await expect(page.getByRole("button", { name: "导出", exact: true }).last()).toBeVisible();
});

test("数据库：只读连接能导出不能导入；生产连接导入有醒目提示", async ({ page }) => {
  await page.evaluate(() => Object.assign((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, { nextOpenPath: "/tmp/p.csv", csvFiles: { "/tmp/p.csv": { text: "name\nprod1" } } }));
  await openMysql(page, { name: "ro-db", readOnly: true, database: "shop" });
  let tree = page.getByRole("tree", { name: "数据库对象" }).last();
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  await expect(page.locator("[data-grid]").last().getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "导出", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "导入", exact: true })).toHaveCount(0);

  await openMysql(page, { name: "prod-db", env: "prod", database: "shop" });
  tree = page.getByRole("tree", { name: "数据库对象" }).last();
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  await expect(page.locator("[data-grid]").last().getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await page.getByRole("button", { name: "导入", exact: true }).last().click();
  const dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("这是生产环境的连接，数据会直接写进 shop.users");
  await dlg.getByRole("button", { name: /^导入 1 行/ }).click();
  await expect(dlg.locator("[data-import-status]")).toContainText("导入完成：1 行");
  const confirmed = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { imports: { confirmed: boolean }[] } }).__QIMEN_MOCK__.imports.at(-1)!.confirmed);
  expect(confirmed).toBe(true);
});

test("数据库：表设计器（改列 / 加列 / 删列 / 索引 → 预览 SQL → 执行）与新建表", async ({ page }) => {
  type Col = { name: string; typeName: string; nullable: boolean; default: string | null; comment: string | null };
  type M = { designs?: { table: string; ops: Record<string, unknown>[]; confirmed: boolean }[]; creates?: { def: { name: string } }[]; sql: { shop: Record<string, { columns: Col[]; indexes: { name: string }[] }> } };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).dblclick();
  await expect(page.locator("[data-grid]").getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await page.getByRole("button", { name: "结构", exact: true }).click();
  await page.locator("[data-structure]").getByRole("button", { name: "设计表" }).click();
  const dlg = page.getByRole("dialog");
  const rows = dlg.locator("[data-design-columns] tbody tr");
  await expect(rows).toHaveCount(5);
  const row = (name: string) => rows.filter({ has: page.locator(`input[aria-label="列名"][value="${name}"]`) });

  // 什么都没改：不让预览
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(dlg.getByText("还没有任何修改")).toBeVisible();

  // 改名 + 改类型 + 改可空 + 注释；设默认值；去掉默认值；删列；加列；加索引、删索引
  await rows.nth(1).getByLabel("列名").fill("title");
  await rows.nth(1).getByLabel("类型").fill("varchar(200)");
  await rows.nth(1).getByLabel("可空").check();
  await rows.nth(1).getByLabel("注释").fill("标题");
  await rows.nth(2).getByLabel("默认值").fill("'none'");
  await expect(rows.nth(3).getByLabel("默认值")).toHaveAttribute("placeholder", "当前：0");
  await rows.nth(3).getByRole("button", { name: "去掉" }).click();
  await rows.nth(4).getByTitle("删除这一列（数据会一起删掉）").click();
  await expect(rows.nth(4)).toHaveAttribute("data-col-state", "deleted");
  await dlg.getByRole("button", { name: "加一列" }).click();
  await expect(rows).toHaveCount(6);
  await expect(rows.nth(5)).toHaveAttribute("data-col-state", "new");
  // 新列没填完整：说明缺什么
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(dlg.getByText("有一列还没有填名称")).toBeVisible();
  await rows.nth(5).getByLabel("列名").fill("level");
  await rows.nth(5).getByLabel("类型").fill("int");
  await rows.nth(5).getByLabel("可空").uncheck();
  await rows.nth(5).getByLabel("默认值").fill("1");
  const ix = dlg.locator("[data-design-indexes] tbody tr");
  await expect(ix).toHaveCount(3);
  // 主键索引不能删；已有索引不能直接改
  await expect(ix.nth(0).getByRole("button")).toHaveCount(0);
  await expect(ix.nth(2).getByLabel("索引名")).toBeDisabled();
  await ix.nth(2).getByTitle("删除这个索引").click();
  await dlg.getByRole("button", { name: "加索引" }).click();
  await ix.nth(3).getByLabel("索引名").fill("idx_tl");
  await ix.nth(3).getByLabel("索引字段").fill("title, nope");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(dlg.getByText("索引「idx_tl」用到了不存在的列「nope」")).toBeVisible();
  await ix.nth(3).getByLabel("索引字段").fill("title, level");
  await ix.nth(3).getByLabel("唯一").check();
  await page.screenshot({ path: "e2e/shots/25-table-designer.png" });

  // 预览：顺序是 删索引 → 删列 → 改名 → 改属性 → 加列 → 加索引；这一步还没有执行
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  const review = dlg.locator("[data-design-review]");
  await expect(review.locator("pre")).toHaveText(
    [
      "DROP INDEX `idx_name` ON `shop`.`users`;",
      "ALTER TABLE `shop`.`users` DROP COLUMN `created_at`;",
      "ALTER TABLE `shop`.`users` CHANGE COLUMN `name` `title` …;",
      "ALTER TABLE `shop`.`users` MODIFY COLUMN `title` varchar(200) NULL COMMENT '标题';",
      "ALTER TABLE `shop`.`users` ALTER COLUMN `email` SET DEFAULT 'none';",
      "ALTER TABLE `shop`.`users` ALTER COLUMN `score` DROP DEFAULT;",
      "ALTER TABLE `shop`.`users` ADD COLUMN `level` int NOT NULL DEFAULT 1;",
      "CREATE UNIQUE INDEX `idx_tl` ON `shop`.`users` (`title`, `level`);",
    ].join("\n"),
  );
  await expect(review).toContainText("结构修改不能回滚");
  expect((await m()).designs ?? []).toHaveLength(0);
  await page.screenshot({ path: "e2e/shots/26-table-designer-sql.png" });
  // 返回修改：之前填的还在
  await dlg.getByRole("button", { name: "返回修改" }).click();
  await expect(rows.nth(1).getByLabel("列名")).toHaveValue("title");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await dlg.getByRole("button", { name: "执行 8 条语句" }).click();
  await expect(dlg).toBeHidden();

  // 结构页自动刷新成新结构；对象树、数据页也跟着变
  const st = page.locator("[data-structure]");
  await expect(st.getByText("字段（5）")).toBeVisible();
  await expect(st.getByRole("cell", { name: "title", exact: true })).toBeVisible();
  await expect(st.getByRole("cell", { name: "varchar(200)", exact: true })).toBeVisible();
  await expect(st.getByRole("cell", { name: "idx_tl", exact: true })).toBeVisible();
  await expect(st.getByRole("cell", { name: "created_at", exact: true })).toHaveCount(0);
  const mm = await m();
  expect(mm.designs).toHaveLength(1);
  expect(mm.designs![0].ops.map((o) => o.op)).toEqual(["dropIndex", "dropColumn", "renameColumn", "alterColumn", "alterColumn", "alterColumn", "addColumn", "addIndex"]);
  expect(mm.designs![0].ops[3]).toEqual({ op: "alterColumn", name: "title", typeName: "varchar(200)", nullable: true, comment: "标题" });
  expect(mm.sql.shop.users.columns.map((c) => c.name)).toEqual(["id", "title", "email", "score", "level"]);
  await page.getByRole("button", { name: "数据", exact: true }).click();
  await expect(page.locator("[data-grid]").getByRole("columnheader", { name: /^title/ })).toBeVisible();
  await expect(page.locator("[data-grid]").getByRole("columnheader", { name: /^created_at/ })).toHaveCount(0);

  // 执行失败：留在预览页显示原因，可以返回修改
  await tree.getByRole("treeitem", { name: "shop.users" }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "设计表…" }).click();
  await row("level").getByLabel("类型").fill("boom");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await dlg.getByRole("button", { name: "执行 1 条语句" }).click();
  await expect(dlg.locator("[data-design-error]")).toContainText("表结构没有变化");
  await dlg.getByRole("button", { name: "返回修改" }).click();
  await dlg.getByRole("button", { name: "取消" }).click();
  await expect(dlg).toBeHidden();

  // 视图没有「设计表」
  await tree.getByRole("treeitem", { name: "shop.v_users" }).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "查看结构" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "设计表…" })).toHaveCount(0);
  await page.keyboard.press("Escape");

  // ---- 新建表 ----
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建表…" }).click();
  await expect(dlg).toContainText("新建表 · shop");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(dlg.getByText("请填写表名")).toBeVisible();
  await dlg.getByLabel("表名").fill("tags");
  await dlg.getByLabel("表注释").fill("标签");
  // 默认带一个主键列 id；勾上自增
  await expect(rows.nth(0).getByLabel("列名")).toHaveValue("id");
  await expect(rows.nth(0).getByLabel("主键")).toBeChecked();
  await rows.nth(0).getByLabel("自增").check();
  await dlg.getByRole("button", { name: "加一列" }).click();
  await rows.nth(1).getByLabel("列名").fill("label");
  await rows.nth(1).getByLabel("类型").fill("varchar(32)");
  await rows.nth(1).getByLabel("可空").uncheck();
  await dlg.getByRole("button", { name: "加索引" }).click();
  await dlg.locator("[data-design-indexes] tbody tr").nth(0).getByLabel("索引名").fill("uq_label");
  await dlg.locator("[data-design-indexes] tbody tr").nth(0).getByLabel("索引字段").fill("label");
  await dlg.locator("[data-design-indexes] tbody tr").nth(0).getByLabel("唯一").check();
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(review.locator("pre")).toHaveText(
    "CREATE TABLE `shop`.`tags` (\n  `id` int NOT NULL AUTO_INCREMENT,\n  `label` varchar(32) NOT NULL,\n  PRIMARY KEY (`id`)\n) COMMENT='标签';\nCREATE UNIQUE INDEX `uq_label` ON `shop`.`tags` (`label`);",
  );
  await dlg.getByRole("button", { name: "执行 2 条语句" }).click();
  await expect(dlg).toBeHidden();
  // 新表出现在树上，并直接打开它的结构页
  await expect(tree.getByRole("treeitem", { name: "shop.tags" })).toBeVisible();
  await expect(page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab", { name: /tags/ })).toHaveAttribute("aria-selected", "true");
  await expect(page.locator("[data-structure]").last().getByText("字段（2）")).toBeVisible();
  expect((await m()).creates!.map((c) => c.def.name)).toEqual(["tags"]);
});

test("数据库：只读连接没有表设计入口；生产连接执行前有醒目提示", async ({ page }) => {
  await openMysql(page, { name: "ro-db", readOnly: true, database: "shop" });
  let tree = page.getByRole("tree", { name: "数据库对象" }).last();
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.users" }).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "查看结构" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "设计表…" })).toHaveCount(0);
  await page.getByRole("menuitem", { name: "查看结构" }).click();
  await expect(page.locator("[data-structure]").getByText("字段（5）")).toBeVisible();
  await expect(page.locator("[data-structure]").getByRole("button", { name: "设计表" })).toHaveCount(0);
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "新建表…" })).toHaveCount(0);
  await page.keyboard.press("Escape");

  await openMysql(page, { name: "prod-db", env: "prod", database: "shop" });
  tree = page.getByRole("tree", { name: "数据库对象" }).last();
  await tree.getByRole("treeitem", { name: "shop" }).click();
  await tree.getByRole("treeitem", { name: "shop.logs" }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "设计表…" }).click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("[data-design-columns] tbody tr").nth(0).getByLabel("注释").fill("消息");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(dlg).toContainText("这是生产环境的连接，请逐条核对下面的语句");
  await dlg.getByRole("button", { name: "执行 1 条语句" }).click();
  await expect(dlg).toBeHidden();
  const d = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { designs: { confirmed: boolean; ops: unknown[] }[] } }).__QIMEN_MOCK__.designs.at(-1)!);
  expect(d.confirmed).toBe(true);
  expect(d.ops).toEqual([{ op: "alterColumn", name: "msg", comment: "消息" }]);
});

test("数据库：对象列表页（汇总 / 排序 / 筛选 / 打开表）与查询收藏（保存 / 载入 / 覆盖 / 删除）", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "对象列表" }).click();
  const ol = page.locator("[data-object-list]");
  await expect(ol.locator("[data-object-summary]")).toHaveText("4 张表，1 个视图，共 324.7 KB");
  const names = () => ol.locator("tbody tr").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-object")));
  // 默认按名称；点「行数」先降序再升序；并列的按名称
  expect(await names()).toEqual(["logs", "orders", "slow_big", "users", "v_users"]);
  await ol.getByRole("columnheader", { name: /行数/ }).click();
  await expect(ol.getByRole("columnheader", { name: /行数/ })).toHaveAttribute("aria-sort", "descending");
  expect(await names()).toEqual(["users", "v_users", "slow_big", "orders", "logs"]);
  await ol.getByRole("columnheader", { name: /行数/ }).click();
  expect(await names()).toEqual(["logs", "orders", "slow_big", "users", "v_users"]);
  await expect(ol.locator('[data-object="users"]')).toContainText("1,234");
  await expect(ol.locator('[data-object="v_users"]')).toContainText("视图");
  // 按注释筛选
  await ol.getByPlaceholder("按名称或注释筛选").fill("用户");
  expect(await names()).toEqual(["users"]);
  await ol.getByPlaceholder("按名称或注释筛选").fill("zzz");
  await expect(ol.getByText("没有符合条件的表")).toBeVisible();
  await ol.getByPlaceholder("按名称或注释筛选").fill("");

  // 右键 → 设计表；工具条 → 新建表
  await ol.locator('[data-object="logs"]').click({ button: "right" });
  await page.getByRole("menuitem", { name: "设计表…" }).click();
  const dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("设计表 · shop.logs");
  await dlg.getByRole("button", { name: "取消" }).click();
  await ol.locator('[data-object="v_users"]').click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "打开数据" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "设计表…" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await ol.getByRole("button", { name: "新建表" }).click();
  await expect(dlg).toContainText("新建表 · shop");
  await dlg.getByRole("button", { name: "取消" }).click();

  // 双击打开表数据；再从树上的悬停按钮回到对象列表（不会开第二个）
  await ol.locator('[data-object="orders"]').dblclick();
  await expect(page.locator("[data-grid]").getByText("0xdeadbeef")).toBeVisible();
  const tabs = page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab");
  await expect(tabs).toHaveCount(2);
  await tree.getByRole("treeitem", { name: "shop", exact: true }).hover();
  await tree.getByRole("button", { name: "shop 的对象列表" }).click();
  await expect(tabs).toHaveCount(2);
  await expect(tabs.nth(0)).toHaveAttribute("aria-selected", "true");
  await page.screenshot({ path: "e2e/shots/27-db-object-list.png" });

  // ---- 查询收藏 ----
  await page.getByRole("button", { name: "新建查询" }).click();
  let q = page.locator("[data-query-tab]").last();
  // 编辑器是空的：说明原因，不能保存
  await q.getByRole("button", { name: "收藏当前 SQL" }).click();
  await expect(dlg.getByText("编辑器是空的，没有可收藏的 SQL")).toBeVisible();
  await dlg.getByPlaceholder("例如：每日订单统计").fill("x");
  await expect(dlg.getByRole("button", { name: "保存" })).toBeDisabled();
  await dlg.getByRole("button", { name: "取消" }).click();
  // 收藏夹是空的
  await q.getByRole("button", { name: "收藏夹" }).click();
  await expect(page.locator("[data-favorites]")).toContainText("还没有收藏");
  await page.keyboard.press("Escape");

  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT * FROM users");
  await q.getByRole("button", { name: "收藏当前 SQL" }).click();
  await expect(dlg.locator("pre")).toHaveText("SELECT * FROM users");
  await dlg.getByPlaceholder("例如：每日订单统计").fill("全部用户");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  // 在另一个查询标签里从收藏夹载入
  await page.getByRole("button", { name: "新建查询" }).click();
  q = page.locator("[data-query-tab]").last();
  await expect(q.locator(".cm-content")).toContainText("输入 SQL"); // 空编辑器只有占位提示
  await q.getByRole("button", { name: "收藏夹" }).click();
  await page.locator("[data-favorites]").getByRole("menuitem", { name: /全部用户/ }).click();
  await expect(q.locator(".cm-content")).toHaveText("SELECT * FROM users");
  // 载入后能直接执行
  await q.getByRole("button", { name: "执行", exact: true }).click();
  await expect(q.locator("[data-result-status]")).toContainText("500 行");

  // 同名再存：提示会覆盖，按钮变成「覆盖」；存完仍然只有一条，内容是新的
  await q.locator(".cm-content").click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("SELECT 1");
  await q.getByRole("button", { name: "收藏当前 SQL" }).click();
  await dlg.getByPlaceholder("例如：每日订单统计").fill("全部用户");
  await expect(dlg.getByText("已经有同名的收藏，保存会覆盖它的内容")).toBeVisible();
  await dlg.getByRole("button", { name: "覆盖" }).click();
  await expect(dlg).toBeHidden();
  await q.getByRole("button", { name: "收藏当前 SQL" }).click();
  await dlg.getByPlaceholder("例如：每日订单统计").fill("另一条");
  await dlg.getByRole("button", { name: "保存" }).click();
  await q.getByRole("button", { name: "收藏夹" }).click();
  const fav = page.locator("[data-favorites]").getByRole("menuitem");
  await expect(fav).toHaveCount(2);
  await expect(fav.filter({ hasText: "全部用户" })).toContainText("SELECT 1");
  await page.screenshot({ path: "e2e/shots/28-db-favorites.png" });
  // 删除一条：菜单不关，编辑器内容不变
  await page.getByRole("button", { name: "删除收藏「另一条」" }).click();
  await expect(fav).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(q.locator(".cm-content")).toHaveText("SELECT 1");
  const stored = await page.evaluate(() => Object.values((window as unknown as { __QIMEN_MOCK__: { favorites: Record<string, { name: string; sql: string }[]> } }).__QIMEN_MOCK__.favorites)[0].map((f) => [f.name, f.sql]));
  expect(stored).toEqual([["全部用户", "SELECT 1"]]);
});
