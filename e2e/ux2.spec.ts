// 第一轮体验打磨的第二批：撤销删除（连接 / Redis 键）、⌘K 命令面板、说明太长时折两行、Redis 设置改过的提示。
import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type Key = { type: string; value: unknown; ttl: number };
type M = {
  connections: { id: string; name: string; kind: string; host: string; tunnelId: string | null; deployProject?: string | null; env: string; options: Record<string, unknown> }[];
  secrets: Record<string, Record<string, string>>;
  connUndo?: Record<string, unknown>;
  redisDb: Record<number, Record<string, Key>>;
  redisCur: number;
  redisConnects?: number;
  redisUndo?: Record<string, unknown>;
  redisPreviewLimit?: number;
  deployPacks?: unknown[];
};
const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
const invoke = <T,>(page: Page, cmd: string, args: unknown) =>
  page.evaluate(([c, a]) => (window as unknown as { __TAURI_INTERNALS__: { invoke: (c: string, a: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__.invoke(c as string, a), [cmd, args] as const) as Promise<T>;

const PORTS: Record<string, number> = { ssh: 22, redis: 6379 };
const conn = (page: Page, name: string, kind: string, host: string, extra: Record<string, unknown> = {}) =>
  invoke<{ id: string }>(page, "create_connection", {
    input: { groupId: null, kind, name, host, port: PORTS[kind], username: kind === "ssh" ? "root" : "", env: "local", driverMode: "native", tunnelId: null, options: {}, ...extra },
  });

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

/** 和 redis.spec.ts 里一样：新建一条 Redis 连接并双击打开 */
async function openRedis(page: Page) {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("cache");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(page.getByText("Redis 7.2.4")).toBeVisible();
}

const keyTree = (page: Page) => page.getByRole("tree", { name: "Redis 键" });
const item = (page: Page, name: string) => keyTree(page).getByRole("treeitem", { name, exact: true });

test("删连接能撤销：提示里点「撤销」，连接连同密码、经它连出去的连接一起回来", async ({ page }) => {
  const jump = await conn(page, "jump", "ssh", "203.0.113.9", { port: 2222 });
  const web = await conn(page, "web-01", "ssh", "10.0.0.1", { tunnelId: jump.id });
  await invoke(page, "set_secret", { connId: jump.id, field: "password", value: "s3cret" });
  // mock 只在部分命令里存盘：原地挪一下，把密码存进 localStorage，刷新之后还在
  await invoke(page, "move_connection", { id: jump.id, groupId: null });
  await page.reload();
  const tree = page.getByRole("tree", { name: "连接" });
  const row = (name: RegExp) => tree.getByRole("treeitem", { name });

  await row(/jump/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除" }).click();
  const ask = page.getByRole("dialog", { name: "删除连接" });
  await expect(ask).toContainText("删掉之后可以点右下角提示里的「撤销」放回来");
  await ask.getByRole("button", { name: "删除", exact: true }).click();
  await expect(ask).toBeHidden();
  await expect(row(/jump/)).toHaveCount(0);
  expect((await mock(page)).connections.find((c) => c.id === web.id)!.tunnelId).toBeNull();
  expect((await mock(page)).secrets[jump.id]).toBeUndefined();

  // 右下角的提示带着「撤销」
  const toast = page.locator('[data-toast="success"]').filter({ hasText: "已删除连接「jump」" });
  await expect(toast).toBeVisible();
  await toast.locator("[data-toast-action]").click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "已恢复连接「jump」" })).toBeVisible();
  // 连接、密码、经它连出去的连接都回来了
  await expect(row(/jump/)).toBeVisible();
  const after = await mock(page);
  expect(after.secrets[jump.id]?.password).toBe("s3cret");
  expect(after.connections.find((c) => c.id === web.id)!.tunnelId).toBe(jump.id);
});

test("Redis 删键能撤销：单键删掉后点「撤销」放回来，值也在；确认框里写明可以撤销", async ({ page }) => {
  await openRedis(page);
  await expect(item(page, "queue")).toBeVisible();

  await item(page, "queue").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除键" }).click();
  const ask = page.getByRole("dialog", { name: "删除键" });
  await expect(ask).toContainText("删掉之后可以点右下角提示里的「撤销」恢复");
  await ask.getByRole("button", { name: "删除" }).click();
  await expect(ask).toBeHidden();
  await expect(item(page, "queue")).toHaveCount(0);
  expect((await mock(page)).redisDb[0].queue).toBeUndefined();

  const toast = page.locator('[data-toast="success"]').filter({ hasText: "已删除键「queue」" });
  await expect(toast).toBeVisible();
  await toast.locator("[data-toast-action]").click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "已恢复 1 个键" })).toBeVisible();
  // 键回到树里，点开值还是原来的
  await expect(item(page, "queue")).toBeVisible();
  expect((await mock(page)).redisDb[0].queue).toEqual({ type: "list", value: ["a", "b", "c"], ttl: -1 });
  await item(page, "queue").click();
  await expect(page.getByRole("cell", { name: "a", exact: true })).toBeVisible();
});

