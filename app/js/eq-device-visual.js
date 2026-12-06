// 设备 EQ 页的平面建模与曲线组件。
// 正面视角，靠 CSS 渐变塑造体积；不做斜二测，也不引入 3D 引擎。

export const clampGain = (value) => Math.max(-12, Math.min(12, Number(value) || 0));

/** 按设备名推断外形类别；无法识别时按头戴耳机处理。 */
export function deviceKind(name) {
  const s = String(name ?? "").toLowerCase();
  if (/airpod|tws|bud|耳塞|耳机套/.test(s)) return "earbuds";
  if (/headphone|耳机|耳麦/.test(s)) return "headphones";
  if (/speaker|soundbar|音箱|音响|扬声器/.test(s)) return "speaker";
  if (/dac|解码|耳放|声卡|interface/.test(s)) return "dac";
  return "headphones";
}

export const DEVICE_LABELS = Object.freeze({
  earbuds: "真无线耳机",
  headphones: "头戴耳机",
  speaker: "音箱",
  dac: "解码 / 耳放",
});

/**
 * 固定 SVG 模板，不含用户数据；颜色取 CSS 变量，深浅主题自动适配。
 * 造型参考真实产品的正面视角：头梁网衬、金属伸缩杆、内倾耳罩、耳塞出音网与柄。
 */
