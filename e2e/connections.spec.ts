// 连接树、新建连接、⌘K、导入、设置的界面测试（第二轮打磨的第六批）。
import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type Conn = { id: string; name: string; kind: string; host: string; port: number | null; username: string; groupId: string | null; tunnelId: string | null; options: Record<string, unknown> };
type M = {
  connections: Conn[];
  groups: { id: string; name: string; parentId: string | null }[];
  secrets: Record<string, Record<string, string>>;
  clipboard?: string;
  importScans: { source: string; path: string | null }[];
  secretFail?: boolean;
  deployments?: unknown[];
  favorites?: Record<string, unknown[]>;
};
const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
const invoke = <T,>(page: Page, cmd: string, args: unknown) =>
  page.evaluate(([c, a]) => (window as unknown as { __TAURI_INTERNALS__: { invoke: (c: string, a: unknown) => Promise<unknown> } }).__TAURI_INTERNALS__.invoke(c as string, a), [cmd, args] as const) as Promise<T>;

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const PORTS: Record<string, number> = { ssh: 22, mysql: 3306, redis: 6379, postgres: 5432 };
const group = (page: Page, name: string, parentId: string | null = null) => invoke<{ id: string }>(page, "create_group", { name, parentId });
const conn = (page: Page, name: string, kind: string, host: string, groupId: string | null, extra: Partial<Conn> = {}) =>
  invoke<Conn>(page, "create_connection", {
    input: { groupId, kind, name, host, port: PORTS[kind], username: kind === "ssh" ? "root" : "", env: "local", driverMode: "native", tunnelId: null, options: {}, ...extra },
  });

/** 两个一级分组（「生产」下面还有「订单」）、五个连接；建完刷新页面，界面上才有 */
async function seed(page: Page) {
  const prod = await group(page, "生产");
  const orders = await group(page, "订单", prod.id);
  // 第二层里一个空的分组
  await group(page, "归档", prod.id);
  const testing = await group(page, "测试");
  const jump = await conn(page, "jump", "ssh", "203.0.113.9", null, { port: 2222 });
  const web = await conn(page, "web-01", "ssh", "10.0.0.1", prod.id, { tunnelId: jump.id, options: { auth: "key", privateKeyPath: "~/.ssh/id_web", encoding: "GBK" } });
  const db = await conn(page, "order-db", "mysql", "10.0.0.5", orders.id, { username: "app" });
  const cache = await conn(page, "order-cache", "redis", "10.0.0.6", orders.id);
  const dev = await conn(page, "dev-box", "ssh", "192.168.1.20", testing.id, { tunnelId: jump.id });
  await page.reload();
  return { prod, orders, testing, jump, web, db, cache, dev };
}

const ui = (page: Page) => {
  const tree = page.getByRole("tree", { name: "连接" });
  return {
    tree,
    row: (name: RegExp | string) => tree.getByRole("treeitem", { name }),
    search: page.getByPlaceholder("搜索连接"),
    /** 树里现在看得到的行（名字），从上到下 */
    rows: () => tree.getByRole("treeitem").evaluateAll((els) => els.map((e) => e.querySelector("span.truncate")?.textContent ?? "")),
  };
};

