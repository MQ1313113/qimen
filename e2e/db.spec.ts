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
  // 删除一条：先问一句（删掉就找不回来了），确认了才删；编辑器内容不变
  await page.getByRole("button", { name: "删除收藏「另一条」" }).click();
  await page.getByRole("dialog", { name: "删除收藏" }).getByRole("button", { name: "删除" }).click();
  await expect(page.getByRole("dialog", { name: "删除收藏" })).toBeHidden();
  await q.getByRole("button", { name: "收藏夹" }).click();
  await expect(fav).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(q.locator(".cm-content")).toHaveText("SELECT 1");
  const stored = await page.evaluate(() => Object.values((window as unknown as { __QIMEN_MOCK__: { favorites: Record<string, { name: string; sql: string }[]> } }).__QIMEN_MOCK__.favorites)[0].map((f) => [f.name, f.sql]));
  expect(stored).toEqual([["全部用户", "SELECT 1"]]);
});

const setMock = (page: Page, patch: Record<string, unknown>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, p), patch);

test("数据库：新建数据库（字符集 / 排序规则 / 预览 SQL）、删除数据库（要把名称输一遍）、表的重命名 / 清空 / 删除", async ({ page }) => {
  type M = { dbCreated?: { name: string; kind: string | null; charset: string | null; collation: string | null }[]; dbDropped?: string[]; tableOps?: { schema: string; table: string; op: { type: string; to?: string }; confirmed: boolean }[]; sql: Record<string, Record<string, { rows: unknown[] }>> };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });

  // ---- 新建数据库：对象树上面的加号 ----
  await page.getByRole("button", { name: "新建数据库" }).click();
  const create = page.getByRole("dialog", { name: "新建数据库" });
  await expect(create.getByRole("button", { name: "创建" })).toBeDisabled();
  // 有 utf8mb4 就默认选它，不跟着服务器的默认（latin1）走
  await expect(create.getByLabel(/^字符集/)).toHaveValue("utf8mb4");
  await create.getByLabel("数据库名称").fill("新库");
  await expect(create.locator("[data-sql-preview]")).toHaveText("CREATE DATABASE `新库` CHARACTER SET utf8mb4;");
  // 排序规则只列这个字符集的
  await expect(create.getByLabel(/^排序规则/).locator("option")).toHaveText(["字符集的默认（utf8mb4_0900_ai_ci）", "utf8mb4_0900_ai_ci", "utf8mb4_bin", "utf8mb4_general_ci"]);
  await create.getByLabel(/^排序规则/).selectOption("utf8mb4_bin");
  await expect(create.locator("[data-sql-preview]")).toHaveText("CREATE DATABASE `新库` CHARACTER SET utf8mb4 COLLATE utf8mb4_bin;");
  await create.getByRole("button", { name: "创建" }).click();
  await expect(create).toBeHidden();
  await expect(item("新库")).toBeVisible();
  expect((await m()).dbCreated!.at(-1)).toMatchObject({ name: "新库", kind: "database", charset: "utf8mb4", collation: "utf8mb4_bin" });

  // 同名的建不了第二次：原因显示在对话框里，对话框不关
  await item("shop").click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建数据库…" }).click();
  await create.getByLabel("数据库名称").fill("新库");
  await create.getByLabel(/^字符集/).selectOption("");
  await expect(create.locator("[data-sql-preview]")).toHaveText("CREATE DATABASE `新库`;");
  await create.getByRole("button", { name: "创建" }).click();
  await expect(create.getByRole("alert")).toContainText("database exists");
  await create.getByRole("button", { name: "取消" }).click();

  // ---- 删除数据库：要把名称原样输一遍 ----
  await item("新库").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除数据库…" }).click();
  const drop = page.getByRole("dialog", { name: "删除数据库" });
  await expect(drop).toContainText("删了就找不回来");
  await expect(drop.locator("[data-sql-preview]")).toHaveText("DROP DATABASE `新库`;");
  const dropBtn = drop.getByRole("button", { name: "删除数据库" });
  await expect(dropBtn).toBeDisabled();
  await drop.getByLabel("输入数据库名称确认").fill("新");
  await expect(dropBtn).toBeDisabled();
  await drop.getByLabel("输入数据库名称确认").fill("新库");
  await dropBtn.click();
  await expect(drop).toBeHidden();
  await expect(item("新库")).toHaveCount(0);
  expect((await m()).dbDropped).toEqual(["新库"]);
  // 系统库的菜单里没有「删除」
  await page.getByTitle("显示系统库").click();
  await item("mysql").click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "新建数据库…" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "删除数据库…" })).toHaveCount(0);
  await page.keyboard.press("Escape");

  // ---- 表：重命名 ----
  await item("shop").click();
  await item("shop.logs").click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  const rename = page.getByRole("dialog", { name: "重命名表" });
  // 名字没变之前不能点
  await expect(rename.getByRole("button", { name: "重命名" })).toBeDisabled();
  await rename.getByLabel("新名称").fill("users");
  await expect(rename.locator("[data-sql-preview]")).toHaveText("RENAME TABLE `shop`.`logs` TO `shop`.`users`;");
  await rename.getByRole("button", { name: "重命名" }).click();
  await expect(rename.getByRole("alert")).toContainText("already exists");
  await rename.getByLabel("新名称").fill("logs2");
  await rename.getByRole("button", { name: "重命名" }).click();
  await expect(rename).toBeHidden();
  await expect(item("shop.logs2")).toBeVisible();
  await expect(item("shop.logs")).toHaveCount(0);

  // ---- 表：清空（开着的数据页跟着变空）、删除（开着的标签关掉）----
  await item("shop.logs2").dblclick();
  const grid = page.locator("[data-grid]");
  await expect(grid.getByRole("gridcell", { name: "boot", exact: true })).toBeVisible();
  await item("shop.logs2").click({ button: "right" });
  await page.getByRole("menuitem", { name: "清空表…" }).click();
  const truncate = page.getByRole("dialog", { name: "清空表" });
  await expect(truncate).toContainText("全部的行");
  await expect(truncate.locator("[data-sql-preview]")).toHaveText("TRUNCATE TABLE `shop`.`logs2`;");
  await truncate.getByRole("button", { name: "清空" }).click();
  await expect(truncate).toBeHidden();
  await expect(grid.getByRole("gridcell", { name: "boot", exact: true })).toHaveCount(0);
  expect((await m()).sql.shop.logs2.rows).toEqual([]);
  await item("shop.logs2").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除表…" }).click();
  const del = page.getByRole("dialog", { name: "删除表" });
  await expect(del.locator("[data-sql-preview]")).toHaveText("DROP TABLE `shop`.`logs2`;");
  await del.getByRole("button", { name: "删除表" }).click();
  await expect(del).toBeHidden();
  await expect(item("shop.logs2")).toHaveCount(0);
  await expect(page.getByRole("tab", { name: /logs2/ })).toHaveCount(0);
  expect((await m()).tableOps!.map((o) => o.op.type)).toEqual(["rename", "truncate", "drop"]);

  // 视图：能删、能改名，不能清空
  await item("shop.v_users").click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "删除视图…" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "清空表…" })).toHaveCount(0);
  await page.keyboard.press("Escape");
});

test("数据库：转储 SQL 文件（整库 / 仅结构 / 只挑几张表 / 取消）与运行 SQL 文件（进度 / 出错停下 / 继续 / 跑完刷新对象树）", async ({ page }) => {
  type Dump = { schema: string; path: string; options: { content: string; tables: string[] | null; dropFirst: boolean; stripDefiner: boolean } };
  type Run = { path: string; options: { schema: string | null; continueOnError: boolean }; confirmed: boolean };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { dumps?: Dump[]; sqlFileRuns?: Run[]; revealed?: string } }).__QIMEN_MOCK__);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await item("shop").click();
  await expect(item("shop.users")).toBeVisible();
  const dump = page.getByRole("dialog", { name: "转储 SQL 文件" });
  const phase = dump.locator("[data-dump]");

  // ---- 整库、仅结构、不删旧表 ----
  await item("shop").click({ button: "right" });
  await page.getByRole("menuitem", { name: "转储 SQL 文件…" }).click();
  await expect(dump).toContainText("转储整个数据库「shop」：表、视图、存储过程、函数、触发器");
  await expect(dump.getByRole("radio", { name: "结构和数据" })).toHaveAttribute("aria-checked", "true");
  await dump.getByRole("radio", { name: "仅结构" }).click();
  await dump.getByLabel("建之前先删掉同名的表（导回去时覆盖旧的）").uncheck();
  await dump.getByRole("button", { name: "选择保存位置并开始" }).click();
  await expect(phase).toHaveAttribute("data-dump", "done");
  await expect(dump).toContainText("转储完成：4 张表、1 个视图、2 个其他对象，0 行数据");
  await expect(dump).toContainText("/Users/test/Downloads/shop.sql");
  expect((await m()).dumps!.at(-1)).toEqual({ schema: "shop", path: "/Users/test/Downloads/shop.sql", options: { content: "structure", tables: null, dropFirst: false, stripDefiner: true } });
  await dump.getByRole("button", { name: "在文件夹中显示" }).click();
  await expect.poll(async () => (await m()).revealed).toBe("/Users/test/Downloads/shop.sql");
  await dump.getByText("关闭", { exact: true }).click();
  await expect(dump).toBeHidden();

  // ---- 只挑其中几张：一张都没选时不能开始 ----
  await item("shop").click({ button: "right" });
  await page.getByRole("menuitem", { name: "转储 SQL 文件…" }).click();
  await dump.getByLabel("只转储其中几张表（不勾 = 整个库，存储过程、函数也带上）").check();
  const pick = dump.locator("[data-dump-pick]");
  await expect(pick).toContainText("已选 5 / 5");
  await pick.getByRole("button", { name: "全不选" }).click();
  await expect(dump.getByRole("button", { name: "选择保存位置并开始" })).toBeDisabled();
  await pick.getByLabel("users", { exact: true }).check();
  await pick.getByLabel(/^v_users/).check();
  await expect(dump).toContainText("里选中的 2 张表 / 视图");
  await dump.getByRole("button", { name: "选择保存位置并开始" }).click();
  await expect(phase).toHaveAttribute("data-dump", "done");
  await expect(dump).toContainText("转储完成：1 张表、1 个视图，1,234 行数据");
  expect((await m()).dumps!.at(-1)!.options).toEqual({ content: "all", tables: ["users", "v_users"], dropFirst: true, stripDefiner: true });
  await dump.getByText("关闭", { exact: true }).click();

  // ---- 从表的右键菜单进来：只转储这一张，文件名默认是表名 ----
  await item("shop.orders").click({ button: "right" });
  await page.getByRole("menuitem", { name: "转储 SQL 文件…" }).click();
  await expect(dump).toContainText("只转储数据库「shop」里的 orders");
  await expect(dump.getByLabel(/只转储其中几张表/)).toHaveCount(0);
  await dump.getByRole("button", { name: "选择保存位置并开始" }).click();
  await expect(phase).toHaveAttribute("data-dump", "done");
  expect((await m()).dumps!.at(-1)).toMatchObject({ path: "/Users/test/Downloads/orders.sql", options: { tables: ["orders"] } });
  await dump.getByText("关闭", { exact: true }).click();

  // ---- 取消：回到选项那一步，没有生成文件；后端提醒的事（哪些没导出）显示出来 ----
  await setMock(page, { dumpSlow: true, dumpNotes: ["函数 f_secret 没有导出：当前账号看不到它的定义"] });
  await item("shop").click({ button: "right" });
  await page.getByRole("menuitem", { name: "转储 SQL 文件…" }).click();
  await dump.getByRole("button", { name: "选择保存位置并开始" }).click();
  await expect(dump).toContainText("slow_big");
  await expect(dump).toContainText(/第 \d \/ 4 张/);
  await dump.getByRole("button", { name: "取消转储" }).click();
  await expect(phase).toHaveAttribute("data-dump", "options");
  expect((await m()).dumps).toHaveLength(3);
  await setMock(page, { dumpSlow: false });
  await dump.getByRole("button", { name: "选择保存位置并开始" }).click();
  await expect(phase).toHaveAttribute("data-dump", "done");
  await expect(dump.locator("[data-job-notes]")).toContainText("函数 f_secret 没有导出");
  await dump.getByText("关闭", { exact: true }).click();

  // ---- 运行 SQL 文件：选文件 → 开始 → 进度 → 结果；关掉后对象树里多出文件建的表 ----
  await setMock(page, {
    nextOpenPath: "/tmp/ok.sql",
    sqlFiles: { "/tmp/ok.sql": { statements: 40, creates: "imported", encoding: "GBK / GB18030", notes: ["跳过了文件里的 SET @@GLOBAL.GTID_PURGED"] }, "/tmp/bad.sql": { statements: 10, failAt: 4 }, "/tmp/slow.sql": { statements: 500, slow: 50 }, "/tmp/tx.sql": { statements: 10, failAt: 4, inTx: true, creates: "half_done" } },
  });
  await item("shop").click({ button: "right" });
  await page.getByRole("menuitem", { name: "运行 SQL 文件…" }).click();
  const run = page.getByRole("dialog", { name: "运行 SQL 文件" });
  await expect(run).toContainText("文件在另开的一条连接上运行，不影响你正在用的查询页");
  const state = run.locator("[data-run-file]");
  await expect(run.getByLabel("在哪个数据库里执行")).toHaveValue("shop");
  await expect(run.getByRole("button", { name: "开始" })).toBeDisabled();
  await run.getByRole("button", { name: "浏览…" }).click();
  await expect(run.getByLabel("SQL 文件")).toHaveValue("/tmp/ok.sql");
  await run.getByRole("button", { name: "开始" }).click();
  await expect(state).toHaveAttribute("data-run-file", "done");
  await expect(run.locator("[data-run-result]")).toHaveText("运行完成：成功 40 条");
  await expect(run).toContainText("按 GBK / GB18030 读取");
  await expect(run.locator("[data-job-notes]")).toContainText("GTID_PURGED");
  expect((await m()).sqlFileRuns!.at(-1)).toEqual({ path: "/tmp/ok.sql", options: { schema: "shop", continueOnError: false }, confirmed: false });
  await run.getByText("关闭", { exact: true }).click();
  await expect(item("shop.imported")).toBeVisible();

  // 出错就停下：说清停在哪一行、哪条语句、为什么
  await page.getByRole("button", { name: "运行 SQL 文件", exact: true }).click();
  await run.getByLabel("SQL 文件").fill("/tmp/bad.sql");
  await run.getByRole("button", { name: "开始" }).click();
  await expect(run.locator("[data-run-result]")).toHaveText("出错后停下了：成功 3 条，失败 1 条");
  await expect(run.locator("[data-run-errors]")).toContainText("第 8 行：[1062] Duplicate entry");
  await expect(run.locator("[data-run-errors]")).toContainText("INSERT INTO t VALUES (4)");
  await expect(run).toContainText("前面执行成功的语句已经生效，后面的没有执行");
  await run.getByText("关闭", { exact: true }).click();
  // 文件把语句包在事务里、停在了半路：那个事务撤销了，不能再说「前面的已经生效」
  await page.getByRole("button", { name: "运行 SQL 文件", exact: true }).click();
  await run.getByLabel("SQL 文件").fill("/tmp/tx.sql");
  await run.getByRole("button", { name: "开始" }).click();
  await expect(run.locator("[data-run-result]")).toHaveText("出错后停下了：成功 3 条，失败 1 条");
  await expect(run).toContainText("后面的语句没有执行");
  await expect(run).not.toContainText("前面执行成功的语句已经生效");
  await expect(run.locator("[data-job-notes]")).toContainText("这个事务里已经执行的语句撤销了，没有生效");
  await run.getByText("关闭", { exact: true }).click();
  await expect(item("shop.half_done")).toHaveCount(0);
  // 勾了「遇到错误继续」：后面的照样执行
  await page.getByRole("button", { name: "运行 SQL 文件", exact: true }).click();
  await run.getByLabel("SQL 文件").fill("/tmp/bad.sql");
  await run.getByLabel("遇到错误继续执行后面的语句（不勾 = 出错就停下）").check();
  await run.getByRole("button", { name: "开始" }).click();
  await expect(run.locator("[data-run-result]")).toHaveText("运行完了，但有语句失败：成功 9 条，失败 1 条");
  expect((await m()).sqlFileRuns!.at(-1)!.options).toEqual({ schema: "shop", continueOnError: true });
  await run.getByText("关闭", { exact: true }).click();
  // 文件打不开：没有运行，可以返回重选
  await page.getByRole("button", { name: "运行 SQL 文件", exact: true }).click();
  await run.getByLabel("SQL 文件").fill("/tmp/none.sql");
  await run.getByRole("button", { name: "开始" }).click();
  await expect(state).toHaveAttribute("data-run-file", "error");
  await expect(run).toContainText("没有运行：参数无效：打不开 /tmp/none.sql");
  await run.getByRole("button", { name: "返回" }).click();
  // 大文件可以中途停止
  await run.getByLabel("SQL 文件").fill("/tmp/slow.sql");
  await run.getByRole("button", { name: "开始" }).click();
  await expect(run.getByRole("progressbar")).toBeVisible();
  await expect(run).toContainText(/已执行 \d+ 条语句/);
  await run.getByRole("button", { name: "停止" }).click();
  await expect(run.locator("[data-run-result]")).toContainText("已停止：成功");
  await run.getByText("关闭", { exact: true }).click();
  await expect(run).toBeHidden();
});

