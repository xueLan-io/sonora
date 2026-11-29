import { api, call } from "./api.js";
import { toast } from "./ui.js";
import { tracksByIds } from "./store.js";

export function queueActions(ids) {
  const playable = tracksByIds(ids).filter(t => t.supported).map(t => t.id);
  const skipped = ids.length - playable.length;
  const feedback = text => toast(`${text}${skipped ? `（跳过 ${skipped} 首不支持的歌曲）` : ""}`);
  return [
    { label: "下一首播放", disabled: !playable.length, action: async () => {
      await call(api.playNext, [playable]); feedback("已安排在当前歌曲之后");
    } },
    { label: "加入队列末尾", disabled: !playable.length, action: async () => {
      await call(api.enqueue, [playable]); feedback("已加入队列末尾");
    } },
  ];
}