test("Redis 批量删除能撤销：分了几批删的，一次「撤销」全放回来", async ({ page }) => {
  await openRedis(page);
  await page.evaluate(() => {
    const m = (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__;
    for (let i = 1; i <= 4; i++) m.redisDb[0][`tmp:${i}`] = { type: "string", value: `v${i}`, ttl: -1 };
    // 一次只列 3 个：要删两批
    m.redisPreviewLimit = 3;
  });
  await page.getByTitle("刷新", { exact: true }).click();
  await expect(item(page, "tmp")).toBeVisible();

  await item(page, "tmp").click({ button: "right" });
  await page.getByRole("menuitem", { name: /删除此前缀下全部键/ }).click();
  const bulk = page.getByRole("dialog", { name: "按模式批量删除" });
  await bulk.getByRole("button", { name: /删除这 3 个键/ }).click();
  await expect(bulk.locator("[data-bulk-result]")).toContainText("已删除 3 个键");
  await bulk.getByRole("button", { name: /删除这 1 个键/ }).click();
  await expect(bulk.locator("[data-bulk-result]")).toContainText("已删除 4 个键");
  await bulk.getByText("关闭", { exact: true }).click();
  await expect(bulk).toBeHidden();
  await expect(item(page, "tmp")).toHaveCount(0);

  const toast = page.locator('[data-toast="success"]').filter({ hasText: "已删除 4 个键" });
  await expect(toast).toBeVisible();
  await toast.locator("[data-toast-action]").click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "已恢复 4 个键" })).toBeVisible();
  // 四个键都回来了
  const keys = (await mock(page)).redisDb[0];
  for (let i = 1; i <= 4; i++) expect(keys[`tmp:${i}`]).toEqual({ type: "string", value: `v${i}`, ttl: -1 });
  await expect(item(page, "tmp")).toBeVisible();
});