export const DEVICE_ART = Object.freeze({
  headphones: `<svg class="eqd-svg" viewBox="0 0 180 130" aria-hidden="true">
    <defs>
      <linearGradient id="eqd-hp-band" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset=".5" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <linearGradient id="eqd-hp-cup" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset=".55" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <linearGradient id="eqd-hp-pad" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <linearGradient id="eqd-hp-metal" x1="0" y1="0" x2="1" y2="0">
        <stop offset="0" stop-color="var(--metal-3,#121722)"/><stop offset=".5" stop-color="var(--metal-1,#525b6d)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <pattern id="eqd-hp-mesh" width="4" height="4" patternUnits="userSpaceOnUse">
        <rect width="4" height="4" fill="var(--metal-3,#121722)"/><circle cx="1" cy="1" r=".7" fill="var(--metal-1,#525b6d)" opacity=".55"/>
      </pattern>
    </defs>
    <ellipse cx="90" cy="123" rx="60" ry="4.5" fill="rgba(0,0,0,.28)"/>
    <path d="M33 64 C33 18 59 8 90 8 C121 8 147 18 147 64" fill="none" stroke="url(#eqd-hp-band)" stroke-width="14" stroke-linecap="round"/>
    <path d="M39 61 C40 27 62 17 90 17 C118 17 140 27 141 61" fill="none" stroke="url(#eqd-hp-mesh)" stroke-width="7" stroke-linecap="round" opacity=".8"/>
    <path d="M34 53 C36 24 59 12 86 11" fill="none" stroke="rgba(255,255,255,.32)" stroke-width="2" stroke-linecap="round"/>
    <path d="M44 51 C47 29 64 21 90 21 C116 21 133 29 136 51" fill="none" stroke="var(--metal-1,#525b6d)" stroke-width="1" stroke-dasharray="2 5" opacity=".55"/>
    <rect x="27" y="55" width="12" height="20" rx="3" fill="url(#eqd-hp-metal)"/>
    <rect x="141" y="55" width="12" height="20" rx="3" fill="url(#eqd-hp-metal)"/>
    <circle cx="33" cy="74" r="5" fill="var(--metal-3,#121722)"/>
    <circle cx="147" cy="74" r="5" fill="var(--metal-3,#121722)"/>
    <g class="eqd-cup" transform="rotate(-7 41 94)">
      <rect x="29" y="62" width="24" height="66" rx="12" fill="url(#eqd-hp-cup)" stroke="rgba(0,0,0,.35)" stroke-width="1.5"/>
      <rect x="33" y="67" width="11" height="56" rx="5" fill="url(#eqd-hp-pad)" opacity=".9"/>
      <path d="M34 78 Q36 69 42 67" fill="none" stroke="rgba(255,255,255,.4)" stroke-width="2" stroke-linecap="round"/>
      <rect x="34" y="54" width="6" height="12" rx="2" fill="url(#eqd-hp-metal)"/>
    </g>
    <g class="eqd-cup" transform="rotate(7 140 94)">
      <rect x="128" y="62" width="24" height="66" rx="12" fill="url(#eqd-hp-cup)" stroke="rgba(0,0,0,.35)" stroke-width="1.5"/>
      <rect x="137" y="67" width="11" height="56" rx="5" fill="url(#eqd-hp-pad)" opacity=".9"/>
      <path d="M147 78 Q145 69 139 67" fill="none" stroke="rgba(255,255,255,.4)" stroke-width="2" stroke-linecap="round"/>
      <rect x="140" y="54" width="6" height="12" rx="2" fill="url(#eqd-hp-metal)"/>
    </g>
  </svg>`,
  earbuds: `<svg class="eqd-svg" viewBox="0 0 180 130" aria-hidden="true">
    <defs>
      <linearGradient id="eqd-bud-body" x1=".1" y1="0" x2=".9" y2="1">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset=".42" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <linearGradient id="eqd-bud-stem" x1="0" y1="0" x2="1" y2="0">
        <stop offset="0" stop-color="var(--metal-3,#121722)"/><stop offset=".3" stop-color="var(--metal-1,#525b6d)"/><stop offset=".65" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <linearGradient id="eqd-bud-metal" x1="0" y1="0" x2="1" y2="0">
        <stop offset="0" stop-color="#8991a0"/><stop offset=".5" stop-color="#e6eaf1"/><stop offset="1" stop-color="#8991a0"/>
      </linearGradient>
      <linearGradient id="eqd-bud-tip" x1="0" y1="0" x2=".8" y2="1">
        <stop offset="0" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <linearGradient id="eqd-bud-case" x1="0" y1="0" x2=".2" y2="1">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset=".45" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <linearGradient id="eqd-bud-front" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
    </defs>
    <ellipse cx="90" cy="126" rx="56" ry="4" fill="rgba(0,0,0,.3)"/>
    <g class="eqd-case-back">
      <rect x="44" y="58" width="92" height="66" rx="30" fill="url(#eqd-bud-case)" stroke="rgba(0,0,0,.4)" stroke-width="1.5"/>
      <path d="M60 68 Q90 60 120 68" fill="none" stroke="rgba(255,255,255,.18)" stroke-width="1.6" stroke-linecap="round"/>
      <rect class="eqd-case-cavity" x="56" y="78" width="68" height="20" rx="10" fill="#0a0e14" opacity=".2"/>
      <ellipse cx="73" cy="88" rx="11" ry="6" fill="#151a24" opacity=".7"/>
      <ellipse cx="107" cy="88" rx="11" ry="6" fill="#151a24" opacity=".7"/>
      <path d="M58 79 H122" stroke="rgba(255,255,255,.1)" stroke-width="1"/>
    </g>
    <g class="eqd-bud" transform="translate(-30 0)">
      <rect x="63" y="42" width="16" height="64" rx="8" fill="url(#eqd-bud-stem)"/>
      <rect x="63" y="98" width="16" height="8" rx="4" fill="url(#eqd-bud-metal)"/>
      <circle cx="71" cy="104" r="2.6" fill="#e6eaf1"/>
      <circle cx="71" cy="104" r="4.6" fill="#e6eaf1" opacity=".16"/>
      <path d="M66 48 V94" stroke="rgba(255,255,255,.24)" stroke-width="1.6" stroke-linecap="round"/>
      <path d="M49 36 C43 18 56 8 72 10 C90 12 98 27 91 42 C85 55 62 60 51 49 Z" fill="url(#eqd-bud-body)"/>
      <path d="M52 40 C48 24 59 14 72 15" fill="none" stroke="rgba(255,255,255,.55)" stroke-width="2.4" stroke-linecap="round"/>
      <ellipse cx="62" cy="24" rx="4" ry="2.6" fill="#10151e"/>
      <ellipse cx="62" cy="24" rx="6" ry="4" fill="none" stroke="var(--metal-1,#525b6d)" stroke-width=".8" opacity=".6"/>
      <circle cx="80" cy="33" r="1.8" fill="#10151e" opacity=".85"/>
      <circle cx="83" cy="38" r="1.2" fill="#10151e" opacity=".6"/>
      <path d="M54 46 Q66 56 80 47" fill="none" stroke="rgba(0,0,0,.35)" stroke-width="1.2"/>
      <path d="M87 26 L96 27 L96 45 L87 46 Z" fill="#0d1118"/>
      <path d="M94 25 C104 21 110 29 108 37 C106 46 99 49 92 45 Z" fill="url(#eqd-bud-tip)"/>
      <ellipse cx="107" cy="36" rx="2" ry="4.4" fill="#070a0f" opacity=".9"/>
      <path d="M97 28 Q103 24 106 28" fill="none" stroke="rgba(255,255,255,.18)" stroke-width="1.2"/>
    </g>
    <g class="eqd-bud" transform="translate(210 0) scale(-1 1)">
      <rect x="63" y="42" width="16" height="64" rx="8" fill="url(#eqd-bud-stem)"/>
      <rect x="63" y="98" width="16" height="8" rx="4" fill="url(#eqd-bud-metal)"/>
      <circle cx="71" cy="104" r="2.6" fill="#e6eaf1"/>
      <circle cx="71" cy="104" r="4.6" fill="#e6eaf1" opacity=".16"/>
      <path d="M66 48 V94" stroke="rgba(255,255,255,.24)" stroke-width="1.6" stroke-linecap="round"/>
      <path d="M49 36 C43 18 56 8 72 10 C90 12 98 27 91 42 C85 55 62 60 51 49 Z" fill="url(#eqd-bud-body)"/>
      <path d="M52 40 C48 24 59 14 72 15" fill="none" stroke="rgba(255,255,255,.55)" stroke-width="2.4" stroke-linecap="round"/>
      <ellipse cx="62" cy="24" rx="4" ry="2.6" fill="#10151e"/>
      <ellipse cx="62" cy="24" rx="6" ry="4" fill="none" stroke="var(--metal-1,#525b6d)" stroke-width=".8" opacity=".6"/>
      <circle cx="80" cy="33" r="1.8" fill="#10151e" opacity=".85"/>
      <circle cx="83" cy="38" r="1.2" fill="#10151e" opacity=".6"/>
      <path d="M54 46 Q66 56 80 47" fill="none" stroke="rgba(0,0,0,.35)" stroke-width="1.2"/>
      <path d="M87 26 L96 27 L96 45 L87 46 Z" fill="#0d1118"/>
      <path d="M94 25 C104 21 110 29 108 37 C106 46 99 49 92 45 Z" fill="url(#eqd-bud-tip)"/>
      <ellipse cx="107" cy="36" rx="2" ry="4.4" fill="#070a0f" opacity=".9"/>
      <path d="M97 28 Q103 24 106 28" fill="none" stroke="rgba(255,255,255,.18)" stroke-width="1.2"/>
    </g>
    <g class="eqd-case">
      <path d="M44 94 H136 V102 C136 118 116 124 90 124 C64 124 44 118 44 102 Z" fill="url(#eqd-bud-front)"/>
      <path d="M46 96 H134" stroke="rgba(255,255,255,.14)" stroke-width="1"/>
      <g class="eqd-case-lid">
        <path d="M44 94 V88 C44 70 63 58 90 58 C117 58 136 70 136 88 V94 Z" fill="url(#eqd-bud-case)" stroke="rgba(0,0,0,.35)" stroke-width="1.2"/>
        <path d="M58 73 Q74 63 94 64" fill="none" stroke="rgba(255,255,255,.32)" stroke-width="2" stroke-linecap="round"/>
      </g>
      <circle cx="90" cy="115" r="2.6" fill="#66d39b"/>
      <circle cx="90" cy="115" r="6" fill="#66d39b" opacity=".14"/>
    </g>
  </svg>`,
  speaker: `<svg class="eqd-svg" viewBox="0 0 180 130" aria-hidden="true">
    <defs>
      <linearGradient id="eqd-sp-body" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset=".6" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <radialGradient id="eqd-sp-woofer" cx=".38" cy=".32" r=".75">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset=".6" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </radialGradient>
    </defs>
    <ellipse cx="90" cy="124" rx="52" ry="4" fill="rgba(0,0,0,.26)"/>
    <rect x="50" y="18" width="80" height="100" rx="14" fill="url(#eqd-sp-body)" stroke="rgba(0,0,0,.35)" stroke-width="1.5"/>
    <circle cx="90" cy="62" r="30" fill="var(--metal-3,#121722)" opacity=".8"/>
    <circle cx="90" cy="62" r="26" fill="url(#eqd-sp-woofer)" stroke="rgba(255,255,255,.12)"/>
    <circle cx="90" cy="62" r="10" fill="var(--metal-3,#121722)" opacity=".9"/>
    <path d="M70 44 Q82 34 96 36" fill="none" stroke="rgba(255,255,255,.3)" stroke-width="2" stroke-linecap="round"/>
    <circle cx="90" cy="102" r="9" fill="var(--metal-3,#121722)" opacity=".85"/>
    <circle cx="90" cy="102" r="4" fill="var(--metal-2,#2a3141)"/>
    <circle cx="122" cy="28" r="2" fill="#66d39b"/>
  </svg>`,
  dac: `<svg class="eqd-svg" viewBox="0 0 180 130" aria-hidden="true">
    <defs>
      <linearGradient id="eqd-dac-body" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset=".55" stop-color="var(--metal-2,#2a3141)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </linearGradient>
      <radialGradient id="eqd-dac-knob" cx=".35" cy=".3" r=".8">
        <stop offset="0" stop-color="var(--metal-1,#525b6d)"/><stop offset="1" stop-color="var(--metal-3,#121722)"/>
      </radialGradient>
    </defs>
    <ellipse cx="90" cy="120" rx="66" ry="4" fill="rgba(0,0,0,.26)"/>
    <rect x="14" y="40" width="152" height="62" rx="10" fill="url(#eqd-dac-body)" stroke="rgba(0,0,0,.35)" stroke-width="1.5"/>
    <rect x="24" y="52" width="58" height="26" rx="4" fill="var(--metal-3,#121722)" stroke="color-mix(in srgb, var(--ui-accent) 45%, transparent)"/>
    <path d="M30 75 L38 69 L46 72 L54 62 L62 66 L70 58 L78 60" fill="none" stroke="var(--ui-accent)" stroke-width="1.6" opacity=".85"/>
    <circle cx="140" cy="71" r="18" fill="url(#eqd-dac-knob)" stroke="rgba(255,255,255,.15)"/>
    <rect x="139" y="57" width="2" height="8" rx="1" fill="var(--ui-accent)" opacity=".8"/>
    <circle cx="103" cy="65" r="3" fill="var(--metal-3,#121722)"/>
    <circle cx="103" cy="78" r="3" fill="var(--metal-3,#121722)"/>
    <path d="M20 46 H160" stroke="rgba(255,255,255,.18)"/>
  </svg>`,
});