test("连接树：搜分组名能把分组里的连接列出来（分组在第二层也行）；搜索框里 ↓ 进到列表、回车打开；方向键走行；双击分组只动一下；右键的那一行选中", async ({ page }) => {
  await seed(page);
  const { tree, row, search, rows } = ui(page);
  // 默认全部收起；整棵树只占一个 Tab 位置（原来每一行都要 Tab 一下）
  await expect.poll(rows).toEqual(["生产", "测试", "jump"]);
  await expect(tree.locator('[role="treeitem"][tabindex="0"]')).toHaveCount(1);

  // 搜分组名：分组里的连接都列出来，上级分组也带着（原来只剩一个空文件夹加「没有匹配的连接」；分组在第二层时连文件夹都不出来）
  await search.fill("订单");
  await expect.poll(rows).toEqual(["生产", "订单", "order-db", "order-cache"]);
  await expect(page.getByText("没有匹配的连接")).toHaveCount(0);
  // ↓：进到列表里，落在第一个连接上；回车打开它（原来在搜索框里按回车、方向键都没反应，只能拿鼠标双击）
  await search.press("ArrowDown");
  await expect(row(/order-db/)).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(row(/order-cache/)).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("tab", { name: /order-cache/ })).toBeVisible();
  // 开着标签的连接有个小圆点
  await expect(row(/order-cache/).locator("[data-conn-open]")).toHaveCount(1);
  await expect(row(/order-db/).locator("[data-conn-open]")).toHaveCount(0);
  // 分组名对得上、里面是空的：分组照样出来（连同上级），不说「没有匹配的连接」
  await search.fill("归档");
  await expect.poll(rows).toEqual(["生产", "归档"]);
  await expect(page.getByText("没有匹配的连接")).toHaveCount(0);
  // 什么都搜不到才说「没有匹配的连接」
  await search.fill("zzz");
  await expect(page.getByText("没有匹配的连接")).toBeVisible();
  // 一下清空
  await page.getByRole("button", { name: "清空连接的搜索" }).click();
  await expect(search).toHaveValue("");
  await expect(search).toBeFocused();
  await expect.poll(rows).toEqual(["生产", "测试", "jump"]);

  // 方向键：→ 展开、再按进去，↓ ↑ 走行，← 回上一级、再按收起，Home / End 到头尾，第一行再往上回到搜索框
  await row(/^生产/).focus();
  await page.keyboard.press("ArrowRight");
  await expect(row(/^生产/)).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("ArrowRight");
  await expect(row(/^订单/)).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("ArrowDown");
  await expect(row(/order-db/)).toBeFocused();
  await page.keyboard.press("ArrowLeft");
  await expect(row(/^订单/)).toBeFocused();
  await page.keyboard.press("ArrowLeft");
  await expect(row(/^订单/)).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("End");
  await expect(row(/jump/)).toBeFocused();
  await page.keyboard.press("Home");
  await expect(row(/^生产/)).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(search).toBeFocused();

  // 双击分组：只算一下（原来是展开又收起，等于没动）
  await expect(row(/^测试/)).toHaveAttribute("aria-expanded", "false");
  await row(/^测试/).dblclick();
  await expect(row(/^测试/)).toHaveAttribute("aria-expanded", "true");
  await expect(row(/dev-box/)).toBeVisible();

  // 右键的那一行也选中：菜单开着时看得出在操作哪一个
  await row(/jump/).click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "复制一份…" })).toBeVisible();
  // （菜单开着的时候后面的行被标成 aria-hidden，按角色找不到，所以用 CSS 选择器）
  await expect(page.locator('[role="treeitem"][aria-selected="true"]')).toContainText("jump");
  await page.keyboard.press("Escape");
});

