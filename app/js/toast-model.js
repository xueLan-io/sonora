// toast 的队列策略（不碰 DOM）：可见上限、同类合并、超出折叠与历史保留。
// 定时器归 ui.js 管——这里只回答“现在该显示哪几条、还有几条被折叠”。

export const TOAST_VISIBLE_LIMIT = 3;
export const TOAST_RETAIN_LIMIT = 20;

/** 供分组的文本前缀：取第一个分隔符之前的部分，太短就退回前 8 个字。
 *  “扫描失败：找不到 project.json”与“扫描失败：目录不可读”因此并成一条；
 *  空格不算分隔符——否则“提示 1”“提示 2”会被并成一条同类。 */
export function toastPrefix(text) {
  const clean = String(text ?? "").trim();
  if (!clean) return "";
  const cut = clean.search(/[：:，,。；;（(—–-]/u);
  const head = cut > 0 ? clean.slice(0, cut).trim() : clean;
  return (head.length >= 2 ? head : clean).slice(0, 24);
}

/** 同 kind + 同前缀才算同一类；错误与提示即使文案相同也不合并。 */
export function toastGroupKey(kind, text) {
  return `${kind}\u0000${toastPrefix(text)}`;
}

export class ToastQueue {
  /** visible: 同时最多几条；retain: 内存里最多留几条（活动 + 历史）。 */
  constructor({ visible = TOAST_VISIBLE_LIMIT, retain = TOAST_RETAIN_LIMIT } = {}) {
    this.visibleLimit = Math.max(1, visible);
    this.retainLimit = Math.max(this.visibleLimit, retain);
    this.entries = [];
    this.archive = [];
    this.seq = 0;
  }

  /** 同类合并：kind 相同且文本前缀相同的活动条目并成一条，计数 +1。
   *  带动作按钮的提示不合并也不去重——每次点击都应该落在自己那一条上。 */
  push({ text, kind = "info", actions = null, at = Date.now() } = {}) {
    const message = String(text ?? "");
    const grouped = !actions?.length;
    const key = grouped ? toastGroupKey(kind, message) : `action\u0000${++this.seq}`;
    const live = grouped ? this.entries.find(entry => !entry.expired && entry.key === key) : null;
    if (live) {
      live.count += 1;
      live.text = message;
      live.at = at;
      this.entries.splice(this.entries.indexOf(live), 1);
      this.entries.push(live);
      return live;
    }
    const entry = {
      seq: ++this.seq,
      key,
      kind,
      text: message,
      count: 1,
      actions,
      at,
      expired: false,
    };
    this.entries.push(entry);
    this.prune();
    return entry;
  }

  /** 一条到期：从活动区移入历史（历史里不重复记同一条）。 */
  expire(seq) {
    const index = this.entries.findIndex(entry => entry.seq === seq && !entry.expired);
    if (index < 0) return null;
    const [entry] = this.entries.splice(index, 1);
    entry.expired = true;
    this.archive.push(entry);
    this.pruneArchive();
    this.prune();
    return entry;
  }

  /** 展开列表里的“全部”：活动条目 + 已到期的历史，新的在前。 */
  snapshot() {
    const active = this.entries.filter(entry => !entry.expired);
    const visible = active.slice(-this.visibleLimit);
    const folded = active.slice(0, Math.max(0, active.length - this.visibleLimit));
    const backlog = [...active, ...this.archive].sort((a, b) => b.at - a.at || b.seq - a.seq);
    return {
      active,
      visible,
      folded: folded.slice().reverse(),
      foldedCount: folded.length,
      backlog,
      archiveCount: this.archive.length,
    };
  }

  /** 历史面板里点 ×：彻底移除该条（活动条目则先按 expire 语义归档，再清掉）。
   *  与 expire 的区别：expire 是"到期"，仍留在历史里可查；remove 是用户主动抹掉。 */
  remove(seq) {
    const activeIndex = this.entries.findIndex(entry => entry.seq === seq);
    if (activeIndex >= 0) {
      const [entry] = this.entries.splice(activeIndex, 1);
      entry.expired = true;
      this.prune();
      return entry;
    }
    const archiveIndex = this.archive.findIndex(entry => entry.seq === seq);
    if (archiveIndex >= 0) return this.archive.splice(archiveIndex, 1)[0];
    return null;
  }

  clear() {
    this.entries = [];
    this.archive = [];
  }

  /** 活动条目也受总数约束：悬停/动作提示长时间不消失时不能无限堆。 */
  prune() {
    while (this.entries.length + this.archive.length > this.retainLimit) {
      if (this.archive.length) this.archive.shift();
      else this.entries.shift();
    }
  }

  pruneArchive() {
    const room = Math.max(1, this.retainLimit - this.entries.length);
    if (this.archive.length > room) this.archive.splice(0, this.archive.length - room);
  }
}
