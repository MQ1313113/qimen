import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type MockDb = { sshWrites: string[]; answers: { type: string; save?: boolean; value?: string }[]; closed: string[] };
const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

/** 读取终端缓冲区文字（通过 TerminalView 在开发模式下挂的 readText） */
const termText = (page: Page, title?: string) =>
  page.evaluate((t) => {
    const sel = t ? `[aria-label="${t} 终端"]` : "[aria-label$=' 终端']";
    const els = [...document.querySelectorAll<HTMLElement & { readText?: () => string }>(sel)];
    // 未指定时取当前可见的那个
    const el = els.find((e) => e.closest<HTMLElement>("[style*='visibility']")?.style.visibility !== "hidden") ?? els[0];
    return el?.readText?.() ?? "";
  }, title);
const expectTerm = (page: Page, text: string, title?: string) =>
  expect.poll(() => termText(page, title), { timeout: 5000 }).toContain(text);

test("快速连接：确认指纹 → 终端输出 → 输入回显 → exit 后按回车重连", async ({ page }) => {
  await page.getByPlaceholder("快速连接：user@host:port").fill("root@web.local");
  await page.keyboard.press("Enter");

  const dlg = page.getByRole("dialog", { name: "首次连接，请确认服务器指纹" });
  await expect(dlg).toBeVisible();
  await expect(dlg.getByText("SHA256:mock")).toBeVisible();
  await page.screenshot({ path: "e2e/shots/6-hostkey.png" });
  await dlg.getByRole("button", { name: "接受并保存" }).click();

  await expect(page.getByText("已连接", { exact: true })).toBeVisible();
  await expectTerm(page, "Welcome to web.local");
  await page.locator(".xterm").click();
  await page.keyboard.type("echo hello-qimen");
  await page.keyboard.press("Enter");
  await expect.poll(async () => (await termText(page)).split("hello-qimen").length - 1).toBe(2); // 回显 + 输出
  await page.screenshot({ path: "e2e/shots/7-terminal.png" });
  // 开发模式下 React StrictMode 会先挂载再卸载一次，被丢弃的那个会话的提问会被自动取消，这里只看用户的回答
  expect((await mock(page)).answers.filter((a) => a.type !== "cancel")).toEqual([{ type: "accept", save: true }]);

  await page.keyboard.type("exit");
  await page.keyboard.press("Enter");
  await expectTerm(page, "按回车重新连接");
  await expect(page.getByText("未连接", { exact: true })).toBeVisible();
  // 指纹已保存，重连不再询问
  await page.keyboard.press("Enter");
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("需要密码的服务器：弹出密码框；连接失败显示原因", async ({ page }) => {
  await page.getByPlaceholder("快速连接：user@host:port").fill("pw.local:2200");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "仅本次接受" }).click();
  const pw = page.getByRole("dialog", { name: "输入密码" });
  await expect(pw).toBeVisible();
  await pw.locator('input[type="password"]').fill("s3cret");
  await pw.getByRole("button", { name: "登录" }).click();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();
  expect((await mock(page)).answers.filter((a) => a.type !== "cancel")).toEqual([
    { type: "accept", save: false },
    { type: "text", value: "s3cret", remember: false },
  ]);

  await page.getByPlaceholder("快速连接：user@host:port").fill("fail.local");
  await page.keyboard.press("Enter");
  await expect(page.getByRole("tab")).toHaveCount(2);
  await expectTerm(page, "连接被拒绝", "fail.local");
});

test("关闭已连接的标签需要确认；切换标签保留终端内容", async ({ page }) => {
  await page.getByPlaceholder("快速连接：user@host:port").fill("a.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();

  await page.getByPlaceholder("快速连接：user@host:port").fill("b.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByRole("tab")).toHaveCount(2);

  // 切回第一个标签，内容还在
  await page.getByRole("tab", { name: /a\.local/ }).click();
  await expectTerm(page, "Welcome to a.local", "a.local");

  await page.getByRole("tab", { name: /a\.local/ }).getByRole("button", { name: "关闭标签" }).click();
  await expect(page.getByRole("dialog", { name: "关闭会话" })).toBeVisible();
  await page.getByRole("dialog", { name: "关闭会话" }).getByRole("button", { name: "关闭", exact: true }).last().click();
  await expect(page.getByRole("tab")).toHaveCount(1);
  // 被关闭的会话通知了后端（另含 StrictMode 卸载产生的关闭）
  await expect.poll(async () => (await mock(page)).closed.length).toBeGreaterThanOrEqual(1);
});

test("快速连接地址解析", async ({ page }) => {
  const parse = await page.evaluate(async () => {
    const m = await import("/src/features/ssh/QuickConnectBar.tsx");
    return [
      m.parseQuickTarget("root@10.0.0.1:2222"),
      m.parseQuickTarget("host"),
      m.parseQuickTarget("ssh admin@[::1]:22"),
      m.parseQuickTarget("bad host"),
      m.parseQuickTarget("h:99999"),
    ];
  });
  expect(parse).toEqual([
    { username: "root", host: "10.0.0.1", port: 2222 },
    { username: "", host: "host", port: null },
    { username: "admin", host: "::1", port: 22 },
    null,
    null,
  ]);
});

test("端口转发：编辑器校验、保存，打开终端后显示转发状态", async ({ page }) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill("db-jump");
  await dlg.getByPlaceholder("IP 或域名").fill("jump.local");

  await dlg.getByRole("button", { name: "添加端口转发" }).click();
  // 远程端口未填：保存被拦下
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByText("第 1 条端口转发缺少远程主机或端口")).toBeVisible();

  await dlg.getByPlaceholder("自动").first().fill("13306");
  await dlg.getByPlaceholder("127.0.0.1").first().fill("10.0.0.5");
  await dlg.getByPlaceholder("3306").first().fill("3306");
  await dlg.getByRole("button", { name: "添加端口转发" }).click();
  await dlg.getByPlaceholder("自动").nth(1).fill("6380");
  await dlg.getByPlaceholder("3306").nth(1).fill("6379");
  await expect(dlg.getByText("第 1 条端口转发缺少远程主机或端口")).toBeHidden();
  await page.screenshot({ path: "e2e/shots/8-forwards-editor.png" });
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();

  const saved = await page.evaluate(
    () => (window as unknown as { __QIMEN_MOCK__: { connections: { options: { forwards: unknown[] } }[] } }).__QIMEN_MOCK__.connections[0].options.forwards,
  );
  expect(saved).toEqual([
    { bindHost: "127.0.0.1", bindPort: 13306, remoteHost: "10.0.0.5", remotePort: 3306 },
    { bindHost: "127.0.0.1", bindPort: 6380, remoteHost: "127.0.0.1", remotePort: 6379 },
  ]);

  await page.getByRole("treeitem", { name: /db-jump/ }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByText("127.0.0.1:13306 → 10.0.0.5:3306")).toBeVisible();
  await expect(page.getByText("✕ 127.0.0.1:6380 → 127.0.0.1:6379")).toBeVisible();
  await expectTerm(page, "端口转发 127.0.0.1:6380 → 127.0.0.1:6379 未启动");
  await page.screenshot({ path: "e2e/shots/9-forwards-status.png" });
});
