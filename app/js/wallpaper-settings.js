// 动态壁纸的缓存管理：一次导入、多次切换；启用开关不再清掉已缓存的壁纸。
import { api } from "./api.js";
import { $, el, toast, openModal, closeModal, confirmDialog } from "./ui.js";
import { icon } from "./icons.js";
import { store } from "./store.js";
import { updateSettings } from "./settings-state.js";
import { restoreAppearance } from "./appearance.js";
import { importCandidates, blocklistOf, previewCacheKey } from "./wallpaper-candidates.js";

const KIND = { video: "视频", picture: "图片", scene: "场景" };
const previews = new Map();

let rail = null;
let railTitle = null;
let railThumbnails = null;
let railEmpty = null;
let switchButton = null;
let importButton = null;
let panelButton = null;

const active = () => store.settings?.wallpaper || null;
const cached = () => Array.isArray(store.settings?.wallpapers) ? store.settings.wallpapers : [];
const enabled = () => store.settings?.wallpaper_enabled !== false;
const findCached = (item) => cached().find(entry => entry.id === item?.id) || item || null;
/** 被「不再显示」的来源文件夹名；只挡导入候选，不动已缓存壁纸。 */
const blocklist = () => blocklistOf(store.settings?.wallpaper_blocklist);

function kindLabel(kind) {
  return KIND[kind] || "壁纸";
}

/** 预览图缓存按「路径 + 修改时间」做 key：project.json 或预览图换过内容就不再复用旧图。 */
const previewKey = previewCacheKey;

async function previewData(entry) {
  if (!entry?.preview_path) return null;
  const key = previewKey(entry);
  if (previews.has(key)) return previews.get(key);
  if (previews.size > 40) previews.clear(); // 只留最近的一批，导入弹窗与缩略图共用
  const promise = api.coverDataUrl(entry.preview_path).catch(() => null);
  previews.set(key, promise);
  return promise;
}

function paintStatus() {
  const item = findCached(active());
  const status = $("#set-wallpaper-status");
  if (status) {
    const state = item ? (enabled() ? "使用中" : "已暂停") : "尚未导入";
    status.textContent = item ? `${item.title}（${kindLabel(item.kind)} · ${state}）` : state;
  }
}

function paintPanelButton() {
  if (!panelButton || !rail) return;
  const open = !rail.hidden;
  panelButton.textContent = open ? "收起壁纸预览" : "展开壁纸预览";
  panelButton.setAttribute("aria-expanded", String(open));
}

function applySwitch() {
  if (!switchButton) return;
  const on = enabled();
  switchButton.setAttribute("role", "switch");
  switchButton.setAttribute("aria-checked", String(on));
  switchButton.classList.toggle("is-on", on);
  switchButton.querySelector(".switch-label").textContent = on ? "已启用" : "已暂停";
}

async function paintPreview() {
  if (!railTitle) return;
  const item = findCached(active());
  railTitle.textContent = item?.title || "尚未导入壁纸";
  railTitle.title = item?.title || "";
  const meta = rail.querySelector(".wallpaper-rail-meta");
  if (meta) meta.textContent = item ? `${kindLabel(item.kind)} · 已缓存 ${cached().length} 张` : "导入后可直接在这里切换";
  const stage = rail.querySelector(".wallpaper-rail-stage");
  stage.replaceChildren();
  if (item?.preview_path) {
    const data = await previewData(item);
    if (data) {
      const img = el("img", { src: data, alt: "" });
      img.onerror = () => img.remove();
      stage.append(img);
    }
  }
  if (!stage.firstChild) stage.append(el("span", { class: "wallpaper-rail-placeholder" }, icon("image"), "没有预览图"));
  applySwitch();
  paintStatus();
  await paintThumbs();
}