test("数据库：只读连接能转储，但没有新建 / 删除 / 运行 SQL 文件的入口", async ({ page }) => {
  await openMysql(page, { name: "ro-db", database: "shop", readOnly: true });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await expect(page.getByRole("button", { name: "新建数据库" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "运行 SQL 文件", exact: true })).toHaveCount(0);
  await item("shop").click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "转储 SQL 文件…" })).toBeVisible();
  for (const name of ["运行 SQL 文件…", "新建数据库…", "删除数据库…"]) await expect(page.getByRole("menuitem", { name })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await item("shop").click();
  await item("shop.users").click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "转储 SQL 文件…" })).toBeVisible();
  for (const name of ["重命名…", "清空表…", "删除表…"]) await expect(page.getByRole("menuitem", { name })).toHaveCount(0);
  await page.keyboard.press("Escape");
});

test("数据库：生产连接运行 SQL 文件要先勾确认，删表的对话框里有生产环境的提示", async ({ page }) => {
  type M = { sqlFileRuns?: { confirmed: boolean }[]; tableOps?: { confirmed: boolean; op: { type: string } }[] };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
  await openMysql(page, { name: "prod-db", database: "shop", env: "prod" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await setMock(page, { sqlFiles: { "/tmp/p.sql": { statements: 3 } } });
  await page.getByRole("button", { name: "运行 SQL 文件", exact: true }).click();
  const run = page.getByRole("dialog", { name: "运行 SQL 文件" });
  await expect(run).toContainText("这是生产环境的连接：文件里的语句会直接执行，不会逐条确认");
  await run.getByLabel("SQL 文件").fill("/tmp/p.sql");
  await expect(run.getByRole("button", { name: "开始" })).toBeDisabled();
  await run.getByLabel("我确认要在这个生产环境的连接上运行这个文件").check();
  await run.getByRole("button", { name: "开始" }).click();
  await expect(run.locator("[data-run-result]")).toHaveText("运行完成：成功 3 条");
  expect((await m()).sqlFileRuns!.at(-1)!.confirmed).toBe(true);
  await run.getByText("关闭", { exact: true }).click();

  await item("shop").click();
  await item("shop.logs").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除表…" }).click();
  const del = page.getByRole("dialog", { name: "删除表" });
  await expect(del).toContainText("这是生产环境的连接，请确认没有选错");
  await del.getByRole("button", { name: "删除表" }).click();
  await expect(del).toBeHidden();
  await expect(item("shop.logs")).toHaveCount(0);
  expect((await m()).tableOps!.at(-1)).toMatchObject({ confirmed: true, op: { type: "drop" } });
  // 删库的对话框同样有提示
  await item("empty_db").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除数据库…" }).click();
  await expect(page.getByRole("dialog", { name: "删除数据库" })).toContainText("这是生产环境的连接，请确认没有选错");
});

test("数据库：PostgreSQL 的树里一层是「模式」，新建时可以选模式或数据库；SQLite 没有新建 / 删除库的入口", async ({ page }) => {
  type M = { dbCreated?: { name: string; kind: string | null }[] };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
  const open = async (kind: "postgres" | "sqlite", name: string) => {
    await page.getByTitle("新建连接").click();
    const dlg = page.getByRole("dialog");
    await dlg.locator("select").first().selectOption(kind);
    await dlg.getByPlaceholder("例如：生产-订单库").fill(name);
    if (kind === "sqlite") await dlg.getByPlaceholder("/path/to/data.db").fill("/tmp/app.db");
    else await dlg.getByPlaceholder("IP 或域名").fill("pg.local");
    await dlg.getByRole("button", { name: "保存" }).click();
    await expect(dlg).toBeHidden();
    await page.getByRole("treeitem", { name: new RegExp(name) }).dblclick();
    await expect(page.getByRole("tree", { name: "数据库对象" }).last().getByRole("treeitem", { name: "shop", exact: true })).toBeVisible();
  };

  // ---- PostgreSQL：默认建的是模式（左边树里那一层）----
  await open("postgres", "pg-db");
  const tree = page.getByRole("tree", { name: "数据库对象" }).last();
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await page.getByRole("button", { name: "新建模式" }).click();
  const schemaDlg = page.getByRole("dialog", { name: "新建模式" });
  await expect(schemaDlg.getByRole("radio", { name: "模式" })).toHaveAttribute("aria-checked", "true");
  // 字符集、排序规则是 MySQL 才有的
  await expect(schemaDlg.getByLabel(/^字符集/)).toHaveCount(0);
  await expect(schemaDlg.locator("[data-create-elsewhere]")).toHaveCount(0);
  await schemaDlg.getByLabel("模式名称").fill("报表");
  await expect(schemaDlg.locator("[data-sql-preview]")).toHaveText('CREATE SCHEMA "报表";');
  await schemaDlg.getByRole("button", { name: "创建" }).click();
  await expect(schemaDlg).toBeHidden();
  await expect(item("报表")).toBeVisible();

  // 改成建数据库：标题跟着变，并说明新库不会出现在左边
  await item("shop").click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建模式…" }).click();
  await schemaDlg.getByRole("radio", { name: "数据库" }).click();
  const dbDlg = page.getByRole("dialog", { name: "新建数据库" });
  await expect(dbDlg.locator("[data-create-elsewhere]")).toContainText("新建的数据库不会出现在左边");
  await dbDlg.getByLabel("数据库名称").fill("warehouse");
  await dbDlg.getByRole("button", { name: "创建" }).click();
  await expect(dbDlg).toBeHidden();
  await expect(item("warehouse")).toHaveCount(0);
  expect((await m()).dbCreated).toMatchObject([{ name: "报表", kind: "schema" }, { name: "warehouse", kind: "database" }]);

  // 右键菜单、删除确认里说的也是「模式」；转储时说明导回去建在同名的模式里
  await item("报表").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除模式…" }).click();
  const drop = page.getByRole("dialog", { name: "删除模式" });
  await expect(drop.getByRole("button", { name: "删除模式" })).toBeDisabled();
  await drop.getByLabel("输入模式名称确认").fill("报表");
  await drop.getByRole("button", { name: "删除模式" }).click();
  await expect(drop).toBeHidden();
  await expect(item("报表")).toHaveCount(0);
  await item("shop").click({ button: "right" });
  await page.getByRole("menuitem", { name: "转储 SQL 文件…" }).click();
  const dump = page.getByRole("dialog", { name: "转储 SQL 文件" });
  await expect(dump).toContainText("转储整个模式「shop」");
  await expect(dump).toContainText("导回去时会建在同名的模式「shop」里");
  // DEFINER 是 MySQL 才有的选项
  await expect(dump.getByLabel(/DEFINER/)).toHaveCount(0);
  await dump.getByRole("button", { name: "取消" }).click();

  // ---- SQLite：一个文件就是一个库，没有新建 / 删除；转储和运行 SQL 文件照常有 ----
  await open("sqlite", "lite-db");
  const lite = page.getByRole("tree", { name: "数据库对象" }).last();
  await expect(page.getByRole("button", { name: /^新建(数据库|模式)$/ }).last()).toBeHidden();
  await lite.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "转储 SQL 文件…" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "运行 SQL 文件…" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: /^(新建|删除)(数据库|模式)…$/ })).toHaveCount(0);
  await page.keyboard.press("Escape");
});

test("数据库：对象列表页上的转储 / 运行 SQL 文件按钮，行的右键菜单能改名、删除，列表跟着刷新", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "对象列表" }).click();
  const ol = page.locator("[data-object-list]");
  const names = () => ol.locator("tbody tr").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-object")));
  await expect(ol.locator('[data-object="users"]')).toBeVisible();

  // 工具条：转储的是这个库整个；运行文件默认在这个库里执行
  await ol.getByRole("button", { name: "转储 SQL 文件" }).click();
  const dump = page.getByRole("dialog", { name: "转储 SQL 文件" });
  await expect(dump).toContainText("转储整个数据库「shop」");
  await dump.getByRole("button", { name: "取消" }).click();
  await ol.getByRole("button", { name: "运行 SQL 文件" }).click();
  const run = page.getByRole("dialog", { name: "运行 SQL 文件" });
  await expect(run.getByLabel("在哪个数据库里执行")).toHaveValue("shop");
  await run.getByRole("button", { name: "取消" }).click();

  // 行的右键菜单：只转储这一张
  await ol.locator('[data-object="orders"]').click({ button: "right" });
  await page.getByRole("menuitem", { name: "转储 SQL 文件…" }).click();
  await expect(dump).toContainText("只转储数据库「shop」里的 orders");
  await dump.getByRole("button", { name: "取消" }).click();

  // 改名、删除：列表和左边的树一起变
  await ol.locator('[data-object="logs"]').click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  const rename = page.getByRole("dialog", { name: "重命名表" });
  await rename.getByLabel("新名称").fill("audit");
  await rename.getByRole("button", { name: "重命名" }).click();
  await expect(rename).toBeHidden();
  await expect(ol.locator('[data-object="audit"]')).toBeVisible();
  await ol.locator('[data-object="v_users"]').click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "清空表…" })).toHaveCount(0);
  await page.getByRole("menuitem", { name: "删除视图…" }).click();
  const del = page.getByRole("dialog", { name: "删除视图" });
  await expect(del.locator("[data-sql-preview]")).toHaveText("DROP VIEW `shop`.`v_users`;");
  await del.getByRole("button", { name: "删除视图" }).click();
  await expect(del).toBeHidden();
  await expect(ol.locator('[data-object="v_users"]')).toHaveCount(0);
  expect(await names()).toEqual(["audit", "orders", "slow_big", "users"]);
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await expect(tree.getByRole("treeitem", { name: "shop.audit", exact: true })).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: "shop.v_users", exact: true })).toHaveCount(0);
});

