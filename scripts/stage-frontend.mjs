// Single source of truth for CLI and direct Cargo asset staging.
import { existsSync, lstatSync, realpathSync, readdirSync, readFileSync, mkdirSync, writeFileSync, unlinkSync } from "node:fs";
import { resolve, join, relative, extname, isAbsolute, sep } from "node:path";
import { fileURLToPath } from "node:url";

const project = realpathSync(fileURLToPath(new URL("../", import.meta.url)));
const source = join(project, "app"), target = join(project, "src-tauri", "target");
const stage = join(target, "frontend"), marker = join(target, "frontend-files.txt");
const header = "SONORA_FRONTEND_STAGE_V1\n";
const extensions = new Set([".html", ".css", ".js", ".svg", ".png", ".ico", ".txt", ".md"]);
const safeDirectory = path => {
  if (lstatSync(path).isSymbolicLink() || realpathSync(path).toLowerCase() !== resolve(path).toLowerCase()) throw new Error(`Refusing a linked build path: ${path}`);
};
mkdirSync(target, { recursive: true }); safeDirectory(target);
const previous = existsSync(marker) ? readFileSync(marker, "utf8") : "";
if (existsSync(stage) && !previous.startsWith(header)) throw new Error("Refusing an unowned frontend cache");
mkdirSync(stage, { recursive: true }); safeDirectory(stage);
const walk = (dir, files = []) => {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isSymbolicLink()) throw new Error(`Refusing an asset link: ${path}`);
    if (entry.isDirectory()) walk(path, files);
    else files.push(path);
  }
  return files;
};
// Inspect the output before removing any obsolete, previously managed file.
walk(stage);
const files = walk(source).filter(path => !relative(source, path).split(sep).some(part => part.startsWith(".")) && extensions.has(extname(path).toLowerCase()));
const names = new Set(files.map(path => relative(source, path)));
for (const name of previous.slice(header.length).split("\n").filter(Boolean)) {
  if (isAbsolute(name) || name.split(/[\\/]/u).some(part => !part || part === "." || part === "..")) throw new Error("Invalid frontend cache manifest");
  const path = resolve(stage, name);
  if (!path.startsWith(stage + sep)) throw new Error("Frontend cache path escaped its root");
  if (!names.has(name) && existsSync(path)) unlinkSync(path);
}
for (const path of files) {
  const destination = join(stage, relative(source, path)), bytes = readFileSync(path);
  if (!existsSync(destination) || !readFileSync(destination).equals(bytes)) {
    mkdirSync(resolve(destination, ".."), { recursive: true });
    writeFileSync(destination, bytes);
  }
}
const manifest = header + [...names].sort().join("\n") + "\n";
if (manifest !== previous) writeFileSync(marker, manifest);
console.log(`Frontend staged: ${files.length} runtime files in src-tauri/target/frontend`);
