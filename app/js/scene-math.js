// scene 壁纸的纯几何计算：把场景像素坐标铺到实际画布上。
// 与 WebGL 解耦，便于单测（scripts/test-scene-math.mjs）。

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

/**
 * 保持场景宽高比铺满画布（cover）：窗口不是 16:9 时裁掉溢出的边缘，
 * 而不是把 1920×1080 的画面硬拉成窗口比例。
 */
export function fitCover(sceneW, sceneH, canvasW, canvasH) {
  const sw = sceneW > 0 ? sceneW : 1920;
  const sh = sceneH > 0 ? sceneH : 1080;
  const cw = canvasW > 0 ? canvasW : 1;
  const ch = canvasH > 0 ? canvasH : 1;
  const fit = Math.max(cw / sw, ch / sh);
  return {
    sceneW: sw,
    sceneH: sh,
    fit,
    offsetX: (cw - sw * fit) / 2,
    offsetY: (ch - sh * fit) / 2,
  };
}

/** 场景像素 -> WebGL 裁剪空间：x 向右，y 向下（origin 的 y 轴与场景一致）。 */
export function pixelTransform(view, canvasW, canvasH) {
  const fit = view.fit || 1;
  return {
    pxScale: [(2 * fit) / canvasW, (-2 * fit) / canvasH],
    pxOffset: [(2 * view.offsetX) / canvasW - 1, 1 - (2 * view.offsetY) / canvasH],
  };
}

/** 视差偏移（场景像素）：parallaxDepth 越大，鼠标移动时位移越明显。 */
export function parallaxOffset(layer, view, pointer) {
  const depth = clamp(Number(layer?.parallaxDepth?.[0]) || 0, 0, 4);
  const px = Number(pointer?.x) || 0.5;
  const py = Number(pointer?.y) || 0.5;
  const range = 0.02;
  return [(px - 0.5) * view.sceneW * range * depth, (py - 0.5) * view.sceneH * range * depth];
}
