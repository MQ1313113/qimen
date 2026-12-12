import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type MockDb = {
  transfers: { direction: string; local: string; remote: string }[];
  fs: Record<string, { name: string; mode: number }[]>;
  detectCwd?: string | null;
};
const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__);

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
  await page.getByPlaceholder("快速连接：user@host:port").fill("files.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "显示文件面板（SFTP）" }).click();
});

const list = (page: Page) => page.getByRole("listbox", { name: "远程文件" });

test("进入主目录、浏览、隐藏文件、上一级、路径栏", async ({ page }) => {
  const box = list(page);
  await expect(page.getByPlaceholder("/path")).toHaveValue("/home/u");
  // 目录在前，中文名正常，隐藏文件默认不显示
  await expect(box.getByRole("option")).toHaveCount(4);
  await expect(box.getByRole("option").first()).toContainText("app");
  await expect(box.getByText("报表.xlsx")).toBeVisible();
  await expect(box.getByText("1.0 MB")).toBeVisible();
  await expect(box.getByText(".bashrc")).toBeHidden();
  await page.screenshot({ path: "e2e/shots/10-sftp.png" });

  await box.click({ button: "right", position: { x: 150, y: 200 } });
  await page.getByRole("menuitemcheckbox", { name: "显示隐藏文件" }).click();
  await expect(box.getByText(".bashrc")).toBeVisible();

  await box.getByText("app").dblclick();
  await expect(page.getByPlaceholder("/path")).toHaveValue("/home/u/app");
  await expect(box.getByText("server.py")).toBeVisible();
  await page.getByRole("button", { name: "上一级" }).click();
  await expect(page.getByPlaceholder("/path")).toHaveValue("/home/u");

  // 符号链接到目录：双击进入（路径栏显示解析后的目标）
  await box.getByText("link-logs").dblclick();
  await expect(page.getByPlaceholder("/path")).toHaveValue("/var/log");
  await expect(box.getByText("syslog")).toBeVisible();

  await page.getByPlaceholder("/path").fill("/etc");
  await page.getByPlaceholder("/path").press("Enter");
  await expect(box.getByText("hosts")).toBeVisible();
  await page.getByPlaceholder("/path").fill("/nope");
  await page.getByPlaceholder("/path").press("Enter");
  await expect(page.getByText("文件或目录不存在")).toBeVisible();
});

test("新建文件夹、重命名、权限、删除（含确认）", async ({ page }) => {
  const box = list(page);
  await page.getByRole("button", { name: "新建文件夹" }).click();
  await page.getByRole("dialog").getByRole("textbox").fill("deploy");
  await page.getByRole("button", { name: "确定" }).click();
  await expect(box.getByText("deploy")).toBeVisible();

  await box.getByText("notes.txt").click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  await page.getByRole("dialog").getByRole("textbox").fill("todo.txt");
  await page.getByRole("button", { name: "确定" }).click();
  await expect(box.getByText("todo.txt")).toBeVisible();

  await box.getByText("todo.txt").click({ button: "right" });
  await page.getByRole("menuitem", { name: "权限…" }).click();
  const dlg = page.getByRole("dialog", { name: /权限/ });
  await expect(dlg.getByText("rw-r--r--")).toBeVisible();
  await dlg.getByLabel("所有者执行").check();
  await expect(dlg.getByText("rwxr--r--")).toBeVisible();
  await dlg.getByRole("button", { name: "应用" }).click();
  await expect(dlg).toBeHidden();
  const fs = (await mock(page)).fs;
  expect(fs["/home/u"].find((e) => e.name === "todo.txt")?.mode).toBe(0o744);

  await box.getByText("todo.txt").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除" }).click();
  await expect(page.getByRole("dialog", { name: "删除" })).toContainText("无法恢复");
  await page.getByRole("dialog", { name: "删除" }).getByRole("button", { name: "删除" }).click();
  await expect(box.getByText("todo.txt")).toBeHidden();
});

test("下载显示进度并完成；上传后刷新列表；取消传输", async ({ page }) => {
  const box = list(page);
  await box.getByText("报表.xlsx").click({ button: "right" });
  await page.getByRole("menuitem", { name: "下载" }).click();
  const queue = page.getByLabel("传输队列");
  await expect(queue).toContainText("报表.xlsx");
  await expect(queue).toContainText("完成");
  const t = (await mock(page)).transfers;
  expect(t[0]).toMatchObject({ direction: "download", remote: "/home/u/报表.xlsx", local: "/Users/test/Downloads/报表.xlsx" });

  // 上传：通过模拟的文件选择框
  await page.getByRole("button", { name: /上传文件…/ }).click();
  await expect(box.getByText("id_ed25519")).toBeVisible();
  await page.screenshot({ path: "e2e/shots/11-sftp-transfer.png" });

  // 取消
  await box.getByText("报表.xlsx").click({ button: "right" });
  await page.getByRole("menuitem", { name: "下载" }).click();
  await queue.getByTitle("取消").first().click();
  await expect(queue).toContainText("已取消");
});

