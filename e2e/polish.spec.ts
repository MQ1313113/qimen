import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type MockDb = {
  dropLatest: () => void;
  sessionIds: string[];
  connections: { name: string; host: string; port: number; username: string; options: Record<string, unknown> }[];
  revealed?: string;
  answers: { type: string; value?: string; values?: string[]; remember?: boolean }[];
};
const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__);

const termText = (page: Page, title?: string) =>
  page.evaluate((t) => {
    const sel = t ? `[aria-label="${t} 终端"]` : "[aria-label$=' 终端']";
    const els = [...document.querySelectorAll<HTMLElement & { readText?: () => string }>(sel)];
    return els.map((e) => e.readText?.() ?? "").join("\n");
  }, title);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

/** 可见窗格里的「已连接」（隐藏标签的窗格仍在 DOM 里，不计入） */
const connectedVisible = (page: Page) => page.locator("[data-pane-id]:visible").getByText("已连接", { exact: true });

async function quickConnect(page: Page, host: string) {
  await page.getByPlaceholder("快速连接：user@host:port").fill(host);
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  // 标签标题是 user@host（不含端口）；按主机名匹配
  const bare = host.replace(/^ssh\s+/, "").split("@").pop()!.split(":")[0];
  await expect(page.locator("[data-pane-id]:visible").filter({ has: page.locator(`[aria-label*="${bare} 终端"]`) }).getByText("已连接", { exact: true })).toBeVisible();
}

test("设置：改字号立即生效并持久化；恢复默认；打开日志文件夹", async ({ page }) => {
  await quickConnect(page, "s.local");
  const fontSize = () =>
    page.evaluate(() => (document.querySelector("[aria-label$=' 终端']") as HTMLElement & { readOptions?: () => { fontSize: number } }).readOptions?.().fontSize);
  const before = await fontSize();
  await page.getByRole("button", { name: "设置" }).click();
  const dlg = page.getByRole("dialog", { name: "设置" });
  await dlg.getByLabel("字号").fill("20");
  await expect.poll(fontSize).toBe(20);
  expect(before).not.toBe(20);
  await dlg.getByLabel(/选中文字后自动复制到剪贴板/).check();
  await dlg.getByRole("button", { name: "打开日志文件夹" }).click();
  await expect.poll(async () => (await mock(page)).revealed).toContain("Logs");
  await page.screenshot({ path: "e2e/shots/12-settings.png" });
  await dlg.getByRole("button", { name: "完成" }).click();

  // 持久化
  await page.reload();
  expect(JSON.parse(await page.evaluate(() => localStorage.getItem("qimen.terminal") ?? "{}"))).toMatchObject({ fontSize: 20, copyOnSelect: true });
  await page.getByRole("button", { name: "设置" }).click();
  await page.getByRole("button", { name: "恢复默认" }).click();
  // 一点就全改回去、不能撤销：先问一句
  await page.getByRole("dialog", { name: "恢复默认设置" }).getByRole("button", { name: "恢复默认" }).click();
  await expect(page.getByRole("dialog", { name: "设置", exact: true }).getByLabel("字号")).not.toHaveValue("20");
});

test("快速连接可保存为正式连接，标签随之关联", async ({ page }) => {
  await quickConnect(page, "deploy@10.1.2.3:2200");
  await page.getByRole("button", { name: "保存为连接" }).click();
  const dlg = page.getByRole("dialog", { name: "新建连接" });
  await expect(dlg.getByPlaceholder("IP 或域名")).toHaveValue("10.1.2.3");
  await expect(dlg.locator('input[value="2200"]')).toBeVisible();
  await dlg.getByPlaceholder("例如：生产-订单库").fill("部署机");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await expect(page.getByRole("tab", { name: /部署机/ })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: /部署机/ })).toBeVisible();
  await expect(page.getByRole("button", { name: "保存为连接" })).toHaveCount(0);
  const c = (await mock(page)).connections[0];
  expect(c).toMatchObject({ host: "10.1.2.3", port: 2200, username: "deploy" });
});

test("自动重连：开启时断线后倒计时重连，按键可取消；关闭时只提示", async ({ page }) => {
  // 新建一个开启自动重连的连接
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("auto");
  await dlg.getByPlaceholder("IP 或域名").fill("auto.local");
  await dlg.getByLabel(/网络断开后自动重连/).check();
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: /auto/ }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();

  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__.dropLatest());
  await expect.poll(() => termText(page)).toContain("2 秒后自动重连");
  await expect(page.getByRole("button", { name: /立即重连（\d+s）/ })).toBeVisible();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible({ timeout: 5000 });
  const ids = (await mock(page)).sessionIds;
  expect(ids.length).toBe(2);

  // 再断一次（第二次退避 4 秒），按键取消
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__.dropLatest());
  await expect.poll(() => termText(page)).toContain("秒后自动重连");
  await page.locator(".xterm").last().click();
  await page.keyboard.press("x");
  await expect.poll(() => termText(page)).toContain("已取消自动重连");
  await page.waitForTimeout(1500);
  await expect(page.getByText("未连接", { exact: true })).toBeVisible();

  // 未开启自动重连的临时连接：只提示按回车
  await quickConnect(page, "manual.local");
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__.dropLatest());
  await expect.poll(() => termText(page)).toContain("按回车重新连接");
  await expect.poll(() => termText(page)).not.toContain("manual.local\n2 秒后");
});

test("SFTP 列表显示权限列；列宽可拖、可收起并记住；单行不换行；面板太窄自动收起右侧列", async ({ page }) => {
  // 面板给够宽，所有列都显示
  await page.evaluate(() => localStorage.setItem("qimen.sftp.width", "440"));
  await quickConnect(page, "p.local");
  await page.getByRole("button", { name: "显示文件面板（SFTP）" }).click();
  const box = page.getByRole("listbox", { name: "远程文件" });
  await expect(box.getByText("drwxr-xr-x").first()).toBeVisible();
  await expect(box.getByText("-rw-r--r--").first()).toBeVisible();
  // 每行固定 24px 高：时间再长也不能折成两行把名称挤没
  const row = box.getByRole("option").first();
  expect((await row.boundingBox())!.height).toBeLessThanOrEqual(25);

  // 拖「权限」列右缘向右 40px → 列变宽
  const modeCell = row.locator("span").last();
  const w0 = (await modeCell.boundingBox())!.width;
  const sep = page.getByRole("separator", { name: "调整「权限」列宽" });
  let b = (await sep.boundingBox())!;
  await page.mouse.move(b.x + 3, b.y + 5);
  await page.mouse.down();
  await page.mouse.move(b.x + 43, b.y + 5, { steps: 5 });
  await page.mouse.up();
  const w1 = (await modeCell.boundingBox())!.width;
  expect(Math.round(w1 - w0)).toBe(40);

  // 把「大小」列拖到最窄 → 整列隐藏，名称列变宽
  const name0 = (await row.locator("span").nth(0).boundingBox())!.width;
  b = (await page.getByRole("separator", { name: "调整「大小」列宽" }).boundingBox())!;
  await page.mouse.move(b.x + 3, b.y + 5);
  await page.mouse.down();
  await page.mouse.move(b.x - 200, b.y + 5, { steps: 5 });
  await page.mouse.up();
  await expect(page.getByRole("separator", { name: "调整「大小」列宽" })).toHaveCount(0);
  const name1 = (await row.locator("span").nth(0).boundingBox())!.width;
  expect(name1).toBeGreaterThan(name0);

  const saved = await page.evaluate(() => JSON.parse(localStorage.getItem("qimen.sftp.cols")!));
  expect(saved).toMatchObject({ size: 0, mode: 72 + 40 });

  // 把面板拖窄到约 260px：权限列自动收起（不改已保存的列宽），名称列仍 ≥ 100px
  const panelSep = page.locator("[data-sftp-resizer]");
  const sb = (await panelSep.boundingBox())!;
  await page.mouse.move(sb.x + 2, sb.y + 200);
  await page.mouse.down();
  await page.mouse.move(sb.x + 2 - 180, sb.y + 200, { steps: 6 });
  await page.mouse.up();
  await expect(page.getByRole("separator", { name: "调整「权限」列宽" })).toHaveCount(0);
  await expect(page.getByRole("separator", { name: "调整「修改时间」列宽" })).toHaveCount(1);
  expect((await row.locator("span").nth(0).boundingBox())!.width).toBeGreaterThanOrEqual(100);
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem("qimen.sftp.cols")!).mode)).toBe(112);
});

test("分屏：把已打开的标签并进来（不重连），焦点切换，拆出，关闭窗格", async ({ page }) => {
  await quickConnect(page, "a.local");
  await page.locator(".xterm").click();
  await page.keyboard.type("echo FROM-A");
  await page.keyboard.press("Enter");
  await quickConnect(page, "b.local");
  await expect(page.getByRole("tab")).toHaveCount(2);
  const sessionsBefore = (await mock(page)).sessionIds.length;

  // 在 b 上左右分屏，选择把 a 并进来
  await page.locator('[data-pane-id][data-tab-id]:visible button[aria-label="左右分屏"]').click();
  const menu = page.getByRole("menu");
  await expect(menu.getByText("左右分屏：把哪个标签并进来")).toBeVisible();
  await expect(menu.getByText("同一连接再开一个会话")).toBeVisible();
  await menu.getByRole("menuitem", { name: /a\.local/ }).click();

  // 标签合二为一，两个窗格都在，a 的输出保留，没有新建会话
  await expect(page.getByRole("tab")).toHaveCount(1);
  await expect(page.getByRole("tab", { name: /b\.local（2）/ })).toBeVisible();
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(2);
  await expect(page.getByRole("separator")).toHaveCount(1);
  await expect.poll(() => termText(page, "a.local")).toContain("FROM-A");
  expect((await mock(page)).sessionIds.length).toBe(sessionsBefore);
  await expect(connectedVisible(page)).toHaveCount(2);
  await page.screenshot({ path: "e2e/shots/13-split.png" });

  // 焦点在并进来的 a 上；⌘] 切到 b
  const focusedBefore = await page.locator("[data-pane-id][data-focused]").getAttribute("data-pane-id");
  await page.keyboard.press("Meta+]");
  const focusedAfter = await page.locator("[data-pane-id][data-focused]").getAttribute("data-pane-id");
  expect(focusedAfter).not.toBe(focusedBefore);

  // 上下分屏再并一个同一连接的新会话（顶栏按钮；⌘⇧D 快捷键在单标签时直接复制、多标签时打开同一菜单）
  await page.locator("[data-pane-id][data-focused] button[aria-label=\"上下分屏\"]").click();
  await page.getByRole("menu").getByText("同一连接再开一个会话").click();
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(3);
  await expect(connectedVisible(page)).toHaveCount(3);
  expect((await mock(page)).sessionIds.length).toBe(sessionsBefore + 1);

  // 把 a 拆回独立标签：窗格数减一，标签数加一，仍然没有重连
  // 此时有两个 a.local 窗格（原来的 + 刚复制的），拆出第一个
  await page.locator("[data-pane-id]:visible").filter({ has: page.locator('[aria-label="a.local 终端"]') }).first().locator('button[aria-label="拆成独立标签"]').click();
  await expect(page.getByRole("tab")).toHaveCount(2);
  await expect(page.getByRole("tab", { name: /^.*a\.local/ })).toBeVisible();
  await expect.poll(() => termText(page, "a.local")).toContain("FROM-A");
  expect((await mock(page)).sessionIds.length).toBe(sessionsBefore + 1);

  // 回到 b 标签：⌘W 只关当前窗格（会话还连着，先问一句——和关标签一样会把会话断掉）；最后一个窗格时关标签（已连接要确认）
  await page.getByRole("tab", { name: /b\.local/ }).click();
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(2);
  await page.keyboard.press("Meta+w");
  await page.getByRole("dialog", { name: "关闭窗格" }).getByText("关闭", { exact: true }).click();
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(1);
  await expect(page.getByRole("button", { name: "关闭此窗格" })).toHaveCount(0);
  await page.keyboard.press("Meta+w");
  await expect(page.getByRole("dialog", { name: "关闭会话" })).toBeVisible();
});

test("rz/sz：服务器 sz 时弹出保存位置选择，rz 时弹出文件选择", async ({ page }) => {
  await quickConnect(page, "z.local");
  await page.locator(".xterm").click();
  await page.keyboard.type("sz report.pdf");
  await page.keyboard.press("Enter");
  // 模拟的系统文件框立即返回，所以提示框一闪而过；只验证结果
  await expect.poll(() => termText(page)).toContain("接收完成 → /Users/test/Downloads");
  await expect(page.getByRole("dialog")).toHaveCount(0);

  await page.keyboard.type("rz");
  await page.keyboard.press("Enter");
  await expect.poll(() => termText(page)).toContain("发送完成：2 个文件");
  const answers = (await mock(page)).answers.filter((a) => a.type !== "cancel" && a.type !== "accept");
  expect(answers).toEqual([
    { type: "text", value: "/Users/test/Downloads", remember: false },
    { type: "texts", values: ["/Users/test/.ssh/id_ed25519", "/Users/test/b.txt"] },
  ]);
});

