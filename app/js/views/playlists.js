import { reconcileRows } from "../virtual-rows.js";
import { eqBadge, syncEqBadges } from "../eq-badge.js";
import { qualityBadge } from "../quality-badge.js";
import { pickTracks } from "./track-picker.js";
import { toggleFavorite } from "./library-browser.js";
import { openRatingDialog } from "../song-actions.js";
import { artistCreditNodes } from "../artist-credits.js";
import { stageShared, takeShared, sharedElement, discardShared } from "../motion.js";
// 歌单是独立详情页；所有歌单导航只在应用左侧出现一次。
import { icon, setIcon } from "../icons.js";
import { api, call, coverSrc, bindCoverFallback } from "../api.js";
import { $, $$, el, toast, fmtTime, showContextMenu, confirmDialog,
  promptDialog, openModal, closeModal, formDirtyCheck, bindSingleLineSubmit, bindListSearch, flashOnArrive } from "../ui.js";
import { store, trackById, tracksByIds } from "../store.js";
import { navigate } from "../main.js";
import { libraryView } from "./library.js";
import { fileActions, compactSongMenu } from "../song-actions.js";
import { matches } from "../library-data.js";
import { queueActions } from "../queue-actions.js";
import { captureListFocus, restoreListFocus, edgeScrollStep } from "../list-state.js";
import { toolSection, toolField } from "../tool-ui.js";
import { openLosslessCheck } from "./spectrum-report.js";
import { openPlaylistExport } from "../playlist-export.js";
// 上次写进歌单行的播放标记（曲目 + 播放态），用于跳过无变化的刷新。
let playlistPlayerMarks = "";
import { openCoverEditor, openPlaylistCoverEditor } from "../covers.js";

let search = "", sort = "order", selectionVersion = 0;
const ROW_HEIGHT = 64;
// F01 浏览状态：各歌单独立记忆搜索词、排序与滚动位置，往返恢复；主动改搜索/排序仍回顶。
const playlistStates = new Map();

export function playlistSubmenu(trackIds) {
  return { label: "添加到歌单", children: () => store.playlists.map(p => ({
    label: p.name, action: async () => { await call(api.addToPlaylist, [p.id, trackIds]); toast(`已添加到「${p.name}」`); await playlistsView.refresh(); },
  })) };
}

