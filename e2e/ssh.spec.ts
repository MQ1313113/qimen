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
      // 从别处抄来的 ssh 命令（原来把「-p 2222 root」整个当成了用户名）
      m.parseQuickTarget("ssh -p 2222 root@1.2.3.4"),
      m.parseQuickTarget("root@1.2.3.4 -p 2222"),
      m.parseQuickTarget("ssh -l admin -p2200 db.internal"),
      // 快速连接做不了的（私钥、别的选项）、看不懂的：不连
      m.parseQuickTarget("ssh -i ~/.ssh/id_rsa root@h"),
      m.parseQuickTarget("a@b@h"),
      m.parseQuickTarget("ssh -p abc h"),
      m.parseQuickTarget("ssh -p"),
    ];
  });
  expect(parse).toEqual([
    { username: "root", host: "10.0.0.1", port: 2222 },
    { username: "", host: "host", port: null },
    { username: "admin", host: "::1", port: 22 },
    null,
    null,
    { username: "root", host: "1.2.3.4", port: 2222 },
    { username: "root", host: "1.2.3.4", port: 2222 },
    { username: "admin", host: "db.internal", port: 2200 },
    null,
    null,
    null,
    null,
  ]);
});

test("快速连接：看不懂的地址说该怎么写；认 ssh -p 的写法；密码没地方存时不给「记住密码」；连接中可以取消", async ({ page }) => {
  const bar = page.getByPlaceholder("快速连接：user@host:port");
  // 看不懂：说该怎么写（原来只是框变红）；接着改就收掉
  await bar.fill("root@1.2.3.4 -x");
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-quick-hint]")).toContainText("ssh -p 端口 user@host");
  await expect(page.getByRole("tab")).toHaveCount(0);
  await bar.fill("ssh -p 2222 root@pw.local");
  await expect(page.locator("[data-quick-hint]")).toHaveCount(0);
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  // 端口认出来了（标签的悬停说明里写着连的是哪）
  // （密码框开着，按角色找不到它后面的标签，用选择器找）
  await expect(page.locator('[role="tab"]')).toHaveAttribute("title", /root@pw\.local:2222/);
  // 这是快速连接：密码没地方存，不给那个勾了也白勾的「记住密码」，改成告诉用户怎么才能记住
  const ask = page.getByRole("dialog", { name: "输入密码" });
  await expect(ask.locator("[data-no-remember]")).toContainText("保存为连接");
  await expect(ask.getByRole("checkbox")).toHaveCount(0);
  await ask.getByRole("textbox").fill("secret");
  await ask.getByRole("button", { name: "登录" }).click();
  await expect(page.locator("[data-pane-id]:visible").getByText("已连接", { exact: true })).toBeVisible();

  // 连接中可以取消：对方一直没反应时不用干等
  await bar.fill("hang.local");
  await page.keyboard.press("Enter");
  const pane = page.locator("[data-pane-id]:visible");
  await expect(pane.getByText("连接中…")).toBeVisible();
  const closedBefore = (await mock(page)).closed.length;
  await pane.getByRole("button", { name: "取消" }).click();
  await expect(pane.getByText("未连接", { exact: true })).toBeVisible();
  await expect(pane.getByRole("button", { name: "取消" })).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => document.querySelector<HTMLElement & { readText?: () => string }>('[aria-label="hang.local 终端"]')?.readText?.() ?? "")).toContain("已取消连接");
  expect((await mock(page)).closed.length).toBe(closedBefore + 1);
  // 键盘还在终端里：回车重新连
  await expect(pane.locator(".xterm-helper-textarea")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(pane.getByText("连接中…")).toBeVisible();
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

test("远程转发与动态转发：连接设置里配置、校验；打开终端后显示状态和失败原因", async ({ page }) => {
  const dlg = page.getByRole("dialog");
  await page.getByTitle("新建连接").click();
  await dlg.getByPlaceholder("例如：生产-订单库").fill("tunnel-web");
  await dlg.getByPlaceholder("IP 或域名").fill("web.local");
  // 远程转发：默认本机目标端口为空，保存时拦住
  await dlg.getByRole("button", { name: "添加远程转发" }).click();
  await dlg.getByPlaceholder("80").fill("");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByText("第 1 条远程转发缺少本机目标（地址或端口）")).toBeVisible();
  // 填上：服务器上 8080（故意和第二条重复）→ 本机 80
  // 一行里是：地址下拉框、服务器端口、本机主机、本机端口
  const r = dlg.locator('[aria-label="删除远程转发"]').first().locator("xpath=..");
  await r.locator("input").nth(0).fill("8080");
  await r.locator("input").nth(1).fill("127.0.0.1");
  await r.locator("input").nth(2).fill("80");
  // 手滑多打了一个字母、或者粘贴进来带着冒号：只留下数字（原来整个端口会被清空，变成「自动分配」）
  await r.locator("input").nth(0).fill("8080a");
  await expect(r.locator("input").nth(0)).toHaveValue("8080");
  await r.locator("input").nth(2).fill(":80");
  await expect(r.locator("input").nth(2)).toHaveValue("80");
  // 再加一条：端口留空（服务器分配）→ 本机 3000
  await dlg.getByRole("button", { name: "添加远程转发" }).click();
  const r2 = dlg.locator('[aria-label="删除远程转发"]').nth(1).locator("xpath=..");
  await r2.locator("input").nth(1).fill("127.0.0.1");
  await r2.locator("input").nth(2).fill("3000");
  // 第二条改成和第一条一样的服务器端口：提示重复
  await r2.locator("input").nth(0).fill("8080");
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg.getByText("远程转发中有重复的服务器端口")).toBeVisible();
  await r2.locator("input").nth(0).fill("");
  // 动态转发：勾上后默认 127.0.0.1:1080
  await dlg.getByText(/启用 SOCKS5 代理/).click();
  await expect(dlg.getByText("代理地址 socks5://127.0.0.1:1080")).toBeVisible();
  await page.screenshot({ path: "e2e/shots/36-tunnel-settings.png" });
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
  const saved = (await mock(page)).connections.find((c) => c.name === "tunnel-web")!;
  expect(saved.options.remoteForwards).toEqual([
    { bindHost: "127.0.0.1", bindPort: 8080, localHost: "127.0.0.1", localPort: 80 },
    { bindHost: "127.0.0.1", bindPort: 0, localHost: "127.0.0.1", localPort: 3000 },
  ]);
  expect(saved.options.socks).toEqual({ bindHost: "127.0.0.1", bindPort: 1080 });

  // 打开终端：状态条里三种转发都在；被占用的那条显示 ✕ 和原因
  await page.getByRole("treeitem", { name: /tunnel-web/ }).dblclick();
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();
  const bar = page.locator("[data-pane-id]:visible");
  await expect(bar.getByText("服务器 127.0.0.1:8080 → 本机 127.0.0.1:80")).toBeVisible();
  await expect(bar.getByText("✕ 服务器 127.0.0.1:8080 → 本机 127.0.0.1:80")).toHaveAttribute("title", /端口被占用/);
  await expect(bar.getByText("服务器 127.0.0.1:41000 → 本机 127.0.0.1:3000")).toBeVisible();
  await expect(bar.getByText("SOCKS 1080")).toHaveAttribute("title", "本机 SOCKS5 代理：socks5://127.0.0.1:1080");
  await page.screenshot({ path: "e2e/shots/37-tunnel-status.png" });
});