test("导入连接：SSH 与数据库混合预览、取消勾选、导入到分组并自动建跳板", async ({ page }) => {
  await page.getByTitle("新建分组").click();
  await page.getByRole("dialog").getByRole("textbox").fill("旧工具");
  await page.getByRole("button", { name: "确定" }).click();

  await page.getByTitle(/导入会话/).click();
  const dlg = page.getByRole("dialog", { name: "导入连接" });
  // 来源列表里有数据库工具
  await expect(dlg.locator("select").first().locator("option", { hasText: "Navicat" })).toHaveCount(1);
  await expect(dlg.locator("select").first().locator("option", { hasText: "DBeaver" })).toHaveCount(1);
  await expect(dlg.locator("select").first().locator("option", { hasText: "DataGrip" })).toHaveCount(1);
  await dlg.locator("select").first().selectOption("navicat");
  // Navicat 必须先选文件
  await expect(dlg.getByRole("button", { name: "读取" })).toBeDisabled();
  await dlg.getByRole("button", { name: "选文件…" }).click();
  await dlg.getByRole("button", { name: "读取" }).click();

  await expect(dlg.getByText("找到 5 条，已选 5 条")).toBeVisible();
  await expect(dlg.getByText("经 jump")).toBeVisible();
  // 数据库条目：类型、库名、环境标记、内嵌隧道
  const mysqlRow = dlg.getByRole("row", { name: /订单库/ });
  await expect(mysqlRow).toContainText("MySQL");
  await expect(mysqlRow).toContainText("/orders");
  await expect(mysqlRow).toContainText("经 SSH 203.0.113.10");
  await expect(mysqlRow).toContainText("生产");
  await expect(dlg.getByRole("row", { name: /cache/ })).toContainText("Redis");
  await expect(dlg.getByRole("row", { name: /cache/ })).toContainText("r.local:6380");
  await dlg.getByText("已跳过 1 条").click();
  await expect(dlg.getByText("*.internal：通配符主机")).toBeVisible();
  await dlg.getByLabel("导入 telnet-old").uncheck();
  await expect(dlg.getByText("找到 5 条，已选 4 条")).toBeVisible();
  await dlg.locator("select").nth(1).selectOption({ label: "旧工具" });
  await page.screenshot({ path: "e2e/shots/14-import.png" });
  await dlg.getByRole("button", { name: "导入 4 项" }).click();
  await expect(dlg.getByText(/已导入 4 个连接/)).toBeVisible();
  await expect(dlg.getByText(/自动创建了 1 个跳板连接/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();

  await expect(page.getByRole("treeitem", { name: /jump/ })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: /订单库/ })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: /cache/ })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: /跳板 203\.0\.113\.10/ })).toBeVisible();
  await expect(page.getByRole("treeitem", { name: /telnet-old/ })).toHaveCount(0);
  const m = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { importScans: { source: string; path: string | null }[]; importApplied: { items: { name: string; kind: string }[]; groupId: string | null }; connections: { name: string; kind: string; tunnelId: string | null }[] } }).__QIMEN_MOCK__);
  expect(m.importScans.at(-1)).toMatchObject({ source: "navicat", path: "/Users/test/.ssh/id_ed25519" });
  expect(m.importApplied.items.map((i) => `${i.kind}:${i.name}`)).toEqual(["ssh:jump", "ssh:web", "mysql:订单库", "redis:cache"]);
  expect(m.importApplied.groupId).not.toBeNull();
  const order = m.connections.find((c) => c.name === "订单库")!;
  const jump = m.connections.find((c) => c.name === "跳板 203.0.113.10")!;
  expect(order.tunnelId).toBe(jump.id);
});

