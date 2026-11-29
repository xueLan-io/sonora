import { existsSync, readFileSync, readdirSync, mkdirSync, writeFileSync } from "node:fs";
import { resolve, join } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";

const root = fileURLToPath(new URL("../tools/qkkdecrypt/", import.meta.url));
const python = join(root, ".venv", "Scripts", "python.exe");
const output = join(root, "dist", "qkkdecrypt", "qkkdecrypt.exe");
const marker = join(root, "dist", "source.sha256");
// 解密后台是外置组件（规避实现随源单独分发、不入仓库）：fresh clone 里没有
// bridge.py/vendor 时优雅跳过，发布包不带解密后台，运行时相关入口自行降级。
if (!existsSync(join(root, "bridge.py")) || !existsSync(join(root, "vendor"))) {
  // tauri.conf.json 把该目录作为资源映射；留一个空目录让资源遍历不报“路径不存在”，
  // 打包结果自然不含解密后台。
  mkdirSync(join(root, "dist", "qkkdecrypt"), { recursive: true });
  console.log("解密后台源码不在本仓库（外置组件，随源单独分发）；跳过解密后台构建，发布包将不含解密功能。");
  process.exit(0);
}
const run = (command, args) => {
  const result = spawnSync(command, args, { cwd: root, stdio: "inherit", windowsHide: true });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`解密后台构建失败 (${result.status})`);
};
const hash = createHash("sha256");
const walk = dir => {
  for (const e of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    if (e.name === "__pycache__") continue;
    const path = join(dir, e.name);
    if (e.isDirectory()) walk(path); else { hash.update(path.slice(root.length)); hash.update(readFileSync(path)); }
  }
};
walk(join(root, "vendor"));
for (const name of ["bridge.py", "requirements.txt"]) hash.update(readFileSync(join(root, name)));
hash.update(readFileSync(fileURLToPath(import.meta.url)));
const fingerprint = hash.digest("hex");
if (existsSync(output) && existsSync(marker) && readFileSync(marker, "utf8") === fingerprint) {
  console.log("QQKWK backend is current");
  process.exit(0);
}
if (!existsSync(python)) run(process.env.SONORA_BUILD_PYTHON || "python", ["-m", "venv", join(root, ".venv")]);
run(python, ["-m", "pip", "install", "-r", "requirements.txt"]);
run(python, ["-m", "PyInstaller", "--noconfirm", "--clean", "--onedir", "--console", "--name", "qkkdecrypt",
  "--distpath", "dist", "--workpath", "build", "--specpath", "build", "--paths", "vendor",
  "--collect-submodules", "src.Infrastructure", "--collect-all", "ncmdump",
  "--add-data", `${join(root, "vendor", "assets")};assets`,
  "--add-data", `${join(root, "vendor", "src", "Infrastructure", "platforms", "kuwo", "runtime_m")};src/Infrastructure/platforms/kuwo/runtime_m`,
  "--exclude-module", "PySide6", "--exclude-module", "numpy", "bridge.py"]);
run(output, ["--health"]);
mkdirSync(resolve(marker, ".."), { recursive: true });
writeFileSync(marker, fingerprint);