test("连接的右键菜单：复制一份（设置都带过来，密码不带）、移到别的分组、复制地址；删不了的分组把原因写在菜单项上", async ({ page }) => {
  const s = await seed(page);
  const { row } = ui(page);
  await invoke(page, "set_secret", { connId: s.web.id, field: "passphrase", value: "secret-pass" });
  // 模拟后端只在动了连接 / 分组时才存盘：原地挪一下，让刚才那个密码也存下来
  await invoke(page, "move_connection", { id: s.web.id, groupId: s.prod.id });
  await page.reload();
  await row(/^生产/).click();

  // 复制一份：照着它新建，设置都带过来；保存的密码不带（明文不出后端），对话框里说明
  await row(/web-01/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制一份…" }).click();
  const dlg = page.getByRole("dialog", { name: "新建连接" });
  await expect(dlg.locator("[data-copied-from]")).toContainText("照「web-01」复制的");
  await expect(dlg.locator("[data-copied-from]")).toContainText("保存的密码 / 口令没带");
  await expect(dlg.getByPlaceholder("例如：生产-订单库")).toHaveValue("web-01 副本");
  await expect(dlg.getByPlaceholder("IP 或域名")).toHaveValue("10.0.0.1");
  await expect(dlg.getByPlaceholder("~/.ssh/id_ed25519")).toHaveValue("~/.ssh/id_web");
  await dlg.getByPlaceholder("IP 或域名").fill("10.0.0.2");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  // 新连接在原来的分组里，建好就选中着（原来只展开分组，连接多的时候要自己去找）
  await expect(row(/web-01 副本/)).toHaveAttribute("aria-selected", "true");
  const made = (await mock(page)).connections.find((c) => c.name === "web-01 副本")!;
  expect(made).toMatchObject({ kind: "ssh", host: "10.0.0.2", groupId: s.prod.id, tunnelId: s.jump.id, options: { auth: "key", privateKeyPath: "~/.ssh/id_web", encoding: "GBK" } });
  expect((await mock(page)).secrets[made.id]).toBeUndefined();

  // 移到：不用拖（目标分组在屏幕外面时拖不过去）
  await row(/jump/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "移到" }).click();
  await page.getByRole("menuitem", { name: "测试" }).click();
  await expect.poll(async () => (await mock(page)).connections.find((c) => c.name === "jump")!.groupId).toBe(s.testing.id);
  await expect(row(/^测试/)).toHaveAttribute("aria-expanded", "true");
  // 已经在的那个分组点不了
  await row(/jump/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "移到" }).click();
  await expect(page.getByRole("menuitem", { name: "测试" })).toBeDisabled();
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");

  // 复制地址：端口不是默认的就带上
  await row(/jump/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制地址" }).click();
  await expect.poll(async () => (await mock(page)).clipboard).toBe("203.0.113.9:2222");
  await row(/web-01 副本/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制地址" }).click();
  await expect.poll(async () => (await mock(page)).clipboard).toBe("10.0.0.2");

  // 删不了的分组：原因写在菜单项上（原来放在悬停说明里，灰掉的菜单项收不到鼠标，出不来）
  await row(/^生产/).click({ button: "right" });
  const del = page.getByRole("menuitem", { name: /删除分组/ });
  await expect(del).toBeDisabled();
  await expect(del).toContainText("里面还有 4 个连接");
  await page.keyboard.press("Escape");
});

test("删除连接：确认框里说清会连带影响谁（经它连出去的连接、拿它当服务器的部署、收藏的查询、开着的标签）", async ({ page }) => {
  const s = await seed(page);
  const { row } = ui(page);
  await page.evaluate(
    ([jumpId, dbId]) => {
      const db = (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__;
      const node = { connId: jumpId, address: null, roles: ["host"], fields: {} };
      db.deployments = [{ id: "dep-1", name: "服务器准备", project: "默认", packId: "server", layout: "single", params: {}, nodes: [node], prod: false, createdAt: 1, updatedAt: 1 }];
      db.favorites = { [dbId]: [{ id: 1, name: "日报", sql: "SELECT 1", updatedAt: 1 }, { id: 2, name: "周报", sql: "SELECT 2", updatedAt: 1 }] };
    },
    [s.jump.id, s.db.id] as const,
  );
  // 跳板机：两个连接经它连出去，一套部署拿它当服务器
  await row(/jump/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除" }).click();
  const ask = page.getByRole("dialog", { name: "删除连接" });
  const impact = ask.locator("[data-delete-impact]");
  await expect(impact).toContainText("有 2 个连接经它连出去");
  await expect(impact).toContainText("web-01、dev-box");
  await expect(impact).toContainText("有 1 套部署拿它当服务器");
  await expect(impact).toContainText("服务器准备");
  await expect(impact).not.toContainText("开着的");
  await ask.getByRole("button", { name: "取消" }).click();

  // 数据库连接：它名下收藏的查询会一起删；开着的标签会一起关
  await row(/^生产/).click();
  await row(/^订单/).click();
  await row(/order-db/).dblclick();
  await expect(page.getByRole("tab", { name: /order-db/ })).toBeVisible();
  await row(/order-db/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除" }).click();
  await expect(impact).toContainText("它名下收藏的 2 条查询会一起删掉");
  await expect(impact).toContainText("它开着的 1 个标签 / 窗格会一起关掉");
  await ask.getByRole("button", { name: "取消" }).click();

  // 谁都不影响的：只有那一句
  await row(/order-cache/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除" }).click();
  await expect(ask).toContainText("确定删除连接「order-cache」吗");
  await expect(impact).toHaveCount(0);
  await ask.getByRole("button", { name: "删除" }).click();
  await expect(row(/order-cache/)).toHaveCount(0);
});

test("新建连接：名称可以不填；报错在表单里、光标到出错的那一项、改了就消失；记住上次新建的类型；同类数据库之间换类型不丢已填的；跳板机下拉框按名字排、带着分组", async ({ page }) => {
  await seed(page);
  const { row } = ui(page);
  const dlg = page.getByRole("dialog", { name: "新建连接" });
  const kind = dlg.locator("select").first();
  const host = dlg.getByPlaceholder("IP 或域名");

  await page.getByTitle("新建连接").click();
  await expect(kind).toHaveValue("ssh");
  // 跳板机下拉框：按名字排，带着所在的分组
  const jumps = dlg.locator("select").filter({ hasText: "不使用（直连）" }).locator("option");
  await expect(jumps).toHaveText(["不使用（直连）", "dev-box（root@192.168.1.20） · 测试", "jump（root@203.0.113.9）", "web-01（root@10.0.0.1） · 生产"]);
  // 没填主机：说明原因，光标到主机那一格；一改就不再显示（原来红字一直留着）
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByRole("alert")).toHaveText("请填写主机地址");
  await expect(host).toBeFocused();
  await host.fill("10.9.9.9");
  await expect(dlg.getByRole("alert")).toHaveCount(0);
  // 端口不对：光标到端口那一格
  await dlg.getByPlaceholder("22", { exact: true }).fill("99999");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByRole("alert")).toHaveText("端口必须是 1–65535 的整数");
  await expect(dlg.getByPlaceholder("22", { exact: true })).toBeFocused();
  await dlg.getByPlaceholder("22", { exact: true }).fill("");
  // 名称没填：用主机地址当名字（原来必须填）
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await expect(row(/10\.9\.9\.9/)).toHaveAttribute("aria-selected", "true");
  expect((await mock(page)).connections.find((c) => c.host === "10.9.9.9")!.name).toBe("10.9.9.9");

  // 建一个 MySQL：下次点「新建连接」先摆的就是 MySQL（原来每次都从 SSH 开始）
  await page.getByTitle("新建连接").click();
  await kind.selectOption("mysql");
  await host.fill("db1.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByTitle("新建连接").click();
  await expect(kind).toHaveValue("mysql");
  // 同一类之间换（MySQL → PostgreSQL）：填好的数据库名、只读留着（原来一换类型就全清空）
  await dlg.getByPlaceholder("可留空").fill("shop");
  await dlg.getByLabel("只读模式（禁止写操作）").check();
  await kind.selectOption("postgres");
  await expect(dlg.getByPlaceholder("可留空")).toHaveValue("shop");
  await expect(dlg.getByLabel("只读模式（禁止写操作）")).toBeChecked();
  // 换到别的类（Redis）再换回来：各有各的选项，不留
  await kind.selectOption("redis");
  await kind.selectOption("mysql");
  await expect(dlg.getByPlaceholder("可留空")).toHaveValue("");
  // 「环境」那一栏的说明跟着类型走（原来 SSH 连接上也写着 FLUSHDB / DROP）
  await expect(dlg.getByText(/DROP、TRUNCATE、不带 WHERE/)).toBeVisible();
  await kind.selectOption("ssh");
  await expect(dlg.getByText(/同步键盘输入时，里面有它就要先确认/)).toBeVisible();
  await expect(dlg.getByText(/DROP、TRUNCATE/)).toHaveCount(0);
  await dlg.getByRole("button", { name: "取消" }).click();
});

test("新建连接：勾了「保存后打开」建好就直接打开；连接建好了但密码没存上时，再点保存不会多建一条", async ({ page }) => {
  const { row } = ui(page);
  const dlg = page.getByRole("dialog", { name: "新建连接" });
  const count = async () => (await mock(page)).connections.length;

  // 密码存不上（系统钥匙串没授权）：连接已经建出来了，对话框里说清楚
  await page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.secretFail = true));
  await page.getByTitle("新建连接").click();
  await dlg.getByPlaceholder("例如：生产-订单库").fill("box");
  await dlg.getByPlaceholder("IP 或域名").fill("10.3.3.3");
  await dlg.locator('input[type="password"]').fill("pw123456");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByRole("alert")).toContainText("连接已经建好了，但密码没存上");
  await expect(dlg.getByRole("alert")).toContainText("没有拿到钥匙串的授权");
  expect(await count()).toBe(1);
  // 树里已经有它了（对话框开着，后面的行按角色找不到，用 CSS 选择器）
  await expect(page.locator('[role="treeitem"]', { hasText: "box" })).toHaveCount(1);
  // 再点保存：改的是刚建的那一条，不是再建一条（原来每点一次多一条一样的）
  await dlg.getByPlaceholder("IP 或域名").fill("10.3.3.4");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByRole("alert")).toContainText("没存上");
  expect(await count()).toBe(1);
  await page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.secretFail = false));
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  const m = await mock(page);
  expect(m.connections).toHaveLength(1);
  expect(m.connections[0]).toMatchObject({ name: "box", host: "10.3.3.4" });
  expect(m.secrets[m.connections[0].id]).toEqual({ password: "pw123456" });

  // 保存后打开：勾上，建好就开标签；下次还勾着
  await page.getByTitle("新建连接").click();
  await expect(dlg.getByLabel("保存后打开")).not.toBeChecked();
  await dlg.getByLabel("保存后打开").check();
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await expect(page.getByRole("tab", { name: /r\.local/ })).toBeVisible();
  await page.getByTitle("新建连接").click();
  await expect(dlg.getByLabel("保存后打开")).toBeChecked();
  await dlg.getByRole("button", { name: "取消" }).click();
  // 编辑已有连接时没有这一项
  await row(/box/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "编辑…" }).click();
  await expect(page.getByRole("dialog", { name: /编辑连接/ }).getByLabel("保存后打开")).toHaveCount(0);
});