test("备份：导出需口令一致；恢复校验口令，跳过已存在的连接", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  let dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("bk-1");
  await dlg.getByPlaceholder("IP 或域名").fill("b.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  await page.getByRole("button", { name: "设置" }).click();
  await page.getByRole("button", { name: "导出备份…" }).click();
  dlg = page.getByRole("dialog", { name: "导出备份" });
  await dlg.getByRole("radio", { name: /用口令加密/ }).check();
  await dlg.locator('input[type="password"]').nth(0).fill("secret-1");
  await dlg.locator('input[type="password"]').nth(1).fill("secret-2");
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText("两次输入的口令不一致")).toBeVisible();
  await dlg.locator('input[type="password"]').nth(1).fill("secret-1");
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText(/已导出 1 个连接/)).toBeVisible();
  await expect(dlg.getByText(/qimen-backup-\d{8}-\d{4}\.qimen-backup/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();

  await page.getByRole("button", { name: "从备份恢复…" }).click();
  dlg = page.getByRole("dialog", { name: "从备份恢复" });
  await dlg.getByRole("button", { name: "浏览…" }).click();
  await dlg.locator('input[type="password"]').fill("wrong");
  await dlg.getByRole("button", { name: "校验" }).click();
  await expect(dlg.getByText(/口令错误/)).toBeVisible();
  await dlg.locator('input[type="password"]').fill("secret-1");
  await dlg.getByRole("button", { name: "校验" }).click();
  await expect(dlg.getByText(/1 个连接、0 个分组/)).toBeVisible();
  await page.screenshot({ path: "e2e/shots/15-backup.png" });
  await dlg.getByRole("button", { name: "恢复" }).click();
  await expect(dlg.getByText(/跳过 1 个已存在的/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();
  await page.getByRole("dialog", { name: "设置" }).getByRole("button", { name: "完成" }).click();
  await expect(page.getByRole("treeitem", { name: /bk-1/ })).toHaveCount(1);
});

test("备份：查询收藏和命令片段也跟着走；本机改过的同名项「跳过」时保留、「覆盖」时换回", async ({ page }) => {
  type Db = { connections: { id: string }[]; snippets: { id: number; name: string; content: string }[]; favorites: Record<string, { id: number; name: string; sql: string }[]> };
  const db = () => page.evaluate(() => JSON.parse(JSON.stringify((window as unknown as { __QIMEN_MOCK__: Db }).__QIMEN_MOCK__, (k, v) => (v instanceof Set ? undefined : v))) as Db);
  await page.getByTitle("新建连接").click();
  let dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("bk-db");
  await dlg.getByPlaceholder("IP 或域名").fill("b.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  // 直接往模拟的配置库里放两条收藏、两个片段
  await page.evaluate(() => {
    const m = (window as unknown as { __QIMEN_MOCK__: Db }).__QIMEN_MOCK__;
    m.favorites = { [m.connections[0].id]: [{ id: 901, name: "日报", sql: "SELECT 1" }, { id: 902, name: "慢查询", sql: "SHOW PROCESSLIST" }] };
    m.snippets = [{ id: 903, name: "看负载", content: "uptime" }, { id: 904, name: "看日志", content: "tail -f app.log" }];
  });

  const settings = page.getByRole("dialog", { name: "设置" });
  const exportBackup = async () => {
    await settings.getByRole("button", { name: "导出备份…" }).click();
    dlg = page.getByRole("dialog", { name: "导出备份" });
    await dlg.getByRole("radio", { name: /用口令加密/ }).check();
    await dlg.locator('input[type="password"]').nth(0).fill("secret-1");
    await dlg.locator('input[type="password"]').nth(1).fill("secret-1");
    await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  };
  const restore = async (mode: "跳过" | "覆盖") => {
    await settings.getByRole("button", { name: "从备份恢复…" }).click();
    dlg = page.getByRole("dialog", { name: "从备份恢复" });
    await dlg.getByRole("button", { name: "浏览…" }).click();
    await dlg.locator('input[type="password"]').fill("secret-1");
    await dlg.getByRole("button", { name: "校验" }).click();
    await expect(dlg.getByText(/2 条查询收藏、2 个命令片段/)).toBeVisible();
    if (mode === "覆盖") await dlg.locator("select").selectOption("overwrite");
    await dlg.getByRole("button", { name: "恢复" }).click();
  };

  await page.getByRole("button", { name: "设置" }).click();
  await expect(settings).toContainText("查询收藏和命令片段");
  await exportBackup();
  await expect(dlg.getByText(/已导出 1 个连接、0 个分组、0 个部署、2 条查询收藏、2 个命令片段/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();

  // 本机：删掉一条收藏和一个片段，改掉另外两个的内容，再各加一个只在本机有的
  await page.evaluate(() => {
    const m = (window as unknown as { __QIMEN_MOCK__: Db }).__QIMEN_MOCK__;
    const id = m.connections[0].id;
    m.favorites[id] = [{ id: 901, name: "日报", sql: "SELECT 'mine'" }, { id: 905, name: "只在本机", sql: "SELECT 3" }];
    m.snippets = [{ id: 903, name: "看负载", content: "uptime; w" }, { id: 906, name: "只在本机", content: "df -h" }];
  });

  // 跳过：缺的补回来，改过的保留本机的
  await restore("跳过");
  await expect(dlg.getByText(/1 条查询收藏、1 个命令片段/)).toBeVisible();
  await expect(dlg.getByText(/跳过 3 个已存在的/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();
  let now = await db();
  let favs = Object.values(now.favorites)[0];
  expect(favs.map((f) => `${f.name}=${f.sql}`).sort()).toEqual(["只在本机=SELECT 3", "慢查询=SHOW PROCESSLIST", "日报=SELECT 'mine'"]);
  expect(now.snippets.map((x) => `${x.name}=${x.content}`).sort()).toEqual(["只在本机=df -h", "看日志=tail -f app.log", "看负载=uptime; w"]);

  // 覆盖：改过的换回备份里的；只在本机有的不动；不会多出同名的
  await restore("覆盖");
  await expect(dlg.getByText(/1 条查询收藏、1 个命令片段/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();
  now = await db();
  favs = Object.values(now.favorites)[0];
  expect(favs.map((f) => `${f.name}=${f.sql}`).sort()).toEqual(["只在本机=SELECT 3", "慢查询=SHOW PROCESSLIST", "日报=SELECT 1"]);
  expect(now.snippets.map((x) => `${x.name}=${x.content}`).sort()).toEqual(["只在本机=df -h", "看日志=tail -f app.log", "看负载=uptime"]);
});

test("左侧栏拖拽：连接移入分组，分组移到另一分组下（多层级树）", async ({ page }) => {
  const mkGroup = async (name: string) => {
    await page.getByTitle("新建分组").click();
    await page.getByRole("dialog").getByRole("textbox").fill(name);
    await page.getByRole("button", { name: "确定" }).click();
  };
  await mkGroup("生产");
  await mkGroup("测试");

  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("移动我");
  await dlg.getByPlaceholder("IP 或域名").fill("m.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  const drag = async (from: ReturnType<Page["getByRole"]>, to: ReturnType<Page["getByRole"]>) => {
    const a = (await from.boundingBox())!;
    const b = (await to.boundingBox())!;
    await page.mouse.move(a.x + a.width / 2, a.y + a.height / 2);
    await page.mouse.down();
    // 先超过 4px 阈值触发拖拽
    await page.mouse.move(a.x + a.width / 2 + 12, a.y + a.height / 2 + 12, { steps: 3 });
    await page.mouse.move(b.x + b.width / 2, b.y + b.height / 2, { steps: 8 });
    await page.mouse.up();
  };

  // 连接拖进「生产」
  await drag(page.getByRole("treeitem", { name: /移动我/ }), page.getByRole("treeitem", { name: /生产/ }));
  let m = await mock(page) as unknown as { groups: { id: string; name: string; parentId: string | null }[]; connections: { name: string; groupId: string | null }[] };
  const prod = m.groups.find((g) => g.name === "生产")!;
  expect(m.connections.find((c) => c.name === "移动我")!.groupId).toBe(prod.id);
  // 拖拽结束后不应误打开连接（标签数不变）
  await expect(page.getByRole("treeitem", { name: /移动我/ })).toBeVisible();

  // 分组拖进另一个分组：树里「测试」变成「生产」的子分组
  await drag(page.getByRole("treeitem", { name: /^测试/ }), page.getByRole("treeitem", { name: /生产/ }));
  m = await mock(page) as unknown as typeof m;
  expect(m.groups.find((g) => g.name === "测试")!.parentId).toBe(prod.id);
  // 嵌套后的缩进深度更大：生产 在内层，测试 比它更深
  // 嵌套后「测试」要缩进得比「生产」更深（行首图标位置）
  const iconX = async (re: RegExp) => {
    const row = page.getByRole("treeitem", { name: re }).first();
    const svg = row.locator("svg").first();
    return (await svg.boundingBox())!.x;
  };
  expect(await iconX(/^测试/)).toBeGreaterThan(await iconX(/^生产/));

  // 再把测试分组拖回根层级（空白处）
  const tree = await page.getByRole("tree").boundingBox();
  const t = (await page.getByRole("treeitem", { name: /^测试/ }).boundingBox())!;
  await page.mouse.move(t.x + t.width / 2, t.y + t.height / 2);
  await page.mouse.down();
  await page.mouse.move(t.x + 12, t.y + 12, { steps: 3 });
  await page.mouse.move(tree!.x + tree!.width / 2, tree!.y + tree!.height - 8, { steps: 8 });
  await page.mouse.up();
  m = await mock(page) as unknown as typeof m;
  expect(m.groups.find((g) => g.name === "测试")!.parentId).toBeNull();
});

test("Redis 浏览器：连接、键树、各类型查看与编辑、切库、命令行", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();

  // 顶栏信息与键树（user: 分组、session: 分组、裸键）
  await expect(page.getByText("Redis 7.2.4")).toBeVisible();
  const tree = page.getByRole("tree", { name: "Redis 键" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await expect(item("user")).toBeVisible();
  await expect(item("queue")).toBeVisible();
  // 前缀默认收起
  await expect(item("user:1")).toBeHidden();
  await item("user").click(); // 展开
  await expect(item("user:1")).toBeVisible();
  await item("user").click(); // 折叠
  await expect(item("user:1")).toBeHidden();
  // 一键展开 / 收起
  await page.getByRole("button", { name: "展开全部键" }).click();
  await expect(item("session:abc")).toBeVisible();
  await page.getByRole("button", { name: "收起全部键" }).click();
  await expect(item("session:abc")).toBeHidden();
  await page.getByRole("button", { name: "展开全部键" }).click();
  await item("user:1").click();

  // String：JSON 值自动格式化显示；修改后保存
  await expect(page.getByText("String", { exact: true })).toBeVisible();
  const ta = page.locator("textarea");
  await expect(ta).toHaveValue('{\n  "name": "张三"\n}');
  await ta.fill('{"name":"李四"}');
  await page.getByRole("button", { name: /保存/ }).last().click();
  await item("user:2").click();
  await expect(page.locator("[data-ttl-live]")).toHaveText(/^(2m 0s|1m 59s)$/);
  await item("user:1").click();
  await expect(ta).toHaveValue('{\n  "name": "李四"\n}');

  // Hash：行、添加、删除字段
  await item("session:abc").click();
  await expect(page.getByText("Hash", { exact: true })).toBeVisible();
  await expect(page.getByRole("cell", { name: "token" })).toBeVisible();
  await page.getByPlaceholder("字段", { exact: true }).fill("ip");
  await page.getByPlaceholder("值", { exact: true }).fill("1.1.1.1");
  await page.getByRole("button", { name: /添加/ }).click();
  await expect(page.getByRole("cell", { name: "ip" })).toBeVisible();
  await page.getByRole("row", { name: /^uid/ }).getByTitle("删除此项").click();
  await expect(page.getByRole("cell", { name: "uid" })).toHaveCount(0);

  // List / Set / ZSet 展示
  await item("queue").click();
  await expect(page.getByText("List", { exact: true })).toBeVisible();
  await expect(page.getByRole("cell", { name: "c" })).toBeVisible();
  await item("rank").click();
  await expect(page.getByText("ZSet", { exact: true })).toBeVisible();
  await expect(page.getByRole("cell", { name: "20" })).toBeVisible();

  // 删除键（带确认）
  await page.getByRole("button", { name: "删除", exact: true }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();
  await expect(item("rank")).toHaveCount(0);

  // 模式过滤
  await page.getByPlaceholder("搜索键：order 或 user:*").fill("user:*");
  await page.keyboard.press("Enter");
  await expect(item("queue")).toHaveCount(0);
  await expect(item("user:1")).toBeVisible();

  // 切库
  await page.getByPlaceholder("搜索键：order 或 user:*").fill("");
  await page.keyboard.press("Enter");
  await page.locator("select").selectOption("1");
  await expect(item("other")).toBeVisible();
  await expect(item("user")).toHaveCount(0);

  // 命令行
  await page.getByTitle("命令行").click();
  const input = page.getByPlaceholder(/输入 Redis 命令/);
  await input.fill("PING");
  await input.press("Enter");
  await expect(page.getByText("PONG")).toBeVisible();
  await input.fill("SET foo bar");
  await input.press("Enter");
  await expect(item("foo")).toBeVisible();
  await input.fill("BOGUS");
  await input.press("Enter");
  await expect(page.getByText(/unknown command/)).toBeVisible();
  await page.screenshot({ path: "e2e/shots/15-redis.png" });

  // 命令行补全：输 HG 列出候选，Tab 接受第一个；完整命令显示语法提示
  await input.fill("HG");
  const hints = page.locator("[data-cmd-hints]");
  await expect(hints.getByRole("button", { name: /^HGET$/ })).toBeVisible();
  await expect(hints.getByRole("button", { name: /^HGETALL$/ })).toBeVisible();
  await input.press("Tab");
  await expect(input).toHaveValue("HGET ");
  await expect(hints).toContainText("key field");
  await input.fill("");

  const m = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { redisConnected: string[]; redisExec: string[] } }).__QIMEN_MOCK__);
  expect(m.redisConnected).toHaveLength(1);
  expect(m.redisExec).toEqual(["PING", "SET foo bar", "BOGUS"]);

  // 关闭标签后断开连接
  await page.getByRole("tab").getByLabel("关闭标签").click();
  await expect(page.getByText("QIMEN")).toBeVisible();
  const m2 = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { redisConnected: string[] } }).__QIMEN_MOCK__);
  expect(m2.redisConnected).toHaveLength(0);
});

test("Redis 键栏：拖拽分隔条调宽并记住", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  const tree = page.getByRole("tree", { name: "Redis 键" });
  await expect(tree).toBeVisible();
  const before = (await tree.boundingBox())!.width;
  expect(before).toBeGreaterThanOrEqual(300);

  const sep = page.getByRole("separator", { name: "调整键栏宽度" });
  const b = (await sep.boundingBox())!;
  await page.mouse.move(b.x + 1, b.y + 100);
  await page.mouse.down();
  await page.mouse.move(b.x + 161, b.y + 100, { steps: 8 });
  await page.mouse.up();
  const after = (await tree.boundingBox())!.width;
  expect(Math.round(after - before)).toBe(160);
  expect(await page.evaluate(() => localStorage.getItem("qimen.redis.keysWidth"))).toBe(String(Math.round(after)));

  // 关掉再打开（视图重新挂载、重读本地存储）后保持
  await page.getByRole("tab").getByLabel("关闭标签").click();
  await expect(page.getByText("QIMEN")).toBeVisible();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  const again = (await page.getByRole("tree", { name: "Redis 键" }).boundingBox())!.width;
  expect(Math.round(again)).toBe(Math.round(after));
});

test("标签栏：标签多时按比例缩窄，不出现横向滚动", async ({ page }) => {
  test.setTimeout(60000);
  // 用 Redis 连接：打开不弹指纹确认框，不会挡住后面的双击
  const N = 8;
  for (let i = 0; i < N; i++) {
    await page.getByTitle("新建连接").click();
    const dlg = page.getByRole("dialog");
    await dlg.locator("select").first().selectOption("redis");
    await dlg.getByPlaceholder("例如：生产-订单库").fill(`very-long-connection-name-${i}`);
    await dlg.getByPlaceholder("IP 或域名").fill(`h${i}.local`);
    await dlg.getByRole("button", { name: "保存" }).click();
    await expect(dlg).toBeHidden();
  }
  for (let i = 0; i < N; i++) await page.getByRole("treeitem", { name: new RegExp(`very-long-connection-name-${i}$`) }).dblclick();
  const tabs = page.getByRole("tab");
  await expect(tabs).toHaveCount(N);
  const bar = page.getByRole("tablist");
  const scroll = await bar.evaluate((e) => ({ sw: e.scrollWidth, cw: e.clientWidth }));
  expect(scroll.sw).toBeLessThanOrEqual(scroll.cw + 1);
  const w = (await tabs.first().boundingBox())!.width;
  expect(w).toBeLessThan(180);
  expect(w).toBeGreaterThanOrEqual(96);
  // 非活动标签不显示关闭按钮（不占标题空间），悬停后出现
  const first = tabs.first();
  await expect(first.getByLabel("关闭标签")).toBeHidden();
  await first.hover();
  await expect(first.getByLabel("关闭标签")).toBeVisible();
  // 标题至少能显示几个字，不是只剩省略号
  const title = await first.locator("span.truncate").evaluate((e) => ({ w: e.getBoundingClientRect().width }));
  expect(title.w).toBeGreaterThan(40);
  await page.screenshot({ path: "e2e/shots/16-many-tabs.png" });
});

test("Redis 进阶：JSON 格式化、新建键、大 key 提示与筛选、右键菜单、批量删除、TTL 倒计时", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  const tree = page.getByRole("tree", { name: "Redis 键" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });

  // JSON 字符串自动格式化显示，提示「JSON 有效」；改坏后提示格式错误；压缩成一行
  await page.getByRole("button", { name: "展开全部键" }).click();
  await item("user:1").click();
  const ta = page.locator("textarea");
  await expect(ta).toHaveValue('{\n  "name": "张三"\n}');
  await expect(page.locator("[data-json-state=valid]")).toBeVisible();
  await page.getByRole("button", { name: "压缩成一行" }).click();
  await expect(ta).toHaveValue('{"name":"张三"}');
  await ta.fill('{"name":');
  await expect(page.locator("[data-json-state=invalid]")).toBeVisible();
  // 内存占用显示
  await expect(page.getByTitle("MEMORY USAGE")).toBeVisible();

  // TTL 倒计时：user:2 为 120s，等 1 秒多应变小
  // （上面把 user:1 的值改坏了没保存：切到别的键之前会先问一句）
  await item("user:2").click();
  await page.getByRole("dialog", { name: "放弃修改？" }).getByRole("button", { name: "放弃修改" }).click();
  const live = page.locator("[data-ttl-live]");
  await expect(live).toHaveText("2m 0s");
  await expect(live).toHaveText("1m 59s", { timeout: 3000 });

  // 大 key：截断提示 + 字段筛选
  await item("big:h").click();
  await expect(page.locator("[data-truncated]")).toContainText("共 5000 项，只显示前 1000 项");
  await page.getByPlaceholder("按字段 / 成员筛选，支持 *").fill("field3");
  await page.keyboard.press("Enter");
  await expect(page.getByRole("cell", { name: "field3", exact: true })).toBeVisible();
  await expect(page.getByRole("cell", { name: "field30", exact: true })).toBeVisible();
  await expect(page.getByRole("cell", { name: "field1", exact: true })).toHaveCount(0);

  // 新建键（Hash，按行填）
  await page.getByRole("button", { name: "新建键" }).click();
  const nk = page.getByRole("dialog", { name: "新建键" });
  await nk.getByPlaceholder("如 user:1001").fill("user:3");
  await nk.locator("select").selectOption("hash");
  await nk.getByLabel("值").fill("name 王五\nage=30");
  await nk.getByPlaceholder("永久").fill("600");
  await nk.getByRole("button", { name: "创建" }).click();
  await expect(nk).toBeHidden();
  await expect(item("user:3")).toBeVisible();
  await expect(page.getByRole("cell", { name: "王五" })).toBeVisible();
  await expect(page.getByRole("cell", { name: "30", exact: true })).toBeVisible();
  // 重名拒绝
  await page.getByRole("button", { name: "新建键" }).click();
  await nk.getByPlaceholder("如 user:1001").fill("user:3");
  await nk.getByLabel("值").fill("x");
  await nk.getByRole("button", { name: "创建" }).click();
  await expect(nk.getByText(/已存在/)).toBeVisible();
  await nk.getByRole("button", { name: "取消" }).click();

  // 键树右键：前缀分组上「删除此前缀下全部键」→ 批量删除预览
  await item("user").click({ button: "right" });
  await page.getByRole("menuitem", { name: /删除此前缀下全部键/ }).click();
  const bulk = page.getByRole("dialog", { name: "按模式批量删除" });
  await expect(bulk.getByText(/匹配 3 个键/)).toBeVisible();
  await expect(bulk.locator("[data-bulk-list]")).toContainText("user:1");
  await expect(bulk.locator("[data-bulk-list]")).toContainText("user:3");
  await bulk.getByRole("button", { name: /删除这 3 个键/ }).click();
  // 删了多少就写在对话框里（原来对话框直接关掉，数字只记在命令行的输出里）
  await expect(bulk.locator("[data-bulk-result]")).toContainText("已删除 3 个键");
  await bulk.getByText("关闭", { exact: true }).click();
  await expect(bulk).toBeHidden();
  await expect(item("user")).toHaveCount(0);
  await expect(item("queue")).toBeVisible();
  const m = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { redisBulkDeleted: string[] } }).__QIMEN_MOCK__);
  expect(m.redisBulkDeleted.sort()).toEqual(["user:1", "user:2", "user:3"]);

  // 批量删除拒绝 *
  await page.getByRole("button", { name: "按模式批量删除" }).click();
  await bulk.getByPlaceholder(/如 session/).fill("*");
  await bulk.getByRole("button", { name: "预览" }).click();
  // 原因显示在对话框里（原来写在被对话框遮住的页面上）
  await expect(bulk.getByRole("alert")).toContainText("不允许用空模式或 *");
  await bulk.getByRole("button", { name: "取消" }).click();

  // 键右键菜单：删除键
  await item("tags").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除键" }).click();
  await page.getByRole("dialog", { name: "删除键" }).getByRole("button", { name: "删除" }).click();
  await expect(item("tags")).toHaveCount(0);
});

test("Redis 生产保护：危险命令先确认再执行", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("prod-cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByText("生产环境（危险操作需二次确认）").click();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /prod-cache/ }).dblclick();
  await expect(page.getByText("生产保护")).toBeVisible();
  await page.getByTitle("命令行").click();
  const input = page.getByPlaceholder(/输入 Redis 命令/);
  await input.fill("FLUSHDB");
  await input.press("Enter");
  const confirm = page.getByRole("dialog", { name: /确认执行危险命令/ });
  await expect(confirm).toContainText("FLUSHDB");
  // 取消：不执行
  await confirm.getByRole("button", { name: "取消" }).click();
  let m = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { redisFlushed?: number } }).__QIMEN_MOCK__);
  expect(m.redisFlushed ?? 0).toBe(0);
  // 再来一次并确认
  await input.press("Enter");
  await confirm.getByRole("button", { name: "执行" }).click();
  await expect(page.getByText("OK", { exact: true })).toBeVisible();
  m = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { redisFlushed?: number } }).__QIMEN_MOCK__);
  expect(m.redisFlushed).toBe(1);
  await expect(page.getByRole("tree", { name: "Redis 键" })).toContainText("这个库是空的");
});

test("图标按钮：悬停 250ms 显示描述（不依赖系统的慢提示）", async ({ page }) => {
  await page.getByTitle("新建连接").hover();
  const tip = page.getByRole("tooltip");
  await expect(tip).toHaveText("新建连接");
  // 提示显示期间原生 title 被临时移除，避免系统慢提示重复出现；移开后恢复
  await expect(page.locator('button[title="新建连接"]')).toHaveCount(0);
  await page.mouse.move(5, 5);
  await expect(tip).toHaveCount(0);
  await expect(page.locator('button[title="新建连接"]')).toHaveCount(1);
  // 只有 aria-label 的按钮也能提示
  await page.getByRole("button", { name: "导入会话与数据库连接（ssh config / Xshell / MobaXterm / Navicat / DBeaver / DataGrip）" }).hover();
  await expect(page.getByRole("tooltip")).toContainText("导入会话");
});

