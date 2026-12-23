#!/usr/bin/env node
// 改版本号：三处一起改（package.json、src-tauri/tauri.conf.json、src-tauri/Cargo.toml）。
// 用法：node scripts/set-version.mjs 0.2.0
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const version = process.argv[2];
if (!version || !/^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$/.test(version)) {
  console.error("用法：node scripts/set-version.mjs <版本号>   例如 0.2.0");
  process.exit(1);
}

const setJson = (rel, key) => {
  const file = path.join(root, rel);
  const text = readFileSync(file, "utf8");
  const obj = JSON.parse(text);
  if (key) obj[key] = version;
  else obj.version = version;
  writeFileSync(file, JSON.stringify(obj, null, 2) + "\n");
};
setJson("package.json");
setJson("src-tauri/tauri.conf.json");

const cargoFile = path.join(root, "src-tauri/Cargo.toml");
const cargo = readFileSync(cargoFile, "utf8");
const next = cargo.replace(/(\[package\][\s\S]*?\nversion = ")[^"]+(")/, `$1${version}$2`);
if (next === cargo) {
  console.error("src-tauri/Cargo.toml 里没找到 [package] 的版本号");
  process.exit(1);
}
writeFileSync(cargoFile, next);
console.log(`版本号已改为 ${version}（package.json、tauri.conf.json、Cargo.toml）`);
