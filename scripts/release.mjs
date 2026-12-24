#!/usr/bin/env node
// 推开一次发布：升版本号 → 打 macOS 包 → 生成 latest.json → 提交版本号 → 推分支和 tag → 建 GitHub Release。
// 每次推送到 main 都跑它（代替直接 git push）。工作区要先干净（改动先提交好）。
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

const VERSION_FILES = ["package.json", "package-lock.json", "src-tauri/tauri.conf.json", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock"];

// ── 检查前提 ────────────────────────────────────────────────
const branch = run("git", ["rev-parse", "--abbrev-ref", "HEAD"], { capture: true }).out;
if (branch !== "main") fail(`现在在分支 ${branch} 上，发布只从 main 推。`);
if (run("git", ["status", "--porcelain"], { capture: true }).out) fail("工作区还有没提交的改动，先提交（或处理掉）再发布。");
if (run("git", ["remote", "get-url", "origin"], { capture: true, allowFail: true }).status !== 0) fail("没有 origin 远程仓库。");
if (run("gh", ["auth", "status"], { capture: true, allowFail: true }).status !== 0) fail("gh 还没登录（gh auth login）。");

const subject = run("git", ["log", "-1", "--format=%s"], { capture: true }).out;
if (subject.startsWith("发布 v")) fail("最近一次提交就是发布提交，没有新的改动可发布。");
// 上次的 tag 可能只在远端有，拉下来才能算「上次发布以来」的提交
run("git", ["fetch", "origin", "--tags", "--quiet"], { capture: true, allowFail: true });

// ── 版本号：当前版本还没有 tag 就用它，已经发布过就升一级 ────────
const readConf = () => JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8"));
const curVer = readConf().version;
const remoteTags = run("git", ["ls-remote", "--tags", "origin"], { capture: true }).out
  .split("\n")
  .map((l) => /refs\/tags\/(v[^\s^]+)$/.exec(l)?.[1])
  .filter(Boolean);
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
let version = curVer;
let prevTag = remoteTags.sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).at(-1) ?? null;
let bumped = false;
if (tagExists(curVer)) {
  version = nextVersion(curVer, arg("bump"));
  bumped = true;
}
if (tagExists(version)) fail(`v${version} 已经发布过了。`);
if (bumped) say(`版本号 ${curVer} → ${version}`);
else say(`版本号 ${version}（还没发布过，不升）`);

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
if (!flag("skip-build")) {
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
run("git", ["push", "origin", "main"]);
say(`打 tag v${version} 并推送 …`);
run("git", ["tag", `v${version}`]);
run("git", ["push", "origin", `v${version}`]);
say("建 GitHub Release 并上传 …");
const created = run(
  "gh",
  ["release", "create", `v${version}`, "--title", `Qimen v${version}`, "--notes-file", notesFile, "--verify-tag", ...assets],
  { capture: true },
);
const url = created.out.split("\n").at(-1)?.trim() || `https://github.com/MQ1313113/qimen/releases/tag/v${version}`;
console.log(`\n✓ 已发布 v${version}：${url}`);