test("Redis 集群与哨兵：连接表单、测试连接、顶栏标记、集群不显示切库", async ({ page }) => {
  const dlg = page.getByRole("dialog");
  const result = dlg.locator("[data-test-result]");

  // ---- 哨兵 ----
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByRole("combobox", { name: "模式" }).selectOption("sentinel");
  // 表单跟着模式变：地址一栏说明填的是哨兵，默认端口提示 26379，多出「主节点名称」
  await expect(dlg.getByText("哨兵地址")).toBeVisible();
  await expect(dlg.getByText(/填任意一个哨兵的地址/)).toBeVisible();
  await expect(dlg.getByPlaceholder("26379")).toBeVisible();
  await dlg.getByPlaceholder("例如：生产-订单库").fill("sentinel-r");
  await dlg.getByPlaceholder("IP 或域名").fill("s1.local");
  // 没填主节点名称：保存和测试都拦住
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(dlg.getByText("哨兵模式要填主节点名称")).toBeVisible();
  await dlg.getByPlaceholder("mymaster").fill("mymaster");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toContainText("当前主节点 10.0.0.9:6379");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  // 端口没填：按哨兵的默认端口 26379 存，不是 6379
  const saved = (await mock(page)).connections.find((c) => c.name === "sentinel-r")!;
  expect([saved.port, saved.options.mode, saved.options.sentinelMaster]).toEqual([26379, "sentinel", "mymaster"]);
  await page.getByRole("treeitem", { name: /sentinel-r/ }).dblclick();
  const badge = page.locator("[data-redis-mode]").last();
  await expect(badge).toHaveText("哨兵 · 主节点 10.0.0.9:6379");
  // 哨兵模式可以切库
  await expect(page.locator("[data-redis-db]").last()).toBeVisible();

  // ---- 集群 ----
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByRole("combobox", { name: "模式" }).selectOption("cluster");
  await expect(dlg.getByText("任一节点")).toBeVisible();
  await expect(dlg.getByText("填集群里任意一个节点即可，其余节点自动发现")).toBeVisible();
  // 集群没有「默认数据库」「主节点名称」
  await expect(dlg.getByText("默认数据库")).toHaveCount(0);
  await expect(dlg.getByPlaceholder("mymaster")).toHaveCount(0);
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cluster-r");
  await dlg.getByPlaceholder("IP 或域名").fill("c1.local");
  await dlg.getByRole("button", { name: "测试连接" }).click();
  await expect(result).toContainText("集群，3 个主节点");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  expect((await mock(page)).connections.find((c) => c.name === "cluster-r")!.port).toBe(6379);
  await page.getByRole("treeitem", { name: /cluster-r/ }).dblclick();
  const cbadge = page.locator("[data-redis-mode]").last();
  await expect(cbadge).toHaveText("集群 · 3 个主节点");
  await expect(cbadge).toHaveAttribute("title", /10\.0\.0\.1:7000/);
  // 键照常列出；集群只有 db0，切库控件不显示
  await expect(page.getByRole("treeitem", { name: /^user/ }).last()).toBeVisible();
  await expect(page.locator("[data-redis-db]").last()).toBeHidden();
  await page.screenshot({ path: "e2e/shots/29-redis-cluster.png" });

  // 哨兵的主节点名称填错：连接时说出哨兵实际监控的名字
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByRole("combobox", { name: "模式" }).selectOption("sentinel");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("bad-name");
  await dlg.getByPlaceholder("IP 或域名").fill("s1.local");
  await dlg.getByPlaceholder("mymaster").fill("wrong");
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: /bad-name/ }).dblclick();
  await expect(page.getByText(/不认识主节点名称「wrong」，它监控的是：mymaster/)).toBeVisible();
});

test("Redis 监控：INFO 概览（指标换算 / 自动刷新 / 筛选）、慢日志（排序 / 清空）、集群按节点展示", async ({ page }) => {
  const dlg = page.getByRole("dialog");
  const calls = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { redisInfoCalls?: number } }).__QIMEN_MOCK__.redisInfoCalls ?? 0);

  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByText("生产环境（危险操作需二次确认）").click();
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(page.getByText("Redis 7.2.4")).toBeVisible();

  await page.getByRole("button", { name: "监控" }).click();
  const mon = page.locator("[data-redis-monitor]");
  const row = mon.locator("[data-monitor-nodes] tbody tr");
  await expect(row).toHaveCount(1);
  // 原始数值换算成人能读的：运行时间、内存、上限 0 = 不限、键数是各库之和、命中率
  await expect(row).toContainText("r.local:6379");
  await expect(row).toContainText("主（1 个从节点）");
  await expect(row).toContainText("3 天 4 小时");
  await expect(row).toContainText("1.2 MB");
  await expect(row).toContainText("不限");
  await expect(row).toContainText("75.0%");
  const keys = await page.evaluate(() => Object.keys((window as unknown as { __QIMEN_MOCK__: { redisDb: Record<number, object> } }).__QIMEN_MOCK__.redisDb[0]).length);
  await expect(row.locator("td").nth(8)).toHaveText(String(keys + 1));
  // 自动刷新：数值会变；关掉后不再请求
  const first = await row.locator("td").nth(7).textContent();
  await expect.poll(async () => row.locator("td").nth(7).textContent(), { timeout: 8000 }).not.toBe(first);
  await mon.getByText(/自动刷新/).click();
  const frozen = await calls();
  await page.waitForTimeout(3500);
  expect(await calls()).toBe(frozen);
  await mon.getByRole("button", { name: "立即刷新" }).click();
  await expect.poll(calls).toBe(frozen + 1);
  // 全部指标可筛选
  const detail = mon.locator("[data-monitor-detail]");
  await expect(detail).toContainText("mem_fragmentation_ratio");
  await mon.getByPlaceholder("筛选指标，如 memory").fill("uptime");
  await expect(detail).toContainText("uptime_in_seconds");
  await expect(detail).not.toContainText("mem_fragmentation_ratio");
  await mon.getByPlaceholder("筛选指标，如 memory").fill("zzz");
  await expect(detail).toContainText("没有符合的指标");
  await page.screenshot({ path: "e2e/shots/30-redis-monitor.png" });

  // 慢日志：默认按时间，新的在前；点「耗时」按耗时排
  await mon.getByRole("tab", { name: "慢日志" }).click();
  await expect(mon.locator("[data-slow-summary]")).toContainText("服务器记录执行超过 10.0 ms 的命令");
  await expect(mon.locator("[data-slow-summary]")).toContainText("现存 3 条");
  const cmds = () => mon.locator("[data-slowlog] tbody tr td:nth-child(3)").allTextContents();
  expect(await cmds()).toEqual(["GET user:1", "KEYS *", 'SET slow:key "value with space"']);
  await mon.getByRole("columnheader", { name: "耗时" }).click();
  expect(await cmds()).toEqual(["KEYS *", 'SET slow:key "value with space"', "GET user:1"]);
  const durations = await mon.locator("[data-slowlog] tbody tr td:nth-child(2)").allTextContents();
  expect(durations).toEqual(["2.50 s", "120.5 ms", "1.53 ms"]);
  await expect(mon.locator("[data-slowlog] tbody tr").first()).toContainText("10.0.0.6:40000 (worker-1)");
  // 单机不显示「节点」列
  await expect(mon.getByRole("columnheader", { name: "节点" })).toHaveCount(0);
  await page.screenshot({ path: "e2e/shots/31-redis-slowlog.png" });
  // 清空：先确认（生产连接有提示），确认后列表为空，按钮变灰
  await mon.getByRole("button", { name: "清空慢日志" }).click();
  const confirm = page.getByRole("dialog").filter({ hasText: "清空慢日志？" });
  await expect(confirm).toContainText("这是生产环境的连接");
  await confirm.getByRole("button", { name: "取消" }).click();
  expect(await cmds()).toHaveLength(3);
  await mon.getByRole("button", { name: "清空慢日志" }).click();
  await confirm.getByRole("button", { name: "清空", exact: true }).click();
  await expect(mon.getByText("没有慢日志")).toBeVisible();
  await expect(mon.getByRole("button", { name: "清空慢日志" })).toBeDisabled();
  const resets = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { redisSlowResets: { confirmed: boolean }[] } }).__QIMEN_MOCK__.redisSlowResets);
  expect(resets).toEqual([{ confirmed: true }]);
  await page.keyboard.press("Escape");
  await expect(mon).toBeHidden();

  // 集群：每个主节点一行；取不到的节点单独标出，不影响其他；有合计
  await page.evaluate(() => delete (window as unknown as { __QIMEN_MOCK__: { redisSlow?: unknown } }).__QIMEN_MOCK__.redisSlow);
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByRole("combobox", { name: "模式" }).selectOption("cluster");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cluster-r");
  await dlg.getByPlaceholder("IP 或域名").fill("c1.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: /cluster-r/ }).dblclick();
  await expect(page.locator("[data-redis-mode]").last()).toHaveText("集群 · 3 个主节点");
  await page.getByRole("button", { name: "监控" }).last().click();
  await expect(row).toHaveCount(3);
  await expect(row.nth(2)).toContainText("取不到：连接被对方中断");
  await expect(row.nth(1)).toContainText("1.00 GB");
  await expect(mon.locator("[data-monitor-sum]")).toContainText("合计：内存 2.4 MB");
  // 点第二行：下面的全部指标换成它的
  await expect(mon.getByText("全部指标 · 10.0.0.1:7000")).toBeVisible();
  await row.nth(1).click();
  await expect(mon.getByText("全部指标 · 10.0.0.2:7001")).toBeVisible();
  await mon.getByRole("tab", { name: "慢日志" }).click();
  await expect(mon.getByRole("columnheader", { name: "节点" })).toBeVisible();
  await expect(mon.getByText("10.0.0.3:7002：连接被对方中断")).toBeVisible();
  await expect(mon.locator("[data-slowlog] tbody tr").first()).toContainText("10.0.0.1:7000");
});