test("同步到终端目录：成功切换；不支持时给出提示", async ({ page }) => {
  await page.evaluate(() => ((window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__.detectCwd = "/var/log"));
  await page.getByRole("button", { name: /同步到终端当前目录/ }).click();
  await expect(page.getByPlaceholder("/path")).toHaveValue("/var/log");
  await page.evaluate(() => ((window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__.detectCwd = null));
  await page.getByRole("button", { name: /同步到终端当前目录/ }).click();
  await expect(page.getByText(/无法获取终端目录/)).toBeVisible();
});

test("SFTP 拖入系统文件：拖到面板上传到当前目录，拖到文件夹行上传进该文件夹", async ({ page }) => {
  // 连接与打开面板由 beforeEach 完成，这里不重复注册 mock（重复注册会让会话状态错乱）
  const box = page.getByRole("listbox", { name: "远程文件" });
  await expect(box.getByRole("option").first()).toBeVisible();

  // mock 的 onDragDropEvent 把事件派发给注册的监听器（含 wry 逻辑坐标 / 物理像素两种情形）
  const fire = async (type: "enter" | "over" | "drop" | "leave", x: number, y: number, paths: string[] = []) =>
    page.evaluate(
      ({ type, x, y, paths }) => {
        // 直接按 wry 的载荷形状调用：enter / over 带 paths 和 position，leave 不带
        const w = window as unknown as { __QIMEN_DRAG__?: (e: unknown) => void };
        w.__QIMEN_DRAG__?.(type === "leave" ? { type } : { type, position: { x, y }, paths });
      },
      { type, x, y, paths },
    );

  const panel = (await box.boundingBox())!;
  const dpr = await page.evaluate(() => window.devicePixelRatio || 1);
  // 逻辑坐标（macOS）：拖进面板 → 显示「松开即上传到 /home/u」
  await fire("enter", panel.x + 40, panel.y + 60);
  await expect(page.getByText("松开即上传到 /home/u")).toBeVisible();
  await fire("drop", panel.x + 40, panel.y + 60, ["/Users/test/a.txt"]);
  await expect(page.getByText("松开即上传到 /home/u")).toHaveCount(0);
  // 物理像素坐标（Windows）：乘回 dpr 也应命中
  await fire("enter", (panel.x + 40) * dpr, (panel.y + 60) * dpr);
  await expect(page.getByText("松开即上传到 /home/u")).toBeVisible();
  // 拖到 app 文件夹行 → 上传进 /home/u/app
  const appRow = box.getByRole("option", { name: /app/ });
  const rb = (await appRow.boundingBox())!;
  await fire("over", rb.x + 60, rb.y + rb.height / 2);
  await expect(page.getByText("松开即上传到 /home/u/app")).toBeVisible();
  await fire("drop", rb.x + 60, rb.y + rb.height / 2, ["/Users/test/b.txt"]);
  // 面板外松开：不上传、不报错
  await fire("enter", 2, 2);
  await expect(page.getByText(/松开即上传到/)).toHaveCount(0);
  await fire("leave", 0, 0);
  const m = await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: { transfers: { direction: string; remote: string }[] } }).__QIMEN_MOCK__);
  expect(m.transfers.filter((t) => t.direction === "upload").map((t) => t.remote)).toEqual(["/home/u/a.txt", "/home/u/app/b.txt"]);
});

test("目标已存在时默认是「覆盖」不是「续传」；选过的会记住；被跳过的文件不显示成「完成」", async ({ page }) => {
  const sel = page.getByLabel("已存在时");
  // 续传只比文件大小：把改过的文件再传一次，会被跳过或者接坏，所以不能是默认
  await expect(sel).toHaveValue("overwrite");
  await expect(sel.locator("option")).toHaveText(["覆盖", "续传（只比文件大小）", "跳过", "自动改名"]);
  await page.getByRole("button", { name: /上传文件…/ }).click();
  const queue = page.getByLabel("传输队列");
  await expect(queue).toContainText("完成");
  await expect(queue.locator("[data-transfer-skipped]")).toHaveCount(0);
  expect((await mock(page)).transfers.at(-1)).toMatchObject({ direction: "upload", onExists: "overwrite" });

  // 改成续传：记住这个选择
  await sel.selectOption("resume");
  expect(await page.evaluate(() => localStorage.getItem("qimen.sftp.onExists"))).toBe("resume");
  // 服务器上已经有同名的文件，按设置跳过了：要说清楚「没有传」，不能和真的传完了显示成一个样
  await page.evaluate(() => ((window as unknown as { __QIMEN_MOCK__: { sftpSkip?: boolean } }).__QIMEN_MOCK__.sftpSkip = true));
  await page.getByRole("button", { name: /上传文件…/ }).click();
  await expect(queue.locator("[data-transfer-skipped]").first()).toHaveText("没有传：目标已存在");
  expect((await mock(page)).transfers.at(-1)).toMatchObject({ onExists: "resume" });
});

