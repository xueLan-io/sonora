#!/usr/bin/env node
// 外置组件一键构建：替代手动 cd 到 sonora-extras 执行 build.ps1。
// 产物落到打包脚本约定位置：
//   sonora/tools/qkkdecrypt/dist/qkkdecrypt/   （解密后台，package-decrypt-portable.py 读取）
//   sonora-extras-release/sonora_plugins.dll   （扩展插件，package-decrypt-portable.py 读取）
import { spawnSync } from "node:child_process";
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const extras = resolve(root, "../sonora-extras");
const releaseDir = resolve(root, "../sonora-extras-release");

function runPs1(script, cwd) {
  if (!existsSync(script)) {
    console.warn(`跳过（源码不在本地）：${script}`);
    return true;
  }
  console.log(`\n> powershell -File ${script}`);
  const r = spawnSync("powershell", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script], {
    cwd,
    stdio: "inherit",
  });
  return r.status === 0;
}

if (!runPs1(join(extras, "qkkdecrypt/build.ps1"), join(extras, "qkkdecrypt"))) process.exit(1);
if (!runPs1(join(extras, "plugins/build.ps1"), join(extras, "plugins"))) process.exit(1);

const qkkSrc = join(extras, "qkkdecrypt/dist/qkkdecrypt");
if (existsSync(join(qkkSrc, "qkkdecrypt.exe"))) {
  const qkkDst = join(root, "tools/qkkdecrypt/dist/qkkdecrypt");
  mkdirSync(dirname(qkkDst), { recursive: true });
  cpSync(qkkSrc, qkkDst, { recursive: true, force: true });
  console.log(`\n解密后台 -> ${qkkDst}`);
}

const dllSrc = join(extras, "plugins/dist/sonora_plugins.dll");
if (existsSync(dllSrc)) {
  mkdirSync(releaseDir, { recursive: true });
  const dllDst = join(releaseDir, "sonora_plugins.dll");
  copyFileSync(dllSrc, dllDst);
  const sha = createHash("sha256").update(readFileSync(dllDst)).digest("hex");
  writeFileSync(`${dllDst}.sha256`, `${sha}  sonora_plugins.dll\n`);
  console.log(`扩展插件 -> ${dllDst}`);
}
console.log("\n外置组件构建完成。");
