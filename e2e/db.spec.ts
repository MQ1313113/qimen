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