async function paintThumbs() {
  if (!railThumbnails) return;
  railThumbnails.replaceChildren();
  const items = cached();
  railEmpty.hidden = items.length > 0;
  for (const entry of items) {
    const selected = active()?.id === entry.id;
    const thumb = el("button", {
      class: `wallpaper-thumb ${selected ? "is-active" : ""}`,
      type: "button",
      "aria-label": `使用壁纸 ${entry.title}`,
      "aria-pressed": String(selected),
      onclick: () => switchTo(entry).catch(() => {}),
    });
    const frame = el("span", { class: "wallpaper-thumb-frame" });
    const data = await previewData(entry);
    if (data) {
      const img = el("img", { src: data, alt: "", loading: "lazy" });
      img.onerror = () => img.remove();
      frame.append(img);
    }
    if (!frame.firstChild) frame.append(icon("image"));
    const remove = el("button", {
      class: "wallpaper-thumb-remove",
      type: "button",
      title: "从缓存移除",
      "aria-label": `从缓存移除 ${entry.title}`,
      onclick: async event => {
        event.stopPropagation();
        await removeEntry(entry);
      },
    }, icon("x"));
    thumb.append(frame, el("span", { class: "wallpaper-thumb-name" }, entry.title), remove);
    railThumbnails.append(thumb);
  }
}

async function switchTo(entry) {
  const previous = active();
  const patch = { wallpaper: findCached(entry), wallpaper_enabled: true };
  if (entry.kind === "picture") {
    patch.theme = "custom";
    patch.background_image = entry.media_path;
  } else if (previous?.kind === "picture") {
    patch.background_image = null;
  }
  await updateSettings(patch);
  const theme = $("#set-theme");
  if (theme && patch.theme) theme.value = patch.theme;
  await restoreAppearance();
  await paintPreview();
  // 选择后让注意力落回被点中的缩略图与主预览，而不是静默换图。
  const picked = [...railThumbnails.children].find(node => node.getAttribute("aria-label") === `使用壁纸 ${entry.title}`);
  const stage = rail.querySelector(".wallpaper-rail-stage");
  [picked, stage].forEach(node => {
    if (!node) return;
    node.classList.add("just-picked");
    setTimeout(() => node.classList.remove("just-picked"), 420);
  });
}

/** 场景条目的缓存目录 id：`scene:<workshop-id>` 去掉前缀。 */
function sceneIdOf(entry) {
  const raw = String(entry.id || "").replace(/^scene:/u, "");
  if (raw && raw !== String(entry.id)) return raw;
  const parts = String(entry.media_path || "").split(/[\\/]/u).filter(Boolean);
  return parts.at(-2) || "";
}

/** 场景缓存是整目录解包产物，删掉要重新导入源包，所以单独二次确认。 */
function removeEntry(entry) {
  if (entry.kind === "scene") {
    confirmDialog("移除场景壁纸",
      `「${entry.title}」是场景壁纸，移除后它的解包结果（纹理与清单）会一起移入回收站；想再用需要重新导入源包。`,
      () => removeEntryNow(entry), "移除");
    return;
  }
  removeEntryNow(entry);
}

async function removeEntryNow(entry) {
  const remaining = cached().filter(item => item.id !== entry.id);
  const patch = { wallpapers: remaining };
  if (active()?.id === entry.id) {
    const next = remaining[0] || null;
    patch.wallpaper = next;
    if (next?.kind === "picture") { patch.theme = "custom"; patch.background_image = next.media_path; }
    else if (entry.kind === "picture") { patch.background_image = null; patch.theme = "dark"; }
  }
  await updateSettings(patch);
  if (!remaining.some(item => item.media_path === entry.media_path)) {
    if (entry.kind === "scene") {
      // 只删 data/scenes 下的那一级目录；后端会校验路径并整体移入回收站。
      const id = sceneIdOf(entry);
      if (id) {
        try { await api.removeSceneWallpaper(id); }
        catch (error) { toast(`场景缓存未能删除：${error?.message || error}`, "error", 6000); }
      }
    } else {
      await api.removeWallpaperFile(entry.media_path).catch(() => {});
    }
  }
  await restoreAppearance();
  await paintPreview();
  toast(`已从缓存移除：${entry.title}`);
}