test("⌘K：最近打开过的排在前面；每一行带着分组；方向键选到的那一行跟着滚进看得见的地方；列不完的说一声", async ({ page }) => {
  const prod = await group(page, "生产");
  const testing = await group(page, "测试");
  for (let i = 1; i <= 60; i++) await conn(page, `srv-${String(i).padStart(2, "0")}`, "redis", `10.0.1.${i}`, prod.id);
  await conn(page, "web-01", "redis", "10.0.0.1", prod.id);
  await conn(page, "web-01", "redis", "10.9.0.1", testing.id);
  await page.reload();
  const dlg = page.getByRole("dialog", { name: "快速打开连接" });
  const box = dlg.getByPlaceholder("输入连接名称、主机、类型或分组…");
  const active = dlg.locator('[data-active="true"]');

  await page.keyboard.press("Meta+k");
  // 62 个连接：先列 50 个，剩下的说一声
  await expect(dlg.locator("[data-quick-more]")).toContainText("还有 12 个没列出来");
  // ↓ 按到一屏以外：高亮的那一行跟着滚（原来它会跑到看不见的地方）
  for (let i = 0; i < 20; i++) await box.press("ArrowDown");
  await expect(active).toContainText("srv-21");
  await expect(active).toBeInViewport({ ratio: 1 });
  // 两个分组里各有一个 web-01：每一行末尾带着分组，分得清
  await box.fill("web-01");
  await expect(dlg.locator("[data-quick-group]")).toHaveText(["生产", "测试"]);
  // 按分组搜
  await box.fill("web 测试");
  await expect(dlg.locator("[data-active]")).toHaveCount(1);
  await box.fill("srv-37");
  await box.press("Enter");
  await expect(page.getByRole("tab", { name: /srv-37/ })).toBeVisible();

  // 再打开：最近打开过的排在最前面（原来是库里的顺序）
  await page.keyboard.press("Meta+k");
  await expect(dlg.locator("[data-active]").first()).toContainText("srv-37");
  await expect(dlg.locator("[data-active]").nth(1)).toContainText("srv-01");
  await page.keyboard.press("Escape");
});

