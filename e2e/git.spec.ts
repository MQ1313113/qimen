// 工具 › Git：仓库列表、更改 / 暂存 / 提交、差异、历史、分支、贮藏、拉取 / 推送。
import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

type GitMock = {
  repos: { id: string; path: string; name: string; pinned: boolean }[];
  syncs: { id: string; action: string; opts: Record<string, unknown> }[];
  commits: { id: string; message: string; amend: boolean }[];
  cancelled: string[];
  ignored: { pattern: string }[];
  inited: string[];
  ops: { op: string; [k: string]: unknown }[];
  data: Record<string, { files: { path: string }[]; identity: { name: string | null; email: string | null }; upstream: string | null; branch: string }>;
};
type M = { git?: GitMock; nextOpenPath?: string; revealed?: string; clipboard?: string; [k: string]: unknown };

const mock = (page: Page) => page.evaluate(() => (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__);
const setMock = (page: Page, patch: Record<string, unknown>) =>
  page.evaluate((p) => Object.assign((window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__, p), patch);
const git = async (page: Page) => (await mock(page)).git!;

test.beforeEach(async ({ page }) => {
  await page.addInitScript({ path: path.join(import.meta.dirname, "mock-ipc.js") });
  await page.goto("/");
});

const sw = (page: Page) => page.locator("[data-workspace-switch]");
async function openGit(page: Page) {
  await sw(page).getByRole("button", { name: "工具", exact: true }).click();
  await sw(page).getByRole("button", { name: "Git", exact: true }).click();
  await expect(page.locator("[data-git-workspace]")).toBeVisible();
}
/** 点左上角的「添加本地仓库」，系统选文件夹的对话框返回 dir */
async function addRepo(page: Page, dir = "/Users/test/code/demo") {
  await setMock(page, { nextOpenPath: dir });
  await page.locator("[data-git-add]").click();
  await expect(page.locator(`[data-git-repo-name="${dir.split("/").pop()}"]`)).toBeVisible();
}

test("Git：从空列表加仓库，看到分支和改动；不是仓库的文件夹问要不要初始化", async ({ page }) => {
  await openGit(page);
  // 一开始什么都没有：左边一句话、右边四个入口
  await expect(page.locator("[data-git-no-repos]")).toBeVisible();
  await expect(page.getByText("还没有 Git 仓库")).toBeVisible();

  await addRepo(page);
  const header = page.locator("[data-git-header]");
  await expect(header).toContainText("demo");
  await expect(page.locator("[data-git-path]")).toHaveText("/Users/test/code/demo");
  await expect(page.locator("[data-git-branch-btn]")).toContainText("main");
  await expect(page.locator("[data-git-ab]")).toContainText("↑1");
  await expect(page.locator("[data-git-changes-count]")).toHaveText("3");
  await expect(page.locator('[data-git-repo-changes]')).toHaveText("3");
  // 有待推送的提交：推送是主按钮
  await expect(page.locator('[data-git-sync="push"]')).toHaveClass(/bg-accent/);

  // 三段：已暂存 / 未暂存（没跟踪的文件也在未暂存里）
  await expect(page.locator('[data-git-section="staged"] [data-git-file]')).toHaveCount(1);
  await expect(page.locator('[data-git-section="work"] [data-git-file]')).toHaveCount(2);

  // 选了一个不是仓库的文件夹：问要不要 git init，确认后加进列表
  await setMock(page, { nextOpenPath: "/Users/test/not-a-repo" });
  await page.locator("[data-git-add]").click();
  const dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("还不是 Git 仓库");
  await dlg.getByRole("button", { name: "在这里初始化仓库" }).click();
  await expect(dlg).toBeHidden();
  expect((await git(page)).inited).toEqual(["/Users/test/not-a-repo"]);
  await expect(page.locator('[data-git-repo-name="not-a-repo"]')).toHaveAttribute("aria-selected", "true");
  await expect(page.locator("[data-git-clean]")).toBeVisible();

  // 重新打开页面还记得选的是哪个仓库
  await sw(page).getByRole("button", { name: "服务器", exact: true }).click();
  await openGit(page);
  await expect(page.locator('[data-git-repo-name="not-a-repo"]')).toHaveAttribute("aria-selected", "true");

  // 右键「从列表移除」：只是从列表里拿掉
  await page.locator('[data-git-repo-name="not-a-repo"]').click({ button: "right" });
  await page.getByRole("menuitem", { name: "从列表移除" }).click();
  const confirm = page.getByRole("dialog");
  await expect(confirm).toContainText("不会删掉");
  await confirm.getByRole("button", { name: "移除" }).click();
  await expect(page.locator('[data-git-repo-name="not-a-repo"]')).toHaveCount(0);
  await expect(page.locator('[data-git-repo-name="demo"]')).toHaveAttribute("aria-selected", "true");
});

test("Git：暂存 / 取消暂存 / 丢弃、按段暂存，写说明 ⌘Enter 提交", async ({ page }) => {
  await openGit(page);
  await addRepo(page);

  // 默认选中第一个未暂存的文件，右边是它的差异
  await expect(page.locator("[data-git-diff-path]")).toHaveText("src/login.ts");
  await expect(page.locator("[data-git-diff-added]")).toHaveText("+2");
  await expect(page.locator('[data-git-line="-"]')).toContainText("const before = 1;");

  // 行上的 + 暂存，已暂存那一段多一个
  const work = page.locator('[data-git-section="work"]');
  const staged = page.locator('[data-git-section="staged"]');
  const login = work.locator('[data-git-file="src/login.ts"]');
  await login.hover();
  await login.locator('[data-git-act="stage"]').click();
  await expect(staged.locator('[data-git-file="src/login.ts"]')).toBeVisible();
  await expect(work.locator("[data-git-file]")).toHaveCount(1);

  // 取消暂存回去
  const stagedLogin = staged.locator('[data-git-file="src/login.ts"]');
  await stagedLogin.hover();
  await stagedLogin.locator('[data-git-act="unstage"]').click();
  await expect(work.locator('[data-git-file="src/login.ts"]')).toBeVisible();

  // 丢弃没跟踪的文件：红色的确认框，写明会被删掉
  const readme = work.locator('[data-git-file="README.md"]');
  await readme.hover();
  await readme.locator('[data-git-act="discard"]').click();
  let dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("找不回来");
  await expect(dlg).toContainText("没跟踪的文件会被直接删掉");
  await expect(dlg.getByRole("button", { name: "丢弃" })).toHaveClass(/bg-danger/);
  await dlg.getByRole("button", { name: "丢弃" }).click();
  await expect(work.locator('[data-git-file="README.md"]')).toHaveCount(0);

  // 按段丢弃：悬停那一段出按钮，确认后整个文件的改动没了（mock 里只有一段）
  await work.locator('[data-git-file="src/login.ts"]').click();
  await page.locator("[data-git-hunk]").first().hover();
  await page.locator('[data-git-hunk-act="discard"]').click();
  dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("这一段改动会恢复成原来的样子");
  await dlg.getByRole("button", { name: "取消" }).click();
  // 按段暂存：走补丁（mock 里按段暂存不改状态，只要不报错）
  await page.locator("[data-git-hunk]").first().hover();
  await page.locator('[data-git-hunk-act="stage"]').click();
  await expect(page.locator('[data-toast="error"]')).toHaveCount(0);

  // 没写说明不能提交；写了说明，⌘Enter 提交，只提交已暂存的那个
  const box = page.locator("[data-git-commit-box]");
  await expect(box.getByRole("button", { name: "提交 1 个文件" })).toBeDisabled();
  const msg = box.getByLabel("提交说明");
  await msg.fill("修登录页的按钮\n\n点两次会提交两次");
  await expect(box.getByRole("button", { name: "提交 1 个文件" })).toBeEnabled();
  await msg.press("Meta+Enter");
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "已提交" })).toBeVisible();
  expect((await git(page)).commits).toEqual([expect.objectContaining({ message: "修登录页的按钮\n\n点两次会提交两次", amend: false })]);
  await expect(msg).toHaveValue("");
  await expect(staged).toHaveCount(0);
  await expect(page.locator("[data-git-changes-count]")).toHaveText("1");

  // 写了一半的说明，切走再回来还在
  await msg.fill("写了一半");
  await page.locator('[data-git-tab="history"]').click();
  await page.locator('[data-git-tab="changes"]').click();
  await expect(page.locator("[data-git-commit-box]").getByLabel("提交说明")).toHaveValue("写了一半");

  // 「修改上一次提交」：勾上后提交按钮改名
  await msg.fill("");
  await box.getByLabel("修改上一次提交").check();
  await expect(msg).toHaveValue("修登录页的按钮");
  await expect(box.getByRole("button", { name: "修改提交" })).toBeEnabled();
});

