import { reconcileRows } from "../virtual-rows.js";
import { artistCreditNodes } from "../artist-credits.js";
import { icon, setIcon } from "../icons.js";
import { eqBadge, syncEqBadges } from "../eq-badge.js";
import { qualityBadge } from "../quality-badge.js";
import { pickTracks } from "./track-picker.js";
import { api, call, coverSrc, bindCoverFallback, fadeInCover } from "../api.js";
import {
  $,
  $$,
  el,
  toast,
  fmtTime,
  fmtRating,
  showContextMenu,
  confirmDialog,
  openModal,
  closeModal,
  bindListSearch,
  flashOnArrive,
} from "../ui.js";
import { store, trackById, tracksByIds, pluginsUsable } from "../store.js";
import { fileActions, compactSongMenu, openRatingDialog } from "../song-actions.js";
import { openArtist, openAlbum } from "./collections.js";
import { playlistsView, playlistSubmenu } from "./playlists.js";
import { openTagEditor } from "./library.js";
import { refreshLibrary } from "../main.js";
import { updateFolders } from "../settings-state.js";
import { matches, visibleTracks } from "../library-data.js";
import { openLyricsDownload } from "../lyrics-download.js";
import { openCoverEditor } from "../covers.js";
import { openLosslessCheck } from "./spectrum-report.js";
import { openMetadataBatch } from "../metadata-batch.js";
import { queueActions } from "../queue-actions.js";
import { captureListFocus, restoreListFocus } from "../list-state.js";
import { createSelection } from "../list-selection.js";
import { openDecrypt, isEncryptedPath } from "../decrypt.js";
import { renderRecentVideos } from "../video-history-ui.js";
import { stageShared, markAdded, contentEntrance, EASE_SPRING } from "../motion.js";

let shownLibraryTab = "";
// 上次写进列表行的播放标记（曲目 + 播放态），用于跳过无变化的刷新。
let playerMarks = "";

let query = "",
  listed = [],
  sort = "default",
  frame = 0,
  bulk = false;
// 批量勾选：全部以唯一 ID 表达（锚点为曲目 ID 而非下标），重绘不掉选。
const selected = createSelection();
const ROW_HEIGHT = 64;
const collectionSorts = { all: "default", favorites: "default", recent: "default" };
// F01 浏览状态：各收藏分类独立记忆搜索词、页签与滚动位置，往返恢复；主动改搜索/排序仍回顶。
const collectionStates = { };
const sortKeys = new Set(["default", "title", "album", "duration_ms", "play_count", "rating", "quality"]);
// localStorage 键改名 resonance.* → sonora.*：旧值一次性搬移，保留用户排序/列偏好。
["library-sorts", "columns"].forEach((k) => {
  const next = `sonora.${k}`;
  if (localStorage.getItem(next) !== null) return;
  const legacy = localStorage.getItem(`resonance.${k}`);
  if (legacy !== null) localStorage.setItem(next, legacy);
});
try {
  const saved = JSON.parse(localStorage.getItem("sonora.library-sorts") || "{}");
  for (const key of Object.keys(collectionSorts)) if (sortKeys.has(saved?.[key])) collectionSorts[key] = saved[key];
} catch { /* Use collection defaults if the preference is unavailable. */ }
const optional = ["genre", "year", "format", "rating"];
let columns;
try {
  columns = new Set(
    JSON.parse(localStorage.getItem("sonora.columns") || "[]").filter((c) =>
      optional.includes(c),
    ),
  );
} catch {
  columns = new Set();
}

