// 均衡器视图：十段滑杆 + 曲线下拉 + 播放选项（淡入淡出/无缝/变速/AB/睡眠）

import { api, call, newUuid } from "../api.js";
import { $, el, toast, promptDialog, confirmDialog, rejectDialog, openModal, closeModal } from "../ui.js";
import { store } from "../store.js";
import { updateSettings } from "../settings-state.js";
import { navigate } from "../main.js";
import { DEVICE_LABELS } from "../eq-device-visual.js";
import {
  CUSTOM_ID, NAME_LIMIT, byName, findProfile, isDeviceProfile, mergeProfiles, newProfile,
  normalizeGains, profileKind, selectionState, uniqueName, userProfileId, userProfiles,
} from "../eq-profiles.js";

/** 会让本页重新同步的设置键。 */
const EQ_KEYS = ["eq", "eq_enabled", "active_eq", "eq_profiles"];
/** 内置通用曲线的说明文字，按曲线 id 索引。 */
const BUILTIN_DESCRIPTIONS = {
  "builtin:u:flat": "保留录音原本的频率平衡。",
  "builtin:u:bass-boost": "62–125 Hz 提升 5–5.5 dB，250 Hz 适度回收，保留低频力度并减少浑浊。",
  "builtin:u:treble-boost": "8–16 kHz 提升 4.5–5 dB，让空气感与细节更清楚。",
  "builtin:u:rock": "低频与 2–4 kHz 明显提升，中低频回收，强化鼓点、吉他和穿透力。",
  "builtin:u:pop": "1–4 kHz 提升清晰度，低频增加弹性，250–500 Hz 适度衰减。",
  "builtin:u:vocal": "突出中频人声，适度收敛两端频率。",
  "builtin:u:jazz": "温暖低频与明亮高频，保留乐器中频层次。",
  "builtin:u:classical": "柔和的两端提升，适度收回中低频厚度。",
  "builtin:u:headphones": "温和补充低频与存在感，长时间聆听更均衡。",
};

let gains = normalizeGains(null);
let freqs = [];
/** 内置曲线目录 { universal, device }；玩家曲线读 settings.eq_profiles。 */
let catalog = { universal: [], device: [] };
let eqEnabled = true;
/** 下拉上次构建时的曲线清单签名：变了才重建选项。 */
let optionsSig = "";
/** 上次与设置对齐过的 (eq, eq_enabled, active_eq)；不同即外部改动（自动匹配、设备页应用、回滚）。 */
let syncedSig = "";

const settingsSig = () => {
  const settings = store.settings ?? {};
  return `${normalizeGains(settings.eq).join(",")}\u0000${settings.eq_enabled ?? true}\u0000${settings.active_eq ?? ""}`;
};
const profileListSig = () => JSON.stringify([catalog, userProfiles(store.settings)]);
/** 对话框里的动作按钮：执行期间禁用，成功后关闭；失败时保持打开。 */
function actionButton(label, primary, run) {
  return el("button", {
    class: primary ? "btn primary" : "btn",
    onclick: async (event) => {
      const button = event.currentTarget;
      button.disabled = true;
      try {
        await run();
        if (button.isConnected) closeModal();
      } catch (error) {
        if (!error.reported) toast(String(error), "error");
        button.disabled = false;
      }
    },
  }, label);
}

