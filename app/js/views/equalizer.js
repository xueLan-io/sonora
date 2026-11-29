// 均衡器视图：十段滑杆 + 预设 + 播放选项（淡入淡出/无缝/变速/AB/睡眠）

import { api, call } from "../api.js";
import { $, $$, el, toast } from "../ui.js";
import { store } from "../store.js";
import { updateSettings } from "../settings-state.js";

let gains = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
let freqs = [];
let presets = [];
let eqEnabled = true;

export const equalizerView = {
  async init() {
    [freqs, presets] = await Promise.all([api.eqFrequencies(), api.eqPresets()]);
    if (store.settings) {
      gains = [...(store.settings.eq ?? gains)];
      eqEnabled = store.settings.eq_enabled ?? true;
    }
    buildSliders();
    buildPresets();
    syncSliders();
    new ResizeObserver(drawCurve).observe($("#eq-curve"));
    document.addEventListener("theme-changed", drawCurve);
    document.addEventListener("settings-restored", (event) => {
      const keys = event.detail.keys;
      if (keys.includes("eq") || keys.includes("eq_enabled")) {
        gains = [...store.settings.eq]; eqEnabled = store.settings.eq_enabled;
        syncSliders(); $("#eq-enabled").checked = eqEnabled;
      }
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

function buildPresets() {
  const sel = $("#eq-preset");
  sel.innerHTML = "";
  sel.append(el("option", { value: "custom" }, "自定义"));
  for (const [name, values] of presets) {
    sel.append(el("option", { value: name }, name));
  }
  sel.addEventListener("change", () => {
    const p = presets.find(([n]) => n === sel.value);
    if (!p) return;
    gains = [...p[1]];
    syncSliders();
    applyEq();
  });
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
      $("#eq-preset").value = "custom";
      drawCurve();
      updateDescription();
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
  $("#eq-preset").value = presets.find(([,values]) => values.every((v,i) => Math.abs(v-gains[i])<.01))?.[0] || "custom";
  drawCurve();
  updateDescription();
}

function updateDescription() {
  const descriptions = {
    "平直":"保留录音原本的频率平衡。",
    "低音增强":"62–125 Hz 提升 5–5.5 dB，250 Hz 适度回收，保留低频力度并减少浑浊。",
    "高音增强":"8–16 kHz 提升 4.5–5 dB，让空气感与细节更清楚。",
    "摇滚":"低频与 2–4 kHz 明显提升，中低频回收，强化鼓点、吉他和穿透力。",
    "流行":"1–4 kHz 提升清晰度，低频增加弹性，250–500 Hz 适度衰减。",
    "人声":"突出中频人声，适度收敛两端频率。",
    "爵士":"温暖低频与明亮高频，保留乐器中频层次。",
    "古典":"柔和的两端提升，适度收回中低频厚度。",
    "耳机":"温和补充低频与存在感，长时间聆听更均衡。",
  };
  $("#eq-description").textContent = (descriptions[$("#eq-preset").value] || "自定义：拖动十个频段，调整范围为 −12 至 +12 dB。") + " 增益提升时自动预留音量余量，减少削波。";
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

function applyEq() {
  call(api.setEq, [gains, eqEnabled], (m) => toast(m, "error"));
  persistSettings({ eq: gains, eq_enabled: eqEnabled });
}

/** EQ input is already throttled; register every patch before any rollback. */
function persistSettings(patch) {
  if (!store.settings) return;
  updateSettings(patch).catch(() => {});
}
