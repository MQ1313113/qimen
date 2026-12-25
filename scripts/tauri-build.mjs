#!/usr/bin/env node
// 打包（tauri build）之前把更新包签名私钥找好：
// 环境变量 TAURI_SIGNING_PRIVATE_KEY 已经设了就用它；没设就用用户目录下的 .tauri/qimen.key。
// 都没有时停下并说清楚——不签名的包装上之后收不到自动更新。
// 用法：node scripts/tauri-build.mjs [tauri build 的参数…]
//
// macOS Universal 包：不让 tauri 做 dmg —— 它的 bundle_dmg.sh 会挂一个临时磁盘映像、跑 Finder AppleScript
// 给装机窗口摆图标，每打一次包（每次 npm run release）桌面上就会弹一次「Qimen / Applications」窗口。
// 这里改成只打 .app（顺带生成自动更新的 .app.tar.gz + .sig），dmg 自己用 hdiutil 包（不弹窗）。
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const win = process.platform === "win32";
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
const npx = win ? "npx.cmd" : "npx";
const targetIdx = args.indexOf("--target");
const target = targetIdx >= 0 ? args[targetIdx + 1] : null;
const macUniversal = process.platform === "darwin" && target === "universal-apple-darwin";

// 让 Spotlight 别收录构建目录：里面的 Qimen.app 会被「应用程序」列表当成另一个 Qimen 列出来
if (macUniversal) {
  const targetDir = path.join(root, "src-tauri/target");
  mkdirSync(targetDir, { recursive: true });
  writeFileSync(path.join(targetDir, ".metadata_never_index"), "");
}

const buildArgs = ["tauri", "build", ...args, ...(macUniversal ? ["--bundles", "app"] : [])];
const r = spawnSync(npx, buildArgs, { stdio: "inherit", env, shell: win });
if ((r.status ?? 1) !== 0) process.exit(r.status ?? 1);
if (!macUniversal) process.exit(0);

// 自己包 dmg（相当于 tauri 的 dmg 打包，但不挂盘、不跑 Finder 脚本）
const conf = JSON.parse(readFileSync(path.join(root, "src-tauri/tauri.conf.json"), "utf8"));
const product = conf.productName || "Qimen";
const version = conf.version;
const bundle = path.join(root, "src-tauri/target", target, "release/bundle");
const app = path.join(bundle, "macos", `${product}.app`);
const dmgDir = path.join(bundle, "dmg");
const dmg = path.join(dmgDir, `${product}_${version}_universal.dmg`);
if (!existsSync(app)) {
  console.error(`没找到 ${app}，没法做 dmg（tauri build --bundles app 没有留下 .app）`);
  process.exit(1);
}
const stage = path.join(root, "src-tauri/target/release-assets", `.dmg-stage-${process.pid}`);
rmSync(stage, { recursive: true, force: true });
mkdirSync(stage, { recursive: true });
mkdirSync(dmgDir, { recursive: true });
const step = (cmd, cmdArgs) => {
  const res = spawnSync(cmd, cmdArgs, { stdio: "inherit" });
  if (res.status !== 0) {
    rmSync(stage, { recursive: true, force: true });
    process.exit(res.status ?? 1);
  }
};
// ditto：保留签名、权限、符号链接
step("ditto", [app, path.join(stage, `${product}.app`)]);
symlinkSync("/Applications", path.join(stage, "Applications"));
rmSync(dmg, { force: true });
step("hdiutil", ["create", "-volname", product, "-srcfolder", stage, "-ov", "-format", "UDZO", dmg]);
rmSync(stage, { recursive: true, force: true });
console.log(`dmg 已生成：${dmg}`);

// 构建目录里的 Qimen.app 用完就删：macOS 的「应用程序」列表会把 Spotlight 找到的 .app 都列进去，
// 留着它就会和装好的 /Applications/Qimen.app 并排出现一个「Qimen (vX.Y.Z)」重复项。
// 自动更新用的是 Qimen.app.tar.gz（tauri 已经打好），dmg 里也有一份，发布用不到这个目录。
spawnSync(
  "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
  ["-u", app],
  { stdio: "ignore" },
);
rmSync(app, { recursive: true, force: true });