test("⌘K 命令面板：搜得到并执行命令（打开设置、切工作区、新建连接）；搜不到时说清楚", async ({ page }) => {
  await page.keyboard.press("Meta+k");
  const input = page.getByPlaceholder("输入连接名称、主机、类型或分组…");
  await expect(input).toBeVisible();
  // 搜不到
  await input.fill("zzzz");
  await expect(page.getByText("没有匹配的连接或命令")).toBeVisible();

  // 打开设置
  await input.fill("设置");
  const settingsCmd = page.locator('[data-quick-cmd="open-settings"]');
  await expect(settingsCmd).toHaveAttribute("data-active", "true");
  await input.press("Enter");
  const settings = page.getByRole("dialog", { name: "设置" });
  await expect(settings).toBeVisible();
  await settings.getByRole("button", { name: "完成" }).click();
  await expect(settings).toBeHidden();

  // 切到「部署」
  await page.keyboard.press("Meta+k");
  await input.fill("切换到");
  const toDeploy = page.locator('[data-quick-cmd="workspace-deploy"]');
  await expect(toDeploy).toHaveAttribute("data-active", "true");
  await expect(page.locator('[data-quick-cmd="workspace-conn"]')).toHaveCount(0); // 已经在「连接」页，不列它
  await toDeploy.click();
  await expect(page.locator("[data-deploy-workspace]")).toBeVisible();

  // 在部署页里也能用 ⌘K 切回「连接」
  await page.keyboard.press("Meta+k");
  await input.fill("切换到");
  const toConn = page.locator('[data-quick-cmd="workspace-conn"]');
  await expect(toConn).toBeVisible();
  await expect(page.locator('[data-quick-cmd="workspace-deploy"]')).toHaveCount(0);
  await toConn.click();
  await expect(page.locator("[data-deploy-workspace]")).toHaveCount(0);

  // 新建连接
  await page.keyboard.press("Meta+k");
  await input.fill("新建连接");
  await expect(page.locator('[data-quick-cmd="new-connection"]')).toHaveAttribute("data-active", "true");
  await input.press("Enter");
  await expect(page.getByRole("dialog", { name: "新建连接" })).toBeVisible();
});