test("重命名、改权限、删除没做成时，原因就显示在对话框里；改名不会顶掉已有的文件；一次删几项，有一项删不掉不耽误别的", async ({ page }) => {
  type Fs = { sftpDeny?: string[]; fs: Record<string, { name: string; mode: number }[]> };
  const box = list(page);
  await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__;
    db.sftpDeny = ["notes.txt"];
    // app 目录带 setgid 位
    db.fs["/home/u"].find((e) => e.name === "app")!.mode = 0o2755;
  });
  await page.getByRole("button", { name: "刷新" }).click();

  // 改名成已有的名字：不改，说明原因（原来会把那个文件悄悄顶掉）；填的名字还在
  await box.getByText("报表.xlsx").click({ button: "right" });
  await page.getByRole("menuitem", { name: "重命名…" }).click();
  const rename = page.getByRole("dialog", { name: "重命名" });
  await rename.getByRole("textbox").fill("notes.txt");
  await rename.getByRole("button", { name: "确定" }).click();
  await expect(rename.getByRole("alert")).toContainText("已经有一个叫「notes.txt」的了");
  await expect(rename.getByRole("textbox")).toHaveValue("notes.txt");
  // 点对话框外面不会把它关掉（原来手滑点到旁边，填的东西就没了）
  await page.mouse.click(6, 6);
  await expect(rename).toBeVisible();
  await rename.getByRole("button", { name: "取消" }).click();
  await expect(rename).toBeHidden();
  await expect(box.getByText("报表.xlsx")).toBeVisible();
  // 取消之后，文件列表里不留着那句报错
  await expect(box.getByText("已经有一个叫")).toHaveCount(0);

  // 服务器不让改权限：原因在对话框里
  await box.getByText("notes.txt", { exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "权限…" }).click();
  const chmod = page.getByRole("dialog", { name: /权限/ });
  await chmod.getByLabel("所有者执行").check();
  await chmod.getByRole("button", { name: "应用" }).click();
  await expect(chmod.getByRole("alert")).toContainText("没有权限");
  // 八进制没填满三位时不能点「应用」
  await chmod.getByRole("textbox").fill("75");
  await expect(chmod.getByRole("button", { name: "应用" })).toBeDisabled();
  await chmod.getByRole("button", { name: "取消" }).click();
  // 带特殊权限位的目录：改普通权限时特殊位留着（原来会被去掉）
  await box.getByText("app", { exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: "权限…" }).click();
  await expect(chmod.locator("[data-special-bits]")).toContainText("2000");
  await chmod.getByLabel("其他写").check();
  await chmod.getByRole("button", { name: "应用" }).click();
  await expect(chmod).toBeHidden();
  expect((await mock(page)).fs["/home/u"].find((e) => e.name === "app")?.mode).toBe(0o2757);

  // 选两项一起删：排在前面的 报表.xlsx 删不掉，后面的 notes.txt 照样删掉，列表刷新；对话框里只剩没删掉的那一项和原因
  // （原来遇到第一个失败就停下：后面的根本没删，列表也不刷新）
  await page.evaluate(() => {
    (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__.sftpDeny = ["报表.xlsx"];
  });
  await box.getByText("notes.txt", { exact: true }).click();
  await box.getByText("报表.xlsx").click({ modifiers: ["ControlOrMeta"] });
  await box.getByText("报表.xlsx").click({ button: "right" });
  await page.getByRole("menuitem", { name: "删除" }).click();
  const del = page.getByRole("dialog", { name: "删除" });
  await expect(del).toContainText("确定删除以下 2 项吗");
  // 列表里 报表.xlsx 排在 notes.txt 前面（按拼音排）
  await expect(del.getByRole("listitem")).toHaveText(["报表.xlsx", "notes.txt"]);
  await del.getByRole("button", { name: "删除" }).click();
  await expect(del.getByRole("alert")).toContainText("1 项已删除，1 项没删掉");
  await expect(del.getByRole("alert")).toContainText("报表.xlsx：没有权限");
  await expect(del).toContainText("确定删除以下 1 项吗");
  await del.getByRole("button", { name: "取消" }).click();
  await expect(box.getByText("notes.txt", { exact: true })).toBeHidden();
  await expect(box.getByText("报表.xlsx")).toBeVisible();
});