test("Git：历史、提交详情、搜索、撤销 / 拣选 / 重置", async ({ page }) => {
  await openGit(page);
  await addRepo(page);
  await page.locator('[data-git-tab="history"]').click();

  const list = page.locator("[data-git-commit]");
  await expect(list).toHaveCount(3);
  // 默认看最新的那条：说明、正文、文件
  const detail = page.locator("[data-git-commit-detail]");
  await expect(detail).toContainText("修一个空指针");
  await expect(detail).toContainText("顺便把日志补上");
  await page.locator('[data-git-commit-file="src/app.ts"]').click();
  await expect(page.locator("[data-git-diff]")).toBeVisible();

  // 最老的那条带着标签和远程分支的小标记
  await list.nth(2).click();
  await expect(detail).toContainText("初始提交");
  await expect(list.nth(2)).toContainText("v0.1.0");
  await expect(page.getByText("这次提交没有改动文件")).toBeVisible();

  // 搜索
  await page.getByLabel("搜索提交说明").fill("登录");
  await expect(list).toHaveCount(1);
  await expect(list.first()).toContainText("加登录页");
  await page.getByLabel("清空搜索").click();
  await expect(list).toHaveCount(3);

  // 右键「复制提交号」
  await list.first().click({ button: "right" });
  await page.getByRole("menuitem", { name: "复制提交号" }).click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "已复制提交号" })).toBeVisible();

  // 撤销（Revert）：多一次提交
  await list.nth(1).click({ button: "right" });
  await page.getByRole("menuitem", { name: /撤销此提交/ }).click();
  let dlg = page.getByRole("dialog");
  await dlg.getByRole("button", { name: "撤销" }).click();
  await expect(list).toHaveCount(4);
  await expect(list.first()).toContainText('Revert "加登录页"');

  // 重置：三种方式，选 Hard 有警告
  await list.nth(2).click({ button: "right" });
  await page.getByRole("menuitem", { name: "重置当前分支到此提交…" }).click();
  dlg = page.getByRole("dialog");
  await expect(dlg.locator("[data-git-reset-warn]")).toHaveCount(0);
  await dlg.locator('[data-git-reset-mode="hard"]').click();
  await expect(dlg.locator("[data-git-reset-warn]")).toBeVisible();
  await dlg.getByRole("button", { name: "重置" }).click();
  await expect(dlg).toBeHidden();
  const ops = (await git(page)).ops;
  expect(ops.find((o) => o.op === "reset")).toMatchObject({ mode: "hard" });
});

