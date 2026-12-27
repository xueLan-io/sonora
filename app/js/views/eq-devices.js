// 设备 EQ 二级页：按输出设备保存十段曲线，选设备看曲线、精细调校并播放连接动效。
// 曲线统一存在 settings.eq_profiles（scope = device），内置曲线来自 eq_catalog（只读）。
// 拖动曲线实时试听但不落盘；「连接并应用」把曲线设为当前生效的 EQ（active_eq）。

import { $, el, toast, promptDialog, confirmDialog, rejectDialog, openModal, closeModal } from "../ui.js";
import { api, call, newUuid } from "../api.js";
import { store } from "../store.js";
import { updateSettings } from "../settings-state.js";
import { navigate } from "../main.js";
import {
  clampGain, deviceArtHtml, DEVICE_LABELS, curvePath, EqCurve, playConnectAnimation,
} from "../eq-device-visual.js";
import {
  KEYWORD_LIMIT, NAME_LIMIT, byName, isDeviceProfile, matchDeviceProfile, newProfile, normalizeGains,
  parseKeywords, profileKind, uniqueName, userProfileId, userProfiles,
} from "../eq-profiles.js";

const formatGain = (gain) => `${gain >= 0 ? "+" : ""}${gain.toFixed(1)} dB`;
const eqEnabled = () => store.settings?.eq_enabled ?? true;
const currentOutputDevice = () => store.player?.output_device ?? "";
const keywordsOf = (profile) => (Array.isArray(profile.match_names) ? profile.match_names : []);

/** 内置设备曲线目录：随版本提供，只读。 */
let builtin = [];
const userCurves = () => userProfiles(store.settings).filter(isDeviceProfile).sort(byName);
const allCurves = () => [...builtin, ...userCurves()];
const findCurve = (id) => (id ? allCurves().find((profile) => profile.id === id) ?? null : null);
/** 当前输出设备会被自动套用的那条曲线（自动匹配关闭或没有命中时为 null）。 */
function autoMatchWinner() {
  const device = currentOutputDevice();
  if (!device || !(store.settings?.eq_auto_match ?? true)) return null;
  return matchDeviceProfile(allCurves(), device);
}

const state = {
  selected: null,
  draft: normalizeGains(null),
  /** 匹配关键词输入框文本与外形：我的曲线的草稿，保存时才写回曲线。 */
  keywords: "",
  kind: "headphones",
  artKind: null,
  dirty: false,
  freqs: [],
  previewTimer: null,
  cancelConnect: null,
  curve: null,
};
/** 上次重绘时的曲线清单签名：没变就不重建卡片列表，避免打断按钮焦点。 */
let listSig = "";
const currentListSig = () => JSON.stringify([builtin, userCurves(), autoMatchWinner()?.id ?? ""]);

/** 写回玩家曲线列表；成功返回 true，失败提示由 updateSettings 给出。 */
async function commit(profiles) {
  try {
    await updateSettings({ eq_profiles: profiles });
    return true;
  } catch (error) {
    if (!error.reported) toast(String(error), "error");
    return false;
  }
}
const replaceCurve = (profile) =>
  userProfiles(store.settings).map((item) => (item.id === profile.id ? profile : item));

function bandLabel(freq, index) {
  if (freq) return freq >= 1000 ? `${freq / 1000}k` : String(freq);
  return String(index + 1);
}

function tag(text, className = "") {
  return el("span", { class: `eq-device-tag${className ? ` ${className}` : ""}` }, text);
}