export const browsing = {
  init() {
    $("#selection-lyrics").onclick = () => openMetadataBatch(selected.ids(), "lyrics");
    $("#selection-covers").onclick = () => openMetadataBatch(selected.ids(), "covers");
    $("#metadata-batch-report").onclick = () => openMetadataBatch();
    $("#btn-decrypt").addEventListener("click", () => openDecrypt());
    $("#library-bulk").addEventListener("click", event => {
      bulk = !bulk; selected.clear();
      $("#view-library").classList.toggle("bulk-active", bulk);
      event.currentTarget.setAttribute("aria-pressed", String(bulk));
      setIcon(event.currentTarget, bulk ? "check" : "list-checks");
      event.currentTarget.title = bulk ? "完成批量操作" : "批量操作";
      render();
    });
    $$("#library-tabs .tab").forEach((tab) =>
      tab.addEventListener("click", () => {
        store.libraryTab = tab.dataset.tab;
        selected.clear();
        $("#library-body").scrollTop = 0;
        render();
      }),
    );
    bindListSearch($("#library-search"), () => {
      query = $("#library-search").value;
      selected.clear();
      $("#library-body").scrollTop = 0;
      render();
    });
    const searchControl = $(".library-search-control"), searchToggle = $("#library-search-toggle");
    searchToggle.addEventListener("click", () => {
      const open = !searchControl.classList.contains("search-open");
      searchControl.classList.toggle("search-open", open); searchToggle.setAttribute("aria-expanded", String(open));
      if (open) $("#library-search").focus();
    });
    $("#library-search").addEventListener("keydown", event => { if (event.key === "Escape") { searchControl.classList.remove("search-open"); searchToggle.setAttribute("aria-expanded", "false"); searchToggle.focus(); } });
    new ResizeObserver(() => { if ($("#view-library").classList.contains("active") && !$("#track-table").hidden) renderRows(true); }).observe($("#library-body"));
    initSelectionDrag();
    window.addEventListener("resize", syncTabUnderline, { passive: true });
    $("#library-sort").addEventListener("change", (e) => {
      sort = e.target.value;
      collectionSorts[store.libraryFilter] = sort;
      try { localStorage.setItem("sonora.library-sorts", JSON.stringify(collectionSorts)); } catch { /* Sorting still works without persisted preferences. */ }
      selected.clear();
      $("#library-body").scrollTop = 0;
      updateSortLabel();
      render();
    });
    sort = collectionSorts[store.libraryFilter];
    $("#library-sort").value = sort;
    updateSortLabel();
    $("#library-play-all").addEventListener("click", () =>
      playFrom(
        listed,
        listed.findIndex((t) => t.supported),
      ),
    );
    $("#library-locate").addEventListener("click", locateCurrentSong);
    $("#library-columns").addEventListener("click", () => {
      const menu = $("#library-column-options");
      menu.hidden = !menu.hidden;
      $("#library-columns").setAttribute("aria-expanded", String(!menu.hidden));
      positionColumnOptions();
    });
    const names = {
      genre: "流派",
      year: "年份",
      format: "格式",
      rating: "评分",
    };
    optional.forEach((c) => {
      const input = el("input", { type: "checkbox", checked: columns.has(c) });
      input.addEventListener("change", () => {
        input.checked ? columns.add(c) : columns.delete(c);
        localStorage.setItem("sonora.columns", JSON.stringify([...columns]));
        applyColumns();
        positionColumnOptions();
      });
      $("#library-column-options").append(el("label", {}, input, names[c]));
    });
    document.addEventListener("pointerdown", (e) => {
      if (!e.target.closest("#library-columns, #library-column-options"))
        closeColumns();
    });
    ["#track-select-all", "#library-select-all"].forEach((id) =>
      $(id).addEventListener("change", (e) => {
        e.target.checked ? selected.replaceAll(listed) : selected.clear();
        render();
      }),
    );
    $("#selection-delete").addEventListener("click", () =>
      removeLibraryTracks(selected.ids()),
    );
    $("#btn-add-favorites").addEventListener("click", () =>
      pickTracks(
        "批量添加到我喜欢",
        async (ids) => {
          // 成功/失败汇总由 setFavorites 统一提示，避免部分失败被全成功文案掩盖。
          await setFavorites(ids, true);
        },
        store.tracks
          .filter((t) => store.stats.get(t.id)?.favorite)
          .map((t) => t.id),
      ),
    );
    $("#selection-unfavorite").addEventListener("click", async () => {
      const ids = selected.ids();
      await setFavorites(ids, false);
      selected.clear();
      render();
    });
    $("#selection-clear").addEventListener("click", () => {
      selected.clear();
      render();
    });
    $("#selection-add").addEventListener("click", () =>
      playlistsView.pickPlaylistFor(selected.ids()),
    );
    $("#selection-queue").addEventListener("click", async () => {
      await call(api.enqueue, [selected.ids()]);
      toast(`已加入队列：${selected.size} 首`);
      document.dispatchEvent(new CustomEvent("queue-changed"));
    });
    $("#btn-scan-folder").addEventListener("click", async () => {
      const path = await call(api.pickFolder);
      if (path) await importPaths([path]);
    });
    $("#btn-scan-files").addEventListener("click", async () => {
      const paths = await call(api.pickFiles);
      if (paths?.length) await importPaths(paths);
    });
    $("#library-body").addEventListener(
      "scroll",
      () => {
        const view = $("#view-library"), top = $("#library-body").scrollTop;
        if (top > 96 && !view.classList.contains("header-collapsed")) view.classList.add("header-collapsed");
        else if (top < 8 && view.classList.contains("header-collapsed")) view.classList.remove("header-collapsed");
        if (!$("#track-table").hidden && !frame)
          frame = requestAnimationFrame(() => {
            frame = 0;
            renderRows(true);
          });
        positionColumnOptions();
      },
      { passive: true },
    );
    window.addEventListener("resize", positionColumnOptions);
    document.addEventListener("favorite-changed", render);
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && !$("#library-column-options").hidden) {
        closeColumns();
        $("#library-columns").focus();
        e.preventDefault();
      }
    });
    render();
  },
  refresh: render,
  showCollection(filter = "all") {
    // 重复进入当前入口（如已在音乐库再点侧栏按钮）不重置浏览状态；
    // 真正切换入口时先记忆旧入口，再恢复目标入口各自的搜索、页签与滚动位置。
    const sameEntry = store.libraryFilter === filter && $("#view-library").classList.contains("active");
    if (sameEntry) return;
    collectionStates[store.libraryFilter] = {
      query,
      tab: store.libraryTab,
      scroll: $("#library-body").scrollTop,
    };
    store.libraryFilter = filter;
    sort = collectionSorts[filter] || "default";
    $("#library-sort").value = sort;
    updateSortLabel();
    const saved = collectionStates[filter];
    store.libraryTab = saved?.tab || "songs";
    query = saved?.query ?? "";
    $("#library-search").value = query;
    selected.clear();
    render();
    $("#library-body").scrollTop = saved?.scroll ?? 0;
  },
  onPlayer(state) {
    // 播放时每秒有多次状态推送：曲目与播放态都没变就不必逐行重写标记
    // （行在构建时已带好当前状态，重渲染后同样成立）。
    const mark = JSON.stringify([state.track?.id, state.playing]);
    if (mark === playerMarks) return;
    playerMarks = mark;
    $$("#track-tbody tr[data-id]").forEach((row) => {
      const active = row.dataset.id === state.track?.id;
      row.classList.toggle("playing", active);
      const btn = row.querySelector(".row-play");
      if (btn) {
        setIcon(btn, active && state.playing ? "pause" : "play");
        btn.setAttribute(
          "aria-label",
          active && state.playing ? "暂停" : "播放",
        );
      }
    });
    syncEqBadges($("#track-tbody"), state.playing);
  },
};
function closeColumns() {
  $("#library-column-options").hidden = true;
  $("#library-columns").setAttribute("aria-expanded", "false");
}
function positionColumnOptions() {
  const menu = $("#library-column-options"), button = $("#library-columns");
  const toolbar = $(".library-toolbar");
  if (menu.hidden || !button?.isConnected || !toolbar?.isConnected) return;
  const box = button.getBoundingClientRect(), host = toolbar.getBoundingClientRect();
  // The collapsed toolbar floats its buttons above the zero-height toolbar;
  // anchoring to the button keeps the options next to it instead of 48px below.
  menu.style.left = "auto";
  menu.style.right = `${Math.max(0, host.right - box.right)}px`;
  menu.style.top = `${box.bottom - host.top + 6}px`;
}
function updateSortLabel() {
  const select = $("#library-sort");
  select.querySelector('[value="default"]').title = store.libraryFilter === "recent" ? "最近播放的在前" : "最新添加的在前";
  const hints = { default: select.querySelector('[value="default"]').title, title: "按歌曲名排列", album: "按专辑名、碟号和曲序排列", duration_ms: "时长从短到长", play_count: "播放次数从多到少", rating: "评分从高到低，同分按播放次数", quality: "音质从高到低，依次比较无损、采样率、位深、码率" };
  const text = `排序：${select.selectedOptions[0].textContent}（${hints[sort]}）`;
  select.title = text;
  select.setAttribute("aria-label", `歌曲${text}`);
  select.closest("label").title = text;
  // 排序方向箭头：从「默认/升序」切到「从多到少 / 从高到低」时转 180°，只动 transform。
  const arrow = select.closest("label").querySelector(".icon-btn");
  if (arrow) {
    arrow.classList.add("sort-arrow");
    // duration_ms/title/album/default 是升序，play_count/rating/quality 是降序。
    arrow.classList.toggle("desc", ["play_count", "rating", "quality"].includes(sort));
  }
}
// F06 定位当前歌曲：歌曲库滚动到播放中的行；被过滤或不在分类时说明原因。
function locateCurrentSong() {
  const track = store.player?.track;
  if (!track) { toast("当前没有播放中的歌曲"); return; }
  // 在专辑/歌手分页定位：先进入当前歌曲所属的那张专辑或那位歌手，再定位到歌曲行。
  if (store.libraryTab === "albums") {
    const album = store.albums.find(a => a.track_ids.includes(track.id));
    if (!album) { toast("当前歌曲不在音乐库的专辑列表中"); return; }
    openAlbum(album.album, album.artist);
    return;
  }
  if (store.libraryTab === "artists") {
    const artist = store.artists.find(a => a.track_ids.includes(track.id));
    if (!artist) { toast("当前歌曲不在音乐库的歌手列表中"); return; }
    openArtist(artist.artist);
    return;
  }
  if (store.libraryTab !== "songs") { store.libraryTab = "songs"; render(); }
  const index = listed.findIndex((t) => t.id === track.id);
  if (index < 0) {
    toast(
      query && !matches(track, query)
        ? "当前歌曲被搜索词过滤，清除搜索后可定位"
        : store.libraryFilter === "favorites"
          ? "当前歌曲未收藏，不在「我喜欢」中"
          : store.libraryFilter === "recent"
            ? "当前歌曲还没有播放记录，不在「最近播放」中"
            : "当前歌曲不在音乐库列表中",
    );
    return;
  }
  const body = $("#library-body");
  body.scrollTop = Math.max(0, index * ROW_HEIGHT - body.clientHeight / 2 + ROW_HEIGHT / 2);
  flashOnArrive(body, `#track-tbody tr[data-id="${CSS.escape(track.id)}"]`);
}
function applyColumns() {
  optional.forEach((c) =>
    $("#track-table").classList.toggle(`show-${c}`, columns.has(c)),
  );
  $$("#track-table .virtual-spacer td").forEach((cell) => (cell.colSpan = visibleColumnCount()));
}
function visibleColumnCount() { return Math.max(1, $$("#track-table thead th").filter(cell => getComputedStyle(cell).display !== "none").length); }
function empty(title, hint) {
  $("#library-empty-title").textContent = title;
  $("#library-empty-hint").textContent = hint;
  $("#library-empty").classList.add("show");
}
/** 标签页下划线：只在容器上写两个 CSS 变量，位置与宽度全走 transform。
 *  首帧不做过渡（否则下划线从最左侧滑过来）。 */
