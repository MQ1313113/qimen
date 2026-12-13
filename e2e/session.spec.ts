import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 会话恢复：重启后恢复上次打开的标签（只恢复标签和连接，不恢复终端里的历史输出）
test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const SNAP = "qimen.tabs.snapshot";
const snapOf = (page: Page) => page.evaluate((k) => localStorage.getItem(k), SNAP);

async function newSshConn(page: Page, name: string, host: string) {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill(name);
  await dlg.getByPlaceholder("IP 或域名").fill(host);
  await dlg.locator("select").nth(2).selectOption("key");
  await dlg.getByRole("button", { name: "浏览…" }).click();
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
}

async function openConn(page: Page, name: string) {
  await page.getByRole("treeitem", { name: new RegExp(name) }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
}

const termText = (page: Page, title: string) =>
  page.evaluate((t) => document.querySelector<HTMLElement & { readText?: () => string }>(`[aria-label="${t} 终端"]`)?.readText?.() ?? "", title);
const expectTerm = (page: Page, text: string, title: string) => expect.poll(() => termText(page, title), { timeout: 5000 }).toContain(text);

/** 重新加载页面后，每个窗格都会重新握手；把出现的指纹确认框逐个接受掉 */
async function acceptHostKeys(page: Page, times: number) {
  for (let i = 0; i < times; i++) {
    const ok = page.getByRole("button", { name: "接受并保存" });
    await expect(ok).toBeVisible({ timeout: 5000 });
    await ok.click();
  }
}

test("重启后恢复标签和分屏布局，终端重新连接（不恢复历史输出）", async ({ page }) => {
  await newSshConn(page, "sess-a", "a.local");
  await newSshConn(page, "sess-b", "b.local");
  await openConn(page, "sess-a");
  await expectTerm(page, "Welcome to a.local", "sess-a");
  await openConn(page, "sess-b");
  await expectTerm(page, "Welcome to b.local", "sess-b");
  await expect(page.getByRole("tab")).toHaveCount(2);

  // 把 b 整个并进 a：一个标签、两个窗格（左右分屏），原会话不重连
  await page.evaluate(async () => {
    const m = await import("/src/stores/tabs.ts");
    const [a, b] = m.useTabs.getState().tabs;
    m.useTabs.getState().mergeTab(a.focusedPane, b.id, "row");
  });
  await expect(page.getByRole("tab")).toHaveCount(1);

  // 快照（300ms 防抖）：一个标签、两个连接、分屏结构
  await expect.poll(() => snapOf(page)).not.toBeNull();
  const snap = JSON.parse((await snapOf(page))!);
  expect(snap.v).toBe(1);
  expect(snap.tabs).toHaveLength(1);
  expect(snap.tabs[0].connIds).toHaveLength(2);
  expect(snap.tabs[0].layout.type).toBe("split");
  // 只存结构，不存任何终端内容
  expect(JSON.stringify(snap)).not.toContain("Welcome to");

  await page.reload();
  await acceptHostKeys(page, 2);
  await expect(page.getByRole("tab")).toHaveCount(1);
  // 两个窗格都重新连上，且是新会话（缓冲区里只有新一次登录的输出）
  await expectTerm(page, "Welcome to a.local", "sess-a");
  await expectTerm(page, "Welcome to b.local", "sess-b");
  await expect(page.getByLabel("sess-a 终端")).toBeVisible();
  await expect(page.getByLabel("sess-b 终端")).toBeVisible();
});

test("关掉的标签、快速连接的标签不参与恢复", async ({ page }) => {
  await newSshConn(page, "keep-me", "keep.local");
  await openConn(page, "keep-me");
  await expectTerm(page, "Welcome to keep.local", "keep-me");

  // 快速连接（凭据只存在会话里，重启后连不上）：不存进快照
  await page.getByPlaceholder("快速连接：user@host:port").fill("tmp.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByRole("tab")).toHaveCount(2);
  // 再把它关掉（已连接，需要确认）
  await page.getByRole("tab", { name: /tmp\.local/ }).getByRole("button", { name: "关闭标签" }).click();
  await page.getByRole("dialog", { name: "关闭会话" }).getByRole("button", { name: "关闭", exact: true }).last().click();
  await expect(page.getByRole("tab")).toHaveCount(1);

  await expect.poll(async () => JSON.parse((await snapOf(page)) ?? "null")?.tabs.length).toBe(1);
  const snap = JSON.parse((await snapOf(page))!);
  expect(snap.tabs[0].connIds).toHaveLength(1);

  await page.reload();
  await acceptHostKeys(page, 1);
  await expect(page.getByRole("tab")).toHaveCount(1);
  await expect(page.getByRole("tab", { name: /keep-me/ })).toBeVisible();
  await expect(page.getByRole("tab", { name: /tmp\.local/ })).toHaveCount(0);
  await expectTerm(page, "Welcome to keep.local", "keep-me");
});

test("设置里关掉「恢复上次打开的标签」后启动不恢复", async ({ page }) => {
  await newSshConn(page, "no-restore", "nr.local");
  await openConn(page, "no-restore");
  await expect(page.getByRole("tab")).toHaveCount(1);
  await expect.poll(() => snapOf(page)).not.toBeNull();

  // 在设置对话框里关掉开关
  await page.getByRole("button", { name: "设置" }).click();
  const dlg = page.getByRole("dialog").filter({ hasText: "终端行为" });
  await expect(dlg.getByText("重启后恢复上次打开的标签")).toBeVisible();
  await dlg.getByText("重启后恢复上次打开的标签").click();
  await page.keyboard.press("Escape");
  await expect(dlg).toBeHidden();

  await page.reload();
  await expect(page.getByRole("tab")).toHaveCount(0);
  // 关掉之后，下一次标签变化会把已有的快照清掉
  await page.getByPlaceholder("快速连接：user@host:port").fill("x.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByRole("tab")).toHaveCount(1);
  await expect.poll(() => snapOf(page)).toBeNull();
});

test("连接被删掉后，恢复时跳过它，其余标签照常恢复", async ({ page }) => {
  await newSshConn(page, "gone", "gone.local");
  await newSshConn(page, "stays", "stays.local");
  await openConn(page, "gone");
  await openConn(page, "stays");
  await expect(page.getByRole("tab")).toHaveCount(2);
  await expect.poll(async () => JSON.parse((await snapOf(page)) ?? "null")?.tabs.length).toBe(2);

  // 在重启前把 gone 这条连接删掉（直接改配置库，模拟「上次保存后又删了」）
  await page.evaluate(() => {
    const saved = JSON.parse(localStorage.getItem("__QIMEN_MOCK_DB__")!);
    saved.connections = saved.connections.filter((c: { name: string }) => c.name !== "gone");
    localStorage.setItem("__QIMEN_MOCK_DB__", JSON.stringify(saved));
  });
  await page.reload();
  await acceptHostKeys(page, 1);
  await expect(page.getByRole("tab")).toHaveCount(1);
  await expect(page.getByRole("tab", { name: /stays/ })).toBeVisible();
  await expectTerm(page, "Welcome to stays.local", "stays");
});

test("后台的标签在等你输入时，标签上有「等输入」的标记（原来只有一个闪着的小点，3 分钟没人理就连接失败）", async ({ page }) => {
  await newSshConn(page, "bg-a", "a.local");
  await newSshConn(page, "bg-b", "b.local");
  await openConn(page, "bg-a");
  await expectTerm(page, "Welcome to a.local", "bg-a");
  await openConn(page, "bg-b");
  await expectTerm(page, "Welcome to b.local", "bg-b");
  await expect.poll(async () => JSON.parse((await snapOf(page)) ?? "{}").tabs?.length).toBe(2);

  // 重启：两个标签都重新握手、都要确认主机指纹。当前的那个（bg-b）弹出对话框；后台的 bg-a 也在等——标签上要看得出来
  await page.reload();
  const tab = (name: string) => page.locator('[role="tab"]').filter({ hasText: name });
  await expect(page.getByRole("button", { name: "接受并保存" })).toBeVisible();
  await expect(tab("bg-a").locator("[data-tab-waiting]")).toHaveText("等输入");
  // 正看着的那个不用标（它的对话框就在眼前）
  await expect(tab("bg-b").locator("[data-tab-waiting]")).toHaveCount(0);
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expectTerm(page, "Welcome to b.local", "bg-b");
  // 当前的答完了，后台那个还等着、还标着；点过去才弹它的提问，答完标记就没了
  await expect(tab("bg-a").locator("[data-tab-waiting]")).toBeVisible();
  await page.getByRole("tab", { name: /bg-a/ }).click();
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expectTerm(page, "Welcome to a.local", "bg-a");
  await expect(page.locator("[data-tab-waiting]")).toHaveCount(0);
});