test("终端：一个窗格只登录一次；「打开」还在路上就取消的不会在后台接着登录；OSC 7 里解不出来的路径不会让终端卡住", async ({ page }) => {
  type M = { opens: string[]; closed: string[]; sessionIds: string[]; prompts: { sessionId: string }[]; sshOpenDelay?: number };
  const db = () =>
    page.evaluate(() => {
      const d = (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__;
      return { opens: d.opens, closed: d.closed, sessionIds: d.sessionIds, prompts: d.prompts.map((p) => p.sessionId) };
    });
  const bar = page.getByPlaceholder("快速连接：user@host:port");

  // 开一个终端：后端只收到一次「打开」。开发模式下组件是「挂载 → 卸载 → 再挂载」，原来第一遍也去登录了——
  // 它的「关闭」发得比「打开」早（等于没关），服务器上多出一个没人管的会话，指纹 / 密码也多问一遍
  await bar.fill("once.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.locator("[data-pane-id]:visible").getByText("已连接", { exact: true })).toBeVisible();
  await page.waitForTimeout(300);
  let m = await db();
  expect(m.opens).toHaveLength(1);
  expect(m.sessionIds).toEqual(m.opens);
  expect(m.prompts).toEqual(m.opens);

  // OSC 7（shell 报告当前目录）里的路径解不出来：目录名里有个 %、或者是按 GBK 转的。
  // 原来 decodeURIComponent 在终端解析输出的半路上抛错，之后这个终端一个字都不再显示
  const feed = (data: string) =>
    page.evaluate((d) => void (document.querySelector("[aria-label$=' 终端']") as HTMLElement & { feed: (s: string) => Promise<void> }).feed(d), data);
  await feed("\x1b]7;file://once.local/data/100%_done\x07after-osc-1\r\n");
  await expectTerm(page, "after-osc-1");
  await feed("\x1b]7;file://once.local/home/%D6%D0\x07after-osc-2\r\n");
  await expectTerm(page, "after-osc-2");
  const paths = await page.evaluate(async () => {
    const { osc7Path } = (await import("/src/features/ssh/osc7.ts" as string)) as typeof import("../src/features/ssh/osc7");
    return ["/home/%E4%B8%AD%E6%96%87/a%20b", "/data/100%_done", "/home/%D6%D0", "/x/%zz", "/plain"].map(osc7Path);
  });
  // 按规矩转过的照常解；没转过的（里面没有 %XX）原样用；认不出编码的这一次不跟
  expect(paths).toEqual(["/home/中文/a b", "/data/100%_done", null, "/x/%zz", "/plain"]);

  // 「打开」还在路上的时候点了取消：那一次「关闭」比「打开」先到后端，后端里还没有这个会话，等于没关。
  // 原来它之后照样登录、照样弹出指纹确认——用户明明已经取消了
  await page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.sshOpenDelay = 400));
  await bar.fill("slow.local");
  await page.keyboard.press("Enter");
  const pane = page.locator("[data-pane-id]:visible");
  await expect(pane.getByText("连接中…")).toBeVisible();
  await pane.getByRole("button", { name: "取消" }).click();
  await expect(pane.getByText("未连接", { exact: true })).toBeVisible();
  await page.waitForTimeout(900);
  await expect(page.getByRole("dialog", { name: "首次连接，请确认服务器指纹" })).toHaveCount(0);
  m = await db();
  // 打开过两个会话（once、slow），slow 那个打开之后被补关了一次；没有为它问过任何问题，活着的只有 once
  expect(m.opens).toHaveLength(2);
  expect(m.closed.filter((id) => id === m.opens[1])).toHaveLength(2);
  expect(m.prompts).toEqual([m.opens[0]]);
  expect(m.sessionIds).toEqual([m.opens[0]]);
});