test("Git：分支切换 / 新建 / 删除（没合并的要强制删除）、标签、贮藏", async ({ page }) => {
  await openGit(page);
  await addRepo(page);
  await page.locator('[data-git-tab="branches"]').click();

  await expect(page.locator('[data-git-branch="main"] [data-git-current]')).toBeVisible();
  await expect(page.locator('[data-git-branch="origin/feat"]')).toHaveAttribute("data-git-branch-kind", "remote");
  await expect(page.locator('[data-git-tag="v0.1.0"]')).toBeVisible();

  // 新建分支并切过去
  await page.getByRole("button", { name: "新建分支" }).click();
  let dlg = page.getByRole("dialog");
  await dlg.getByLabel("分支名").fill("feature/login");
  await dlg.getByRole("button", { name: "新建分支" }).click();
  await expect(dlg).toBeHidden();
  await expect(page.locator("[data-git-branch-btn]")).toContainText("feature/login");
  await expect(page.locator('[data-git-branch="feature/login"] [data-git-current]')).toBeVisible();

  // 顶部的分支按钮切回 main
  await page.locator("[data-git-branch-btn]").click();
  await page.locator('[data-git-branch-item="main"]').click();
  await expect(page.locator("[data-git-branch-btn]")).toContainText("main");
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "已切换到 main" })).toBeVisible();

  // 删除没合并的分支：先普通删除、被拒绝，换成「强制删除」
  await setMock(page, { gitUnmerged: ["feature/login"] });
  const row = page.locator('[data-git-branch="feature/login"]');
  await row.hover();
  await row.locator('[data-git-act="delete"]').click();
  dlg = page.getByRole("dialog");
  await dlg.getByRole("button", { name: "删除", exact: true }).click();
  await expect(page.getByRole("dialog")).toContainText("强制删除分支 feature/login");
  await page.getByRole("dialog").getByRole("button", { name: "强制删除" }).click();
  await expect(page.locator('[data-git-branch="feature/login"]')).toHaveCount(0);

  // 新建标签
  await page.getByRole("button", { name: "新建标签" }).click();
  dlg = page.getByRole("dialog");
  await dlg.getByLabel("标签名").fill("v1.0.0");
  await dlg.getByLabel("标签说明").fill("第一个正式版");
  await dlg.getByRole("button", { name: "新建标签" }).click();
  await expect(page.locator('[data-git-tag="v1.0.0"]')).toBeVisible();

  // 贮藏：把当前改动藏起来 → 工作区干净 → 弹出回来
  await page.locator('[data-git-tab="stash"]').click();
  await page.getByRole("button", { name: "把当前改动藏起来" }).click();
  dlg = page.getByRole("dialog");
  await dlg.getByLabel("贮藏说明").fill("登录页改到一半");
  await dlg.getByRole("button", { name: "藏起来" }).click();
  await expect(page.locator("[data-git-stash]")).toHaveCount(1);
  await expect(page.locator("[data-git-stash]")).toContainText("登录页改到一半");
  await expect(page.locator("[data-git-changes-count]")).toHaveCount(0);
  await page.locator("[data-git-stash]").getByRole("button", { name: /弹出/ }).click();
  await expect(page.locator("[data-git-stash]")).toHaveCount(0);
  await expect(page.locator("[data-git-changes-count]")).toHaveText("1");
});

