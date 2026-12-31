import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

// 烧录工作区：MCU（探针连接 → 选固件 → 烧录 / 擦除 / 停止）、WIFI 模组（选文件自动填地址 → START）、烧录记录（导出 / 清空）
type McuReq = { op: string; chipId: string; flmPath: string | null; ramBase: number; firmwarePath: string | null; binAddress: number | null; chipErase: boolean; verify: boolean; runAfter: boolean };
type EspReq = { op: string; port: string; options: { baud: number; flashMode: number | null; flashFreq: number | null; eraseAll: boolean }; files: { name: string; path: string; address: number }[] };
type MockDb = { flashRuns?: (McuReq | EspReq)[]; flashSaved?: { path: string; text: string }; flashCombined?: { files: { address: number }[]; outPath: string } };
const mock = (page: Page) => page.evaluate(() => JSON.parse(JSON.stringify((window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__, (k, v) => (v instanceof Set ? undefined : v))) as MockDb);
const setMock = (page: Page, patch: Record<string, unknown>) => page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: object }).__QIMEN_MOCK__, p), patch);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const ws = (page: Page) => page.locator("[data-flash-workspace]");
const openFlash = (page: Page) => (async () => { await page.locator("[data-workspace-switch]").getByRole("button", { name: "工具", exact: true }).click(); await page.locator("[data-workspace-switch]").getByRole("button", { name: "烧录", exact: true }).click(); })();
const backToConn = (page: Page) => (async () => { await page.locator("[data-workspace-switch]").getByRole("button", { name: "服务器", exact: true }).click(); await page.locator("[data-workspace-switch]").getByRole("button", { name: "连接", exact: true }).click(); })();
const nav = (page: Page, name: string) => ws(page).getByRole("navigation", { name: "烧录" }).getByRole("button", { name: new RegExp(name) }).click();

