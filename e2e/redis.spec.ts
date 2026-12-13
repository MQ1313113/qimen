// Redis 客户端的界面测试（第二轮打磨的第五批）：断线重连、搜索键、键树、集合类的编辑、库下拉框、命令行、批量删除。
// 更早的 Redis 用例在 polish.spec.ts 里。
import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type Key = { type: string; value: unknown; ttl: number };
type R = {
  redisDb: Record<number, Record<string, Key>>;
  redisCur: number;
  redisDown?: boolean;
  redisConnectFail?: boolean;
  redisNoInfo?: boolean;
  redisSelectFail?: boolean;
  redisWriteFail?: boolean;
  redisWriteDelay?: number;
  redisScanStall?: number;
  redisScanPage?: number;
  redisPreviewLimit?: number;
  redisPreviewDelay?: number;
  redisReadFail?: string[];
  redisSlowKeys?: Record<string, number>;
  redisScanDelay?: Record<string, number>;
  redisScans?: { cursor: number; pattern: string }[];
  redisReads?: { key: string; filter: string | null; limit: number | null; reverse?: boolean; tail?: boolean }[];
  redisPings?: number;
  redisPingFail?: number;
  redisBusy?: boolean;
  redisMaster?: string;
  clipboard?: string;
  clipboardFail?: boolean;
  redisSelects?: number[];
  redisExec?: string[];
  redisBulkBatches?: number[];
};