export const equalizerView = {
  async init() {
    [freqs, catalog] = await Promise.all([api.eqFrequencies(), api.eqCatalog()]);
    // 先建滑杆和下拉，再采用设置里的值：同步选中态时要改写下拉里的“自定义”一项。
    buildSliders();
    buildPresets();
    adoptFromStore();
    $("#eq-preset").addEventListener("change", onPresetChange);
    $("#eq-save-preset-btn").addEventListener("click", savePreset);
    $("#eq-delete-preset-btn").addEventListener("click", deletePreset);
    $("#eq-import-preset-btn").addEventListener("click", importPresets);
    $("#eq-export-preset-btn").addEventListener("click", exportPresets);
    const onSettingsEvent = (resync) => () => syncFromStore(resync);
    document.addEventListener("settings-changed", onSettingsEvent(true));
    new ResizeObserver(drawCurve).observe($("#eq-curve"));
    document.addEventListener("theme-changed", drawCurve);
    document.addEventListener("settings-restored", (event) => {
      const keys = event.detail.keys;
      // 失败回滚：settings-state 已把引擎对回保存值，这里只同步界面。
      if (keys.some((key) => EQ_KEYS.includes(key))) syncFromStore(false);
      if (keys.includes("crossfade_ms")) {
        $("#crossfade").value = String(store.settings.crossfade_ms / 1000);
        updateCrossfadeLabel($("#crossfade").value);
      }
      if (keys.includes("speed")) {
        $("#speed").value = String(store.settings.speed); updateSpeedLabel($("#speed").value);
      }
      if (keys.includes("gapless")) $("#gapless").checked = store.settings.gapless;
    });

    $("#eq-enabled").checked = eqEnabled;
    $("#eq-enabled").addEventListener("change", (e) => {
      eqEnabled = e.target.checked;
      applyEq();
    });
    // 二级页：按具体设备保存/应用独立的十段 EQ
    $("#eq-devices-btn").addEventListener("click", () => navigate("eq-devices"));

    // 交叉淡入
    const cf = $("#crossfade");
    cf.value = String((store.settings?.crossfade_ms ?? 0) / 1000);
    updateCrossfadeLabel(cf.value);
    cf.addEventListener("input", () => updateCrossfadeLabel(cf.value));
    cf.addEventListener("change", () => {
      call(api.setCrossfade, [Math.round(Number(cf.value) * 1000)], null);
      persistSettings({ crossfade_ms: Math.round(Number(cf.value) * 1000) });
    });

    // 无缝播放
    const gl = $("#gapless");
    gl.checked = store.settings?.gapless ?? true;
    gl.addEventListener("change", () => {
      call(api.setGapless, [gl.checked], null);
      persistSettings({ gapless: gl.checked });
    });

    // 变速
    const sp = $("#speed");
    sp.value = String(store.settings?.speed ?? 1);
    updateSpeedLabel(sp.value);
    sp.addEventListener("input", () => updateSpeedLabel(sp.value));
    sp.addEventListener("change", () => {
      const v = Number(sp.value);
      call(api.setSpeed, [v], null);
      persistSettings({ speed: v });
    });

    // AB 循环
    $("#btn-mark-a").addEventListener("click", async () => {
      const a = await call(api.markAbA, [], (m) => toast(m, "error"));
      abA = a;
      abB = null;
      updateAbStatus();
    });
    $("#btn-mark-b").addEventListener("click", async () => {
      const [a, b] = await call(api.markAbB, [], (m) => toast(m, "error"));
      abA = a; abB = b;
      call(api.setAbLoop, [[a, b]], (m) => toast(m, "error"));
      updateAbStatus();
      toast(`AB 区间：${(a / 1000).toFixed(1)}s - ${(b / 1000).toFixed(1)}s`);
    });
    $("#btn-clear-ab").addEventListener("click", () => {
      abA = null; abB = null;
      call(api.setAbLoop, [null], null);
      updateAbStatus();
    });

    // 睡眠定时
    $("#sleep-timer").addEventListener("change", (e) => {
      const v = e.target.value;
      if (!v) {
        call(api.setSleepTimer, [null], null);
        $("#sleep-status").textContent = "";
        return;
      }
      const seconds = Number(v) * 60;
      call(api.setSleepTimer, [seconds], (m) => toast(m, "error"));
      $("#sleep-status").textContent = `${v} 分钟后暂停`;
    });
  },

  refresh() {
    drawCurve();
    if (store.player) {
      $("#crossfade").value = String((store.player.crossfade_ms ?? 0) / 1000);
      updateCrossfadeLabel($("#crossfade").value);
      $("#speed").value = String(store.player.speed ?? 1);
      updateSpeedLabel($("#speed").value);
      if (store.player.ab_loop) {
        abA = store.player.ab_loop[0];
        abB = store.player.ab_loop[1];
        updateAbStatus();
      }
    }
  },
};

let abA = null;
let abB = null;

function updateAbStatus() {
  const s = $("#ab-status");
  if (abA !== null && abB !== null && abB > abA) {
    s.textContent = `${(abA / 1000).toFixed(1)}s → ${(abB / 1000).toFixed(1)}s`;
    s.classList.remove("muted");
  } else {
    s.textContent = "未设置";
    s.classList.add("muted");
  }
}