function candidateNode(candidate) {
  const preview = el("img", { class: "wallpaper-option-preview", alt: "" });
  if (candidate.preview) {
    api.coverDataUrl(candidate.preview).then(url => { preview.src = url; }).catch(() => preview.remove());
  }
  const note = candidate.supported
    ? el("small", { class: "muted" }, candidate.kind === "video" ? "视频 · 应用内静音循环" : candidate.kind === "scene" ? "场景 · 实时渲染（复杂效果部分还原）" : "图片 · 静态背景")
    : el("small", { class: "muted" }, candidate.reason || "暂不支持");
  const use = el("button", { class: "btn primary", disabled: !candidate.supported, onclick: async event => {
    const button = event.currentTarget;
    button.disabled = true;
    try {
      let entry;
      if (candidate.kind === "scene") {
        const manifest = await api.prepareScene(candidate.folder);
        const mediaPath = manifest.manifestPath || manifest.manifest_path || "";
        if (!mediaPath) throw new Error("场景壁纸解包失败");
        entry = {
          id: `scene:${candidate.id}`,
          kind: "scene",
          title: manifest.title || candidate.title,
          media_path: mediaPath,
          source_folder: candidate.folder,
          preview_path: candidate.preview || null,
          preview_modified: candidate.previewModified ?? 0,
        };
      } else {
        const imported = await api.importWallpaper(candidate.folder);
        entry = {
          id: imported.id,
          kind: imported.kind,
          title: imported.title,
          media_path: imported.mediaPath,
          source_folder: candidate.folder,
          preview_path: candidate.preview || null,
          preview_modified: candidate.previewModified ?? 0,
        };
      }
      const list = cached().filter(item => item.id !== entry.id);
      const patch = { wallpapers: [...list, entry], wallpaper: entry, wallpaper_enabled: true };
      if (entry.kind === "picture") { patch.theme = "custom"; patch.background_image = entry.media_path; }
      else if (active()?.kind === "picture") patch.background_image = null;
      await updateSettings(patch);
      if (patch.theme) $("#set-theme").value = patch.theme;
      await restoreAppearance();
      await paintPreview();
      closeModal();
      toast(`已导入并启用：${entry.title}`, "info", 5000);
    } catch { /* api / updateSettings 已经提示 */ }
    finally { button.disabled = false; }
  } }, "导入并启用");
  const hide = el("button", {
    class: "btn wallpaper-option-hide",
    type: "button",
    title: "以后不再出现在导入列表里（可以在设置里恢复）",
    onclick: async event => {
      const button = event.currentTarget;
      button.disabled = true;
      try {
        await updateSettings({ wallpaper_blocklist: [...new Set([...blocklist(), candidate.id])] });
        row.remove();
        paintBlocklistStatus();
        const empty = picker?.querySelector(".wallpaper-picker-empty");
        if (empty) empty.hidden = picker.querySelectorAll(".wallpaper-option").length > 0;
        toast(`已隐藏：${candidate.title}`);
      } catch { button.disabled = false; }
    },
  }, "不再显示");
  const row = el("div", { class: "wallpaper-option" },
    candidate.preview ? preview : el("span", { class: "wallpaper-option-empty" }, "无预览"),
    el("div", { class: "wallpaper-option-meta" }, el("strong", {}, candidate.title), note),
    el("div", { class: "wallpaper-option-actions" }, hide, use));
  return row;
}

let picker = null;

async function importWallpapers() {
  const button = importButton;
  if (button) button.disabled = true;
  try {
    const root = await api.pickFolder("wallpaper");
    if (!root) return;
    const all = await api.scanWallpapers(root);
    if (!all?.length) {
      toast("这个文件夹里没有找到 Wallpaper Engine 壁纸（需包含 project.json）", "error");
      return;
    }
    const candidates = importCandidates(all, blocklist());
    picker = el("div", { class: "wallpaper-picker" },
      ...candidates.map(candidateNode),
      el("p", { class: "muted small wallpaper-picker-empty", hidden: candidates.length > 0 },
        "这个文件夹里的壁纸都已设为「不再显示」，可以到设置 → 外观 → 已隐藏的壁纸里恢复。"));
    if (!candidates.length) {
      toast(`已隐藏 ${all.length} 张壁纸，可在外观设置里恢复`, "info", 5000);
    }
    openModal("选择动态壁纸", picker, { onClose: () => { picker = null; } });
  } catch { /* api 已经提示 */ }
  finally { if (button) button.disabled = false; }
}

function paintBlocklistStatus() {
  const status = $("#set-wallpaper-blocklist-status");
  const count = blocklist().length;
  if (status) status.textContent = count ? `已隐藏 ${count} 张` : "没有被隐藏的壁纸";
}

