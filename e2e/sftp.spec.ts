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