test("Redis 值解码：二进制值不能当文本改、解码查看（自动 / 换格式 / 失败原因）、集合里的值也能解码", async ({ page }) => {
  type M = { redisDb: Record<number, Record<string, { type: string; value: unknown; ttl: number }>>; redisDecodes?: { data: unknown; format: string }[] };
  const dlg = page.getByRole("dialog");
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(page.getByText("Redis 7.2.4")).toBeVisible();
  // 放进两个二进制的值：一个字符串键，一个 hash 的字段值
  await page.evaluate(() => {
    const d = (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.redisDb[0];
    d["blob"] = { type: "string", value: { $binaryHex: "1f8b0800aabbccdd" }, ttl: -1 };
    d["packed"] = { type: "hash", value: ["plain", "hello", "bin", { $binaryHex: "81a26964cd03e8" }], ttl: -1 };
  });
  await page.getByRole("button", { name: "刷新" }).last().click();
  const tree = page.getByRole("tree", { name: "Redis 键" });

  // 二进制的字符串：不出现文本框和保存按钮（按文本保存会写坏），给出解码入口
  await tree.getByRole("treeitem", { name: "blob", exact: true }).click();
  const bin = page.locator("[data-binary-value]");
  await expect(bin).toContainText("这个值是二进制（8 字节）");
  await expect(page.getByTitle(/MEMORY USAGE/)).toHaveText("占用 192 B");
  await expect(page.locator("textarea")).toHaveCount(0);
  // 保存值的按钮没有了（设过期时间的那个叫「应用」，只改过期时间，不碰值）
  await expect(page.getByRole("button", { name: "保存" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "应用", exact: true })).toHaveCount(1);
  await bin.getByRole("button", { name: "解码查看" }).click();
  const dec = page.locator("[data-decode]");
  // 自动识别：gzip 里包着 JSON
  await expect(dec.locator("[data-decode-steps]")).toHaveText("8 字节 · gzip → JSON");
  await expect(dec.locator("pre")).toContainText('"from": "gzip"');
  // 换成十六进制
  await dec.locator("select").selectOption("hex");
  await expect(dec.locator("pre")).toContainText("1f 8b 08 00 aa bb cc dd");
  // 换成解不了的格式：说明原因，不显示旧结果
  await dec.locator("select").selectOption("msgpack");
  await expect(dec.locator("[data-decode-error]")).toContainText("不能按 MsgPack 解码");
  await expect(dec.locator("pre")).toHaveCount(0);
  await expect(dlg.getByRole("button", { name: "复制解码结果" })).toBeDisabled();
  await dec.locator("select").selectOption("auto");
  await expect(dec.locator("pre")).toContainText('"from": "gzip"');
  await page.screenshot({ path: "e2e/shots/32-redis-decode.png" });
  // 发给后端的是原始的二进制，不是界面上的文本
  const sent = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.redisDecodes!.map((d) => [JSON.stringify(d.data), d.format]));
  expect(sent[0]).toEqual(['{"$binaryHex":"1f8b0800aabbccdd"}', "auto"]);
  await dlg.getByText("关闭", { exact: true }).click();
  await expect(dec).toBeHidden();

  // 普通字符串也有解码入口（JSON 自动排版）
  await tree.getByRole("treeitem", { name: "user", exact: true }).click();
  await tree.getByRole("treeitem", { name: "user:1", exact: true }).click();
  await expect(page.locator("textarea")).toBeVisible();
  await expect(page.getByRole("button", { name: "保存" })).toHaveCount(1);
  await page.getByRole("button", { name: "解码查看" }).click();
  await expect(dec.locator("[data-decode-steps]")).toContainText("JSON");
  await expect(dec.locator("pre")).toContainText('"name": "张三"');
  await dlg.getByText("关闭", { exact: true }).click();

  // hash：二进制的字段值不再显示成 [object Object]；它不能「修改」，但能解码
  await tree.getByRole("treeitem", { name: "packed", exact: true }).click();
  const rows = page.locator("table tbody tr");
  const binRow = rows.filter({ hasText: "bin" }).filter({ hasText: "$binaryHex" });
  await expect(binRow).toHaveCount(1);
  await expect(page.getByText("[object Object]")).toHaveCount(0);
  await expect(binRow.getByTitle("修改此项")).toHaveCount(0);
  await expect(rows.filter({ hasText: "plain" }).getByTitle("修改此项")).toHaveCount(1);
  await binRow.getByTitle("解码查看").click();
  await expect(dec.locator("[data-decode-steps]")).toHaveText("7 字节 · MsgPack");
  await expect(dec.locator("pre")).toContainText('"id": 1000');
  await expect(dlg).toContainText("解码查看 · packed · bin");
  const last = await page.evaluate(() => JSON.stringify((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.redisDecodes!.at(-1)!.data));
  expect(last).toBe('{"$binaryHex":"81a26964cd03e8"}');
});

test("Redis 发布 / 订阅：订阅频道和模式、实时消息、点开解码、丢弃计数、断开提示、发布、关闭即停止", async ({ page }) => {
  type M = { redisSubs?: Record<string, { channels: string[]; patterns: string[] }> };
  const subs = () => page.evaluate(() => Object.values((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.redisSubs ?? {}));
  const sim = (fn: string, ...args: unknown[]) => page.evaluate(([f, a]) => (window as unknown as { __QIMEN_PUBSUB__: Record<string, (...x: unknown[]) => unknown> }).__QIMEN_PUBSUB__[f as string](...(a as unknown[])), [fn, args] as const);
  const dlg = page.getByRole("dialog");
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(page.getByText("Redis 7.2.4")).toBeVisible();

  await page.getByRole("button", { name: "发布订阅" }).click();
  const ps = page.locator("[data-redis-pubsub]");
  const status = ps.locator("[data-pubsub-status]");
  const msgs = ps.locator("[data-pubsub-messages] tbody tr");
  await expect(status).toContainText("没有在订阅");
  // 没填频道
  await ps.getByRole("button", { name: "订阅", exact: true }).click();
  await expect(ps.getByText("请填写要订阅的频道")).toBeVisible();
  // 服务器拒绝（没权限）：显示原因，不进入订阅状态
  const input = ps.getByPlaceholder(/频道，多个用空格或逗号分开/);
  await input.fill("denied");
  await input.press("Enter");
  await expect(ps.getByText(/NOPERM/)).toBeVisible();
  await expect(status).toContainText("没有在订阅");

  // 一个频道 + 一个模式（带 * 的自动按模式订阅）
  await input.fill("news, order:*");
  await input.press("Enter");
  await expect(status).toContainText("正在订阅：news、order:*");
  expect(await subs()).toEqual([expect.objectContaining({ channels: ["news"], patterns: ["order:*"] })]);
  await expect(input).toBeDisabled();
  await expect(ps.getByText("等待消息…")).toBeVisible();

  // 别的客户端发来的消息：新的在上面；模式匹配的带上模式；没订阅的频道收不到
  await sim("publish", "news", "first");
  await sim("publish", "order:42", '{"id":42,"paid":true}');
  await sim("publish", "other", "ignored");
  await sim("publish", "news", { $binaryHex: "1f8b0800aabb" });
  await expect(msgs).toHaveCount(3);
  await expect(msgs.nth(0)).toContainText("0x1f8b0800aabb");
  await expect(msgs.nth(1)).toContainText("order:42");
  await expect(msgs.nth(1)).toContainText("order:*");
  await expect(msgs.nth(2)).toContainText("first");
  await expect(status).toContainText("已收到 3 条");
  // 点一行：看完整内容并解码（JSON 自动排版；二进制按识别结果）
  await msgs.nth(1).click();
  const dec = page.locator("[data-decode]");
  await expect(dec.locator("pre")).toContainText('"paid": true');
  await page.getByRole("dialog").filter({ hasText: "解码查看" }).getByText("关闭", { exact: true }).click();
  await msgs.nth(0).click();
  await expect(dec.locator("[data-decode-steps]")).toContainText("gzip → JSON");
  await page.getByRole("dialog").filter({ hasText: "解码查看" }).getByText("关闭", { exact: true }).click();
  await expect(dec).toBeHidden();

  // 自己发布：发布到的频道默认是订阅的那个；显示送达了几个订阅者，自己也收到
  await expect(ps.getByPlaceholder("频道", { exact: true })).toHaveValue("news");
  await ps.getByPlaceholder("消息内容").fill("hello from qimen");
  await ps.getByPlaceholder("消息内容").press("Enter");
  await expect(ps.locator("[data-pubsub-result]")).toHaveText("已送达 1 个订阅者");
  await expect(msgs).toHaveCount(4);
  await expect(msgs.nth(0)).toContainText("hello from qimen");
  await ps.getByPlaceholder("频道", { exact: true }).fill("nobody");
  await ps.getByRole("button", { name: "发送" }).click();
  await expect(ps.locator("[data-pubsub-result]")).toContainText("没有订阅者收到");

  // 来得太快被丢弃：如实显示丢了多少
  await sim("drop", 1200);
  await expect(status).toContainText("因来得太快丢弃了 1,200 条");
  await page.screenshot({ path: "e2e/shots/33-redis-pubsub.png" });

  // 停止订阅：之后的消息不再显示；可以改频道重新订阅
  await ps.getByRole("button", { name: "停止订阅" }).click();
  await expect(status).toContainText("没有在订阅");
  expect(await subs()).toEqual([]);
  await sim("publish", "news", "after stop");
  await expect(msgs).toHaveCount(4);
  await expect(input).toBeEnabled();
  // 清空列表
  await ps.getByRole("button", { name: "清空列表" }).click();
  await expect(msgs).toHaveCount(0);
  await expect(status).toContainText("已收到 0 条");

  // 订阅连接断开：红字说明，状态回到「没有在订阅」，不会悄悄重连
  await input.fill("news");
  await input.press("Enter");
  await expect(status).toContainText("正在订阅：news");
  await sim("close", "订阅连接已断开（期间的消息收不到了），需要的话请重新订阅");
  await expect(ps.locator("[data-pubsub-closed]")).toContainText("订阅连接已断开");
  await expect(status).toContainText("没有在订阅");
  // 重新订阅后提示消失
  await input.press("Enter");
  await expect(status).toContainText("正在订阅：news");
  await expect(ps.locator("[data-pubsub-closed]")).toHaveCount(0);

  // 关掉面板：订阅随之停止
  expect(await subs()).toHaveLength(1);
  // 还订阅着：第一下 Esc 只提醒（关掉 = 停止订阅，收到的消息也没了），订阅还在
  await page.keyboard.press("Escape");
  await expect(page.locator("[data-close-armed]")).toContainText("还订阅着");
  await expect(ps).toBeVisible();
  expect(await subs()).toHaveLength(1);
  await page.keyboard.press("Escape");
  await expect(ps).toBeHidden();
  await expect.poll(subs).toEqual([]);
});

test("Redis 连接表单：TLS 选项（校验级别 / CA / 客户端证书）", async ({ page }) => {
  const dlg = page.getByRole("dialog");
  await page.getByTitle("新建连接").click();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("tls-r");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  // 没勾 TLS 时不出现证书相关的选项
  await expect(dlg.getByText("证书校验")).toHaveCount(0);
  await dlg.getByText("使用 TLS 连接").click();
  const verify = dlg.getByRole("combobox", { name: /证书校验/ });
  await expect(verify).toHaveValue("full");
  await expect(dlg.getByPlaceholder("/path/to/ca.crt")).toBeVisible();
  // 「不校验」：给出风险说明，CA 一栏不再需要
  await verify.selectOption("none");
  await expect(dlg.getByText(/防不了中间人/)).toBeVisible();
  await expect(dlg.getByPlaceholder("/path/to/ca.crt")).toHaveCount(0);
  await verify.selectOption("chain");
  await dlg.getByPlaceholder("/path/to/ca.crt").fill("/etc/ssl/my-ca.crt");
  // 客户端证书和私钥要成对
  await dlg.getByPlaceholder(/客户端证书 client.crt/).fill("/etc/ssl/client.crt");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByText("客户端证书和客户端私钥要一起填（或者都不填）")).toBeVisible();
  await dlg.getByPlaceholder(/客户端私钥 client.key/).fill("/etc/ssl/client.key");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  const saved = (await mock(page)).connections.find((c) => c.name === "tls-r")!;
  expect(saved.options).toMatchObject({ tls: true, tlsVerify: "chain", tlsCaPath: "/etc/ssl/my-ca.crt", tlsCertPath: "/etc/ssl/client.crt", tlsKeyPath: "/etc/ssl/client.key" });
});

// ---------------- 撰写栏 / 同步键盘输入 / 命令片段 ----------------

type WriteLog = { sessionIds: string[]; sshWriteLog?: { sessionId: string; data: string }[] };
/** 每个会话各收到了什么（按建立连接的先后排列） */
const received = (page: Page) =>
  page.evaluate(() => {
    const m = (window as unknown as { __QIMEN_MOCK__: WriteLog }).__QIMEN_MOCK__;
    const by: Record<string, string> = {};
    for (const w of m.sshWriteLog ?? []) by[w.sessionId] = (by[w.sessionId] ?? "") + w.data;
    return m.sessionIds.map((id) => by[id] ?? "");
  });
const clearReceived = (page: Page) => page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: WriteLog }).__QIMEN_MOCK__.sshWriteLog = []));

test("撰写栏：发到当前窗格 / 当前标签 / 所有终端；同步键盘输入有醒目标记，关掉撰写栏即停止", async ({ page }) => {
  // 三个会话：a 和 b 并在同一个标签里，c 单独一个标签
  await quickConnect(page, "a.local");
  await quickConnect(page, "b.local");
  await page.locator('[data-pane-id][data-tab-id]:visible button[aria-label="左右分屏"]').click();
  await page.getByRole("menu").getByRole("menuitem", { name: /a\.local/ }).click();
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(2);
  await quickConnect(page, "c.local");
  await page.getByRole("tab", { name: /b\.local（2）/ }).click();
  await expect(connectedVisible(page)).toHaveCount(2);

  // 打开撰写栏：默认发到当前标签的所有窗格
  const bar = page.locator("[data-compose-bar]");
  await expect(bar).toHaveCount(0);
  await page.getByRole("button", { name: "撰写栏" }).click();
  const input = bar.getByLabel("要发送的命令");
  await expect(input).toBeFocused();
  const note = bar.locator("[data-compose-note]");
  await expect(note).toHaveText("会发到 2 个终端");
  await input.fill("uptime");
  await input.press("Enter");
  await expect(note).toHaveText("已发送到 2 个终端");
  await expect(input).toHaveValue("");
  expect(await received(page)).toEqual(["uptime\r", "uptime\r", ""]);

  // 当前窗格：只有一个会话收到
  await clearReceived(page);
  await bar.locator("select").selectOption("pane");
  await expect(note).toHaveText("会发到 1 个终端");
  await input.fill("whoami");
  await input.press("Enter");
  await expect(note).toHaveText("已发送到 1 个终端");
  expect((await received(page)).filter((x) => x === "whoami\r")).toHaveLength(1);
  expect((await received(page)).filter((x) => x === "")).toHaveLength(2);

  // 所有终端（包括别的标签里的）；多行：Shift+回车换行，发送时每行后面一个回车
  await clearReceived(page);
  await bar.locator("select").selectOption("all");
  await expect(note).toHaveText("会发到 3 个终端");
  await input.fill("cd /tmp");
  await input.press("Shift+Enter");
  await page.keyboard.type("ls -l");
  await expect(input).toHaveValue("cd /tmp\nls -l");
  await bar.getByRole("button", { name: "发送" }).click();
  await expect(note).toHaveText("已发送到 3 个终端");
  expect(await received(page)).toEqual(["cd /tmp\rls -l\r", "cd /tmp\rls -l\r", "cd /tmp\rls -l\r"]);
  // 空的不发
  await clearReceived(page);
  await input.fill("   ");
  await input.press("Enter");
  expect(await received(page)).toEqual(["", "", ""]);
  await input.fill("");

  // 同步键盘输入：范围内的窗格标红，撰写栏变红并写明发到几个终端
  await expect(page.locator("[data-broadcasting]")).toHaveCount(0);
  await bar.getByLabel("同步键盘输入").check();
  await expect(page.locator("[data-broadcasting]:visible")).toHaveCount(2);
  await expect(page.locator("[data-broadcasting]:visible").first()).toContainText("同步输入中");
  await expect(note).toContainText("正在同步键盘输入");
  await expect(note).toContainText("3 个终端");
  await page.screenshot({ path: "e2e/shots/34-compose-live.png" });
  // 在一个终端里敲键：三个会话都收到
  await page.locator(".xterm:visible").first().click();
  await page.keyboard.type("ls");
  await page.keyboard.press("Enter");
  await expect.poll(() => received(page)).toEqual(["ls\r", "ls\r", "ls\r"]);
  // 范围改成当前标签：别的标签里的 c 不再收到
  await clearReceived(page);
  await bar.locator("select").selectOption("tab");
  await expect(bar.getByLabel("同步键盘输入")).toBeChecked();
  await page.locator(".xterm:visible").first().click();
  await page.keyboard.type("x");
  await expect.poll(() => received(page)).toEqual(["x", "x", ""]);
  // 范围改成当前窗格：同步自动关掉（没有别的终端可同步）
  await bar.locator("select").selectOption("pane");
  await expect(bar.getByLabel("同步键盘输入")).not.toBeChecked();
  await expect(bar.getByLabel("同步键盘输入")).toBeDisabled();
  await expect(page.locator("[data-broadcasting]")).toHaveCount(0);

  // 关掉撰写栏：同步一定停止（看不到开关时不能还在往别的终端发）
  await bar.locator("select").selectOption("all");
  await bar.getByLabel("同步键盘输入").check();
  await expect(page.locator("[data-broadcasting]:visible")).toHaveCount(2);
  await bar.getByRole("button", { name: "关闭撰写栏" }).click();
  await expect(bar).toHaveCount(0);
  await expect(page.locator("[data-broadcasting]")).toHaveCount(0);
  await clearReceived(page);
  await page.locator(".xterm:visible").first().click();
  await page.keyboard.type("y");
  await expect.poll(async () => (await received(page)).filter((x) => x === "y").length).toBe(1);
  expect((await received(page)).filter((x) => x === "")).toHaveLength(2);
  // 重新打开时同步是关着的；Esc 也能关掉撰写栏
  await page.getByRole("button", { name: "撰写栏" }).click();
  await expect(bar.getByLabel("同步键盘输入")).not.toBeChecked();
  await bar.getByLabel("要发送的命令").press("Escape");
  await expect(bar).toHaveCount(0);

  // 终端自己回给程序的应答不转发（否则别的终端里会出现乱码）；用户按的键要转发
  const rules = await page.evaluate(() => {
    const b = (window as unknown as { __QIMEN_BROADCAST__: { isTerminalReport: (s: string) => boolean; toWire: (s: string) => string } }).__QIMEN_BROADCAST__;
    const E = "\u001b";
    return {
      reports: [`${E}[?1;2c`, `${E}[>0;276;0c`, `${E}[24;80R`, `${E}[0n`, `${E}[I`, `${E}[O`, `${E}]11;rgb:0000/0000/0000\u0007`, `${E}]10;rgb:ffff/ffff/ffff${E}\\`, `${E}P1$r0m${E}\\`, `${E}[<0;10;5M`, `${E}[<0;10;5m`, `${E}[M !!`].map(b.isTerminalReport),
      keys: ["a", "\r", "\u0003", `${E}`, `${E}[A`, `${E}OA`, `${E}[15~`, `${E}[1;5C`, `${E}b`, `${E}[200~pasted text${E}[201~`, "中文", `${E}[Z`].map(b.isTerminalReport),
      wire: [b.toWire("a"), b.toWire("a\r\nb\n\n"), b.toWire("  x  "), b.toWire("a\n\nb")],
    };
  });
  expect(rules.reports.every(Boolean)).toBe(true);
  expect(rules.keys.some(Boolean)).toBe(false);
  expect(rules.wire).toEqual(["a\r", "a\rb\r", "  x  \r", "a\r\rb\r"]);
});