/** 看模拟后端里的一项 */
const peek = <K extends keyof R>(page: Page, key: K) => page.evaluate((k) => (window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__[k], key) as Promise<R[K]>;
/** 改模拟后端的开关 */
const tweak = (page: Page, patch: Partial<R>) => page.evaluate((p) => void Object.assign((window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__, p), patch);
/** 往某个库里放几个键（放完要点一下「刷新」界面才看得到） */
const seed = (page: Page, keys: Record<string, Key>, dbNo = 0) =>
  page.evaluate(
    ([k, n]) => {
      const all = (window as unknown as { __QIMEN_MOCK__: R }).__QIMEN_MOCK__.redisDb;
      all[n] = { ...(all[n] ?? {}), ...k };
    },
    [keys, dbNo] as const,
  );
const S = (value: string, ttl = -1): Key => ({ type: "string", value, ttl });
const scans = async (page: Page) => (await peek(page, "redisScans"))?.length ?? 0;

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

async function openRedis(page: Page, opts: { name?: string; prod?: boolean; cluster?: boolean; before?: () => Promise<unknown> } = {}) {
  const name = opts.name ?? "cache";
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  if (opts.cluster) await dlg.getByRole("combobox", { name: "模式" }).selectOption("cluster");
  await dlg.getByPlaceholder("例如：生产-订单库").fill(name);
  await dlg.getByPlaceholder("IP 或域名").fill("r.local");
  if (opts.prod) await dlg.getByText("生产环境（危险操作需二次确认）").click();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await opts.before?.();
  await page.getByRole("treeitem", { name: new RegExp(name) }).dblclick();
}

const ui = (page: Page) => {
  const tree = page.getByRole("tree", { name: "Redis 键" });
  return {
    tree,
    item: (name: string) => tree.getByRole("treeitem", { name, exact: true }),
    /** 树里现在看得到的行，从上到下 */
    labels: () => tree.getByRole("treeitem").evaluateAll((els) => els.map((e) => e.getAttribute("aria-label"))),
    refresh: () => page.getByTitle("刷新", { exact: true }).click(),
    head: page.getByText("Redis 7.2.4"),
    dbSelect: page.locator("[data-redis-db] select"),
    search: page.getByPlaceholder("搜索键：order 或 user:*"),
    value: page.getByLabel("值", { exact: true }),
    status: page.locator("[data-redis-status]"),
    error: page.locator("[data-redis-error]"),
  };
};

test("Redis：一开始没连上能重试；连上之后断了，在标签里就能重新连上——所在的库、选中的键、没保存的修改都还在；读不出来的键有原因、能重试", async ({ page }) => {
  const { item, refresh, head, dbSelect, value, status } = ui(page);
  await openRedis(page, { before: () => tweak(page, { redisConnectFail: true }) });
  // 没连上：说清是哪个连接、什么原因，给「重新连接」（原来只有顶上一行截断的字，标签里是空的，只能关掉重开）
  const failed = page.locator("[data-redis-connect-error]");
  await expect(failed).toContainText("没有连上「cache」");
  await expect(failed).toContainText("连接被拒绝");
  await expect(status).toHaveAttribute("data-redis-status", "lost");
  await failed.getByRole("button", { name: "重新连接" }).click();
  await expect(failed).toContainText("连接被拒绝");
  await tweak(page, { redisConnectFail: false });
  await failed.getByRole("button", { name: "重新连接" }).click();
  await expect(head).toBeVisible();
  await expect(failed).toHaveCount(0);
  await expect(status).toHaveAttribute("data-redis-status", "ready");

  // 换到 DB 1，打开一个键，改了不保存
  await dbSelect.selectOption("1");
  await item("other").click();
  await expect(value).toHaveValue("1");
  await value.fill("1x");
  await expect(page.locator("[data-redis-dirty]")).toBeVisible();

  // 连接断了（经 SSH 隧道、隧道没了的那种：不重新连接就一直不通）
  await tweak(page, { redisDown: true });
  await refresh();
  const lost = page.locator("[data-redis-lost]");
  await expect(lost).toContainText("和 Redis 的连接断开了：连接被对方中断");
  await expect(status).toHaveAttribute("data-redis-status", "lost");
  // 键、没保存的修改都还在
  await expect(item("other")).toBeVisible();
  await expect(value).toHaveValue("1x");
  // 直连的 Redis 断了会自己连回来：后面有命令做成了，这条提示自己收起来，不用点「重新连接」
  await tweak(page, { redisDown: false });
  await refresh();
  await expect(lost).toHaveCount(0);
  await expect(status).toHaveAttribute("data-redis-status", "ready");
  await tweak(page, { redisDown: true });
  await refresh();
  await expect(lost).toBeVisible();
  // 重连没连上：提示留着、换成这次的原因，界面不清空
  await tweak(page, { redisConnectFail: true });
  await lost.getByRole("button", { name: "重新连接" }).click();
  await expect(lost).toContainText("连接被拒绝");
  await expect(failed).toHaveCount(0);
  await expect(value).toHaveValue("1x");
  // 连上了：回到原来的库（新连上的会话在 DB 0 上）、原来的键，没保存的修改还在
  await tweak(page, { redisConnectFail: false });
  await lost.getByRole("button", { name: "重新连接" }).click();
  await expect(lost).toHaveCount(0);
  await expect(status).toHaveAttribute("data-redis-status", "ready");
  await expect(dbSelect).toHaveValue("1");
  expect(await peek(page, "redisCur")).toBe(1);
  await expect(item("other")).toBeVisible();
  await expect(value).toHaveValue("1x");
  await expect(page.locator("[data-redis-dirty]")).toBeVisible();
  // 接着保存：写进去的是 DB 1
  await page.getByRole("button", { name: /保存/ }).click();
  await expect.poll(async () => (await peek(page, "redisDb"))[1].other.value).toBe("1x");
  await expect(page.locator("[data-redis-dirty]")).toHaveCount(0);

  // 某个键读不出来：原因写在右边，能重试（原来右边一直停在「读取中…」）
  await dbSelect.selectOption("0");
  await tweak(page, { redisReadFail: ["queue"] });
  await item("queue").click();
  const readError = page.locator("[data-redis-read-error]");
  await expect(readError).toContainText("这个键没读出来");
  await expect(readError).toContainText("WRONGTYPE");
  await expect(page.getByText("读取中…")).toHaveCount(0);
  await tweak(page, { redisReadFail: [] });
  await readError.getByRole("button", { name: "重试" }).click();
  await expect(page.getByRole("cell", { name: "c", exact: true })).toBeVisible();
  await expect(readError).toHaveCount(0);

  // 读得慢的键还没回来就点了别的键：显示的是后点的那个（原来哪个后回来就显示哪个，键名和内容会对不上）
  await tweak(page, { redisSlowKeys: { tags: 400 } });
  await item("tags").click();
  await item("queue").click();
  await expect(page.getByRole("cell", { name: "c", exact: true })).toBeVisible();
  await page.waitForTimeout(600);
  await expect(page.getByRole("cell", { name: "c", exact: true })).toBeVisible();
  await expect(page.getByText("List", { exact: true })).toBeVisible();
  await expect(page.getByText("Set", { exact: true })).toHaveCount(0);
});

test("Redis 键树：前缀在前、按名字排好（数字按大小）；能用键盘走；既是键又是前缀的能展开", async ({ page }) => {
  const { tree, item, labels, refresh, head, value } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, { "user:10": S("x"), "user:0": S("y"), "job:1": S("j"), "job:1:logs": { type: "list", value: ["l1"], ttl: -1 } });
  await refresh();
  // 前缀在前、键在后，各自按名字排（原来是服务器扫出来的顺序，前缀和键混在一起）
  await expect.poll(labels).toEqual(["big", "job", "session", "user", "queue", "rank", "tags"]);
  // 整棵树只占一个 Tab 位置（原来每一行都要 Tab 一下）
  await expect(tree.locator('[role="treeitem"][tabindex="0"]')).toHaveCount(1);

  // 键盘：↓ 走行，→ 展开、再按进去，回车打开，← 回上一级、再按收起，Home / End 到头尾（原来行上按什么都没反应）
  await item("big").focus();
  for (let i = 0; i < 3; i++) await page.keyboard.press("ArrowDown");
  await expect(item("user")).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await expect(item("user")).toHaveAttribute("aria-expanded", "true");
  // 数字按大小排：0、1、2、10（按字面排的话 10 在 2 前面）
  await expect.poll(labels).toEqual(["big", "job", "session", "user", "user:0", "user:1", "user:2", "user:10", "queue", "rank", "tags"]);
  await page.keyboard.press("ArrowRight");
  await expect(item("user:0")).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(value).toHaveValue('{\n  "name": "张三"\n}');
  await expect(item("user:1")).toBeFocused();
  // 「保存」就在眼前，不用往下滚（原来文本框那一块比能放的地方高出一截，「保存」总被挤到看不见的地方）
  await expect(page.getByRole("button", { name: /保存/ })).toBeInViewport({ ratio: 1 });
  await page.keyboard.press("ArrowLeft");
  await expect(item("user")).toBeFocused();
  await page.keyboard.press("ArrowLeft");
  await expect(item("user")).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("End");
  await expect(item("tags")).toBeFocused();
  await page.keyboard.press("Home");
  await expect(item("big")).toBeFocused();

  // 既是一个键、下面又有别的键（job:1 和 job:1:logs）：点它 = 打开这个键，顺手把下面的展开（原来怎么点都展不开）
  await item("job").click();
  await item("job:1").click();
  await expect(value).toHaveValue("j");
  await expect(item("job:1:logs")).toBeVisible();
  // 要收起来点前面的小箭头：只是收起，不打开这个键（右边开着的还是原来那个）
  await item("queue").click();
  await expect(page.getByRole("cell", { name: "c", exact: true })).toBeVisible();
  await item("job:1").locator("[data-tree-toggle]").click();
  await expect(item("job:1:logs")).toBeHidden();
  await expect(item("queue")).toHaveAttribute("aria-current", "true");
  await expect(page.getByRole("cell", { name: "c", exact: true })).toBeVisible();
});

test("Redis 搜索键：⌘F 到搜索框；不写通配符按「名字里带这几个字」找；能一下清空；库大没扫完时不说「没有」、接着扫；空库和搜不到说法不同", async ({ page }) => {
  const { item, labels, refresh, head, dbSelect, search } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, { "user:10": S("x") });
  await refresh();
  await item("queue").click();
  // ⌘F：焦点到键的搜索框（原来跑到左边的「搜索连接」去了）
  await page.keyboard.press("Meta+f");
  await expect(search).toBeFocused();

  // 没写通配符：按「名字里带这几个字」找（原来只找名字正好叫 ser 的键，等于找不到），并说一声实际用的模式
  await search.fill("ser");
  await search.press("Enter");
  await expect(page.locator("[data-redis-pattern-note]")).toContainText("*ser*");
  await expect(item("user:1")).toBeVisible();
  await expect(item("queue")).toHaveCount(0);
  expect((await peek(page, "redisScans"))!.at(-1)!.pattern).toBe("*ser*");
  // 写了通配符的照写的来
  await search.fill("user:1*");
  await search.press("Enter");
  await expect(page.locator("[data-redis-pattern-note]")).toHaveCount(0);
  await expect.poll(labels).toEqual(["user", "user:1", "user:10"]);
  // 清空：回到全部键，光标还在框里
  await page.getByRole("button", { name: "清空搜索" }).click();
  await expect(search).toHaveValue("");
  await expect(search).toBeFocused();
  await expect(item("queue")).toBeVisible();

  // 搜得慢的那次还没回来就搜了别的：列表是后搜的那次的（原来先搜的回来得晚，会把结果换掉）
  await tweak(page, { redisScanDelay: { "user:*": 400 } });
  await search.fill("user:*");
  await search.press("Enter");
  await search.fill("queue");
  await search.press("Enter");
  await expect.poll(labels).toEqual(["queue"]);
  await page.waitForTimeout(600);
  expect(await labels()).toEqual(["queue"]);
  await tweak(page, { redisScanDelay: {} });

  // 库大、匹配的键少：扫了一阵还没碰到。不说「没有匹配的键」（大部分键还没看过），自己接着扫了 10 轮才停下来问
  await seed(page, { "order:7": S("o") });
  await tweak(page, { redisScanStall: 25 });
  const before = await scans(page);
  await search.fill("order:*");
  await search.press("Enter");
  const unfinished = page.locator("[data-redis-scan-unfinished]");
  await expect(unfinished).toContainText("还没扫完，暂时没找到匹配的键");
  await expect(page.locator("[data-redis-empty]")).toHaveCount(0);
  expect((await scans(page)) - before).toBe(10);
  await unfinished.getByRole("button", { name: "继续扫描" }).click();
  await expect.poll(async () => (await scans(page)) - before).toBe(20);
  await expect(unfinished).toBeVisible();
  await unfinished.getByRole("button", { name: "继续扫描" }).click();
  await expect(item("order:7")).toBeVisible();
  await expect(unfinished).toHaveCount(0);

  // 空的库说「这个库是空的」，搜不到才说「没有匹配的键」（原来都是「没有匹配的键」）
  await page.getByRole("button", { name: "清空搜索" }).click();
  await dbSelect.selectOption("5");
  await expect(page.locator("[data-redis-empty]")).toHaveText("这个库是空的");
  await search.fill("zzz");
  await search.press("Enter");
  await expect(page.locator("[data-redis-empty]")).toHaveText("没有匹配的键");
});

