import { api, convertFileSrc } from "./api.js";
import { el, toast, openModal, closeModal, confirmDialog, fmtTime, bindSingleLineSubmit } from "./ui.js";
import { refreshLibrary } from "./main.js";
import { pluginsUsable, store } from "./store.js";
import { icon } from "./icons.js";
import { toolSection, toolNote, toolField } from "./tool-ui.js";

/** 歌单内换封面时传 playlistId：写库前会按图片字节去重，避免歌单里出现两张一模一样的图。 */
export async function openCoverEditor(track, { playlistId = "" } = {}) {
  if (!track) return;
  // 插件停用/缺席时不再整体挡掉对话框：在线搜索区禁用并说明，本地图片选择照常可用
  const pluginsOk = pluginsUsable();
  let alive = true, busy = false, request = 0;
  const title = el("input", { value: track.title, "aria-label": "封面搜索歌名" });
  const artist = el("input", { value: track.artist, "aria-label": "封面搜索歌手" });
  const source = el("select", { "aria-label": "封面搜索来源" }, el("option", { value: "all" }, "全部来源"), el("option", { value: "apple" }, "Apple Music（日本 / 中国 / 美国）"), el("option", { value: "netease" }, "网易云音乐"));
  const status = el("div", { class: "muted small", role: "status" });
  const results = el("div", { class: "cover-results" });
  const current = track.cover_path ? el("img", { class: "cover-editor-current", src: convertFileSrc(track.cover_path), alt: "当前封面" }) : null;

  const fromUrl = url => force => playlistId
    ? api.setPlaylistTrackCover(playlistId, track.id, { url }, force)
    : api.setTrackCover(track.id, url);
  const fromFile = force => async () => {
    if (!playlistId) return api.importTrackCover(track.id);
    const image = await api.pickCoverImage();
    if (!image) return null;
    return api.setPlaylistTrackCover(playlistId, track.id, { image }, force);
  };

  async function save(apply, force = false) {
    if (busy) return;
    busy = true; body.setAttribute("aria-busy", "true");
    try {
      const saved = await apply(force);
      if (saved?.status === "duplicate") {
        status.replaceChildren(el("div", { class: "cover-duplicate", role: "alert" },
          el("p", {}, `《${saved.duplicate_title || "另一首歌曲"}》已经使用了这张封面。`),
          el("div", { class: "modal-actions" },
            el("button", { class: "btn", onclick: () => { status.textContent = "已取消，封面未改动"; } }, "换一张"),
            el("button", { class: "btn primary", onclick: () => { status.textContent = ""; save(apply, true); } }, "仍要使用"))));
        return;
      }
      if (!saved || !alive) return;
      await refreshLibrary();
      document.dispatchEvent(new CustomEvent("playlist-cover-changed", { detail: playlistId }));
      closeModal({ force: true });
      toast(saved.sidecar_saved ? "封面已保存，重新扫描或更换资料目录后可自动恢复" : "封面已保存在当前资料目录；歌曲所在位置不可写，未保存随附图片");
    } catch (error) { if (alive) status.textContent = `保存失败：${error.message || error}`; }
    finally { busy = false; body.removeAttribute("aria-busy"); }
  }

  const search = el("button", { class: "btn primary", onclick: async () => {
    if (busy) return;
    const serial = ++request;
    search.disabled = true;
    status.textContent = "正在搜索封面…";
    try {
      const result = await api.searchCovers(title.value, artist.value, track.album, track.duration_ms, source.value);
      const rows = result.candidates;
      if (!alive || serial !== request) return;
      status.textContent = (rows.length ? `找到 ${rows.length} 个封面，请核对后选择。` : "没有找到匹配封面，可修改关键词或选择本地图片。") + (result.warnings.length ? ` 部分来源未返回：${result.warnings.join("；")}` : "");
      results.replaceChildren(...rows.map(row => el("article", { class: "cover-result" },
        el("img", { src: row.url, alt: `${row.album} 封面`, loading: "lazy", referrerpolicy: "no-referrer" }),
        el("div", {}, el("strong", {}, row.title), el("p", { class: "small muted" }, row.artist),
          el("p", { class: "small muted" }, `${row.album} · ${fmtTime(row.duration_ms)}`),
          el("p", { class: "small muted" }, `${row.provider} · ${row.score} 分 · ${row.reason}`),
          el("button", { class: "btn", onclick: () => save(fromUrl(row.url)) }, "使用此封面")))));
    } catch (error) { if (alive && serial === request) status.textContent = `搜索失败：${error.message || error}。仍可使用本地图片。`; }
    finally { if (alive && serial === request) search.disabled = false; }
  } }, "搜索封面");
  const body = el("div", { class: "cover-workbench" },
    el("div", { class: "cover-editor-heading" }, current, el("span", { class: "muted small" }, track.artist || "未知歌手")),
    toolSection("搜索封面", el("div", { class: "tool-form-grid" }, toolField("歌曲名", title), toolField("歌手", artist)),
      el("div", { class: "cover-search-options" }, toolField("来源", source), el("div", { class: "modal-actions" }, el("button", { class: "btn", onclick: () => save(fromFile) }, "选择本地图片…"), search))),
    pluginsOk ? null : el("p", { class: "muted small", role: "status" }, "扩展插件未启用（设置 → 插件管理）：在线搜索不可用，仍可选择本地图片。"),
    status, results, toolNote("匹配方式与保存", el("p", {}, "同时搜索 Apple Music 与网易云音乐，按歌名、歌手、专辑、时长和版本排序。保留现场 / 混音等版本关键词。"), el("p", {}, "封面单独保存，不改动音频内容。支持 JPEG / PNG，最大 8 MiB。"), playlistId ? el("p", {}, "歌单内会按图片内容去重：与同一歌单其它歌曲完全相同的封面需要确认后才会使用。") : null));
  if (!pluginsOk) {
    title.disabled = artist.disabled = source.disabled = search.disabled = true;
    results.replaceChildren(el("p", { class: "muted small" }, "在线封面由扩展插件提供；当前不可用，可先使用本地图片。"));
  }
  bindSingleLineSubmit(body, search);
  openModal(`补全 / 更换封面 — ${track.title}`, body, { isBusy: () => busy, onClose: () => { alive = false; request++; } });
}