function updateCrossfadeLabel(v) {
  const n = Number(v);
  $("#crossfade-value").textContent = n <= 0 ? "关闭" : `${n.toFixed(1)} 秒`;
}

function updateSpeedLabel(v) {
  $("#speed-value").textContent = `${Number(v).toFixed(2)}×`;
}

/** 采用设置里的 EQ：增益、总开关与当前曲线一起对齐。 */
function adoptFromStore() {
  if (!store.settings) return;
  gains = normalizeGains(store.settings.eq);
  eqEnabled = store.settings.eq_enabled ?? true;
  syncedSig = settingsSig();
  $("#eq-enabled").checked = eqEnabled;
  syncSliders();
}

/** 曲线清单变了就重建下拉；(eq, active_eq) 被外部改动就采用设置里的值。 */
function syncFromStore(resync) {
  if (profileListSig() !== optionsSig) buildPresets();
  if (settingsSig() === syncedSig) return;
  adoptFromStore();
  // 自动匹配、设备页应用等外部改动已由引擎落地；补发一次，覆盖与在途补丁交错的情形。
  if (resync) call(api.setEq, [gains, eqEnabled], null);
}

/** 下拉：自定义 + 三组（内置 / 我的预设 / 设备曲线），值为稳定的曲线 id。 */
function buildPresets() {
  const sel = $("#eq-preset");
  const users = userProfiles(store.settings);
  const groups = [
    ["内置", catalog.universal],
    ["我的预设", users.filter((profile) => !isDeviceProfile(profile)).sort(byName)],
    ["设备曲线", [...catalog.device, ...users.filter(isDeviceProfile).sort(byName)]],
  ];
  sel.innerHTML = "";
  sel.append(el("option", { value: CUSTOM_ID }, "自定义"));
  for (const [label, profiles] of groups) {
    if (!profiles.length) continue;
    const group = el("optgroup", { label });
    for (const profile of profiles) group.append(el("option", { value: profile.id }, profile.name));
    sel.append(group);
  }
  optionsSig = profileListSig();
  syncSelection();
}

/** 下拉选中项、删除按钮与说明文字都由 active_eq 与当前增益推导，不反查“像哪条曲线”。 */
function syncSelection() {
  const sel = $("#eq-preset");
  const state = selectionState(store.settings, catalog);
  const custom = sel.querySelector(`option[value="${CUSTOM_ID}"]`);
  if (custom) custom.textContent = state.customLabel;
  sel.value = state.kind === "profile" ? state.profile.id : CUSTOM_ID;
  // 当前曲线已不在列表里（例如刚被删除）时退回“自定义”一项。
  if (sel.selectedIndex < 0) sel.value = CUSTOM_ID;
  const deletable = state.profile?.source === "user";
  $("#eq-delete-preset-btn").disabled = !deletable;
  // 删除的对象跟着当前曲线走：预设与设备曲线共用一个按钮，文字要说实话。
  $("#eq-delete-preset-btn").textContent = deletable && isDeviceProfile(state.profile) ? "删除曲线" : "删除预设";
  drawCurve();
  updateDescription(state);
}

function onPresetChange(event) {
  const id = event.target.value;
  if (id === CUSTOM_ID) {
    // 选回“自定义”：只解除与曲线的关联，当前增益原样保留。
    if (store.settings.active_eq != null) persistSettings({ active_eq: null });
    syncSelection();
    return;
  }
  const profile = findProfile(id, store.settings, catalog);
  if (!profile) { syncSelection(); return; }
  gains = normalizeGains(profile.gains);
  // 滑杆必须跟着曲线走：之后的按键与拖动都以滑杆当前值为起点。
  syncSliders();
  applyEq({ active_eq: profile.id });
}

