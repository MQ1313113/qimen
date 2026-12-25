import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 定时自动备份：要先设口令；立即备份；配置是空的不备份；内容没变不重复写；列表里点「恢复…」带上文件；后台定时到点自己做；没做成时底栏提醒
type Auto = { enabled: boolean; intervalHours: number; keep: number; password: string | null; files: { name: string; path?: string; size?: number; modifiedAt?: number }[] };
type Db = { autoBackup?: Auto; autoSaves?: { settings: { enabled: boolean; mode: string; dir: string; intervalHours: number; keep: number }; password: string | null }[]; backup?: { mode?: string; password: string }; autoStatusCalls?: number; autoFilesCalls?: number };
const mock = (page: Page) => page.evaluate(() => JSON.parse(JSON.stringify((window as unknown as { __QIMEN_MOCK__: Db }).__QIMEN_MOCK__, (_k, v) => (v instanceof Set ? undefined : v))) as Db);
const setMock = (page: Page, patch: Record<string, unknown>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: object }).__QIMEN_MOCK__, p), patch);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
});

const newConn = async (page: Page, name: string) => {
  await page.getByTitle("新建连接").click();
  const dlg = page.getByRole("dialog");
  await dlg.getByPlaceholder("例如：生产-订单库").fill(name);
  await dlg.getByPlaceholder("IP 或域名").fill(`${name}.local`);
  await dlg.getByRole("button", { name: "保存" }).click();
  await expect(dlg).toBeHidden();
};

