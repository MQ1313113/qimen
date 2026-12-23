#!/usr/bin/env node
// 打包（tauri build）之前把更新包签名私钥找好：
// 环境变量 TAURI_SIGNING_PRIVATE_KEY 已经设了就用它；没设就用用户目录下的 .tauri/qimen.key。
// 都没有时停下并说清楚——不签名的包装上之后收不到自动更新。
// 用法：node scripts/tauri-build.mjs [tauri build 的参数…]
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";

const env = { ...process.env };
if (!env.TAURI_SIGNING_PRIVATE_KEY) {
  const key = path.join(os.homedir(), ".tauri", "qimen.key");
  if (!existsSync(key)) {
    console.error(
      `找不到更新包签名私钥：${key}\n` +
        "从生成密钥的那台电脑把 qimen.key 拷到这个位置，或者设置环境变量 TAURI_SIGNING_PRIVATE_KEY（文件路径或密钥内容）。\n" +
        "说明见 docs/release.md。",
    );
    process.exit(1);
  }
  env.TAURI_SIGNING_PRIVATE_KEY = key;
  env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ??= "";
}
const npx = process.platform === "win32" ? "npx.cmd" : "npx";
const r = spawnSync(npx, ["tauri", "build", ...process.argv.slice(2)], { stdio: "inherit", env, shell: process.platform === "win32" });
process.exit(r.status ?? 1);