test("导入连接：本机已经有的默认不勾并标出来；每条自己的注意事项直接显示；选完文件直接读出来，路径框里回车也读", async ({ page }) => {
  const scans = async () => (await mock(page)).importScans.length;
  // 本机已经有一个 Redis r.local:6380（导入的文件里也有它）
  await conn(page, "old-cache", "redis", "r.local", null, { port: 6380 });
  await page.reload();
  await page.getByTitle(/导入会话/).click();
  const dlg = page.getByRole("dialog", { name: "导入连接" });
  // 路径框里按回车就读取
  await dlg.getByPlaceholder("留空使用 ~/.ssh/config").press("Enter");
  await expect(dlg.getByText("找到 5 条，已选 4 条")).toBeVisible();
  await expect(dlg.locator("[data-import-dup]")).toHaveText("（有 1 条本机已经有了，默认没勾）");
  const cache = dlg.getByRole("row", { name: /cache/ });
  await expect(cache.locator("[data-import-exists]")).toHaveText("已有");
  await expect(dlg.getByLabel("导入 cache")).not.toBeChecked();
  await expect(dlg.getByLabel("导入 web")).toBeChecked();
  // 这一条自己的注意事项直接写在名字下面（原来只有鼠标停在那一行上才看得到）；每条都有的那句不重复
  await expect(cache.locator("[data-import-note]")).toHaveText("原连接配置了多个主机，只导入了第一个");
  await expect(dlg.getByRole("row", { name: /web/ }).locator("[data-import-note]")).toHaveCount(0);

  // 选完文件直接读出来（原来还要再点一下「读取」）
  await dlg.locator("select").first().selectOption("navicat");
  await expect(dlg.getByText(/找到 5 条/)).toHaveCount(0);
  const before = await scans();
  await dlg.getByRole("button", { name: "选文件…" }).click();
  await expect(dlg.getByText("找到 5 条，已选 4 条")).toBeVisible();
  expect(await scans()).toBe(before + 1);

  // 导入之后再读一遍同一份：全都已经有了，一条都不勾（原来再导一次就每个连接多出一份）
  await dlg.getByRole("button", { name: "导入 4 项" }).click();
  await expect(dlg.getByText(/已导入 4 个连接/)).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();
  await page.getByTitle(/导入会话/).click();
  await dlg.getByPlaceholder("留空使用 ~/.ssh/config").press("Enter");
  await expect(dlg.getByText("找到 5 条，已选 0 条")).toBeVisible();
  await expect(dlg.locator("[data-import-dup]")).toHaveText("（有 5 条本机已经有了，默认没勾）");
  await expect(dlg.getByRole("button", { name: "导入 0 项" })).toBeDisabled();
});

