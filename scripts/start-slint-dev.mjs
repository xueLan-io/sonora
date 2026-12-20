#!/usr/bin/env node
// Slint 开发启动器：替代 start-slint-dev.cmd。
// 用隔离数据目录（../slint-test-data），避免与在用的 Tauri 便携版抢 library.redb / 声卡。
// 用法：npm run dev:slint -- [传给 Sonora-Slint.exe 的参数]
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const exe = resolve(root, "src-tauri/target/debug/Sonora-Slint.exe");
const dataDir = resolve(root, "../slint-test-data");

if (!existsSync(exe)) {
  console.error(`找不到 ${exe}`);
  console.error("先构建 Slint 壳：cargo build --manifest-path slint-app/Cargo.toml");
  process.exit(1);
}

const child = spawn(exe, process.argv.slice(2), {
  cwd: root,
  env: { ...process.env, SONORA_DATA_DIR: dataDir },
  detached: true,
  stdio: "ignore",
});
child.on("error", (err) => {
  console.error("启动失败：", err.message);
  process.exitCode = 1;
});
child.unref();
console.log(`已启动 ${exe}\n数据目录：${dataDir}`);