/** 解除入口：只把名字从黑名单里拿掉，不动已缓存的壁纸。 */
function manageBlocklist() {
  const body = el("div", { class: "wallpaper-blocklist" });
  const paint = () => {
    const ids = blocklist();
    body.replaceChildren();
    if (!ids.length) {
      body.append(el("p", { class: "muted small" }, "没有隐藏任何壁纸。导入弹窗里点「不再显示」的条目会出现在这里。"));
      return;
    }
    for (const id of ids) {
      body.append(el("div", { class: "wallpaper-blocklist-row" },
        el("span", { class: "wallpaper-blocklist-name" }, id),
        el("button", {
          class: "btn",
          type: "button",
          onclick: async event => {
            const button = event.currentTarget;
            button.disabled = true;
            try {
              await updateSettings({ wallpaper_blocklist: blocklist().filter(item => item !== id) });
              paint();
              paintBlocklistStatus();
              toast(`已恢复显示：${id}`);
            } catch { button.disabled = false; }
          },
        }, "恢复显示")));
    }
    body.append(el("div", { class: "modal-actions" },
      el("button", {
        class: "btn",
        type: "button",
        onclick: async event => {
          const button = event.currentTarget;
          button.disabled = true;
          try {
            await updateSettings({ wallpaper_blocklist: [] });
            paint();
            paintBlocklistStatus();
            toast("已恢复全部隐藏的壁纸");
          } catch { button.disabled = false; }
        },
      }, "全部恢复"),
      el("button", { class: "btn primary", type: "button", onclick: () => closeModal() }, "关闭")));
  };
  paint();
  openModal("已隐藏的壁纸", body);
}

function buildRail() {
  const view = $("#view-settings .settings-shell");
  if (!view || rail) return;
  rail = el("aside", { id: "wallpaper-rail", class: "wallpaper-rail", "aria-label": "动态壁纸预览" });
  railTitle = el("strong", { class: "wallpaper-rail-title" }, "动态壁纸");
  railThumbnails = el("div", { class: "wallpaper-thumbs" });
  railEmpty = el("p", { class: "wallpaper-rail-empty muted small" }, "还没有缓存的壁纸，导入后可以随时在这里切换。");
  switchButton = el("button", {
    class: "wallpaper-switch", type: "button", title: "暂停时保留缓存，不影响静态背景",
    onclick: async () => {
      await updateSettings({ wallpaper_enabled: !enabled() });
      await restoreAppearance();
      await paintPreview();
    },
  }, el("span", { class: "switch-track" }, el("span", { class: "switch-knob" })), el("span", { class: "switch-label" }, "已启用"));
  importButton = el("button", { class: "btn", type: "button", onclick: importWallpapers }, icon("folder-plus"), "导入壁纸");
  rail.append(
    el("div", { class: "wallpaper-rail-head" }, el("span", { class: "setting-label" }, "壁纸预览"), switchButton),
    el("div", { class: "wallpaper-rail-stage" }),
    el("div", { class: "wallpaper-rail-info" }, railTitle, el("span", { class: "wallpaper-rail-meta" }, "")),
    el("div", { class: "wallpaper-rail-actions" }, importButton, el("button", {
      class: "btn", type: "button", disabled: !active(), onclick: async () => {
        if (!enabled()) return;
        await updateSettings({ wallpaper_enabled: false });
        await restoreAppearance();
        await paintPreview();
      },
    }, icon("pause"), "暂停")),
    el("div", { class: "wallpaper-rail-list-head" }, el("span", { class: "setting-label" }, "已缓存"), el("span", { class: "muted small" }, "点一下直接切换")),
    railThumbnails,
    railEmpty,
  );
  view.append(rail);
}

export function initWallpaperSettings() {
  buildRail();
  panelButton = $("#set-wallpaper-panel");
  if (panelButton && rail) {
    panelButton.onclick = () => {
      rail.hidden = !rail.hidden;
      rail.dataset.collapsed = String(rail.hidden);
      paintPanelButton();
      if (!rail.hidden) rail.scrollIntoView({ block: "nearest", behavior: "smooth" });
    };
    paintPanelButton();
  }
  document.addEventListener("settings-changed", () => { paintStatus(); applySwitch(); paintPanelButton(); paintBlocklistStatus(); });
  document.addEventListener("settings-restored", () => { paintStatus(); applySwitch(); paintPanelButton(); paintBlocklistStatus(); });
  const blocklistButton = $("#set-wallpaper-blocklist");
  if (blocklistButton) blocklistButton.onclick = () => manageBlocklist();
  paintBlocklistStatus();
  paintPreview().catch(() => {});
}