function syncTabUnderline() {
  const tabs = $("#library-tabs"), line = tabs?.querySelector(".tab-underline");
  if (!tabs || !line) return;
  const active = tabs.querySelector(".tab.active:not([hidden])");
  if (!active || !active.getClientRects().length) { line.classList.remove("on"); return; }
  const box = active.getBoundingClientRect(), base = tabs.getBoundingClientRect();
  const x = box.left - base.left, scale = box.width / 100;
  if (!Number.isFinite(x) || !(scale > 0)) { line.classList.remove("on"); return; }
  tabs.classList.add("has-underline");
  const first = !line.classList.contains("on");
  if (first) line.classList.add("no-transition");
  tabs.style.setProperty("--tab-x", `${Math.round(x)}px`);
  tabs.style.setProperty("--tab-scale", String(scale));
  line.classList.add("on");
  if (first) requestAnimationFrame(() => line.classList.remove("no-transition"));
}

function render() {
  if ($("#library-body").scrollTop < 8) $("#view-library").classList.remove("header-collapsed");
  $("#library-tabs").hidden = false;
  $$(".sidebar-playlist").forEach((b) =>
    b.classList.toggle(
      "active",
      store.activeView === "playlist" &&
        b.dataset.id === store.activePlaylistId &&
        $("#view-playlist").classList.contains("active"),
    ),
  );
  $("#btn-add-favorites").hidden = store.libraryFilter !== "favorites";
  $("#view-library").dataset.libraryCollection = store.libraryFilter;
  $("#recent-videos-tab").hidden = store.libraryFilter !== "recent";
  if (store.libraryFilter !== "recent" && store.libraryTab === "videos") store.libraryTab = "songs";
  $("#view-library h1").textContent =
    store.libraryFilter === "favorites"
      ? "我喜欢"
      : store.libraryFilter === "recent"
        ? "最近播放"
        : "音乐库";
  $$("#library-tabs .tab").forEach((t) => {
    t.classList.toggle("active", t.dataset.tab === store.libraryTab);
    t.setAttribute("aria-selected", String(t.dataset.tab === store.libraryTab));
  });
  syncTabUnderline();
  $("#library-body").hidden = false;
  $(".library-toolbar").hidden = false;
  $("#library-empty").classList.remove("show");
  const videos = store.libraryTab === "videos";
  $("#recent-videos").hidden = !videos;
  const tabChanged = store.libraryTab !== shownLibraryTab;
  shownLibraryTab = store.libraryTab;
  if (tabChanged) {
    const shown = videos ? $("#recent-videos")
      : store.libraryTab === "songs" ? $("#track-table")
        : store.libraryTab === "albums" ? $("#album-grid") : $("#artist-list");
    // 标签页切换属于数据变化：只淡入新出现的容器，不重跑整屏编排。
    markAdded([shown]);
  }
  if (videos) {
    $("#track-table").hidden = true;
    $("#album-grid").hidden = true;
    $("#artist-list").hidden = true;
    $(".library-toolbar").hidden = true;
    listed = []; selected.clear(); updateSelection();
    renderRecentVideos();
    return;
  }
  const table = store.libraryTab === "songs";
  $("#track-table").hidden = !table;
  $("#album-grid").hidden = table || store.libraryTab !== "albums";
  $("#artist-list").hidden = table || store.libraryTab !== "artists";
  if (table) {
    paintArtistRail(null);
    listed = visibleTracks(store.tracks,store.stats,store.libraryFilter,query,sort);
    // 锚点与勾选都以曲目 ID 表达：异步重绘（切歌 / 扫描完成 / 收藏变化）不掉选，
    // 只有已从音乐库消失的 ID 会被清理；仅离开可见窗口的勾选保留。
    selected.bind(listed, store.tracks.map((t) => t.id));
    $("#track-table").setAttribute("aria-rowcount", String(listed.length + 1));
    $("#track-count").textContent = `${listed.length} 首`;
    renderRows();
    updateSelection();
    applyColumns();
    if (!listed.length)
      empty(
        query
          ? "没有找到匹配的歌曲"
          : store.libraryFilter === "favorites"
            ? "还没有收藏的歌曲"
            : store.libraryFilter === "recent"
              ? "还没有播放记录"
              : "音乐库还是空的",
        query
          ? "试试其他关键词，或清除搜索"
          : "导入音乐，点击歌曲旁的爱心即可收藏",
      );
  } else {
    const album = store.libraryTab === "albums";
    const groups = (album ? store.albums : store.artists).filter((g) =>
      g.track_ids.some((id) => {
        const t = trackById(id);
        return (
          t &&
          matches(t, query) &&
          (store.libraryFilter === "favorites"
            ? store.stats.get(id)?.favorite
            : store.libraryFilter === "recent"
              ? store.stats.get(id)?.last_played > 0
              : true)
        );
      }),
    );
    if (!album) groups.sort((a, b) => {
      const ia = ALPHA_LETTERS.indexOf(artistInitial(a.artist)), ib = ALPHA_LETTERS.indexOf(artistInitial(b.artist));
      return (ia < 0 ? ALPHA_LETTERS.length : ia) - (ib < 0 ? ALPHA_LETTERS.length : ib)
        || nameCollator.compare(a.artist || "", b.artist || "");
    });
    const wrap = $(album ? "#album-grid" : "#artist-list");
    const groupTracks = (g) =>
      visibleTracks(
        tracksByIds(g.track_ids),
        store.stats,
        store.libraryFilter,
        query,
        sort,
      );
    listed = [
      ...new Map(groups.flatMap(groupTracks).map((t) => [t.id, t])).values(),
    ];
    selected.bind(listed, store.tracks.map((t) => t.id));
    paintArtistRail(album ? null : groups);
    const children = [];
    let lastLetter = null;
    children.push(...groups.flatMap((g) => {
        const letter = album ? null : artistInitial(g.artist);
        const head = !album && letter !== lastLetter
          ? (lastLetter = letter, el("div", { class: "artist-letter-head", id: `artist-letter-${letter}` }, letter))
          : null;
        const members = groupTracks(g),
          n = members.filter((t) => selected.has(t.id)).length;
        const checkbox = el("input", {
          type: "checkbox",
          class: "group-checkbox",
          checked: n === members.length && n > 0,
          "aria-label": `选择 ${g.album || g.artist} 的 ${members.length} 首歌曲`,
        });
        checkbox.indeterminate = n > 0 && n < members.length;
        checkbox.addEventListener("change", () => {
          members.forEach((t) =>
            checkbox.checked ? selected.add(t.id) : selected.delete(t.id),
          );
          render();
          [...wrap.querySelectorAll(".group-checkbox")]
            .find(
              (c) =>
                c.getAttribute("aria-label") ===
                checkbox.getAttribute("aria-label"),
            )
            ?.focus({ preventScroll: true });
        });
        if (!album) {
          return [head, el(
            "div",
            { class: `group-card artist-group ${n ? "selected" : ""}` },
            checkbox,
            el(
              "button",
              {
                class: "artist-row",
                title: g.artist,
                onclick: (event) => openGroup(g, false, event.currentTarget),
              },
              artwork(members[0], "artist-avatar", 320),
              el(
                "div",
                {},
                el("div", { class: "artist-name" }, g.artist),
                el("div", { class: "artist-meta" }, `${members.length} 首`),
              ),
            ),
          )];
        }
        // 卡片样式只由内容决定：有封面走「封面内嵌文字」，无封面走「字形封面」。
        // 不再把第一张放大成横幅卡：形状跟着排序位置走，筛选或换排序后就会落到别的专辑上。
        const name = g.album || "未命名专辑";
        const meta = `${g.artist ? `${g.artist} · ` : ""}${members.length} 首`;
        const hasCover = !!members[0]?.cover_path;
        const style = hasCover ? "cover" : "initial";
        const art = style === "initial"
          ? el("span", { class: "tile-art tile-monogram", "aria-hidden": "true" }, albumInitials(name))
          : artwork(members[0], "album-art", 320);
        const caption = el(
          "span",
          { class: "tile-embed" },
          el("strong", { class: "tile-name" }, name),
          el("span", { class: "tile-meta" }, meta),
        );
        return [el(
          "div",
          { class: `group-card album-tile tile-${style} ${n ? "selected" : ""}` },
          checkbox,
          el(
            "button",
            {
              class: "album-card",
              title: name,
              "aria-label": `${name}，${meta}`,
              onclick: (event) => openGroup(g, true, event.currentTarget),
            },
            art,
            caption,
          ),
        )];
      }));
    // replaceChildren 与 el() 不同：它不会跳过 null，会把 null 变成 "null" 文本节点。
    wrap.replaceChildren(...children.filter(Boolean));
    syncArtistRail();
    // 网格首屏由视图激活时的 CSS 编排接管；筛选 / 排序 / 搜索只淡入新增项。
    contentEntrance(wrap.children, wrap);
    $("#track-count").textContent =
      `${groups.length} ${album ? "张专辑" : "位歌手"}`;
    updateSelection();
    if (!groups.length) empty("没有匹配的内容", "清除搜索，或导入音乐");
  }
  $("#library-columns").hidden = !table;
  $("#library-sort").closest("label").hidden = !table;
  $("#library-select-all").closest("label").hidden = !bulk;
  $("#library-play-all").disabled = !listed.some((t) => t.supported);
}
// 歌手页默认按拼音排序：用中文排序器定序，再按首字母分段，不另设排序按钮。
const nameCollator = new Intl.Collator("zh-CN", { numeric: true, sensitivity: "base" });
const ALPHA_LETTERS = "ABCDEFGHJKLMNOPQRSTWXYZ".split("");
// 每个首字母取一个拼音打头的参照字，中文排序器可直接比较出归属。
const ALPHA_SAMPLES = ["阿", "八", "擦", "大", "饿", "发", "嘎", "哈", "击", "喀", "垃", "妈", "拿", "哦", "啪", "期", "然", "撒", "塌", "挖", "昔", "压", "匝"];
function artistInitial(name) {
  const text = String(name || "").trim();
  if (!text) return "#";
  const first = text[0];
  if (/[a-z]/i.test(first)) return first.toUpperCase();
  if (!/[\u4e00-\u9fff]/.test(first)) return "#";
  let index = -1;
  for (let i = 0; i < ALPHA_SAMPLES.length; i++) {
    if (nameCollator.compare(first, ALPHA_SAMPLES[i]) >= 0) index = i;
  }
  return index < 0 ? "#" : ALPHA_LETTERS[index];
}
// 字母索引贴在曲目列表右侧竖排：点字母直达分段，滚动时高亮当前所在分段。
// 索引挂在 #view-library 上（不是滚动容器内），否则会跟着列表一起滚走。
let alphaRail = null;
let alphaScrollBound = false;
let alphaFrame = 0;