export const playlistsView = {
  init() {
    $("#sidebar-new-playlist").addEventListener("click", e => {
      const rect = e.currentTarget.getBoundingClientRect();
      showContextMenu(rect.left, rect.bottom, [
        {label:"新建歌单", action:createPlaylist},
        {label:"新建智能歌单", action:openSmartBuilder},
      ]);
    });
    $("#playlist-back").addEventListener("click", () => {
      navigate("library");
      // 回到离开前的收藏分类，而不是固定回到“全部”；showCollection 对当前入口保留浏览状态。
      libraryView.showCollection(store.libraryFilter || "all");
    });
    bindListSearch($("#playlist-search"), () => {
      search = $("#playlist-search").value.trim().toLocaleLowerCase();
      $("#playlist-detail").scrollTop = 0;
      if (store.activePlaylistId) selectPlaylist(store.activePlaylistId);
    });
    document.addEventListener("favorite-changed", updateFavoriteButtons);
    document.addEventListener("playlist-cover-changed", () => playlistsView.refresh());
    renderSidebar();
  },
  async refresh() {
    const next = await api.getPlaylists();
    if (JSON.stringify(next) === JSON.stringify(store.playlists)) return;
    store.playlists = next;
    renderSidebar();
    if (store.playlists.some(p => p.id === store.activePlaylistId))
      await selectPlaylist(store.activePlaylistId);
    else {
      selectionVersion++;
      store.activePlaylistId = null;
      if (store.activeView === "playlist" && store.playlists.length) showPlaylist(store.playlists[0].id);
      else $("#playlist-detail").replaceChildren(el("div", {class:"empty-state show"},
        el("span", {class:"empty-glyph"}, icon("list-music")),
        el("p", {}, "还没有歌单"), el("button", {class:"btn primary", onclick:createPlaylist}, icon("plus"), "新建歌单")));
    }
  },
  show: showPlaylist,
  onPlayer(state) {
    // 同 library-browser：曲目与播放态没变就不逐行重写（行构建时已带好当前状态）。
    const mark = JSON.stringify([state?.track?.id, state?.playing]);
    if (mark === playlistPlayerMarks) return;
    playlistPlayerMarks = mark;
    $$("#playlist-detail .playlist-track").forEach(row => {
      const active = row.dataset.id === state?.track?.id;
      row.classList.toggle("playing", active);
      const button = row.querySelector(".pt-play");
      setIcon(button, active && state.playing ? "pause" : "play");
      button.setAttribute("aria-label", `${active && state.playing ? "暂停" : "播放"} ${row.dataset.title}`);
    });
    syncEqBadges($("#playlist-detail"), state?.playing);
  },
  async pickPlaylistFor(trackIds) {
    const list = await api.getPlaylists();
    let busy = false;
    const add = async p => {
      if (busy) return;
      busy = true;
      try {
        await call(api.addToPlaylist, [p.id, trackIds]);
        closeModal(); toast(`已添加到「${p.name}」`); await playlistsView.refresh();
      } finally { busy = false; }
    };
    const search = el("input", { type:"search", placeholder:"搜索歌单", "aria-label":"搜索目标歌单" });
    const choices = el("div", {class:"playlist-picker"});
    const paint = () => {
      const filtered = list.filter(p => p.name.toLocaleLowerCase().includes(search.value.trim().toLocaleLowerCase()));
      choices.replaceChildren(...filtered.map(p => el("button", {class:"btn", onclick:()=>add(p)}, artwork(p, "playlist-thumb"), el("span", {class:"playlist-item-name"}, p.name), el("small", { class:"muted" }, `${p.track_ids.length} 首`))));
      if (!filtered.length) choices.append(el("p", { class:"muted small" }, "没有匹配的歌单，可新建一个。"));
    };
    bindListSearch(search, paint); paint();
    const body = el("div", {}, el("p", { class: "muted small" }, `已选择 ${trackIds.length} 首歌曲`), search, choices);
    body.append(el("div", {class:"modal-actions"}, el("button", {class:"btn primary", onclick:()=>promptDialog(
      "新建并加入歌单", "歌单名称", "", async name => {
        const p = await call(api.createPlaylist, [name]); await add(p);
      })}, icon("plus"), "新建歌单并加入")));
    openModal(`加入歌单 · ${trackIds.length} 首`, body);
  },
};