test("Redis：保存、添加、删除、改名、新建之后不再把键列表从头扫一遍——「加载更多」出来的键还在；顶栏的键数跟着变", async ({ page }) => {
  const { item, refresh, head } = ui(page);
  await openRedis(page);
  await expect(head).toContainText("7 个键");
  // 一次只给 4 个：后 3 个要点「加载更多」才出来
  await tweak(page, { redisScanPage: 4 });
  await refresh();
  await expect(item("session")).toBeVisible();
  await expect(item("queue")).toHaveCount(0);
  await page.getByRole("button", { name: "加载更多…" }).click();
  await expect(item("queue")).toBeVisible();
  const before = await scans(page);

  // 往集合里加一个成员
  await item("tags").click();
  await page.getByPlaceholder("成员", { exact: true }).fill("z");
  await page.getByPlaceholder("成员", { exact: true }).press("Enter");
  await expect(page.getByRole("cell", { name: "z", exact: true })).toBeVisible();
  await expect(item("queue")).toBeVisible();
  // 删一个键：只把它从左边去掉
  await item("rank").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除键" }).click();
  await page.getByRole("dialog", { name: "删除键" }).getByRole("button", { name: "删除" }).click();
  await expect(item("rank")).toHaveCount(0);
  await expect(item("queue")).toBeVisible();
  await expect(head).toContainText("6 个键");
  // 新建一个键：加进左边，前缀自动展开
  await page.getByRole("button", { name: "新建键" }).click();
  const nk = page.getByRole("dialog", { name: "新建键" });
  await nk.getByPlaceholder("如 user:1001").fill("zz:new");
  await nk.getByLabel("值").fill("v");
  await nk.getByRole("button", { name: "创建" }).click();
  await expect(nk).toBeHidden();
  await expect(item("zz:new")).toBeVisible();
  await expect(item("queue")).toBeVisible();
  await expect(head).toContainText("7 个键");
  // 改名：左边只换这一个名字
  await item("queue").click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  const rename = page.getByRole("dialog", { name: "重命名键" });
  await rename.getByRole("textbox").fill("queue2");
  await rename.getByRole("button", { name: "确定" }).click();
  await expect(rename).toBeHidden();
  await expect(item("queue2")).toBeVisible();
  await expect(item("queue")).toHaveCount(0);
  await expect(item("tags")).toBeVisible();
  // 这几样都没有重新扫键（原来每做一样就从头扫一遍，「加载更多」出来的键就都没了）
  expect(await scans(page)).toBe(before);
});

test("Redis 集合类的编辑：修改是多行的、原样保存、没改成不关；回车添加，没加成输入框不清；连点两下只删一项；不是文本的字段名 / 成员也能改、能删", async ({ page }) => {
  const { item, refresh, head, error } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, {
    "h:multi": { type: "hash", value: ["note", "line1\nline2", "k1", "v1"], ttl: -1 },
    qlist: { type: "list", value: ["a", "b1", "c", "b2"], ttl: -1 },
    binset: { type: "set", value: [{ $binaryHex: "ff00" }, "plain"], ttl: -1 },
  });
  await refresh();
  await item("h").click();
  await item("h:multi").click();
  const hash = async () => (await peek(page, "redisDb"))[0]["h:multi"].value as string[];

  await page.getByRole("row", { name: /^note/ }).getByTitle("修改此项").click();
  const edit = page.getByRole("dialog", { name: "修改字段值" });
  await expect(edit).toContainText("字段 note");
  const box = edit.getByLabel("值");
  // 多行的值原样摆出来（原来是单行的输入框，换行会丢）
  await expect(box).toHaveValue("line1\nline2");
  await box.fill(" line1\nline2\nline3 ");
  // 没改成：对话框留着、说明原因、打的字还在（原来照样关掉，像是改成了）
  await tweak(page, { redisWriteFail: true });
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit.getByRole("alert")).toContainText("OOM");
  await expect(box).toHaveValue(" line1\nline2\nline3 ");
  await tweak(page, { redisWriteFail: false });
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  // 原样保存：换行、前后的空格都在（原来会把前后的空格去掉）
  await expect.poll(async () => (await hash())[1]).toBe(" line1\nline2\nline3 ");
  // 可以改成空的（原来不让）
  await page.getByRole("row", { name: /^k1/ }).getByTitle("修改此项").click();
  await edit.getByLabel("值").fill("");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await expect.poll(async () => (await hash())[3]).toBe("");

  // 回车就添加；加成了才清空输入框，光标回到「字段」接着加下一项
  const field = page.getByPlaceholder("字段", { exact: true });
  const val = page.getByPlaceholder("值", { exact: true });
  await field.fill("k2");
  await val.fill("v2");
  await val.press("Enter");
  await expect(page.getByRole("cell", { name: "k2", exact: true })).toBeVisible();
  await expect(field).toHaveValue("");
  await expect(field).toBeFocused();
  // 没加成：原因在顶上，输入框里的东西不清（原来照样清掉，要重打一遍）
  await tweak(page, { redisWriteFail: true });
  await field.fill("k3");
  await val.fill("v3");
  await val.press("Enter");
  await expect(error).toContainText("OOM");
  await expect(field).toHaveValue("k3");
  await expect(val).toHaveValue("v3");
  await tweak(page, { redisWriteFail: false });

  // 列表是按下标删的：服务器慢的时候连点两下，只删点的那一项（原来第二下把后面那一项也删了）
  await item("qlist").click();
  const list = async () => (await peek(page, "redisDb"))[0].qlist.value;
  await tweak(page, { redisWriteDelay: 300 });
  await page.locator("tbody tr").first().getByTitle("删除此项").dblclick();
  await expect.poll(list).toEqual(["b1", "c", "b2"]);
  await page.waitForTimeout(500);
  expect(await list()).toEqual(["b1", "c", "b2"]);
  await tweak(page, { redisWriteDelay: 0 });

  // 不是文本的成员：显示成 \xHH 的写法（原来是一段 {"$binaryHex":…}），能解码、能复制、能删
  // （原来名字送不回服务器，点了删除什么都不发生，后来干脆不给删）
  await seed(page, {
    binhash: { type: "hash", value: [{ $binaryHex: "ff01" }, "v1", "plain", "v2"], ttl: -1 },
    binz: { type: "zset", value: [{ $binaryHex: "fe02" }, "5", "plain", "7"], ttl: -1 },
  });
  await refresh();
  const stored = async (key: string) => (await peek(page, "redisDb"))[0][key].value;
  await item("binset").click();
  const binRow = page.getByRole("row", { name: /\\xff\\x00/ });
  await expect(binRow.locator("[data-binary-name]")).toHaveText("\\xff\\x00");
  await expect(page.locator("tbody")).not.toContainText("binaryHex");
  await binRow.click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制值" }).click();
  await expect.poll(() => peek(page, "clipboard")).toBe('"\\xff\\x00"');
  await binRow.click({ button: "right" });
  await page.getByRole("menuitem", { name: "解码查看…" }).click();
  const decodeDlg = page.getByRole("dialog");
  await expect(decodeDlg).toContainText("\\xff\\x00");
  await page.keyboard.press("Escape");
  await expect(decodeDlg).toBeHidden();
  await binRow.getByTitle("删除此项").click();
  await expect.poll(() => stored("binset")).toEqual(["plain"]);
  await expect(page.locator("tbody tr")).toHaveCount(1);
  // Hash：字段名不是文本的，改它的值改的是原来那个字段（不是多出一个）、也删得掉
  await item("binhash").click();
  const binField = page.getByRole("row", { name: /\\xff\\x01/ });
  await binField.getByTitle("修改此项").click();
  const binEdit = page.getByRole("dialog", { name: "修改字段值" });
  await expect(binEdit).toContainText("字段 \\xff\\x01");
  await binEdit.getByLabel("值", { exact: true }).fill("v1-改");
  await binEdit.getByRole("button", { name: "保存" }).click();
  await expect(binEdit).toBeHidden();
  await expect.poll(() => stored("binhash")).toEqual([{ $binaryHex: "ff01" }, "v1-改", "plain", "v2"]);
  await binField.getByTitle("删除此项").click();
  await expect.poll(() => stored("binhash")).toEqual(["plain", "v2"]);
  // ZSet：成员不是文本的，改分数、删除
  await item("binz").click();
  const binMember = page.getByRole("row", { name: /\\xfe\\x02/ });
  await binMember.getByTitle("修改此项").click();
  const scoreDlg = page.getByRole("dialog", { name: "修改成员分数" });
  await expect(scoreDlg).toContainText("成员 \\xfe\\x02");
  await scoreDlg.getByLabel("分数").fill("9");
  await scoreDlg.getByRole("button", { name: "保存" }).click();
  await expect(scoreDlg).toBeHidden();
  await expect.poll(() => stored("binz")).toEqual([{ $binaryHex: "fe02" }, "9", "plain", "7"]);
  await binMember.getByTitle("删除此项").click();
  await expect.poll(() => stored("binz")).toEqual(["plain", "7"]);
});

