// 歌手串拆分与逐段渲染：与 Rust src-tauri/src/library/artists.rs credits() 保持同一套
// 分隔规则（两侧同步修改），保证点击单段歌手名能命中后端聚合的歌手组。
import { el } from "./ui.js";

const EXPLICIT_ALL = /(?:、|；|;| × | \/ | feat\. | feat | ft\. | featuring )/giu;
// ≤3 字符全大写 ASCII（AC/DC 一类乐队缩写）：两侧都是时不拆裸斜杠。
const SHORT_CAPS = s => s.length > 0 && s.length <= 3 && /^[A-Z0-9]+$/.test(s);

/** 拆分为 [{ name, sep }]：sep 是该段前面的分隔符文本（首段为 ""）。
 *  `张杰/HOYO-Mix` → 张杰 + HOYO-Mix；`AC/DC` → 保持整段。 */
export function artistCredits(value) {
  const raw = (value || "").trim();
  if (!raw) return [];
  // 显式分隔符切段；每段记录“它前面的分隔符文本”
  const segments = [];
  let last = 0;
  let pending = "";
  for (const match of raw.matchAll(EXPLICIT_ALL)) {
    segments.push({ text: raw.slice(last, match.index), marker: pending });
    pending = match[0];
    last = match.index + match[0].length;
  }
  segments.push({ text: raw.slice(last), marker: pending });
  const out = [];
  const push = (name, sep) => {
    const trimmed = name.trim();
    if (trimmed) out.push({ name: trimmed, sep });
  };
  for (const segment of segments) {
    const sep = segment.marker || "";
    const parts = segment.text.split("/");
    if (parts.length === 1) { push(segment.text, sep); continue; }
    // 裸斜杠逐个判定：相邻原始子段都是缩写则并回一段（AC/DC）
    let kept = parts[0];
    let merged = false;
    for (let i = 1; i < parts.length; i++) {
      const left = parts[i - 1].trim();
      const right = parts[i].trim();
      if (SHORT_CAPS(left) && SHORT_CAPS(right)) {
        kept = `${kept}/${parts[i]}`;
        merged = true;
        continue;
      }
      push(kept, sep);
      kept = parts[i];
      merged = false;
    }
    push(kept, sep);
  }
  // 大小写不敏感去重（与后端一致）
  const seen = new Set();
  return out.filter(({ name }) => {
    const key = name.toLocaleLowerCase();
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

/** 渲染逐段歌手链接：每段是 button/span[data-artist]，段间保留分隔符。
 *  tag 传 "button"（行内）或 "span"（嵌在按钮内部的队列/播放条场景）。 */
export function artistCreditNodes(value, { tag = "button", className = "entity-link", extra = {} } = {}) {
  return artistCredits(value).map(({ name, sep }) => {
    const nodes = [];
    if (sep) nodes.push(el("span", { class: "artist-sep" }, sep));
    nodes.push(el(tag, {
      class: className,
      title: name,
      dataset: { artist: name, ...extra },
      ...(tag === "button" ? { type: "button" } : {}),
    }, name));
    return nodes;
  }).flat();
}