test("设置：恢复默认先问一句，而且不动文件面板的偏好；连接树空白处右键能直达备份；备份说明里写了私钥文件不在备份里", async ({ page }) => {
  await page.evaluate(() => {
    localStorage.setItem("qimen.sftp.onExists", "skip");
    localStorage.setItem("qimen.sftp.hidden", "1");
  });
  await page.getByRole("button", { name: "设置" }).click();
  const dlg = page.getByRole("dialog", { name: "设置", exact: true });
  const reset = dlg.getByRole("button", { name: "恢复默认" });
  // 本来就是默认设置：不用点
  await expect(reset).toBeDisabled();
  await expect(dlg.getByText("历史行数")).toBeVisible();
  // 长的勾选项是「标题一行 + 说明一行」（原来说明都在括号里，一项折成两行，几项上下贴在一起）
  await expect(dlg.locator("label", { hasText: "重启后恢复上次打开的标签" }).locator("[data-checkbox-hint]")).toHaveText("只恢复标签和连接，不恢复终端里的历史输出");
  await expect(dlg.locator("label", { hasText: "窗口不在前台时发系统通知" }).locator("[data-checkbox-hint]")).toContainText("等你输密码");
  // 自动备份、版本与更新那两块各有一个带说明的勾选框，不算在「终端行为」里
  await expect(dlg.locator("[data-checkbox-hint]")).toHaveCount(6 + 1 + 1);
  await expect(dlg.locator("[data-update-section] [data-checkbox-hint]")).toHaveCount(1);
  await expect(dlg.locator("[data-auto-backup] [data-checkbox-hint]")).toHaveCount(1);
  await dlg.getByLabel("字号").fill("20");
  await dlg.getByLabel("关闭已连接的标签 / 分屏窗格前先确认").uncheck();
  await reset.click();
  const ask = page.getByRole("dialog", { name: "恢复默认设置" });
  // 取消：什么都不变
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(dlg.getByLabel("字号")).toHaveValue("20");
  await reset.click();
  await ask.getByRole("button", { name: "恢复默认" }).click();
  await expect(ask).toBeHidden();
  await expect(dlg.getByLabel("字号")).not.toHaveValue("20");
  await expect(dlg.getByLabel("关闭已连接的标签 / 分屏窗格前先确认")).toBeChecked();
  // 文件面板自己的偏好不在这一页上，不动（原来「恢复默认」顺手把它们也清了）
  expect(await page.evaluate(() => [localStorage.getItem("qimen.sftp.onExists"), localStorage.getItem("qimen.sftp.hidden")])).toEqual(["skip", "1"]);
  await dlg.getByRole("button", { name: "完成" }).click();

  // 连接树空白处右键：直达备份（原来只能从右下角的小齿轮进去、再滚到最下面）
  await page.getByRole("tree", { name: "连接" }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "备份 / 恢复…" }).click();
  await expect(dlg.getByRole("button", { name: "导出备份…" })).toBeInViewport();
  await expect(dlg.locator("[data-backup-excluded]")).toContainText("私钥文件本身");
  await dlg.getByRole("button", { name: "完成" }).click();
  await expect(dlg).toBeHidden();

  // macOS 应用菜单里的「设置…」（后端发事件过来）：打开设置；有别的对话框开着的时候不理
  const menu = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { emitEvent: (e: string, p: unknown) => void } }).__QIMEN_MOCK__.emitEvent("qimen://open-settings", null));
  await menu();
  await expect(dlg).toBeVisible();
  await dlg.getByRole("button", { name: "完成" }).click();
  await page.getByTitle("新建连接").click();
  await expect(page.getByRole("dialog", { name: "新建连接" })).toBeVisible();
  await menu();
  await page.waitForTimeout(300);
  expect(await page.locator('[role="dialog"]').count()).toBe(1);
});