test("说明太长时先折两行，点「展开全部」看全；短说明没有这个按钮", async ({ page }) => {
  await page.evaluate(async () => {
    const ipc = (window as unknown as { __TAURI_INTERNALS__: { invoke: (cmd: string, args: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__;
    await ipc.invoke("create_connection", {
      input: { groupId: null, kind: "ssh", name: "node-1", host: "10.0.0.11", port: 22, username: "root", env: "local", driverMode: "native", tunnelId: null, options: { auth: "key", privateKeyPath: "/Users/me/.ssh/id_ed25519" }, deployProject: "默认" },
    });
  });
  await page.reload();
  // 刷新之后模拟后端才换掉包清单（刷新会重置模拟后端，所以放在刷新之后、打开部署页之前）
  await page.evaluate(async () => {
    const ipc = (window as unknown as { __TAURI_INTERNALS__: { invoke: (cmd: string, args: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__;
    const packs = await ipc.invoke("deploy_packs", {});
    const ck = packs.find((e: { id: string }) => e.id === "clickhouse") as { pack: { commands: { id: string; hint: string | null; params: { key: string; hint: string | null }[] }[] } };
    // 把演示包里两条命令的说明改长（真的包里也有这么长的说明：一两行放不下）
    const smoke = ck.pack.commands.find((c) => c.id === "smoke")!;
    smoke.hint = "建表、写 10 万行、核对各副本一致。".repeat(12);
    // 参数的说明也一样（修改账号密码的「新密码」那一项）
    const passwd = ck.pack.commands.find((c) => c.id === "passwd")!;
    passwd.params.find((p) => p.key === "NEW_PASSWORD")!.hint = "留空 = 自动生成一个强密码。".repeat(10);
    const m = (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__;
    m.deployPacks = packs;
  });
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "服务器", exact: true }).click();
  await page.locator("[data-workspace-switch]").getByRole("button", { name: "部署", exact: true }).click();
  const ws = page.locator("[data-deploy-workspace]");
  await ws.getByRole("button", { name: "新建部署" }).first().click();
  const editor = page.getByRole("dialog", { name: "新建部署" });
  await editor.getByLabel("部署名称").fill("长说明集群");
  const picker = editor.locator("[data-node-picker] select");
  await picker.selectOption(await picker.locator("option").filter({ hasText: "node-1（" }).first().getAttribute("value")!);
  await editor.getByRole("button", { name: "添加服务器" }).click();
  const row = editor.locator('tr[data-node]');
  for (const r of ["数据节点", "协调节点"]) await row.getByLabel(r, { exact: true }).check();
  await row.getByLabel("node-1 的分片号").fill("1");
  await row.getByLabel("node-1 的副本号").fill("1");
  await row.getByLabel("node-1 的Keeper 编号").fill("1");
  await editor.getByRole("button", { name: "保存" }).click();
  await expect(editor).toBeHidden();

  const detail = page.locator('[data-deployment="长说明集群"]');
  await detail.getByRole("button", { name: "冒烟测试" }).click();
  const dlg = page.getByRole("dialog", { name: "冒烟测试" });
  // 命令自己的说明折成两行（参数是勾选项，不显示说明）
  const hints = dlg.locator("[data-hint]");
  await expect(hints).toHaveCount(1);
  const first = hints.first();
  const text = first.locator(":scope > span");
  const clamped = (el: Element) => getComputedStyle(el).maxHeight !== "none";
  expect(await text.evaluate(clamped)).toBe(true);
  const toggle = first.locator("[data-hint-toggle]");
  await expect(toggle).toHaveText("展开全部");
  // 折着的时候只有两行高；展开之后变高，说明看得到全文
  const collapsed = (await text.boundingBox())!.height;
  await toggle.click();
  await expect(toggle).toHaveText("收起");
  expect(await text.evaluate(clamped)).toBe(false);
  const expanded = (await text.boundingBox())!.height;
  expect(expanded).toBeGreaterThan(collapsed + 8);
  await toggle.click();
  await expect(toggle).toHaveText("展开全部");
  expect(await text.evaluate(clamped)).toBe(true);
  expect((await text.boundingBox())!.height).toBeCloseTo(collapsed, 0);
  await dlg.getByRole("button", { name: "取消" }).click();

  // 修改账号密码：命令自己的说明短（没有按钮），参数的说明长（有按钮）
  await detail.getByRole("button", { name: "修改账号密码" }).click();
  const short = page.getByRole("dialog", { name: "修改账号密码" });
  await expect(short.locator("[data-hint]")).toHaveCount(2);
  await expect(short.locator("[data-hint]").first().locator("[data-hint-toggle]")).toHaveCount(0);
  const longParam = short.locator("[data-hint]").nth(1);
  await expect(longParam.locator("[data-hint-toggle]")).toHaveText("展开全部");
  await longParam.locator("[data-hint-toggle]").click();
  await expect(longParam.locator("[data-hint-toggle]")).toHaveText("收起");
});

test("Redis 连接设置改过了：说一声并给「重新连接」；只改名字不算", async ({ page }) => {
  await openRedis(page);
  const tree = page.getByRole("tree", { name: "连接" });
  const stale = page.locator("[data-redis-stale]");
  await expect(stale).toHaveCount(0);
  // 先选中一个键：重新连接之后还选着它
  await item(page, "queue").click();
  await expect(page.getByRole("cell", { name: "a", exact: true })).toBeVisible();

  // 只改名字：和怎么连没关系，不提示
  await tree.getByRole("treeitem", { name: /cache/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "编辑…" }).click();
  let edit = page.getByRole("dialog", { name: /编辑连接/ });
  await edit.getByPlaceholder("例如：生产-订单库").fill("cache2");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await expect(stale).toHaveCount(0);

  // 勾上「生产环境」：这里还是按原来的设置连着
  await tree.getByRole("treeitem", { name: /cache2/ }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "编辑…" }).click();
  edit = page.getByRole("dialog", { name: /编辑连接/ });
  await edit.getByText("生产环境（危险操作需二次确认）").click();
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await expect(stale).toContainText("这个连接的设置改过了");
  const before = (await mock(page)).redisConnects ?? 0;
  await stale.getByRole("button", { name: "重新连接" }).click();
  await expect(stale).toHaveCount(0);
  expect((await mock(page)).redisConnects).toBe(before + 1);
  // 选中的键和值还在
  await expect(page.getByRole("cell", { name: "a", exact: true })).toBeVisible();
});