test("撰写栏：发到多个终端且含生产环境时先确认；同步键盘输入同理", async ({ page }) => {
  await quickConnect(page, "a.local");
  // 一个标了「生产环境」的已保存连接
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("prod-web");
  await dlg.getByPlaceholder("IP 或域名").fill("p.local");
  await dlg.getByText("生产环境（危险操作需二次确认）").click();
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: /prod-web/ }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(connectedVisible(page)).toHaveCount(1);

  await page.getByRole("button", { name: "撰写栏" }).click();
  const bar = page.locator("[data-compose-bar]");
  const input = bar.getByLabel("要发送的命令");
  // 只发到生产这一个终端：不用确认（和直接在终端里敲一样）
  await input.fill("uptime");
  await input.press("Enter");
  await expect(bar.locator("[data-compose-note]")).toHaveText("已发送到 1 个终端");
  expect(await received(page)).toEqual(["", "uptime\r"]);

  // 发到所有终端（2 个，其中 1 个生产）：先确认；取消就不发，输入框里的内容还在
  await clearReceived(page);
  await bar.locator("select").selectOption("all");
  await input.fill("systemctl restart nginx");
  await input.press("Enter");
  const confirm = page.getByRole("dialog").filter({ hasText: "发送到多个终端（含生产环境）" });
  await expect(confirm).toContainText("同时发到 2 个终端，其中 1 个是生产环境");
  await expect(confirm).toContainText("systemctl restart nginx");
  await confirm.getByRole("button", { name: "取消" }).click();
  expect(await received(page)).toEqual(["", ""]);
  await expect(input).toHaveValue("systemctl restart nginx");
  await bar.getByRole("button", { name: "发送" }).click();
  await confirm.getByRole("button", { name: "继续" }).click();
  await expect(bar.locator("[data-compose-note]")).toHaveText("已发送到 2 个终端");
  expect(await received(page)).toEqual(["systemctl restart nginx\r", "systemctl restart nginx\r"]);
  await expect(input).toHaveValue("");

  // 同步键盘输入：范围里有生产环境时，打开前先确认
  await bar.getByLabel("同步键盘输入").click();
  const live = page.getByRole("dialog").filter({ hasText: "同步键盘输入（含生产环境）" });
  await expect(live).toContainText("其中 1 个是生产环境");
  await live.getByRole("button", { name: "取消" }).click();
  await expect(bar.getByLabel("同步键盘输入")).not.toBeChecked();
  await bar.getByLabel("同步键盘输入").click();
  await live.getByRole("button", { name: "继续" }).click();
  await expect(bar.getByLabel("同步键盘输入")).toBeChecked();
});

test("命令片段：新建 / 重名 / 编辑 / 删除；点一下填进输入框，发送按钮直接发", async ({ page }) => {
  await quickConnect(page, "a.local");
  await page.getByRole("button", { name: "撰写栏" }).click();
  const bar = page.locator("[data-compose-bar]");
  const input = bar.getByLabel("要发送的命令");
  const menu = page.locator("[data-snippets]");
  const mgr = page.locator("[data-snippet-manager]");
  const dlg = page.getByRole("dialog");

  await bar.getByRole("button", { name: "片段" }).click();
  await expect(menu).toContainText("还没有片段");
  // 输入框是空的：没有「存为片段」这一项
  await expect(menu.getByRole("menuitem", { name: /把输入框里的内容存为片段/ })).toHaveCount(0);
  await menu.getByRole("menuitem", { name: "管理片段…" }).click();
  await expect(mgr).toContainText("还没有片段");

  // 新建一个多行的片段
  await dlg.getByRole("button", { name: "新建片段" }).click();
  await expect(dlg.getByRole("button", { name: "保存" })).toBeDisabled();
  await dlg.getByPlaceholder("例如：看磁盘占用").fill("看日志");
  await dlg.getByLabel("片段内容").fill("cd /var/log\ntail -n 20 app.log");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(mgr.locator("[data-snippet]")).toHaveCount(1);
  // 重名：说明原因，停在编辑页
  await dlg.getByRole("button", { name: "新建片段" }).click();
  await dlg.getByPlaceholder("例如：看磁盘占用").fill("看日志");
  await dlg.getByLabel("片段内容").fill("x");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(mgr.getByText("已经有一个叫「看日志」的片段")).toBeVisible();
  await dlg.getByPlaceholder("例如：看磁盘占用").fill("看负载");
  await dlg.getByLabel("片段内容").fill("uptime");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(mgr.locator("[data-snippet]")).toHaveCount(2);
  // 编辑
  await mgr.getByRole("button", { name: "编辑「看负载」" }).click();
  await expect(dlg.getByLabel("片段内容")).toHaveValue("uptime");
  await dlg.getByLabel("片段内容").fill("uptime; w");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(mgr.locator('[data-snippet="看负载"]')).toContainText("uptime; w");
  await dlg.getByRole("button", { name: "完成" }).click();
  await expect(mgr).toHaveCount(0);

  // 点片段：只填进输入框，不发送；回车才发，多行逐行执行
  await clearReceived(page);
  await bar.getByRole("button", { name: "片段" }).click();
  await expect(menu.getByRole("menuitem")).toHaveCount(3); // 两个片段 + 「管理片段…」
  await menu.getByRole("menuitem", { name: /看日志/ }).click();
  await expect(input).toHaveValue("cd /var/log\ntail -n 20 app.log");
  await expect(input).toBeFocused();
  expect(await received(page)).toEqual([""]);
  await input.press("Enter");
  expect(await received(page)).toEqual(["cd /var/log\rtail -n 20 app.log\r"]);
  // 右边的发送按钮：直接发，不动输入框
  await clearReceived(page);
  await input.fill("draft");
  await bar.getByRole("button", { name: "片段" }).click();
  await page.getByRole("button", { name: "直接发送「看负载」" }).click();
  await expect.poll(() => received(page)).toEqual(["uptime; w\r"]);
  await expect(input).toHaveValue("draft");
  await page.keyboard.press("Escape");

  // 把输入框里的内容存为片段
  await input.fill("df -h");
  await bar.getByRole("button", { name: "片段" }).click();
  await menu.getByRole("menuitem", { name: /把输入框里的内容存为片段/ }).click();
  await expect(dlg.getByLabel("片段内容")).toHaveValue("df -h");
  await dlg.getByPlaceholder("例如：看磁盘占用").fill("磁盘");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(mgr.locator("[data-snippet]")).toHaveCount(3);
  // 删除
  await mgr.getByRole("button", { name: "删除「看日志」" }).click();
  // 删了找不回来：先问一句（原来点一下就没了）
  const delSnippet = page.getByRole("dialog", { name: "删除片段" });
  await expect(delSnippet).toContainText("删除片段「看日志」？");
  await delSnippet.getByRole("button", { name: "删除" }).click();
  await expect(delSnippet).toBeHidden();
  await expect(mgr.locator("[data-snippet]")).toHaveCount(2);
  await page.screenshot({ path: "e2e/shots/35-snippets.png" });
  await dlg.getByRole("button", { name: "完成" }).click();
  const names = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { snippets: { name: string; content: string }[] } }).__QIMEN_MOCK__.snippets.map((s) => [s.name, s.content]));
  expect(names.sort()).toEqual([["看负载", "uptime; w"], ["磁盘", "df -h"]].sort());
});

test("标签右键菜单：关闭 / 关闭其他 / 左侧 / 右侧 / 全部；关多个连着的会话只问一次", async ({ page }) => {
  for (const h of ["a.local", "b.local", "c.local", "d.local"]) await quickConnect(page, h);
  const tab = (h: string) => page.getByRole("tab", { name: new RegExp(h.replace(".", "\\.")) });
  // 标签上的文字前面带着类型图标里的「>_」，只取主机名
  const names = async () => (await page.getByRole("tab").allTextContents()).map((s) => s.match(/[a-z]\.local/)?.[0]);
  const menu = async (h: string, item: string) => {
    await tab(h).click({ button: "right" });
    await page.getByRole("menuitem", { name: item, exact: true }).click();
  };
  expect(await names()).toEqual(["a.local", "b.local", "c.local", "d.local"]);

  // 最左边的没有「左侧」可关，最右边的没有「右侧」可关
  await tab("a.local").click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "关闭左侧标签" })).toBeDisabled();
  await expect(page.getByRole("menuitem", { name: "关闭右侧标签" })).toBeEnabled();
  await page.screenshot({ path: "e2e/shots/tab-menu.png" });
  await page.keyboard.press("Escape");

  // 关闭右侧：两个连着的会话只问一次；取消 = 一个都不关
  await menu("b.local", "关闭右侧标签");
  const many = page.getByRole("dialog", { name: "关闭多个标签" });
  await expect(many).toContainText("要关闭 2 个标签，其中 2 个的 SSH 会话还连着");
  await many.getByRole("button", { name: "取消" }).click();
  await expect(page.getByRole("tab")).toHaveCount(4);
  await menu("b.local", "关闭右侧标签");
  await many.getByRole("button", { name: "全部关闭" }).click();
  expect(await names()).toEqual(["a.local", "b.local"]);
  // 当前标签（d）被关掉了：切到剩下的里面离它最近的
  await expect(tab("b.local")).toHaveAttribute("aria-selected", "true");

  // 关闭左侧：只关一个时和点叉号一样，问的是「关闭会话」
  await menu("b.local", "关闭左侧标签");
  await page.getByRole("dialog", { name: "关闭会话" }).getByText("关闭", { exact: true }).click();
  expect(await names()).toEqual(["b.local"]);

  // 关闭其他：留下右键的那个，并停在它上面
  for (const h of ["e.local", "f.local"]) await quickConnect(page, h);
  await expect(tab("f.local")).toHaveAttribute("aria-selected", "true");
  await menu("e.local", "关闭其他标签");
  await many.getByRole("button", { name: "全部关闭" }).click();
  expect(await names()).toEqual(["e.local"]);
  await expect(tab("e.local")).toHaveAttribute("aria-selected", "true");
  // 只剩一个时「关闭其他」点不了
  await tab("e.local").click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "关闭其他标签" })).toBeDisabled();
  await page.keyboard.press("Escape");

  // 右键菜单里的「关闭」= 关这一个
  await quickConnect(page, "g.local");
  await menu("e.local", "关闭");
  await page.getByRole("dialog", { name: "关闭会话" }).getByText("关闭", { exact: true }).click();
  expect(await names()).toEqual(["g.local"]);

  // 关闭全部
  await quickConnect(page, "h.local");
  await menu("g.local", "关闭全部标签");
  await expect(many).toContainText("要关闭 2 个标签");
  await many.getByRole("button", { name: "全部关闭" }).click();
  await expect(page.getByRole("tab")).toHaveCount(0);
});

