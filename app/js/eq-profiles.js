// EQ 曲线的共享规则：统一曲线模型（通用/设备 × 内置/玩家）、设备名匹配、按 id 合并、
// 下拉选中态推导。不依赖 DOM，均衡器页与设备 EQ 页共用；规则与后端 eq_profiles.rs 对齐。

import { clampGain, deviceKind, DEVICE_LABELS } from "./eq-device-visual.js";

/** 下拉里“自定义”一项的固定 value；它不是曲线 id。 */
export const CUSTOM_ID = "custom";
export const BANDS = 10;
export const NAME_LIMIT = 80;
export const KEYWORD_LIMIT = 16;
const charCount = (text) => [...text].length;

/** 把任意输入规整成十个有限且在 ±12 dB 内的增益。 */
export function normalizeGains(gains) {
  return Array.from({ length: BANDS }, (_, i) => clampGain(gains?.[i]));
}

export function sameGains(a, b) {
  return Array.isArray(a) && Array.isArray(b) && a.length === BANDS && b.length === BANDS
    && a.every((gain, i) => Math.abs(gain - b[i]) < 0.01);
}

export function userProfiles(settings) {
  const value = settings?.eq_profiles;
  return Array.isArray(value) ? value.filter((profile) => profile && typeof profile.id === "string") : [];
}

export const isDeviceProfile = (profile) => profile?.scope === "device";

/** 内置 + 玩家曲线：目录顺序（通用 → 设备）在前，玩家曲线在后。 */
export function allProfiles(settings, catalog) {
  return [...(catalog?.universal ?? []), ...(catalog?.device ?? []), ...userProfiles(settings)];
}

/** 按 id 找曲线。内置排在前面，玩家曲线即使占用内置 id 也不会遮住内置曲线。 */
export function findProfile(id, settings, catalog) {
  if (!id) return null;
  return allProfiles(settings, catalog).find((profile) => profile.id === id) ?? null;
}

/** 曲线的外形：显式 device_kind 优先，旧数据没有时按名称推断。 */
export function profileKind(profile) {
  const kind = profile?.device_kind;
  return DEVICE_LABELS[kind] ? kind : deviceKind(profile?.name);
}

/** 输出设备名包含任一关键词即命中（不分大小写）；返回命中的最长关键词，未命中为空串。 */
export function keywordHit(profile, deviceName) {
  const haystack = String(deviceName ?? "").trim().toLowerCase();
  if (!haystack) return "";
  let best = "";
  for (const raw of profile?.match_names ?? []) {
    const keyword = String(raw).trim().toLowerCase();
    if (keyword && haystack.includes(keyword) && charCount(keyword) > charCount(best)) best = keyword;
  }
  return best;
}

/**
 * 为输出设备挑选曲线：玩家优先于内置，同级取命中关键词最长者，并列时先出现者胜出。
 * 只有带关键词的设备曲线参与；没有命中返回 null。
 */
export function matchDeviceProfile(profiles, deviceName) {
  const device = (profiles ?? []).filter(isDeviceProfile);
  const ordered = [...device.filter((p) => p.source !== "user"), ...device.filter((p) => p.source === "user")];
  let best = null;
  let bestRank = -1;
  let bestLength = 0;
  for (const profile of ordered) {
    const keyword = keywordHit(profile, deviceName);
    if (!keyword) continue;
    const rank = profile.source === "user" ? 1 : 0;
    const length = charCount(keyword);
    if (rank > bestRank || (rank === bestRank && length > bestLength)) {
      best = profile;
      bestRank = rank;
      bestLength = length;
    }
  }
  return best;
}

const keywordsOf = (profile) =>
  (Array.isArray(profile?.match_names) ? profile.match_names : []).map((k) => String(k).trim()).filter(Boolean);

/** 关键词输入框的文本 → 去空去重的列表；逗号、顿号、分号、换行都可作分隔。 */
export function parseKeywords(text) {
  const seen = new Set();
  for (const part of String(text ?? "").split(/[,，、;；\n]/)) {
    const keyword = part.trim();
    if (keyword) seen.add(keyword);
  }
  return [...seen];
}

export function sameProfile(a, b) {
  return a?.id === b?.id && a.name === b.name && a.scope === b.scope && sameGains(a.gains, b.gains)
    && (a.device_kind ?? null) === (b.device_kind ?? null)
    && keywordsOf(a).join("\u0001") === keywordsOf(b).join("\u0001");
}

/**
 * 导入合并，按 id 对齐而不是按名称：
 * - 新 id 追加；同 id 且内容相同 → 去重
 * - 同 id 但内容不同 → 记为冲突，overwrite 为真时用导入版本替换，否则保留本机版本
 * 返回 { merged, added, conflicts }，不修改入参。
 */
export function mergeProfiles(existing, incoming, { overwrite = false } = {}) {
  const byId = new Map();
  for (const profile of existing) byId.set(profile.id, profile);
  const added = [];
  const conflicts = [];
  for (const profile of incoming) {
    const current = byId.get(profile.id);
    if (!current) {
      byId.set(profile.id, profile);
      added.push(profile);
    } else if (!sameProfile(current, profile)) {
      conflicts.push(profile);
      if (overwrite) byId.set(profile.id, profile);
    }
  }
  return { merged: [...byId.values()], added, conflicts };
}

/**
 * 名字被占用时加后缀区分（可再追加序号），保证同一作用域的玩家曲线里不重名。
 * 结果始终不超过 NAME_LIMIT 个字符：先给后缀和序号留出位置再截短原名，
 * 不会出现“截短后恰好等于已占用名字”的情况。
 */
export function uniqueName(base, taken, suffix) {
  const names = new Set(taken.map((name) => name.trim()));
  const baseName = [...base.trim()].slice(0, NAME_LIMIT).join("");
  if (!names.has(baseName)) return baseName;
  const room = NAME_LIMIT - charCount(suffix ?? "") - 3;
  const stem = [...(suffix ? `${baseName}${suffix}` : baseName)].slice(0, room).join("");
  let name = stem;
  for (let n = 2; names.has(name); n++) name = `${stem} ${n}`;
  return name;
}

export const byName = (a, b) => a.name.localeCompare(b.name, "zh");

export const userProfileId = (scope, uuid) => `user:${scope === "device" ? "d" : "u"}:${uuid}`;

/** 组装一条玩家曲线；通用曲线不带外形字段。 */
export function newProfile({ id, name, scope, gains, kind, matchNames = [] }) {
  return {
    id,
    name: name.trim(),
    scope,
    source: "user",
    gains: normalizeGains(gains),
    ...(scope === "device" ? { device_kind: kind ?? deviceKind(name) } : {}),
    match_names: [...matchNames],
    note: "",
  };
}

/**
 * 外层页下拉的选中态：完全由 active_eq 与当前增益推导，不反查“像哪条曲线”。
 * - active_eq 解析不到 → custom
 * - 增益与该曲线一致 → profile（下拉选中该曲线自己的选项）
 * - 否则 → modified
 * customLabel 是“自定义”一项应显示的文字：只有 modified 时才写成“自定义（基于 X）”。
 */
export function selectionState(settings, catalog) {
  const profile = findProfile(settings?.active_eq, settings, catalog);
  if (!profile) return { kind: "custom", profile: null, customLabel: "自定义" };
  if (sameGains(settings?.eq, profile.gains)) return { kind: "profile", profile, customLabel: "自定义" };
  return { kind: "modified", profile, customLabel: `自定义（基于 ${profile.name}）` };
}
