// 导入候选的纯逻辑：黑名单过滤、去重、预览缓存 key。不依赖 Tauri，便于测试。
// 规则：
// - 候选 id = 来源文件夹名（稳定）；黑名单存的就是它。
// - 同一目录改过内容仍是同一候选，靠 folder + modified 去重并刷新标题/预览。
// - 预览缓存 key 带修改时间，避免同一路径的旧图一直被复用。

export function blocklistOf(value) {
  return Array.isArray(value) ? value.filter(item => typeof item === "string" && item) : [];
}

export function isBlocked(candidate, blocklist = []) {
  return Boolean(candidate?.id) && blocklist.includes(candidate.id);
}

export function candidateKey(candidate) {
  return `${candidate?.folder ?? ""}#${candidate?.modified ?? 0}`;
}

export function previewCacheKey(entry) {
  return `${entry?.preview_path ?? ""}#${entry?.preview_modified ?? 0}`;
}

/** 扫描结果 → 导入弹窗可见的候选：先挡黑名单，再按 folder + modified 去重。 */
export function importCandidates(list, blocklist = []) {
  const blocked = blocklistOf(blocklist);
  const seen = new Map();
  for (const candidate of list ?? []) {
    if (!candidate || isBlocked(candidate, blocked)) continue;
    seen.set(candidateKey(candidate), candidate);
  }
  return [...seen.values()].sort((a, b) => String(a.title).localeCompare(String(b.title), "zh-CN"));
}