/** 传入外形类别时直接使用；传入名称时按名称推断。 */
export function deviceArtHtml(nameOrKind) {
  const kind = DEVICE_LABELS[nameOrKind] ? nameOrKind : deviceKind(nameOrKind);
  return `<div class="device-art device-art-${kind}">${DEVICE_ART[kind]}</div>`;
}

/** 增益到曲线 y：+12 在顶部，−12 在底部。 */
export function gainToY(gain, top, height, min = -12, max = 12) {
  const t = clampGain((gain - min) / (max - min));
  return top + (1 - t) * height;
}

export function curvePoints(gains, width, height, options = {}) {
  const { left = 4, right = 4, top = 4, bottom = 4, min = -12, max = 12 } = options;
  const list = Array.isArray(gains) ? gains : [];
  if (!list.length) return [];
  const innerW = Math.max(0, width - left - right);
  const innerH = Math.max(0, height - top - bottom);
  return list.map((gain, i) => ({
    x: left + (list.length === 1 ? innerW / 2 : (i * innerW) / (list.length - 1)),
    y: gainToY(gain, top, innerH, min, max),
  }));
}

export function curvePath(gains, width, height, options) {
  return curvePoints(gains, width, height, options)
    .map((p, i) => `${i ? "L" : "M"}${p.x.toFixed(1)},${p.y.toFixed(1)}`)
    .join("");
}

