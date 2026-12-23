import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 断线之后的事：自动重连接着试、终端状态复位、会话没了它的提问也收掉。
// 读终端文字 / 模式用的是开发版才有的钩子（readText、readModes、feed），所以这几条只能在开发服务器上跑

type Mock = {
  dropLatest: () => void;
  failLatestOpen: (message?: string) => void;
  sshFailNext?: number;
  sshFail?: { message?: string; code?: string } | null;
  sshDropAfterAsk?: boolean;
  sessionIds: string[];
  opens: string[];
};
type TermEl = HTMLElement & {
  readText: () => string;
  feed: (data: string) => Promise<void>;
  readModes: () => { alt: boolean; mouseTrackingMode: string; bracketedPasteMode: boolean; applicationCursorKeysMode: boolean; sendFocusMode: boolean };
};
const TERM = "[aria-label$=' 终端']";
const termText = (page: Page) => page.evaluate((s) => (document.querySelector(s) as TermEl).readText(), TERM);
const modes = (page: Page) => page.evaluate((s) => (document.querySelector(s) as TermEl).readModes(), TERM);
const feed = (page: Page, data: string) => page.evaluate(([s, d]) => (document.querySelector(s) as TermEl).feed(d), [TERM, data]);
const set = (page: Page, patch: Partial<Mock>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: Mock }).__QIMEN_MOCK__, p), patch);
const drop = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Mock }).__QIMEN_MOCK__.dropLatest());
const opens = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Mock }).__QIMEN_MOCK__.opens.length);
const connected = (page: Page) => page.getByText("已连接", { exact: true });
const retryNow = (page: Page) => page.getByRole("button", { name: /立即重连（\d+s）/ });

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