test("Git：抓取 / 拉取 / 推送；没有上游时推到 origin 并设上游；正在推送时可以取消；合并冲突的横幅", async ({ page }) => {
  await openGit(page);
  await addRepo(page);

  await page.locator('[data-git-sync="fetch"]').click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "抓取完成" })).toBeVisible();
  await page.locator('[data-git-sync="pull"]').click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "拉取完成" })).toBeVisible();
  await page.locator("[data-git-pull-more]").click();
  await page.getByRole("menuitem", { name: /拉取并变基/ }).click();
  await page.locator('[data-git-sync="push"]').click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "推送完成" })).toBeVisible();
  await expect(page.locator("[data-git-ab]")).toHaveCount(0);
  let syncs = (await git(page)).syncs;
  expect(syncs.map((s) => s.action)).toEqual(["fetch", "pull", "pull", "push"]);
  expect(syncs[0].opts).toMatchObject({ all: true, prune: true });
  expect(syncs[2].opts).toMatchObject({ rebase: true });

  // 没有上游：推到 origin，并设为上游
  await page.evaluate(() => {
    const g = (window as unknown as { __QIMEN_MOCK__: M }).__QIMEN_MOCK__.git!;
    for (const r of Object.values(g.data)) r.upstream = null;
  });
  await page.locator("[data-git-refresh]").click();
  await page.locator('[data-git-sync="push"]').click();
  await expect.poll(async () => (await git(page)).syncs.length).toBe(5);
  syncs = (await git(page)).syncs;
  expect(syncs[4].opts).toMatchObject({ remote: "origin", branch: "main", setUpstream: true });

  // 正在推送：出「取消推送」，点了就停
  await setMock(page, { gitSyncHold: true });
  await page.locator('[data-git-sync="push"]').click();
  const cancel = page.locator("[data-git-cancel]");
  await expect(cancel).toContainText("取消推送");
  await cancel.click();
  await expect(page.locator('[data-toast="info"]').filter({ hasText: "已取消推送" })).toBeVisible();
  await expect(cancel).toHaveCount(0);
  expect((await git(page)).cancelled).toHaveLength(1);
  await setMock(page, { gitSyncHold: false });

  // 强制推送要先确认
  await page.locator("[data-git-more]").click();
  await page.getByRole("menuitem", { name: /强制推送/ }).click();
  const dlg = page.getByRole("dialog");
  await expect(dlg).toContainText("--force-with-lease");
  await dlg.getByRole("button", { name: "强制推送" }).click();
  await expect.poll(async () => (await git(page)).syncs.at(-1)?.opts).toMatchObject({ force: true });

  // 合并冲突：顶上出横幅，「更改」里有冲突那一段；标记为已解决后「完成合并」
  await setMock(page, { gitMergeConflict: true });
  await page.locator('[data-git-tab="branches"]').click();
  await page.getByRole("button", { name: "新建分支" }).click();
  await page.getByRole("dialog").getByLabel("分支名").fill("topic");
  await page.getByRole("dialog").getByLabel("建好后切换到这个分支").uncheck();
  await page.getByRole("dialog").getByRole("button", { name: "新建分支" }).click();
  const topic = page.locator('[data-git-branch="topic"]');
  await topic.hover();
  await topic.locator('[data-git-act="merge"]').click();
  const banner = page.locator("[data-git-op-banner]");
  await expect(banner).toHaveAttribute("data-git-op-banner", "merge");
  await page.locator('[data-git-tab="changes"]').click();
  const conflict = page.locator('[data-git-section="conflict"] [data-git-file="src/conflict.ts"]');
  await expect(conflict).toBeVisible();
  await expect(page.locator("[data-git-commit-box]")).toContainText("还有 1 个冲突文件");
  await conflict.hover();
  await conflict.locator('[data-git-act="resolve"]').click();
  await expect(page.locator('[data-git-section="conflict"]')).toHaveCount(0);
  await banner.locator('[data-git-op="continue"]').click();
  await expect(banner).toHaveCount(0);
});