test("Redis 生产环境：删集合里的一项先问一句", async ({ page }) => {
  const { item } = ui(page);
  await openRedis(page, { name: "prod-cache", prod: true });
  await expect(page.getByText("生产保护")).toBeVisible();
  await item("session").click();
  await item("session:abc").click();
  await page.getByRole("row", { name: /^uid/ }).getByTitle("删除此项").click();
  const ask = page.getByRole("dialog", { name: "删除这一项" });
  await expect(ask).toContainText("生产环境");
  await expect(ask).toContainText("字段「uid」");
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(ask).toBeHidden();
  await expect(page.getByRole("cell", { name: "uid", exact: true })).toBeVisible();
  await page.getByRole("row", { name: /^uid/ }).getByTitle("删除此项").click();
  await ask.getByRole("button", { name: "删除" }).click();
  await expect(ask).toBeHidden();
  await expect(page.getByRole("cell", { name: "uid", exact: true })).toHaveCount(0);
});

test("Redis：大的集合能再多显示；Stream 是一行一条、新的在前；不认识的类型说明看不了；TTL 回车就设、填 0 拦下", async ({ page }) => {
  const { item, refresh, head, error } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, {
    longlist: { type: "list", value: Array.from({ length: 2500 }, (_, i) => `item${i}`), ttl: -1 },
    "s:events": {
      type: "stream",
      value: [
        ["1700000000000-0", ["a", "1", "b", "2"]],
        ["1700000001000-0", ["a", "3"]],
      ],
      ttl: -1,
    },
    "j:doc": { type: "ReJSON-RL", value: [], ttl: -1 },
  });
  await refresh();
  const rows = page.locator("tbody tr");
  const lastRead = async () => (await peek(page, "redisReads"))!.at(-1);

  await item("longlist").click();
  const note = page.locator("[data-truncated]");
  await expect(note).toContainText("共 2500 项，只显示前 1000 项");
  await expect(rows).toHaveCount(1000);
  // 再多显示一批（原来只看得到前 1000 项，后面的怎么都到不了）
  await note.locator("[data-more]").click();
  await expect(note).toContainText("只显示前 2000 项");
  await expect(rows).toHaveCount(2000);
  expect(await lastRead()).toEqual({ key: "longlist", filter: null, limit: 2000 });
  // 改了里面的东西之后重新读，还是显示这么多
  await rows.first().getByTitle("删除此项").click();
  await expect(note).toContainText("共 2499 项，只显示前 2000 项");
  expect(await lastRead()).toEqual({ key: "longlist", filter: null, limit: 2000 });
  await note.locator("[data-more]").click();
  await expect(note).toHaveCount(0);
  await expect(rows).toHaveCount(2499);
  // 换个键再回来：回到默认的 1000 项
  await item("queue").click();
  await item("longlist").click();
  await expect(rows).toHaveCount(1000);
  await expect(note).toContainText("只显示前 1000 项");

  // Stream：一行一条，新的在前，带时间（原来是一大段 JSON，给的还是最早的 100 条）
  await item("s").click();
  await item("s:events").click();
  const srows = page.locator("[data-stream] tbody tr");
  await expect(srows).toHaveCount(2);
  await expect(srows.nth(0)).toContainText("1700000001000-0");
  await expect(srows.nth(0)).toContainText("a = 3");
  await expect(srows.nth(0)).toContainText(/2023-11-1[45] \d\d:\d\d:\d\d/);
  await expect(srows.nth(1)).toContainText("b = 2");
  await expect(page.locator("[data-stream-note]")).toContainText("共 2 条");
  // 流没有「按字段筛选」那个框（原来有，填了不起作用）
  await expect(page.getByPlaceholder(/筛选/)).toHaveCount(0);

  // 模块自己的类型：说明看不了（原来是一个筛选框加一片空白）
  await item("j").click();
  await item("j:doc").click();
  await expect(page.locator("[data-redis-unknown-type]")).toContainText("暂不支持查看 ReJSON-RL 类型");
  await expect(page.getByPlaceholder(/筛选/)).toHaveCount(0);

  // TTL：在框里按回车就设（原来只能点按钮）
  await item("user").click();
  await item("user:2").click();
  const ttlOf = async () => (await peek(page, "redisDb"))[0]["user:2"].ttl;
  const ttl = page.getByLabel("TTL 秒");
  await ttl.fill("300");
  await ttl.press("Enter");
  await expect.poll(ttlOf).toBe(300);
  // 填 0 = 立刻删掉这个键：拦下来说明
  await ttl.fill("0");
  await ttl.press("Enter");
  await expect(error).toContainText("TTL 填 0 等于立刻删掉这个键");
  expect(await ttlOf()).toBe(300);
  // 清空再点「应用」= 永不过期
  await ttl.fill("");
  await page.getByRole("button", { name: "应用", exact: true }).click();
  await expect.poll(ttlOf).toBe(-1);
});

test("Redis 库下拉框：每个库后面带着键数；切不成的时候界面不乱；命令行里 SELECT 和下拉框是一回事；有没保存的修改时换库先问", async ({ page }) => {
  const { item, refresh, head, dbSelect, value, error } = ui(page);
  await openRedis(page);
  await expect(head).toContainText("7 个键");
  const option = (n: number) => dbSelect.locator(`option[value="${n}"]`);
  // 哪个库里有东西一眼看得出（原来是光秃秃的 DB 0～15，要一个个点进去看）
  await expect(option(0)).toHaveText("DB 0（7 个键）");
  await expect(option(1)).toHaveText("DB 1（1 个键）");
  await expect(option(2)).toHaveText("DB 2（空）");

  // 命令行里加一个键：键数跟着变（原来一直是连上那一刻的数）
  await page.getByTitle("命令行").click();
  const input = page.getByPlaceholder(/输入 Redis 命令/);
  // 打开命令行，光标就在输入框里
  await expect(input).toBeFocused();
  await input.fill("SET foo bar");
  await input.press("Enter");
  await expect(head).toContainText("8 个键");
  await expect(option(0)).toHaveText("DB 0（8 个键）");

  // 命令行里 SELECT：下拉框、键树、键数一起换（原来库是切了，下拉框还写着 DB 0）
  await input.fill("SELECT 1");
  await input.press("Enter");
  await expect(dbSelect).toHaveValue("1");
  await expect(item("other")).toBeVisible();
  await expect(head).toContainText("1 个键");
  // 切到没有的库：报错，哪儿都不变
  await input.fill("select 99");
  await input.press("Enter");
  await expect(page.getByText("ERR DB index is out of range")).toBeVisible();
  await expect(dbSelect).toHaveValue("1");
  await expect(item("other")).toBeVisible();

  // 下拉框里切不成（这个账号不许切库）：下拉框还是原来的库，键树也还在（原来下拉框先变成了新的库，树是空的）
  await tweak(page, { redisSelectFail: true });
  await dbSelect.selectOption("3");
  await expect(error).toContainText("NOPERM");
  await expect(dbSelect).toHaveValue("1");
  await expect(item("other")).toBeVisible();
  await tweak(page, { redisSelectFail: false });

  // 值改了还没保存：换库先问（原来直接换，改的内容就没了）
  await item("other").click();
  await value.fill("changed");
  await dbSelect.selectOption("0");
  const ask = page.getByRole("dialog", { name: "放弃修改？" });
  await expect(ask).toContainText("换到别的库");
  await ask.getByRole("button", { name: "取消" }).click();
  await expect(dbSelect).toHaveValue("1");
  await expect(value).toHaveValue("changed");
  // 命令行里换库同理：说一声，不换
  await input.fill("SELECT 0");
  await input.press("Enter");
  await expect(page.getByText(/改了还没保存。先保存或者放弃修改，再换库/)).toBeVisible();
  await expect(dbSelect).toHaveValue("1");
  await dbSelect.selectOption("0");
  await ask.getByRole("button", { name: "放弃修改" }).click();
  await expect(ask).toBeHidden();
  await expect(dbSelect).toHaveValue("0");
  await expect(item("queue")).toBeVisible();

  // INFO 用不了（托管的 Redis、限了权限的账号）：下拉框不带键数，顶栏的键数照样有
  await tweak(page, { redisNoInfo: true });
  await refresh();
  await expect(option(0)).toHaveText("DB 0");
  await expect(head).toContainText("8 个键");
});

