// Reuses the engine's 64 spectrum bins. Energy response, not beat detection.
export class Visualizer {
  constructor(canvas) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d");
    this.values = new Array(64).fill(0);
    this.targets = new Array(64).fill(0);
    this.energy = 0;
    this.enabled = true;
    this.halo = document.querySelector(".cover-halo");
    this.root = canvas.closest("#np-full");
    this.resize();
    window.addEventListener("resize", () => this.resize());
    document.addEventListener("scene-palette-changed", () => { this.gradient = null; });
    document.addEventListener("fullscreen-mode-changed", () => { this.resize(); });
  }
  resize() {
    const rect = this.canvas.getBoundingClientRect();
    if (rect.width < 1 || rect.height < 1) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.w = this.canvas.width = Math.round(rect.width * dpr);
    this.h = this.canvas.height = Math.round(rect.height * dpr);
    this.gradient = null;
  }
  clear() {
    this.values.fill(0); this.targets.fill(0); this.energy = 0;
    this.ctx?.clearRect(0, 0, this.w, this.h);
    this.halo?.style.removeProperty("--spectrum-energy");
    this.root?.style.removeProperty("--spectrum-energy");
    this.lastDraw = 0;
  }
  push(bars) {
    if (!bars?.length) return;
    for (let i = 0; i < this.targets.length; i++) {
      this.targets[i] = Number.isFinite(bars[i]) ? Math.max(0, Math.min(1, bars[i])) : 0;
    }
  }
  draw() {
    const { ctx, w, h, values } = this;
    if (!ctx || !w || !h || !this.enabled) return;
    const now = performance.now(), delta = Math.min(50, now - (this.lastDraw || now - 16.7));
    this.lastDraw = now;
    let sum = 0;
    values.forEach((v, i) => {
      const factor = 1 - Math.exp(-delta / (this.targets[i] > v ? 65 : 220));
      values[i] += (this.targets[i] - v) * factor;
      sum += values[i];
    });
    this.energy = sum / values.length;
    this.root?.style.setProperty("--spectrum-energy", this.energy.toFixed(3));
    if (!this.gradient) {
      const color = this.root ? getComputedStyle(this.root).getPropertyValue("--scene-lyric").trim() : "#d5d5d5";
      this.gradient = ctx.createLinearGradient(0, 0, 0, h);
      this.gradient.addColorStop(0, color); this.gradient.addColorStop(.65, color); this.gradient.addColorStop(1, "transparent");
      this.lineColor = color;
    }
    ctx.clearRect(0, 0, w, h);
    // 128 display columns interpolated from 64 real bins, never claimed as extra FFT resolution.
    const n = 128, step = w / n;
    ctx.fillStyle = this.gradient;
    for (let i = 0; i < n; i++) {
      const sample = i / (n - 1) * (values.length - 1), index = Math.floor(sample);
      const value = values[index] * (1 - sample + index) + values[Math.min(index + 1, values.length - 1)] * (sample - index);
      const height = value > .001 ? Math.min(h, Math.pow(value, .62) * h * 1.18) : 0;
      ctx.fillRect(i * step + step * .2, h - height, Math.max(1, step * .6), height);
    }
  }
}