/**
 * 歌单自己的封面：只写 data/covers 和歌单记录，不改歌曲封面、不写音频旁车。
 * 空歌单也能设置；在线检索的关键词默认取首曲信息，可手动改成任意关键词。
 */
export async function openPlaylistCoverEditor(playlist) {
  if (!playlist) return;
  const pluginsOk = pluginsUsable();
  let alive = true, busy = false, request = 0;
  const tracks = (playlist.track_ids || [])
    .map(id => store.trackMap?.get(id)).filter(Boolean);
  const first = tracks.find(t => t.cover_path) || tracks[0];
  const pickedTrack = playlist.cover_track_id ? store.trackMap?.get(playlist.cover_track_id) : null;
  const shownCover = playlist.cover_path || pickedTrack?.cover_path || first?.cover_path || "";
  const current = shownCover
    ? el("img", { class: "cover-editor-current", src: convertFileSrc(shownCover), alt: "当前歌单封面" })
    : null;
  const title = el("input", { value: first?.title || playlist.name, "aria-label": "封面搜索歌名" });
  const artist = el("input", { value: first?.artist || "", "aria-label": "封面搜索歌手" });
  const source = el("select", { "aria-label": "封面搜索来源" },
    el("option", { value: "all" }, "全部来源"),
    el("option", { value: "apple" }, "Apple Music（日本 / 中国 / 美国）"),
    el("option", { value: "netease" }, "网易云音乐"));
  const status = el("div", { class: "muted small", role: "status" });
  const results = el("div", { class: "cover-results" });

  async function save(apply, message = playlist.cover_path ? "歌单封面已更新" : "歌单封面已设置") {
    if (busy) return;
    busy = true; body.setAttribute("aria-busy", "true");
    try {
      const saved = await apply();
      if (!saved || !alive) return;
      document.dispatchEvent(new CustomEvent("playlist-cover-changed", { detail: playlist.id }));
      closeModal({ force: true });
      toast(message);
    } catch (error) { if (alive) status.textContent = `保存失败：${error.message || error}`; }
    finally { busy = false; body.removeAttribute("aria-busy"); }
  }

  const search = el("button", { class: "btn primary", onclick: async () => {
    if (busy) return;
    const serial = ++request;
    search.disabled = true;
    status.textContent = "正在搜索封面…";
    try {
      const result = await api.searchCovers(title.value, artist.value, first?.album, first?.duration_ms, source.value);
      if (!alive || serial !== request) return;
      const rows = result.candidates;
      status.textContent = (rows.length ? `找到 ${rows.length} 个封面，请核对后选择。` : "没有找到匹配封面，可修改关键词或选择本地图片。")
        + (result.warnings.length ? ` 部分来源未返回：${result.warnings.join("；")}` : "");
      results.replaceChildren(...rows.map(row => el("article", { class: "cover-result" },
        el("img", { src: row.url, alt: `${row.album} 封面`, loading: "lazy", referrerpolicy: "no-referrer" }),
        el("div", {}, el("strong", {}, row.title), el("p", { class: "small muted" }, row.artist),
          el("p", { class: "small muted" }, `${row.album} · ${fmtTime(row.duration_ms)}`),
          el("p", { class: "small muted" }, `${row.provider} · ${row.score} 分 · ${row.reason}`),
          el("button", { class: "btn", onclick: () => save(() => api.setPlaylistCover(playlist.id, { url: row.url })) }, "使用此封面")))));
    } catch (error) { if (alive && serial === request) status.textContent = `搜索失败：${error.message || error}。仍可选择本地图片。`; }
    finally { if (alive && serial === request) search.disabled = false; }
  } }, "搜索封面");

  const pickable = tracks.filter(t => t.cover_path).slice(0, 24);
  const picks = el("div", { class: "playlist-cover-picks" }, ...pickable.map(t => el("button", {
    class: "playlist-cover-pick", type: "button", title: `使用《${t.title}》的封面`,
    onclick: () => save(() => api.setPlaylistCoverFromTrack(playlist.id, t.id), `歌单封面已改为《${t.title}》`),
  }, el("img", { src: convertFileSrc(t.cover_path), alt: "", loading: "lazy" }), el("span", {}, t.title))));
  const upload = el("button", { class: "btn", onclick: async () => {
    if (busy) return;
    const image = await api.pickCoverImage("cover", "选择歌单封面");
    if (image) await save(() => api.setPlaylistCover(playlist.id, { image }));
  } }, icon("image"), "选择本地图片…");

  const body = el("div", { class: "cover-workbench" },
    el("div", { class: "cover-editor-heading" }, current,
      el("span", { class: "muted small" },
        playlist.cover_path ? "已设置独立封面"
          : playlist.cover_track_id ? `引用《${pickedTrack?.title || "歌曲"}》的封面`
          : first ? "未设置，当前显示首曲封面" : "未设置，当前显示占位图标")),
    toolSection("从歌单选一首",
      el("p", { class: "muted small" }, "用歌单里任意一首歌的封面作为歌单封面，不用把它拖到第一位，也不会改动那首歌。"),
      pickable.length ? picks : el("p", { class: "muted small" }, "这个歌单还没有带封面的歌曲，可以先上传一张。")),
    toolSection("自己的图片",
      el("p", { class: "muted small" }, "只属于这个歌单，保存在 data/covers，不写进歌曲文件。"),
      el("div", { class: "modal-actions" }, upload)),
    el("details", { class: "cover-online" },
      el("summary", {}, "在线搜索封面（可选）"),
      toolSection("搜索封面", el("div", { class: "tool-form-grid" }, toolField("歌名", title), toolField("歌手", artist)),
        el("div", { class: "cover-search-options" }, toolField("来源", source), el("div", { class: "modal-actions" }, search)))),
    pluginsOk ? null : el("p", { class: "muted small", role: "status" }, "扩展插件未启用（设置 → 插件管理）：在线搜索不可用，仍可上传图片或从歌单选。"),
    status, results,
    toolNote("保存说明", el("p", {}, "独立上传的封面只属于这个歌单；引用歌曲封面时，那首歌以后换封面，歌单会跟着变。"),
      el("p", {}, "支持 JPEG / PNG，最大 8 MiB。空歌单与智能歌单都可以使用。")),
    el("div", { class: "modal-actions" },
      el("button", { class: "btn", disabled: !playlist.cover_path && !playlist.cover_track_id, onclick: () => confirmDialog(
        "清除歌单封面", "清除后歌单会回落到首曲封面（没有曲目则显示占位图标）；歌曲本身的封面不受影响。",
        () => save(() => api.clearPlaylistCover(playlist.id), "歌单封面已清除"), "清除封面") }, "清除歌单封面")));
  if (!pluginsOk) {
    title.disabled = artist.disabled = source.disabled = search.disabled = true;
    results.replaceChildren(el("p", { class: "muted small" }, "在线封面由扩展插件提供；当前不可用，可先使用本地图片。"));
  }
  bindSingleLineSubmit(body, search);
  openModal(`更换歌单封面 — ${playlist.name}`, body, { isBusy: () => busy, onClose: () => { alive = false; request++; } });
}