test("Redis 命令行：会把连接弄坏的命令不执行并说明；只是看的命令不重扫键；翻历史不丢正打着的那一行；能清空输出、能拖高", async ({ page }) => {
  const { item, head } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await page.getByTitle("命令行").click();
  const input = page.getByPlaceholder(/输入 Redis 命令/);
  const out = page.locator("[data-redis-console]");
  const run = async (line: string) => {
    await input.fill(line);
    await input.press("Enter");
  };
  // 订阅、事务、一直等的命令：命令行和界面共用一条连接，执行了界面就用不了，所以不执行、说明原因
  for (const [line, word] of [
    ["SUBSCRIBE news", "订阅请用工具条上的「发布 / 订阅」"],
    ["MULTI", "可以用 EVAL 脚本"],
    ["BLPOP q 0", "超时写的是 0"],
  ]) {
    await run(line);
    await expect(out).toContainText(word);
  }
  // 界面照常能用
  await item("queue").click();
  await expect(page.getByRole("cell", { name: "c", exact: true })).toBeVisible();

  // 只是看的命令不重新扫键（原来每跑一条都从头扫一遍）；会改东西的才扫
  const before = await scans(page);
  await run("GET user:1");
  await expect(out).toContainText("张三");
  expect(await scans(page)).toBe(before);
  await run("SET k v");
  await expect(item("k")).toBeVisible();
  expect(await scans(page)).toBe(before + 1);

  // 正打着一半去翻历史，翻回来还在（原来一按 ↑ 这一行就没了）
  await input.fill("GET us");
  await input.press("ArrowUp");
  await expect(input).toHaveValue("SET k v");
  await input.press("ArrowUp");
  await expect(input).toHaveValue("GET user:1");
  await input.press("ArrowDown");
  await input.press("ArrowDown");
  await expect(input).toHaveValue("GET us");

  // 清空输出；敲过的命令还在
  await page.getByRole("button", { name: "清空", exact: true }).click();
  await expect(out).not.toContainText("张三");
  await expect(input).toBeFocused();
  await input.press("ArrowUp");
  await expect(input).toHaveValue("SET k v");

  // 拖上边那条线调高度，记住
  const height = async () => Math.round((await out.boundingBox())!.height);
  const h0 = await height();
  const sb = (await page.getByRole("separator", { name: "调整命令行高度" }).boundingBox())!;
  await page.mouse.move(sb.x + sb.width / 2, sb.y + 2);
  await page.mouse.down();
  await page.mouse.move(sb.x + sb.width / 2, sb.y - 98, { steps: 5 });
  await page.mouse.up();
  await expect.poll(height).toBe(h0 + 100);
  expect(await page.evaluate(() => localStorage.getItem("qimen.redis.consoleHeight"))).toBe(String(h0 + 100));
  await page.getByTitle("命令行").click();
  await expect(out).toHaveCount(0);
  await page.getByTitle("命令行").click();
  await expect.poll(height).toBe(h0 + 100);
});

test("Redis 按模式批量删除：一打开就在找、带着模式；超过一批的接着删，不用关了重开；删了多少、出了什么错都写在对话框里", async ({ page }) => {
  const { item, refresh, head, search } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, Object.fromEntries(Array.from({ length: 7 }, (_, i) => [`tmp:${i + 1}`, S("x")])));
  await refresh();
  await expect(item("tmp")).toBeVisible();
  await tweak(page, { redisPreviewLimit: 3, redisPreviewDelay: 400 });
  const before = await scans(page);

  await item("tmp").click({ button: "right" });
  await page.getByRole("menuitem", { name: /删除此前缀下全部键/ }).click();
  const bulk = page.getByRole("dialog", { name: "按模式批量删除" });
  const pattern = bulk.getByPlaceholder(/如 session/);
  const list = bulk.locator("[data-bulk-list] div");
  const result = bulk.locator("[data-bulk-result]");
  // 对话框马上出来，写着正在找、带着这个前缀的模式（原来找完才出来，这期间界面上什么都没有；模式那一格还是空的）
  await expect(bulk.locator("[data-bulk-loading]")).toBeVisible();
  await expect(pattern).toHaveValue("tmp:*");
  await expect(bulk.getByRole("button", { name: /删除这/ })).toBeDisabled();
  await expect(list).toHaveCount(3);
  // 一次列不完：删掉这一批，接着列出下一批（原来对话框直接关掉，要重新打开、重新填模式）
  await bulk.getByRole("button", { name: /删除这 3 个键（先删列出的这些）/ }).click();
  await expect(result).toContainText("已删除 3 个键");
  await bulk.getByRole("button", { name: /删除这 3 个键（先删列出的这些）/ }).click();
  await expect(result).toContainText("已删除 6 个键");
  await bulk.getByRole("button", { name: "删除这 1 个键" }).click();
  // 删完了：一共删了多少写在这里，只剩「关闭」
  await expect(result).toContainText("已删除 7 个键");
  await expect(bulk.getByRole("button", { name: /删除这/ })).toHaveCount(0);
  expect(await peek(page, "redisBulkBatches")).toEqual([3, 3, 1]);
  await bulk.getByText("关闭", { exact: true }).click();
  await expect(bulk).toBeHidden();
  // 左边跟着去掉了，别的键还在，没有重新扫键
  await expect(item("tmp")).toHaveCount(0);
  await expect(item("queue")).toBeVisible();
  expect(await scans(page)).toBe(before);

  // 出错：原因就在对话框里（原来写在被对话框遮住的页面上）
  await tweak(page, { redisPreviewDelay: 0 });
  await page.getByRole("button", { name: "按模式批量删除" }).click();
  await pattern.fill("*");
  await pattern.press("Enter");
  await expect(bulk.getByRole("alert")).toContainText("不允许用空模式或 *");
  await bulk.getByRole("button", { name: "取消" }).click();

  // 正搜着某个模式时打开：带着这个模式，马上预览
  await search.fill("user:*");
  await search.press("Enter");
  await page.getByRole("button", { name: "按模式批量删除" }).click();
  await expect(pattern).toHaveValue("user:*");
  await expect(list).toHaveCount(2);
  await expect(bulk.locator("[data-bulk-list]")).toContainText("user:2");
  await bulk.getByRole("button", { name: "取消" }).click();
});