test("标签右键菜单：没有连着的会话时关多个不用确认", async ({ page }) => {
  // Redis 标签不算「连着的 SSH 会话」
  for (const name of ["r1", "r2", "r3"]) {
    await page.getByTitle("新建连接").click();
    const dlg = page.getByRole("dialog");
    await dlg.locator("select").first().selectOption("redis");
    await dlg.getByPlaceholder("例如：生产-订单库").fill(name);
    await dlg.getByPlaceholder("IP 或域名").fill("10.0.0.1");
    await dlg.getByRole("button", { name: "保存" }).click();
    await expect(dlg).toBeHidden();
    await page.getByRole("treeitem", { name: new RegExp(name) }).dblclick();
  }
  await expect(page.getByRole("tab")).toHaveCount(3);
  await page.getByRole("tab", { name: /r2/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "关闭其他标签" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByRole("tab")).toHaveCount(1);
  await expect(page.getByRole("tab", { name: /r2/ })).toHaveAttribute("aria-selected", "true");
});

test("Redis：保存 String 不改写大数字、不动过期时间，按原来的一行写回去；有没保存的修改时切键 / 关标签先问；列表筛选后改、删的是点的那一行", async ({ page }) => {
  type R = { redisSets?: { key: string; value: string; ttl: number | null; keepTtl: boolean }[]; redisDb: Record<number, Record<string, { type: string; value: unknown; ttl: number }>> };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__);
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(page.getByText("Redis 7.2.4")).toBeVisible();
  // 一行的 JSON：超过 2^53 的整数、0.10、空数组、字符串里带逗号冒号和转义的引号
  const RAW = '{"orderId":1234567890123456789,"price":0.10,"tags":[],"note":"a\\"b, c: d"}';
  await page.evaluate((raw) => {
    const d = (window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__.redisDb[0];
    d["orderjson"] = { type: "string", value: raw, ttl: 120 };
    d["qlist"] = { type: "list", value: ["a", "b1", "c", "b2"], ttl: -1 };
  }, RAW);
  await page.getByRole("button", { name: "刷新" }).first().click();
  const tree = page.getByRole("tree", { name: "Redis 键" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await item("orderjson").click();
  const ta = page.locator("textarea");
  const SHOWN = '{\n  "orderId": 1234567890123456789,\n  "price": 0.10,\n  "tags": [],\n  "note": "a\\"b, c: d"\n}';
  // 排了版方便看，但数字一个字符都没变（原来 orderId 会变成 …6800、0.10 变成 0.1）
  await expect(ta).toHaveValue(SHOWN);
  await expect(page.locator("[data-json-oneline]")).toBeVisible();
  await expect(page.locator("[data-redis-dirty]")).toHaveCount(0);
  const save = page.getByRole("button", { name: /保存/ }).last();

  // 什么都没改就保存：写回去的和原来一字不差，过期时间不动
  await save.click();
  await expect.poll(async () => (await m()).redisSets?.length).toBe(1);
  expect((await m()).redisSets!.at(-1)).toEqual({ key: "orderjson", value: RAW, ttl: null, keepTtl: true });
  expect((await m()).redisDb[0].orderjson.ttl).toBe(120);

  // 改一个字段：其余的原样，仍然是一行
  await ta.fill(SHOWN.replace("0.10", "0.25"));
  await expect(page.locator("[data-redis-dirty]")).toBeVisible();
  await save.click();
  await expect(page.locator("[data-redis-dirty]")).toHaveCount(0);
  expect((await m()).redisSets!.at(-1)).toEqual({ key: "orderjson", value: RAW.replace("0.10", "0.25"), ttl: null, keepTtl: true });
  // 「压缩成一行」「格式化」也不改写数字；用户自己压成一行的，就照他看到的存
  await page.getByRole("button", { name: "压缩成一行" }).click();
  await expect(ta).toHaveValue(RAW.replace("0.10", "0.25"));
  await page.getByRole("button", { name: "格式化" }).click();
  await expect(ta).toHaveValue(SHOWN.replace("0.10", "0.25"));

  // 动了 TTL 那一格再保存值：按新的 TTL 来
  await page.getByLabel("TTL 秒").fill("300");
  await ta.fill(SHOWN.replace("0.10", "0.5"));
  await save.click();
  await expect.poll(async () => (await m()).redisSets?.length).toBe(3);
  expect((await m()).redisSets!.at(-1)).toEqual({ key: "orderjson", value: RAW.replace("0.10", "0.5"), ttl: 300, keepTtl: false });

  // 改了没保存，点别的键：先问；取消就什么都不丢
  await ta.fill(SHOWN.replace("0.10", "0.75"));
  await page.getByRole("button", { name: "展开全部键" }).click();
  await item("user:2").click();
  const ask = page.getByRole("dialog", { name: "放弃修改？" });
  await expect(ask).toContainText("orderjson");
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(ta).toHaveValue(SHOWN.replace("0.10", "0.75"));
  // 只设 TTL（值没保存）：文本框里改的内容还在（原来会被服务器上的值冲掉）
  await page.getByLabel("TTL 秒").fill("600");
  await page.getByRole("button", { name: "应用", exact: true }).click();
  await expect.poll(async () => (await m()).redisDb[0].orderjson.ttl).toBe(600);
  await expect(ta).toHaveValue(SHOWN.replace("0.10", "0.75"));
  await expect(page.locator("[data-redis-dirty]")).toBeVisible();
  // 关标签也先问
  await page.getByRole("tab", { name: /cache/ }).getByLabel("关闭标签").click();
  const askClose = page.getByRole("dialog", { name: "关闭标签" });
  await expect(askClose).toContainText("键「orderjson」的值改了还没保存");
  await askClose.getByRole("button", { name: "取消" }).click();
  // 确认放弃才切过去
  await item("user:2").click();
  await ask.getByRole("button", { name: "放弃修改" }).click();
  await expect(ta).toHaveValue("b");
  expect((await m()).redisSets).toHaveLength(3);

  // ---- 列表：筛选之后行号还是原来的下标，改、删的就是点的那一行 ----
  await item("qlist").click();
  await expect(page.getByText("List", { exact: true })).toBeVisible();
  await page.getByPlaceholder("按内容筛选（本地）").fill("b");
  const rows = page.locator("tbody tr");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0).getByRole("cell").first()).toHaveText("1");
  await expect(rows.nth(1).getByRole("cell").first()).toHaveText("3");
  await rows.nth(1).getByTitle("修改此项").click();
  const edit = page.getByRole("dialog", { name: "修改列表元素" });
  await expect(edit).toContainText("第 3 项");
  await edit.getByRole("textbox").fill("B2");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect.poll(async () => (await m()).redisDb[0].qlist.value).toEqual(["a", "b1", "c", "B2"]);
  await expect(rows).toHaveCount(2);
  await rows.nth(0).getByTitle("删除此项").click();
  await expect.poll(async () => (await m()).redisDb[0].qlist.value).toEqual(["a", "c", "B2"]);
  await expect(rows).toHaveCount(1);
  await expect(rows.nth(0).getByRole("cell").first()).toHaveText("2");
});

test("分屏的快捷键：只有一个标签时直接再开一个会话；开着两个以上标签时打开「把哪个标签并进来」的菜单（原来按了没反应）", async ({ page }) => {
  await quickConnect(page, "a.local");
  // 一个标签：⌘D 直接左右分屏，同一连接再开一个
  await page.locator(".xterm").first().click();
  await page.keyboard.press("Meta+d");
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(2);

  await quickConnect(page, "b.local");
  await expect(page.getByRole("tab")).toHaveCount(2);
  await page.locator("[data-pane-id]:visible .xterm").first().click();
  const menu = page.getByRole("menu");
  // 两个标签：⌘D 打开的是当前窗格上「左右分屏」那个菜单
  await page.keyboard.press("Meta+d");
  await expect(menu.getByText("左右分屏：把哪个标签并进来")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toBeHidden();
  // ⌘⇧D 是「上下分屏」的；从菜单里把 a 并进来
  await page.keyboard.press("Meta+Shift+d");
  await expect(menu.getByText("上下分屏：把哪个标签并进来")).toBeVisible();
  await menu.getByRole("menuitem", { name: /a\.local/ }).click();
  await expect(page.getByRole("tab")).toHaveCount(1);
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(3);
});

test("Redis：改名不顶掉已有的键；改完右边还是这个键、没保存的修改也在；删不掉时原因在对话框里，右边不收起", async ({ page }) => {
  type R = { redisDeny?: string[]; redisDb: Record<number, Record<string, { type: string; value: unknown; ttl: number }>> };
  const m = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__);
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(page.getByText("Redis 7.2.4")).toBeVisible();
  await page.getByRole("button", { name: "展开全部键" }).click();
  const tree = page.getByRole("tree", { name: "Redis 键" });
  const item = (name: string) => tree.getByRole("treeitem", { name, exact: true });
  await item("user:2").click();
  const ta = page.locator("textarea");
  await expect(ta).toHaveValue("b");
  // 改了值先不保存
  await ta.fill("b-draft");

  // 改名成已经有的 user:1：不改，原因在对话框里，填的名字还在；两个键都原样（原来 user:1 会被整个顶掉）
  await page.getByRole("button", { name: "重命名", exact: true }).click();
  const rename = page.getByRole("dialog", { name: "重命名键" });
  await rename.getByRole("textbox").fill("user:1");
  await rename.getByRole("button", { name: "确定" }).click();
  await expect(rename.getByRole("alert")).toContainText("已经有一个叫「user:1」的键了");
  await expect(rename.getByRole("textbox")).toHaveValue("user:1");
  expect((await m()).redisDb[0]["user:1"].value).toBe('{"name":"张三"}');
  expect((await m()).redisDb[0]["user:2"].value).toBe("b");

  // 换个没用过的名字：改成了；右边还是这个键（原来停在「键不存在」上），没保存的修改也还在
  await rename.getByRole("textbox").fill("user:9");
  await rename.getByRole("button", { name: "确定" }).click();
  await expect(rename).toBeHidden();
  await expect(item("user:9")).toBeVisible();
  await expect(item("user:2")).toHaveCount(0);
  await expect(page.getByText("键不存在")).toHaveCount(0);
  await expect(ta).toHaveValue("b-draft");
  await expect(page.locator("[data-redis-dirty]")).toBeVisible();
  expect(Object.keys((await m()).redisDb[0])).toContain("user:9");
  // 保存：写到新名字上
  await page.getByRole("button", { name: /保存/ }).last().click();
  await expect.poll(async () => (await m()).redisDb[0]["user:9"].value).toBe("b-draft");
  await expect(page.locator("[data-redis-dirty]")).toHaveCount(0);

  // 删不掉：原因在对话框里，右边开着的键不动
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__.redisDeny = ["user:9"];
  });
  await page.getByRole("button", { name: "删除", exact: true }).click();
  const del = page.getByRole("dialog", { name: "删除键" });
  await del.getByRole("button", { name: "删除" }).click();
  await expect(del.getByRole("alert")).toContainText("没有权限");
  await del.getByRole("button", { name: "取消" }).click();
  await expect(ta).toHaveValue("b-draft");
  await expect(item("user:9")).toBeVisible();
  // 能删的时候：删掉，右边收起，树里没有了
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__.redisDeny = [];
  });
  await page.getByRole("button", { name: "删除", exact: true }).click();
  await del.getByRole("button", { name: "删除" }).click();
  await expect(del).toBeHidden();
  await expect(item("user:9")).toHaveCount(0);
  await expect(ta).toHaveCount(0);
});