test("数据库：查询页在自己选的库里执行，可以换库，USE 之后跟着走；运行 SQL 文件可以改目标库", async ({ page }) => {
  type M = { dbQueryIn?: { sql: string; schema: string | null }[]; sqlFileRuns?: { options: { schema: string | null } }[] };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
  // 这个连接没有设默认库
  await openMysql(page);
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const queries = page.locator("[data-query-tab]");
  const picker = (i: number) => queries.nth(i).getByLabel("执行所在的数据库");

  // 没有默认库、库又不止一个：新开的查询页没选库，写明「没选」而不是悄悄用某一个
  await page.getByRole("button", { name: /新建查询/ }).click();
  await expect(picker(0)).toHaveValue("");
  await expect(picker(0).locator("option:checked")).toHaveText("（没选）");

  // 在 shop 上点「在此库新建查询」：语句真的在 shop 里执行（原来只是把库名显示出来）
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "在此库新建查询" }).click();
  const q = queries.nth(1);
  await expect(picker(1)).toHaveValue("shop");
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT * FROM users");
  await q.getByRole("button", { name: "执行", exact: true }).click();
  await expect(q.locator("[data-result-status]")).toContainText("500 行");
  expect((await m()).dbQueryIn!.at(-1)).toEqual({ sql: "SELECT * FROM users", schema: "shop" });

  // 换一个库：同一条语句就到那个库里找表
  await picker(1).selectOption("empty_db");
  await q.getByRole("button", { name: "执行", exact: true }).click();
  await expect(q.locator("[data-result-error]")).toContainText("1146");
  expect((await m()).dbQueryIn!.at(-1)!.schema).toBe("empty_db");

  // 批里 USE 了别的库：执行完这个查询页跟着换过去；另一个查询页不受影响
  await q.locator(".cm-content").click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("USE shop; SELECT * FROM users");
  await q.getByRole("button", { name: "执行全部" }).click();
  await expect(q.locator("[data-result-status]")).toContainText("500 行");
  await expect(picker(1)).toHaveValue("shop");
  await expect(picker(0)).toHaveValue("");

  // 再新建查询：默认用正在看的这个库
  await page.getByRole("button", { name: /新建查询/ }).click();
  await expect(picker(2)).toHaveValue("shop");

  // 运行 SQL 文件：默认也是正在看的这个库，可以在对话框里改；不指定时说清后果
  await setMock(page, { sqlFiles: { "/tmp/a.sql": { statements: 2 } } });
  await page.getByRole("button", { name: "运行 SQL 文件", exact: true }).click();
  const run = page.getByRole("dialog", { name: "运行 SQL 文件" });
  const target = run.getByLabel("在哪个数据库里执行");
  await expect(target).toHaveValue("shop");
  // 系统库不在候选里
  await expect(target.locator("option")).toHaveText(["（不指定）", "shop", "empty_db"]);
  await expect(run.locator("[data-run-unpicked]")).toHaveCount(0);
  await target.selectOption("");
  await expect(run.locator("[data-run-unpicked]")).toContainText("没有选择数据库");
  await target.selectOption("empty_db");
  await run.getByLabel("SQL 文件").fill("/tmp/a.sql");
  await run.getByRole("button", { name: "开始" }).click();
  await expect(run.locator("[data-run-result]")).toHaveText("运行完成：成功 2 条");
  expect((await m()).sqlFileRuns!.at(-1)!.options.schema).toBe("empty_db");
  await run.getByText("关闭", { exact: true }).click();
});

test("数据库：连接断了有「重新连接」，开着的标签和写了一半的 SQL 都留着；一开始连不上也能重试", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  const grid = page.locator("[data-grid]").first();
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT * FROM users WHERE id = 7");
  const lost = page.locator("[data-db-lost]");
  const inner = page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab");
  await expect(lost).toHaveCount(0);

  // ---- 服务器那头断了，执行查询才发现 ----
  await setMock(page, { dbLost: true });
  await q.getByRole("button", { name: "执行", exact: true }).click();
  await expect(q.locator("[data-result-error]")).toContainText("连接被对方中断");
  await expect(lost).toContainText("和服务器的连接断开了");
  // 服务器还没起来：重新连接失败，原因写在横幅里，标签一个不少
  await setMock(page, { dbDown: true });
  await lost.getByRole("button", { name: "重新连接" }).click();
  await expect(lost).toContainText("连接被拒绝");
  await expect(inner).toHaveCount(2);
  // 服务器好了：重新连接，横幅消失，写了一半的 SQL 还在
  await setMock(page, { dbDown: false });
  await lost.getByRole("button", { name: "重新连接" }).click();
  await expect(lost).toHaveCount(0);
  await expect(q.locator(".cm-content")).toContainText("SELECT * FROM users WHERE id = 7");
  await q.getByRole("button", { name: "执行", exact: true }).click();
  await expect(q.locator("[data-result-status]")).toContainText("500 行");

  // ---- 断在读表数据的时候：横幅里带着原因；重新连上之后这张表自己重新读 ----
  await inner.nth(0).click();
  await setMock(page, { dbLost: true });
  await page.getByRole("button", { name: "刷新数据" }).click();
  await expect(lost).toContainText("连接被对方中断");
  await lost.getByRole("button", { name: "重新连接" }).click();
  await expect(lost).toHaveCount(0);
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await expect(page.locator("[data-range]")).toHaveText("第 1–500 行，共 1,234 行");

  // ---- 一开始就连不上：说清是哪个连接、什么原因，给一个「重新连接」----
  await setMock(page, { dbDown: true });
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("mysql");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("down-db");
  await dlg.getByPlaceholder("IP 或域名").fill("down.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /down-db/ }).dblclick();
  const failed = page.locator("[data-db-connect-error]");
  await expect(failed).toContainText("没有连上「down-db」");
  await expect(failed).toContainText("连接被拒绝");
  await setMock(page, { dbDown: false });
  await failed.getByRole("button", { name: "重新连接" }).click();
  await expect(failed).toHaveCount(0);
  await expect(page.getByRole("tree", { name: "数据库对象" }).last().getByRole("treeitem", { name: "shop", exact: true })).toBeVisible();
});

test("数据库：闲着的连接定时保活；探到已经断了就直接提示重新连接", async ({ page }) => {
  const pings = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { dbPings?: number } }).__QIMEN_MOCK__.dbPings ?? 0);
  // 用假的时钟：保活是每 4 分钟一次
  await page.clock.install();
  await openMysql(page, { database: "shop" });
  expect(await pings()).toBe(0);
  await page.clock.fastForward(241_000);
  await expect.poll(pings).toBe(1);
  await expect(page.locator("[data-db-lost]")).toHaveCount(0);
  // 连接被掐掉了：下一次保活就发现，不用等用户点了什么才报错
  await setMock(page, { dbLost: true });
  await page.clock.fastForward(241_000);
  await expect(page.locator("[data-db-lost]")).toContainText("连接被对方中断");
  await page.locator("[data-db-lost]").getByRole("button", { name: "重新连接" }).click();
  await expect(page.locator("[data-db-lost]")).toHaveCount(0);
});

test("数据表格：列名不被类型挤掉，双击列边自动调宽，直接打字修改，右键按值筛选，首页 / 末页，翻页键", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  const grid = page.locator("[data-grid]");
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  const range = page.locator("[data-range]");

  // 表头：每一列的列名都是完整的（原来 id、name 被类型挤成「i…」「n…」）
  expect(await grid.locator("[data-col-name]").evaluateAll((els) => els.map((e) => [e.textContent, e.scrollWidth <= e.clientWidth]))).toEqual([
    ["id", true],
    ["name", true],
    ["email", true],
    ["score", true],
    ["created_at", true],
  ]);

  // 把 email 列拖窄，内容被截断；双击列边，按内容自动调回放得下的宽度
  const head = grid.getByRole("columnheader", { name: /^email/ });
  const sep = grid.getByRole("separator", { name: "调整「email」列宽" });
  const emailCells = grid.locator('[role="row"] [role="gridcell"]:nth-child(4) span.truncate');
  const cut = () => emailCells.evaluateAll((els) => els.filter((e) => e.scrollWidth > e.clientWidth).length);
  expect(await cut()).toBe(0);
  const before = (await head.boundingBox())!.width;
  const sb = (await sep.boundingBox())!;
  await page.mouse.move(sb.x + sb.width / 2, sb.y + sb.height / 2);
  await page.mouse.down();
  await page.mouse.move(sb.x - 80, sb.y + sb.height / 2, { steps: 4 });
  await page.mouse.up();
  expect((await head.boundingBox())!.width).toBeLessThan(before - 60);
  expect(await cut()).toBeGreaterThan(0);
  await sep.dblclick();
  expect(await cut()).toBe(0);
  expect(await grid.locator("[data-col-name]").nth(2).evaluate((e) => e.scrollWidth <= e.clientWidth)).toBe(true);

  // 选中一个格子直接打字 = 开始修改，打的字换掉原来的内容；Esc 放弃这一格
  await grid.getByRole("gridcell", { name: "user2", exact: true }).click();
  await page.keyboard.type("Zed");
  await expect(grid.getByLabel("编辑 name")).toHaveValue("Zed");
  await page.keyboard.press("Enter");
  await expect(grid.getByRole("gridcell", { name: "Zed", exact: true })).toBeVisible();
  await expect(page.locator("[data-pending]")).toContainText("1 处修改未提交");
  await grid.getByRole("gridcell", { name: "user3", exact: true }).click();
  await page.keyboard.type("x");
  await expect(grid.getByLabel("编辑 name")).toHaveValue("x");
  await page.keyboard.press("Escape");
  await expect(grid.getByRole("gridcell", { name: "user3", exact: true })).toBeVisible();
  await expect(page.locator("[data-pending]")).toContainText("1 处修改未提交");
  await page.locator("[data-pending]").getByRole("button", { name: "放弃" }).click();
  await expect(grid.getByRole("gridcell", { name: "user2", exact: true })).toBeVisible();

  // 右键一个格子，按它的值筛选（user2 的 score 是 37；1234 行里有 13 行）
  await grid.getByRole("row").nth(2).getByRole("gridcell").nth(3).click({ button: "right" });
  await page.getByRole("menuitem", { name: "筛选：score = 37" }).click();
  await expect(range).toHaveText("第 1–13 行，共 13 行");
  await expect(page.getByRole("button", { name: "筛选（1）" })).toBeVisible();
  const bar = page.locator("[data-filter-bar]");
  await bar.getByRole("button", { name: "清除" }).click();
  await expect(range).toHaveText("第 1–500 行，共 1,234 行");
  // NULL 的格子：是 / 不是 NULL
  await grid.getByRole("row").nth(1).getByRole("gridcell").nth(2).click({ button: "right" });
  await page.getByRole("menuitem", { name: "筛选：email 是 NULL" }).click();
  await expect(range).toHaveText("第 1–412 行，共 412 行");
  await bar.getByRole("button", { name: "清除" }).click();
  await expect(range).toHaveText("第 1–500 行，共 1,234 行");

  // 首页 / 末页
  const pager = page.locator("[data-pager]");
  await expect(pager.locator("[data-page]")).toHaveText("第 1 / 3 页");
  await expect(pager.getByRole("button", { name: "首页" })).toBeDisabled();
  await pager.getByRole("button", { name: "末页" }).click();
  await expect(range).toHaveText("第 1001–1234 行，共 1,234 行");
  await expect(pager.locator("[data-page]")).toHaveText("第 3 / 3 页");
  await expect(pager.getByRole("button", { name: "末页" })).toBeDisabled();
  await pager.getByRole("button", { name: "首页" }).click();
  await expect(range).toHaveText("第 1–500 行，共 1,234 行");

  // 翻页键：PageDown 往下翻一屏；⌘End 到最后一行最后一列；⌘Home 回到第一格
  const selected = () =>
    grid.locator('[role="gridcell"][aria-selected="true"]').evaluate((el) => [Number(el.parentElement!.getAttribute("aria-rowindex")), [...el.parentElement!.querySelectorAll('[role="gridcell"]')].indexOf(el)]);
  await grid.getByRole("gridcell", { name: "user1", exact: true }).click();
  expect(await selected()).toEqual([1, 1]);
  await page.keyboard.press("PageDown");
  expect((await selected())[0]).toBeGreaterThan(10);
  await page.keyboard.press("ControlOrMeta+End");
  expect(await selected()).toEqual([500, 4]);
  await page.keyboard.press("ControlOrMeta+Home");
  expect(await selected()).toEqual([1, 0]);
});

