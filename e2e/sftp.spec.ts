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
  // 报错固定在列表上方（原来是列表里的第一行，往下翻着的时候看不到），可以收掉
  const strip = page.locator("[data-sftp-error]");
  await expect(strip).toContainText("无法获取终端目录");
  await strip.getByRole("button", { name: "知道了" }).click();
  await expect(strip).toHaveCount(0);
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

test("目标已存在时默认是「自动改名」，没有「覆盖」这一项；以前存过「覆盖」的也变成自动改名；选过的会记住；被跳过的文件不显示成「完成」", async ({ page }) => {
  const sel = page.getByLabel("已存在时");
  // 覆盖会把服务器上的原文件换掉（用户：「这个动作很危险」）：默认自动改名，并且不给覆盖这个选项
  await expect(sel).toHaveValue("rename");
  await expect(sel.locator("option")).toHaveText(["自动改名", "跳过", "续传（只比文件大小）"]);
  await page.getByRole("button", { name: /上传文件…/ }).click();
  const queue = page.getByLabel("传输队列");
  await expect(queue).toContainText("完成");
  await expect(queue.locator("[data-transfer-skipped]")).toHaveCount(0);
  expect((await mock(page)).transfers.at(-1)).toMatchObject({ direction: "upload", onExists: "rename" });
  expect((await mock(page)).transfers.some((x) => x.onExists === "overwrite")).toBe(false);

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

test("文件列表：刷新、传完文件之后不跳回顶部、不清掉选中的；慢的那次读目录晚回来不会把人拉回去；面板收起再打开、断线重连之后还在原来的目录", async ({ page }) => {
  type Fs = { addFiles: (dir: string, names: string[]) => void; sftpSlow?: Record<string, number>; dropLatest: () => void };
  const box = list(page);
  const pathBar = page.getByPlaceholder("/path");
  await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__;
    db.addFiles(
      "/home/u/app",
      Array.from({ length: 80 }, (_, i) => `file-${String(i).padStart(2, "0")}.log`),
    );
  });
  await box.getByText("app", { exact: true }).dblclick();
  await expect(pathBar).toHaveValue("/home/u/app");
  await expect(box.getByRole("option")).toHaveCount(81);

  // 往下翻、选中一行，再点刷新：还停在那儿、还选着（原来每次都跳回第一行、清空选中——批量上传时列表在手底下一直跳）
  await box.getByText("file-60.log").click();
  await box.evaluate((el) => (el.scrollTop = 900));
  await page.getByRole("button", { name: "刷新" }).click();
  await expect(box.getByRole("option")).toHaveCount(81);
  await page.waitForTimeout(150);
  expect(await box.evaluate((el) => el.scrollTop)).toBe(900);
  await expect(box.getByRole("option", { selected: true })).toHaveText(/file-60\.log/);
  // 传完一个文件也会刷新这个目录：同样不跳
  await page.getByRole("button", { name: /上传文件…/ }).click();
  await expect(box.getByText("id_ed25519")).toBeAttached();
  // （新传上来的 b.txt 排在前面，多出一行：浏览器会把滚动位置顺着挪一行，看到的内容不动）
  expect(await box.evaluate((el) => el.scrollTop)).toBeGreaterThanOrEqual(900);
  await expect(box.getByRole("option", { selected: true })).toHaveText(/file-60\.log/);
  // 换了目录才回到顶上
  await pathBar.fill("/var/log");
  await pathBar.press("Enter");
  await expect(box.getByText("syslog")).toBeVisible();
  expect(await box.evaluate((el) => el.scrollTop)).toBe(0);

  // 读 /etc 很慢；没等它回来又去了 /var：最后停在 /var（原来慢的那次晚回来，会把人拉回 /etc）
  await page.evaluate(() => void ((window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__.sftpSlow = { "/etc": 500 }));
  await pathBar.fill("/etc");
  await pathBar.press("Enter");
  await pathBar.fill("/var");
  await pathBar.press("Enter");
  await expect(box.getByText("log", { exact: true })).toBeVisible();
  await page.waitForTimeout(700);
  await expect(pathBar).toHaveValue("/var");
  await expect(box.getByText("hosts")).toHaveCount(0);

  // 面板收起再打开：还在 /var（原来每次都回主目录）
  await page.getByRole("button", { name: "隐藏文件面板" }).click();
  await expect(box).toHaveCount(0);
  await page.getByRole("button", { name: "显示文件面板（SFTP）" }).click();
  await expect(pathBar).toHaveValue("/var");
  // 断线重连之后也还在 /var
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__.dropLatest());
  await expect(page.getByText("未连接", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "重新连接" }).click();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();
  await expect(pathBar).toHaveValue("/var");
  await expect(box.getByText("log", { exact: true })).toBeVisible();
});

