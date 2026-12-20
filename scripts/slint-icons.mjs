// 从 node_modules/lucide-static 生成 Slint 壳用的单文件图标（slint-app/ui/icons/<name>.svg）。
// 与 gen-ui-icons.mjs 同源（同一版 lucide），保证两套壳的线性图标一致；
// 头部改成固定描边 #000000，页面里再用 LucideIcon 的 colorize 着色。
// 用法：node scripts/slint-icons.mjs name1 name2 ...   已存在的图标默认跳过，--force 覆盖
import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { resolve, dirname } from "node:path";
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const force = args.includes("--force");
const names = args.filter((arg) => !arg.startsWith("--"));
const HEADER =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">';
let written = 0;
for (const name of names) {
  const out = resolve(root, "slint-app/ui/icons", `${name}.svg`);
  if (existsSync(out) && !force) {
    console.log(`skip ${name}（已存在）`);
    continue;
  }
  let svg;
  try {
    svg = readFileSync(resolve(root, "node_modules/lucide-static/icons", `${name}.svg`), "utf8");
  } catch {
    console.log(`skip ${name}（这一版 lucide 没有这个图标）`);
    continue;
  }
  const body = svg
    .replace(/^[\s\S]*?<svg[^>]*>/, "")
    .replace(/<\/svg>[\s\S]*$/, "")
    .replace(/\r\n/g, "\n")
    .trim();
  const [first, ...rest] = body.split("\n").map((line) => line.trim());
  writeFileSync(out, `${HEADER}${first}\n${rest.join("\n")}\n</svg>\n`);
  written += 1;
}
console.log(`生成 ${written} 个图标 -> slint-app/ui/icons`);