test("数据库：搜索表时没展开的库也搜得到并自动展开，正在看的表在树里高亮；查询编号不重复，里面的标签有右键菜单，⌘W 先关里面的", async ({ page }) => {
  // 没有默认库：一开始哪个库的表都没读过
  await openMysql(page);
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await expect(item("shop.orders")).toHaveCount(0);

  // 搜索：没展开过的库里的表也搜得到，命中的库自动展开；清掉搜索词回到原来收起的样子
  await page.getByPlaceholder("搜索表").fill("ord");
  await expect(item("shop.orders")).toBeVisible();
  await expect(item("shop.users")).toHaveCount(0);
  await expect(item("empty_db")).toHaveCount(0);
  // 注释里带着搜的字也算（users 的注释是「用户表」）
  await page.getByPlaceholder("搜索表").fill("用户");
  await expect(item("shop.users")).toBeVisible();
  await page.getByPlaceholder("搜索表").fill("");
  await expect(item("shop.orders")).toHaveCount(0);
  await expect(item("empty_db")).toBeVisible();

  // 正在看哪张表，树里那一行是高亮的
  await item("shop").click();
  await item("shop.users").dblclick();
  await expect(item("shop.users")).toHaveAttribute("aria-current", "true");
  await item("shop.orders").dblclick();
  await expect(item("shop.orders")).toHaveAttribute("aria-current", "true");
  await expect(item("shop.users")).not.toHaveAttribute("aria-current", "true");

  // 查询的编号只增不减：关掉「查询 1」再新建，不会出现两个「查询 2」
  const inner = page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab");
  const titles = () => inner.evaluateAll((els) => els.map((e) => e.textContent?.trim()));
  await page.getByRole("button", { name: /新建查询/ }).click();
  await page.getByRole("button", { name: /新建查询/ }).click();
  expect(await titles()).toEqual(["users", "orders", "查询 1", "查询 2"]);
  await inner.nth(2).click();
  await inner.nth(2).getByLabel("关闭").click();
  await page.getByRole("button", { name: /新建查询/ }).click();
  expect(await titles()).toEqual(["users", "orders", "查询 2", "查询 3"]);

  // 里面的标签：右键 → 关闭右侧 / 关闭其他
  await inner.nth(1).click({ button: "right" });
  await page.getByRole("menuitem", { name: "关闭右侧" }).click();
  expect(await titles()).toEqual(["users", "orders"]);
  await page.getByRole("button", { name: /新建查询/ }).click();
  await inner.nth(0).click({ button: "right" });
  await page.getByRole("menuitem", { name: "关闭其他" }).click();
  expect(await titles()).toEqual(["users"]);
  await expect(inner.nth(0)).toHaveAttribute("aria-selected", "true");

  // ⌘W：先关里面当前的小标签；里面没有了，才关整个连接标签
  await item("shop.orders").dblclick();
  expect(await titles()).toEqual(["users", "orders"]);
  const outer = page.getByRole("tab", { name: /shop-db/ });
  await page.keyboard.press("Meta+w");
  expect(await titles()).toEqual(["users"]);
  await expect(outer).toHaveCount(1);
  await page.keyboard.press("Meta+w");
  await expect(inner).toHaveCount(0);
  await expect(outer).toHaveCount(1);
  await page.keyboard.press("Meta+w");
  await expect(outer).toHaveCount(0);
});

test("数据库：同一个连接不开第二个标签；有没提交的修改时关连接标签要先问", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const outer = page.getByRole("tab", { name: /shop-db/ });
  await expect(outer).toHaveCount(1);
  // 再双击一次、或者从 ⌘K 里再选一次：切到已经开着的那个，不开第二个
  // （开两个的话它们共用后端的同一个会话，关掉一个另一个就断了）
  await page.getByRole("treeitem", { name: /shop-db/ }).dblclick();
  await expect(outer).toHaveCount(1);
  await page.keyboard.press("Meta+k");
  await page.keyboard.type("shop-db");
  await page.keyboard.press("Enter");
  await expect(outer).toHaveCount(1);
  expect((await mock(page)).dbConnected).toHaveLength(1);

  // 改一个格子，不提交
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  const grid = page.locator("[data-grid]");
  await grid.getByRole("gridcell", { name: "user1", exact: true }).dblclick();
  await page.keyboard.type("renamed");
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-pending]")).toContainText("1 处修改未提交");

  // 点连接标签的叉：先问，取消就什么都不丢
  await outer.getByLabel("关闭标签").click();
  const ask = page.getByRole("dialog", { name: "关闭标签" });
  await expect(ask).toContainText("「shop-db」里有 1 张表的修改还没提交");
  // 对话框开着的时候按 ⌘W 不响应（不然会去关对话框后面的东西，再叠出一个确认框）
  await page.keyboard.press("Meta+w");
  await expect(page.getByRole("dialog")).toHaveCount(1);
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(outer).toHaveCount(1);
  await expect(page.locator("[data-pending]")).toContainText("1 处修改未提交");
  // ⌘W：轮到里面那个小标签，它自己会问
  await page.keyboard.press("Meta+w");
  const askInner = page.getByRole("dialog", { name: "放弃未提交的修改？" });
  await expect(askInner).toBeVisible();
  await askInner.getByRole("button", { name: "取消" }).click();
  await expect(outer).toHaveCount(1);
  await expect(page.locator("[data-pending]")).toContainText("1 处修改未提交");
  // 确认之后才关
  await outer.getByLabel("关闭标签").click();
  await ask.getByRole("button", { name: "放弃修改并关闭" }).click();
  await expect(outer).toHaveCount(0);
});

test("数据库：复制出来的 SQL 按这种数据库的写法来（PostgreSQL 用双引号）；SQL 编辑器里 ⌘F 是编辑器自己的查找", async ({ page }) => {
  const clipboard = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { clipboard?: string } }).__QIMEN_MOCK__.clipboard);
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("postgres");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("pg-db");
  await dlg.getByPlaceholder("IP 或域名").fill("pg.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /pg-db/ }).dblclick();
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制 SELECT 语句" }).click();
  await expect.poll(clipboard).toBe('SELECT * FROM "shop"."users" LIMIT 100;');
  await tree.getByRole("treeitem", { name: "shop.orders", exact: true }).dblclick();
  const grid = page.locator("[data-grid]");
  await grid.getByRole("gridcell", { name: "0xdeadbeef" }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制整行为 INSERT" }).click();
  await expect.poll(clipboard).toBe(`INSERT INTO "shop"."orders" ("id", "payload", "blob") VALUES (1, '{"items":[1,2],"total":9.5}', '\\xdeadbeef');`);

  // 查询页里选的是「模式」；焦点在编辑器里时 ⌘F 打开编辑器自己的查找，不跳到左边的「搜索连接」
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  await expect(q.getByLabel("执行所在的模式")).toHaveValue("shop");
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT 1");
  await page.keyboard.press("Meta+f");
  await expect(q.locator(".cm-search")).toBeVisible();
  await expect(q.locator(".cm-search").getByPlaceholder("查找")).toBeFocused();
  await expect(page.getByPlaceholder("搜索连接")).not.toBeFocused();
  // 焦点不在编辑器里时，⌘F 还是去「搜索连接」
  await page.keyboard.press("Escape");
  await tree.getByRole("treeitem", { name: "shop", exact: true }).focus();
  await page.keyboard.press("Meta+f");
  await expect(page.getByPlaceholder("搜索连接")).toBeFocused();
});

test("数据库：开着两个连接时，藏在后面的那个连接的表头不会透到当前连接的界面上", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  await expect(page.getByRole("columnheader", { name: /^email/ })).toBeVisible();
  // 第二个连接还没打开任何表：右边是空的。第一个连接的表格（连同粘在顶上的表头）不该还显示着
  await openMysql(page, { name: "other-db", database: "shop" });
  await expect(page.getByText("在左侧双击一张表，或新建查询").last()).toBeVisible();
  await expect(page.getByRole("columnheader", { name: /^email/ })).toBeHidden();
  await expect(page.locator("[data-grid]")).toBeHidden();
  // 切回去，表格原样还在
  await page.getByRole("tab", { name: /shop-db/ }).click();
  await expect(page.getByRole("columnheader", { name: /^email/ })).toBeVisible();
});

test("数据库：⌘Enter 执行的是光标所在的那一条——按这种数据库自己的规矩找（原来一律按 MySQL 的：PostgreSQL 里 # 后面、SQL Server 里反斜杠后面的语句会跟着一起执行）；光标在最后一个分号后面时执行前面那条", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("postgres");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("pg-db");
  await dlg.getByPlaceholder("IP 或域名").fill("pg.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /pg-db/ }).dblclick();
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  await q.locator(".cm-content").click();
  const last = async () => (await mock(page)).dbQueries.at(-1);
  await page.keyboard.insertText("SELECT doc #>> '{a}' AS v FROM users;\nSELECT 'C:\\' AS p;\nDELETE FROM users WHERE id = 1;\n");
  // 光标在最后一个分号后面（后面只有一个换行）：执行的是前面那条。原来这时候按执行什么都不发生
  await page.keyboard.press("Meta+Enter");
  await expect.poll(last).toBe("DELETE FROM users WHERE id = 1");
  // 光标回到第一条上：只执行这一条（原来 # 之后被当成注释，后面的分号不算数，三条一起执行了）
  await page.keyboard.press("Meta+ArrowUp");
  await page.keyboard.press("Meta+Enter");
  await expect.poll(last).toBe("SELECT doc #>> '{a}' AS v FROM users");
  // 第二条：PostgreSQL 里 'C:\' 是一个完整的字符串（原来被当成还没结束，把下一条也带上了）
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Meta+Enter");
  await expect.poll(last).toBe("SELECT 'C:\\' AS p");
  // 「执行」按钮走的是同一套
  await page.keyboard.press("Meta+ArrowUp");
  await q.getByRole("button", { name: "执行", exact: true }).click();
  await expect.poll(last).toBe("SELECT doc #>> '{a}' AS v FROM users");

  // 各种数据库的规矩（「|」是光标的位置）
  const got = await page.evaluate(async () => {
    const { statementAt } = (await import("/src/features/db/statements.ts" as string)) as typeof import("../src/features/db/statements");
    const at = (kind: string, text: string) => statementAt(text.replace("|", ""), text.indexOf("|"), kind as never);
    return {
      pgHash: at("postgres", "SELECT doc #>> |'{a}' FROM t;\nDELETE FROM t WHERE id = 1;"),
      pgBackslash: at("postgres", "SELECT 'C:\\'| AS p;\nDROP TABLE t;"),
      pgEString: at("postgres", "SELECT E'it\\'s; ok'|; SELECT 2"),
      pgDollar: at("postgres", "SELECT 1;\nCREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1;| END; $$ LANGUAGE plpgsql;\nSELECT 2"),
      pgParen: at("postgres", "CREATE RULE r AS ON INSERT TO t DO (INSERT INTO a VALUES (1);| INSERT INTO b VALUES (2)); SELECT 4"),
      pgAtomic: at("kingbase", "CREATE FUNCTION g() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1;| SELECT 2; END; SELECT 3"),
      pgNested: at("postgres", "SELECT 1 /* 外 /* 内 ; */ 还在 ; */|, 2; SELECT 3"),
      myBackslash: at("mysql", "SELECT 'it\\'s; here'|; SELECT 2"),
      myHash: at("mysql", "SELECT 1 # a; b\n|, 2; SELECT 3"),
      myDash: at("mysql", "SELECT 1--1|; SELECT 2"),
      myDelimiter: at("mysql", "SELECT 0;\nDELIMITER //\nCREATE PROCEDURE p()\nBEGIN\n  SELECT 1;| SELECT 2;\nEND//\nDELIMITER ;\nSELECT 3;"),
      myAfterDelimiter: at("mysql", "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\nSELECT |3;"),
      msBackslash: at("sql_server", "SELECT 'C:\\dir\\'|;\nDELETE FROM t;"),
      msTemp: at("sql_server", "SELECT * FROM #tmp|; SELECT 2"),
      msBracket: at("sql_server", "SELECT [a;b']| FROM t; SELECT 2"),
      msGo: at("sql_server", "SELECT 1\nGO\nSELECT |2\ngo\nSELECT 3"),
      msProc: at("sql_server", "CREATE PROCEDURE p AS BEGIN SELECT 1;| SELECT 2; END\nGO\nSELECT 3"),
      liteTrigger: at("sqlite", "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE c SET n = n + 1;| INSERT INTO log VALUES (1); END; SELECT 1"),
      liteBackslash: at("sqlite", "SELECT 'C:\\'|; DROP TABLE t"),
      chHeredoc: at("click_house", "SELECT $x$a;b$x$|; SELECT 2"),
      // 光标在哪条上
      between: at("mysql", "SELECT 1;\n|\nSELECT 2;"),
      afterLast: at("mysql", "SELECT 1;\nSELECT 2;\n  -- 完\n|"),
      onSemicolon: at("mysql", "SELECT 1|; SELECT 2"),
      justAfter: at("mysql", "SELECT 1;| SELECT 2"),
      onlyComment: at("mysql", "  -- 只有注释|"),
      empty: at("postgres", "|"),
    };
  });
  expect(got).toEqual({
    pgHash: "SELECT doc #>> '{a}' FROM t",
    pgBackslash: "SELECT 'C:\\' AS p",
    pgEString: "SELECT E'it\\'s; ok'",
    pgDollar: "CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END; $$ LANGUAGE plpgsql",
    pgParen: "CREATE RULE r AS ON INSERT TO t DO (INSERT INTO a VALUES (1); INSERT INTO b VALUES (2))",
    pgAtomic: "CREATE FUNCTION g() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT 2; END",
    pgNested: "SELECT 1 /* 外 /* 内 ; */ 还在 ; */, 2",
    myBackslash: "SELECT 'it\\'s; here'",
    myHash: "SELECT 1 # a; b\n, 2",
    myDash: "SELECT 1--1",
    // 用了自己的结束符的：连 DELIMITER 一起交给后端（后端靠它才知道正文里的分号不是结束）
    myDelimiter: "DELIMITER //\nCREATE PROCEDURE p()\nBEGIN\n  SELECT 1; SELECT 2;\nEND\n//\nDELIMITER ;",
    myAfterDelimiter: "SELECT 3",
    msBackslash: "SELECT 'C:\\dir\\'",
    msTemp: "SELECT * FROM #tmp",
    msBracket: "SELECT [a;b'] FROM t",
    msGo: "SELECT 2",
    msProc: "CREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END",
    liteTrigger: "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE c SET n = n + 1; INSERT INTO log VALUES (1); END",
    liteBackslash: "SELECT 'C:\\'",
    chHeredoc: "SELECT $x$a;b$x$",
    between: "SELECT 2",
    afterLast: "SELECT 2",
    onSemicolon: "SELECT 1",
    justAfter: "SELECT 2",
    onlyComment: "",
    empty: "",
  });
});