test("分屏：从菜单分屏后键盘就在新窗格里；焦点框盖在内容上面看得见；点完文件面板的按钮接着打字不用再点终端；关还连着的窗格先问；有窗格断开了标签上看得出", async ({ page }) => {
  type Log = { sshWriteLog?: { sessionId: string; data: string }[]; dropLatest: () => void };
  const wrote = (pane: string) =>
    page.evaluate(
      (p) =>
        ((window as unknown as { __QIMEN_MOCK__: Log }).__QIMEN_MOCK__.sshWriteLog ?? [])
          .filter((x) => x.sessionId.startsWith(`${p}:`))
          .map((x) => x.data)
          .join(""),
      pane,
    );
  const keyboardIn = (pane: string) => page.locator(`[data-pane-id="${pane}"] .xterm-helper-textarea`);
  await quickConnect(page, "a.local");
  const first = (await page.locator("[data-pane-id]:visible").getAttribute("data-pane-id"))!;

  // 打开文件面板。点完按钮键盘回到终端，接着打字就行（原来要再点一下终端）
  await page.getByRole("button", { name: "显示文件面板（SFTP）" }).click();
  await expect(page.getByRole("listbox", { name: "远程文件" })).toHaveCount(1);
  await expect(keyboardIn(first)).toBeFocused();
  await page.keyboard.type("echo AFTER-SFTP");
  await expect.poll(() => wrote(first)).toContain("echo AFTER-SFTP");

  // 从菜单分屏：同一连接再开一个
  await page.locator('[data-pane-id]:visible button[aria-label="左右分屏"]').click();
  await page.getByRole("menu").getByText("同一连接再开一个会话").click();
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(2);
  await expect(connectedVisible(page)).toHaveCount(2);
  const second = (await page.locator(`[data-pane-id]:visible:not([data-pane-id="${first}"])`).getAttribute("data-pane-id"))!;
  // 焦点窗格是新开的那个，键盘也在它里面（原来菜单一关，焦点回到原窗格的那个小按钮上）
  await expect(page.locator(`[data-pane-id="${second}"]`)).toHaveAttribute("data-focused", "true");
  await expect(keyboardIn(second)).toBeFocused();
  await page.keyboard.type("echo IN-NEW");
  await expect.poll(() => wrote(second)).toContain("echo IN-NEW");
  expect(await wrote(first)).not.toContain("IN-NEW");
  // 分屏里新开的窗格先不带文件面板（半个窗口宽，再占 300 像素终端没法看）；原来那个的还在
  await expect(page.locator(`[data-pane-id="${second}"]`).getByRole("listbox", { name: "远程文件" })).toHaveCount(0);
  await expect(page.locator(`[data-pane-id="${first}"]`).getByRole("listbox", { name: "远程文件" })).toHaveCount(1);

  // 焦点框是盖在内容上面的一层（原来画在底下，被终端和标题栏的底色整个盖住，看不出键盘在哪个窗格）
  const ring = page.locator(`[data-pane-id="${second}"] [data-pane-ring="focus"]`);
  await expect(ring).toBeVisible();
  await expect(page.locator(`[data-pane-id="${first}"] [data-pane-ring]`)).toHaveCount(0);
  const onTop = await ring.evaluate((el) => {
    const style = document.createElement("style");
    style.textContent = "* { pointer-events: auto !important; }";
    document.head.append(style);
    const r = el.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    style.remove();
    return hit === el;
  });
  expect(onTop, "焦点框被窗格里的内容盖住了").toBe(true);

  // ⌘W 关当前窗格：会话还连着，先问（和关标签一样会把会话断掉；原来一按就关）
  await page.keyboard.press("Meta+w");
  const ask = page.getByRole("dialog", { name: "关闭窗格" });
  await expect(ask).toContainText("SSH 会话还连着");
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(2);
  // 窗格上的叉也一样
  await page.locator(`[data-pane-id="${second}"]`).getByRole("button", { name: "关闭此窗格" }).click();
  await expect(ask).toBeVisible();
  await ask.getByRole("button", { name: "取消" }).click();

  // 有一个窗格断开了、另一个还连着：标签上的点不再是一个绿点（原来断了的那个被它盖住）
  await expect(page.getByRole("tab").locator('[data-tab-status="connected"]')).toBeVisible();
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Log }).__QIMEN_MOCK__.dropLatest());
  await expect(page.getByRole("tab").locator('[data-tab-status="partial"]')).toBeVisible();
  await expect(page.getByRole("tab")).toHaveAttribute("title", /2 个窗格，其中 1 个断开了/);
  // 已经断开的窗格关的时候不用问
  await page.keyboard.press("Meta+w");
  await expect(page.locator("[data-pane-id]:visible")).toHaveCount(1);
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("粘贴带换行的文字：会被逐行执行时先给看一眼，程序自己能整段收下的不问；「选中即复制」开着时查找、右键不动剪贴板；查找说得出找到几处", async ({ page }) => {
  type M = { clipboard?: string; sshWrites: string[] };
  const setClip = (text: string) => page.evaluate((t) => void ((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.clipboard = t), text);
  const clip = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.clipboard);
  const wrote = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.sshWrites.join(""));
  const feed = (data: string) => page.evaluate((d) => (document.querySelector("[aria-label$=' 终端']") as HTMLElement & { feed: (s: string) => Promise<void> }).feed(d), data);
  await quickConnect(page, "p.local");
  await page.locator(".xterm").click();
  const ask = page.getByRole("dialog", { name: "粘贴带换行的文字" });
  // 对话框关掉后键盘回到终端（要一小会儿）；等它回来再按粘贴
  const pasteKey = async () => {
    await expect(page.locator(".xterm-helper-textarea")).toBeFocused();
    await page.keyboard.press("Meta+v");
  };

  // 两行：先给看一眼。取消就什么都不贴
  await setClip("rm -rf /tmp/x\nreboot\n");
  await pasteKey();
  await expect(ask).toContainText("要粘贴的内容有 2 行");
  await expect(ask.locator("pre")).toHaveText("rm -rf /tmp/x\nreboot");
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(ask).toBeHidden();
  expect(await wrote()).not.toContain("reboot");
  // 确认了才贴进去
  await pasteKey();
  await ask.getByRole("button", { name: "粘贴" }).click();
  await expect.poll(wrote).toContain("rm -rf /tmp/x\rreboot\r");
  // 一行、末尾带换行：贴进去就执行，也问
  await setClip("shutdown now\n");
  await pasteKey();
  await expect(ask).toContainText("末尾带着换行");
  await ask.getByRole("button", { name: "取消" }).click();
  // 不带换行的不问
  await setClip("uptime");
  await pasteKey();
  await expect.poll(wrote).toContain("uptime");
  await expect(ask).toHaveCount(0);
  // 终端里的程序开了「整段粘贴」（新一点的 bash / zsh、vim）：它整段收下、等你自己回车，不用问
  await feed("\x1b[?2004h");
  await setClip("line-a\nline-b");
  await pasteKey();
  await expect.poll(wrote).toContain("\x1b[200~line-a\rline-b\x1b[201~");
  await expect(ask).toHaveCount(0);
  // 关掉之后又会问；勾了「以后不再问」就不问了（设置里能改回来）
  await feed("\x1b[?2004l");
  await setClip("x1\ny1");
  await pasteKey();
  await ask.getByLabel(/以后不再问/).check();
  await ask.getByRole("button", { name: "粘贴" }).click();
  await expect.poll(wrote).toContain("x1\ry1");
  await setClip("x2\ny2");
  await pasteKey();
  await expect.poll(wrote).toContain("x2\ry2");
  await expect(ask).toHaveCount(0);
  await page.getByRole("button", { name: "设置" }).click();
  const dlg = page.getByRole("dialog", { name: "设置" });
  await expect(dlg.getByLabel(/粘贴带换行的文字前先确认/)).not.toBeChecked();

  // 「选中即复制」开着：查找时终端会把找到的那一处选中、右键会选中一个词——这些不是用户选的，不该把剪贴板里原来的东西顶掉
  await dlg.getByLabel(/选中文字后自动复制/).check();
  await dlg.getByRole("button", { name: "完成" }).click();
  await page.locator(".xterm").click();
  // （先回车换一行干净的：前面贴进去的东西还停在这一行上）
  await page.keyboard.press("Enter");
  await page.keyboard.type("echo FROM-A");
  await page.keyboard.press("Enter");
  await expect.poll(() => termText(page)).toContain("echo FROM-A\nFROM-A\n");
  await setClip("KEEP-ME");
  await page.getByTitle(/^查找/).click();
  const find = page.getByPlaceholder("在终端输出中查找");
  await find.fill("FROM-A");
  await page.keyboard.press("Enter");
  // 找到几处、现在是第几处
  await expect(page.locator("[data-find-result]")).toHaveText(/^\d+ \/ 2$/);
  await page.keyboard.press("Enter");
  await page.waitForTimeout(150);
  expect(await clip()).toBe("KEEP-ME");
  // 一处都没有：说出来（原来按了回车什么反应都没有）
  await find.fill("no-such-text-here");
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-find-result]")).toHaveText("没有匹配");
  await page.keyboard.press("Escape");
  await expect(find).toHaveCount(0);
  // 右键（没开「右键粘贴」）：不选词，剪贴板不动
  // （点在第一行的「正在连接」上：原来这一下会把这四个字选中并放进剪贴板）
  await page.locator(".xterm-screen").click({ button: "right", position: { x: 40, y: 8 } });
  await page.waitForTimeout(150);
  expect(await clip()).toBe("KEEP-ME");
});

test("标签栏：标签多到一排放不下时，当前的那个滚进看得到的地方；右键可以复制标签、左移右移；⌘+ / ⌘− 调终端字号", async ({ page }) => {
  // 要开十几个连接，比别的测试慢
  test.setTimeout(90_000);
  for (let i = 1; i <= 12; i++) await quickConnect(page, `t${i}.local`);
  await expect(page.getByRole("tab")).toHaveCount(12);
  const inView = () =>
    page.evaluate(() => {
      const tab = document.querySelector('[role="tab"][aria-selected="true"]')!;
      const a = tab.getBoundingClientRect();
      const b = tab.parentElement!.getBoundingClientRect();
      return a.left >= b.left - 1 && a.right <= b.right + 1;
    });
  // 刚开的第 12 个在最右边：标签栏跟着滚过去（原来它在看不到的地方）
  await expect(page.getByRole("tab", { selected: true })).toHaveText(/t12\.local/);
  await expect.poll(inView).toBe(true);
  // ⌘1 切到第一个：滚回来
  await page.keyboard.press("Meta+1");
  await expect(page.getByRole("tab", { selected: true })).toHaveText(/t1\.local/);
  await expect.poll(inView).toBe(true);
  // 悬停说明里写着连的是哪、什么状态（名字被截短、几个会话连同一台时靠它分辨）
  await expect(page.getByRole("tab").first()).toHaveAttribute("title", "t1.local\nroot@t1.local\n已连接");
  // 标签栏不显示滚动条：它会盖住标签的下半截（点上去点到的是滚动条——这条测试以前时好时坏就是因为它）。鼠标滚轮直接左右滚
  const strip = page.getByRole("tablist");
  expect(await strip.evaluate((el) => [getComputedStyle(el, "::-webkit-scrollbar").display, el.scrollLeft])).toEqual(["none", 0]);
  await strip.hover();
  await page.mouse.wheel(0, 240);
  await expect.poll(() => strip.evaluate((el) => el.scrollLeft)).toBeGreaterThan(100);

  // 右键：复制标签 = 同一连接再开一个会话，就放在它右边
  await page.getByRole("tab").first().click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制标签（同一连接再开一个会话）" }).click();
  await expect(page.getByRole("tab")).toHaveCount(13);
  const names = () => page.getByRole("tab").evaluateAll((els) => els.slice(0, 4).map((e) => e.querySelector("span.truncate")?.textContent));
  expect(await names()).toEqual(["t1.local", "t1.local", "t2.local", "t3.local"]);
  await expect(page.getByRole("tab").nth(1)).toHaveAttribute("aria-selected", "true");
  // 左移 / 右移（⌘1–9 按的就是这个顺序）
  await page.getByRole("tab").nth(2).click({ button: "right" });
  await page.getByRole("menuitem", { name: "左移" }).click();
  expect(await names()).toEqual(["t1.local", "t2.local", "t1.local", "t3.local"]);
  await page.getByRole("tab").first().click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "左移" })).toHaveAttribute("data-disabled");
  await page.getByRole("menuitem", { name: "右移" }).click();
  expect(await names()).toEqual(["t2.local", "t1.local", "t1.local", "t3.local"]);

  // 终端字号：⌘+ 放大、⌘− 缩小、⌘0 回到默认（和设置里的「字号」是同一个值）
  const fontSize = () => page.evaluate(() => (document.querySelector("[data-pane-id]:not([style*='hidden']) [aria-label$=' 终端']") as HTMLElement & { readOptions: () => { fontSize: number } }).readOptions().fontSize);
  const base = await fontSize();
  await page.keyboard.press("Meta+Equal");
  await expect.poll(fontSize).toBe(base + 1);
  await page.keyboard.press("Meta+Shift+Equal");
  await expect.poll(fontSize).toBe(base + 2);
  await page.keyboard.press("Meta+Minus");
  await expect.poll(fontSize).toBe(base + 1);
  await page.keyboard.press("Meta+0");
  await expect.poll(fontSize).toBe(base);
});

test("撰写栏：写了一半没发的命令，关掉再打开还在；关掉之后键盘回到终端", async ({ page }) => {
  type M = { sshWrites: string[] };
  const wrote = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.sshWrites.join(""));
  await quickConnect(page, "c.local");
  await page.locator(".xterm").click();
  await page.keyboard.press("Meta+Shift+b");
  const box = page.getByLabel("要发送的命令");
  await box.fill("df -h /data");
  // 按 Esc 关掉：键盘回到终端，接着打字就进终端（原来要再点一下终端）
  await page.keyboard.press("Escape");
  await expect(box).toHaveCount(0);
  await expect(page.locator("[data-pane-id]:visible .xterm-helper-textarea")).toBeFocused();
  await page.keyboard.type("echo BACK");
  await expect.poll(wrote).toContain("echo BACK");
  expect(await wrote()).not.toContain("df -h");
  // 再打开：刚才写的还在（原来 Esc 一下就没了）
  await page.keyboard.press("Meta+Shift+b");
  await expect(box).toHaveValue("df -h /data");
  // 发出去之后清空
  await page.keyboard.press("Enter");
  await expect.poll(wrote).toContain("df -h /data\r");
  await expect(box).toHaveValue("");
});

test("收尾的几处：快速连接登不上时说下一步怎么办；标签右键能「重新连接」；撰写栏 ↑ ↓ 翻以前发过的命令", async ({ page }) => {
  // 快速连接是拿密码登录的：登不上时说一句该怎么办（原来只有一句「认证失败」）
  await page.getByPlaceholder("快速连接：user@host:port").fill("denied.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect.poll(() => termText(page)).toContain("认证失败：密码错误次数过多");
  await expect.poll(() => termText(page)).toContain("快速连接是用密码登录的");
  await expect.poll(() => termText(page)).toContain("保存为连接");
  // 保存过的连接登不上：那句话是说快速连接的，这里不出现
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog", { name: "新建连接" });
  await dlg.getByPlaceholder("例如：生产-订单库").fill("srv");
  await dlg.getByPlaceholder("IP 或域名").fill("denied-too.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /srv/ }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect.poll(() => termText(page, "srv")).toContain("认证失败：密码错误次数过多");
  expect(await termText(page, "srv")).not.toContain("快速连接是用密码登录的");

  // 标签右键：没有断开的会话时「重新连接」点不了；断开了就能从这里连回去（原来要先切过去再按回车）
  await quickConnect(page, "a.local");
  const tab = page.getByRole("tab", { name: /a\.local/ });
  await tab.click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "重新连接" })).toBeDisabled();
  await page.keyboard.press("Escape");
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__.dropLatest());
  await expect.poll(() => termText(page, "a.local")).toContain("按回车重新连接");
  await tab.click({ button: "right" });
  await page.getByRole("menuitem", { name: "重新连接" }).click();
  await expect(connectedVisible(page)).toBeVisible();

  // 撰写栏：↑ 翻以前发过的命令，正写着的那一条翻回来还在（原来没有历史，发过的要重打）
  await page.locator(".xterm:visible").first().click();
  await page.keyboard.press("Meta+Shift+b");
  const box = page.locator("[data-compose-bar] textarea");
  await box.fill("echo one");
  await box.press("Enter");
  await expect(page.locator("[data-compose-note]")).toContainText("已发送到 1 个终端");
  await box.fill("echo two");
  await box.press("Enter");
  await expect(box).toHaveValue("");
  await box.fill("ec");
  await box.press("ArrowUp");
  await expect(box).toHaveValue("echo two");
  await box.press("ArrowUp");
  await expect(box).toHaveValue("echo one");
  await box.press("ArrowUp");
  await expect(box).toHaveValue("echo one");
  await box.press("ArrowDown");
  await expect(box).toHaveValue("echo two");
  await box.press("ArrowDown");
  await expect(box).toHaveValue("ec");
  // 多行的命令里，光标不在第一行时 ↑ 是在行与行之间走，不翻历史
  await box.fill("line1\nline2");
  await box.press("ArrowUp");
  await expect(box).toHaveValue("line1\nline2");
});