test("文件面板的「更多」：显示隐藏文件、上传文件夹、收起的列能再打开、按时间和大小排序（点表头也行）；只有隐藏文件的目录不说是空目录；没传成的可以重试", async ({ page }) => {
  type Fs = { addFiles: (dir: string, names: string[], extra?: Record<string, unknown>) => void; fs: Record<string, { name: string; mtime: number; size: number }[]>; transfers: { direction: string; local: string; remote: string; onExists: string }[]; dropLatest: () => void };
  const box = list(page);
  const names = () => box.getByRole("option").evaluateAll((els) => els.map((e) => e.querySelector(".selectable")?.textContent));
  // 有一个隐藏文件没显示：底下说一声
  await expect(page.locator("[data-sftp-count]")).toHaveText("4 项（另有 1 个隐藏的）");
  // 「更多」里打开隐藏文件（原来只在列表空白处的右键菜单里，文件多得占满面板时没有空白处可点）
  await page.getByRole("button", { name: "更多", exact: true }).click();
  await page.getByRole("menuitemcheckbox", { name: "显示隐藏文件" }).click();
  await expect(box.getByText(".bashrc")).toBeVisible();
  await expect(page.locator("[data-sftp-count]")).toHaveText("5 项");
  await page.getByRole("button", { name: "更多", exact: true }).click();
  await page.getByRole("menuitemcheckbox", { name: "显示隐藏文件" }).click();
  await expect(box.getByText(".bashrc")).toHaveCount(0);

  // 只有隐藏文件的目录：不说「空目录」，说有几个隐藏的，给个按钮直接显示
  await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__;
    db.fs["/var/log"] = [];
    db.addFiles("/var/log", [".a", ".b"]);
  });
  await page.getByPlaceholder("/path").fill("/var/log");
  await page.getByPlaceholder("/path").press("Enter");
  await expect(page.locator("[data-sftp-empty]")).toContainText("这里只有隐藏文件（2 个）");
  await page.locator("[data-sftp-empty]").getByRole("button", { name: "显示隐藏文件" }).click();
  await expect(box.getByText(".a", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "更多", exact: true }).click();
  await page.getByRole("menuitemcheckbox", { name: "显示隐藏文件" }).click();

  // 排序：三个文件，时间和大小的次序和名字的次序都不一样
  await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__;
    db.fs["/etc"] = [];
    db.addFiles("/etc", ["a.conf"], { mtime: 2000, size: 30 });
    db.addFiles("/etc", ["b.conf"], { mtime: 3000, size: 10 });
    db.addFiles("/etc", ["c.conf"], { mtime: 1000, size: 20 });
  });
  await page.getByPlaceholder("/path").fill("/etc");
  await page.getByPlaceholder("/path").press("Enter");
  await expect.poll(names).toEqual(["a.conf", "b.conf", "c.conf"]);
  // 点「修改时间」：新的在前；再点一次反过来
  await page.getByRole("button", { name: "按修改时间排序" }).click();
  await expect.poll(names).toEqual(["b.conf", "a.conf", "c.conf"]);
  await expect(page.getByRole("button", { name: "按修改时间排序" })).toHaveAttribute("data-sorted", "desc");
  await page.getByRole("button", { name: "按修改时间排序" }).click();
  await expect.poll(names).toEqual(["c.conf", "a.conf", "b.conf"]);
  // 「更多」里按大小：大的在前
  await page.getByRole("button", { name: "更多", exact: true }).click();
  await page.getByRole("menuitem", { name: "按大小" }).click();
  await expect.poll(names).toEqual(["a.conf", "c.conf", "b.conf"]);
  await page.getByRole("button", { name: "按名称排序" }).click();
  await expect.poll(names).toEqual(["a.conf", "b.conf", "c.conf"]);

  // 收起来的列（拖到最窄就收起、表头也没了）能从「更多」里再打开
  const sizeHead = page.getByRole("separator", { name: "调整「大小」列宽" });
  await expect(sizeHead).toHaveCount(1);
  await page.getByRole("button", { name: "更多", exact: true }).click();
  await page.getByRole("menuitemcheckbox", { name: "大小" }).click();
  await expect(sizeHead).toHaveCount(0);
  await page.getByRole("button", { name: "更多", exact: true }).click();
  await expect(page.getByRole("menuitemcheckbox", { name: "大小" })).toHaveAttribute("aria-checked", "false");
  await page.getByRole("menuitemcheckbox", { name: "大小" }).click();
  await expect(sizeHead).toHaveCount(1);

  // 没传成的（这里是取消的）可以重试：设置和上次一样；断线重连之后那一条还在（原来重连后就看不到了）
  await page.getByPlaceholder("/path").fill("/home/u");
  await page.getByPlaceholder("/path").press("Enter");
  await box.getByText("报表.xlsx").click({ button: "right" });
  await page.getByRole("menuitem", { name: "下载" }).click();
  const queue = page.getByLabel("传输队列");
  await queue.getByTitle("取消").first().click();
  await expect(queue).toContainText("已取消");
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__.dropLatest());
  await expect(page.getByText("未连接", { exact: true })).toBeVisible();
  // 没连着的时候不给重试
  await expect(queue.getByRole("button", { name: "重试 报表.xlsx" })).toHaveCount(0);
  await page.getByRole("button", { name: "重新连接" }).click();
  await expect(page.getByText("已连接", { exact: true })).toBeVisible();
  await expect(queue).toContainText("已取消");
  const before = (await mock(page)).transfers.length;
  await queue.getByRole("button", { name: "重试 报表.xlsx" }).click();
  await expect(queue).toContainText("完成");
  await expect(queue).not.toContainText("已取消");
  const t = (await mock(page)).transfers as unknown as Fs["transfers"];
  expect(t).toHaveLength(before + 1);
  expect(t.at(-1)).toMatchObject({ direction: t[before - 1].direction, local: t[before - 1].local, remote: t[before - 1].remote, onExists: t[before - 1].onExists });

  // 上传文件夹也在「更多」里
  await page.getByRole("button", { name: "更多", exact: true }).click();
  await page.getByRole("menuitem", { name: "上传文件夹…" }).click();
  await expect.poll(async () => (await mock(page)).transfers.at(-1)?.direction).toBe("upload");
});