test("数据库查询页：上一条还在执行时再按 ⌘Enter 不会再发一次；选中几条点「解释」每一条都只是看计划；表设计器按 Esc 先提醒、预览页按 Esc 是回上一步", async ({ page }) => {
  const set = (patch: Record<string, unknown>) => page.evaluate((p) => void Object.assign((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, p), patch);
  const sent = async () => (await mock(page)).dbQueries ?? [];
  await openMysql(page, { database: "shop" });
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  await q.locator(".cm-content").click();
  await page.keyboard.insertText("UPDATE users SET score = 0 WHERE id = 1");

  // 服务器慢：「执行」按钮已经灰了，再按 ⌘Enter 不该再发一次（原来同一条 UPDATE 会排着队执行两遍）
  await set({ dbQueryDelay: 500 });
  const before = (await sent()).length;
  await page.keyboard.press("Meta+Enter");
  await expect(q.getByRole("button", { name: "执行", exact: true })).toBeDisabled();
  await page.keyboard.press("Meta+Enter");
  await page.keyboard.press("Meta+Enter");
  await expect(q.locator("[data-result-status]")).toHaveText(/影响 1234 行/);
  await page.waitForTimeout(700);
  expect((await sent()).length).toBe(before + 1);
  // 跑完之后照常能再执行
  await set({ dbQueryDelay: 0 });
  await page.keyboard.press("Meta+Enter");
  await expect.poll(async () => (await sent()).length).toBe(before + 2);

  // 「解释」：选中两条语句时两条都加上 EXPLAIN（原来只加在最前面，后面那条 DELETE 被真的执行了）
  await page.keyboard.press("Meta+a");
  await page.keyboard.insertText("SELECT 1;\nDELETE FROM users WHERE id = 1;");
  await page.keyboard.press("Meta+a");
  await q.getByRole("button", { name: "解释", exact: true }).click();
  await expect.poll(async () => (await sent()).at(-1)).toBe("EXPLAIN SELECT 1;\nEXPLAIN DELETE FROM users WHERE id = 1");
  // 没选中时还是只解释光标所在的那一条
  await q.locator(".cm-content").click();
  await page.keyboard.press("Meta+ArrowUp");
  await q.getByRole("button", { name: "解释", exact: true }).click();
  await expect.poll(async () => (await sent()).at(-1)).toBe("EXPLAIN SELECT 1");
  // 存储过程这类正文里带分号的：不发，说明原因
  await page.keyboard.press("Meta+a");
  await page.keyboard.insertText("DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; DELETE FROM users; END//\nDELIMITER ;");
  await page.keyboard.press("Meta+a");
  const count = (await sent()).length;
  await q.getByRole("button", { name: "解释", exact: true }).click();
  await expect(page.getByText(/正文里带分号的语句，解释不了/)).toBeVisible();
  expect((await sent()).length).toBe(count);

  // 表设计器：填过东西之后第一次 Esc 只提醒，再按才关（原来按一下十几列白填）
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "新建表…" }).click();
  const dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("新建表 · shop");
  await dlg.getByLabel("表名").fill("tags");
  await page.keyboard.press("Escape");
  await expect(dlg.locator("[data-close-armed]")).toContainText("再按一次 Esc");
  await expect(dlg.getByLabel("表名")).toHaveValue("tags");
  // 预览页上按 Esc = 回到上一步，填的东西都在（原来整个设计器关掉）
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(dlg.locator("[data-design-review]")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dlg.locator("[data-design-review]")).toHaveCount(0);
  await expect(dlg.getByLabel("表名")).toHaveValue("tags");
  // 那句提醒过几秒自己消失；之后还是要按两次 Esc 才真的关掉
  await expect(dlg.locator("[data-close-armed]")).toHaveCount(0, { timeout: 8000 });
  await page.keyboard.press("Escape");
  await expect(dlg.locator("[data-close-armed]")).toContainText("再按一次 Esc");
  await page.keyboard.press("Escape");
  await expect(dlg).toBeHidden();
});