function paintArtistRail(groups) {
  if (!groups?.length) {
    if (alphaRail) alphaRail.hidden = true;
    return;
  }
  const view = $("#view-library");
  const body = $("#library-body");
  if (!view || !body) return;
  if (!alphaRail) {
    alphaRail = el("div", { id: "artist-alpha-rail", class: "artist-alpha", role: "navigation", "aria-label": "歌手字母索引" });
    view.append(alphaRail);
  }
  const available = new Set(groups.map(g => artistInitial(g.artist)));
  alphaRail.replaceChildren(...[...ALPHA_LETTERS, "#"].map(letter => el("button", {
    type: "button", class: "artist-alpha-btn", "aria-label": `跳到 ${letter} 开头的歌手`,
    disabled: !available.has(letter), title: available.has(letter) ? `跳到 ${letter}` : `没有 ${letter} 开头的歌手`,
    onclick: () => {
      const head = document.getElementById(`artist-letter-${letter}`);
      if (!head) return;
      body.scrollTop += head.getBoundingClientRect().top - body.getBoundingClientRect().top - 8;
      syncArtistRail();
    },
  }, letter)));
  alphaRail.hidden = false;
  // 竖直居中在曲目列表区域里，而不是连页头一起算。
  const band = body.getBoundingClientRect();
  alphaRail.style.top = `${Math.round(band.top - view.getBoundingClientRect().top + band.height / 2)}px`;
  if (!alphaScrollBound) {
    alphaScrollBound = true;
    body.addEventListener("scroll", () => {
      if (alphaFrame) return;
      alphaFrame = requestAnimationFrame(() => { alphaFrame = 0; syncArtistRail(); });
    }, { passive: true });
  }
}