function rgba(color, alpha) {
  const hex = String(color).trim().match(/^#([\da-f]{6}|[\da-f]{3})$/i);
  if (!hex) return `rgba(210,210,210,${alpha})`;
  const s = hex[1].length === 3 ? [...hex[1]].map((c) => c + c).join("") : hex[1];
  return `rgba(${parseInt(s.slice(0, 2), 16)},${parseInt(s.slice(2, 4), 16)},${parseInt(s.slice(4, 6), 16)},${alpha})`;
}

/** 可拖动的十段曲线：拖动节点即时回调，视觉更新与业务写入解耦。 */
export class EqCurve {
  constructor(canvas, { onDrag } = {}) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d");
    this.onDrag = onDrag;
    this.gains = new Array(10).fill(0);
    this.freqs = [];
    this.active = -1;
    this.resize = this.resize.bind(this);
    this.draw = this.draw.bind(this);
    this.ro = new ResizeObserver(() => this.resize());
    this.ro.observe(canvas);
    canvas.addEventListener("pointerdown", (event) => this.down(event));
    canvas.addEventListener("pointermove", (event) => this.move(event));
    canvas.addEventListener("pointerup", (event) => this.up(event));
    canvas.addEventListener("pointercancel", (event) => this.up(event));
    canvas.addEventListener("dblclick", (event) => this.resetAt(event));
    document.addEventListener("theme-changed", this.draw);
    this.resize();
  }

  setBands(gains, freqs) {
    this.gains = Array.from({ length: 10 }, (_, i) => clampGain(gains?.[i]));
    if (Array.isArray(freqs)) this.freqs = freqs;
    this.draw();
  }

  resize() {
    const rect = this.canvas.getBoundingClientRect();
    if (rect.width < 1 || rect.height < 1) return;
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.canvas.width = Math.round(rect.width * this.dpr);
    this.canvas.height = Math.round(rect.height * this.dpr);
    this.ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    this.draw();
  }

  geometry() {
    const w = this.canvas.width / (this.dpr || 1);
    const h = this.canvas.height / (this.dpr || 1);
    const left = 26, right = 10, top = 10, bottom = 18;
    const innerW = Math.max(0, w - left - right);
    const innerH = Math.max(0, h - top - bottom);
    return {
      w, h, left, top, innerW, innerH,
      x: (i) => left + (i * innerW) / 9,
      y: (gain) => gainToY(gain, top, innerH),
    };
  }

  draw() {
    const ctx = this.ctx;
    if (!ctx || !this.canvas.width) return;
    const g = this.geometry();
    const style = getComputedStyle(this.canvas);
    const line = style.getPropertyValue("--primary").trim() || "#d5d5d5";
    const muted = style.getPropertyValue("--text-secondary").trim() || "#a1a1a1";
    const border = style.getPropertyValue("--border").trim() || "#3a3a3a";
    ctx.clearRect(0, 0, g.w, g.h);
    ctx.font = "10px Segoe UI, sans-serif";
    ctx.lineWidth = 1;
    for (const gain of [-12, -6, 0, 6, 12]) {
      const y = g.y(gain) + 0.5;
      ctx.strokeStyle = gain === 0 ? rgba(muted, 0.55) : rgba(border, 0.7);
      ctx.beginPath();
      ctx.moveTo(g.left, y);
      ctx.lineTo(g.w - 10, y);
      ctx.stroke();
      ctx.fillStyle = muted;
      ctx.textAlign = "right";
      ctx.fillText(gain > 0 ? `+${gain}` : String(gain), g.left - 5, y + 3);
    }
    ctx.textAlign = "center";
    this.freqs.forEach((freq, i) => {
      if (i % 2) return;
      const label = freq >= 1000 ? `${freq / 1000}k` : String(freq);
      ctx.fillStyle = muted;
      ctx.fillText(label, g.x(i), g.h - 4);
    });
    ctx.textAlign = "left";

    const points = this.gains.map((gain, i) => ({ x: g.x(i), y: g.y(gain) }));
    ctx.beginPath();
    points.forEach((p, i) => (i ? ctx.lineTo(p.x, p.y) : ctx.moveTo(p.x, p.y)));
    ctx.lineTo(points[points.length - 1].x, g.top + g.innerH);
    ctx.lineTo(points[0].x, g.top + g.innerH);
    ctx.closePath();
    const fill = ctx.createLinearGradient(0, g.top, 0, g.top + g.innerH);
    fill.addColorStop(0, rgba(line, 0.28));
    fill.addColorStop(1, rgba(line, 0.02));
    ctx.fillStyle = fill;
    ctx.fill();

    ctx.beginPath();
    points.forEach((p, i) => (i ? ctx.lineTo(p.x, p.y) : ctx.moveTo(p.x, p.y)));
    ctx.strokeStyle = line;
    ctx.lineWidth = 2;
    ctx.stroke();
    points.forEach((p, i) => {
      ctx.beginPath();
      ctx.arc(p.x, p.y, i === this.active ? 5.5 : 3.5, 0, Math.PI * 2);
      ctx.fillStyle = line;
      ctx.fill();
    });
  }

  nearest(event) {
    const rect = this.canvas.getBoundingClientRect();
    const x = event.clientX - rect.left;
    const g = this.geometry();
    let best = -1, distance = Infinity;
    for (let i = 0; i < this.gains.length; i++) {
      const d = Math.abs(x - g.x(i));
      if (d < distance) { distance = d; best = i; }
    }
    return distance <= Math.max(12, g.innerW / 18) ? best : -1;
  }

  applyPointer(event) {
    if (this.active < 0) return;
    const rect = this.canvas.getBoundingClientRect();
    const g = this.geometry();
    const y = event.clientY - rect.top;
    const gain = Math.round(clampGain(((g.top + g.innerH - y) / g.innerH) * 24 - 12) * 2) / 2;
    if (gain === this.gains[this.active]) return;
    this.gains[this.active] = gain;
    this.draw();
    this.onDrag?.(this.active, gain);
  }

  down(event) {
    const index = this.nearest(event);
    if (index < 0) return;
    this.active = index;
    this.canvas.setPointerCapture?.(event.pointerId);
    this.applyPointer(event);
  }

  move(event) {
    if (this.active >= 0) this.applyPointer(event);
  }

  up(event) {
    if (this.active < 0) return;
    this.active = -1;
    this.canvas.releasePointerCapture?.(event.pointerId);
    this.draw();
  }

  resetAt(event) {
    const index = this.nearest(event);
    if (index < 0) return;
    this.gains[index] = 0;
    this.draw();
    this.onDrag?.(index, 0);
  }

  destroy() {
    this.ro.disconnect();
    document.removeEventListener("theme-changed", this.draw);
  }
}