test("数据库：清空 / 删表执行中写明正在执行，左边的按钮是真的「停止」（原来「取消」只是把对话框关掉，语句照样在服务器上等着执行）", async ({ page }) => {
  const set = (patch: Record<string, unknown>) => page.evaluate((p) => void Object.assign((window as unknown as { __QIMEN_MOCK__: Record<string, unknown> }).__QIMEN_MOCK__, p), patch);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  // 表被别的事务锁着：TRUNCATE 一直等
  await set({ dbTableOpHang: true });
  await tree.getByRole("treeitem", { name: "shop.orders", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "清空表…" }).click();
  const dlg = page.getByRole("dialog", { name: "清空表" });
  await expect(dlg.getByRole("button", { name: "取消" })).toBeVisible();
  await dlg.getByRole("button", { name: "清空", exact: true }).click();
  // 执行中：说明在执行；没有「取消」，换成「停止」；Esc 关不掉
  await expect(dlg.getByRole("button", { name: "正在执行…" })).toBeDisabled();
  await expect(dlg.getByRole("button", { name: "取消" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(dlg).toBeVisible();
  expect((await mock(page)).dbCancelled ?? 0).toBe(0);
  // 点「停止」：真的去中断那条语句；对话框留着，写明没做成
  await dlg.getByRole("button", { name: "停止", exact: true }).click();
  await expect(dlg).toContainText("已取消");
  expect((await mock(page)).dbCancelled).toBe(1);
  await expect(dlg.getByRole("button", { name: "取消" })).toBeVisible();
  await expect(dlg.getByRole("button", { name: "清空", exact: true })).toBeEnabled();
  // 表没被清空
  expect(((await mock(page)).sql.shop.orders as { rows: unknown[] }).rows.length).toBeGreaterThan(0);
  // 不卡的时候照常做得成
  await set({ dbTableOpHang: false });
  await dlg.getByRole("button", { name: "清空", exact: true }).click();
  await expect(dlg).toBeHidden();
  expect(((await mock(page)).sql.shop.orders as { rows: unknown[] }).rows.length).toBe(0);
});

test("数据库查询页：没执行过也没收藏的 SQL，关标签之前先问；从历史 / 收藏取回来的接在后面，不把写了一半的换掉；删收藏、清空历史先问", async ({ page }) => {
  await openMysql(page, { database: "shop" });
  const strip = page.getByRole("tablist", { name: "数据库标签" });
  const outer = page.getByRole("tab", { name: /shop-db/ });
  const q = page.locator("[data-query-tab]:visible");
  const editor = q.locator(".cm-content");
  const text = () => editor.evaluate((el) => (el as HTMLElement).innerText.replace(/\u00a0/g, " "));
  const run = "Meta+Enter";

  // 写了、执行过的：在查询历史里找得回来，关的时候不问
  await page.getByRole("button", { name: /新建查询/ }).click();
  await editor.click();
  await page.keyboard.type("SELECT 1");
  await expect(strip.locator("[data-tab-draft]")).toHaveCount(1);
  await page.keyboard.press(run);
  await expect(q.locator("[data-result-status]")).toContainText("ms");
  await expect(strip.locator("[data-tab-draft]")).toHaveCount(0);
  await strip.getByRole("tab", { name: "查询 1" }).getByLabel("关闭").click();
  await expect(strip.getByRole("tab")).toHaveCount(0);

  // 写了还没执行的：点叉、⌘W 都先问；取消的话一个字都不丢
  await page.getByRole("button", { name: /新建查询/ }).click();
  await editor.click();
  await page.keyboard.type("SELECT 1;\nUPDATE users SET score = 9 WHERE id = 7");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("Home");
  await page.keyboard.press(run);
  await expect.poll(async () => (await mock(page)).dbQueries.at(-1)).toBe("SELECT 1");
  // 两条里只执行过第一条：第二条关掉就没了
  await expect(strip.locator("[data-tab-draft]")).toHaveCount(1);
  await strip.getByRole("tab", { name: "查询 2" }).getByLabel("关闭").click();
  const ask = page.getByRole("dialog", { name: "关闭这个查询页？" });
  await expect(ask).toContainText("还没执行过、也没收藏");
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(strip.getByRole("tab", { name: "查询 2" })).toBeVisible();
  expect(await text()).toContain("UPDATE users SET score = 9 WHERE id = 7");
  await editor.click();
  await page.keyboard.press("Meta+w");
  await expect(ask).toBeVisible();
  await ask.getByRole("button", { name: "取消" }).click();
  // 关整个连接标签也先问
  await outer.getByLabel("关闭标签").click();
  const askOuter = page.getByRole("dialog", { name: "关闭标签" });
  await expect(askOuter).toContainText("「shop-db」里有 1 个查询页的 SQL 还没执行过、也没收藏，关闭后就找不回来了");
  await askOuter.getByRole("button", { name: "取消" }).click();
  await expect(outer).toHaveCount(1);

  // 从历史里取一条：接在后面并选中，原来写的还在；按执行跑的就是取回来的那条
  await q.getByRole("button", { name: "查询历史" }).click();
  await page.getByRole("menu").getByText("SELECT 1", { exact: true }).first().click();
  expect(await text()).toBe("SELECT 1;\nUPDATE users SET score = 9 WHERE id = 7;\n\nSELECT 1");
  await expect(editor).toBeFocused();
  const before = (await mock(page)).dbQueries.length;
  await page.keyboard.press(run);
  await expect.poll(async () => (await mock(page)).dbQueries.length).toBe(before + 1);
  expect((await mock(page)).dbQueries.at(-1)).toBe("SELECT 1");
  // 历史 / 收藏里取来的不算「没执行过」：这时候编辑器里没执行过的还是那条 UPDATE
  await expect(strip.locator("[data-tab-draft]")).toHaveCount(1);

  // 收藏了：整段 SQL 存下来了，关的时候不问
  await q.getByRole("button", { name: "收藏当前 SQL" }).click();
  const save = page.getByRole("dialog", { name: "收藏查询" });
  await save.getByPlaceholder("例如：每日订单统计").fill("改分数");
  await save.getByRole("button", { name: "保存" }).click();
  await expect(save).toBeHidden();
  await expect(strip.locator("[data-tab-draft]")).toHaveCount(0);
  // 再改一个字又算没存的
  await editor.click();
  await page.keyboard.press("Meta+ArrowDown");
  await page.keyboard.type(";\nDELETE FROM users WHERE id = 8");
  await expect(strip.locator("[data-tab-draft]")).toHaveCount(1);

  // 从收藏夹取：编辑器是空的就直接放进去，不是空的接在后面
  await page.getByRole("button", { name: /新建查询/ }).click();
  await q.getByRole("button", { name: "收藏夹" }).click();
  await page.locator("[data-favorites]").getByRole("menuitem", { name: /改分数/ }).click();
  expect(await text()).toBe("SELECT 1;\nUPDATE users SET score = 9 WHERE id = 7;\n\nSELECT 1");
  await expect(strip.locator("[data-tab-draft]")).toHaveCount(1);
  // 这一页里的全是收藏里的原样：不算没存的，直接关
  await strip.getByRole("tab", { name: "查询 3" }).getByLabel("关闭").click();
  await expect(strip.getByRole("tab", { name: "查询 3" })).toHaveCount(0);

  // 取回来的那条本来就在历史里：接上去之后这一页里没有「关掉就找不回来」的东西，直接关
  await page.getByRole("button", { name: /新建查询/ }).click();
  await editor.click();
  await page.keyboard.type("SELECT 7");
  await page.keyboard.press(run);
  await expect.poll(async () => (await mock(page)).dbQueries.at(-1)).toBe("SELECT 7");
  await q.getByRole("button", { name: "查询历史" }).click();
  await page.getByRole("menu").getByText("SELECT 1", { exact: true }).first().click();
  expect(await text()).toBe("SELECT 7;\n\nSELECT 1");
  await strip.getByRole("tab", { name: "查询 4" }).getByLabel("关闭").click();
  await expect(strip.getByRole("tab", { name: "查询 4" })).toHaveCount(0);

  // 最后一行是注释时，补的分号另起一行（接在行尾会落进注释里）
  await page.getByRole("button", { name: /新建查询/ }).click();
  await editor.click();
  await page.keyboard.type("SELECT 2 -- 备注");
  await q.getByRole("button", { name: "查询历史" }).click();
  await page.getByRole("menu").getByText("SELECT 1", { exact: true }).first().click();
  expect(await text()).toBe("SELECT 2 -- 备注\n;\n\nSELECT 1");

  // 删收藏先问：取消不删，确认才删
  await q.getByRole("button", { name: "收藏夹" }).click();
  await page.getByRole("button", { name: "删除收藏「改分数」" }).click();
  const del = page.getByRole("dialog", { name: "删除收藏" });
  await expect(del).toContainText("删除收藏「改分数」？");
  await del.getByRole("button", { name: "取消" }).click();
  await q.getByRole("button", { name: "收藏夹" }).click();
  await expect(page.locator("[data-favorites]").getByRole("menuitem", { name: /改分数/ })).toBeVisible();
  await page.getByRole("button", { name: "删除收藏「改分数」" }).click();
  await del.getByRole("button", { name: "删除" }).click();
  await expect(del).toBeHidden();
  await q.getByRole("button", { name: "收藏夹" }).click();
  await expect(page.locator("[data-favorites]")).toContainText("还没有收藏");
  await page.keyboard.press("Escape");

  // 清空历史先问
  await q.getByRole("button", { name: "查询历史" }).click();
  await page.getByRole("menuitem", { name: "清空历史" }).click();
  const clear = page.getByRole("dialog", { name: "清空查询历史" });
  await expect(clear).toContainText("都会清掉");
  await clear.getByRole("button", { name: "取消" }).click();
  await q.getByRole("button", { name: "查询历史" }).click();
  await expect(page.getByRole("menu").getByText("SELECT 1", { exact: true }).first()).toBeVisible();
  await page.getByRole("menuitem", { name: "清空历史" }).click();
  await clear.getByRole("button", { name: "清空" }).click();
  await expect(clear).toBeHidden();
  await q.getByRole("button", { name: "查询历史" }).click();
  await expect(page.getByRole("menu")).toContainText("没有历史");
});

test("数据库表数据页：改着的时候外面刷新过，放弃修改之后照样读得出来；筛选条件写错了还改得回来；表列表读不出来时说原因、能重试；大表先不数总数；连接设置改过之后说一声", async ({ page }) => {
  type M2 = { dbCounted?: boolean[]; dbTablesFail?: string | null; dbConnected: string[]; sql: Record<string, Record<string, { estRows?: number }>> };
  const m2 = () => page.evaluate(() => {
    const d = (window as unknown as { __QIMEN_MOCK__: M2 }).__QIMEN_MOCK__;
    return { counted: d.dbCounted ?? [], connected: d.dbConnected.length };
  });
  await openMysql(page, { database: "shop" });
  // orders 这张表：数据库估计有五百万行（示例数据是连上之后才有的；改完把表列表重新读一遍）
  await page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: M2 }).__QIMEN_MOCK__.sql.shop.orders.estRows = 5_000_000));
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await page.getByRole("button", { name: "刷新库列表" }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  const grid = page.locator("[data-grid]:visible");
  const refresh = page.locator('button[aria-label="刷新数据"]:visible');
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  // 小表照旧数总数（开发模式下刚挂上去时会读两遍）
  const first = (await m2()).counted;
  expect(first.length > 0 && first.every(Boolean)).toBe(true);

  // ---- 改着的时候外面刷新过（这里是新建了一个库，建完会把整个连接的东西重新读一遍）：不算在读；放弃修改之后把那次读取补上 ----
  await grid.getByRole("gridcell", { name: "user1", exact: true }).dblclick();
  await page.keyboard.type("renamed");
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-pending]")).toContainText("1 处修改未提交");
  await page.getByRole("button", { name: "新建数据库" }).click();
  const create = page.getByRole("dialog", { name: "新建数据库" });
  await create.getByLabel("名称").fill("extra_db");
  await create.getByRole("button", { name: "创建" }).click();
  await expect(create).toBeHidden();
  await expect(tree.getByRole("treeitem", { name: "extra_db", exact: true })).toBeVisible();
  await page.waitForTimeout(300);
  await expect(refresh.locator("svg")).not.toHaveClass(/animate-spin/);
  await expect(grid.getByRole("gridcell", { name: "renamed", exact: true })).toBeVisible();
  const reads = (await m2()).counted.length;
  await page.locator("[data-pending]").getByRole("button", { name: "放弃" }).click();
  // 原来：一直转圈，刷新按钮永远是灰的，只能关掉标签重开
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await expect.poll(async () => (await m2()).counted.length).toBe(reads + 1);
  await expect(refresh).toBeEnabled();
  await expect(refresh.locator("svg")).not.toHaveClass(/animate-spin/);

  // ---- 筛选条件写错了（服务器报错）：筛选栏里列的下拉框还在，改得回来 ----
  await page.getByRole("button", { name: /^筛选/ }).click();
  const bar = page.locator("[data-filter-bar]:visible");
  await bar.locator("select").first().selectOption("name");
  await bar.getByRole("textbox").fill("boom!");
  await bar.getByRole("button", { name: "应用" }).click();
  await expect(page.getByText("[1054] Unknown column")).toBeVisible();
  // 原来这时候列的下拉框是空的
  await expect(bar.locator("select").first().locator("option")).not.toHaveCount(0);
  await expect(bar.locator("select").first()).toHaveValue("name");
  await bar.getByRole("textbox").fill("user2");
  await bar.getByRole("button", { name: "应用" }).click();
  await expect(grid.getByRole("gridcell", { name: "user2", exact: true })).toBeVisible();
  await expect(grid.getByRole("gridcell", { name: "user1", exact: true })).toHaveCount(0);

  // ---- 大表（估计超过一百万行）打开时先不数总数；勾了「统计总数」才数，这个选择记着 ----
  await tree.getByRole("treeitem", { name: "shop.orders", exact: true }).dblclick();
  await expect(page.locator("[data-rows-estimate]:visible")).toHaveText("，大约 5,000,000 行（估计）");
  expect((await m2()).counted.at(-1)).toBe(false);
  const count = page.getByLabel("统计总数").locator("visible=true");
  await expect(count).not.toBeChecked();
  await count.check();
  await expect.poll(async () => (await m2()).counted.at(-1)).toBe(true);
  await expect(page.locator("[data-rows-estimate]:visible")).toHaveCount(0);
  expect(await page.evaluate(() => localStorage.getItem("qimen.db.withCount"))).toBe("on");
  // 去掉：别的表（哪怕是小表）也不数了——照用户自己的来
  await count.uncheck();
  expect(await page.evaluate(() => localStorage.getItem("qimen.db.withCount"))).toBe("off");
  await tree.getByRole("treeitem", { name: "shop.v_users", exact: true }).dblclick();
  await expect(page.locator("[data-grid]:visible").getByRole("gridcell").first()).toBeVisible();
  expect((await m2()).counted.at(-1)).toBe(false);

  // ---- 表列表读不出来：对象列表页说原因、给「重试」（原来一直停在「读取中…」） ----
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "对象列表" }).click();
  await expect(page.getByText("共 ", { exact: false }).locator("visible=true").first()).toBeVisible();
  await page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: M2 }).__QIMEN_MOCK__.dbTablesFail = "[1045] Access denied for user 'ro'"));
  await page.locator('button[aria-label="刷新对象列表"]:visible').click();
  const bad = page.locator("[data-objects-error]:visible");
  await expect(bad).toContainText("这个库的表读不出来：");
  await expect(bad).toContainText("[1045] Access denied");
  await page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: M2 }).__QIMEN_MOCK__.dbTablesFail = null));
  await bad.getByRole("button", { name: "重试" }).click();
  await expect(bad).toHaveCount(0);
  await expect(page.getByRole("row", { name: /orders/ }).locator("visible=true").first()).toBeVisible();

  // ---- 连接设置改过了：这里还是按原来的连着，说一声并给「重新连接」 ----
  await expect(page.locator("[data-db-stale]")).toHaveCount(0);
  // 只改名字不算（和怎么连没关系）
  await page.getByRole("treeitem", { name: /shop-db/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "编辑…" }).click();
  const edit = page.getByRole("dialog", { name: /编辑连接/ });
  await edit.getByPlaceholder("例如：生产-订单库").fill("shop-db2");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await expect(page.locator("[data-db-stale]")).toHaveCount(0);
  await page.getByRole("treeitem", { name: /shop-db2/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "编辑…" }).click();
  await edit.getByText("只读模式（禁止写操作）").click();
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  const stale = page.locator("[data-db-stale]");
  await expect(stale).toContainText("这个连接的设置改过了");
  const connected = (await m2()).connected;
  await stale.getByRole("button", { name: "重新连接" }).click();
  await expect(stale).toHaveCount(0);
  expect((await m2()).connected).toBe(connected + 1);
});

test("数据库表设计器：执行中可以停止；做到一半失败、表已经变了的时候不让照旧的清单再执行，重新读取表结构接着改", async ({ page }) => {
  type M3 = { dbCancelled?: number; dbDesignHang?: boolean };
  const setHang = (on: boolean) => page.evaluate((v) => void ((window as unknown as { __QIMEN_MOCK__: M3 }).__QIMEN_MOCK__.dbDesignHang = v), on);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  // 后面开着这张表的结构页：表变了它要跟着刷新
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  await page.getByRole("button", { name: "结构", exact: true }).click();
  await expect(page.locator("[data-structure]")).toContainText("email");
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "设计表…" }).click();
  const dlg = page.getByRole("dialog");
  const rows = dlg.locator("[data-design-columns] tbody tr");
  await expect(rows).toHaveCount(5);
  // 两处改动：改一列的注释（会成）、加一列（类型写错，做到它时失败）
  await rows.nth(1).getByLabel("注释").fill("新的注释");
  await dlg.getByRole("button", { name: "加一列" }).click();
  await rows.nth(5).getByLabel("列名").fill("extra");
  await rows.nth(5).getByLabel("类型").fill("halfboom");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();

  // 执行中：左边的按钮是「停止」（大表上改结构可能要很久）；点了之后请数据库中断这条语句
  await setHang(true);
  await dlg.getByRole("button", { name: "执行 2 条语句" }).click();
  await expect(dlg.getByRole("button", { name: "执行中…" })).toBeDisabled();
  await expect(dlg.getByRole("button", { name: "返回修改" })).toHaveCount(0);
  await dlg.getByRole("button", { name: "停止", exact: true }).click();
  await expect(dlg.locator("[data-design-error]")).toContainText("已取消");
  expect(await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M3 }).__QIMEN_MOCK__.dbCancelled)).toBe(1);
  // 一条都没做成、表没变：照旧可以返回修改、再执行
  await expect(dlg.locator("[data-design-drift]")).toHaveCount(0);
  await expect(dlg.getByRole("button", { name: "返回修改" })).toBeVisible();
  await setHang(false);

  // 做到第 2 条失败，第 1 条已经生效（MySQL 改表结构不能回滚）：表已经变了，这份清单不能再执行
  await dlg.getByRole("button", { name: "执行 2 条语句" }).click();
  await expect(dlg.locator("[data-design-error]")).toContainText("前 1 条已经生效");
  await expect(dlg.locator("[data-design-drift]")).toContainText("表的结构已经和打开设计器的时候不一样了");
  await expect(dlg.getByRole("button", { name: "执行 2 条语句" })).toBeDisabled();
  await expect(dlg.getByRole("button", { name: "返回修改" })).toHaveCount(0);
  // 后面的结构页已经是表现在的样子（对话框开着，按角色找不到后面的东西，用选择器）
  await expect(page.locator("[data-structure]")).toContainText("新的注释");
  // 重新读取：回到设计器，是表现在的样子——注释已经是新的，没加成的那一列不在；这时候「没有任何修改」
  await dlg.getByRole("button", { name: "重新读取表结构" }).click();
  await expect(rows).toHaveCount(5);
  await expect(rows.nth(1).getByLabel("注释")).toHaveValue("新的注释");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await expect(dlg.getByText("还没有任何修改")).toBeVisible();
  // 接着改：这一次一条都没做成（服务器拒绝），表没变——不说「表已经变了」（比的是重新读取之后的样子）
  await rows.nth(2).getByLabel("类型").fill("boom");
  await dlg.getByRole("button", { name: "预览 SQL…" }).click();
  await dlg.getByRole("button", { name: "执行 1 条语句" }).click();
  await expect(dlg.locator("[data-design-error]")).toContainText("表结构没有变化");
  await expect(dlg.locator("[data-design-drift]")).toHaveCount(0);
  await dlg.getByRole("button", { name: "返回修改" }).click();
  await dlg.getByRole("button", { name: "取消" }).click();
  await expect(dlg).toBeHidden();
});