function makeCard(profile, winner) {
  const kind = profileKind(profile);
  const readonly = profile.source !== "user";
  const active = state.selected === profile.id;
  // 卡片上的按钮都先拦下冒泡，避免点击动作时顺带触发卡片的选中。
  const action = (label, title, run) => {
    const button = el("button", { class: "btn", type: "button", title }, label);
    button.addEventListener("click", (event) => { event.stopPropagation(); run(); });
    return button;
  };
  const card = el("div", {
    class: `eq-device-card glass${active ? " active" : ""}`,
    role: "button", tabindex: "0", "aria-pressed": String(active),
    // 曲线依据（如“按公开评价校正，没有实验室实测”）放在悬停提示里
    title: profile.note || null,
  });
  const thumb = el("div", { class: "eq-device-thumb" });
  thumb.innerHTML = deviceArtHtml(kind);
  const meta = el("div", { class: "eq-device-card-meta" },
    el("strong", {}, profile.name),
    el("small", { class: "muted" }, DEVICE_LABELS[kind]),
  );
  if (readonly || winner?.id === profile.id) {
    meta.append(el("div", { class: "eq-device-tags" },
      readonly ? tag("内置") : null,
      winner?.id === profile.id ? tag("当前设备自动套用", "eq-device-tag-auto") : null));
  }
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 100 40");
  svg.setAttribute("class", "eq-device-mini");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("d", curvePath(normalizeGains(profile.gains), 100, 40));
  svg.append(path);
  meta.append(svg);

  const actions = [action("应用", `连接并应用「${profile.name}」`, () => {
    select(profile.id);
    applySelected();
  })];
  if (readonly) {
    actions.push(action("另存为我的", `以「${profile.name}」为起点新建一条我的设备曲线`, () => {
      select(profile.id);
      saveAsCopy();
    }));
  } else {
    actions.push(
      action("重命名", `重命名「${profile.name}」`, () => renameCurve(profile)),
      action("删除", `删除「${profile.name}」`, () => removeCurve(profile)),
    );
  }
  card.append(thumb, meta, el("div", { class: "eq-device-card-actions" }, ...actions));
  card.addEventListener("click", () => select(profile.id));
  card.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" && event.key !== " ") return;
    event.preventDefault();
    select(profile.id);
  });
  return card;
}

/** 按来源分组：内置设备曲线在前，我的设备曲线在后；两组都为空时给出引导。 */
function renderList() {
  const box = $("#eq-device-list");
  const groups = [["内置设备曲线", builtin], ["我的设备曲线", userCurves()]]
    .filter(([, profiles]) => profiles.length);
  if (!groups.length) {
    box.replaceChildren(el("div", { class: "eq-device-empty muted" },
      "还没有设备曲线。先在均衡器里调好声音，再点右上角「保存当前 EQ」。"));
    return;
  }
  const winner = autoMatchWinner();
  const nodes = [];
  for (const [title, profiles] of groups) {
    const grid = el("div", { class: "eq-device-grid" });
    grid.append(...profiles.map((profile) => makeCard(profile, winner)));
    nodes.push(
      el("h2", { class: "eq-device-group-title" }, title,
        el("span", { class: "muted small" }, String(profiles.length))),
      grid,
    );
  }
  box.replaceChildren(...nodes);
}

function render() {
  renderList();
  listSig = currentListSig();
  const profile = findCurve(state.selected);
  // 选中的曲线被删掉时清空舞台；否则在没有未保存修改时采用它的最新内容（重命名、导入等）。
  if (state.selected && !profile) clearSelection();
  else if (profile && !state.dirty) adopt(profile);
}

function setArt(kind) {
  if (state.artKind === kind) return;
  state.artKind = kind;
  $("#eq-device-art").innerHTML = deviceArtHtml(kind);
}

/** 匹配信息只对玩家曲线开放：值没变时不回写输入框，免得打断输入。 */
function syncMeta() {
  const kind = $("#eq-device-kind");
  if (kind.value !== state.kind) kind.value = state.kind;
  const keywords = $("#eq-device-match");
  if (keywords.value !== state.keywords) keywords.value = state.keywords;
}

function syncEditor() {
  const editor = $("#eq-device-editor");
  const profile = findCurve(state.selected);
  const visible = !!profile;
  editor.hidden = !visible;
  $("#eq-device-apply").disabled = !visible;
  if (!visible) return;
  const mine = profile.source === "user";
  const kind = mine ? state.kind : profileKind(profile);
  $("#eq-device-stage-title").textContent = profile.name;
  $("#eq-device-stage-hint").textContent = `${DEVICE_LABELS[kind]} · 十段 EQ · 拖动曲线节点或下方推子调校`;
  setArt(kind);
  $("#eq-device-dirty").hidden = !state.dirty;
  // 内置曲线要写明依据：这些校正不是实测出来的，玩家得知道要按听感微调。
  $("#eq-device-editor-hint").textContent = mine
    ? "拖动曲线节点或下方推子，范围 −12 ~ +12 dB；双击节点归零"
    : `${profile.note ? `${profile.note} ` : ""}内置曲线只读：调校后点「保存方案」会另存为我的设备曲线`;
  [...$("#eq-device-bands").children].forEach((band, i) => {
    const slider = band.querySelector("input");
    if (slider) slider.value = String(state.draft[i]);
    const value = band.querySelector(".eq-editor-gain");
    if (value) value.textContent = formatGain(state.draft[i]);
  });
  $("#eq-device-meta").hidden = !mine;
  if (mine) syncMeta();
}