test("烧录：工作区切换、MCU 连接探针、烧录进度、停止、整片擦除要确认、记录", async ({ page }) => {
  await openFlash(page);
  await expect(ws(page)).toBeVisible();
  await expect.poll(() => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { windowTitle?: string } }).__QIMEN_MOCK__.windowTitle)).toBe("烧录 — Qimen");
  const mcu = page.locator('[data-flash-page="mcu"]');
  // 内置算法的信息
  await expect(mcu.locator("[data-flm-info]")).toContainText("HC32F4A0 2MB Flash");
  // 没连探针、没选固件：烧录按钮灰着，说清缺什么
  await expect(mcu.getByRole("button", { name: "烧录", exact: true })).toBeDisabled();
  await expect(mcu.locator("[data-mcu-block]")).toHaveText("先连接探针");
  await mcu.getByRole("button", { name: "连接", exact: true }).click();
  await expect(mcu.locator("[data-mcu-connected]")).toContainText("Cortex-M4");
  await expect(mcu.locator("[data-mcu-block]")).toHaveText("先选固件");
  // 选固件（mock 的文件对话框给的路径）
  await page.evaluate(() => Object.assign((window as unknown as { __QIMEN_MOCK__: object }).__QIMEN_MOCK__, { nextOpenPath: "/Users/test/fw/app.hex" }));
  await mcu.getByRole("region", { name: "2. 固件" }).getByRole("button", { name: "浏览…" }).click();
  await expect(mcu.locator("[data-fw-info]")).toContainText("CRC32 0x1A2B3C4D");
  await mcu.getByRole("button", { name: "烧录", exact: true }).click();
  await expect(mcu.locator('[data-flash-progress="ok"]')).toBeVisible();
  await expect(mcu.locator("[data-flash-log]")).toContainText("芯片端 CRC32 校验通过");
  let runs = (await mock(page)).flashRuns as McuReq[];
  expect(runs[0]).toMatchObject({ op: "program", chipId: "hc32f4a0", ramBase: 0x1ffe0000, firmwarePath: "/Users/test/fw/app.hex", binAddress: null, verify: true, runAfter: true, chipErase: false });

  // 停止：烧录中点「停止」→ 显示已停止，记一条失败的记录
  await setMock(page, { flashSlow: 150 });
  await mcu.getByRole("button", { name: "烧录", exact: true }).click();
  await expect(mcu.getByRole("button", { name: "停止" })).toBeEnabled();
  await mcu.getByRole("button", { name: "停止" }).click();
  await expect(mcu.locator("[data-flash-progress]")).toContainText("已停止");
  await setMock(page, { flashSlow: 5 });

  // 整片擦除先确认；取消就什么都不做
  await mcu.getByRole("button", { name: "整片擦除" }).click();
  const dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("不能撤销");
  await dlg.getByRole("button", { name: "取消" }).click();
  runs = (await mock(page)).flashRuns as McuReq[];
  expect(runs.filter((r) => r.op === "erase")).toHaveLength(0);
  await mcu.getByRole("button", { name: "整片擦除" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "擦除" }).click();
  await expect(mcu.locator("[data-flash-log]")).toContainText("整片擦除完成");

  // 超出 Flash 的固件：先在界面上说，不让烧
  await setMock(page, { nextOpenPath: "/Users/test/fw/huge.bin" });
  await mcu.getByRole("region", { name: "2. 固件" }).getByRole("button", { name: "浏览…" }).click();
  await expect(mcu.locator("[data-mcu-block]")).toContainText("超出了 Flash 范围");
  await expect(mcu.getByRole("button", { name: "烧录", exact: true })).toBeDisabled();
  // BIN 有起始地址；填错了也拦
  await setMock(page, { nextOpenPath: "/Users/test/fw/app.bin" });
  await mcu.getByRole("region", { name: "2. 固件" }).getByRole("button", { name: "浏览…" }).click();
  await mcu.getByLabel("BIN 起始地址").fill("0xZZ");
  await expect(mcu.locator("[data-mcu-block]")).toHaveText("BIN 的起始地址填得不对");
  await mcu.getByLabel("BIN 起始地址").fill("0x8000");
  await expect(mcu.locator("[data-fw-info]")).toContainText("0x00008000");

  // 记录：烧录成功一条、停止一条、擦除一条
  await nav(page, "烧录记录");
  const rec = page.locator('[data-flash-page="records"]');
  await expect(rec.locator("[data-record]")).toHaveCount(3);
  await expect(rec.locator('[data-record="fail"]')).toContainText("已停止");
  await expect(rec.locator("[data-records-count]")).toHaveText("3 条 · 成功 2 · 失败 1");
  await rec.getByRole("button", { name: "导出 CSV" }).click();
  await expect(rec.locator("[data-records-msg]")).toContainText("已导出 3 条");
  const saved = (await mock(page)).flashSaved!;
  expect(saved.path).toMatch(/烧录记录_.*\.csv$/);
  expect(saved.text.split("\r\n")[0]).toBe("时间,类型,目标,固件,结果,信息,耗时(s)");
  expect(saved.text).toContain('"MCU 烧录","HC32F4A0","app.hex","成功","CRC32 0x1A2B3C4D"');
  // 设置记在本机：重开还在
  await page.reload();
  await openFlash(page);
  await expect(page.locator('[data-flash-page="records"]')).toBeVisible();
  await expect(page.locator('[data-flash-page="records"] [data-record]')).toHaveCount(3);
  await page.locator('[data-flash-page="records"]').getByRole("button", { name: "清空" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "清空" }).click();
  await expect(page.locator('[data-flash-page="records"] [data-record]')).toHaveCount(0);
  // 回到「连接」：下面的界面能用
  await backToConn(page);
  await expect(ws(page)).toHaveCount(0);
});

