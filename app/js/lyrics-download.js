import { api, call } from "./api.js";
import { el, toast, openModal, closeModal, fmtTime, bindSingleLineSubmit } from "./ui.js";
import { translationFor } from "./lyric-data.js";
import { candidateRating, qualityRating, starText, LYRIC_PROVIDERS } from "./lyric-quality.js";
import { toolSection, toolNote, toolField } from "./tool-ui.js";

export async function openLyricsDownload(track) {
  if (!track) { toast("请先选择一首歌曲"); return; }
  const pluginsOk = await api.pluginsAvailable().catch(() => false);
  let alive = true, version = 0, cached = null, saving = false;
  const title = el("input", { value:track.title, "aria-label":"歌词搜索歌名" });
  const artist = el("input", { value:track.artist, "aria-label":"歌词搜索歌手" });
  const results = el("div", { class:"lyrics-results", "aria-live":"polite" });
  const status = el("p", { class:"muted small" });
  const current = el("div", { class:"lyrics-current" }, el("p", { class:"muted" }, "正在读取已保存的歌词…"));
  const searchButton = el("button", { class:"btn primary", onclick:search, disabled:!pluginsOk }, "搜索");
  const body = el("div", { class: "lyrics-workbench" },
    toolSection("当前歌词", current),
    toolSection("搜索歌词", el("div", { class:"lyrics-download-form" }, toolField("歌曲名", title), toolField("歌手", artist), searchButton)),
    results,status,
    toolNote("来源、匹配评分与保存", el("p", {}, LYRIC_PROVIDERS.filter(p=>p.enabled).map(p=>`${p.name}：${p.detail}`).join("；")),
      el("p", {}, "星级为本机规则估算：搜索时评匹配度，预览后评歌词数据完整度，不代表人工评分。"),
      el("p", {}, "歌词会保存在本机和音频同目录，下次打开自动读取；已保存的来源并列在“当前歌词”里，随时一键切换，不用重新下载。")));
  bindSingleLineSubmit(body, searchButton);
  openModal(`下载歌词 · ${track.title}`, body, { isBusy: () => saving, onClose:()=>{ alive=false; version++; } });
  if (!pluginsOk) results.replaceChildren(el("p", { class:"muted" }, "在线歌词由扩展插件提供：请将 sonora_plugins.dll 放入程序 plugins 目录后重启。已有歌词的切换不受影响。"));
  async function refreshCurrent() {
    let info = null;
    try { info = await api.getLyricsVersions(track.id); } catch {}
    if (!alive) return;
    if (!info) { current.replaceChildren(el("p", { class:"muted small" }, "暂无歌词信息")); return; }
    const rows = [];
    if (info.active_source) rows.push(el("p", { class:"muted small" }, `当前使用：${info.active_source}`));
    if (!info.versions.length && !info.local_sources.length)
      rows.push(el("p", { class:"muted small" }, "这首歌还没有已保存的歌词版本；下载或导入后会在这里列出，可随时切换。"));
    const switchTo = key => async e => {
      e.currentTarget.disabled = true;
      try {
        await api.setLyricsChoice(track.id, key);
        document.dispatchEvent(new CustomEvent("lyrics-changed", { detail: track.id }));
        await refreshCurrent();
      } catch (err) { toast(String(err?.message || err), "error"); e.currentTarget.disabled = false; }
    };
    // 版本删除走行内二次确认（再点一次才算确认）：这里已经在一个模态框里，
    // 再套 confirmDialog 会把整个歌词工作台顶掉。
    const removeVersion = (v, wasActive) => {
      let armed = false;
      const button = el("button", { class: "btn danger", title: "删除这个歌词版本", onclick: async e => {
        if (!armed) {
          armed = true;
          button.textContent = "确认删除";
          button.classList.add("is-armed");
          return;
        }
        button.disabled = true;
        try {
          const next = await api.deleteLyricsVersion(track.id, v.key);
          document.dispatchEvent(new CustomEvent("lyrics-changed", { detail: track.id }));
          await refreshCurrent();
          toast(next
            ? "已删除该版本，已切换到剩余的最新版本"
            : (wasActive ? "已删除最后一个版本；当前显示的歌词仍保留在本机缓存里" : "已删除该歌词版本"), "info", 5000);
        } catch (err) { toast(String(err?.message || err), "error"); button.disabled = false; }
      } }, "删除");
      return button;
    };
    for (const v of info.versions) {
      const active = info.active_key === v.key;
      rows.push(el("div", { class:"lyrics-version-row" },
        el("span", { class:"lyrics-version-label" }, v.label),
        el("small", { class:"muted" }, v.saved_at_ms ? new Date(v.saved_at_ms).toLocaleString() : ""),
        active ? el("span", { class:"badge" }, "使用中")
          : el("button", { class:"btn", onclick: switchTo(`version:${v.key}`) }, "使用"),
        removeVersion(v, active)));
    }
    if (info.local_sources.length) {
      const active = info.active_key === "local";
      rows.push(el("div", { class:"lyrics-version-row" },
        el("span", { class:"lyrics-version-label" }, `本地文件歌词 · ${info.local_sources.join("、")}`),
        el("small", { class:"muted" }, "音频自带 / 同目录 .lrc"),
        active ? el("span", { class:"badge" }, "使用中")
          : el("button", { class:"btn", onclick: switchTo("local") }, "切回本地")));
    }
    current.replaceChildren(...rows);
  }
  refreshCurrent();
  async function search() {
    if (searchButton.disabled || saving) return;
    const request = ++version;
    const query = {title:title.value.trim(),artist:artist.value.trim(),duration_ms:track.duration_ms};
    cached = null;
    searchButton.disabled=true;
    results.replaceChildren(el("p", {class:"muted"},"正在查找歌词…")); status.textContent="";
    try {
      const result = await api.searchLyrics(track.id, query.title, query.artist);
      if (!alive || request!==version) return;
      const candidates = result.candidates.map(candidate=>({...candidate,rating:candidateRating(query,candidate)}))
        .sort((a,b)=>b.rating.score-a.rating.score);
      results.replaceChildren(...candidates.map(candidate =>
        el("button", {class:"lyrics-candidate",onclick:()=>preview(candidate)},
          el("strong",{},candidate.title),
          el("small",{},`${candidate.artist} · ${candidate.album || "未知专辑"} · ${fmtTime(candidate.duration_ms)} · ${candidate.provider}`),
          el("span",{class:"lyric-rating",title:candidate.rating.reason},`来源匹配 ${starText(candidate.rating.stars)} · ${candidate.rating.score}%`))));
      if (!result.candidates.length) results.append(el("p",{},"没有找到歌词，请调整歌名或歌手后重试。"));
      if (result.warnings?.length) status.textContent=result.warnings.join("；");
      cached = { nodes: [...results.childNodes], query, status: status.textContent };
    } catch(e) { if(alive && request===version) results.replaceChildren(el("p",{},`查询失败：${e.message || e}`)); }
    finally { if(alive && request===version) searchButton.disabled=false; }
  }
  function returnToResults() {
    if (!cached || saving) return;
    version++;
    title.value = cached.query.title; artist.value = cached.query.artist;
    results.replaceChildren(...cached.nodes); status.textContent = cached.status;
    results.scrollTop = cached.scroll;
    body.parentElement.scrollTop = cached.modalScroll;
    searchButton.disabled = false;
    cached.focus?.focus({ preventScroll: true });
  }
  async function preview(candidate) {
    if (searchButton.disabled || saving) return;
    if (cached) Object.assign(cached, { scroll: results.scrollTop, modalScroll: body.parentElement.scrollTop, focus: document.activeElement });
    const request = ++version;
    searchButton.disabled=true;
    results.replaceChildren(el("p",{class:"muted"},"正在下载歌词…"));
    try {
      const lyric = await api.downloadLyrics(candidate.provider,candidate.id,candidate.token);
      if(!alive || request!==version) return;
      const count=lyric.translations?.length || 0;
      const quality = qualityRating(lyric);
      status.textContent=`${lyric.is_synced ? "同步歌词" : "纯文本歌词"} · ${lyric.lines.length} 句${count ? ` · ${count} 句译文` : " · 此来源没有译文"}`;
      const renderLines=(lines)=>lines.map((line,i)=> {
        const translation=translationFor(lyric,line,i);
        return `${line.text}${translation ? `\n  ${translation}` : ""}`;
      }).join("\n");
      // F14 长歌词明确预览范围，并可展开完整内容；保存始终使用完整原文、译文与时间。
      const PREVIEW_LINES = 50;
      const truncated = lyric.lines.length > PREVIEW_LINES;
      const previewText = renderLines(lyric.lines.slice(0, PREVIEW_LINES));
      const fullText = truncated ? renderLines(lyric.lines) : null;
      const previewNode = el("div",{class:"lyrics-preview"},previewText);
      const toggle = truncated ? el("button",{class:"btn lyrics-preview-toggle",dataset:{mode:"preview"},onclick:()=>{
        const showingAll = toggle.dataset.mode === "all";
        previewNode.textContent = showingAll ? previewText : fullText;
        toggle.dataset.mode = showingAll ? "preview" : "all";
        toggle.textContent = showingAll ? "查看完整歌词" : "收起，仅显示前 50 句";
      }},"查看完整歌词") : null;
      const save=el("button",{class:"btn primary",onclick:async()=>{
        if (saving) return;
        saving=true; searchButton.disabled=true; back.disabled=true;
        save.disabled=true;
        try {
          const saved = await call(api.storeLyrics,[track.id,lyric,`download:${candidate.provider}:${candidate.id}`,candidate.provider]);
          if(!alive) return;
          document.dispatchEvent(new CustomEvent("lyrics-changed",{detail:track.id}));
          closeModal({ force: true }); toast(saved?.warning || "歌词已保存，下次打开会自动读取；点击“译”切换翻译");
        } finally { saving=false; save.disabled=false; back.disabled=false; searchButton.disabled=false; }
      }},"保存并使用");
      const back=el("button",{class:"btn",onclick:returnToResults},"返回搜索");
      results.replaceChildren(el("strong",{},`${candidate.title} · ${candidate.artist} · ${candidate.provider}`),
        el("p",{class:"lyric-rating"},`歌词质量 ${starText(quality.stars)} · ${quality.detail}`),
        previewNode,
        truncated ? el("p",{class:"muted small"},"预览仅显示前 50 句，保存将使用完整歌词。") : null,
        toggle,
        el("p",{class:"muted small"},"保存后将使用这一版本的歌词。"),
        el("div",{class:"modal-actions"},back,save));
    } catch(e) {
      if(alive && request===version) results.replaceChildren(el("p",{},`下载失败：${e.message || e}`),el("button",{class:"btn",onclick:returnToResults},"返回搜索"));
    } finally { if(alive && request===version) searchButton.disabled=false; }
  }
  search();
}