function syncArtistRail() {
  if (!alphaRail || alphaRail.hidden) return;
  const body = $("#library-body"), list = $("#artist-list");
  if (!body || !list) return;
  const heads = list.querySelectorAll(".artist-letter-head");
  if (!heads.length) return;
  const edge = body.getBoundingClientRect().top + 8;
  let current = heads[0].id;
  for (const head of heads) {
    if (head.getBoundingClientRect().top <= edge) current = head.id;
    else break;
  }
  for (const button of alphaRail.children) {
    if (`artist-letter-${button.textContent}` === current) button.setAttribute("aria-current", "true");
    else button.removeAttribute("aria-current");
  }
}
// 无封面专辑用名字本身做图形，避免一排相同的占位图标让人反复确认。
function albumInitials(name) {
  const text = String(name || "").trim();
  if (!text) return "♪";
  const cjk = text.match(/[\u4e00-\u9fff]/gu);
  if (cjk) return cjk.slice(0, 2).join("");
  const words = text.split(/[\s/_-]+/u).filter(Boolean);
  return words.length > 1
    ? words.slice(0, 2).map(word => word[0]).join("").toUpperCase()
    : text.slice(0, 2).toUpperCase();
}

// size 与展示尺寸匹配即可：列表行 96、专辑/歌手卡片 320。
// 用原图会让 Chromium 解码出 4–36 MB 的位图，几百张就把解码缓存撑满。
// eager 只给虚拟列表的行用：行数已经被窗口限制在 30 行内，懒加载反而是拖滚动条时
// "先空一拍再出图"的来源；专辑网格是整表铺开，必须继续 lazy。
function artwork(t, className = "track-art", size = 96, eager = false) {
  const box = el(
    "span",
    { class: className },
    el("span", { class: "cover-fallback" }, icon("disc-3")),
  );
  if (t?.cover_path) {
    const img = el("img", {
      src: coverSrc(t.cover_path, size),
      alt: "",
      loading: eager ? "eager" : "lazy",
      decoding: "async",
    });
    fadeInCover(img);
    bindCoverFallback(img, t.cover_path);
    box.append(img);
  }
  return box;
}
/** 打开分组详情：先在点击瞬间量下卡片封面，详情页头图接同一张图飞过去
 *  （视图一隐藏就量不出矩形，所以快照必须在 navigate 之前取）。 */
function openGroup(g, album, source) {
  stageShared(source?.querySelector(".album-art, .artist-avatar") || source, { kind: "group" });
  if (album) openAlbum(g.album, g.artist); else openArtist(g.artist);
}
function updateSelection() {
  const n = bulk ? selected.size : 0;
  $("#selection-count").textContent = n
    ? `已选择 ${n} 首`
    : bulk ? "选择需要操作的歌曲" : "";
  [
    "#selection-add",
    "#selection-queue",
    "#selection-lyrics",
    "#selection-covers",
    "#selection-delete",
    "#selection-clear",
  ].forEach((id) => ($(id).hidden = !n));
  $("#selection-unfavorite").hidden = !n || store.libraryFilter !== "favorites";
  // 勾选可能包含不在当前视图的曲目（异步重绘后保留），按“视图内覆盖数”呈现全选态。
  const covered = listed.filter((t) => selected.has(t.id)).length;
  ["#track-select-all", "#library-select-all"].forEach((id) => {
    $(id).checked = listed.length > 0 && covered === listed.length;
    $(id).indeterminate = covered !== listed.length && (covered > 0 || n > 0);
    $(id).disabled = !listed.length;
  });
}
function select(id, e = {}) {
  if(!bulk){selected.clear();return;}
  if (e.shiftKey) {
    // 复选框的 shift 点击（带 ctrl 标记）追加范围；普通行 shift 点击替换范围。
    selected.rangeTo(id, Boolean(e.ctrlKey || e.metaKey));
  } else if (e.ctrlKey || e.metaKey) {
    selected.toggle(id);
  } else if (e.toggle) {
    // 批量模式下点击行本体：切换勾选而不是清空重选——
    // 点歪一点点（落在行上而非复选框）不应丢掉前面勾过的所有项。
    selected.toggle(id);
  } else {
    selected.solo(id);
  }
  syncSelectionRows();
  updateSelection();
}
function syncSelectionRows() {
  $$("#track-tbody tr[data-id]").forEach((row) => {
    const active = selected.has(row.dataset.id);
    row.classList.toggle("selected", active);
    row.setAttribute("aria-selected", String(active));
    row.querySelector("input").checked = active;
  });
}