test("Redis 发布 / 订阅：打开就能填频道；集群里「没有订阅者收到」说清只算这个节点", async ({ page }) => {
  await openRedis(page, { name: "cluster-r", cluster: true });
  await expect(page.locator("[data-redis-mode]")).toHaveText("集群 · 3 个主节点");
  await page.getByRole("button", { name: "发布订阅" }).click();
  const ps = page.locator("[data-redis-pubsub]");
  const channels = ps.getByPlaceholder(/频道，多个用空格或逗号分开/);
  await expect(channels).toBeFocused();
  await ps.getByPlaceholder("频道", { exact: true }).fill("nobody");
  await ps.getByPlaceholder("消息内容").fill("hi");
  await ps.getByPlaceholder("消息内容").press("Enter");
  // 集群里这个数只算接收命令的那个节点：是 0 不等于没人订阅
  await expect(ps.locator("[data-pubsub-result]")).toContainText("这个节点上没有订阅者收到");
  await channels.fill("news");
  await channels.press("Enter");
  await ps.getByPlaceholder("频道", { exact: true }).fill("news");
  await ps.getByPlaceholder("消息内容").press("Enter");
  await expect(ps.locator("[data-pubsub-result]")).toContainText("已送达 1 个订阅者（只算这个节点上的）");
});

test("Redis：名字不是文本的键也能打开、改、删、改名，按 redis-cli 的写法显示；复制之后说一声「已复制」；前缀不是文本时不给按前缀操作；前缀里带 * 的批量删除不会连别的键一起匹配", async ({ page }) => {
  const { item, refresh, head, value, labels, error } = ui(page);
  // 编号 = 标记 + 十六进制：\xff\xfe cache:1 / cache:2、log:\x80
  const B1 = "\u0001hex:fffe63616368653a31";
  const B2 = "\u0001hex:fffe63616368653a32";
  const B3 = "\u0001hex:6c6f673a80";
  const db0 = async () => (await peek(page, "redisDb"))[0];
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, { [B1]: S("v1"), [B2]: S("v2"), [B3]: S("v3"), "log:a": S("x"), "a*b:1": S("1"), "axxb:1": S("2") });
  await refresh();

  // 键树里是 \xHH 的写法，没有 �，也没有把编号露出来
  const shown = await labels();
  expect(shown).toContain("\\xff\\xfecache");
  expect(shown.join("|")).not.toMatch(/�|hex:/);
  await item("\\xff\\xfecache").click();
  await expect(item("\\xff\\xfecache:1")).toBeVisible();
  await expect(item("\\xff\\xfecache:2")).toBeVisible();

  // 打得开（原来读出来是「键不存在」）、改得了
  await item("\\xff\\xfecache:1").click();
  await expect(page.locator("[data-redis-key-name]")).toHaveText("\\xff\\xfecache:1");
  await expect(page.locator("[data-redis-binary-key]")).toHaveText("名字不是文本");
  await expect(value).toHaveValue("v1");
  await value.fill("v1-改");
  await page.getByRole("button", { name: "保存" }).click();
  await expect.poll(async () => (await db0())[B1].value).toBe("v1-改");

  // 复制键名：给的是带双引号的写法（redis-cli 和这里的命令行都认）；复制上了说一声，过一会儿自己消失
  const copied = page.locator("[data-redis-copied]");
  await page.getByRole("button", { name: "复制键名" }).click();
  await expect(copied).toHaveText("已复制键名");
  await expect.poll(() => peek(page, "clipboard")).toBe('"\\xff\\xfecache:1"');
  await expect(copied).toHaveCount(0);
  await page.getByRole("button", { name: "复制值" }).click();
  await expect(copied).toHaveText("已复制值");
  await expect.poll(() => peek(page, "clipboard")).toBe("v1-改");
  // 文本的键：复制出来就是它自己
  await item("log").click();
  await item("log:a").click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制键名" }).click();
  await expect.poll(() => peek(page, "clipboard")).toBe("log:a");
  // 没复制上：说出来（原来不管成没成都没有任何反应）
  await tweak(page, { clipboardFail: true });
  await item("log:a").click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制键名" }).click();
  await expect(error).toContainText("没能把键名复制到剪贴板");
  await tweak(page, { clipboardFail: false });
  await error.getByRole("button", { name: "关闭提示" }).click();

  // 前缀这一层不是文本：按前缀新建 / 批量删除做不了（拿显示出来的写法去匹配，对不上真正的键），说明白
  await item("\\xff\\xfecache").click({ button: "right" });
  await expect(page.locator("[data-prefix-binary]")).toContainText("这个前缀不是文本");
  await expect(page.getByRole("menuitem", { name: /删除此前缀下全部键/ })).toHaveCount(0);
  await expect(page.getByRole("menuitem", { name: /在此前缀下新建键/ })).toHaveCount(0);
  await page.keyboard.press("Escape");
  // 前缀是文本的（log）：照常能用，里面名字不是文本的键也列得出来、删得掉
  await item("log", ).click({ button: "right" });
  await page.getByRole("menuitem", { name: /删除此前缀下全部键/ }).click();
  const bulk = page.getByRole("dialog", { name: "按模式批量删除" });
  await expect(bulk.locator("[data-bulk-list]")).toContainText("log:\\x80");
  await expect(bulk.locator("[data-bulk-list]")).toContainText("log:a");
  await bulk.getByRole("button", { name: /删除这 2 个键/ }).click();
  await expect(bulk.locator("[data-bulk-result]")).toContainText("已删除 2 个键");
  await bulk.getByText("关闭", { exact: true }).click();
  expect(Object.keys(await db0())).not.toContain(B3);
  await expect(item("log")).toHaveCount(0);

  // 改名：显示出来的名字是换过写法的，不摆进输入框；填一个文本的名字
  await item("\\xff\\xfecache:2").click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  const rename = page.getByRole("dialog", { name: "重命名键" });
  await expect(rename.getByRole("textbox")).toHaveValue("");
  await expect(rename).toContainText("原来的名字不是文本（\\xff\\xfecache:2）");
  await rename.getByRole("textbox").fill("fixed:2");
  await rename.getByRole("button", { name: "确定" }).click();
  await expect(rename).toBeHidden();
  await expect(item("fixed:2")).toBeVisible();
  expect((await db0())["fixed:2"].value).toBe("v2");
  expect(Object.keys(await db0())).not.toContain(B2);

  // 删除：确认框里的名字也是给人看的写法
  await item("\\xff\\xfecache:1").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除键" }).click();
  const del = page.getByRole("dialog", { name: "删除键" });
  await expect(del).toContainText("确定删除键「\\xff\\xfecache:1」吗");
  await del.getByRole("button", { name: "删除" }).click();
  await expect(del).toBeHidden();
  await expect(item("\\xff\\xfecache")).toHaveCount(0);
  expect(Object.keys(await db0())).not.toContain(B1);

  // 前缀里带 *：批量删除的模式里它是转义过的，只匹配这个前缀下面的键（原来 a*b:* 会把 axxb:1 也列进来）
  await item("a*b").click({ button: "right" });
  await page.getByRole("menuitem", { name: /删除此前缀下全部键/ }).click();
  await expect(bulk.getByPlaceholder(/如 session/)).toHaveValue("a\\*b:*");
  await expect(bulk.locator("[data-bulk-list]")).toHaveText("a*b:1");
  await bulk.getByRole("button", { name: /删除这 1 个键/ }).click();
  await expect(bulk.locator("[data-bulk-result]")).toContainText("已删除 1 个键");
  expect(Object.keys(await db0())).toContain("axxb:1");
  await bulk.getByText("关闭", { exact: true }).click();

  // 换写法的规则本身：读得出来的字照常，别的字节 \xHH，反斜杠写成两个；文本的键一个字都不动
  const names = await page.evaluate(async () => {
    const m = (await import("/src/features/redis/keyName.ts" as string)) as typeof import("../src/features/redis/keyName");
    // \xff \xfe cache : 中 \ NUL \xe4 \xb8 "
    const odd = "\u0001hex:fffe63616368653ae4b8ad5c00e4b822";
    return {
      display: m.displayKey(odd),
      copy: m.copyableKey(odd),
      parts: m.keyParts(odd).map((p) => [p.name, p.plain]),
      plain: ["user:1", "C:\\temp", "中文:键", "a\\xffb", ""].map((k) => [m.displayKey(k), m.copyableKey(k), m.isBinaryKey(k), m.keyParts(k).map((p) => p.ident).join("|")]),
      // 同一层里：文本的 \xff（四个字）和字节 0xff 是两个不同的节点
      idents: [m.keyParts("\\xff:1")[0].ident, m.keyParts("\u0001hex:ff3a31")[0].ident],
    };
  });
  expect(names.display).toBe('\\xff\\xfecache:中\\\\\\x00\\xe4\\xb8"');
  expect(names.copy).toBe('"\\xff\\xfecache:中\\\\\\x00\\xe4\\xb8\\""');
  expect(names.parts).toEqual([
    ["\\xff\\xfecache", false],
    ['中\\\\\\x00\\xe4\\xb8"', false],
  ]);
  expect(names.plain).toEqual([
    ["user:1", "user:1", false, "user|1"],
    ["C:\\temp", "C:\\temp", false, "C|\\temp"],
    ["中文:键", "中文:键", false, "中文|键"],
    ["a\\xffb", "a\\xffb", false, "a\\xffb"],
    ["", "", false, ""],
  ]);
  expect(names.idents[0]).toBe("\\xff");
  expect(names.idents[1]).not.toBe(names.idents[0]);
});

