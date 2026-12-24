#!/usr/bin/env node
// 推开一次发布：升版本号 → 打 macOS 包 → 生成 latest.json → 提交版本号 → 推分支和 tag → 建 GitHub Release。
// 每次推送到 main 都跑它（代替直接 git push）。工作区要先干净（改动先提交好）。
// 中途网络断了的话，直接再跑一次同样的命令：会认出 HEAD 是「发布 vX」，接着没发完的步骤继续。
//
// 用法：npm run release [-- 选项]
//   --notes "说明"        更新说明（不写就用上次发布以来的几条提交）
//   --notes-file 文件     从文件读更新说明
//   --win <目录>          Windows 的 nsis 产物目录（里面有 Qimen_<版本>_x64-setup.exe 和 .sig）；
//                         不写时看看 ~/qimen-win 里有没有同一版本的
//   --skip-build          不重新打包，用已经打好的产物
//   --bump minor|major    升版本号的方式（默认：当前版本已经发布过就升 patch）
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
process.chdir(root);

const argv = process.argv.slice(2);
const arg = (name, fallback = null) => {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 && i + 1 < argv.length ? argv[i + 1] : fallback;
};
const flag = (name) => argv.includes(`--${name}`);
const sleepSync = (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);

function fail(msg) {
  console.error(`\n✗ ${msg}`);
  process.exit(1);
}
function say(msg) {
  console.log(`\n▸ ${msg}`);
}
function run(cmd, args, { capture = false, allowFail = false } = {}) {
  const r = spawnSync(cmd, args, { encoding: "utf8", stdio: capture ? ["ignore", "pipe", "pipe"] : "inherit" });
  if (r.error) fail(`没法运行 ${cmd}：${r.error.message}`);
  if (r.status !== 0 && !allowFail) {
    if (capture && r.stderr) console.error(r.stderr.trim());
    fail(`${cmd} ${args.join(" ")} 失败（退出码 ${r.status}）`);
  }
  return { status: r.status, out: (r.stdout ?? "").trim(), err: (r.stderr ?? "").trim() };
}
// 网络不稳：推 / 拉失败时等几秒再试，最多 3 次
function runRetry(cmd, args, { capture = false, tries = 3, waitMs = 5000 } = {}) {
  for (let i = 1; i <= tries; i++) {
    const r = spawnSync(cmd, args, { encoding: "utf8", stdio: capture ? ["ignore", "pipe", "pipe"] : "inherit" });
    if (r.error) fail(`没法运行 ${cmd}：${r.error.message}`);
    if (r.status === 0) return { status: 0, out: (r.stdout ?? "").trim(), err: (r.stderr ?? "").trim() };
    if (i === tries) {
      if (capture && r.stderr) console.error(r.stderr.trim());
      fail(`${cmd} ${args.join(" ")} 失败（退出码 ${r.status}，试了 ${tries} 次）。网络好一点后重跑同样的命令会接着发。`);
    }
    console.log(`  ${cmd} ${args[1] ?? ""} 第 ${i} 次没成，${waitMs / 1000} 秒后再试…`);
    sleepSync(waitMs);
  }
}

const VERSION_FILES = ["package.json", "package-lock.json", "src-tauri/tauri.conf.json", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock"];
const releaseExists = (v) =>
  spawnSync("gh", ["release", "view", `v${v}`, "--json", "tagName"], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).status === 0;

// ── 检查前提 ────────────────────────────────────────────────
const branch = run("git", ["rev-parse", "--abbrev-ref", "HEAD"], { capture: true }).out;
if (branch !== "main") fail(`现在在分支 ${branch} 上，发布只从 main 推。`);
if (run("git", ["status", "--porcelain"], { capture: true }).out) fail("工作区还有没提交的改动，先提交（或处理掉）再发布。");
if (run("git", ["remote", "get-url", "origin"], { capture: true, allowFail: true }).status !== 0) fail("没有 origin 远程仓库。");
if (run("gh", ["auth", "status"], { capture: true, allowFail: true }).status !== 0) fail("gh 还没登录（gh auth login）。");

const subject = run("git", ["log", "-1", "--format=%s"], { capture: true }).out;
// 上次的 tag 可能只在远端有，拉下来才能算「上次发布以来」的提交
run("git", ["fetch", "origin", "--tags", "--quiet"], { capture: true, allowFail: true });

const readConf = () => JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8"));
const curVer = readConf().version;
const remoteTags = run("git", ["ls-remote", "--tags", "origin"], { capture: true }).out
  .split("\n")
  .map((l) => /refs\/tags\/(v[^\s^]+)$/.exec(l)?.[1])
  .filter(Boolean)
  .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
const tagExists = (v) => remoteTags.includes(`v${v}`);

function nextVersion(v, how) {
  const m = /^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.]+)?$/.exec(v) ?? fail(`版本号 ${v} 看不懂（要像 0.1.0）。`);
  const [maj, min, pat] = [Number(m[1]), Number(m[2]), Number(m[3])];
  const kind = how ?? "patch";
  if (kind === "major") return `${maj + 1}.0.0`;
  if (kind === "minor") return `${maj}.${min + 1}.0`;
  if (kind === "patch") return `${maj}.${min}.${pat + 1}`;
  fail(`--bump 只能是 minor 或 major。`);
}

