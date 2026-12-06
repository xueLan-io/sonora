import { bindVolumePopover } from "./volume-popover.js";
import { $, $$ } from "./ui.js";
import { api, call } from "./api.js";
import { store } from "./store.js";
import { updateSettings } from "./settings-state.js";
import { desktopMenu, configureDesktop } from "./desktop-controls.js";
import { initPlaybackExperience } from "./playback-experience.js";
import { listeningModes } from "./listening-modes.js";
import { arrive, cancelCoverFlight } from "./motion.js";

const fullscreenModes = new Set(listeningModes.map(([mode]) => mode));
let modeAnimations = [];
/** 背景模式面板只显示设置里勾选的项（最多 6 项）；当前模式始终保留，避免落单。 */
export function syncBackgroundChoices() {
  const picked = store.settings?.background_modes;
  if (!Array.isArray(picked)) return;
  const allowed = new Set([...picked, store.settings?.fullscreen_mode]);
  $$("[data-fullscreen-choice]").forEach(button => {
    button.hidden = !allowed.has(button.dataset.fullscreenChoice);
  });
}
document.addEventListener("settings-changed", syncBackgroundChoices);
export function applyFullscreenMode(transition = false) {
  const mode = fullscreenModes.has(store.settings?.fullscreen_mode) ? store.settings.fullscreen_mode : "large";
  const full = $("#np-full");
  if (transition) cancelCoverFlight();
  modeAnimations.forEach(animation => animation.cancel());
  modeAnimations = [];
  full.dataset.fullscreenMode = mode;
  if (transition && !full.hidden && !store.settings?.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
    modeAnimations = [...full.querySelectorAll(".listening-cover,.listening-lyrics")].map((node, index) =>
      arrive(node, { duration: 280 + index * 70, dy: 0 }));
  }
  $$("[data-fullscreen-choice]").forEach(button => button.setAttribute("aria-pressed", String(button.dataset.fullscreenChoice === mode)));
  document.dispatchEvent(new CustomEvent("fullscreen-mode-changed"));
}
export function initPlayerExtras() {
  $$("[data-fullscreen-choice]").forEach(button => {
    const label = listeningModes.find(([mode]) => mode === button.dataset.fullscreenChoice)?.[1];
    if (label) { button.lastElementChild.textContent = label; button.setAttribute("aria-label", label); }
  });
  applyFullscreenMode();
  syncBackgroundChoices();
  $("#library-import-panel").addEventListener("click", event => {
    if (event.target.closest("button")) $("#library-import-panel").hidePopover();
  });
  $$("[data-fullscreen-choice]").forEach(button => button.addEventListener("click", async () => {
    const mode = button.dataset.fullscreenChoice;
    if (!fullscreenModes.has(mode)) return;
    store.settings.fullscreen_mode = mode;
    applyFullscreenMode(true);
    $("#npf-background-panel").hidePopover();
    try { await updateSettings({ fullscreen_mode: mode }); }
    catch { applyFullscreenMode(); }
  }));
  document.addEventListener("settings-restored", () => applyFullscreenMode());
  const desktopButtons = ["#btn-lyrics", "#npf-desktop-lyrics"];
  const paintDesktop = () => desktopButtons.forEach(id => $(id).setAttribute("aria-pressed", String(!!store.settings.desktop_lyrics?.enabled)));
  desktopButtons.forEach(id => {
    $(id).addEventListener("click", () => configureDesktop({ enabled: !store.settings.desktop_lyrics?.enabled }));
    $(id).addEventListener("contextmenu", event => { event.preventDefault(); desktopMenu(event); });
  });
  document.addEventListener("desktop-settings-changed", paintDesktop); paintDesktop();
  initPlaybackExperience();
  ["btn-mute", "npf-mute"].forEach((id, index) => {
    const trigger = $(`#${id}`), wrap = trigger.closest(".volume-control");
    const mute = async () => {
      const muted = !store.player?.muted;
      if (store.videoPlayback) { store.videoPlayback.element.muted = muted; return; }
      await call(api.setMuted, [muted]); await updateSettings({ muted });
    };
    bindVolumePopover(wrap, mute);
    const input = $(index ? "#npf-volume" : "#volume");
    input.addEventListener("input", () => paintVolume(Number(input.value)));
  });
  document.addEventListener("pointerdown", event => { if (!event.target.closest(".volume-control")) $$(".volume-control").forEach(wrap => { wrap.classList.remove("volume-open"); wrap.querySelector(".volume-trigger").setAttribute("aria-expanded", "false"); }); });
}
export function paintVolume(value) {
  const percent = `${Math.round(value * 100)}%`;
  ["#volume", "#npf-volume"].forEach(id => {
    const input = $(id); input.style.setProperty("--volume-fill", percent);
    if (document.activeElement !== input) input.value = value;
  });
  $("#volume-percent").textContent = percent; $("#npf-volume-percent").textContent = percent;
  ["#volume-mute-toggle", "#npf-volume-mute-toggle"].forEach(id => $(id).textContent = store.player?.muted ? "取消静音" : "静音");
}