test("烧录：上次勾着「整片擦除后再烧」，重开也是不勾的", async ({ page }) => {
  await page.evaluate(() =>
    localStorage.setItem("qimen.flash.mcu", JSON.stringify({ chipId: "hc32f4a0", firmware: "/Users/test/fw/app.hex", chipErase: true })),
  );
  await page.reload();
  await openFlash(page);
  const mcu = page.locator('[data-flash-page="mcu"]');
  const eraseBox = mcu.getByRole("checkbox", { name: /整片擦除后再烧/ });
  await expect(eraseBox).not.toBeChecked();
  await mcu.getByRole("button", { name: "连接", exact: true }).click();
  await expect(mcu.locator("[data-mcu-connected]")).toBeVisible();
  await mcu.getByRole("button", { name: "烧录", exact: true }).click();
  await expect(mcu.locator('[data-flash-progress="ok"]')).toBeVisible();
  const runs = (await mock(page)).flashRuns as McuReq[];
  expect(runs[0]).toMatchObject({ op: "program", chipErase: false });
});

test("烧录：探针、串口插上后自动刷新，不用点刷新按钮", async ({ page }) => {
  // 一开始什么都没插
  await setMock(page, { flashProbes: [], flashPorts: [] });
  await openFlash(page);
  const mcu = page.locator('[data-flash-page="mcu"]');
  await expect(mcu.locator("[data-mcu-probe]")).toContainText("没有找到 CMSIS-DAP 探针");
  await expect(mcu.getByText("插上探针后会自动出现")).toBeVisible();
  // 插上探针：不点刷新，等它自己出现，并自动选中
  await setMock(page, { flashProbes: [{ path: "DevSrvsID:4294971111", label: "CMSIS-DAP · 新插上的（C251:F00A）", vid: 0xc251, pid: 0xf00a, serial: "0002" }] });
  await expect(mcu.locator("[data-mcu-probe]")).toContainText("CMSIS-DAP · 新插上的", { timeout: 8000 });
  await expect(mcu.locator("[data-mcu-probe] select")).toHaveValue("DevSrvsID:4294971111");
  // 拔掉：变回「没有找到」
  await setMock(page, { flashProbes: [] });
  await expect(mcu.locator("[data-mcu-probe]")).toContainText("没有找到 CMSIS-DAP 探针", { timeout: 8000 });
  // 连着的时候拔掉：自己变成没连上，不用点断开
  const probe = { path: "DevSrvsID:4294971111", label: "CMSIS-DAP · 新插上的（C251:F00A）", vid: 0xc251, pid: 0xf00a, serial: "0002" };
  await setMock(page, { flashProbes: [probe] });
  await expect(mcu.locator("[data-mcu-probe] select")).toHaveValue(probe.path, { timeout: 8000 });
  await mcu.getByRole("button", { name: "连接", exact: true }).click();
  await expect(mcu.locator("[data-mcu-connected]")).toBeVisible();
  await setMock(page, { flashProbes: [] });
  await expect(mcu.locator("[data-mcu-connected]")).toHaveCount(0, { timeout: 8000 });
  await expect(mcu.getByRole("button", { name: "连接", exact: true })).toBeVisible();
  await expect(mcu.locator("[data-flash-log]")).toContainText("探针被拔掉了，已断开");
  expect(await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { flashConnected?: string | null } }).__QIMEN_MOCK__.flashConnected)).toBeNull();

  // WIFI 串口：同样自己出现、自动选中
  await nav(page, "WIFI 模组");
  const esp = page.locator('[data-flash-page="esp"]');
  await expect(esp.locator("[data-esp-port]")).toContainText("没有找到串口");
  await setMock(page, { flashPorts: [{ path: "/dev/cu.usbmodem1101", label: "cu.usbmodem1101 · ESP USB（303A:1001）", vid: 0x303a, pid: 0x1001 }] });
  await expect(esp.locator("[data-esp-port]")).toContainText("cu.usbmodem1101 · ESP USB", { timeout: 8000 });
  await expect(esp.locator("[data-esp-port] select")).toHaveValue("/dev/cu.usbmodem1101");
  await setMock(page, { flashPorts: [] });
  await expect(esp.locator("[data-esp-port]")).toContainText("没有找到串口", { timeout: 8000 });
});