test("Redis ZSet：能倒着看（分数从高到低），记住这个选择；大的 ZSet 说清显示的是分数最低还是最高的那些", async ({ page }) => {
  const { item, refresh, head } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, {
    board: { type: "zset", value: ["amy", "10", "bob", "30", "cat", "20"], ttl: -1 },
    longz: { type: "zset", value: Array.from({ length: 1200 }, (_, i) => [`m${i}`, String(i)]).flat(), ttl: -1 },
  });
  await refresh();
  const members = () => page.locator("tbody tr td:first-child").allTextContents();
  const order = page.locator("[data-zset-order]");
  const lastRead = async () => (await peek(page, "redisReads"))!.at(-1);

  await item("board").click();
  await expect(order).toHaveText("分数从低到高");
  await expect(order).toHaveAttribute("data-zset-order", "asc");
  await expect.poll(members).toEqual(["amy", "cat", "bob"]);
  // 换成从高到低：排行榜的前几名在最上面
  await order.click();
  await expect(order).toHaveText("分数从高到低");
  await expect.poll(members).toEqual(["bob", "cat", "amy"]);
  expect(await lastRead()).toEqual({ key: "board", filter: null, limit: null, reverse: true });
  // 加一个成员之后重新读，方向不变
  await page.getByPlaceholder("成员", { exact: true }).fill("dan");
  await page.getByPlaceholder("分数", { exact: true }).fill("40");
  await page.getByPlaceholder("分数", { exact: true }).press("Enter");
  await expect.poll(members).toEqual(["dan", "bob", "cat", "amy"]);

  // 大的：只显示一部分时说清是哪一头的（原来只说「前 1000 项」，其实是分数最低的那些）
  await item("longz").click();
  const note = page.locator("[data-truncated]");
  await expect(note).toContainText("共 1200 项，只显示分数最高的 1000 项");
  await expect(page.locator("tbody tr").first()).toContainText("m1199");
  await order.click();
  await expect(note).toContainText("共 1200 项，只显示分数最低的 1000 项");
  await expect(page.locator("tbody tr").first()).toContainText("m0");
  expect((await lastRead())?.reverse).toBeUndefined();
  // 别的类型没有这个按钮
  await item("queue").click();
  await expect(page.locator("tbody tr").first()).toBeVisible();
  await expect(order).toHaveCount(0);

  // 记住这个选择：选了从高到低，重开之后打开 ZSet 还是从高到低
  await item("board").click();
  await order.click();
  await expect(order).toHaveAttribute("data-zset-order", "desc");
  expect(await page.evaluate(() => localStorage.getItem("qimen.redis.zsetDesc"))).toBe("1");
  await page.reload();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(head).toBeVisible();
  await item("rank").click();
  await expect(order).toHaveText("分数从高到低");
  await expect.poll(members).toEqual(["p2", "p1"]);
});

test("Redis：闲着的连接定时保活；探不通先自己再探一次，还不通才提示重新连接；哨兵切了主节点，顶上的地址跟着换", async ({ page }) => {
  const { head } = ui(page);
  const pings = async () => (await peek(page, "redisPings")) ?? 0;
  const lost = page.locator("[data-redis-lost]");
  // 用假的时钟：保活是每 4 分钟一次（要在连接打开之前装）
  await page.clock.install();
  await openRedis(page);
  await expect(head).toBeVisible();
  expect(await pings()).toBe(0);
  await page.clock.fastForward(241_000);
  await expect.poll(pings).toBe(1);
  await expect(lost).toHaveCount(0);

  // 探不通一次、两秒后又通了（直连的 Redis 连接断了会自己连回来）：不打扰人
  await tweak(page, { redisPingFail: 1 });
  await page.clock.fastForward(240_000);
  await expect.poll(pings).toBe(2);
  await page.clock.fastForward(2_500);
  await expect.poll(pings).toBe(3);
  await expect(lost).toHaveCount(0);

  // 连着两次都不通：直接提示，不用等到点了什么才报错
  await tweak(page, { redisPingFail: 2 });
  await page.clock.fastForward(240_000);
  await expect.poll(pings).toBe(4);
  await expect(lost).toHaveCount(0);
  await page.clock.fastForward(2_500);
  await expect.poll(pings).toBe(5);
  await expect(lost).toContainText("和 Redis 的连接断开了：连接被对方中断");
  // 已经在提示了：不再一遍遍去探
  await page.clock.fastForward(500_000);
  expect(await pings()).toBe(5);
  await lost.getByRole("button", { name: "重新连接" }).click();
  await expect(lost).toHaveCount(0);
  await page.clock.fastForward(241_000);
  await expect.poll(pings).toBe(6);

  // 哨兵：主节点切换之后，顶上「主节点 …」跟着换（原来一直是刚连上时的地址）
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.locator("select").first().selectOption("redis");
  await dlg.getByRole("combobox", { name: "模式" }).selectOption("sentinel");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("sentinel-r");
  await dlg.getByPlaceholder("IP 或域名").fill("s.local");
  await dlg.getByPlaceholder("mymaster").fill("mymaster");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  await page.getByRole("treeitem", { name: /sentinel-r/ }).dblclick();
  const mode = page.locator("[data-redis-mode]");
  await expect(mode).toHaveText("哨兵 · 主节点 10.0.0.9:6379");
  // 连接正忙（有别的命令在做）时这一次不问：地址先不动
  await tweak(page, { redisMaster: "10.0.0.10:6379", redisBusy: true });
  const before = await pings();
  await page.clock.fastForward(241_000);
  await expect.poll(pings).toBeGreaterThan(before);
  await expect(mode).toHaveText("哨兵 · 主节点 10.0.0.9:6379");
  await tweak(page, { redisBusy: false });
  await page.clock.fastForward(241_000);
  await expect(mode).toHaveText("哨兵 · 主节点 10.0.0.10:6379");
  // 点「刷新」也会问一次
  await tweak(page, { redisMaster: "10.0.0.11:6379" });
  // （开着两个 Redis 标签，藏在后面的那个也有「刷新」按钮：点看得见的这个）
  await page.locator('button[title="刷新"]:visible').click();
  await expect(mode).toHaveText("哨兵 · 主节点 10.0.0.11:6379");
});