function buildSliders() {
  const wrap = $("#eq-sliders");
  const labels = $("#eq-labels");
  wrap.innerHTML = "";
  labels.innerHTML = "";
  freqs.forEach((f, i) => {
    const value = el("span", { class: "eq-gain-value", id: `eq-val-${i}` }, "0.0");
    const slider = el("input", {
      type: "range",
      min: "-12",
      max: "12",
      step: "0.5",
      value: String(gains[i] ?? 0),
      "aria-label": `${f} Hz 增益（dB）`,
    });
    slider.addEventListener("input", () => {
      gains[i] = Number(slider.value);
      value.textContent = `${Number(slider.value).toFixed(1)}`;
      drawCurve();
      scheduleApply();
    });
    wrap.append(el("div", { class: "eq-band" }, value, slider));
    const label = f >= 1000 ? `${(f / 1000).toFixed(f % 1000 === 0 ? 0 : 1)}k` : String(f);
    labels.append(el("span", {}, label));
  });
}

function syncSliders() {
  freqs.forEach((_, i) => {
    const slider = $(`#eq-sliders .eq-band:nth-child(${i + 1}) input`);
    if (slider) slider.value = String(gains[i]);
    const value = $(`#eq-val-${i}`);
    if (value) value.textContent = gains[i].toFixed(1);
  });
  syncSelection();
}

function updateDescription({ kind, profile }) {
  let text;
  if (kind === "custom") text = "自定义：拖动十个频段，调整范围为 −12 至 +12 dB。";
  else if (kind === "modified") text = `在「${profile.name}」的基础上手动调整过。`;
  else if (profile.source === "builtin") text = BUILTIN_DESCRIPTIONS[profile.id] ?? "";
  else if (isDeviceProfile(profile)) text = `设备曲线「${profile.name}」：为${DEVICE_LABELS[profileKind(profile)]}调校的十段增益。`;
  else text = `我的预设「${profile.name}」：十段自定义增益。`;
  $("#eq-description").textContent = text + " 增益提升时自动预留音量余量，减少削波。";
}

function drawCurve() {
  const canvas = $("#eq-curve"), rect=canvas.getBoundingClientRect();
  if (!rect.width) return;
  const dpr=devicePixelRatio || 1;
  canvas.width=Math.round(rect.width*dpr); canvas.height=Math.round(rect.height*dpr);
  const ctx=canvas.getContext("2d");ctx.scale(dpr,dpr);
  const style=getComputedStyle(canvas), w=rect.width,h=rect.height;
  const x=i=>28+i*(w-42)/9,y=g=>h/2-g*(h-18)/24;
  ctx.strokeStyle=style.getPropertyValue("--border");ctx.lineWidth=1;
  for(const gain of [-12,0,12]){ctx.beginPath();ctx.moveTo(24,y(gain));ctx.lineTo(w,y(gain));ctx.stroke();}
  ctx.font="10px Segoe UI";ctx.fillStyle=style.getPropertyValue("--text-secondary");
  for(const gain of [-12,0,12])ctx.fillText(String(gain),0,y(gain)+3);
  ctx.strokeStyle=style.getPropertyValue("--primary");ctx.lineWidth=2;
  ctx.beginPath();gains.forEach((gain,i)=>i?ctx.lineTo(x(i),y(gain)):ctx.moveTo(x(i),y(gain)));ctx.stroke();
  ctx.fillStyle=style.getPropertyValue("--primary");gains.forEach((gain,i)=>{ctx.beginPath();ctx.arc(x(i),y(gain),3,0,Math.PI*2);ctx.fill();});
}

let applyTimer = null;
function scheduleApply() {
  clearTimeout(applyTimer);
  applyTimer = setTimeout(applyEq, 60);
}

/** 把当前增益交给引擎并写入设置；拖滑杆只带 eq，不解除 active_eq。 */
function applyEq(patch = {}) {
  call(api.setEq, [gains, eqEnabled], (m) => toast(m, "error"));
  persistSettings({ eq: [...gains], eq_enabled: eqEnabled, ...patch });
}

/** EQ input is already throttled; register every patch before any rollback. */
function persistSettings(patch) {
  if (!store.settings) return;
  updateSettings(patch).catch(() => {});
  syncedSig = settingsSig();
  syncSelection();
}

