// 聆听健康：主窗接线。设置存 app_settings.listening_health，不动 redb 表。
import { toast } from "./ui.js";
import { api, setVolumeLimit } from "./api.js";
import { store } from "./store.js";
import {
  ListeningHealthClock, healthSettings, BREAK_REST_MS, SNOOZE_MS,
} from "./listening-health-clock.js";

export { DEFAULT_HEALTH, healthSettings } from "./listening-health-clock.js";

let clock = null;

export function initListeningHealth() {
  if (clock) return clock;
  const syncConfig = () => clock?.configure(store.settings);
  clock = new ListeningHealthClock({
    now: () => Date.now(),
    onVolumeLimit: limit => setVolumeLimit(limit),
    notify: (kind, detail) => {
      if (kind === "break") {
        toast(`已连续聆听 ${detail.minutes} 分钟，休息一下吧`, "info", 60000, [
          { label: "休息 5 分钟", primary: true, onclick: () => startRest() },
          { label: "稍后提醒", onclick: () => {
            clock.snooze();
            toast(`已在 ${Math.round(SNOOZE_MS / 60000)} 分钟后再次提醒`, "info", 4000);
          } },
        ]);
      } else if (kind === "high_volume") {
        toast("音量偏高，注意听力保护", "info", 6000);
      } else if (kind === "rest_end") {
        api.resume().catch(() => {});
      }
    },
  });
  syncConfig();
  document.addEventListener("playback-state", () => clock.observe(store.player));
  for (const event of ["settings-changed", "settings-restored", "listening-health-changed"])
    document.addEventListener(event, syncConfig);
  setInterval(() => clock.tick(), 1000);
  api.getPlayerState().then(state => clock.observe(state)).catch(() => {});
  return clock;
}

function startRest() {
  if (!clock || clock.restUntil) return;
  clock.startRest();
  api.pause().catch(() => {});
  toast(`休息中，${Math.round(BREAK_REST_MS / 60000)} 分钟后自动恢复`, "info", BREAK_REST_MS, [
    { label: "取消休息", onclick: () => {
      clock.cancelRest();
      toast("已取消休息", "info", 3000);
    } },
  ]);
}