/** 采用曲线的增益与匹配信息；不改动选中项、舞台状态与动画。 */
function adopt(profile) {
  state.draft = normalizeGains(profile.gains);
  state.keywords = keywordsOf(profile).join(", ");
  state.kind = profileKind(profile);
  state.dirty = false;
  state.curve?.setBands(state.draft, state.freqs);
  syncEditor();
}

function select(id) {
  const profile = findCurve(id);
  if (!profile) return;
  state.cancelConnect?.();
  state.cancelConnect = null;
  state.selected = id;
  $("#eq-device-stage").dataset.state = "idle";
  $("#eq-device-connection-text").textContent = "未连接";
  adopt(profile);
  render();
}

function clearSelection() {
  state.cancelConnect?.();
  state.cancelConnect = null;
  clearTimeout(state.previewTimer);
  state.selected = null;
  state.draft = normalizeGains(null);
  state.keywords = "";
  state.dirty = false;
  state.artKind = null;
  const stage = $("#eq-device-stage");
  stage.dataset.state = "idle";
  $("#eq-device-art").innerHTML = "";
  $("#eq-device-stage-title").textContent = "未选择设备";
  $("#eq-device-stage-hint").textContent = "点击下方可直接查看该设备的 EQ，选中后可精细调校";
  $("#eq-device-connection-text").textContent = "未连接";
  state.curve?.setBands(state.draft, state.freqs);
  syncEditor();
}

/** 拖动曲线实时试听（节流），不写设置。 */
function schedulePreview() {
  clearTimeout(state.previewTimer);
  state.previewTimer = setTimeout(() => {
    call(api.setEq, [state.draft, eqEnabled()], (message) => toast(message, "error"));
  }, 80);
}

function markDirty() {
  state.dirty = true;
  syncEditor();
}

function setGain(index, value) {
  if (!state.selected) return;
  state.draft[index] = clampGain(value);
  state.curve?.setBands(state.draft, state.freqs);
  markDirty();
  schedulePreview();
}

/** 带着未保存的修改离开本页：试听不落盘，引擎与舞台都还原成曲线里已保存的内容。 */
function discardDraft() {
  clearTimeout(state.previewTimer);
  call(api.setEq, [normalizeGains(store.settings?.eq), eqEnabled()], null);
  const profile = findCurve(state.selected);
  if (profile) adopt(profile);
  else {
    state.dirty = false;
    syncEditor();
  }
}

function buildBands() {
  const box = $("#eq-device-bands");
  box.replaceChildren(...Array.from({ length: 10 }, (_, i) => {
    const value = el("span", { class: "eq-editor-gain" }, formatGain(state.draft[i]));
    const slider = el("input", {
      type: "range", min: "-12", max: "12", step: "0.1", value: String(state.draft[i]),
      "aria-label": `${bandLabel(state.freqs[i], i)} Hz 增益（dB）`,
    });
    slider.addEventListener("input", () => setGain(i, Number(slider.value)));
    return el("div", { class: "eq-editor-band" },
      value,
      slider,
      el("span", { class: "eq-editor-freq" }, bandLabel(state.freqs[i], i)),
    );
  }));
}

/** 「保存方案」：我的曲线原地更新；内置曲线只读，另存为我的曲线。返回是否成功。 */
async function persistDraft({ quiet = false } = {}) {
  const profile = findCurve(state.selected);
  if (!profile) return false;
  if (profile.source !== "user") return saveAsCopy({ quiet });
  const keywords = parseKeywords(state.keywords);
  if (keywords.length > KEYWORD_LIMIT) {
    toast(`匹配关键词最多 ${KEYWORD_LIMIT} 个`, "error");
    return false;
  }
  const saved = { ...profile, gains: [...state.draft], device_kind: state.kind, match_names: keywords };
  if (!(await commit(replaceCurve(saved)))) return false;
  state.dirty = false;
  if (!quiet) toast(`已保存「${profile.name}」`);
  render();
  return true;
}

