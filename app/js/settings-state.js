import { api } from "./api.js";
import { store } from "./store.js";
import { toast } from "./ui.js";

let writes = Promise.resolve();
let sequence = 0;
const versions = new Map();
/** Serialize field patches; folder commands cannot be overwritten by unrelated UI changes. */
export function updateSettings(patch) {
  const values = structuredClone(patch);
  const version = ++sequence;
  Object.keys(values).forEach(key => versions.set(key, version));
  const acknowledged = key => key === "output_device" || key === "wasapi_exclusive";
  Object.entries(values).forEach(([key, value]) => { if (!acknowledged(key)) store.settings[key] = value; });
  writes = writes.catch(() => {}).then(() => api.patchSettings(values)).then(saved => {
    Object.keys(values).filter(key => versions.get(key) === version).forEach(key => { store.settings[key] = saved[key]; });
    document.dispatchEvent(new CustomEvent("settings-changed"));
    return saved;
  }).catch(async (e) => {
    try {
      const saved = await api.getSettings();
      const keys = Object.keys(values).filter(key => versions.get(key) === version);
      keys.forEach(key => { store.settings[key] = saved[key]; });
      document.dispatchEvent(new CustomEvent("settings-restored", { detail: { keys } }));
      // Match the running engine to the values restored in the UI.
      const restore = {
        volume: () => api.setVolume(saved.volume), muted: () => api.setMuted(saved.muted),
        mode: () => api.setMode(saved.mode), speed: () => api.setSpeed(saved.speed),
        crossfade_ms: () => api.setCrossfade(saved.crossfade_ms), gapless: () => api.setGapless(saved.gapless),
        viz_enabled: () => api.setVizEnabled(saved.viz_enabled),
      };
      const tasks = keys.filter(key => restore[key]).map(key => restore[key]());
      if (keys.some(key => key === "eq" || key === "eq_enabled")) tasks.push(api.setEq(store.settings.eq, store.settings.eq_enabled));
      await Promise.allSettled(tasks);
    } catch { /* Retain last visible value if the backend is unavailable. */ }
    const message = typeof e === "string" ? e : e?.message || String(e);
    // 输出设备/独占模式失败会自动回退并给出具体原因，避免笼统的“设置未保存”。
    const prefix = Object.keys(values).some(key => key === "output_device" || key === "wasapi_exclusive")
      ? "输出设置未生效" : "设置未保存";
    toast(`${prefix}：${message}`, "error");
    const error = new Error(message, { cause: e }); error.reported = true;
    throw error;
  });
  return writes;
}

export async function updateFolders(path, remove = false) {
  const folders = await (remove ? api.removeMusicFolder(path) : api.addMusicFolder(path));
  store.settings.music_folders = folders;
  document.dispatchEvent(new CustomEvent("folders-changed"));
  return folders;
}
