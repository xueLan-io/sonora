import { api, call } from "./api.js";
import { toast } from "./ui.js";
import { tracksByIds } from "./store.js";
import { motionAllowed } from "./listening-layout.js";

// 队列变更后立刻广播：面板靠播放状态事件刷新，而暂停时状态推送可能迟到，
// 于是“下一首播放/加入队列”有时要等切歌才出现。面板收到后主动拉一次快照。
const changed = count => {
  flyToQueue(count);
  document.dispatchEvent(new CustomEvent("queue-changed"));
};

// 取最近一次指针位置作为“飞向队列”的起点：右键菜单项点击时，菜单就在指针旁。
let lastPoint = null;
document.addEventListener("pointerdown", event => {
  lastPoint = { x: event.clientX, y: event.clientY };
}, { capture: true, passive: true });

function queueButton() {
  return ["#npf-queue", "#btn-queue"]
    .map(id => document.querySelector(id))
    .find(node => node && node.getClientRects().length) || document.querySelector("#btn-queue");
}

/** 队列变更的可见反馈：一枚“+N”小徽标沿弧线飞向队列按钮，落点再做一次脉冲。
 *  620ms 足够看清路径，不再是“直接飞没影”。 */
function flyToQueue(count = 1) {
  const target = queueButton();
  if (!target) return;
  target.classList.remove("queue-bump");
  void target.offsetWidth;
  target.classList.add("queue-bump");
  clearTimeout(target.queueBumpTimer);
  target.queueBumpTimer = setTimeout(() => target.classList.remove("queue-bump"), 720);
  if (!motionAllowed() || !lastPoint) return;
  const box = target.getBoundingClientRect();
  const start = lastPoint;
  const end = { x: box.left + box.width / 2, y: box.top + box.height / 2 };
  // 先向上抬起再落下，路径不穿过播放条本身。
  const lift = { x: (start.x + end.x) / 2 + 56, y: Math.min(start.y, end.y) - 88 };
  const badge = document.createElement("span");
  badge.className = "queue-flight";
  badge.textContent = `+${count}`;
  badge.setAttribute("aria-hidden", "true");
  badge.style.left = `${start.x}px`;
  badge.style.top = `${start.y}px`;
  document.body.append(badge);
  const steps = 28, frames = [];
  for (let i = 0; i <= steps; i++) {
    const t = i / steps, u = 1 - t;
    const x = u * u * start.x + 2 * u * t * lift.x + t * t * end.x;
    const y = u * u * start.y + 2 * u * t * lift.y + t * t * end.y;
    frames.push({
      transform: `translate(calc(-50% + ${x - start.x}px), calc(-50% + ${y - start.y}px)) scale(${1 - 0.32 * t})`,
      opacity: t > 0.86 ? String((1 - t) / 0.14) : "1",
    });
  }
  badge.animate(frames, { duration: 620, easing: "ease-in-out" })
    .finished.catch(() => {}).then(() => badge.remove());
}

export function queueActions(ids) {
  const playable = tracksByIds(ids).filter(t => t.supported).map(t => t.id);
  const skipped = ids.length - playable.length;
  const feedback = text => toast(`${text}${skipped ? `（跳过 ${skipped} 首不支持的歌曲）` : ""}`);
  return [
    { label: "下一首播放", disabled: !playable.length, action: async () => {
      await call(api.playNext, [playable]); feedback("已安排在当前歌曲之后"); changed(playable.length);
    } },
    { label: "加入队列末尾", disabled: !playable.length, action: async () => {
      await call(api.enqueue, [playable]); feedback("已加入队列末尾"); changed(playable.length);
    } },
  ];
}