function createPlaylist() {
  promptDialog("新建歌单", "歌单名称", "", async name => {
    const pl = await call(api.createPlaylist, [name]);
    store.playlists.push(pl); showPlaylist(pl.id);
  });
}
// 歌单独立封面优先；未设置时仍用第一首有封面的曲目，老歌单观感不变。
function playlistCoverPath(pl) {
  // 优先级：独立封面 > 指定的那首歌 > 第一首有封面的曲目。
  const picked = pl.cover_track_id ? store.trackMap?.get(pl.cover_track_id)?.cover_path : "";
  return pl.cover_path || picked || tracksByIds(pl.track_ids).find(t => t.cover_path)?.cover_path || "";
}
function artwork(pl, className) {
  const coverPath = playlistCoverPath(pl);
  const node = el("div", {class:`playlist-art ${className}`, "aria-hidden":"true"}, icon(pl.is_smart ? "sparkles" : "list-music"));
  if (coverPath) {
    const img = el("img", { src: coverSrc(coverPath, 320), alt: "", loading: "lazy", decoding: "async" });
    bindCoverFallback(img, coverPath, () => { img.hidden = true; });
    node.append(img);
  }
  return node;
}
function renderSidebar() {
  $("#sidebar-playlists").replaceChildren(...store.playlists.map(pl => {
    const active = pl.id === store.activePlaylistId && store.activeView === "playlist";
    return el("button", {class:`sidebar-playlist ${active ? "active" : ""}`, dataset:{id:pl.id},
      "aria-current":active ? "page" : "false", title:pl.name,
      onclick:event => { stageShared(event.currentTarget.querySelector(".playlist-thumb"), { kind: "playlist" }); showPlaylist(pl.id); },
      oncontextmenu:e=>{ e.preventDefault(); playlistMenu(pl, e.clientX, e.clientY); }},
      artwork(pl, "playlist-thumb"), el("span", {class:"playlist-name"}, pl.name),
      el("span", {class:"muted small"}, String(pl.track_ids.length)));
  }));
}
function playlistMenu(pl, x, y) {
  showContextMenu(x, y, [
    {label:"重命名歌单", action:()=>renamePlaylist(pl)},
    {label:"更换歌单封面…", action:()=>openPlaylistCoverEditor(pl)},
    ...(pl.is_smart ? [{label:"刷新智能歌单", action:()=>refreshSmart(pl)}] : [{label:"清空歌单…", danger:true,
      action:()=>confirmDialog("清空歌单", `确定清空「${pl.name}」吗？音乐文件保留。`, async()=>{
        await call(api.clearPlaylist,[pl.id]); await playlistsView.refresh();
      })}]),
    "-", {label:"删除歌单…", danger:true, action:()=>confirmDialog("删除歌单", `确定删除「${pl.name}」吗？音乐文件保留。`, async()=>{
      await call(api.deletePlaylist,[pl.id]); await playlistsView.refresh();
    })},
  ]);
}
function updateFavoriteButtons() {
  $$("#playlist-detail .pt-favorite").forEach(button => {
    const favorite = Boolean(store.stats.get(button.dataset.id)?.favorite);
    button.classList.toggle("is-favorite", favorite);
    button.setAttribute("aria-pressed", String(favorite));
    button.setAttribute("aria-label", `${favorite ? "取消收藏" : "收藏"} ${button.dataset.title}`);
  });
}
async function selectPlaylist(id, { initialScroll } = {}) {
  const version = ++selectionVersion;
  const pl = store.playlists.find(p => p.id === id);
  const detail = $("#playlist-detail");
  const previousFocus = captureListFocus(detail);
  // 工具条按钮（定位/排序/搜索）不在行缓存里，captureListFocus 抓不到——
  // 智能歌单数据变化触发整页重建时会把它们连焦点一起拆掉（失焦到 body），
  // 记下身份（aria-label 或 id），重建后归还给新建的等价控件。
  const activeBefore = document.activeElement;
  const toolbarKey = activeBefore?.closest?.("#playlist-detail")
    ? (activeBefore.getAttribute("aria-label") || activeBefore.id || null) : null;
  const previousScroll = initialScroll ?? detail.scrollTop;
  detail.onscroll = null;
  const persistentSearch=$("#playlist-search");
  if(persistentSearch) $(".playlist-page-top").append(persistentSearch);
  detail.replaceChildren();
  if (!pl) return;
  store.activePlaylistId = id;
  renderSidebar();
  const allTracks = tracksByIds(pl.track_ids);
  const tracks = allTracks.filter(t => matches(t, search));
  if (sort !== "order") tracks.sort((a,b) => sort === "duration_ms"
    ? a.duration_ms - b.duration_ms : String(a[sort] || "").localeCompare(String(b[sort] || ""), "zh-Hans"));
  const rule = pl.rule ? await call(api.describeSmartRule,[pl.rule]) : "";
  if (version !== selectionVersion) return;
  const reorderable = !pl.is_smart && !search && sort === "order";
  const coverButton = el("button", {class:"playlist-cover-button", type:"button",
    title:"更换歌单封面", "aria-label":`更换「${pl.name}」的封面`,
    onclick:()=>openPlaylistCoverEditor(pl),
    oncontextmenu:e=>{e.preventDefault();playlistMenu(pl,e.clientX,e.clientY);}},
    artwork(pl, "playlist-cover"), el("span", {class:"playlist-cover-edit"}, icon("image")));
  detail.append(el("header", {class:"playlist-hero"}, coverButton,
    el("div", {class:"playlist-summary"},
      el("span", {class:"playlist-kind"}, pl.is_smart ? "智能歌单" : "我的歌单"),
      el("h1", {title:pl.name}, pl.name),
      el("p", {class:"muted playlist-meta"}, `${allTracks.length} 首歌曲 · ${fmtTime(allTracks.reduce((sum,t)=>sum+(t.duration_ms || 0),0))}`),
      el("p", {class:"muted small playlist-description"}, pl.description || (pl.is_smart ? `${rule} · 自动同步，可手动补充或移除` : "添加歌单简介")),
      el("div", {class:"playlist-tags"}, ...(pl.tags || []).map(tag=>el("span",{class:"badge"},tag))),
      el("div", {class:"playlist-hero-actions"},
        el("button", {class:"btn primary", disabled:!tracks.some(t=>t.supported),
          onclick:()=>playPlaylist(tracks,tracks.findIndex(t=>t.supported))}, icon("play"), "播放全部"),
        el("button", {class:"btn", onclick:()=>pickTracks(`添加到「${pl.name}」`, async ids=>{
          await call(api.addToPlaylist,[pl.id,ids]); await playlistsView.refresh();
        }, pl.track_ids)}, icon("plus"), "添加歌曲"),
        el("button", {class:"btn", title:"导出歌单（文本 / 图片）", "aria-label":"导出歌单", onclick:()=>openPlaylistExport(pl, allTracks, playlistCoverPath(pl))}, icon("download"), "导出"),
        el("button", {class:"btn playlist-edit-square", "aria-label":"编辑歌单", title:"编辑歌单", onclick:()=>editPlaylist(pl)}, icon("square-pen"))))));
  const list = el("div", {class:"playlist-tracks", role:"list", tabindex: -1, "aria-label":"歌单歌曲"});
  const locateButton = el("button",{class:"icon-btn","aria-label":"定位当前歌曲",title:"定位当前歌曲"},icon("locate-fixed"));
  locateButton.addEventListener("click", () => locateCurrentSong(pl, tracks, detail));
  const sortSelect=el("select",{"aria-label":"歌单歌曲排序",onchange:e=>{
    sort=e.target.value;detail.scrollTop=0;selectPlaylist(pl.id);
  }},...[['order','歌单顺序'],['title','歌名'],['artist','歌手'],['album','专辑'],['duration_ms','时长']].map(([v,t])=>el("option",{value:v},t)));
  sortSelect.value=sort;
  detail.append(el("div",{class:"playlist-song-toolbar"},
    el("h2",{},"歌曲",el("span",{class:"muted small"},` ${tracks.length}${search ? ` / ${allTracks.length}` : ""}`)),
    el("div",{class:"playlist-song-tools"},$("#playlist-search"),sortSelect,locateButton)));
  const rowCache = new Map();
  const renderTracks = () => {
    const focused=captureListFocus(list);
    const offset=list.getBoundingClientRect().top-detail.getBoundingClientRect().top+detail.scrollTop;
    const start=Math.max(0,Math.floor(Math.max(0,detail.scrollTop-offset)/ROW_HEIGHT)-5);
    const end=Math.min(tracks.length,start+Math.ceil(detail.clientHeight/ROW_HEIGHT)+12);
    const rows=[];
    if(start)rows.push(el("div",{"aria-hidden":"true",style:`height:${start*ROW_HEIGHT}px`}));
    tracks.slice(start,end).forEach((t,n)=>{
      const i=start+n;
      if(rowCache.has(i)){rows.push(rowCache.get(i));return;}
      const activate=()=> store.player?.track?.id===t.id ? call(api.toggle) : playPlaylist(tracks,i);
      const move=async delta=>{
        const from=pl.track_ids.indexOf(t.id);await call(api.reorderPlaylist,[pl.id,from,from+delta]);await playlistsView.refresh();
      };
      const row=el("div",{class:`playlist-track${store.player?.track?.id===t.id?" playing":""}`, role:"listitem",dataset:{id:t.id,title:t.title,index:String(i)},tabindex:"0",
        onkeydown:e=>{if(e.target===e.currentTarget && e.key==="Enter"){e.preventDefault();activate();}},
        ondblclick:e=>{if(!e.target.closest("button,input"))playPlaylist(tracks,i);},
        oncontextmenu:e=>{e.preventDefault();trackMenu(e.clientX,e.clientY);}},
        el("div",{class:"pt-order"}, el("span",{class:"pt-index"},String(i+1).padStart(2,"0")),
        el("span",{class:"pt-eq"},eqBadge({playing:!!store.player?.playing})),
        el("button",{class:"icon-btn pt-play",dataset:{focus:"play"},disabled:!t.supported,"aria-label":`播放 ${t.title}`,onclick:activate},icon("play"))),
        artwork({track_ids:[t.id]},"pt-cover"),
        el("div",{class:"pt-title"},el("span",{class:"pt-song-name",title:t.title},qualityBadge(t,20),t.title),el("div",{class:"pt-artist-row",title:t.artist},...artistCreditNodes(t.artist||"未知歌手",{className:"pt-artist entity-link",extra:{focus:"artist"}}))),
        el("button",{class:"pt-album entity-link",title:t.album,dataset:{album:t.album,albumArtist:t.album_artist,focus:"album"}},t.album||"未知专辑"),
        el("span",{class:"pt-duration"},fmtTime(t.duration_ms)),
        el("button",{class:"icon-btn pt-favorite",dataset:{id:t.id,title:t.title,focus:"favorite"},"aria-label":`收藏 ${t.title}`,onclick:async e=>{
          const b=e.currentTarget;if(b.getAttribute("aria-disabled")==="true")return;b.setAttribute("aria-disabled","true");
          try{const stats=await call(api.setFavorite,[t.id,!store.stats.get(t.id)?.favorite]);store.stats.set(t.id,stats);document.dispatchEvent(new CustomEvent("favorite-changed",{detail:t.id}));}
          finally{b.removeAttribute("aria-disabled");}
        }},icon("heart")),
        reorderable ? el("button",{class:"icon-btn pt-drag",dataset:{focus:"reorder"},title:"拖动排序","aria-label":`拖动 ${t.title} 排序`},icon("grip-vertical")) : el("span",{}),
        el("button",{class:"icon-btn pt-more",dataset:{focus:"more"},"aria-label":`${t.title} 的更多操作`,onclick:e=>{
          const r=e.currentTarget.getBoundingClientRect();trackMenu(r.left,r.bottom);
        }},icon("ellipsis-vertical")));
      function trackMenu(x,y) {
        showContextMenu(x,y,compactSongMenu([{label:"播放",disabled:!t.supported,action:()=>playPlaylist(tracks,i)},
          ...queueActions([t.id]),
          playlistSubmenu([t.id]),
          {label: store.stats.get(t.id)?.favorite ? "取消收藏" : "收藏", action: () => toggleFavorite(t.id)},
          {label:"评分…",action:()=>openRatingDialog(t)},
          {label:"更换歌曲封面…",action:()=>openCoverEditor(t, {playlistId: pl.id})},
          {label:"用作歌单封面",action:async()=>{
            try { await call(api.setPlaylistCoverFromTrack,[pl.id,t.id]); await playlistsView.refresh(); toast(`歌单封面已改为《${t.title}》`); }
            catch (error) { if (!error.reported) toast(String(error?.message || error), "error"); }
          }}, "-",
          ...fileActions(t),
          {label:"导出音频诊断…",action:async()=>{const directory=await call(api.exportAudioDiagnostics,[t.id]);if(directory)toast(`诊断已导出到 ${directory}`,"info",6000);}},
          {label:"频谱 / 假无损检测…",action:()=>openLosslessCheck(t)},
          ...(reorderable ? [{label:"上移",disabled:i===0,action:()=>move(-1)},{label:"下移",disabled:i===tracks.length-1,action:()=>move(1)}]:[]),
          ...(["-",{label:"从歌单移除",danger:true,action:async()=>{
            // F20 撤销：记录移除位置；撤销前校验歌单未再变化，按原位恢复而不是整份旧歌单覆盖
            const removeIndex = pl.track_ids.indexOf(t.id);
            const remaining = pl.track_ids.length - 1;
            await call(api.removeFromPlaylist,[pl.id,[t.id]]);await playlistsView.refresh();
            let undoing = false;
            toast(`已从「${pl.name}」移除 1 首`,"info",8000,[
              {label:"撤销",primary:true,onclick:async()=>{
                if(undoing)return;undoing=true;
                const current = store.playlists.find(p => p.id === pl.id);
                if (!current || current.track_ids.length !== remaining || current.track_ids.includes(t.id)) {
                  toast("歌单已发生变化，无法撤销");return;
                }
                await call(api.addToPlaylist,[pl.id,[t.id]]);
                await call(api.reorderPlaylist,[pl.id,remaining,removeIndex]);
                await playlistsView.refresh();
              }},
            ]);
          }}])]));
      }
      if(reorderable){
        const handle=row.querySelector(".pt-drag");let pointer=null,to=i;
        let edgeFrame=0,lastX=0,lastY=0;
        // F23 拖动到列表边缘自动滚动；滚动后按指针当前位置重估落点，远距离排序不再中断拖动。
        const updateDropTarget=()=>{
          const target=document.elementFromPoint(lastX,lastY)?.closest(".playlist-track");
          list.querySelectorAll(".drop-target").forEach(r=>r.classList.remove("drop-target"));
          if(target&&list.contains(target)){to=Number(target.dataset.index);target.classList.add("drop-target");}
        };
        const edgeTick=()=>{
          if(pointer===null){edgeFrame=0;return;}
          const step=edgeScrollStep(lastY,detail.getBoundingClientRect().top,detail.getBoundingClientRect().bottom);
          if(step)detail.scrollTop+=step;
          updateDropTarget();
          edgeFrame=requestAnimationFrame(edgeTick);
        };
        const clear=()=>{pointer=null;if(edgeFrame)cancelAnimationFrame(edgeFrame);edgeFrame=0;row.classList.remove("dragging");list.querySelectorAll(".drop-target").forEach(r=>r.classList.remove("drop-target"));};
        handle.addEventListener("pointerdown",e=>{e.preventDefault();pointer=e.pointerId;to=i;lastX=e.clientX;lastY=e.clientY;handle.setPointerCapture(pointer);row.classList.add("dragging");});
        handle.addEventListener("pointermove",e=>{if(pointer!==e.pointerId)return;lastX=e.clientX;lastY=e.clientY;
          if(!edgeFrame)edgeFrame=requestAnimationFrame(edgeTick);
          updateDropTarget();});
        handle.addEventListener("pointerup",async e=>{if(pointer!==e.pointerId)return;clear();if(to!==i){await call(api.reorderPlaylist,[pl.id,i,to]);await playlistsView.refresh();}});
        handle.addEventListener("pointercancel",clear);
      }
      rowCache.set(i,row); rows.push(row);
    });
    if(end<tracks.length)rows.push(el("div",{"aria-hidden":"true",style:`height:${(tracks.length-end)*ROW_HEIGHT}px`}));
    for(const index of rowCache.keys())if(index<start||index>=end)rowCache.delete(index);
    reconcileRows(list,rows);
    restoreListFocus(list, focused);
    updateFavoriteButtons();playlistsView.onPlayer(store.player);
  };
  detail.append(list);
  if(!tracks.length)detail.append(el("div",{class:"empty-state show"},el("span",{class:"empty-glyph"},icon("list-music")),el("p",{},search?"没有匹配的歌曲":pl.is_smart?"没有匹配规则的曲目":"歌单还是空的"),
    !search&&!pl.is_smart?el("p",{class:"muted small"},"在音乐库歌曲的更多菜单中选择「添加到歌单」。"):null));
  // 先按当前滚动位置渲染出带占位高的完整列表，再落滚动位置：先设 scrollTop 会被
  // 尚未撑起的容器钳制，深位置的恢复会静默失效。滚动监听要先挂上，落位后的重绘才生效。
  renderTracks();
  let frame=0;
  detail.onscroll=()=>{if(!frame)frame=requestAnimationFrame(()=>{frame=0;if(list.isConnected)renderTracks();});};
  detail.scrollTop = previousScroll;
  // 共享元素：侧栏歌单缩略图长成详情页封面（侧栏本身不动，只飞幽灵层）。
  // 必须放在滚动落位之后量：头图矩形要反映最终滚动位置，否则"上一个歌单滚到中段"
  // 的位置会被当成目标。歌单会记住上次的滚动位置，滑到中段再切回来时头图已经滚出
  // 视口——这时再飞就是朝屏幕外的右上角飞，直接放弃并把快照丢掉，免得留给下一次。
  if (previousScroll > 44) discardShared();
  else {
    const stagedCover = takeShared({ kind: "playlist" });
    if (stagedCover) sharedElement(stagedCover, coverButton.querySelector(".playlist-cover"), { duration: 260 });
  }
  restoreListFocus(list, previousFocus);
  if (toolbarKey) {
    const again = detail.querySelector(`[aria-label="${CSS.escape(toolbarKey)}"], #${CSS.escape(toolbarKey)}`);
    again?.focus({ preventScroll: true });
  }
}
function playPlaylist(tracks,index) {
  const target=tracks[index];
  if(!target?.supported){toast("该格式暂不支持播放","error");return;}
  const playable=tracks.filter(t=>t.supported);
  call(api.playTracks,[playable.map(t=>t.id),playable.findIndex(t=>t.id===target.id)]);
}
function showPlaylist(id) {
  // 重复进入当前歌单不重置浏览状态；切换歌单时先记忆旧歌单，再恢复目标歌单的搜索、排序与位置。
  const sameEntry = store.activePlaylistId === id && $("#view-playlist").classList.contains("active");
  if (sameEntry) return;
  if (store.activePlaylistId && store.activePlaylistId !== id)
    playlistStates.set(store.activePlaylistId, { search, sort, scroll: $("#playlist-detail").scrollTop });
  const saved = playlistStates.get(id);
  store.activePlaylistId=id;
  search=saved?.search ?? "";sort=saved?.sort ?? "order";
  $("#playlist-search").value=search;
  navigate("playlist");
  selectPlaylist(id, { initialScroll: saved?.scroll ?? 0 });
}
// F06 定位当前歌曲：歌单页滚动到播放中的行；不在歌单或被搜索过滤时说明原因。
function locateCurrentSong(pl, tracks, detail) {
  const track = store.player?.track;
  if (!track) { toast("当前没有播放中的歌曲"); return; }
  const index = tracks.findIndex(t => t.id === track.id);
  if (index < 0) {
    toast(pl.track_ids.includes(track.id)
      ? "当前歌曲被搜索词过滤，清除搜索后可定位"
      : "当前歌曲不在此歌单中");
    return;
  }
  detail.scrollTop = Math.max(0, index * ROW_HEIGHT - detail.clientHeight / 2 + ROW_HEIGHT / 2);
  flashOnArrive(detail, `.playlist-track[data-id="${CSS.escape(track.id)}"]`);
}
function editPlaylist(pl) {
  let busy=false;
  const name=el("input",{value:pl.name,maxlength:100,"aria-label":"歌单名称"});
  const description=el("textarea",{rows:4,maxlength:2000,"aria-label":"歌单简介"},pl.description || "");
  const tags=el("input",{value:(pl.tags || []).join("，"),"aria-label":"歌单标签",placeholder:"用逗号分隔，最多 10 个"});
  const error=el("p",{class:"path-error",role:"status"});
  const save=el("button",{class:"btn primary",onclick:async()=>{
    if(busy)return;
    if(!name.value.trim()){error.textContent="请输入歌单名称";name.focus();return;}
    busy=true;save.disabled=true;
    try {await call(api.editPlaylist,[pl.id,name.value,description.value,tags.value.split(/[,，]/u).map(s=>s.trim()).filter(Boolean)]);closeModal({force:true});await playlistsView.refresh();toast("歌单已保存");}
    catch(e){error.textContent=e.message || String(e);}finally{busy=false;save.disabled=false;}
  }},"保存");
  const body=el("div",{},toolField("歌单名称",name),toolField("歌单简介",description),toolField("歌单标签",tags),error,el("div",{class:"modal-actions"},save));
  bindSingleLineSubmit(body,save);
  openModal("编辑歌单",body,{isDirty:formDirtyCheck(body),isBusy:()=>busy});
}
function renamePlaylist(pl) {
  promptDialog("重命名歌单","新名称",pl.name,async name=>{
    await call(api.renamePlaylist,[pl.id,name]);await playlistsView.refresh();
  });
}
async function refreshSmart(pl) {
  await call(api.refreshSmartPlaylist,[pl.id]);toast("智能歌单已刷新");await playlistsView.refresh();
}
// ---------- 智能歌单构建器 ----------

