import { api, call } from "./api.js";
import { el, toast, openModal, closeModal } from "./ui.js";
import { updateFolders } from "./settings-state.js";
import { toolSection } from "./tool-ui.js";

export function openRelocation(track) {
  if(!track) return;
  let busy=false;
  const locate=async specific=>{
    if(busy) return;
    busy=true;button.disabled=true;fileButton.disabled=true;
    try {
      const selection=specific ? (await call(api.pickFiles))?.[0] : await call(api.pickFolder);
      if(!selection) return;
      await call(api.relocateTrack,[track.id,selection]);
      await updateFolders(specific ? selection.replace(/[\\/][^\\/]+$/,"") : selection);
      const {refreshLibrary}=await import("./main.js");
      await refreshLibrary();
      if(button.isConnected) closeModal();
      toast("已更新文件位置，收藏和歌单已保留。可以重新播放。");
    } finally { busy=false;button.disabled=false;fileButton.disabled=false; }
  };
  const button=el("button",{class:"btn primary",onclick:()=>locate(false)},"选择移动后的文件夹");
  const fileButton=el("button",{class:"btn",onclick:()=>locate(true)},"选择具体音频文件");
  openModal(`重新定位 · ${track.title}`,el("div",{},
    toolSection("原文件位置", el("textarea", { readonly: true, class: "full-path", rows: 2, "aria-label": "原文件路径" }, track.path)),
    el("p", { class: "muted small" }, "选择新的音乐文件夹，将在文件夹及子目录中查找匹配文件；也可指定一个音频文件。"),
    el("div",{class:"modal-actions"},el("button",{class:"btn",onclick:closeModal},"取消"),fileButton,button)));
}
