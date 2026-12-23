#!/usr/bin/env node
// 拼出自动更新用的 latest.json（上传到 GitHub Release 的资产里）。
// 用法：node scripts/make-latest-json.mjs [--mac <macOS bundle/macos 目录或 Qimen.app.tar.gz>] [--win <Windows bundle/nsis 目录或 setup.exe>] [--notes "说明"] [--notes-file 文件] [--out latest.json]
// 产物直接从 src-tauri/target 里找（不传 --mac / --win 时）。
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const opt = (name, fallback = null) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
};

const conf = JSON.parse(readFileSync(path.join(root, "src-tauri/tauri.conf.json"), "utf8"));
const version = conf.version;
const product = conf.productName || "Qimen";
const endpoints = conf.plugins?.updater?.endpoints ?? [];
const m = /^https:\/\/github\.com\/([^/]+\/[^/]+)\/releases\//.exec(endpoints[0] ?? "");
if (!m) {
  console.error("tauri.conf.json 里的更新源还没指向 GitHub 仓库，先运行：node scripts/set-update-repo.mjs <owner>/<repo>");
  process.exit(1);
}
const repo = m[1];
const notes = opt("notes-file") ? readFileSync(opt("notes-file"), "utf8").trim() : opt("notes", "");
const out = opt("out", path.join(root, "latest.json"));

/** 找发布产物：传了文件就直接用，传了目录（或用默认目录）就在里面找 */
function findArtifact(arg, defaultDir, match) {
  const target = arg ?? defaultDir;
  if (!existsSync(target)) return null;
  if (statSync(target).isFile()) return target;
  const name = readdirSync(target).find(match);
  return name ? path.join(target, name) : null;
}

const macFile = findArtifact(opt("mac"), path.join(root, "src-tauri/target/universal-apple-darwin/release/bundle/macos"), (f) => f === `${product}.app.tar.gz`);
const winFile = findArtifact(
  opt("win"),
  path.join(root, "src-tauri/target/release/bundle/nsis"),
  (f) => f.startsWith(`${product}_${version}_`) && f.endsWith("-setup.exe"),
);
if (!macFile && !winFile) {
  console.error("没有找到任何更新包：先打包（npm run build:mac / 在 Windows 上 npm run build:win），或用 --mac / --win 指定位置");
  process.exit(1);
}
const urlOf = (file) => `https://github.com/${repo}/releases/download/v${version}/${encodeURIComponent(path.basename(file))}`;
const sigOf = (file) => {
  const sig = `${file}.sig`;
  if (!existsSync(sig)) {
    console.error(`缺少签名文件：${sig}（打包时要设 TAURI_SIGNING_PRIVATE_KEY，且 tauri.conf.json 里 createUpdaterArtifacts 为 true）`);
    process.exit(1);
  }
  return readFileSync(sig, "utf8").trim();
};

const platforms = {};
if (macFile) {
  const entry = { signature: sigOf(macFile), url: urlOf(macFile) };
  // macOS 打的是 Universal 包：Intel 和 Apple 芯片共用这一个
  platforms["darwin-aarch64"] = entry;
  platforms["darwin-x86_64"] = entry;
}
if (winFile) platforms["windows-x86_64"] = { signature: sigOf(winFile), url: urlOf(winFile) };

const latest = { version, notes, pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"), platforms };
writeFileSync(out, JSON.stringify(latest, null, 2) + "\n");
console.log(`已写出 ${out}（版本 ${version}：${Object.keys(platforms).join("、")}）`);
if (!winFile) console.log("提示：这次没有 Windows 包，已经装了 Windows 版的用户这次不会收到更新");