// ── 版本号：接着上一次没发完的 / 当前版本还没 tag 就用它 / 发布过就升一级 ──
const resumeMatch = /^发布 v(\d+\.\d+\.\d+)$/.exec(subject);
let version;
let prevTag;
let bumped = false;
if (resumeMatch) {
  version = resumeMatch[1];
  if (version !== curVer) fail(`最近一次提交是「发布 v${version}」，但配置文件里的版本号是 ${curVer}。`);
  if (releaseExists(version)) {
    console.log(`✓ v${version} 已经发布过了：https://github.com/MQ1313113/qimen/releases/tag/v${version}`);
    process.exit(0);
  }
  prevTag = remoteTags.filter((t) => t !== `v${version}`).at(-1) ?? null;
  say(`接着发 v${version}（上次没发完的）`);
} else {
  if (subject.startsWith("发布 v")) fail("最近一次提交是发布提交但没有新的改动，先提交这次的改动再发布。");
  version = curVer;
  prevTag = remoteTags.at(-1) ?? null;
  if (tagExists(curVer)) {
    version = nextVersion(curVer, arg("bump"));
    bumped = true;
  }
  if (tagExists(version)) fail(`v${version} 已经发布过了。`);
  if (bumped) say(`版本号 ${curVer} → ${version}`);
  else say(`版本号 ${version}（还没发布过，不升）`);
}
const skipBuild = flag("skip-build") || !!resumeMatch;

