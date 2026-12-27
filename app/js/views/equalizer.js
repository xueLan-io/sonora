// 均衡器视图：十段滑杆 + 曲线下拉 + 播放选项（淡入淡出/无缝/变速/AB/睡眠）

import { api, call, newUuid } from "../api.js";
import { $, el, toast, promptDialog, confirmDialog, rejectDialog, openModal, closeModal } from "../ui.js";
import { store } from "../store.js";
import { updateSettings } from "../settings-state.js";
import { navigate } from "../main.js";
import { DEVICE_LABELS } from "../eq-device-visual.js";
import {
  CUSTOM_ID, KEYWORD_LIMIT, NAME_LIMIT, byName, findProfile, isDeviceProfile, mergeProfiles,
  newProfile, normalizeGains, parseKeywords, profileKind, selectionState, uniqueName,
  userProfileId, userProfiles,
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
/** 当前生效的 AutoEq 型号曲线（不随 eq_catalog 全量下发，按 active_eq 单独取回缓存）。 */
const AUTOEq_ID_PREFIX = "builtin:d:ae-";
const autoeqCache = new Map();
let autoeqActive = null;
let autoeqPending = "";
let ready = false;
/** 目录 + 当前 AutoEq 曲线合成视图，供下拉选中态与查找使用。 */
const viewCatalog = () => ({
  universal: catalog.universal,
  device: autoeqActive ? [...catalog.device, autoeqActive] : catalog.device,
});
/** active_eq 指向 AutoEq 型号时取回并纳入下拉；切走后移出。 */
function syncAutoeq() {
  const id = store.settings?.active_eq ?? null;
  const want = typeof id === "string" && id.startsWith(AUTOEq_ID_PREFIX) ? id : null;
  if (!want) {
    if (autoeqActive) { autoeqActive = null; optionsSig = ""; }
    return;
  }
  if (autoeqActive?.id === want) return;
  if (autoeqCache.has(want)) {
    autoeqActive = autoeqCache.get(want);
    optionsSig = "";
    return;
  }
  if (autoeqPending === want) return;
  autoeqPending = want;
  api.eqAutoeqProfile(want).then((profile) => {
    if (!profile) return;
    autoeqCache.set(want, profile);
    if ((store.settings?.active_eq ?? null) === want) {
      autoeqActive = profile;
      optionsSig = "";
      if (ready && profileListSig() !== optionsSig) buildPresets();
    }
  }).catch(() => {}).finally(() => {
    if (autoeqPending === want) autoeqPending = "";
  });
}

const settingsSig = () => {
  const settings = store.settings ?? {};
  return `${normalizeGains(settings.eq).join(",")}\u0000${settings.eq_enabled ?? true}\u0000${settings.active_eq ?? ""}`;
};
const profileListSig = () => JSON.stringify([catalog, autoeqActive, userProfiles(store.settings)]);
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
    syncAutoeq();
    buildPresets();
    adoptFromStore();
    ready = true;
    initAutoEqSearch();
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
  syncAutoeq();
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
  const view = viewCatalog();
  const groups = [
    ["内置", view.universal],
    ["我的预设", users.filter((profile) => !isDeviceProfile(profile)).sort(byName)],
    ["设备曲线", [...view.device, ...users.filter(isDeviceProfile).sort(byName)]],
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
  const state = selectionState(store.settings, viewCatalog());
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
  const profile = findProfile(id, store.settings, viewCatalog());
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
      step: "0.1",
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
  else if (profile.source === "builtin" && profile.id.startsWith(AUTOEq_ID_PREFIX)) text = profile.note;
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
  const users = () => userProfiles(store.settings);
  const nameInput = el("input", {
    id: "eq-save-name", type: "text", placeholder: "例如：夜间人声 / AirPods Pro",
    maxlength: String(NAME_LIMIT), autocomplete: "off",
  });
  const scopeSel = el("select", { id: "eq-save-scope" },
    el("option", { value: "universal" }, "通用预设（所有设备共用）"),
    el("option", { value: "device" }, "设备曲线（按输出设备匹配）"),
  );
  const kindSel = el("select", { id: "eq-save-kind" },
    ...Object.entries(DEVICE_LABELS).map(([value, label]) => el("option", { value }, label)),
  );
  const kwInput = el("input", {
    id: "eq-save-keywords", type: "text", autocomplete: "off",
    placeholder: "输出设备名包含这些词时自动套用，逗号分隔",
  });
  const deviceRow = el("div", { class: "form-row" }, el("label", { for: "eq-save-kind" }, "设备外形"), kindSel);
  const kwRow = el("div", { class: "form-row" }, el("label", { for: "eq-save-keywords" }, "匹配关键词"), kwInput);
  const hint = el("p", { class: "muted", style: "font-size:12px;line-height:1.6" },
    "通用预设不参与设备自动匹配；设备曲线按匹配关键词命中输出设备名时自动套用，可在「设备 EQ」页继续精调。");
  const syncScope = () => {
    const device = scopeSel.value === "device";
    deviceRow.hidden = !device;
    kwRow.hidden = !device;
  };
  scopeSel.addEventListener("change", syncScope);
  // 当前生效的已是设备曲线时默认存成设备曲线
  if (isDeviceProfile(selectionState(store.settings, viewCatalog()).profile)) scopeSel.value = "device";
  syncScope();
  const submit = async (button) => {
    const name = nameInput.value.trim();
    const existing = users().filter((item) => (item.scope === "device") === (scopeSel.value === "device"));
    const fail = (message, focus) => { toast(message, "error"); focus?.focus(); button.disabled = false; };
    if (!name) return fail("请先填写曲线名称", nameInput);
    if ([...name].length > NAME_LIMIT) return fail(`曲线名称不能超过 ${NAME_LIMIT} 个字符`, nameInput);
    if (existing.some((item) => item.name === name)) return fail("已存在同名曲线，请换一个名称", nameInput);
    const scope = scopeSel.value;
    const keywords = scope === "device" ? parseKeywords(kwInput.value) : [];
    if (keywords.length > KEYWORD_LIMIT) return fail(`匹配关键词最多 ${KEYWORD_LIMIT} 个`, kwInput);
    button.disabled = true;
    try {
      const profile = newProfile({
        id: userProfileId(scope, await newUuid()), name, scope, gains,
        kind: scope === "device" ? kindSel.value : undefined, matchNames: keywords,
      });
      await updateSettings({ eq_profiles: [...users(), profile], active_eq: profile.id });
      closeModal();
      toast(scope === "device" ? `已保存设备曲线「${name}」` : `已保存预设「${name}」`);
    } catch (error) {
      if (!error.reported) toast(String(error), "error");
      button.disabled = false;
    }
  };
  const saveButton = el("button", { class: "btn primary", type: "button", onclick: (event) => submit(event.currentTarget) }, "保存");
  const body = el("div", {},
    el("div", { class: "form-row" }, el("label", { for: "eq-save-name" }, "曲线名称"), nameInput),
    el("div", { class: "form-row" }, el("label", { for: "eq-save-scope" }, "曲线类型"), scopeSel),
    deviceRow, kwRow, hint,
    el("div", { class: "modal-actions" },
      el("button", { class: "btn", type: "button", onclick: closeModal }, "取消"),
      saveButton,
    ),
  );
  openModal("保存预设", body);
  nameInput.focus();
}

/** AutoEq 型号搜索：输入防抖查询，点击结果直接套用并记为当前曲线。 */
let autoeqHits = new Map();
function initAutoEqSearch() {
  const input = $("#eq-autoeq-query");
  const box = $("#eq-autoeq-results");
  if (!input || !box) return;
  let seq = 0;
  const run = async () => {
    const token = ++seq;
    let result;
    try {
      result = await api.eqAutoeqSearch(input.value.trim(), 24);
    } catch (error) {
      if (!error?.reported) toast(String(error), "error");
      return;
    }
    if (token !== seq) return;
    renderAutoEqResults(result, input.value.trim());
  };
  let timer = null;
  input.addEventListener("input", () => { clearTimeout(timer); timer = setTimeout(run, 180); });
  input.addEventListener("focus", () => { if (!box.childElementCount) run(); });
  box.addEventListener("click", (event) => {
    const button = event.target.closest("[data-autoeq-id]");
    if (!button) return;
    const hit = autoeqHits.get(button.dataset.autoeqId);
    if (hit) applyAutoEqHit(hit);
  });
  const status = $("#eq-autoeq-status");
  if (status) status.textContent = "内置 AutoEq 十段曲线，输入型号、品牌或测量来源搜索";
}

function renderAutoEqResults(result, query) {
  const box = $("#eq-autoeq-results");
  const status = $("#eq-autoeq-status");
  const items = Array.isArray(result?.items) ? result.items : [];
  const total = Number(result?.total ?? 0);
  autoeqHits = new Map(items.map((hit) => [hit.id, hit]));
  box.replaceChildren();
  if (status) {
    status.textContent = total > items.length
      ? `共 ${total} 条匹配，显示前 ${items.length} 条`
      : `共 ${total} 条匹配`;
  }
  if (!items.length) {
    box.hidden = false;
    box.append(el("div", { class: "eq-autoeq-empty muted" },
      query ? `没有找到「${query}」；试试更短的型号词或品牌` : "请先在右上角输入型号"));
    return;
  }
  for (const hit of items) {
    const active = store.settings?.active_eq === hit.id;
    const button = el("button", {
      class: `eq-autoeq-item${active ? " active" : ""}`, type: "button",
      "data-autoeq-id": hit.id, title: hit.note || null, "aria-pressed": String(active),
    },
      el("span", { class: "eq-autoeq-name" }, hit.model),
      el("span", { class: "eq-autoeq-tags" },
        el("span", { class: "eq-autoeq-tag" }, hit.source),
        el("span", { class: "eq-autoeq-tag eq-autoeq-kind" }, DEVICE_LABELS[hit.kind] ?? ""),
        active ? el("span", { class: "eq-autoeq-tag eq-autoeq-active" }, "当前") : null,
      ),
    );
    box.append(button);
  }
  box.hidden = false;
}

function applyAutoEqHit(hit) {
  const profile = {
    id: hit.id, name: hit.name, scope: "device", source: "builtin",
    gains: normalizeGains(hit.gains), device_kind: hit.kind, match_names: [], note: hit.note,
  };
  autoeqCache.set(profile.id, profile);
  autoeqActive = profile;
  optionsSig = "";
  gains = normalizeGains(profile.gains);
  buildPresets();
  syncSliders();
  applyEq({ active_eq: profile.id });
  for (const node of $("#eq-autoeq-results").querySelectorAll(".eq-autoeq-item")) {
    const active = node.dataset.autoeqId === profile.id;
    node.classList.toggle("active", active);
    node.setAttribute("aria-pressed", String(active));
  }
  toast(`已套用 AutoEq「${hit.model}」（${hit.source}）`);
}

function deletePreset() {
  const { profile } = selectionState(store.settings, viewCatalog());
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