test("数据库：导出、转储进行中可以放到后台接着用别的；关掉它所在的标签、整个连接之前先问（会中断它）；同一条连接上排着队的说清在等谁", async ({ page }) => {
  // 里面有几个要等几秒的任务：整条测试给长一点，单个动作给短一点（卡住的时候说得出卡在哪）
  test.setTimeout(90_000);
  page.setDefaultTimeout(8000);
  type M4 = { exports?: unknown[]; dumps?: unknown[]; transferJobs?: Record<string, { cancelled: boolean }> };
  const m4 = () => page.evaluate(() => {
    const d = (window as unknown as { __QIMEN_MOCK__: M4 }).__QIMEN_MOCK__;
    return { exports: d.exports?.length ?? 0, dumps: d.dumps?.length ?? 0, cancelled: Object.values(d.transferJobs ?? {}).filter((j) => j.cancelled).length };
  });
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const strip = page.getByRole("tablist", { name: "数据库标签" });
  const outer = page.getByRole("tab", { name: /shop-db/ });
  const chip = page.locator("[data-job-chip]");
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.slow_big", exact: true }).dblclick();
  await expect(page.locator("[data-grid]:visible").getByRole("gridcell").first()).toBeVisible();

  // ---- 导出：进行中放到后台，对话框收起来、右下角留一个小条，别的照常能用 ----
  const exp = page.getByRole("dialog", { name: "导出" });
  const startExport = async () => {
    await page.locator('button:visible:text-is("导出")').click();
    await page.getByRole("menuitem", { name: /^SQL/ }).click();
    await expect(exp.locator("[data-export]")).toHaveAttribute("data-export", "running");
  };
  await startExport();
  await exp.getByRole("button", { name: "放到后台" }).click();
  await expect(exp).toBeHidden();
  await expect(chip).toHaveAttribute("data-job-chip", "running");
  await expect(chip).toContainText("导出 slow_big");
  // 原来这时候整个应用都点不了。现在：打开另一张表、看数据都行
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  await expect(page.locator("[data-grid]:visible").getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  await expect(chip).toContainText(/已写入 [1-9][\d,]* 行/);

  // 关掉正在导出的那个标签：先问（关了导出就断了）；取消就什么都不动
  await strip.getByRole("tab", { name: "slow_big" }).click();
  await strip.getByRole("tab", { name: "slow_big" }).getByLabel("关闭").click();
  const askTab = page.getByRole("dialog", { name: "中断正在进行的任务？" });
  await expect(askTab).toContainText("这个标签里的「导出 slow_big」还在进行，关闭标签会中断它");
  await askTab.getByRole("button", { name: "取消" }).click();
  // 关整个连接也先问
  await outer.getByLabel("关闭标签").click();
  const askOuter = page.getByRole("dialog", { name: "关闭标签" });
  await expect(askOuter).toContainText("「shop-db」里「导出 slow_big」还在进行，关闭会中断它");
  await askOuter.getByRole("button", { name: "取消" }).click();
  await expect(chip).toHaveAttribute("data-job-chip", "running");
  expect((await m4()).cancelled).toBe(0);

  // 点小条回到对话框（进度接着走）；再放到后台，做完之后小条说做完了，点开是结果
  await chip.click();
  await expect(exp.locator("[data-export]")).toHaveAttribute("data-export", "running");
  await exp.getByRole("button", { name: "放到后台" }).click();
  await expect(chip).toHaveAttribute("data-job-chip", "done", { timeout: 10_000 });
  await expect(chip).toContainText("做完了，点开查看");
  await chip.click();
  await expect(exp).toContainText("导出完成");
  await exp.getByText("关闭", { exact: true }).click();
  await expect(chip).toHaveCount(0);
  expect((await m4()).exports).toBe(1);
  // 没有任务了：关标签不问
  await strip.getByRole("tab", { name: "users" }).click();
  await strip.getByRole("tab", { name: "users" }).getByLabel("关闭").click();
  await expect(strip.getByRole("tab", { name: "users" })).toHaveCount(0);

  // 再导出一次，放到后台，这回确认关掉标签：任务被取消，小条也没了，没有多出一份导出
  await startExport();
  await exp.getByRole("button", { name: "放到后台" }).click();
  await strip.getByRole("tab", { name: "slow_big" }).click();
  await strip.getByRole("tab", { name: "slow_big" }).getByLabel("关闭").click();
  await askTab.getByRole("button", { name: "中断并关闭" }).click();
  await expect(strip.getByRole("tab", { name: "slow_big" })).toHaveCount(0);
  await expect(chip).toHaveCount(0);
  await expect.poll(async () => (await m4()).cancelled).toBe(1);
  await page.waitForTimeout(300);
  expect((await m4()).exports).toBe(1);

  // ---- 转储：放到后台之后还能开别的对话框，后台那个不受影响 ----
  await setMock(page, { dumpSlow: true });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "转储 SQL 文件…" }).click();
  const dump = page.getByRole("dialog", { name: "转储 SQL 文件" });
  await dump.getByRole("button", { name: "选择保存位置并开始" }).click();
  await expect(dump.locator("[data-dump]")).toHaveAttribute("data-dump", "running");
  await dump.getByRole("button", { name: "放到后台" }).click();
  await expect(dump).toBeHidden();
  await expect(chip).toContainText("转储 shop");
  await page.getByRole("button", { name: "新建数据库" }).click();
  const create = page.getByRole("dialog", { name: "新建数据库" });
  await expect(create).toBeVisible();
  await create.getByRole("button", { name: "取消" }).click();
  // 原来转储和别的对话框共用一个位置：一开别的，转储的对话框就被换掉了
  await expect(chip).toHaveAttribute("data-job-chip", "running");
  // 这时候关整个连接：说清是哪个任务会被中断
  await outer.getByLabel("关闭标签").click();
  await expect(askOuter).toContainText("「shop-db」里「转储 shop」还在进行，关闭会中断它");
  await askOuter.getByRole("button", { name: "取消" }).click();
  await chip.click();
  await expect(dump).toContainText(/第 \d \/ 4 张/);
  await dump.getByRole("button", { name: "取消转储" }).click();
  await expect(dump.locator("[data-dump]")).toHaveAttribute("data-dump", "options");
  await dump.getByRole("button", { name: "取消" }).click();
  await expect(dump).toBeHidden();
  await expect(chip).toHaveCount(0);
  expect((await m4()).dumps).toBe(0);

  // ---- 一条连接同时只执行一条语句：排着队的说清在等谁（原来只有一个转圈） ----
  await setMock(page, { dbSerial: true, dbQueryDelay: 4000 });
  const q = page.locator("[data-query-tab]:visible");
  await page.getByRole("button", { name: /新建查询/ }).click();
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT 1");
  await page.keyboard.press("Meta+Enter");
  await expect(q.getByText("执行中…")).toBeVisible();
  // 它自己是在执行，不是在等谁
  await expect(q.locator("[data-waiting-on]")).toHaveCount(0);
  await page.getByRole("button", { name: /新建查询/ }).click();
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT 2");
  await page.keyboard.press("Meta+Enter");
  await expect(q.locator("[data-waiting-on]")).toHaveText("在等这条连接上的「查询 1」做完（一条连接同时只执行一条语句）");
  // 回头看查询 1：它是正在执行的那个，不是在等查询 2
  await strip.getByRole("tab", { name: "查询 1" }).click();
  await expect(q.getByText("执行中…")).toBeVisible();
  await expect(q.locator("[data-waiting-on]")).toHaveCount(0);
  // 这时候打开一张表：数据要等前面的查询做完，工具条上说在等谁
  await tree.getByRole("treeitem", { name: "shop.orders", exact: true }).dblclick();
  await expect(page.locator("[data-waiting-on]:visible")).toHaveText("在等「查询 1」做完…");
  // 都做完之后提示自己没了，数据出来了
  await expect(page.locator("[data-grid]:visible").getByRole("gridcell").first()).toBeVisible({ timeout: 15_000 });
  await expect(page.locator("[data-waiting-on]")).toHaveCount(0);
});

test("数据库：导入、运行 SQL 文件进行中也可以放到后台，做完了小条会说，点开是结果", async ({ page }) => {
  test.setTimeout(60_000);
  page.setDefaultTimeout(8000);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  const chip = page.locator("[data-job-chip]");
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  await expect(page.locator("[data-grid]:visible").getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();

  // ---- 导入 ----
  await setMock(page, { importSlow: 500, nextOpenPath: "/tmp/people.csv", csvFiles: { "/tmp/people.csv": { text: "name,score\nimp1,11\nimp2,22\nimp3,33\nimp4,44", delimiter: ",", encoding: "UTF-8" } } });
  await page.locator('button:visible:text-is("导入")').click();
  const imp = page.getByRole("dialog", { name: /导入 CSV/ });
  await imp.getByRole("button", { name: /^导入 4 行/ }).click();
  await expect(imp).toContainText("正在导入…");
  await imp.getByRole("button", { name: "放到后台" }).click();
  await expect(imp).toBeHidden();
  await expect(chip).toHaveAttribute("data-job-chip", "running");
  await expect(chip).toContainText("导入 users");
  await expect(chip).toHaveAttribute("data-job-chip", "done", { timeout: 10_000 });
  await chip.click();
  await expect(imp).toContainText("导入完成：4 行");
  await imp.getByRole("button", { name: "完成" }).click();
  await expect(chip).toHaveCount(0);
  await setMock(page, { importSlow: 0 });

  // ---- 运行 SQL 文件 ----
  await setMock(page, { nextOpenPath: "/tmp/slow.sql", sqlFiles: { "/tmp/slow.sql": { statements: 30, slow: 80 }, "/tmp/bad.sql": { statements: 30, slow: 60, failAt: 20 } } });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "运行 SQL 文件…" }).click();
  const run = page.getByRole("dialog", { name: "运行 SQL 文件" });
  await run.getByRole("button", { name: "浏览…" }).click();
  await run.getByRole("button", { name: "开始" }).click();
  await expect(run.locator("[data-run-file]")).toHaveAttribute("data-run-file", "running");
  await run.getByRole("button", { name: "放到后台" }).click();
  await expect(run).toBeHidden();
  await expect(chip).toContainText("运行 SQL 文件");
  await expect(chip).toContainText(/slow\.sql：已执行 \d+ 条/);
  await expect(chip).toHaveAttribute("data-job-chip", "done", { timeout: 10_000 });
  await chip.click();
  await expect(run.locator("[data-run-result]")).toHaveText("运行完成：成功 30 条");
  await run.getByText("关闭", { exact: true }).click();
  await expect(chip).toHaveCount(0);
  // 没全做成的：小条是红的，点开看结果
  await setMock(page, { nextOpenPath: "/tmp/bad.sql" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "运行 SQL 文件…" }).click();
  await run.getByRole("button", { name: "浏览…" }).click();
  await run.getByRole("button", { name: "开始" }).click();
  await run.getByRole("button", { name: "放到后台" }).click();
  await expect(chip).toHaveAttribute("data-job-chip", "error", { timeout: 10_000 });
  await expect(chip).toContainText("没全做成，点开看结果");
  await chip.click();
  await expect(run.locator("[data-run-result]")).toContainText("出错后停下了");
  await run.getByText("关闭", { exact: true }).click();
});

test("数据库导入 CSV：按选的编码读不通的文件说清楚、不让导入，换对了编码才行", async ({ page }) => {
  page.setDefaultTimeout(8000);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.users", exact: true }).dblclick();
  await expect(page.locator("[data-grid]:visible").getByRole("gridcell", { name: "user1", exact: true })).toBeVisible();
  // 这个文件只有按 GBK 才读得通；自动识别成了 UTF-8（模拟：文件里有解不出来的字节）
  await setMock(page, { nextOpenPath: "/tmp/gbk.csv", csvFiles: { "/tmp/gbk.csv": { text: "name,score\n张三,11\n李四,22", delimiter: ",", encoding: "UTF-8", garbledUnless: "GBK" } } });
  await page.locator('button:visible:text-is("导入")').click();
  const imp = page.getByRole("dialog", { name: /导入 CSV/ });
  // 原来：解不出来的字节悄悄换成 �，照样能点「导入」，表里就是乱码
  await expect(imp.locator("[data-import-garbled]")).toContainText("有按 UTF-8 解不出来的字节");
  const go = imp.getByRole("button", { name: /^导入 2 行/ });
  await expect(go).toBeDisabled();
  await expect(imp).toContainText("按 UTF-8 读不通这个文件，换一个编码再试");
  // 预览还在（好对着看换哪个编码）
  await expect(imp.locator("[data-import-map]")).toBeVisible();
  // 换成 GBK：提示没了，可以导入
  await imp.locator("select").filter({ has: page.locator('option[value="GBK"]') }).selectOption("GBK");
  await expect(imp.locator("[data-import-garbled]")).toHaveCount(0);
  await expect(go).toBeEnabled();
  await go.click();
  await expect(imp).toContainText("导入完成：2 行");
});

