// 聆听健康计时内核：无 DOM / Tauri 依赖，便于单测。
// 原则：不打断播放、不擅自改音量；到点等当前歌播完或用户暂停时才弹提醒。

export const DEFAULT_HEALTH = Object.freeze({
  break_minutes: 60, // 0=关闭；可选 30 / 45 / 60 / 90
  high_volume_alert: true,
  volume_cap_enabled: false,
  volume_cap: 0.85,
});

export const PAUSE_RESET_MS = 2 * 60 * 1000;   // 暂停超过 2 分钟视为已休息，重置连续计时
export const BREAK_REST_MS = 5 * 60 * 1000;    // 「休息 5 分钟」
export const SNOOZE_MS = 15 * 60 * 1000;       // 「稍后提醒」延后 15 分钟
export const HIGH_VOLUME_THRESHOLD = 0.8;
export const HIGH_VOLUME_MS = 3 * 60 * 1000;   // >80% 连续 3 分钟只提示一次
export const TICK_MS = 1000;

export function healthSettings(settings) {
  return { ...DEFAULT_HEALTH, ...(settings?.listening_health || {}) };
}

export class ListeningHealthClock {
  constructor({ now = () => Date.now(), notify = () => {}, onVolumeLimit = () => {} } = {}) {
    this.now = now;
    this.notify = notify;
    this.onVolumeLimit = onVolumeLimit;
    this.config = { ...DEFAULT_HEALTH };
    this.state = null;
    this.listeningMs = 0;
    this.pausedSince = null;
    this.highVolumeMs = 0;
    this.highVolumeAlerted = false;
    this.pendingBreak = false;
    this.reminderTrackId = null;
    this.snoozeUntil = null;
    this.restUntil = null;
  }

  configure(raw) {
    this.config = healthSettings(raw);
    this.onVolumeLimit(this.config.volume_cap_enabled ? this.config.volume_cap : 1);
  }

  get trackId() {
    return this.state?.track?.id ?? null;
  }

  /** 播放状态变化（由 playback-state 事件驱动）。 */
  observe(state) {
    this.state = state;
    const now = this.now();
    if (this._tickRest(now)) return;
    if (!state?.playing) {
      this._tickPause(now);
      return;
    }
    this.pausedSince = null;
    if (this.pendingBreak && this.trackId !== this.reminderTrackId) {
      this._emitBreak();
    } else {
      this._checkSnooze(now);
    }
  }

  /** 每秒一次：累计聆听与高音量时长，阈值到了只标记 pendingBreak，不立刻打扰。 */
  tick() {
    const now = this.now();
    if (this._tickRest(now)) return;
    if (!this.state?.playing) {
      this._tickPause(now);
      return;
    }
    this.pausedSince = null;
    this._checkSnooze(now);
    this.listeningMs += TICK_MS;
    const minutes = this.config.break_minutes;
    if (minutes > 0 && !this.pendingBreak && !this.snoozeUntil
      && this.listeningMs >= minutes * 60000) {
      this.pendingBreak = true;
      this.reminderTrackId = this.trackId;
    }
    const loud = this.config.high_volume_alert
      && (this.state.volume ?? 0) > HIGH_VOLUME_THRESHOLD
      && !this.state.muted;
    if (loud) {
      this.highVolumeMs += TICK_MS;
      if (this.highVolumeMs >= HIGH_VOLUME_MS && !this.highVolumeAlerted) {
        this.highVolumeAlerted = true;
        this.notify("high_volume");
      }
    } else {
      this.highVolumeMs = 0;
      this.highVolumeAlerted = false;
    }
  }

  _checkSnooze(now) {
    if (this.snoozeUntil && now >= this.snoozeUntil) {
      this.snoozeUntil = null;
      this.pendingBreak = true;
      this.reminderTrackId = this.trackId;
    }
  }

  _tickRest(now) {
    if (!this.restUntil) return false;
    if (this.state?.playing) {
      this.cancelRest();
      return false;
    }
    if (now >= this.restUntil) {
      this.restUntil = null;
      this.pausedSince = null;
      this._resetCycle();
      this.notify("rest_end");
    }
    return true;
  }

  _tickPause(now) {
    if (this.pendingBreak) this._emitBreak();
    if (this.pausedSince === null) this.pausedSince = now;
    else if (now - this.pausedSince > PAUSE_RESET_MS) {
      this._resetCycle();
      this.pausedSince = null;
    }
  }

  _resetCycle() {
    this.listeningMs = 0;
    this.highVolumeMs = 0;
    this.highVolumeAlerted = false;
    this.pendingBreak = false;
    this.snoozeUntil = null;
  }

  _emitBreak() {
    const minutes = this.config.break_minutes;
    this.pendingBreak = false;
    this.listeningMs = 0;
    this.notify("break", { minutes });
  }

  startRest() {
    this.restUntil = this.now() + BREAK_REST_MS;
    this.pendingBreak = false;
    this.snoozeUntil = null;
    this._resetCycle();
  }

  cancelRest() {
    this.restUntil = null;
    this.pausedSince = null;
  }

  snooze() {
    this.pendingBreak = false;
    this.snoozeUntil = this.now() + SNOOZE_MS;
    this.listeningMs = 0;
  }
}