// ── 打包前把版本号改掉（打不成包就改回去）────────────────────
const originals = Object.fromEntries(VERSION_FILES.map((f) => [f, readFileSync(f, "utf8")]));
const restoreVersions = () => {
  for (const f of VERSION_FILES) writeFileSync(f, originals[f]);
};
if (bumped) {
  run("node", ["scripts/set-version.mjs", version], { capture: true });
  // set-version.mjs 改三处；package-lock.json 和 Cargo.lock 里的版本号跟着改
  const lock = JSON.parse(readFileSync("package-lock.json", "utf8"));
  lock.version = version;
  if (lock.packages?.[""]) lock.packages[""].version = version;
  writeFileSync("package-lock.json", JSON.stringify(lock, null, 2) + "\n");
  const cargoLock = readFileSync("src-tauri/Cargo.lock", "utf8");
  const patched = cargoLock.replace(/(\[\[package\]\]\nname = "qimen"\nversion = ")[^"]+(")/, `$1${version}$2`);
  if (patched === cargoLock) fail("src-tauri/Cargo.lock 里没找到 qimen 的版本号。");
  writeFileSync("src-tauri/Cargo.lock", patched);
}

// ── 打 macOS 包 ─────────────────────────────────────────────
const bundleDir = path.join(root, "src-tauri/target/universal-apple-darwin/release/bundle");
const macDir = path.join(bundleDir, "macos");
const dmgDir = path.join(bundleDir, "dmg");
if (!skipBuild) {
  say("打 macOS 包（Universal）…");
  const r = spawnSync("npm", ["run", "build:mac"], { stdio: "inherit" });
  if (r.status !== 0) {
    restoreVersions();
    fail("打包失败（版本号已经改回去了）。");
  }
}
const tar = path.join(macDir, "Qimen.app.tar.gz");
const tarSig = `${tar}.sig`;
const dmg = path.join(dmgDir, `Qimen_${version}_universal.dmg`);
if (!existsSync(tar) || !existsSync(tarSig)) fail(`没找到 macOS 更新包：${tar}（先打包，不要带 --skip-build）`);
if (!existsSync(dmg)) fail(`没找到安装包：${dmg}`);
// 产物是不是这一版打的：dmg 文件名带版本号；tar.gz 看修改时间在版本号改过之后
if (Date.now() - statSync(tar).mtimeMs > 6 * 3600 * 1000) fail("Qimen.app.tar.gz 是 6 小时前打的，可能不是这一版（别带 --skip-build，或重新打包）。");

// ── Windows 包（有就一起发）──────────────────────────────────
const winDir = arg("win", path.join(os.homedir(), "qimen-win"));
let winExe = null;
let winSig = null;
if (existsSync(winDir)) {
  const files = readdirSync(winDir);
  const exeName = files.find((f) => f === `Qimen_${version}_x64-setup.exe`);
  if (exeName) {
    winExe = path.join(winDir, exeName);
    winSig = path.join(winDir, `${exeName}.sig`);
    if (!existsSync(winSig)) fail(`找到 ${exeName} 但没有它的 .sig：${winSig}`);
  } else if (arg("win")) {
    fail(`${winDir} 里没有 Qimen_${version}_x64-setup.exe（Windows 包要和这次的版本号 ${version} 一致）。`);
  }
}
if (winExe) say(`带上 Windows 包：${path.basename(winExe)}`);
else console.log("\n  提示：这次没有 Windows 包（Windows 用户这次收不到更新；把同一版本的 nsis 产物放到 ~/qimen-win 或用 --win 指定）。");

// ── 更新说明 ────────────────────────────────────────────────
let notes = arg("notes-file") ? readFileSync(arg("notes-file"), "utf8").trim() : arg("notes", "");
if (!notes) {
  const hasPrev = prevTag && run("git", ["rev-parse", "--verify", "--quiet", `refs/tags/${prevTag}`], { capture: true, allowFail: true }).status === 0;
  const range = hasPrev ? `${prevTag}..HEAD` : "-15";
  const lines = run("git", ["log", range, "--pretty=format:%s"], { capture: true }).out
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l && !l.startsWith("发布 v"));
  notes = lines.length ? lines.map((l) => `- ${l}`).join("\n") : "常规更新。";
}

// ── 准备要上传的文件 ─────────────────────────────────────────
const stageDir = path.join(root, "src-tauri/target/release-assets", `v${version}`);
rmSync(stageDir, { recursive: true, force: true });
mkdirSync(stageDir, { recursive: true });
const stage = (file) => {
  const dest = path.join(stageDir, path.basename(file));
  copyFileSync(file, dest);
  return dest;
};
const assets = [stage(tar), stage(tarSig), stage(dmg)];
if (winExe) assets.push(stage(winExe), stage(winSig));
const notesFile = path.join(stageDir, "notes.md");
writeFileSync(notesFile, notes + "\n");
const latestArgs = ["scripts/make-latest-json.mjs", "--mac", macDir, "--notes-file", notesFile, "--out", path.join(stageDir, "latest.json")];
if (winExe) latestArgs.push("--win", winExe);
run("node", latestArgs);
assets.unshift(path.join(stageDir, "latest.json"));

// ── 提交版本号、推送、打 tag、建 Release ─────────────────────
if (bumped) {
  say(`提交版本号（发布 v${version}）…`);
  run("git", ["add", ...VERSION_FILES]);
  run("git", ["commit", "-m", `发布 v${version}`]);
}
say("推送 main …");
runRetry("git", ["push", "origin", "main"]);
if (!tagExists(version)) {
  say(`打 tag v${version} 并推送 …`);
  if (run("git", ["tag", "-l", `v${version}`], { capture: true }).out !== `v${version}`) run("git", ["tag", `v${version}`]);
  runRetry("git", ["push", "origin", `v${version}`]);
}
say("建 GitHub Release 并上传 …");
const releaseUrl = `https://github.com/MQ1313113/qimen/releases/tag/v${version}`;
let url = null;
for (let i = 1; i <= 3 && !url; i++) {
  const r = spawnSync(
    "gh",
    ["release", "create", `v${version}`, "--title", `Qimen v${version}`, "--notes-file", notesFile, "--verify-tag", ...assets],
    { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
  );
  if (r.status === 0) {
    url = (r.stdout ?? "").trim().split("\n").at(-1)?.trim() || releaseUrl;
    break;
  }
  // 可能上一次已经把 Release 建好了、只是上传到一半断了：补传缺的
  const view = spawnSync("gh", ["release", "view", `v${version}`, "--json", "assets", "--jq", ".assets[].name"], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (view.status === 0) {
    const have = new Set((view.stdout ?? "").trim().split("\n").filter(Boolean));
    const missing = assets.filter((f) => !have.has(path.basename(f)));
    if (!missing.length) {
      url = releaseUrl;
      break;
    }
    console.log(`  补传 ${missing.length} 个文件…`);
    const up = spawnSync("gh", ["release", "upload", `v${version}`, ...missing, "--clobber"], { encoding: "utf8", stdio: "inherit" });
    if (up.status === 0) {
      url = releaseUrl;
      break;
    }
  }
  if (i < 3) {
    console.log(`  上传 Release 第 ${i} 次没成，${5} 秒后再试…`);
    sleepSync(5000);
  } else {
    console.error((r.stderr ?? "").trim());
    fail("gh release create 失败。网络好一点后重跑同样的命令会接着发。");
  }
}
console.log(`\n✓ 已发布 v${version}：${url}`);