test("烧录：WIFI 模组——选文件自动填地址（合并固件放 0x0）、DoNotChgBin、START 的请求、CombineBin", async ({ page }) => {
  await openFlash(page);
  await nav(page, "WIFI 模组");
  const esp = page.locator('[data-flash-page="esp"]');
  await expect(esp.getByRole("button", { name: "START" })).toBeDisabled();
  await expect(esp.locator("[data-esp-block]")).toHaveText("请至少勾选一个文件");
  // 合并好的完整固件：名字像 app，也放 0x0
  await setMock(page, { nextOpenPath: "/Users/test/fw/iflash-merged-3.0.1.bin" });
  await esp.locator('[data-esp-slot="0"]').getByRole("button", { name: "浏览…" }).click();
  await expect(esp.getByLabel("第 1 个文件的地址")).toHaveValue("0x0");
  await expect(esp.locator('[data-esp-slot="0"]')).toContainText("合并好的完整固件");
  // 分区表 0x8000
  await setMock(page, { nextOpenPath: "/Users/test/fw/partition-table.bin" });
  await esp.locator('[data-esp-slot="1"]').getByRole("button", { name: "浏览…" }).click();
  await expect(esp.getByLabel("第 2 个文件的地址")).toHaveValue("0x8000");
  await esp.getByLabel("勾选第 2 个文件").uncheck();
  // DoNotChgBin 默认勾着：速率 / 模式不能选，送给后端的是 null
  await expect(esp.getByRole("radiogroup", { name: "SPI MODE" }).getByRole("radio", { name: "QIO" })).toBeDisabled();
  // 写完之后校验也用进度条：停在校验一半时，阶段是 VERIFY、进度条写着「校验 …」和 50%
  await setMock(page, { flashVerifyHold: 1500 });
  await esp.getByRole("button", { name: "START" }).click();
  await expect(esp.locator('[data-esp-phase="verify"]')).toHaveText("VERIFY · 校验中");
  await expect(esp.locator("[data-flash-progress]")).toContainText("校验 iflash-merged-3.0.1.bin");
  await expect(esp.locator("[data-flash-progress]")).toContainText("50%");
  await expect(esp.locator('[data-esp-phase="finish"]')).toBeVisible();
  await setMock(page, { flashVerifyHold: 0 });
  await expect(esp.locator("[data-esp-info]")).toContainText("a0:76:4e:12:34:56");
  let runs = (await mock(page)).flashRuns as EspReq[];
  expect(runs[0]).toMatchObject({ op: "write", port: "/dev/cu.usbserial-110", options: { baud: 115200, flashMode: null, flashFreq: null, eraseAll: false }, files: [{ name: "iflash-merged-3.0.1.bin", address: 0 }] });
  // 去掉 DoNotChgBin：QIO + 80MHz → 模式 0、频率 0xF
  await esp.getByText("DoNotChgBin（不改 bin 头里的 SPI 设置）").click();
  await esp.getByRole("radiogroup", { name: "SPI MODE" }).getByRole("radio", { name: "QIO" }).check();
  await esp.getByRole("radiogroup", { name: "SPI SPEED" }).getByRole("radio", { name: "80MHz" }).check();
  await esp.getByLabel("勾选第 2 个文件").check();
  await esp.getByLabel("第 2 个文件的地址").fill("0x8000");
  await esp.getByRole("button", { name: "START" }).click();
  await expect.poll(async () => ((await mock(page)).flashRuns ?? []).length).toBe(2);
  runs = (await mock(page)).flashRuns as EspReq[];
  expect(runs[1].options).toMatchObject({ flashMode: 0, flashFreq: 0xf });
  expect(runs[1].files.map((f) => f.address)).toEqual([0, 0x8000]);
  // 地址填错：拦下来并说明
  await esp.getByLabel("第 2 个文件的地址").fill("abc");
  await expect(esp.locator('[data-esp-slot="1"]')).toContainText("地址填得不对");
  await expect(esp.getByRole("button", { name: "START" })).toBeDisabled();
  await esp.getByLabel("第 2 个文件的地址").fill("0x8000");
  // CombineBin
  await esp.getByRole("button", { name: "CombineBin" }).click();
  await expect(esp.locator("[data-combine-done]")).toContainText("target.bin");
  expect((await mock(page)).flashCombined!.outPath).toBe("/Users/test/Downloads/target.bin");
  // 同步不上：失败的原因进日志、进记录
  await setMock(page, { flashFail: "同步失败：没有收到模组的应答" });
  await esp.getByRole("button", { name: "START" }).click();
  await expect(esp.locator('[data-esp-phase="error"]')).toBeVisible();
  await expect(esp.locator("[data-flash-log]")).toContainText("同步失败：没有收到模组的应答");
  // 文件和地址记在本机：重开还在
  await page.reload();
  await openFlash(page);
  const esp2 = page.locator('[data-flash-page="esp"]');
  await expect(esp2).toBeVisible();
  await expect(esp2.getByLabel("第 1 个文件的地址")).toHaveValue("0x0");
  await expect(esp2.getByLabel("第 1 个文件", { exact: true })).toHaveValue("/Users/test/fw/iflash-merged-3.0.1.bin");
  await nav(page, "烧录记录");
  await expect(page.locator('[data-flash-page="records"] [data-record]')).toHaveCount(3);
  await expect(page.locator('[data-flash-page="records"] [data-record="fail"]')).toContainText("同步失败");
});

