// State delivery must never wait for statistics, artwork or library refreshes.
export function createPlayerSync({ read, render, onTrack, onError = () => {}, timeoutMs = 2500, abandonMs = 10000 }) {
  let epoch = 0, track, pending = false, revision = 0, renderedRevision = 0;
  // Tauri invoke has no cancellation API: replies lost while a WebView2 is
  // suspended never settle, so a bare counter would wedge the watchdog at its
  // backlog limit forever. Track each read by issue time and abandon stale ones.
  const inflight = new Map();
  const health = { polls: 0, events: 0, timeouts: 0, stale: 0, duplicates: 0, abandoned: 0, lastReadAt: 0, lastEventAt: 0, lastRenderAt: 0, lastTrack: null, failures: [] };
  const failure = error => {
    health.failures.push({ at: Date.now(), message: String(error?.message || error) });
    health.failures = health.failures.slice(-12);
  };
  const deliver = state => {
    if (!state) return;
    // Events and reads use the same engine publication revision, independent of
    // when WebView/IPC finally delivers them. Equal revisions may retry rendering.
    if (state.revision > 0 && state.revision < revision) { health.stale++; return; }
    // 同一版本已经成功渲染过就不再重算：暂停/空闲时推送与轮询带回来的是同一份状态。
    if (state.revision > 0 && state.revision === revision && state.revision === renderedRevision) { health.duplicates++; return; }
    if (state.revision > 0) revision = state.revision;
    render(state);
    renderedRevision = state.revision;
    health.lastRenderAt = Date.now(); health.lastTrack = state.track?.id ?? null;
    const id = state.track?.id;
    if (id !== track) {
      track = id;
      if (id) Promise.resolve().then(() => onTrack?.(id)).catch(onError);
    }
  };
  return {
    push(state) {
      ++epoch; health.events++; health.lastEventAt = Date.now();
      try { deliver(state); } catch (error) { failure(error); throw error; }
    },
    diagnostics() { return { ...health, failures: [...health.failures], revision, pending, outstanding: inflight.size }; },
    async poll() {
      if (pending) return;
      // Permit one lost reply plus one recovery read, but never accumulate an
      // unlimited IPC callback backlog. Replies that stay unsettled past the
      // abandon deadline are dropped so a fresh read can still get through;
      // a late reply simply deletes an already-removed token.
      if (inflight.size >= 2) {
        const now = Date.now();
        for (const [token, at] of inflight)
          if (now - at > abandonMs) { inflight.delete(token); health.abandoned++; }
        if (inflight.size >= 2) {
          const error = Error("播放状态请求未返回，等待连接恢复"); failure(error); throw error;
        }
      }
      pending = true;
      const requestedAt = epoch;
      let timer;
      try {
        health.polls++;
        const token = Symbol();
        inflight.set(token, Date.now());
        const request = Promise.resolve().then(read).finally(() => inflight.delete(token));
        const state = await Promise.race([request, new Promise((_, reject) => {
          timer = setTimeout(() => { health.timeouts++; reject(Error("播放状态读取超时")); }, timeoutMs);
        })]);
        health.lastReadAt = Date.now();
        // Keep the epoch fallback for older/unversioned states only.
        if (state?.revision > 0 || epoch === requestedAt) deliver(state);
      } catch (error) { failure(error); throw error; }
      finally { clearTimeout(timer); pending = false; }
    },
  };
}