test("Redis 发布 / 订阅：能暂停——新来的消息先攒着，不把列表里的行往下挤；继续之后一起显示", async ({ page }) => {
  const sim = (fn: string, ...args: unknown[]) =>
    page.evaluate(([f, a]) => (window as unknown as { __QIMEN_PUBSUB__: Record<string, (...x: unknown[]) => unknown> }).__QIMEN_PUBSUB__[f as string](...(a as unknown[])), [fn, args] as const);
  await openRedis(page);
  await expect(ui(page).head).toBeVisible();
  await page.getByRole("button", { name: "发布订阅" }).click();
  const ps = page.locator("[data-redis-pubsub]");
  const status = ps.locator("[data-pubsub-status]");
  const rows = ps.locator("[data-pubsub-messages] tbody tr");
  const pause = ps.locator("[data-pubsub-pause]");
  const input = ps.getByPlaceholder(/频道，多个用空格或逗号分开/);
  await input.fill("news");
  await input.press("Enter");
  await expect(status).toContainText("正在订阅：news");
  await sim("publish", "news", "m1");
  await expect(rows).toHaveCount(1);
  await expect(pause).toHaveText("暂停");

  // 暂停：新来的照常接收、记数，但不往列表里放——列表不动，才好点开某一条看
  await pause.click();
  await expect(pause).toHaveText("继续");
  await expect(ps.locator("[data-pubsub-paused]")).toContainText("已暂停");
  await sim("publish", "news", "m2");
  await sim("publish", "news", "m3");
  await expect(status).toContainText("已收到 3 条");
  await expect(pause).toHaveText("继续（2 条新的）");
  await expect(ps.locator("[data-pubsub-paused]")).toContainText("新来的 2 条先攒着");
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("m1");
  // 继续：攒着的一起放进来，新的在上面
  await pause.click();
  await expect(pause).toHaveText("暂停");
  await expect(ps.locator("[data-pubsub-paused]")).toHaveCount(0);
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("m3");
  await expect(rows.nth(1)).toContainText("m2");
  await expect(rows.nth(2)).toContainText("m1");

  // 暂停着清空：攒着的也清掉，继续之后不会又冒出来
  await pause.click();
  await sim("publish", "news", "m4");
  await expect(pause).toHaveText("继续（1 条新的）");
  await ps.getByRole("button", { name: "清空列表" }).click();
  await expect(rows).toHaveCount(0);
  await expect(pause).toHaveText("继续");
  await expect(status).toContainText("已收到 0 条");
  await pause.click();
  await expect(rows).toHaveCount(0);

  // 暂停着重新订阅：不留在暂停上（不然订阅上了却一条都不显示，像是没收到）
  await pause.click();
  await expect(pause).toHaveText("继续");
  await ps.getByRole("button", { name: "停止订阅" }).click();
  await ps.getByRole("button", { name: "订阅", exact: true }).click();
  await expect(status).toContainText("正在订阅：news");
  await expect(pause).toHaveText("暂停");
  await sim("publish", "news", "m5");
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("m5");
});

test("Redis List：能从尾巴看起（最后推进来的在最上面），记住这个选择；下标还是它在列表里真实的位置，改、删的就是看到的那一项", async ({ page }) => {
  const { item, refresh, head } = ui(page);
  await openRedis(page);
  await expect(head).toBeVisible();
  await seed(page, {
    jobs: { type: "list", value: ["a", "b", "c", "d"], ttl: -1 },
    longq: { type: "list", value: Array.from({ length: 1203 }, (_, i) => `v${i}`), ttl: -1 },
  });
  await refresh();
  const cells = (col: number) => page.locator(`tbody tr td:nth-child(${col})`).allTextContents();
  const order = page.locator("[data-list-order]");
  const lastRead = async () => (await peek(page, "redisReads"))!.at(-1);
  const list = async (key: string) => (await peek(page, "redisDb"))[0][key].value as string[];

  await item("jobs").click();
  await expect(order).toHaveText("从头看起");
  await expect.poll(() => cells(2)).toEqual(["a", "b", "c", "d"]);
  // 换成从尾巴看：最后一项在最上面，左边的下标还是真实的下标
  await order.click();
  await expect(order).toHaveText("从尾巴看起");
  await expect(order).toHaveAttribute("data-list-order", "tail");
  await expect.poll(() => cells(2)).toEqual(["d", "c", "b", "a"]);
  expect(await cells(1)).toEqual(["3", "2", "1", "0"]);
  expect(await lastRead()).toEqual({ key: "jobs", filter: null, limit: null, tail: true });
  // 删最上面那一行 = 删最后一项
  await page.locator("tbody tr").first().getByTitle("删除此项").click();
  await expect.poll(() => list("jobs")).toEqual(["a", "b", "c"]);
  await expect.poll(() => cells(2)).toEqual(["c", "b", "a"]);
  // 筛选之后改的也是看到的那一项
  await page.getByPlaceholder("按内容筛选（本地）").fill("b");
  await expect.poll(() => cells(2)).toEqual(["b"]);
  await page.locator("tbody tr").first().getByTitle("修改此项").click();
  const edit = page.getByRole("dialog", { name: "修改列表元素" });
  await expect(edit).toContainText("第 1 项");
  await edit.getByLabel("值", { exact: true }).fill("B");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  await expect.poll(() => list("jobs")).toEqual(["a", "B", "c"]);
  await page.getByPlaceholder("按内容筛选（本地）").fill("");

  // 长的列表：从尾巴看拿到的是最后那一批，说清楚；最上面是最后一项
  await item("longq").click();
  const note = page.locator("[data-truncated]");
  await expect(note).toContainText("共 1203 项，只显示最后 1000 项");
  await expect(page.locator("tbody tr").first()).toContainText("v1202");
  expect((await cells(1))[0]).toBe("1202");
  expect((await cells(1)).at(-1)).toBe("203");
  // 改最上面那一行：改的是第 1202 项
  await page.locator("tbody tr").first().getByTitle("修改此项").click();
  await expect(edit).toContainText("第 1202 项");
  await edit.getByLabel("值", { exact: true }).fill("LAST");
  await edit.getByRole("button", { name: "保存" }).click();
  await expect(edit).toBeHidden();
  expect((await list("longq"))[1202]).toBe("LAST");
  expect((await list("longq"))[0]).toBe("v0");
  // 换回从头看：前 1000 项
  await order.click();
  await expect(note).toContainText("共 1203 项，只显示前 1000 项");
  await expect(page.locator("tbody tr").first()).toContainText("v0");
  expect((await lastRead())?.tail).toBeUndefined();
  // 别的类型没有这个按钮
  await item("tags").click();
  await expect(page.locator("tbody tr").first()).toBeVisible();
  await expect(order).toHaveCount(0);

  // 记住这个选择
  await item("jobs").click();
  await order.click();
  expect(await page.evaluate(() => localStorage.getItem("qimen.redis.listTail"))).toBe("1");
  await page.reload();
  await page.getByRole("treeitem", { name: /cache/ }).dblclick();
  await expect(head).toBeVisible();
  await item("queue").click();
  await expect(order).toHaveText("从尾巴看起");
  await expect.poll(() => cells(2)).toEqual(["c", "b", "a"]);
});