test("连接树：分组右键能「移到」别的分组 / 最外层（不用拖）；拖着连接到列表边上时列表自己滚，屏幕外面的分组也拖得进去", async ({ page }) => {
  const s = await seed(page);
  const { tree, row } = ui(page);
  const parentOf = async (name: string) => (await mock(page)).groups.find((g) => g.name === name)!.parentId;
  const submenu = page.locator('[role="menu"]').last();

  // 分组「移到」：它自己不列，现在所在的位置（最外层）点不了
  await row(/^测试/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "移到" }).click();
  await expect(submenu.getByRole("menuitem", { name: "（最外层）" })).toBeDisabled();
  await expect(submenu.getByRole("menuitem", { name: "测试" })).toHaveCount(0);
  await submenu.getByRole("menuitem", { name: "订单" }).click();
  await expect.poll(() => parentOf("测试")).toBe(s.orders.id);
  // 挪进去的地方展开着，看得到它
  await expect(row(/^测试/)).toBeVisible();
  // 「生产」下面的分组都不能当它的去处（挪进去就成环了）：只剩「最外层」，而它本来就在最外层
  await row(/^生产/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "移到" }).click();
  await expect(submenu.getByRole("menuitem")).toHaveCount(1);
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  // 挪回最外层
  await row(/^测试/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "移到" }).click();
  await submenu.getByRole("menuitem", { name: "（最外层）" }).click();
  await expect.poll(() => parentOf("测试")).toBe(null);

  // 连接多到一屏放不下：把最下面的一个拖到最上面的分组里
  for (let i = 1; i <= 40; i++) await conn(page, `c-${String(i).padStart(2, "0")}`, "redis", `10.1.0.${i}`, null);
  await page.reload();
  await tree.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(row(/^生产/)).not.toBeInViewport();
  const from = (await row(/c-40/).boundingBox())!;
  const box = (await tree.boundingBox())!;
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(from.x + from.width / 2 + 12, from.y + from.height / 2 - 12, { steps: 3 });
  // 拖到列表的上边：列表自己往上滚（原来不会滚，屏幕外面的分组拖不进去）
  await page.mouse.move(from.x + from.width / 2, box.y + 10, { steps: 8 });
  await expect.poll(() => tree.evaluate((el) => el.scrollTop), { timeout: 10_000 }).toBe(0);
  // 指针没动、是列表在它底下滚过去的：落点也跟着变。现在指针底下正是最上面的「生产」，直接松手
  await expect(row(/^生产/)).toBeInViewport();
  await page.mouse.up();
  await expect.poll(async () => (await mock(page)).connections.find((c) => c.name === "c-40")!.groupId).toBe(s.prod.id);
});