test("数据库查询页（MySQL）：没选库时不会悄悄落进连接所在的那个库；会话的反斜杠规矩变了，光标所在的语句跟着变", async ({ page }) => {
  page.setDefaultTimeout(8000);
  type M = { dbQueryIn?: { sql: string; schema: string | null }[]; dbQueries?: string[]; dbQueryRaw?: (string | null)[] };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
  const run = () => page.keyboard.press(process.platform === "darwin" ? "Meta+Enter" : "Control+Enter");
  // 这个连接没有设默认库
  await openMysql(page);
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  const picker = q.getByLabel("执行所在的数据库");
  await expect(picker.locator("option:checked")).toHaveText("（没选）");
  const where = page.getByRole("dialog", { name: "这个查询页没有选库" });

  // 连接还不在任何库里：照常执行，不问
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT 1");
  await run();
  await expect(q.locator("[data-result-status]")).toContainText("1 行");
  await expect(where).toHaveCount(0);
  // 界面送去的是「这一页没选库」（空字符串），不是什么都不送：后端执行之前会自己再看一次连接在哪
  expect((await m()).dbQueryRaw!.at(-1)).toBe("");
  // 界面刚看过（不在任何库里）、语句还没发到，连接就被别的页面切到了 shop：后端不执行，说清原因
  await setMock(page, { dbSessionDbLate: "shop" });
  await run();
  await expect(q.locator("[data-result-error]")).toContainText("这条连接现在在库「shop」里");
  await expect(q.locator("[data-result-error]")).toContainText("没有执行");
  await setMock(page, { dbSessionDbLate: null });

  // 别的页面把连接切到了 shop（看表数据就会）。这时候这一页再执行：原来悄悄就在 shop 里执行了
  await setMock(page, { dbSessionDb: "shop" });
  const before = (await m()).dbQueries!.length;
  await run();
  await expect(where).toBeVisible();
  await expect(where.locator("[data-query-where]")).toHaveAttribute("data-query-where", "shop");
  await expect(where).toContainText("这条连接现在在库「shop」里");
  expect((await m()).dbQueries!.length).toBe(before); // 还没有发出去
  // 取消：什么都不执行，这一页还是没选库
  await where.getByRole("button", { name: "取消" }).click();
  await expect(where).toHaveCount(0);
  expect((await m()).dbQueries!.length).toBe(before);
  await expect(picker).toHaveValue("");
  // 确认：就在 shop 里执行，这一页以后也在 shop 里（工具条上看得到），之后不再问
  await q.locator(".cm-content").click();
  await run();
  await where.getByRole("button", { name: "在 shop 里执行" }).click();
  await expect.poll(async () => (await m()).dbQueryIn!.at(-1)).toEqual({ sql: "SELECT 1", schema: "shop" });
  await expect(picker).toHaveValue("shop");
  await q.locator(".cm-content").click();
  await run();
  await expect.poll(async () => (await m()).dbQueries!.length).toBe(before + 2);
  await expect(where).toHaveCount(0);
  // 自己选了库的：不问
  await picker.selectOption("empty_db");
  await q.locator(".cm-content").click();
  await run();
  await expect.poll(async () => (await m()).dbQueryIn!.at(-1)).toEqual({ sql: "SELECT 1", schema: "empty_db" });
  await expect(where).toHaveCount(0);

  // ---- 反斜杠是不是转义 ----
  const mod = process.platform === "darwin" ? "Meta" : "Control";
  await q.locator(".cm-content").click();
  await page.keyboard.press(`${mod}+a`);
  await page.keyboard.type("SELECT 'C:\\' AS p; SELECT 2");
  // 默认的会话里 \' 是转义的引号：整段是一条没写完的语句，光标在前半截时执行的是整段
  for (let i = 0; i < 12; i++) await page.keyboard.press("ArrowLeft");
  await run();
  await expect.poll(async () => (await m()).dbQueries!.at(-1)).toBe("SELECT 'C:\\' AS p; SELECT 2");
  // 用户改了 sql_mode（界面会去问一次会话现在的状态）：之后 'C:\' 是一个完整的字符串，后面是另一条
  await setMock(page, { dbNbe: true });
  await page.keyboard.press(`${mod}+a`);
  await page.keyboard.type("SET sql_mode = 'NO_BACKSLASH_ESCAPES'");
  await run();
  await expect.poll(async () => (await m()).dbQueries!.at(-1)).toBe("SET sql_mode = 'NO_BACKSLASH_ESCAPES'");
  await page.keyboard.press(`${mod}+a`);
  await page.keyboard.type("SELECT 'C:\\' AS p; SELECT 2");
  for (let i = 0; i < 12; i++) await page.keyboard.press("ArrowLeft");
  await run();
  await expect.poll(async () => (await m()).dbQueries!.at(-1)).toBe("SELECT 'C:\\' AS p");
});

test("数据库整表导出：一条 SELECT 读到底的（指定了排序 / 表没有单列主键）占着连接，排在后面的查询说清在等它；按主键一页一页读的不占", async ({ page }) => {
  test.setTimeout(60_000);
  page.setDefaultTimeout(8000);
  await openMysql(page, { database: "shop" });
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.slow_big", exact: true }).dblclick();
  const grid = page.locator("[data-grid]:visible");
  await expect(grid.getByRole("gridcell").first()).toBeVisible();
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  const tabs = page.getByRole("tablist", { name: "数据库标签" });
  const run = () => page.keyboard.press(process.platform === "darwin" ? "Meta+Enter" : "Control+Enter");
  const chip = page.locator("[data-job-chip]");
  const dlg = page.getByRole("dialog");
  await q.locator(".cm-content").click();
  await page.keyboard.type("SELECT 1");
  await setMock(page, { dbQueryDelay: 1500 });

  // 没指定排序、表有单列主键：按主键一页一页读，页与页之间别的语句插得进来——查询不算在等它
  await tabs.getByRole("tab", { name: /slow_big/ }).click();
  await page.getByRole("button", { name: "导出", exact: true }).click();
  await page.getByRole("menuitem", { name: /^CSV/ }).click();
  await dlg.getByRole("button", { name: "放到后台" }).click();
  await expect(chip).toHaveAttribute("data-job-chip", "running");
  await tabs.getByRole("tab", { name: /查询/ }).click();
  await q.locator(".cm-content").click();
  await run();
  await expect(q).toContainText("执行中");
  // （查「没有」不能用会重试的断言：它在那行字还没画出来的时候就通过了。等一下——查询要 1.5 秒、导出要 4 秒，这时候两个都还在进行——再数一次）
  await page.waitForTimeout(600);
  await expect(q).toContainText("执行中");
  await expect(chip).toHaveAttribute("data-job-chip", "running");
  expect(await q.locator("[data-waiting-on]").count()).toBe(0);
  await expect(q.locator("[data-result-status]")).toContainText("1 行");
  await expect(chip).toHaveAttribute("data-job-chip", "done", { timeout: 15_000 });
  await chip.click();
  await dlg.getByRole("button", { name: /关闭|完成/ }).first().click();

  // 指定了排序：一条 SELECT 从头读到尾，读完之前这条连接上别的语句都要等它
  await tabs.getByRole("tab", { name: /slow_big/ }).click();
  await grid.getByRole("columnheader", { name: /^id/ }).click();
  await expect(grid.getByRole("columnheader", { name: /^id/ })).toHaveAttribute("aria-sort", "ascending");
  await page.getByRole("button", { name: "导出", exact: true }).click();
  await page.getByRole("menuitem", { name: /^CSV/ }).click();
  await dlg.getByRole("button", { name: "放到后台" }).click();
  await expect(chip).toHaveAttribute("data-job-chip", "running");
  await tabs.getByRole("tab", { name: /查询/ }).click();
  await q.locator(".cm-content").click();
  await run();
  await expect(q.locator("[data-waiting-on]")).toContainText("在等这条连接上的「导出 slow_big」做完");
});

test("数据库（MySQL）：会话开着 NO_BACKSLASH_ESCAPES 时，复制为 INSERT 的字符串换成两种读法都读得对的写法；普通的会话里还是原来的写法", async ({ page }) => {
  page.setDefaultTimeout(8000);
  const clipboard = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { clipboard?: string } }).__QIMEN_MOCK__.clipboard);
  const run = () => page.keyboard.press(process.platform === "darwin" ? "Meta+Enter" : "Control+Enter");
  // 这台服务器全局开着这个模式：一连上就知道
  await setMock(page, { dbNbe: true });
  await openMysql(page, { database: "shop" });
  const path = "C:\\temp\\it's\\";
  await page.evaluate((p) => {
    const m = (window as unknown as { __QIMEN_MOCK__: { sql: { shop: { logs: { rows: unknown[][] } } } } }).__QIMEN_MOCK__;
    m.sql.shop.logs.rows = [[p, 1], ["plain 'q'", 2], ["\\\\", 3]];
  }, path);
  const tree = page.getByRole("tree", { name: "数据库对象" });
  await tree.getByRole("treeitem", { name: "shop", exact: true }).click();
  await tree.getByRole("treeitem", { name: "shop.logs", exact: true }).dblclick();
  const grid = page.locator("[data-grid]");
  const copyRow = async (cell: string) => {
    await grid.getByRole("gridcell", { name: cell, exact: true }).click({ button: "right" });
    await page.getByRole("menuitem", { name: "复制整行为 INSERT" }).click();
  };
  const insert = (v: string, n: number) => `INSERT INTO \`shop\`.\`logs\` (\`msg\`, \`level\`) VALUES (${v}, ${n});`;
  // 反斜杠不写进引号里（单独写成 _utf8mb4 0x5C 再拼起来），引号写两遍：这种会话里、普通的会话里读出来都是原来的值
  await copyRow(path);
  await expect.poll(clipboard).toBe(insert("CONCAT('C:', _utf8mb4 0x5C, 'temp', _utf8mb4 0x5C, 'it''s', _utf8mb4 0x5C)", 1));
  await copyRow("plain 'q'");
  await expect.poll(clipboard).toBe(insert("'plain ''q'''", 2));
  await copyRow("\\\\");
  await expect.poll(clipboard).toBe(insert("_utf8mb4 0x5C5C", 3));
  await grid.getByRole("gridcell", { name: "plain 'q'", exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制全部为 INSERT" }).click();
  await expect.poll(clipboard).toBe([insert("CONCAT('C:', _utf8mb4 0x5C, 'temp', _utf8mb4 0x5C, 'it''s', _utf8mb4 0x5C)", 1), insert("'plain ''q'''", 2), insert("_utf8mb4 0x5C5C", 3)].join("\n"));

  // 在查询页里把这个模式关掉（界面会去问一次会话现在的状态）：复制出来的回到原来的写法
  await setMock(page, { dbNbe: false });
  await page.getByRole("button", { name: /新建查询/ }).click();
  const q = page.locator("[data-query-tab]");
  await q.locator(".cm-content").click();
  await page.keyboard.type("SET SESSION sql_mode = ''");
  await run();
  await expect(q.getByText(/执行成功/)).toBeVisible();
  await page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab", { name: /logs/ }).click();
  // （界面是在语句执行完之后才去问会话的状态的，晚一拍：没换过来就再复制一次）
  await expect(async () => {
    await copyRow(path);
    expect(await clipboard()).toBe(insert("'C:\\\\temp\\\\it\\'s\\\\'", 1));
  }).toPass({ timeout: 5000 });
  await copyRow("plain 'q'");
  await expect.poll(clipboard).toBe(insert("'plain \\'q\\''", 2));

  // 这一批里没有 sql_mode 的字样，可执行到一半服务器说读法变了（值放在变量里、预处理语句）：
  // 后端不再发后面的、在结果里说明；界面看到这句说明也去问一次会话现在的状态
  await setMock(page, { dbModeFlip: true });
  await page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab", { name: /查询/ }).click();
  await q.locator(".cm-content").click();
  const mod = process.platform === "darwin" ? "Meta" : "Control";
  await page.keyboard.press(`${mod}+a`);
  await page.keyboard.type("EXECUTE flip; SELECT 2");
  await page.keyboard.press(`${mod}+a`);
  await run();
  await expect(q.locator("[data-result-error]")).toContainText("后面的语句是照原来的读法拆开、检查的，所以没有执行");
  await page.getByRole("tablist", { name: "数据库标签" }).getByRole("tab", { name: /logs/ }).click();
  await expect(async () => {
    await copyRow("plain 'q'");
    expect(await clipboard()).toBe(insert("'plain ''q'''", 2));
  }).toPass({ timeout: 5000 });
});
