// 前端静态检查：语法、import 路径与命名导出
import { readFileSync, existsSync, readdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const appDir = join(__dirname, "..", "app");

function walk(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap(entry => entry.isDirectory() ? walk(join(dir, entry.name)) : [join(dir, entry.name)]);
}
const files = walk(join(appDir, "js")).filter(file => file.endsWith(".js")).map(file => file.slice(appDir.length + 1));

let errors = 0;

function exportsOf(file) {
  const src = readFileSync(file, "utf8");
  const names = new Set();
  for (const m of src.matchAll(/^export\s+(?:const|let|var|function|class|async\s+function)\s+([A-Za-z_$][\w$]*)/gm)) {
    names.add(m[1]);
  }
  for (const m of src.matchAll(/^export\s*\{([^}]+)\}/gm)) {
    for (const part of m[1].split(",")) {
      const name = part.trim().split(/\s+as\s+/).pop().trim();
      if (name) names.add(name);
    }
  }
  return names;
}

for (const rel of files) {
  const file = join(appDir, rel);
  if (!existsSync(file)) {
    console.error(`MISSING FILE: ${rel}`);
    errors++;
    continue;
  }
  const src = readFileSync(file, "utf8");
  const dir = dirname(file);
  const syntax = spawnSync(process.execPath, ["--check", file], { encoding: "utf8" });
  if (syntax.status !== 0) {
    console.error(`${rel}: syntax check failed\n${syntax.stderr || syntax.error || "unknown error"}`);
    errors++;
  }
  for (const m of src.matchAll(/import\s+\{([^}]+)\}\s+from\s+["']([^"']+)["']/g)) {
    const names = m[1]
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean)
      .map((s) => s.split(/\s+as\s+/)[0].trim());
    const target = resolve(dir, m[2]);
    if (!existsSync(target)) {
      console.error(`${rel}: import target missing -> ${m[2]}`);
      errors++;
      continue;
    }
    const available = exportsOf(target);
    for (const n of names) {
      if (!available.has(n)) {
        console.error(`${rel}: '${n}' not exported by ${m[2]}`);
        errors++;
      }
    }
  }
  // 默认导入 / 动态导入
  for (const m of src.matchAll(/import\s+([A-Za-z_$][\w$]*)\s+from\s+["']([^"']+)["']/g)) {
    const target = resolve(dir, m[2]);
    if (!existsSync(target)) {
      console.error(`${rel}: default import target missing -> ${m[2]}`);
      errors++;
    }
  }
  for (const m of src.matchAll(/import\s*(?:\(\s*)?["'](\.[^"']+)["']/g)) {
    if (!existsSync(resolve(dir, m[1]))) {
      console.error(`${rel}: dynamic or side-effect import target missing -> ${m[1]}`);
      errors++;
    }
  }
}

if (errors === 0) {
  console.log(`check-js: OK (${files.length} files, syntax valid, all imports resolve)`);
} else {
  console.error(`check-js: ${errors} error(s)`);
  process.exit(1);
}
