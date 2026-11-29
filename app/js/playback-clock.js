// One presentation clock for line selection and word painting. Duplicate IPC
// snapshots must not rewind the extrapolated clock across a lyric boundary.
export function createPlaybackClock(now = () => performance.now()) {
  let sample, position = 0, at = 0;
  const read = () => Math.min(sample?.duration_ms || Infinity, position + (sample?.playing ? Math.min(600, Math.max(0, now() - at)) * (sample.speed || 1) : 0));
  // 距离呈现时钟走到 positionMs 还有多少毫秒：不封顶的外插（read() 的 600ms 上限
  // 只防漂移，调度视野可以更长），暂停或不可达返回 Infinity。目标已过返回负数。
  const msUntil = target => {
    if (!sample?.playing || !Number.isFinite(target)) return Infinity;
    return (target - position - Math.max(0, now() - at) * (sample.speed || 1)) / (sample.speed || 1);
  };
  return {
    read,
    msUntil,
    sync(next, discontinuity = false) {
      const value = next.position_ms || 0;
      if (!discontinuity && sample && next.track?.id === sample.track?.id && value === sample.position_ms && next.playing === sample.playing && next.speed === sample.speed) return read();
      const estimated = read();
      const continuous = !discontinuity && sample && next.track?.id === sample.track?.id && sample.playing && next.playing && Math.abs(value - estimated) < 800 && !(value < 150 && sample.position_ms > 800);
      position = continuous ? Math.max(value, estimated) : value;
      at = now(); sample = { ...next };
      return position;
    },
  };
}