test("Git：仓库设置（提交者身份、.gitignore）、远程仓库、扫描文件夹", async ({ page }) => {
  await openGit(page);
  await addRepo(page);

  // 提交框下面的身份，点了打开设置
  await page.locator("[data-git-identity]").click();
  let dlg = page.getByRole("dialog");
  await expect(dlg.getByLabel("提交者名字")).toHaveValue("Zhang San");
  await dlg.getByLabel("提交者名字").fill("Li Si");
  await dlg.getByLabel("提交者邮箱").fill("lisi@example.com");
  await dlg.getByRole("button", { name: "保存身份" }).click();
  await dlg.getByLabel("要忽略的写法").fill("node_modules/");
  await dlg.getByRole("button", { name: "添加" }).click();
  await expect(page.locator('[data-toast="success"]').filter({ hasText: "node_modules/" })).toBeVisible();
  await dlg.getByText("关闭", { exact: true }).click();
  await expect(page.locator("[data-git-identity]")).toContainText("Li Si <lisi@example.com>");
  expect((await git(page)).ignored).toEqual([expect.objectContaining({ pattern: "node_modules/" })]);

  // 远程仓库：改地址、加一个
  await page.locator("[data-git-more]").click();
  await page.getByRole("menuitem", { name: "远程仓库…" }).click();
  dlg = page.getByRole("dialog");
  await expect(dlg.locator('[data-git-remote="origin"]')).toBeVisible();
  await dlg.getByLabel("远程仓库名称").fill("backup");
  await dlg.getByLabel("远程仓库地址").fill("https://git.example.com/demo.git");
  await dlg.locator("[data-git-remote-add]").getByRole("button", { name: "添加" }).click();
  await expect(dlg.locator('[data-git-remote="backup"]')).toBeVisible();
  // 远程仓库名称那一格宽度生效（GitInput 会带上 className）
  const w = await dlg.getByLabel("远程仓库名称").evaluate((el) => el.getBoundingClientRect().width);
  expect(w).toBeLessThan(160);
  await dlg.getByText("关闭", { exact: true }).click();

  // 扫描文件夹：列出找到的仓库，勾选后添加
  await setMock(page, { nextOpenPath: "/Users/test/work", gitScan: ["/Users/test/work/api", "/Users/test/work/web"] });
  await page.locator("[data-git-add-more]").click();
  await page.getByRole("menuitem", { name: "扫描文件夹里的仓库…" }).click();
  dlg = page.getByRole("dialog");
  await expect(dlg.locator("[data-git-scan-list] label")).toHaveCount(2);
  await dlg.getByLabel("/Users/test/work/web").uncheck();
  await dlg.getByRole("button", { name: "添加所选（1）" }).click();
  await expect(page.locator('[data-git-repo-name="api"]')).toBeVisible();
  await expect(page.locator('[data-git-repo-name="web"]')).toHaveCount(0);

  // 置顶的排在最前面
  await page.locator('[data-git-repo-name="demo"]').click({ button: "right" });
  await page.getByRole("menuitem", { name: "置顶" }).click();
  await expect(page.locator("[data-git-repo]").first()).toHaveAttribute("data-git-repo-name", "demo");
});

test("Git：没装 git 时说明原因", async ({ page }) => {
  await setMock(page, { gitNoGit: true });
  await openGit(page);
  await expect(page.locator("[data-error-state]")).toContainText("没有找到 git 命令");
});

test("Git：⌘K 能切到 Git，工具箱里有 Git 的卡片", async ({ page }) => {
  await page.keyboard.press("Meta+k");
  await page.getByPlaceholder(/搜索/).fill("git");
  await page.locator('[data-quick-cmd="workspace-git"]').click();
  await expect(page.locator("[data-git-workspace]")).toBeVisible();
  await sw(page).getByRole("button", { name: "全部", exact: true }).click();
  await page.locator('[data-tool-card="git"]').click();
  await expect(page.locator("[data-git-workspace]")).toBeVisible();
});