async function savePreset() {
  const presets = () => userProfiles(store.settings).filter((profile) => !isDeviceProfile(profile));
  const current = presets();
  promptDialog("保存预设", "预设名称", "", async (name) => {
    if ([...name].length > NAME_LIMIT) rejectDialog(`预设名称不能超过 ${NAME_LIMIT} 个字符`);
    if (current.some((profile) => profile.name === name)) rejectDialog("已存在同名预设，请换一个名称");
    const profile = newProfile({
      id: userProfileId("universal", await newUuid()), name, scope: "universal", gains,
    });
    await updateSettings({ eq_profiles: [...userProfiles(store.settings), profile], active_eq: profile.id });
    toast(`已保存预设「${name}」`);
  }, "例如：夜间人声");
}

function deletePreset() {
  const { profile } = selectionState(store.settings, catalog);
  if (profile?.source !== "user") return;
  const noun = isDeviceProfile(profile) ? "设备曲线" : "预设";
  confirmDialog(`删除${noun}`, `删除「${profile.name}」？当前正在播放的增益保持不变。`, async () => {
    const patch = { eq_profiles: userProfiles(store.settings).filter((item) => item.id !== profile.id) };
    if (store.settings.active_eq === profile.id) patch.active_eq = null;
    await updateSettings(patch);
    toast(`已删除${noun}「${profile.name}」`);
  }, "删除");
}

async function exportPresets() {
  const users = userProfiles(store.settings);
  if (!users.length) { toast("还没有可导出的自定义预设或设备曲线", "error"); return; }
  try {
    const saved = await call(api.exportEqPresets, [users], null);
    if (saved) toast(`已导出 ${users.length} 条曲线到 ${saved}`, "info", 6000);
  } catch { /* call 已经给出失败提示 */ }
}

const countText = (list) => {
  const device = list.filter(isDeviceProfile).length;
  const universal = list.length - device;
  return [universal && `${universal} 条预设`, device && `${device} 条设备曲线`].filter(Boolean).join("、");
};

async function importPresets() {
  let imported;
  try {
    imported = await call(api.importEqPresets, [], (message) => toast(message, "error"));
  } catch { return; /* call 已经给出失败提示 */ }
  const incoming = imported?.profiles ?? [];
  if (!incoming.length) return;
  const existing = userProfiles(store.settings);
  const { added, conflicts } = mergeProfiles(existing, incoming);
  if (!added.length && !conflicts.length) { toast("文件里的曲线都已存在，无需导入"); return; }
  const commit = (profiles, message) =>
    updateSettings({ eq_profiles: profiles }).then(() => toast(message));
  const importedText = added.length ? `已导入 ${countText(added)}` : "没有新增曲线";

  // 没有冲突：直接按 id 追加。同名不再是覆盖条件——id 不同就是两条曲线。
  if (!conflicts.length) {
    commit([...existing, ...added], `已导入 ${countText(added)}`).catch(() => {});
    return;
  }

  // 同 id 但内容不同：让用户决定，不做静默覆盖。
  const overwrite = async () => {
    const { merged } = mergeProfiles(existing, incoming, { overwrite: true });
    await commit(merged, `${importedText}，覆盖 ${conflicts.length} 条同 ID 曲线`);
  };
  const keepBoth = async () => {
    // 保留两者：冲突的导入曲线另存为新曲线（新 id + 不重名的名字）。
    const kept = [...existing, ...added];
    for (const profile of conflicts) {
      const taken = kept.filter((item) => item.scope === profile.scope).map((item) => item.name);
      kept.push({ ...profile, id: userProfileId(profile.scope, await newUuid()), name: uniqueName(profile.name, taken, "（导入）") });
    }
    await commit(kept, `${importedText}，${conflicts.length} 条冲突曲线另存为新曲线`);
  };
  const names = conflicts.map((profile) => profile.name).join("、");
  openModal("导入 EQ 曲线", el("div", {},
    el("p", { style: "font-size:13px;line-height:1.6" },
      `${added.length ? `文件里有 ${countText(added)}是本机没有的。` : ""}${conflicts.length} 条曲线与本机同 ID 但内容不同：${names}。`),
    el("p", { class: "muted", style: "font-size:12px;line-height:1.6" },
      "「覆盖并导入」用导入的版本替换本机版本，无法恢复；「保留两者」把导入的曲线另存为新曲线。"),
    el("div", { class: "modal-actions" },
      el("button", { class: "btn", onclick: closeModal }, "取消"),
      actionButton("保留两者", false, keepBoth),
      actionButton("覆盖并导入", true, overwrite),
    ),
  ));
}