test("文件列表能用键盘操作：↑ ↓ 走行、Shift 连选、回车进文件夹、退格回上一级（落在刚出来的文件夹上）、打字找文件、F2 改名、Delete 删除、全选；终端不把焦点抢回去", async ({ page }) => {
  type Fs = { addFiles: (dir: string, names: string[]) => void };
  const box = list(page);
  const pathBar = page.getByPlaceholder("/path");
  const rows = box.getByRole("option");
  const count = page.locator("[data-sftp-count]");
  const selected = () => box.locator('[role="option"][aria-selected="true"]').evaluateAll((els) => els.map((e) => e.querySelector("span.selectable")?.textContent));
  // 目录在前：app、link-logs、报表.xlsx、notes.txt
  await expect(rows).toHaveCount(4);
  // 点一行：列表拿到键盘（原来这个列表只能拿鼠标点，点完键盘哪儿都不在）
  await rows.nth(0).click();
  await expect(box).toBeFocused();
  // 「把键盘还给终端」的那些动作不把它抢走
  await page.evaluate(() => window.dispatchEvent(new Event("qimen:focus-terminal")));
  await page.waitForTimeout(150);
  await expect(box).toBeFocused();

  // ↓ ↓：走到第三行，只选它
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  expect(await selected()).toEqual(["报表.xlsx"]);
  await expect(rows.nth(2)).toHaveAttribute("data-cursor", "true");
  // 按着 Shift：从起点连着选
  await page.keyboard.press("Shift+ArrowDown");
  expect(await selected()).toEqual(["报表.xlsx", "notes.txt"]);
  await expect(count).toContainText("已选 2 项");
  await page.keyboard.press("Shift+ArrowUp");
  await page.keyboard.press("Shift+ArrowUp");
  expect(await selected()).toEqual(["link-logs", "报表.xlsx"]);
  await page.keyboard.press("End");
  expect(await selected()).toEqual(["notes.txt"]);
  await page.keyboard.press("Home");
  expect(await selected()).toEqual(["app"]);

  // 回车 = 双击：进文件夹；退格：回上一级，落在刚出来的那个文件夹上（接着按 ↓ ↑ 从它那里走）
  await page.keyboard.press("Enter");
  await expect(pathBar).toHaveValue("/home/u/app");
  await expect(box).toBeFocused();
  await page.keyboard.press("ArrowDown");
  expect(await selected()).toEqual(["server.py"]);
  await page.keyboard.press("Backspace");
  await expect(pathBar).toHaveValue("/home/u");
  await expect.poll(selected).toEqual(["app"]);
  await expect(rows.nth(0)).toHaveAttribute("data-cursor", "true");

  // 直接打字：跳到名字以这几个字开头的那一项
  await page.keyboard.type("no");
  expect(await selected()).toEqual(["notes.txt"]);
  // 同一个字连着按：在以它开头的几项之间轮着走
  await page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: Fs }).__QIMEN_MOCK__.addFiles("/home/u", ["n2.txt"]));
  await page.keyboard.press("F5");
  await expect(rows).toHaveCount(5);
  await page.waitForTimeout(800);
  await page.keyboard.press("n");
  expect(await selected()).toEqual(["n2.txt"]);
  await page.keyboard.press("n");
  expect(await selected()).toEqual(["notes.txt"]);
  await page.keyboard.press("n");
  expect(await selected()).toEqual(["n2.txt"]);

  // F2：改名（改的是光标所在的那一项）；取消之后键盘还在列表里
  await page.keyboard.press("End");
  await page.keyboard.press("F2");
  const rename = page.getByRole("dialog", { name: "重命名" });
  await expect(rename.getByRole("textbox")).toHaveValue("notes.txt");
  await rename.getByRole("button", { name: "取消" }).click();
  await expect(box).toBeFocused();
  // Delete：删选中的那几项（先问）
  await page.keyboard.press("Shift+ArrowUp");
  await page.keyboard.press("Delete");
  const del = page.getByRole("dialog", { name: "删除" });
  await expect(del).toContainText("确定删除以下 2 项");
  await expect(del).toContainText("n2.txt");
  await del.getByRole("button", { name: "取消" }).click();
  await expect(box).toBeFocused();
  // ⌘⌫ 也是删除，不是「回上一级」
  await page.keyboard.press("Meta+Backspace");
  await expect(del).toContainText("确定删除以下 2 项");
  await del.getByRole("button", { name: "取消" }).click();
  await expect(box).toBeFocused();
  await expect(pathBar).toHaveValue("/home/u");

  // ⌘A 全选；Esc 不选了；⌘↑ 回上一级
  await page.keyboard.press("Meta+a");
  await expect(count).toContainText("已选 5 项");
  await page.keyboard.press("Escape");
  await expect(count).toHaveText(/^5 项/);
  await page.keyboard.press("Meta+ArrowUp");
  await expect(pathBar).toHaveValue("/home");
  // 「更多」里写着有哪些键
  await page.getByRole("button", { name: "更多" }).click();
  await expect(page.locator("[data-sftp-keys]")).toContainText("直接打字找文件");
});

