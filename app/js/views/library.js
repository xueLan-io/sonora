import { api } from "../api.js";
import { $, el, toast, openModal, closeModal, formDirtyCheck, bindSingleLineSubmit } from "../ui.js";
import { refreshLibrary } from "../main.js";
import { browsing, playFrom as play, importPaths as importNative } from "./library-browser.js";
export const libraryView = browsing;
export function playFrom(tracks, index) { return play(tracks, index); }
export function importPaths(paths) { return importNative(paths); }
export function initDragDrop() {
  window.addEventListener("dragover", e => e.preventDefault());
  window.addEventListener("drop", e => e.preventDefault());
}
export async function openTagEditor(track) {
  let busy = false;
  let tags;
  try {
    tags = await api.getTags(track.id);
  } catch (error) {
    toast(`标签读取失败：${error}`, "error");
    return;
  }
  const field = (label, key, value, type = "text") =>
    el("div", { class: "form-row" },
      el("label", { for: `tag-${key}` }, label),
      el("input", { type, id: `tag-${key}`, value: value ?? "", ...(type === "number" ? {min: 0, max: 4294967295, step: 1} : {}) }),
    );

  const body = el("div", { class: "tag-editor" },
    field("标题", "title", tags.title),
    field("歌手", "artist", tags.artist),
    field("专辑", "album", tags.album),
    field("专辑歌手", "albumArtist", tags.album_artist),
    field("流派", "genre", tags.genre),
    field("作曲", "composer", tags.composer),
    el("div", { class: "tag-numbers" },
      field("年份", "year", tags.year ?? "", "number"),
      field("曲目编号", "trackNo", tags.track_no ?? "", "number"),
      field("碟片编号", "discNo", tags.disc_no ?? "", "number"),
    ),
    el("div", { class: "form-row tag-lyrics" },
      el("label", { for: "tag-lyrics" }, "歌词（可粘贴 LRC）"),
      el("textarea", { id: "tag-lyrics" }, tags.lyrics ?? ""),
    ),
    el("div", { class: "modal-actions" },
      el("button", { class: "btn", onclick: closeModal }, "取消"),
      el("button", {
        class: "btn primary",
        onclick: async (event) => {
          if (busy) return;
          const button = event.currentTarget;
          const invalid = [...body.querySelectorAll("input[type=number]")].find(input => !input.checkValidity());
          if (invalid) { invalid.reportValidity(); return; }
          busy = true;
          button.disabled = true;
          const val = (k) => $(`#tag-${k}`).value;
          const num = (k) => (val(k) === "" ? null : Number(val(k)));
          const edit = {
            title: val("title"),
            artist: val("artist"),
            album: val("album"),
            album_artist: val("albumArtist"),
            genre: val("genre"),
            composer: val("composer"),
            year: num("year"),
            track_no: num("trackNo"),
            disc_no: num("discNo"),
            lyrics: val("lyrics"),
          };
          try {
            await api.writeTags(track.id, edit);
            toast("标签已写回文件");
            if (button.isConnected) closeModal({ force: true });
            await refreshLibrary();
          } catch (e) {
            toast(`写回失败: ${e}`, "error");
          } finally { busy = false; button.disabled = false; }
        },
      }, "保存"),
    ),
  );
  bindSingleLineSubmit(body, $(".btn.primary", body));
  openModal(`编辑标签 — ${track.title}`, body, { isDirty: formDirtyCheck(body), isBusy: () => busy });
}