test("烧录的设置和记录跟着备份走：导出带上，清掉后恢复回来，界面跟着换", async ({ page }) => {
  const mcuSettings = { chipId: "hc32f460", firmware: "/Users/test/fw/app.hex" };
  const rec = (fw: string) => ({ t: "2026/12/20 10:00:00", kind: "MCU", target: "HC32F460", fw, ok: true, msg: "", sec: 3 });
  await page.evaluate(
    ([m, r]) => {
      localStorage.setItem("qimen.flash.mcu", JSON.stringify(m));
      localStorage.setItem("qimen.flash.records", JSON.stringify(r));
    },
    [mcuSettings, [rec("a.hex")]] as const,
  );
  await page.getByRole("button", { name: "设置" }).click();
  const settings = page.getByRole("dialog", { name: "设置" });
  await expect(settings.locator("[data-backup-excluded]")).toContainText("固件");
  await settings.getByRole("button", { name: "导出备份…" }).click();
  let dlg = page.getByRole("dialog", { name: "导出备份" });
  await dlg.getByRole("radio", { name: /用口令加密/ }).check();
  await dlg.locator('input[type="password"]').nth(0).fill("secret-1");
  await dlg.locator('input[type="password"]').nth(1).fill("secret-1");
  await dlg.getByRole("button", { name: "选择位置并导出" }).click();
  await expect(dlg.getByText(/以及烧录的设置和记录/)).toBeVisible();
  const saved = (await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { backup: { flash: Record<string, string> } } }).__QIMEN_MOCK__.backup.flash)) as Record<string, string>;
  expect(JSON.parse(saved["qimen.flash.mcu"])).toEqual(mcuSettings);
  await dlg.getByRole("button", { name: "完成" }).click();

  // 本机的烧录设置没了、记录换成另一条；先打开烧录工作区（恢复之后它要跟着换）
  await page.evaluate((r) => {
    localStorage.removeItem("qimen.flash.mcu");
    localStorage.setItem("qimen.flash.records", JSON.stringify(r));
  }, [rec("b.hex")]);
  await settings.getByRole("button", { name: "完成" }).click();
  await openFlash(page);
  const mcu = page.locator('[data-flash-page="mcu"]');
  await expect(mcu.getByLabel("固件文件")).toHaveValue("");

  await page.getByRole("button", { name: "设置" }).click();
  await settings.getByRole("button", { name: "从备份恢复…" }).click();
  dlg = page.getByRole("dialog", { name: "从备份恢复" });
  await dlg.getByRole("button", { name: "浏览…" }).click();
  await dlg.locator('input[type="password"]').fill("secret-1");
  await dlg.getByRole("button", { name: "校验" }).click();
  await expect(dlg.getByText(/以及烧录的设置和记录/)).toBeVisible();
  await dlg.getByRole("button", { name: "恢复" }).click();
  // 「跳过」：本机的 MCU 设置是打开页面时存的默认值（没选过文件）→ 用备份的；记录两边合在一起
  await expect(dlg.locator("[data-restored-flash]")).toContainText("换上了 1 页设置");
  await expect(dlg.locator("[data-restored-flash]")).toContainText("补进 1 条烧录记录");
  await dlg.getByRole("button", { name: "完成" }).click();
  await settings.getByRole("button", { name: "完成" }).click();
  await expect(mcu.getByLabel("固件文件")).toHaveValue("/Users/test/fw/app.hex");
  const records = await page.evaluate(() => JSON.parse(localStorage.getItem("qimen.flash.records") ?? "[]").map((r: { fw: string }) => r.fw));
  expect(records).toEqual(["b.hex", "a.hex"]);
  await nav(page, "烧录记录");
  await expect(page.locator('[data-flash-page="records"]').locator("[data-records-count]")).toContainText("2 条");

  // 再恢复一次：一样的东西不重复加
  await page.getByRole("button", { name: "设置" }).click();
  await settings.getByRole("button", { name: "从备份恢复…" }).click();
  dlg = page.getByRole("dialog", { name: "从备份恢复" });
  await dlg.getByRole("button", { name: "浏览…" }).click();
  await dlg.locator('input[type="password"]').fill("secret-1");
  await dlg.getByRole("button", { name: "校验" }).click();
  await dlg.getByRole("button", { name: "恢复" }).click();
  await expect(dlg.locator("[data-restored-flash]")).toContainText("设置没动");
  await expect(dlg.locator("[data-restored-flash]")).toContainText("烧录记录没有要补的");
  await dlg.getByRole("button", { name: "完成" }).click();

  // 本机已经选了别的固件：「跳过」留着本机的，「覆盖」换成备份的
  await page.evaluate(() => localStorage.setItem("qimen.flash.mcu", JSON.stringify({ chipId: "hc32f4a0", firmware: "/Users/test/fw/mine.hex" })));
  for (const [mode, expected] of [["保留本机的，跳过", "mine.hex"], ["用备份覆盖本机的", "app.hex"]] as const) {
    await settings.getByRole("button", { name: "从备份恢复…" }).click();
    dlg = page.getByRole("dialog", { name: "从备份恢复" });
    await dlg.getByRole("button", { name: "浏览…" }).click();
    await dlg.locator('input[type="password"]').fill("secret-1");
    await dlg.getByRole("button", { name: "校验" }).click();
    await dlg.getByRole("combobox").selectOption({ label: mode });
    await dlg.getByRole("button", { name: "恢复" }).click();
    await expect(dlg.locator("[data-restored-flash]")).toBeVisible();
    expect(await page.evaluate(() => JSON.parse(localStorage.getItem("qimen.flash.mcu") ?? "{}").firmware)).toContain(expected);
    await dlg.getByRole("button", { name: "完成" }).click();
  }
});

