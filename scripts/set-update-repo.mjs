#!/usr/bin/env node
// 设置自动更新的 GitHub 仓库：改 src-tauri/tauri.conf.json 里 plugins.updater.endpoints。
// 用法：node scripts/set-update-repo.mjs <owner>/<repo>
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const repo = process.argv[2];
if (!repo || !/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repo)) {
  console.error("用法：node scripts/set-update-repo.mjs <GitHub 用户名>/<仓库名>   例如 acme/qimen");
  process.exit(1);
}
const file = path.join(root, "src-tauri/tauri.conf.json");
const conf = JSON.parse(readFileSync(file, "utf8"));
conf.plugins ??= {};
conf.plugins.updater ??= {};
conf.plugins.updater.endpoints = [`https://github.com/${repo}/releases/latest/download/latest.json`];
writeFileSync(file, JSON.stringify(conf, null, 2) + "\n");
console.log(`更新源已设为 https://github.com/${repo}/releases/latest/download/latest.json`);