test("窗口标题跟着当前标签走（原来永远是「Qimen」）", async ({ page }) => {
  const title = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { windowTitle?: string } }).__QIMEN_MOCK__.windowTitle);
  await expect.poll(title).toBe("Qimen");
  await conn(page, "cache-a", "redis", "r.local", null);
  await conn(page, "cache-b", "redis", "r2.local", null);
  await page.reload();
  const { row } = ui(page);
  await row(/cache-a/).dblclick();
  await expect.poll(title).toBe("cache-a — Qimen");
  await row(/cache-b/).dblclick();
  await expect.poll(title).toBe("cache-b — Qimen");
  await page.getByRole("tab", { name: /cache-a/ }).click();
  await expect.poll(title).toBe("cache-a — Qimen");
  // 部署页面盖在上面的时候
  await page.getByRole("button", { name: "部署", exact: true }).click();
  await expect.poll(title).toBe("部署 — Qimen");
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await expect.poll(title).toBe("cache-a — Qimen");
  // 标签都关了：只剩「Qimen」
  await page.getByRole("tab", { name: /cache-a/ }).getByLabel("关闭标签").click();
  await expect.poll(title).toBe("cache-b — Qimen");
  await page.getByRole("tab", { name: /cache-b/ }).getByLabel("关闭标签").click();
  await expect.poll(title).toBe("Qimen");
});

test("连接树：分组右键「导出…」——只导出这个分组（可选连同子分组），连同经过的跳板机和上级分组", async ({ page }) => {
  await seed(page);
  const t = ui(page);
  await t.row(/^生产/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "导出…" }).click();
  const dlg = page.getByRole("dialog", { name: "导出分组「生产」" });
  await expect(dlg.locator('[data-export-scope="group"]')).toContainText("经过的跳板机");
  await expect(dlg.getByLabel("连同子分组")).toBeChecked();
  await dlg.getByRole("radio", { name: /用口令加密/ }).check();
  await dlg.locator('input[type="password"]').nth(0).fill("secret-1");
  await dlg.locator('input[type="password"]').nth(1).fill("secret-1");
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  // 生产（web-01）+ 子分组订单（order-db / order-cache）+ web-01 的跳板 jump
  await expect(dlg.getByText(/已导出 4 个连接/)).toBeVisible();
  await expect(dlg.getByText(/qimen-生产-\d{8}-\d{4}\.qimen-backup/)).toBeVisible();
  let b = (await mock(page)) as unknown as { backup: { scope: unknown; connections: Conn[]; groups: { name: string }[]; snippets: unknown[]; flash: unknown } };
  expect(b.backup.scope).toEqual({ kind: "group", id: expect.any(String), recursive: true });
  expect(b.backup.connections.map((c) => c.name).sort()).toEqual(["jump", "order-cache", "order-db", "web-01"]);
  expect(b.backup.groups.map((g) => g.name).sort()).toEqual(["归档", "订单", "生产"].sort());
  expect([b.backup.snippets, b.backup.flash]).toEqual([[], null]);
  await dlg.getByRole("button", { name: "完成" }).click();

  // 不带子分组：只有生产里的 web-01 和它的跳板
  await t.row(/^生产/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "导出…" }).click();
  await dlg.getByLabel("连同子分组").uncheck();
  await dlg.getByRole("radio", { name: /用口令加密/ }).check();
  await dlg.locator('input[type="password"]').nth(0).fill("secret-1");
  await dlg.locator('input[type="password"]').nth(1).fill("secret-1");
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText(/已导出 2 个连接/)).toBeVisible();
  b = (await mock(page)) as unknown as typeof b;
  expect(b.backup.connections.map((c) => c.name).sort()).toEqual(["jump", "web-01"]);
  await dlg.getByRole("button", { name: "完成" }).click();

  // 没有子分组的分组：不给那个勾；子分组导出时带着上级（恢复回原来的层级）
  await t.row(/^生产/).click();
  await t.row(/^订单/).click({ button: "right" });
  await page.getByRole("menuitem", { name: "导出…" }).click();
  const sub = page.getByRole("dialog", { name: "导出分组「订单」" });
  await expect(sub.getByLabel("连同子分组")).toHaveCount(0);
  await sub.getByRole("radio", { name: /用口令加密/ }).check();
  await sub.locator('input[type="password"]').nth(0).fill("secret-1");
  await sub.locator('input[type="password"]').nth(1).fill("secret-1");
  await sub.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(sub.getByText(/已导出 2 个连接、2 个分组/)).toBeVisible();
});