test("串口日志：开始采集、收数据、关键字事件、标记、发送、暂停显示、断开、切走再回来还在、停止要确认", async ({ page }) => {
  type Uart = { uartStarts?: { port: string; baud: number; encoding: string; keywords: string; logDir: string }[]; uartSent?: { text: string; hex: boolean; eol: string; escape: boolean }[]; uartMarks?: string[]; revealed?: string };
  const feed = (text: string, notice?: { level: string; text: string; beep: boolean }) =>
    page.evaluate(([t, n]) => (window as unknown as { __QIMEN_MOCK__: { uartFeed: (t: string, n?: unknown) => void } }).__QIMEN_MOCK__.uartFeed(t as string, n ?? undefined), [text, notice ?? null] as const);
  await openFlash(page);
  await nav(page, "串口日志");
  const p = page.locator('[data-flash-page="uartlog"]');
  // 串口列表自动带出来，选了第一个
  await expect(p.getByLabel("串口", { exact: true })).toHaveValue("/dev/cu.usbserial-110");
  await expect(p.locator("[data-uart-port-hint]")).toContainText("CP2102");
  // 没开始采集：发送、标记点不了
  await expect(p.getByRole("button", { name: "插入标记" })).toBeDisabled();
  await expect(p.locator('[data-uart-status="stopped"]')).toContainText("未采集");
  await p.getByLabel("波特率", { exact: true }).fill("921600");
  await p.getByLabel("编码").selectOption("utf8");
  await p.getByRole("button", { name: "开始采集" }).click();
  await expect(p.locator('[data-uart-status="connected"]')).toContainText("921600-8N1");
  let m = (await mock(page)) as Uart;
  expect(m.uartStarts?.[0]).toMatchObject({ port: "/dev/cu.usbserial-110", baud: 921600, encoding: "utf8" });
  expect(m.uartStarts?.[0]).not.toHaveProperty("sendHex");
  // 采集中设置锁住
  await expect(p.getByLabel("波特率", { exact: true })).toBeDisabled();
  await expect(p.locator("[data-uart-screen]")).toContainText("开始采集 /dev/cu.usbserial-110");

  // 设备发来数据、关键字命中
  await feed("[2026-12-22 10:15:01.123] boot ok\n");
  await feed("[2026-12-22 10:15:01.456] ERR reset\n", { level: "hit", text: "命中 [err]：ERR reset", beep: true });
  await expect(p.locator("[data-uart-screen]")).toContainText("ERR reset");
  await expect(p.locator("[data-uart-events-tab]")).toContainText("命中 1");

  // 暂停显示：屏幕不动，继续后补上
  await p.getByRole("button", { name: "暂停显示" }).click();
  await feed("while paused\n");
  await page.waitForTimeout(300);
  await expect(p.locator("[data-uart-screen]")).not.toContainText("while paused");
  await expect(p.locator("[data-uart-paused]")).toBeVisible();
  await p.getByRole("button", { name: "继续显示" }).click();
  await expect(p.locator("[data-uart-screen]")).toContainText("while paused");

  // 标记（回车）、发送（转义 + 结尾符）
  await p.getByLabel("标记内容").fill("开始测试 A");
  await p.getByLabel("标记内容").press("Enter");
  await expect(p.getByLabel("标记内容")).toHaveValue("");
  await p.getByLabel("发送内容").fill("AT\\r");
  await p.getByLabel("转义").check();
  await p.getByLabel("发送内容").press("Enter");
  m = (await mock(page)) as Uart;
  expect(m.uartMarks).toEqual(["开始测试 A"]);
  expect(m.uartSent?.[0]).toEqual({ text: "AT\\r", hex: false, eol: "crlf", escape: true });
  // HEX 写错了：后端的话显示出来
  await p.getByRole("group", { name: "发送" }).locator("select").first().selectOption("hex");
  await p.getByLabel("发送内容").fill("zz");
  await p.getByRole("button", { name: "发送", exact: true }).click();
  await expect(p.locator("[data-uart-send-error]")).toContainText("HEX 格式不对");

  // 断开：事件里有，状态栏变成等待
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { uartDrop: () => void } }).__QIMEN_MOCK__.uartDrop());
  await expect(p.locator('[data-uart-status="waiting"]')).toContainText("正在自动重连");
  await p.locator("[data-uart-events-tab]").click();
  await expect(p.locator('[data-uart-event="hit"]')).toContainText("ERR reset");
  await expect(p.locator('[data-uart-event="alert"]')).toContainText("自动重连中");
  await expect(p.locator("[data-uart-events]")).toContainText("标记: 开始测试 A");

  // 打开目录
  await p.getByRole("button", { name: "打开目录" }).click();
  await expect.poll(async () => ((await mock(page)) as Uart).revealed).toContain("_part001.log");

  // 切到「连接」再回来：采集还在、屏幕内容从后端取回
  await backToConn(page);
  await openFlash(page);
  await expect(p.locator('[data-uart-status="waiting"]')).toBeVisible();
  await p.getByRole("button", { name: "数据日志" }).click();
  await expect(p.locator("[data-uart-screen]")).toContainText("boot ok");

  // 停止要确认；取消什么都不做
  await p.getByRole("button", { name: "停止采集" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "取消" }).click();
  await expect(p.locator('[data-uart-status="waiting"]')).toBeVisible();
  await p.getByRole("button", { name: "停止采集" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "停止" }).click();
  await expect(p.locator('[data-uart-status="stopped"]')).toBeVisible();
  await expect(p.getByLabel("波特率", { exact: true })).toBeEnabled();
  // 设置记住了
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem("qimen.uartlog") ?? "{}").baud)).toBe(921600);
});