/** 以当前草稿另存一条我的设备曲线（新 id）；名字被占用时自动加序号。 */
async function saveAsCopy({ quiet = false } = {}) {
  const profile = findCurve(state.selected);
  if (!profile) return false;
  const mine = userProfiles(store.settings);
  const copy = newProfile({
    id: userProfileId("device", await newUuid()),
    name: uniqueName(`${profile.name}（自定义）`, mine.map((item) => item.name)),
    scope: "device",
    gains: state.draft,
    kind: profileKind(profile),
    // 沿用原曲线的匹配关键词：玩家曲线优先于内置，副本会在这台设备上自动套用。
    matchNames: keywordsOf(profile),
  });
  if (!(await commit([...mine, copy]))) return false;
  state.selected = copy.id;
  state.dirty = false;
  if (!quiet) toast(`已另存为「${copy.name}」`);
  render();
  return true;
}

async function applySelected() {
  const profile = findCurve(state.selected);
  if (!profile) return;
  // 有未保存的修改时先存下来（内置曲线会另存），保证生效的曲线之后还能被引用到。
  if (state.dirty && !(await persistDraft({ quiet: true }))) return;
  const current = findCurve(state.selected);
  await updateSettings({ eq: [...state.draft], active_eq: current.id }).catch(() => {});
  call(api.setEq, [state.draft, eqEnabled()], (message) => toast(message, "error"));
  state.cancelConnect?.();
  state.cancelConnect = playConnectAnimation(
    $("#eq-device-stage"), $("#eq-device-connection-text"), current.name,
  );
  toast(`已连接并应用「${current.name}」`);
}

function renameCurve(profile) {
  promptDialog("重命名设备曲线", "新名称", profile.name, async (name) => {
    if ([...name].length > NAME_LIMIT) rejectDialog(`名称不能超过 ${NAME_LIMIT} 个字符`);
    if (userCurves().some((item) => item.id !== profile.id && item.name === name)) {
      rejectDialog("已存在同名设备曲线，请换一个名称");
    }
    // 写入失败时 updateSettings 已经提示过，这里不能再报“已重命名”。
    if (await commit(replaceCurve({ ...profile, name }))) toast(`已重命名为「${name}」`);
    render();
  });
}

function removeCurve(profile) {
  confirmDialog("删除设备曲线", `删除「${profile.name}」？当前正在播放的增益保持不变。`, async () => {
    const patch = { eq_profiles: userProfiles(store.settings).filter((item) => item.id !== profile.id) };
    if (store.settings.active_eq === profile.id) patch.active_eq = null;
    await updateSettings(patch);
    toast(`已删除「${profile.name}」`);
    if (state.selected === profile.id) clearSelection();
    render();
  }, "删除");
}

function addCurrent() {
  const gains = normalizeGains(store.settings?.eq);
  const nameInput = el("input", {
    id: "eq-device-add-name", type: "text", placeholder: "例如：客厅 DAC、蓝牙耳机",
    maxlength: String(NAME_LIMIT), autocomplete: "off",
  });
  const kindSel = el("select", { id: "eq-device-add-kind" },
    ...Object.entries(DEVICE_LABELS).map(([value, label]) => el("option", { value }, label)),
  );
  const kwInput = el("input", {
    id: "eq-device-add-keywords", type: "text", autocomplete: "off",
    placeholder: "输出设备名包含这些词时自动套用（留空则用曲线名称）",
  });
  const submit = async (button) => {
    const name = nameInput.value.trim();
    const fail = (message, focus) => { toast(message, "error"); focus?.focus(); button.disabled = false; };
    if (!name) return fail("请先填写曲线名称", nameInput);
    if ([...name].length > NAME_LIMIT) return fail(`名称不能超过 ${NAME_LIMIT} 个字符`, nameInput);
    if (userCurves().some((profile) => profile.name === name)) return fail("已存在同名设备曲线，请换一个名称", nameInput);
    const keywords = parseKeywords(kwInput.value.trim() || name);
    if (keywords.length > KEYWORD_LIMIT) return fail(`匹配关键词最多 ${KEYWORD_LIMIT} 个`, kwInput);
    button.disabled = true;
    // 没手填关键词时默认拿名称当匹配关键词：名字就是设备名时，切到这台设备会自动套用。
    const profile = newProfile({
      id: userProfileId("device", await newUuid()), name, scope: "device", gains,
      kind: kindSel.value, matchNames: keywords,
    });
    if (!(await commit([...userProfiles(store.settings), profile]))) { button.disabled = false; return; }
    closeModal();
    toast(`已保存设备曲线「${name}」`);
    select(profile.id);
  };
  const saveButton = el("button", { class: "btn primary", type: "button", onclick: (event) => submit(event.currentTarget) }, "保存");
  const body = el("div", {},
    el("div", { class: "form-row" }, el("label", { for: "eq-device-add-name" }, "曲线名称"), nameInput),
    el("div", { class: "form-row" }, el("label", { for: "eq-device-add-kind" }, "设备外形"), kindSel),
    el("div", { class: "form-row" }, el("label", { for: "eq-device-add-keywords" }, "匹配关键词"), kwInput),
    el("p", { class: "muted", style: "font-size:12px;line-height:1.6" },
      "保存后可继续在下方编辑器拖曲线微调；匹配关键词命中当前输出设备名时自动套用。"),
    el("div", { class: "modal-actions" },
      el("button", { class: "btn", type: "button", onclick: closeModal }, "取消"),
      saveButton,
    ),
  );
  openModal("保存当前 EQ", body);
  nameInput.focus();
}

