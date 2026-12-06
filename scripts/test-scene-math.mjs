// scene 壁纸几何：场景像素 -> 画布（cover，保持比例），以及视差偏移。
import test from "node:test";
import assert from "node:assert/strict";
import { fitCover, pixelTransform, parallaxOffset } from "../app/js/scene-math.js";

const near = (a, b, eps = 1e-6) => assert.ok(Math.abs(a - b) < eps, `${a} ≈ ${b}`);

test("16:9 场景铺满 16:9 画布时不裁切", () => {
  const view = fitCover(1920, 1080, 1920, 1080);
  near(view.fit, 1);
  near(view.offsetX, 0);
  near(view.offsetY, 0);
});

test("更高的窗口用 cover 裁掉左右，而不是把画面拉扁", () => {
  // 1920×1080 场景铺到 1000×1000 画布：fit = 1000/1080，横向溢出。
  const view = fitCover(1920, 1080, 1000, 1000);
  near(view.fit, 1000 / 1080);
  assert.ok(view.offsetX < 0, "横向应溢出（负偏移）");
  near(view.offsetY, 0);
  const px = pixelTransform(view, 1000, 1000);
  // 场景中心落在画布中心。
  near(px.pxScale[0] * 1920 * 0.5 + px.pxOffset[0], 0);
  near(px.pxScale[1] * 1080 * 0.5 + px.pxOffset[1], 0);
});

test("场景左上角映射到裁剪空间的可见边界", () => {
  const view = fitCover(1920, 1080, 1280, 800); // 16:10 窗口，左右裁切
  const { pxScale, pxOffset } = pixelTransform(view, 1280, 800);
  const left = pxOffset[0];
  const top = pxOffset[1];
  const right = pxScale[0] * 1920 + pxOffset[0];
  const bottom = pxScale[1] * 1080 + pxOffset[1];
  assert.ok(left < -1, "cover 下场景左侧被裁到视口外");
  assert.ok(right > 1, "cover 下场景右侧被裁到视口外");
  near(top, 1);
  near(bottom, -1);
});

test("4K 场景按自己的画布尺寸换算，不按 1080p 猜", () => {
  const view = fitCover(3840, 2160, 1920, 1080);
  near(view.fit, 0.5);
  near(view.offsetX, 0);
  near(view.offsetY, 0);
});

test("视差按深度缩放，鼠标居中时为零", () => {
  const view = fitCover(1920, 1080, 1920, 1080);
  const center = parallaxOffset({ parallaxDepth: [1, 1] }, view, { x: 0.5, y: 0.5 });
  near(center[0], 0);
  near(center[1], 0);
  const right = parallaxOffset({ parallaxDepth: [1, 1] }, view, { x: 1, y: 0.5 });
  const deeper = parallaxOffset({ parallaxDepth: [2, 0] }, view, { x: 1, y: 0.5 });
  assert.ok(right[0] > 0);
  near(deeper[0], right[0] * 2);
});

test("缺少尺寸时退回 1920×1080，不产生 NaN", () => {
  const view = fitCover(undefined, null, 800, 600);
  near(view.sceneW, 1920);
  near(view.sceneH, 1080);
  assert.ok(Number.isFinite(view.fit) && view.fit > 0);
  const { pxScale, pxOffset } = pixelTransform(view, 800, 600);
  assert.ok(pxScale.every(Number.isFinite) && pxOffset.every(Number.isFinite));
});