/** 建一个开着「自动重连」的连接并连上 */
async function openAuto(page: Page, host: string) {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("IP 或域名").fill(host);
  await dlg.getByLabel(/网络断开后自动重连/).check();
  await dlg.getByRole("button", { name: "保存" }).click();
  await page.getByRole("treeitem", { name: new RegExp(host.replace(/\./g, "\\.")) }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
}

test("自动重连：第一次没连上（网络还没好）接着试，间隔越来越长；认证不过、问过用户的不再自己试；试够了就停", async ({ page }) => {
  test.setTimeout(90_000);
  page.setDefaultTimeout(8000);
  await openAuto(page, "auto.local");
  await expect(connected(page)).toBeVisible();

  // 断线之后头两次重连都连不上（网络没恢复）：原来第一次没连上就停在「按回车重新连接」了
  await set(page, { sshFailNext: 2 });
  await drop(page);
  await expect.poll(() => termText(page)).toContain("连接已断开  · 2 秒后自动重连（按任意键取消）");
  await retryNow(page).click();
  await expect.poll(() => termText(page)).toContain("连接超时（主机不可达或被防火墙丢包）  · 4 秒后自动重连（第 2 次，按任意键取消）");
  await retryNow(page).click();
  await expect.poll(() => termText(page)).toContain("· 8 秒后自动重连（第 3 次，按任意键取消）");
  // 第三次连上了
  await retryNow(page).click();
  await expect(connected(page)).toBeVisible();
  expect(await opens(page)).toBe(4);
  expect(await termText(page)).not.toContain("按回车重新连接");

  // 连上之后从头算：再断，又是 2 秒。这回不点「立即重连」，等它自己到点（确认倒计时到点发起的那一次也算自动重连）
  await set(page, { sshFailNext: 1 });
  await drop(page);
  await expect(retryNow(page)).toBeVisible();
  // （这句话前面已经出现过一次，所以要数个数）
  const second = async () => (await termText(page)).split("· 4 秒后自动重连（第 2 次，按任意键取消）").length - 1;
  expect(await second()).toBe(1);
  await expect.poll(second, { timeout: 8000 }).toBe(2);
  // 倒计时中按任意键：不再自动试
  await page.locator(".xterm").last().click();
  await page.keyboard.press("x");
  await expect.poll(() => termText(page)).toContain("已取消自动重连");
  // 自己按回车去连、没连上：不会又自己试起来
  await set(page, { sshFailNext: 1 });
  await page.keyboard.press("Enter");
  await expect.poll(async () => (await termText(page)).split("连接超时（主机不可达或被防火墙丢包）  · 按回车重新连接").length - 1).toBe(1);
  await expect(retryNow(page)).toHaveCount(0);
  await page.keyboard.press("Enter");
  await expect(connected(page)).toBeVisible();

  // 重连时认证不过（密码被改了）：再试也没用，还可能把账号锁了——不试
  await set(page, { sshFailNext: 1, sshFail: { message: "认证失败：服务器拒绝了密钥", code: "auth_failed" } });
  await drop(page);
  await retryNow(page).click();
  await expect.poll(() => termText(page)).toContain("认证失败：服务器拒绝了密钥  · 按回车重新连接");
  await expect(retryNow(page)).toHaveCount(0);
  await set(page, { sshFail: null });
  await page.locator(".xterm").last().click();
  await page.keyboard.press("Enter");
  await expect(connected(page)).toBeVisible();

  // 一直连不上：试够 12 次就停，说清楚
  await set(page, { sshFailNext: 99 });
  await drop(page);
  for (let i = 1; i <= 12; i++) {
    await expect.poll(() => termText(page)).toContain(i === 1 ? "· 2 秒后自动重连（按任意键取消）" : `秒后自动重连（第 ${i} 次，按任意键取消）`);
    await retryNow(page).click();
  }
  await expect.poll(() => termText(page)).toContain("· 自动重连了 12 次都没连上，不再自动试了 · 按回车重新连接");
  await expect(retryNow(page)).toHaveCount(0);
  expect(await termText(page)).not.toContain("第 13 次");
});

test("自动重连：重连时问了密码、还是没连上的，不再自己试（要人来处理）", async ({ page }) => {
  page.setDefaultTimeout(8000);
  await openAuto(page, "pw.local");
  const dlg = page.getByRole("dialog");
  await dlg.locator('input[type="password"]').fill("secret");
  await dlg.getByRole("button", { name: "登录" }).click();
  await expect(connected(page)).toBeVisible();

  // 断线 → 重连 → 又问密码 → 答完之后连接断了（网络的原因）。问过用户了：停下，不再一遍遍弹密码框
  await set(page, { sshDropAfterAsk: true });
  await drop(page);
  await retryNow(page).click();
  await dlg.locator('input[type="password"]').fill("secret");
  await dlg.getByRole("button", { name: "登录" }).click();
  await expect.poll(() => termText(page)).toContain("连接被对方中断  · 按回车重新连接");
  await expect(retryNow(page)).toHaveCount(0);
});

test("会话没了，它问到一半的密码框不留着；断线时终端还在全屏程序里的，回到普通屏幕、关掉鼠标上报", async ({ page }) => {
  page.setDefaultTimeout(8000);
  // ---- 正在问密码，服务器把连接断了（登录等太久）----
  await page.getByPlaceholder("快速连接：user@host:port").fill("pw.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  const dlg = page.getByRole("dialog");
  await expect(dlg.locator('input[type="password"]')).toBeVisible();
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Mock }).__QIMEN_MOCK__.failLatestOpen("连接被对方中断"));
  // 原来：密码框还留在那里，填了、点了确定也没有人收，终端里却已经写着「按回车重新连接」
  await expect(dlg).toHaveCount(0);
  await expect.poll(() => termText(page)).toContain("连接被对方中断  · 按回车重新连接");
  // 再连：密码框是新的那一次的，照常能用
  await page.locator(".xterm").last().click();
  await page.keyboard.press("Enter");
  await dlg.locator('input[type="password"]').fill("secret");
  await dlg.getByRole("button", { name: "登录" }).click();
  await expect(connected(page)).toBeVisible();

  // ---- 开着 vim 的时候断线 ----
  // 进备用屏幕、开鼠标上报、整段粘贴、方向键应用模式、焦点上报、藏光标
  await feed(page, "\x1b[?1049h\x1b[2J\x1b[H~ vim 的画面\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1h\x1b[?1004h\x1b[?25l");
  expect(await modes(page)).toMatchObject({ alt: true, mouseTrackingMode: "vt200", bracketedPasteMode: true, applicationCursorKeysMode: true, sendFocusMode: true });
  await drop(page);
  // 断线的提示写在普通屏幕上（接在原来的内容后面），全屏画面收掉了
  await expect.poll(() => termText(page)).toContain("连接已断开  · 按回车重新连接");
  expect(await modes(page)).toMatchObject({ alt: false, mouseTrackingMode: "none", bracketedPasteMode: false, applicationCursorKeysMode: false, sendFocusMode: false });
  expect(await termText(page)).not.toContain("vim 的画面");
  // 重连之后是干净的终端：在上面点一下，不会往 shell 里打一串鼠标上报
  await page.keyboard.press("Enter");
  await dlg.locator('input[type="password"]').fill("secret");
  await dlg.getByRole("button", { name: "登录" }).click();
  await expect(connected(page)).toBeVisible();
  const writes = () => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { sshWrites: string[] } }).__QIMEN_MOCK__.sshWrites.join(""));
  const before = await writes();
  await page.locator(".xterm-screen").last().click({ position: { x: 120, y: 60 } });
  await page.waitForTimeout(200);
  expect((await writes()).slice(before.length)).toBe("");
});