const SMART_FIELDS = [
  ["artist", "歌手"],
  ["album", "专辑"],
  ["albumArtist", "专辑歌手"],
  ["genre", "流派"],
  ["title", "标题"],
  ["format", "格式"],
  ["year", "年份"],
  ["duration", "时长（分钟）"],
  ["rating", "评分"],
  ["playCount", "播放次数"],
  ["added", "加入资料库天数"],
];

const TEXT_OPS = [
  ["contains", "包含"],
  ["notContains", "不包含"],
  ["equals", "等于"],
  ["notEquals", "不等于"],
];
const NUM_OPS = [
  ["equals", "等于"],
  ["gt", "大于"],
  ["lt", "小于"],
  ["gte", "不小于"],
  ["lte", "不大于"],
];
const DAY_OPS = [
  ["inLastDays", "在最近"],
  ["notInLastDays", "不在最近"],
];
const SORT_FIELDS = [
  ["title", "标题"],
  ["artist", "歌手"],
  ["album", "专辑"],
  ["year", "年份"],
  ["added", "加入时间"],
  ["playCount", "播放次数"],
  ["rating", "评分"],
  ["duration", "时长"],
];

async function openSmartBuilder() {
  let saving = false;
  const nameInput = el("input", {
    type: "text",
    placeholder: "例如：最近添加的摇滚",
  });
  const fieldSel = el(
    "select",
    {},
    ...SMART_FIELDS.map(([v, l]) => el("option", { value: v }, l)),
  );
  const opSel = el(
    "select",
    {},
    ...TEXT_OPS.map(([v, l]) => el("option", { value: v }, l)),
  );
  const valueInput = el("input", { type: "text", placeholder: "匹配值" });
  const limitInput = el("input", { type: "number", value: "100", min: "1" });
  const sortSel = el(
    "select",
    {},
    ...SORT_FIELDS.map(([v, l]) => el("option", { value: v }, l)),
  );
  const orderSel = el(
    "select",
    {},
    el("option", { value: "asc" }, "升序"),
    el("option", { value: "desc" }, "降序"),
  );
  const preview = el("div", { class: "muted small" }, "选择条件后自动预览");

  const currentRule = () => ({
    field: fieldSel.value,
    op: opSel.value,
    value: valueInput.value,
    limit: Number(limitInput.value) || 100,
    sort_by: sortSel.value,
    order: orderSel.value,
  });

  const refreshOps = () => {
    const f = fieldSel.value;
    const ops =
      f === "added"
        ? DAY_OPS
        : ["year", "duration", "rating", "playCount"].includes(f)
          ? NUM_OPS
          : TEXT_OPS;
    const prev = opSel.value;
    opSel.innerHTML = "";
    for (const [v, l] of ops) opSel.append(el("option", { value: v }, l));
    if ([...opSel.options].some((o) => o.value === prev)) opSel.value = prev;
  };

  let previewTimer = null,
    previewVersion = 0,
    alive = true;
  const runPreview = async () => {
    const version = previewVersion;
    try {
      const ids = await api.previewSmartRule(currentRule());
      if (alive && version === previewVersion)
        preview.textContent = `匹配 ${ids.length} 首`;
    } catch (error) {
      if (alive && version === previewVersion)
        preview.textContent = `预览失败：${error}`;
    }
  };
  const schedulePreview = () => {
    clearTimeout(previewTimer);
    previewVersion++;
    previewTimer = setTimeout(runPreview, 250);
  };

  fieldSel.addEventListener("change", () => {
    refreshOps();
    schedulePreview();
  });
  opSel.addEventListener("change", schedulePreview);
  valueInput.addEventListener("input", schedulePreview);
  limitInput.addEventListener("change", schedulePreview);
  sortSel.addEventListener("change", schedulePreview);
  orderSel.addEventListener("change", schedulePreview);
  refreshOps();

  const body = el(
    "div",
    { class: "smart-playlist-editor" },
    toolField("歌单名称", nameInput),
    toolSection("匹配条件", el("div", { class: "tool-form-grid" }, toolField("条件字段", fieldSel), toolField("运算符", opSel)), toolField("匹配值", valueInput)),
    toolSection("排列与数量", el("div", { class: "tool-form-grid smart-sort-grid" }, toolField("排序字段", sortSel), toolField("顺序", orderSel), toolField("数量上限", limitInput))),
    toolSection("预览", preview),
    el(
      "div",
      { class: "modal-actions" },
      el("button", { class: "btn", onclick: closeModal }, "取消"),
      el(
        "button",
        {
          class: "btn primary",
          onclick: async (e) => {
            if (saving) return;
            const name = nameInput.value.trim();
            if (!name) {
              toast("请填写歌单名称", "error");
              return;
            }
            if (!limitInput.checkValidity()) {
              limitInput.reportValidity();
              return;
            }
            const button = e.currentTarget;
            saving = true;
            button.disabled = true;
            try {
              const pl = await call(
                api.createSmartPlaylist,
                [name, currentRule()],
                (m) => toast(m, "error"),
              );
              if (pl) {
                toast(`已创建「${name}」（${pl.track_ids.length} 首）`);
                if (button.isConnected) closeModal({force:true});
                await playlistsView.refresh();
                showPlaylist(pl.id);
              }
            } finally {
              saving = false;
              button.disabled = false;
            }
          },
        },
        "创建",
      ),
    ),
  );
  body.querySelectorAll(".form-row").forEach((row, i) => {
    const input = row.querySelector("input,select");
    if (input) {
      input.id = `smart-${i}`;
      row.querySelector("label")?.setAttribute("for", input.id);
    }
  });
  bindSingleLineSubmit(body, body.querySelector(".btn.primary"));
  openModal("新建智能歌单", body, {
    isDirty: formDirtyCheck(body), isBusy: () => saving,
    onClose: () => {
      alive = false;
      previewVersion++;
      clearTimeout(previewTimer);
    },
  });
  previewTimer = setTimeout(runPreview, 100);
}