// ---------- 批量刷选：按住行首复选框上下拖动，指针经过的行连续勾选 ----------
// 起点决定「刷」的方向：起点未选就一路选中，起点已选就一路取消。拖动超过 4px
// 才进入刷选，单纯点一下仍然走原生 click（否则松手会被自己的 click 翻回去）。
let dragState = null;
let suppressSelectClick = false;
let selectionFrame = 0;

function scheduleSelectionPaint() {
  if (selectionFrame) return;
  selectionFrame = requestAnimationFrame(() => {
    selectionFrame = 0;
    syncSelectionRows();
    updateSelection();
  });
}

function paintRow(id) {
  if (!dragState || !id || id === dragState.last) return;
  dragState.last = id;
  if (dragState.want) selected.add(id); else selected.delete(id);
  scheduleSelectionPaint();
}

function selectionHit(x, y) {
  return document.elementFromPoint(x, y)?.closest?.("tr[data-id]")?.dataset.id || "";
}

function initSelectionDrag() {
  const tbody = $("#track-tbody"), body = $("#library-body");
  if (!tbody || !body) return;
  let scrollFrame = 0, hitFrame = 0;

  // 拖到列表上下边缘时持续滚动；滚动一帧后再命中，避免用旧行的位置算新行。
  const edgeScroll = () => {
    scrollFrame = 0;
    if (!dragState) return;
    const rect = body.getBoundingClientRect();
    const edge = 40;
    const dir = dragState.y < rect.top + edge ? -1 : dragState.y > rect.bottom - edge ? 1 : 0;
    if (!dir) return;
    const before = body.scrollTop;
    body.scrollTop += dir * 18;
    if (body.scrollTop !== before && !hitFrame) {
      hitFrame = requestAnimationFrame(() => {
        hitFrame = 0;
        paintRow(selectionHit(dragState?.x ?? 0, dragState?.y ?? 0));
      });
    }
    scrollFrame = requestAnimationFrame(edgeScroll);
  };

  tbody.addEventListener("pointerdown", (event) => {
    if (!bulk || event.button !== 0) return;
    const box = event.target.closest?.('input[data-focus="select"]');
    const row = box?.closest("tr[data-id]");
    if (!row) return;
    dragState = {
      pointer: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      x: event.clientX,
      y: event.clientY,
      startId: row.dataset.id,
      last: "",
      started: false,
      want: !selected.has(row.dataset.id),
    };
  });

  window.addEventListener("pointermove", (event) => {
    if (!dragState || event.pointerId !== dragState.pointer) return;
    dragState.x = event.clientX;
    dragState.y = event.clientY;
    if (!dragState.started) {
      if (Math.hypot(event.clientX - dragState.startX, event.clientY - dragState.startY) < 4) return;
      dragState.started = true;
      document.body.classList.add("selection-dragging");
      paintRow(dragState.startId);
      if (!scrollFrame) scrollFrame = requestAnimationFrame(edgeScroll);
    }
    paintRow(selectionHit(event.clientX, event.clientY));
  }, { passive: true });

  const finish = (event) => {
    if (!dragState || event.pointerId !== dragState.pointer) return;
    const dragged = dragState.started;
    dragState = null;
    document.body.classList.remove("selection-dragging");
    if (scrollFrame) { cancelAnimationFrame(scrollFrame); scrollFrame = 0; }
    if (hitFrame) { cancelAnimationFrame(hitFrame); hitFrame = 0; }
    if (!dragged) return;
    // 松手那一下的 click 会把起点/落点翻回去：吞掉这一次 click。
    // click 有时会晚于 pointerup 一个任务派发，用 120ms 窗口兜住，而不是 0。
    suppressSelectClick = true;
    setTimeout(() => { suppressSelectClick = false; }, 120);
  };
  window.addEventListener("pointerup", finish);
  window.addEventListener("pointercancel", finish);

  tbody.addEventListener("click", (event) => {
    if (!suppressSelectClick) return;
    suppressSelectClick = false;
    event.preventDefault();
    event.stopPropagation();
  }, true);
}