test("下载到文件夹：服务器给的名字里带路径分隔符 / 是 .. 的不下载（照着它保存会写到选的文件夹外面去），别的照常下", async ({ page }) => {
  // 被人动过手脚的服务器可以在目录列表里给出这样的名字。真的后端列目录时已经把它们滤掉了；这里是界面这一层自己的把关
  await page.evaluate(() => {
    const db = (window as unknown as { __QIMEN_MOCK__: MockDb }).__QIMEN_MOCK__;
    const like = db.fs["/home/u"].find((e) => e.name === "notes.txt")!;
    db.fs["/home/u"].push({ ...like, name: "x/../../.ssh/authorized_keys" });
  });
  await page.getByTitle("刷新").click();
  const box = list(page);
  await expect(box.getByText("x/../../.ssh/authorized_keys")).toBeVisible();
  // 全选（⌘A）之后下载到文件夹
  await box.getByText("notes.txt").click();
  await page.keyboard.press("Meta+a");
  await box.getByText("notes.txt").click({ button: "right" });
  await page.getByRole("menuitem", { name: /^下载/ }).click();
  const queue = page.getByLabel("传输队列");
  await expect(queue).toContainText("notes.txt");
  await expect(page.locator("[data-sftp-error]")).toContainText("没有下载 「x/../../.ssh/authorized_keys」");
  await expect(page.locator("[data-sftp-error]")).toContainText("会写到你选的文件夹外面去");
  // 另外四项（一个一个传）都发出去了
  await expect.poll(async () => (await mock(page)).transfers.length, { timeout: 15000 }).toBe(4);
  const t = (await mock(page)).transfers;
  // 正常的名字都落在选的文件夹里；那个名字一条都没有发出去（照它拼出来是 /Users/.ssh/authorized_keys）
  const picked = "/Users/test/Downloads/";
  for (const x of t) {
    expect(x.local.startsWith(picked)).toBe(true);
    expect(x.local.slice(picked.length)).not.toContain("/");
  }
  expect(t.some((x) => x.remote.includes("authorized_keys"))).toBe(false);
});