function useCurrentDevice() {
  const device = currentOutputDevice();
  if (!device) { toast("当前没有可用的输出设备", "error"); return; }
  const keywords = parseKeywords(`${state.keywords}\n${device}`).join(", ");
  if (keywords === state.keywords) return;
  state.keywords = keywords;
  markDirty();
}

export const eqDevicesView = {
  init() {
    $("#eq-devices-back").addEventListener("click", () => navigate("equalizer"));
    $("#eq-device-add").addEventListener("click", addCurrent);
    $("#eq-device-apply").addEventListener("click", applySelected);
    $("#eq-device-save").addEventListener("click", () => {
      if (!state.selected) { toast("请先选择一条设备曲线", "error"); return; }
      persistDraft();
    });
    $("#eq-device-flat").addEventListener("click", () => {
      if (!state.selected) { toast("请先选择一条设备曲线", "error"); return; }
      state.draft = normalizeGains(null);
      state.curve?.setBands(state.draft, state.freqs);
      markDirty();
      schedulePreview();
      toast("已恢复平直，保存后才会保留");
    });
    $("#eq-device-kind").addEventListener("change", (event) => {
      state.kind = event.target.value;
      markDirty();
    });
    $("#eq-device-match").addEventListener("input", (event) => {
      state.keywords = event.target.value;
      markDirty();
    });
    $("#eq-device-match-current").addEventListener("click", useCurrentDevice);

    // 自动匹配：切换输出设备时按关键词套用设备曲线（引擎侧执行，这里只是开关）。
    const auto = $("#eq-auto-match");
    auto.checked = store.settings?.eq_auto_match ?? true;
    auto.addEventListener("change", () => {
      updateSettings({ eq_auto_match: auto.checked }).then(render, () => {});
    });
    document.addEventListener("settings-restored", (event) => {
      if (event.detail.keys.includes("eq_auto_match")) auto.checked = store.settings.eq_auto_match;
    });

    state.curve = new EqCurve($("#eq-device-curve"), { onDrag: setGain });
    Promise.all([api.eqFrequencies(), api.eqCatalog()]).then(([freqs, catalog]) => {
      builtin = Array.isArray(catalog?.device) ? catalog.device : [];
      state.freqs = Array.isArray(freqs) ? freqs : [];
      state.curve.setBands(state.draft, state.freqs);
      buildBands();
      render();
    }).catch(() => {
      buildBands();
      render();
    });
    document.addEventListener("settings-changed", () => {
      if (store.activeView === "eq-devices" && currentListSig() !== listSig) render();
    });
    // 输出设备来自播放状态轮询而不是设置：设备换了，“当前设备自动套用”的标记要跟着换。
    let seenDevice = currentOutputDevice();
    document.addEventListener("player-render", () => {
      const device = currentOutputDevice();
      if (device === seenDevice) return;
      seenDevice = device;
      if (store.activeView === "eq-devices") render();
    });
    document.addEventListener("view-changed", (event) => {
      if (event.detail !== "eq-devices" && state.dirty) discardDraft();
    });
  },

  refresh() {
    render();
  },
};