/**
 * 参考手机耳机弹窗的连接分镜：搜索 → 配对 → 成功 → 收起卡片。
 * 有配对卡片时同步更新卡片文案、进度与勾选；没有则只驱动舞台状态。
 * 返回的取消函数会清掉全部定时器，避免切换设备后旧动画继续改状态。
 */
export function playConnectAnimation(stage, textEl, label) {
  const timers = [];
  const cancel = () => { timers.splice(0).forEach(clearTimeout); };
  const pair = typeof document !== "undefined" ? document.querySelector("#eq-device-pair") : null;
  const status = pair?.querySelector("#eq-device-pair-status") ?? null;
  const finish = () => {
    stage.dataset.state = "connected";
    if (textEl) textEl.textContent = `已连接「${label}」`;
    if (pair) pair.hidden = true;
  };

  cancel();
  const reduced = typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (reduced) { finish(); return () => {}; }

  stage.dataset.state = "connecting";
  if (textEl) textEl.textContent = `正在搜索「${label}」…`;
  if (pair) {
    const source = document.querySelector("#eq-device-art");
    const art = pair.querySelector("#eq-device-pair-art");
    if (art && source) art.innerHTML = source.innerHTML;
    const title = pair.querySelector("#eq-device-pair-title");
    if (title) title.textContent = label;
    if (status) status.textContent = "正在搜索附近设备…";
    pair.dataset.step = "search";
    pair.hidden = false;
  }

  timers.push(setTimeout(() => {
    if (textEl) textEl.textContent = `正在连接「${label}」…`;
    if (status) status.textContent = "正在配对…";
    if (pair) pair.dataset.step = "pairing";
  }, 500));
  timers.push(setTimeout(() => {
    if (status) status.textContent = "连接成功";
    if (pair) pair.dataset.step = "done";
    if (textEl) textEl.textContent = `已连接「${label}」`;
  }, 1200));
  timers.push(setTimeout(finish, 2000));
  return cancel;
}
