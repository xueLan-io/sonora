import { api, convertFileSrc, coverSrc, bindCoverFallback } from "../api.js";
import { $, el, fmtTime, openModal, closeModal, toast } from "../ui.js";
import { artistCredits } from "../artist-credits.js";
import { icon } from "../icons.js";
import { store, tracksByIds, artistInfoUsable } from "../store.js";
import { navigate } from "../main.js";
import { songList } from "./song-list.js";
import { playFrom } from "./library-browser.js";
import { markAdded, takeShared, sharedElement, stageShared, discardShared } from "../motion.js";
import { openCoverGallery } from "../cover-gallery.js";

let current = null, history = [];
// 歌手页简介卡：手动编辑 + 在线获取（需要 artist_info 能力的插件），存 redb artist_meta。
function buildBioCard(artistName) {
  const text = el("p", { class: "artist-bio-text" }, "加载中…");
  const source = el("span", { class: "muted small bio-source" });
  let currentBio = "";
  const paint = bio => {
    currentBio = bio || "";
    text.classList.toggle("artist-bio-empty", !currentBio);
    text.textContent = currentBio || "这位歌手还没留下自我介绍。写两句，或让右边的按钮去网上捞一把。";
  };
  const load = async () => {
    try {
      const meta = await api.getArtistMeta(artistName);
      paint(meta?.bio || "");
      source.textContent = meta?.source ? `来源：${meta.source}` : "";
    } catch {
      paint("");
      source.textContent = "";
    }
  };
  const edit = () => {
    const area = el("textarea", { rows: 10, "aria-label": "歌手简介", class: "artist-bio-input" }, currentBio);
    const save = el("button", { class: "btn primary", onclick: async () => {
      save.disabled = true;
      try {
        await api.setArtistMeta(artistName, area.value);
        closeModal();
        toast("歌手简介已保存");
        load();
      } catch (error) { toast(error?.message || String(error), "error"); save.disabled = false; }
    } }, "保存");
    openModal(`编辑简介 · ${artistName}`, el("div", {}, area,
      el("div", { class: "modal-actions" }, el("button", { class: "btn", onclick: () => closeModal() }, "取消"), save)));
  };
  const fetchOnline = async event => {
    const button = event.currentTarget;
    button.disabled = true;
    try {
      const meta = await api.fetchArtistInfo(artistName);
      paint(meta.bio);
      source.textContent = meta.source ? `来源：${meta.source}` : "";
      toast("已获取并保存歌手简介");
    } catch (error) { toast(error?.message || String(error), "error"); }
    finally { button.disabled = false; }
  };
  const onlineButton = el("button", { class: "btn", onclick: fetchOnline }, icon("sparkles"), "在线获取");
  const syncOnlineButton = () => {
    const ok = artistInfoUsable();
    onlineButton.disabled = !ok;
    onlineButton.title = ok
      ? "去网上找这位歌手的简介"
      : "装一个歌手信息插件就能用";
  };
  syncOnlineButton();
  document.addEventListener("artist-info-availability-changed", syncOnlineButton);
  load();
  return el("section", { class: "artist-bio" },
    el("div", { class: "artist-bio-head" },
      el("h2", {}, "简介"), source,
      el("div", { class: "artist-bio-actions" },
        el("button", { class: "btn", onclick: edit }, icon("square-pen"), "编辑"),
        onlineButton)),
    text);
}
function enter(type, group, remember = true, saved = null) {
  if (!group) return;
  // S053：已经停在同一歌手/专辑页时不重复入栈、不重刷，避免反复点歌手叠加返回历史。
  const sameEntity = current?.type === type && store.activeView === type
    && (type === "artist"
      ? current.group?.artist === group.artist
      : current.group?.album === group.album && current.group?.artist === group.artist);
  if (sameEntity) return;
  if (remember) {
    const previousRoot = document.querySelector(`#view-${store.activeView}`);
    history.push({ view: store.activeView, entity: current,
      list: previousRoot?.querySelector(".shared-song-list")?.snapshot?.(),
      artistTab: ["songs", "albums", "detail"].find(key => previousRoot?.querySelector(`#artist-${key}-tab`)?.getAttribute("aria-selected") === "true") || "songs",
      albumScroll: previousRoot?.querySelector(".artist-discography")?.scrollTop || 0,
      scroll: previousRoot?.scrollTop || 0 });
  }
  current = { type, group };
  let focusSongsTab = null;
  const root = $(`#view-${type}`);
  root.querySelector(".shared-song-list")?.dispose?.();
  const tracks = tracksByIds(group.track_ids).sort((a, b) => (a.disc_no || 1) - (b.disc_no || 1) || (a.track_no || 0) - (b.track_no || 0) || a.title.localeCompare(b.title, "zh-Hans"));
  // 专辑封面取专辑内所有曲目自带的封面，按路径去重（同一张封面只留一张），
  // 分组封面排在最前；只有一张时仍可点开放大查看。
  const covers = [];
  for (const path of [group.cover_path, ...tracks.map(t => t.cover_path)]) {
    if (path && !covers.includes(path)) covers.push(path);
  }
  const art = el("div", { class: `entity-art ${type}${covers.length > 1 ? " gallery" : ""}` }, icon(type === "artist" ? "user-round" : "disc-3"));
  if (covers.length) {
    const image = el("img", { src: convertFileSrc(covers[0]), alt: "", onerror: e => e.currentTarget.remove() });
    art.append(image);
    if (type === "album") {
      art.classList.add("cover-gallery-trigger");
      art.tabIndex = 0;
      art.setAttribute("role", "button");
      art.setAttribute("aria-label", `查看专辑封面（共 ${covers.length} 张）`);
      art.title = covers.length > 1 ? `点击查看 ${covers.length} 张封面` : "点击放大封面";
      const open = () => openCoverGallery(covers, 0);
      art.onclick = open;
      art.onkeydown = event => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); open(); } };
      if (covers.length > 1) art.append(el("span", { class: "entity-art-count" }, `1 / ${covers.length}`));
    }
  }
  root.replaceChildren(el("div", { class: "entity-top" }, el("button", { class: "icon-btn", "aria-label": "返回上一页", onclick: goBack }, icon("arrow-left")), el("span", { class: "muted small" }, type === "artist" ? "歌手" : "专辑")),
    el("header", { class: "entity-hero" }, art, el("div", { class: "entity-summary" },
      el("p", { class: "muted small" }, type === "artist" ? "本地音乐 · 歌手" : `本地音乐 · 专辑${group.year ? ` · ${group.year}` : ""}`),
      el("h1", {}, type === "artist" ? group.artist || "未知歌手" : group.album || "未知专辑"),
      type === "album" ? el("button", { class: "entity-link", dataset: { artist: group.artist } }, group.artist || "未知歌手") : null,
      el("p", { class: "muted" }, `${tracks.length} 首歌曲 · ${fmtTime(tracks.reduce((n, t) => n + t.duration_ms, 0))}`),
      el("div", { class: "entity-hero-actions" },
        el("button", { class: "btn primary", disabled: !tracks.some(t => t.supported), onclick: () => playFrom(tracks, tracks.findIndex(t => t.supported)) }, icon("play"), "播放全部"),
        el("button", {
          class: "icon-btn", "aria-label": "定位当前歌曲", title: "定位当前歌曲",
          onclick: () => {
            const id = store.player?.track?.id;
            if (!id) { toast("当前没有播放中的歌曲"); return; }
            const locate = () => { if (!list.locate(id)) toast(type === "artist" ? "当前歌曲不在这位歌手的歌曲里" : "当前歌曲不在这张专辑里"); };
            if (focusSongsTab && document.querySelector("#artist-songs-tab")?.getAttribute("aria-selected") !== "true") {
              focusSongsTab();
              requestAnimationFrame(locate);
            } else locate();
          },
        }, icon("locate-fixed"))))));
  const list = songList(tracks, { label: type === "artist" ? "歌手歌曲" : "专辑歌曲" });
  if (type === "artist") {
    const bioCard = buildBioCard(group.artist || "未知歌手");
    const albums = store.albums.filter(a => a.track_ids.some(id => group.track_ids.includes(id)));
    const detail = el("section", { class: "artist-detail", id: "artist-detail-panel", role: "tabpanel", "aria-labelledby": "artist-detail-tab", hidden: true }, bioCard);
    const discography = el("section", { class: "artist-discography", id: "artist-albums-panel", role: "tabpanel", "aria-labelledby": "artist-albums-tab", hidden: true },
      el("div", { class: "artist-albums" }, ...albums.map(a => {
        const art = el("span", { class: "artist-album-cover" }, icon("disc-3"));
        const image = a.cover_path || tracksByIds(a.track_ids).find(t => t.cover_path)?.cover_path;
        if (image) {
          const img = el("img", { src: coverSrc(image, 320), alt: "", loading: "lazy", decoding: "async" });
          bindCoverFallback(img, image);
          art.append(img);
        }
        return el("button", { class: "artist-album-card", dataset: { album: a.album, albumArtist: a.artist } }, art,
          el("strong", { title: a.album }, a.album || "未知专辑"), el("small", { class: "muted" }, `${a.year ? `${a.year} · ` : ""}${a.track_ids.length} 首`));
      })));
    const songs = el("section", { class: "artist-songs", id: "artist-songs-panel", role: "tabpanel", "aria-labelledby": "artist-songs-tab" }, list);
    const tabs = el("div", { class: "artist-tabs", role: "tablist", "aria-label": "歌手内容" });
    const panels = [songs, discography, detail];
    const select = (index, focus = false) => {
      focusSongsTab = () => select(0);
      panels.forEach((panel, i) => {
        const showing = panel.hidden && index === i;
        panel.hidden = index !== i;
        // 页内标签切换属于数据变化：只淡入新出现的面板，不重跑整屏编排。
        if (showing) markAdded([panel]);
      });
      [...tabs.children].forEach((tab, i) => { tab.setAttribute("aria-selected", String(index === i)); tab.tabIndex = index === i ? 0 : -1; });
      if (focus) tabs.children[index].focus();
    };
    [["songs", `歌曲 · ${tracks.length}`], ["albums", `专辑 · ${albums.length}`], ["detail", "详情"]].forEach(([key, label], index) => tabs.append(el("button", {
      class: "tab", type: "button", id: `artist-${key}-tab`, role: "tab", "aria-controls": `artist-${key}-panel`, "aria-selected": String(index === 0), tabindex: index === 0 ? 0 : -1,
      onclick: () => select(index),
      onkeydown: event => {
        const next = ["ArrowRight", "ArrowLeft"].includes(event.key) ? (index + 1) % panels.length : event.key === "ArrowUp" ? (index + panels.length - 1) % panels.length : event.key === "Home" ? 0 : event.key === "End" ? panels.length - 1 : null;
        if (next !== null) { event.preventDefault(); select(next, true); }
      },
    }, label)));
    root.append(tabs, songs, discography, detail);
    // 滚动收纳：任一分页滚过阈值折叠头图（返回条与二级分页常驻），回到顶部展开。
    root.classList.remove("artist-collapsed");
    const watch = node => node.addEventListener("scroll", () => {
      if (node.scrollTop > 96) root.classList.add("artist-collapsed");
      else if (node.scrollTop < 8) root.classList.remove("artist-collapsed");
    }, { passive: true });
    watch(list); watch(discography); watch(detail);
    if (saved?.artistTab === "albums") select(1);
    if (saved?.artistTab === "detail") select(2);
  } else {
    root.append(list);
  }
  navigate(type);
  // 共享元素：卡片封面从原位长成头图（不是新页面重新淡入）。目标头图全程可见，
  // 幽灵层在其上方落位即移除；无暂存来源（返回、从播放页跳转）时什么都不做。
  const stagedCover = saved?.scroll > 44 ? (discardShared(), null) : takeShared({ kind: "group" });
  if (stagedCover && art.isConnected) sharedElement(stagedCover, art, { duration: 260 });
  if (saved) requestAnimationFrame(() => {
    if (!root.classList.contains("active")) return;
    root.scrollTop = saved.scroll;
    const albums = root.querySelector(".artist-discography");
    if (albums) albums.scrollTop = saved.albumScroll || 0;
    list.restore(saved.list);
  });
}
export function openArtist(name) {
  const wanted = (name || "").trim().toLocaleLowerCase();
  const credits = artistCredits(name || "");
  enter("artist", store.artists.find(a => a.artist.toLocaleLowerCase() === wanted)
    || (credits.length && store.artists.find(a => a.artist.toLocaleLowerCase() === credits[0].name.toLocaleLowerCase())));
}
export function openAlbum(name, artist) { enter("album", store.albums.find(a => a.album === name && (!artist || a.artist === artist)) || store.albums.find(a => a.album === name)); }
function goBack() {
  const previous = history.pop();
  if (previous?.entity && ["artist", "album"].includes(previous.view)) {
    const { type, group } = previous.entity;
    const fresh = type === "artist" ? store.artists.find(a => a.artist === group.artist)
      : store.albums.find(a => a.album === group.album && a.artist === group.artist);
    if (fresh) enter(type, fresh, false, previous);
    else { current = null; navigate("library"); }
  }
  else { current = null; navigate(previous?.view || "library"); }
}
export function initCollections() {
  document.addEventListener("click", async event => {
    const artist = event.target.closest("button[data-artist], span[data-artist]"); const album = event.target.closest("button[data-album]");
    if (!artist && !album) return;
    event.preventDefault(); event.stopPropagation();
    // 从全屏听歌页点歌手/专辑：先收起全屏再跳页（与旧的直接绑定行为一致）。
    if (document.body.classList.contains("listening-open")) document.dispatchEvent(new CustomEvent("close-listening"));
    if (artist) openArtist(artist.dataset.artist); else {
      // 歌手页的专辑卡同样把头图带过去；纯文字链接没有封面，快照为空即退化为普通切换。
      stageShared(album.querySelector(".artist-album-cover, .album-art") || album, { kind: "group" });
      openAlbum(album.dataset.album, album.dataset.albumArtist);
    }
  });
}