test("定时自动备份：不设口令也能备份和恢复；改成用口令；空的不备份；没变不重复写；只留 N 份", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "设置" }).click();
  const settings = page.getByRole("dialog", { name: "设置" });
  const box = settings.locator("[data-auto-backup]");
  await expect(box).toContainText("还没有自动备份过");
  // 打开设置只读设置本身，不去读备份文件夹（默认在「文稿」里，macOS 会弹「想访问文稿文件夹」的权限框）
  await expect(box.locator("[data-auto-backup-list]")).toBeVisible();
  await expect(box.locator("[data-auto-backup-files]")).toHaveCount(0);
  expect((await mock(page)).autoFilesCalls ?? 0).toBe(0);
  expect((await mock(page)).autoStatusCalls ?? 0).toBeGreaterThan(0);

  // 默认「不设口令」：不出口令框，直接能保存
  await expect(box.getByRole("radio", { name: /不设口令/ })).toBeChecked();
  await expect(box.getByLabel("自动备份口令", { exact: true })).toHaveCount(0);
  await box.getByLabel(/定时自动备份/).check();
  await box.getByLabel("保留份数").fill("2");
  await box.locator("select").selectOption("6");
  await box.getByRole("button", { name: "保存设置" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toHaveText("已保存");
  expect((await mock(page)).autoSaves!.at(-1)).toEqual({ settings: { enabled: true, usePassword: false, mode: "keychain", dir: "", intervalHours: 6, keep: 2 }, password: null });

  // 配置是空的：不备份
  await box.getByRole("button", { name: "立即备份" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toContainText("没有备份");
  await expect(box.locator("[data-auto-backup-files]")).toHaveCount(0);
  await settings.getByRole("button", { name: "完成" }).click();

  await newConn(page, "bk-1");
  await page.getByRole("button", { name: "设置" }).click();
  await box.getByRole("button", { name: "立即备份" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toHaveText("已备份 1 个连接、0 个部署");
  await expect(box.locator("[data-auto-backup-file]")).toHaveCount(1);
  // 没变：不写新文件
  await box.getByRole("button", { name: "立即备份" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toHaveText("和上一份比没有变化，没有写新文件");
  await expect(box.locator("[data-auto-backup-file]")).toHaveCount(1);

  // 没设口令的备份：恢复时口令留空就能校验
  await box.locator("[data-auto-backup-file]").first().getByRole("button", { name: "恢复…" }).click();
  let dlg = page.getByRole("dialog", { name: "从备份恢复" });
  await dlg.getByRole("button", { name: "校验" }).click();
  await expect(dlg.getByText(/1 个连接/)).toBeVisible();
  await dlg.getByRole("button", { name: "取消" }).click();

  // 改成「用口令加密」：没填口令不让保存，两次不一致不让保存
  await box.getByRole("radio", { name: /用口令加密/ }).check();
  await box.getByRole("button", { name: "保存设置" }).click();
  await expect(box.getByText(/就要填一个口令/)).toBeVisible();
  await box.getByLabel("自动备份口令", { exact: true }).fill("secret-1");
  await box.getByLabel("再输一次自动备份口令").fill("secret-2");
  await box.getByRole("button", { name: "保存设置" }).click();
  await expect(box.getByText("两次输入的口令不一致")).toBeVisible();
  await box.getByLabel("再输一次自动备份口令").fill("secret-1");
  await box.getByRole("button", { name: "保存设置" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toHaveText("已保存");
  await expect(box.getByLabel("自动备份口令", { exact: true })).toHaveAttribute("placeholder", "已设置（留空不改）");
  // 换了加密方式：内容没变也写一份新的
  await box.getByRole("button", { name: "立即备份" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toContainText("已备份");
  await expect(box.locator("[data-auto-backup-file]")).toHaveCount(2);
  await settings.getByRole("button", { name: "完成" }).click();

  // 再加两个连接各备份一次：只留 2 份
  await newConn(page, "bk-2");
  await page.getByRole("button", { name: "设置" }).click();
  await box.getByRole("button", { name: "立即备份" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toContainText("已备份 2 个连接");
  await expect(box.locator("[data-auto-backup-file]")).toHaveCount(2);

  // 设了口令的备份：留空校验要求输入口令，输对了才行
  const newest = (await mock(page)).autoBackup!.files[0].name;
  await box.locator(`[data-auto-backup-file="${newest}"]`).getByRole("button", { name: "恢复…" }).click();
  dlg = page.getByRole("dialog", { name: "从备份恢复" });
  await expect(dlg.getByPlaceholder("选择 .qimen-backup 文件")).toHaveValue(new RegExp(newest.replace(/\./g, "\\.")));
  await dlg.getByRole("button", { name: "校验" }).click();
  await expect(dlg.getByText(/请输入口令/)).toBeVisible();
  await dlg.locator('input[type="password"]').fill("secret-1");
  await dlg.getByRole("button", { name: "校验" }).click();
  await expect(dlg.getByText(/2 个连接/)).toBeVisible();
});

test("导出备份：口令可以不填（只能在这台电脑上恢复）", async ({ page }) => {
  await page.goto("/");
  await newConn(page, "bk-1");
  await page.getByRole("button", { name: "设置" }).click();
  await page.getByRole("button", { name: "导出备份…" }).click();
  const dlg = page.getByRole("dialog", { name: "导出备份" });
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText(/已导出 1 个连接/)).toBeVisible();
  await expect(dlg.getByText(/只能在这台电脑上恢复/)).toBeVisible();
});

test("不加密：导出和自动备份都能选，界面上警告；恢复时填什么口令都能打开", async ({ page }) => {
  await page.goto("/");
  await newConn(page, "bk-plain");
  await page.getByRole("button", { name: "设置" }).click();
  const settings = page.getByRole("dialog", { name: "设置" });

  // 导出：默认「不设口令」，选「不加密」出警告、不显示口令框
  await page.getByRole("button", { name: "导出备份…" }).click();
  const dlg = page.getByRole("dialog", { name: "导出备份" });
  await expect(dlg.getByRole("radio", { name: /不设口令/ })).toBeChecked();
  await dlg.getByRole("radio", { name: /不加密/ }).check();
  await expect(dlg.locator("[data-export-plain-warn]")).toContainText("明文");
  await expect(dlg.locator('input[type="password"]')).toHaveCount(0);
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText(/已导出 1 个连接/)).toBeVisible();
  await expect(dlg.locator("[data-export-done-lock]")).toContainText("这份备份没有加密");
  const m = await mock(page);
  expect(m.backup!.mode).toBe("plain");
  expect(m.backup!.password).toBe("");
  await dlg.getByRole("button", { name: "完成" }).click();

  // 恢复：随便填一个口令（其实没加密）也能校验通过
  await settings.getByRole("button", { name: "从备份恢复…" }).click();
  const imp = page.getByRole("dialog", { name: "从备份恢复" });
  await imp.locator('input[placeholder="选择 .qimen-backup 文件"]').fill("/tmp/plain.qimen-backup");
  await imp.locator('input[type="password"]').fill("not-the-password");
  await imp.getByRole("button", { name: "校验" }).click();
  await expect(imp.getByText(/1 个连接/)).toBeVisible();
  await imp.getByRole("button", { name: "取消" }).click();

  // 自动备份选「不加密」：出警告；不填口令也能保存；不碰口令框
  const box = settings.locator("[data-auto-backup]");
  await box.getByLabel(/定时自动备份/).check();
  await box.getByRole("radio", { name: /不加密/ }).check();
  await expect(box.locator("[data-auto-backup-plain-warn]")).toContainText("明文");
  await expect(box.getByLabel("自动备份口令", { exact: true })).toHaveCount(0);
  await box.getByRole("button", { name: "保存设置" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toHaveText("已保存");
  expect((await mock(page)).autoSaves!.at(-1)).toEqual({ settings: { enabled: true, usePassword: false, mode: "plain", dir: "", intervalHours: 24, keep: 30 }, password: null });
  await box.getByRole("button", { name: "立即备份" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toHaveText("已备份 1 个连接、0 个部署");
  expect((await mock(page)).backup!.mode).toBe("plain");
  // 这份不加密的自动备份：口令留空就能校验
  await box.locator("[data-auto-backup-file]").first().getByRole("button", { name: "恢复…" }).click();
  const imp2 = page.getByRole("dialog", { name: "从备份恢复" });
  await imp2.getByRole("button", { name: "校验" }).click();
  await expect(imp2.getByText(/1 个连接/)).toBeVisible();
  await imp2.getByRole("button", { name: "取消" }).click();

  // 改成「用口令加密」但口令留空：拦下（原来是「不加密」不能沿用）
  await box.getByRole("radio", { name: /用口令加密/ }).check();
  await box.getByRole("button", { name: "保存设置" }).click();
  await expect(box.getByText(/就要填一个口令/)).toBeVisible();
});

test("定时自动备份：后台到点自己做，没做成时右下角提示", async ({ page }) => {
  await page.clock.install();
  await page.goto("/");
  await newConn(page, "bk-1");
  await page.getByRole("button", { name: "设置" }).click();
  const settings = page.getByRole("dialog", { name: "设置" });
  const box = settings.locator("[data-auto-backup]");
  await box.getByLabel(/定时自动备份/).check();
  await box.getByRole("radio", { name: /用口令加密/ }).check();
  await box.getByLabel("自动备份口令", { exact: true }).fill("secret-1");
  await box.getByLabel("再输一次自动备份口令").fill("secret-1");
  await box.getByRole("button", { name: "保存设置" }).click();
  await expect(box.locator("[data-auto-backup-note]")).toHaveText("已保存");

  // 启动 20 秒后第一次检查：到点了（从没做过），写一份；设置页跟着刷新
  await page.clock.fastForward(21_000);
  await expect(box.locator("[data-auto-backup-file]")).toHaveCount(1);
  await settings.getByRole("button", { name: "完成" }).click();

  // 下一次检查失败：右下角一条红色提示（原来只在底栏一行小字），设置页里也写着原因
  await setMock(page, { autoFail: "写不进备份文件夹 /x：Permission denied", autoClockSkew: 25 * 3600_000 });
  await page.clock.fastForward(10 * 60_000 + 1000);
  await expect(page.locator('[data-toast="error"]')).toContainText("自动备份没做成：写不进备份文件夹");
  await page.getByRole("button", { name: "设置" }).click();
  await expect(box.locator("[data-auto-backup-error]")).toContainText("Permission denied");
});

test("打开设置不读备份文件夹（不弹「访问文稿文件夹」）：只有点了「查看文件夹里的备份」或刚备份完才去读", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "设置" }).click();
  const settings = page.getByRole("dialog", { name: "设置" });
  const box = settings.locator("[data-auto-backup]");
  await expect(box).toContainText("还没有自动备份过");
  // 打开设置：只问了状态，没去列文件夹
  expect((await mock(page)).autoStatusCalls ?? 0).toBeGreaterThan(0);
  expect((await mock(page)).autoFilesCalls ?? 0).toBe(0);
  await expect(box.locator("[data-auto-backup-files]")).toHaveCount(0);
  await expect(box.getByRole("button", { name: "查看文件夹里的备份" })).toBeVisible();
  await settings.getByRole("button", { name: "完成" }).click();

  // 文件夹里已经有两份（用户以前备份过）：再打开设置还是不去读
  await setMock(page, {
    autoBackup: {
      enabled: false,
      dir: "",
      intervalHours: 24,
      keep: 30,
      password: null,
      lastCheckedAt: null,
      lastAt: null,
      lastFile: null,
      lastError: null,
      lastNote: null,
      files: [
        { name: "qimen-auto-20261225-100000.qimen-backup", path: "/Users/me/Documents/Qimen备份/qimen-auto-20261225-100000.qimen-backup", size: 2048, modifiedAt: 1 },
        { name: "qimen-auto-20261224-100000.qimen-backup", path: "/Users/me/Documents/Qimen备份/qimen-auto-20261224-100000.qimen-backup", size: 1024, modifiedAt: 0 },
      ],
    },
  });
  await page.getByRole("button", { name: "设置" }).click();
  await expect(box).toContainText("还没有自动备份过");
  expect((await mock(page)).autoFilesCalls ?? 0).toBe(0);
  await expect(box.locator("[data-auto-backup-files]")).toHaveCount(0);

  // 用户自己点「查看文件夹里的备份」：这时候才去读，列出文件
  await box.getByRole("button", { name: "查看文件夹里的备份" }).click();
  await expect(box.locator("[data-auto-backup-files]")).toContainText("共 2 份");
  await expect(box.locator("[data-auto-backup-file]")).toHaveCount(2);
  await expect(box.locator("[data-auto-backup-file]").first()).toContainText("qimen-auto-20261225-100000.qimen-backup");
  expect((await mock(page)).autoFilesCalls ?? 0).toBe(1);
  // 「刷新」是用户自己再点，才再读一次
  await box.getByRole("button", { name: "刷新" }).click();
  await expect.poll(async () => (await mock(page)).autoFilesCalls ?? 0).toBe(2);
  await settings.getByRole("button", { name: "完成" }).click();

  // 关掉再打开设置：清单又回到没读的状态（每次打开设置都不读）
  await page.getByRole("button", { name: "设置" }).click();
  await expect(box.locator("[data-auto-backup-files]")).toHaveCount(0);
  expect((await mock(page)).autoFilesCalls ?? 0).toBe(2);
});