test("传文件夹：有几个没传成时别的照传，说清是哪几个、为什么；没照原样传的（绕圈的链接…）说一声；可以重试", async ({ page }) => {
  type Done = { filesDone: number; filesFailed?: number; failed?: { name: string; message: string }[]; notes?: string[] };
  const next = (d: Done) => page.evaluate((v) => ((window as unknown as { __QIMEN_MOCK__: { sftpDone?: Done } }).__QIMEN_MOCK__.sftpDone = v), d);
  const queue = page.getByLabel("传输队列");
  const row = queue.getByRole("listitem").first();
  // 「上传文件…」每次只选这一个（默认的模拟一次选两个文件，会多出一行）
  await page.evaluate(() => ((window as unknown as { __QIMEN_MOCK__: { nextOpenPath?: string[] } }).__QIMEN_MOCK__.nextOpenPath = ["/Users/me/site"]));

  // 六个文件里五个没传成（各有各的原因），另有一个链接没跟进去
  const failed = [
    { name: "conf/app.yml", message: "服务器上写不了这个文件：没有权限" },
    { name: "logs/big.log", message: "传到一半服务器不收了，服务器没有说原因（常见的是：磁盘满了，或者超出了配额）" },
    { name: "a.txt", message: "读不了本机的 /Users/me/site/a.txt：没有权限" },
    { name: "b.txt", message: "读不了本机的 /Users/me/site/b.txt：没有权限" },
    { name: "c.txt", message: "读不了本机的 /Users/me/site/c.txt：没有权限" },
  ];
  await next({ filesDone: 1, filesFailed: 5, failed, notes: ["1 个链接指回了上级的文件夹（跟进去会绕圈），没有跟进去：sub/loop"] });
  await page.getByRole("button", { name: /上传文件…/ }).click();
  // 不能显示成「完成」，也不是整个「失败」
  await expect(row.locator("[data-transfer-failed]")).toHaveText("传了 1 个，5 个没传成");
  await expect(row).not.toContainText("完成");
  await expect(row.getByText("失败", { exact: true })).toHaveCount(0);
  // 先列前三个：是谁、为什么
  const details = row.locator("[data-transfer-failures]");
  await expect(details).toContainText("conf/app.yml：服务器上写不了这个文件：没有权限");
  await expect(details).toContainText("logs/big.log：传到一半服务器不收了");
  await expect(details).toContainText("a.txt：读不了本机的");
  await expect(details).not.toContainText("b.txt");
  await details.getByRole("button", { name: "其余 2 个…" }).click();
  await expect(details).toContainText("b.txt：读不了本机的");
  await expect(details).toContainText("c.txt：读不了本机的");
  await details.getByRole("button", { name: "收起" }).click();
  await expect(details).not.toContainText("c.txt");
  await expect(row.locator("[data-transfer-note]")).toHaveText("1 个链接指回了上级的文件夹（跟进去会绕圈），没有跟进去：sub/loop");

  // 重试：再传一遍（这次都传成了），那一行是新的一条
  const before = (await mock(page)).transfers.length;
  await row.getByRole("button", { name: /^重试 / }).click();
  await expect.poll(async () => (await mock(page)).transfers.length).toBe(before + 1);
  await expect(queue.getByRole("listitem").first()).toContainText("完成");
  await expect(queue.getByRole("listitem").first().locator("[data-transfer-failed]")).toHaveCount(0);

  // 一个都没传成
  await next({ filesDone: 0, filesFailed: 2, failed: failed.slice(0, 2) });
  await page.getByRole("button", { name: /上传文件…/ }).click();
  await expect(queue.getByRole("listitem").first().locator("[data-transfer-failed]")).toHaveText("2 个都没传成");
  // 后端只带了一部分的名字过来（个数是照实报的）：展开之后说还有多少没列
  await next({ filesDone: 3, filesFailed: 250, failed: Array.from({ length: 5 }, (_, i) => ({ name: `f${i}.txt`, message: "没有权限" })) });
  await page.getByRole("button", { name: /上传文件…/ }).click();
  const many = queue.getByRole("listitem").first();
  await expect(many.locator("[data-transfer-failed]")).toHaveText("传了 3 个，250 个没传成");
  await many.getByRole("button", { name: "其余 2 个…" }).click();
  await expect(many.locator("[data-transfer-failures]")).toContainText("另外还有 245 个没有列出来");

  // 全都传成的、只是有没照原样传的：照常是「完成」，说明留着
  await next({ filesDone: 4, notes: ["2 个链接指向的东西不存在，跳过了：x、y"] });
  await page.getByRole("button", { name: /上传文件…/ }).click();
  const fine = queue.getByRole("listitem").first();
  await expect(fine).toContainText("完成");
  await expect(fine.locator("[data-transfer-note]")).toHaveText("2 个链接指向的东西不存在，跳过了：x、y");
  await expect(fine.getByRole("button", { name: /^重试 / })).toHaveCount(0);
});

test("以前记住的「已存在：覆盖」不再生效，打开就是「自动改名」，上传也不会带覆盖", async ({ page }) => {
  await page.evaluate(() => localStorage.setItem("qimen.sftp.onExists", "overwrite"));
  await page.reload();
  await page.getByPlaceholder("快速连接：user@host:port").fill("files.local");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "接受并保存" }).click();
  await expect(page.getByText("已连接", { exact: true }).first()).toBeVisible();
  // 刷新前文件面板是开着的：刷新后可能还开着，没开才点
  const sel = page.getByLabel("已存在时");
  if (!(await sel.isVisible())) await page.getByRole("button", { name: "显示文件面板（SFTP）" }).first().click();
  await expect(sel).toHaveValue("rename");
  await page.getByRole("button", { name: /上传文件…/ }).click();
  await expect(page.getByLabel("传输队列")).toContainText("完成");
  expect((await mock(page)).transfers.at(-1)).toMatchObject({ direction: "upload", onExists: "rename" });
});