test("串口日志：没插设备时不乱选，插上自动选中，点开列表能选串口和波特率", async ({ page }) => {
  // 一开始没有串口：不能自动填上什么（原来没插设备时会把蓝牙口填进去、插上设备也不换）
  // 旧版本自动选上并存下来的蓝牙口：不算「选着的口还在」
  await page.evaluate(() => localStorage.setItem("qimen.uartlog", JSON.stringify({ port: "/dev/cu.Bluetooth-Incoming-Port" })));
  await page.reload();
  // 刷新会把 mock 重置回默认（有一个 CP2102），要在进烧录页之前改掉
  await setMock(page, { flashPorts: [] });
  await openFlash(page);
  await nav(page, "串口日志");
  const p = page.locator('[data-flash-page="uartlog"]');
  const port = p.getByLabel("串口", { exact: true });
  await expect(p.locator("[data-uart-port-hint]")).toContainText("没有找到串口");
  // 插上：不点刷新，自己出现并选中第一个 USB 串口
  await setMock(page, {
    flashPorts: [
      { path: "/dev/cu.usbserial-110", label: "CP210x · CP2102（10C4:EA60）", vid: 0x10c4, pid: 0xea60 },
      { path: "/dev/cu.usbmodem1101", label: "ESP USB · USB JTAG/serial debug unit（303A:1001）", vid: 0x303a, pid: 0x1001 },
    ],
  });
  await expect(port).toHaveValue("/dev/cu.usbserial-110", { timeout: 8000 });
  await expect(p.locator("[data-uart-port-hint]")).toContainText("CP2102");
  // 点开列表：两个口都看得见（带名字和路径），选另一个
  await p.locator("[data-uart-port-pick]").click();
  const menu = page.locator("[data-uart-port-menu]");
  await expect(menu).toContainText("CP210x · CP2102（10C4:EA60）");
  await expect(menu).toContainText("/dev/cu.usbmodem1101");
  await menu.getByRole("menuitem", { name: /usbmodem1101/ }).click();
  await expect(port).toHaveValue("/dev/cu.usbmodem1101");
  await expect(p.locator("[data-uart-port-hint]")).toContainText("ESP USB");
  // 拔掉：说清现在没插着；插上另一个 USB 口时自动换过去
  await setMock(page, { flashPorts: [] });
  await expect(p.locator("[data-uart-port-hint]")).toContainText("现在没插着", { timeout: 8000 });
  await expect(port).toHaveValue("/dev/cu.usbmodem1101");
  await setMock(page, { flashPorts: [{ path: "/dev/cu.usbserial-210", label: "CH340/CH343（1A86:7523）", vid: 0x1a86, pid: 0x7523 }] });
  await expect(port).toHaveValue("/dev/cu.usbserial-210", { timeout: 8000 });
  // 波特率：点开常用值列表选一个
  const baud = p.getByLabel("波特率", { exact: true });
  await baud.fill("115200");
  await p.locator("[data-uart-baud-pick]").click();
  await page.locator("[data-uart-baud-menu]").getByRole("menuitem", { name: "921600" }).click();
  await expect(baud).toHaveValue("921600");
});
