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

// ---- 用了没导入：兄弟模块导出的函数在本文件被直接调用，却既没导入也没声明 ----
// 评分弹窗曾因漏写 closeModal 导入而"点分数没反应"——语法与 import 路径全都合法，
// 只有把"谁导出了这个名字"和"谁在裸调它"对照才看得出来。只查调用（`name(`）这一种
// 引用形式：它覆盖了跨模块辅助函数的绝大多数用法，又不会被对象键名、解构声明误伤。
function blankLiterals(src) {
  let out = "", i = 0, last = "";
  const stack = [];
  const regexAllowed = () => {
    if (!last) return true;
    if ("(,=:[!&|?{};+-*%<>~^".includes(last)) return true;
    const word = /([A-Za-z_$][\w$]*)\s*$/.exec(out);
    return word ? "return typeof case in of new delete void instanceof do else yield await".split(" ").includes(word[1]) : false;
  };
  const blank = (text) => text.replace(/[^\n]/g, " ");
  while (i < src.length) {
    const c = src[i], d = src[i + 1], mode = stack.at(-1);
    if (mode === "tpl") {
      if (c === "\\") { out += "  "; i += 2; continue; }
      if (c === "`") { stack.pop(); out += " "; last = "`"; i++; continue; }
      if (c === "$" && d === "{") { stack.push(0); out += "  "; i += 2; continue; }
      out += c === "\n" ? "\n" : " "; i++; continue;
    }
    if (typeof mode === "number") {
      if (c === "{") stack[stack.length - 1]++;
      else if (c === "}") {
        if (stack.at(-1) === 0) { stack.pop(); out += " "; i++; continue; }
        stack[stack.length - 1]--;
      }
    }
    if (c === "/" && d === "/") { const end = src.indexOf("\n", i); out += blank(src.slice(i, end < 0 ? src.length : end)); i = end < 0 ? src.length : end; continue; }
    if (c === "/" && d === "*") { const end = src.indexOf("*/", i + 2); out += blank(src.slice(i, end + 2)); i = end + 2; continue; }
    if (c === '"' || c === "'") {
      i++;
      while (i < src.length && src[i] !== c) { out += src[i] === "\n" ? "\n" : " "; i += src[i - 1] === "\\" && src[i] !== "\n" ? 1 : 0; i++; }
      out += " "; last = c; i++; continue;
    }
    if (c === "/" && regexAllowed()) {
      i++;
      let close = false;
      while (i < src.length && !close) {
        if (src[i] === "\\") { i += 2; continue; }
        if (src[i] === "[") { const end = src.indexOf("]", i); i = end < 0 ? src.length : end + 1; continue; }
        if (src[i] === "/") close = true;
        i++;
      }
      while (i < src.length && /[a-z]/i.test(src[i])) i++;
      out += " "; last = "/"; continue;
    }
    if (c === "`") { stack.push("tpl"); out += " "; last = "`"; i++; continue; }
    if (!/\s/.test(c)) last = c;
    out += c; i++;
  }
  return out;
}
const sources = new Map(files.map(rel => [rel, blankLiterals(readFileSync(join(appDir, rel), "utf8"))]));
const exportedBy = new Map();
for (const [rel, code] of sources) {
  for (const name of exportsOf(join(appDir, rel))) {
    if (!exportedBy.has(name)) exportedBy.set(name, new Set());
    exportedBy.get(name).add(rel);
  }
}
for (const [rel, code] of sources) {
  const imported = new Set();
  for (const m of code.matchAll(/import\s*\{([^}]*)\}\s*from/g)) {
    for (const part of m[1].split(",")) {
      const local = part.trim().split(/\s+as\s+/).pop().trim();
      if (local) imported.add(local);
    }
  }
  const called = new Set([...code.matchAll(/(^|[^\w$.])([A-Za-z_$][\w$]*)\s*\(/g)].map(m => m[2]));
  for (const name of called) {
    const exporters = exportedBy.get(name);
    if (!exporters || exporters.size === 0 || exporters.has(rel) || imported.has(name)) continue;
    const escaped = name.replace(/\$/g, "\\$");
    const declared =
      new RegExp(`(^|\\n)\\s*(?:export\\s+default\\s+)?(?:async\\s+)?function\\s*\\*?\\s*${escaped}(?![\\w$])`).test(code) ||
      new RegExp(`(^|\\n)\\s*(?:export\\s+)?(?:class|const|let|var)\\s+${escaped}(?![\\w$])`).test(code) ||
      new RegExp(`\\b(?:const|let|var)\\s*[{[][^{}[\\]]*?[\\w$\\s,]*\\b${escaped}(?![\\w$])`).test(code) ||
      new RegExp(`(?:^|[([{,;])\\s*${escaped}\\s*=>`).test(code) ||
      new RegExp(`\\([^()]*\\b${escaped}(?![\\w$])[^()]*\\)\\s*(?:=>|\\{)`).test(code) ||
      new RegExp(`catch\\s*\\(\\s*${escaped}\\s*\\)`).test(code);
    if (!declared) {
      console.error(`${rel}: '${name}()' is exported by ${[...exporters].join(", ")} but neither imported nor declared here`);
      errors++;
    }
  }
}

if (errors === 0) {
  console.log(`check-js: OK (${files.length} files, syntax valid, all imports resolve, no unimported helper calls)`);
} else {
  console.error(`check-js: ${errors} error(s)`);
  process.exit(1);
}