const rowCache = new Map();
function renderRows(preserve = false) {
  if (!preserve) rowCache.clear();
  const tbody = $("#track-tbody"),
    body = $("#library-body");
  const focused = captureListFocus(tbody);
  const start = Math.max(
      0,
      Math.floor(Math.max(0, body.scrollTop - 40) / ROW_HEIGHT) - 6,
    ),
    end = Math.min(
      listed.length,
      start + Math.ceil(body.clientHeight / ROW_HEIGHT) + 14,
    );
  const rows = [];
  const spacer = (n) =>
    el(
      "tr",
      { class: "virtual-spacer", "aria-hidden": true },
      el("td", {
        colspan: visibleColumnCount(),
        style: `height:${n * ROW_HEIGHT}px;padding:0;border:0`,
      }),
    );
  if (start) rows.push(spacer(start));
  const windowIds = new Set();
  for (let i = start; i < end; i++) {
    const t = listed[i];
    windowIds.add(t.id);
    // 行缓存按曲目 ID 键控：列表重排时复用同一行元素，勾选框状态不会错位。
    if (!rowCache.has(t.id)) rowCache.set(t.id, trackRow(t, i));
    rows.push(rowCache.get(t.id));
  }
  if (end < listed.length) rows.push(spacer(listed.length - end));
  for (const id of rowCache.keys()) if (!windowIds.has(id)) rowCache.delete(id);
  reconcileRows(tbody, rows);
  restoreListFocus(tbody, focused);
  browsing.onPlayer(store.player ?? {});
}
function trackRow(t, i) {
  const checkbox = el("input", {
    dataset: { focus: "select" },
    type: "checkbox",
    checked: selected.has(t.id),
    "aria-label": `选择 ${t.title}`,
    tabindex: 0,
  });
  checkbox.addEventListener("click", (e) => {
    e.stopPropagation();
    select(t.id, { ctrlKey: true, shiftKey: e.shiftKey });
  });
  const favorite = store.stats.get(t.id)?.favorite ?? false;
  const fav = el(
    "button",
    {
      class: `icon-btn favorite-btn ${favorite ? "is-favorite" : ""}`,
      dataset: { focus: "favorite" },
      "aria-label": `${favorite ? "取消收藏" : "收藏"} ${t.title}`,
      "aria-pressed": favorite,
      onclick: async (e) => {
        e.stopPropagation();
        await toggleFavorite(t.id, e.currentTarget);
      },
    },
    icon("heart"),
  );
  const play = el(
    "button",
    {
      class: "icon-btn row-play",
      dataset: { focus: "play" },
      "aria-label": `播放 ${t.title}`,
      disabled: !t.supported,
      onclick: (e) => {
        e.stopPropagation();
        if (store.player?.track?.id === t.id) call(api.toggle);
        else playFrom(listed, i);
      },
    },
    icon("play"),
  );
  const more = el(
    "button",
    {
      class: "icon-btn row-more",
      dataset: { focus: "more" },
      "aria-label": `${t.title} 的更多操作`,
      onclick: (e) => {
        e.stopPropagation();
        const r = e.currentTarget.getBoundingClientRect();
        trackContextMenu({ clientX: r.right, clientY: r.bottom }, t, listed, i);
      },
    },
    icon("more-horizontal"),
  );
  const row = el(
    "tr",
    {
      class: `${selected.has(t.id) ? "selected" : ""}${store.player?.track?.id === t.id ? " playing" : ""}`,
      tabindex: t.id === selected.anchorId() ? 0 : -1,
      "aria-selected": selected.has(t.id),
      "aria-rowindex": i + 2,
      dataset: { id: t.id, index: i },
      onclick: (e) => {
        select(t.id, e.ctrlKey || e.shiftKey ? e : { toggle: true });
        row.focus({ preventScroll: true });
      },
      ondblclick: (e) => {
        if (!e.target.closest("button,input")) playFrom(listed, i);
      },
      oncontextmenu: (e) => {
        e.preventDefault();
        if (!selected.has(t.id)) select(t.id, { toggle: true });
        trackContextMenu(e, t, listed, i);
      },
      onkeydown: (e) => {
        if (e.target !== row) return;
        if (e.key === "Enter") {
          e.preventDefault();
          playFrom(listed, i);
        } else if (e.key === " ") {
          e.preventDefault();
          select(t.id, { ctrlKey: true });
        } else if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
          e.preventDefault();
          const r = row.getBoundingClientRect();
          trackContextMenu(
            { clientX: r.left + 80, clientY: r.bottom },
            t,
            listed,
            i,
          );
        } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          e.stopPropagation();
          const next = Math.max(
            0,
            Math.min(listed.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)),
          );
          select(listed[next].id, e);
          const wrap = $("#library-body"),
            top = next * ROW_HEIGHT;
          if (
            top < wrap.scrollTop ||
            top + ROW_HEIGHT > wrap.scrollTop + wrap.clientHeight - 40
          )
            wrap.scrollTop = top;
          renderRows();
          $(`#track-tbody tr[data-index="${next}"]`)?.focus({
            preventScroll: true,
          });
        }
      },
    },
    el("td", { class: "col-select" }, checkbox),
    el(
      "td",
      { class: "col-index" },
      el("span", { class: "row-number" }, String(i + 1)),
      el("span", { class: "row-eq" }, eqBadge({ playing: !!store.player?.playing })),
      play,
    ),
    el(
      "td",
      { class: `col-title ${t.supported ? "" : "unsupported"}` },
      el(
        "div",
        { class: "song-cell" },
        artwork(t, "track-art", 96, true),
        el(
          "div",
          { class: "song-text" },
          el("div", { class: "song-title", title: t.title }, qualityBadge(t, 20), t.title),
          el(
            "div",
            { class: "song-artist", title: t.artist },
            ...artistCreditNodes(t.artist || "未知歌手", { className: "entity-link", extra: { focus: "artist" } }),
          ),
        ),
        !t.supported ? el("span", { class: "muted small" }, "不支持") : null,
      ),
    ),
    el("td", { class: "col-album" }, el("button", {class:"entity-link", title:t.album,dataset:{album:t.album,albumArtist:t.album_artist,focus:"album"}},t.album || "未知专辑")),
    el("td", { class: "col-genre" }, t.genre || "—"),
    el("td", { class: "col-year" }, t.year || "—"),
    el("td", { class: "col-format" }, t.format),
    el("td", { class: "col-duration" }, fmtTime(t.duration_ms)),
    el("td", { class: "col-rating" }, fmtRating(store.stats.get(t.id)?.rating)),
    el("td", { class: "col-actions" }, fav, more),
  );
  return row;
}
export function playFrom(tracks, index) {
  const target = tracks[index];
  if (!target) return;
  if (!target.supported) {
    toast("该格式暂不支持播放", "error");
    return;
  }
  const playable = tracks.filter((t) => t.supported);
  call(api.playTracks, [
    playable.map((t) => t.id),
    playable.findIndex((t) => t.id === target.id),
  ]);
}
const pendingFavorites = new Set();
export async function toggleFavorite(id, source = null) {
  if (pendingFavorites.has(id)) return;
  pendingFavorites.add(id);
  source?.setAttribute("aria-disabled", "true");
  try {
  const sourceSelector = source?.id ? `#${CSS.escape(source.id)}` : source?.closest("[data-id]") ? `[data-id="${CSS.escape(id)}"] .favorite-btn` : null;
  const sourceList = source?.closest(".shared-song-list,#track-table,#playlist-detail");
  const next = !(store.stats.get(id)?.favorite ?? false),
    stats = await call(api.setFavorite, [id, next]);
  store.stats.set(id, stats);
  document.dispatchEvent(new CustomEvent("favorite-changed", { detail: id }));
  const target = source?.isConnected ? source : sourceSelector
    ? (sourceList?.isConnected ? sourceList.querySelector(sourceSelector) : [...document.querySelectorAll(sourceSelector)].find(node => node.getClientRects().length)) : null;
  // 心形弹性：只在本次点击的目标上播，避免列表重绘时所有已收藏行一起跳。
  if (target && !store.settings.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
    target.animate([{ transform: "scale(1)" }, { transform: "scale(1.3)" }, { transform: "scale(1)" }],
      { duration: 220, easing: EASE_SPRING });
  }
  } finally { pendingFavorites.delete(id); source?.removeAttribute("aria-disabled"); }
}
async function setFavorites(ids, favorite) {
  // F19 批量命令化：一次命令完成全部写入；单项失败不中断剩余项。
  // 逐项错误静默（不逐条堆叠 toast），结束后统一给出成功/失败汇总。
  let ok = 0,
    failed = 0,
    lastError = null;
  const verb = favorite ? "收藏" : "取消收藏";
  try {
    const result = await call(api.setFavoritesBatch, [ids, favorite], () => {});
    for (const item of result.succeeded) store.stats.set(item.id, item.stats);
    ok = result.succeeded.length;
    failed = result.failed.length;
    lastError = result.failed[0]?.error ?? null;
  } catch {
    // call 已 toast；此处保持 favorite-changed 刷新，使可见状态与真实数据一致
    failed = ids.length;
  }
  document.dispatchEvent(new CustomEvent("favorite-changed"));
  if (failed)
    toast(
      `${verb} ${ok} 首，${failed} 首失败${lastError ? `：${lastError}` : ""}`,
      "error",
    );
  else if (ids.length > 1) toast(`已${verb} ${ok} 首`);
}
function trackContextMenu(e, track, list, index) {
  const ids =
    selected.has(track.id) && selected.size > 1 ? selected.ids() : [track.id];
  showContextMenu(e.clientX, e.clientY, compactSongMenu([
    {
      label: ids.length > 1 ? `播放选中的 ${ids.length} 首` : "播放",
      disabled: !tracksByIds(ids).some(t => t.supported),
      action: () => {
        const selectedTracks = tracksByIds(ids);
        return ids.length > 1
          ? playFrom(
              selectedTracks,
              selectedTracks.findIndex((t) => t.supported),
            )
          : playFrom(list, index);
      },
    },
    ...queueActions(ids),
    playlistSubmenu(ids),
    {
      label: store.stats.get(track.id)?.favorite ? "取消收藏" : "收藏",
      action: () => toggleFavorite(track.id),
    },
    "-",
    { label: "编辑标签…", action: () => openTagEditor(track) },
    { label: "补全 / 更换封面…", action: () => openCoverEditor(track) },
    { label: "快速下载歌词…", disabled: !pluginsUsable(), action: () => openLyricsDownload(track) },
    ...fileActions(track),
    {
      label: "评分…",
      action: () => openRatingDialog(track, () => render()),
    },
    { label: "导出音频诊断…", action: async () => {
      const directory = await call(api.exportAudioDiagnostics, [track.id]);
      if (directory) toast(`诊断已导出到 ${directory}`, "info", 6000);
    } },
    { label: "频谱 / 假无损检测…", action: () => openLosslessCheck(track) },
    {
      label: ids.length > 1 ? `移除选中的 ${ids.length} 首…` : "从音乐库移除…",
      danger: true,
      action: () => removeLibraryTracks(ids),
    },
  ]));
}
let importWrites = Promise.resolve(),
  importsPending = 0;
