export class LyricFollow {
  // 手动浏览后回跟当前句的等待：4.5s 偏久，切歌/重开全屏页时明显感到“卡住不同步”。
  constructor(idleMs = 3000) {
    this.idleMs = idleMs;
    this.reset();
  }
  reset() {
    this.manual = false;
    this.lastInteraction = 0;
    this.wasPlaying = false;
    this.lastFollowed = -2;
  }
  browse(now) {
    this.manual = true;
    this.lastInteraction = now;
  }
  shouldFollow(playing, index, now) {
    if (playing && !this.wasPlaying && this.manual) this.lastInteraction = now;
    this.wasPlaying = playing;
    if (!playing || index < 0) return false;
    if (this.manual && now - this.lastInteraction < this.idleMs) return false;
    if (this.manual) {
      this.manual = false;
      this.lastFollowed = -2;
    }
    if (index === this.lastFollowed) return false;
    this.lastFollowed = index;
    return true;
  }
  follow() {
    this.manual = false;
    this.lastFollowed = -2;
  }
}