export function importPaths(paths) {
  const batch = [...new Set(paths)];
  if (importsPending++) toast("已加入导入任务，当前任务完成后继续");
  const task = importWrites.catch(() => {}).then(() => importBatch(batch));
  importWrites = task;
  return task.finally(() => importsPending--);
}
async function importBatch(paths) {
  try {
    const encrypted = paths.filter(isEncryptedPath);
    paths = paths.filter(path => !isEncryptedPath(path));
    if (!paths.length && encrypted.length) { await openDecrypt(encrypted); return; }
    const entries = await api.classifyPaths(paths);
    if (!entries.length) throw new Error("未获得有效文件路径，请使用导入按钮");
    let cancelled = false;
    let added = 0,
      updated = 0,
      relocated = 0,
      merged = 0,
      failed = 0,
      errors = [];
    const collect = (r) => {
      added += r.added;
      updated += r.updated;
      relocated += r.relocated || 0;
      merged += r.merged || 0;
      failed += r.failed;
      errors.push(...(r.errors ?? []));
    };
    for (const [path, dir] of entries.filter(([, dir]) => dir)) {
      const result = await api.scanFolder(path);
      collect(result);
      await updateFolders(path);
      // F16 取消后已完成部分保留、文件夹登记不变，但不再继续扫描后续条目
      if (result.cancelled) { cancelled = true; break; }
    }
    const files = entries.filter(([, dir]) => !dir).map(([path]) => path);
    if (files.length && !cancelled) collect(await api.scanFiles(files));
    await refreshLibrary();
    toast(
      `${cancelled ? "已取消导入：" : "导入完成："}新增 ${added}，更新 ${updated}${relocated ? `，重定位 ${relocated}` : ""}${merged ? `，合并重复 ${merged}` : ""}${failed ? `，失败 ${failed}` : ""}`,
      failed ? "error" : "info",
    );
    if (encrypted.length) await openDecrypt(encrypted);
    if (errors.length)
      openModal(
        "部分文件导入失败",
        el(
          "div",
          {},
          el(
            "p",
            {},
            `${failed} 个文件未导入，可以修复文件后重试。失败原因如下，可选择复制${failed > errors.length ? `（仅列出前 ${errors.length} 条，其余失败原因相同类型）` : "（完整清单）"}：`,
          ),
          el("textarea", { class:"full-path import-error-report", readonly:true, rows:10, "aria-label":"完整导入失败报告" }, errors.join("\n\n")),
        ),
      );
  } catch (error) {
    toast(`导入失败：${error}`, "error");
  }
}

export function removeLibraryTracks(ids) {
  const unique = [...new Set(ids)];
  if (!unique.length) return;
  confirmDialog(
    `从音乐库移除 ${unique.length} 首`,
    "音乐文件保留，歌曲会从所有歌单中同步移除。重新扫描文件夹后可能再次加入。",
    async () => {
      const count = await call(api.removeTracks, [unique]);
      selected.clear();
      await refreshLibrary();
      await playlistsView.refresh();
      toast(`已从音乐库移除 ${count} 首，音乐文件保留`);
    },
    "移除所选",
  );
}
