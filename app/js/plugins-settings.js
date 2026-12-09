// 插件管理设置页：多插件列表（启用开关/能力/路径）+ 导入插件 + 诊断排查。
// 启用状态存设置 plugin_enable（name→bool），切换即时生效无需重启。

import { api } from "./api.js";
import { $, el, toast } from "./ui.js";
import { icon } from "./icons.js";
import { refreshPluginsAvailable } from "./store.js";

const errorText = error => error?.message || String(error);
const note = text => el("p", { class: "muted small" }, text);
const cardNote = (glyph, text) => el("div", { class: "card-note" }, icon(glyph), el("span", {}, text));
const card = (parent, title, glyph, ...children) => {
  const h2 = el("h2", {}, title);
  if (glyph) h2.prepend(icon(glyph));
  const section = el("section", { class: "settings-card" }, h2, ...children);
  parent.append(section);
  return section;
};
// 能力标识 → 展示名与图标
const CAPABILITIES = {
  lyrics_search: ["歌词搜索", "search"],
  lyrics_fetch: ["歌词下载", "download"],
  cover_search: ["封面检索", "image"],
  cover_fetch: ["封面下载", "image-plus"],
  artist_info: ["歌手信息", "user-round"],
};
const capabilityName = cap => CAPABILITIES[cap]?.[0] || cap;
const capabilityIcon = cap => CAPABILITIES[cap]?.[1] || "sparkles";

export async function initPluginsSettings() {
  const page = $("#settings-plugins");
  if (!page) return;
  const list = el("div", { class: "plugin-list" }, el("p", { class: "muted small", role: "status" }, "正在读取插件状态…"));
  const state = card(page, "扩展插件", "puzzle",
    cardNote("circle-help", "dll 放进程序目录的 plugins 文件夹即可加载；开关即时生效。"),
    list,
    el("div", { class: "card-actions" },
      el("button", { class: "btn primary", onclick: importPlugin }, icon("file-plus-2"), "导入插件"),
      el("button", { class: "btn", onclick: openDir }, icon("folder-open"), "打开插件目录")));
  const failed = el("div", { class: "plugin-failed" });
  card(page, "加载诊断", "triangle-alert", failed,
    cardNote("circle-help", "只列出被跳过的 dll 与原因；ABI 高于本程序的插件不会加载。本地播放不联网，在线查询只发生在使用歌词下载或封面修复时。"));
  // 停用/缺席时的全局影响说明（与各入口的置灰/文案联动一致）
  const availability = el("p", { class: "small", role: "status" });
  const guide = card(page, "能力与兼容", "sparkles",
    availability,
    el("div", { class: "cap-grid" },
      el("div", { class: "cap-item" }, icon("search"), el("span", {}, el("strong", {}, "在线歌词"), "LRCLIB / 网易云 / 酷狗 / QQ，经典包与 ABI v2 歌词插件")),
      el("div", { class: "cap-item" }, icon("image"), el("span", {}, el("strong", {}, "在线封面"), "Apple Music / 网易云，经典包与 v2 封面插件")),
      el("div", { class: "cap-item" }, icon("user-round"), el("span", {}, el("strong", {}, "歌手信息"), "ABI v2 插件可提供歌手简介的在线获取"))),
    cardNote("circle-help", "相同能力按列表顺序取第一个成功的响应；停用全部插件后，歌词下载、在线封面与歌手信息入口会置灰并注明原因。"));

  async function refresh() {
    let info;
    try {
      info = await api.pluginsInfo();
    } catch (error) {
      list.replaceChildren(el("p", { class: "muted small" }, `暂时无法读取插件状态：${errorText(error)}`));
      return;
    }
    list.replaceChildren();
    availability.textContent = info.available
      ? "在线能力当前可用：歌词下载、在线封面与歌手信息入口均可使用。"
      : "当前没有启用的插件：歌词下载、封面在线搜索与歌手信息入口已置灰；本地功能不受影响。";
    if (!info.plugins.length) {
      list.append(el("p", { class: "cast-empty" },
        "尚未安装扩展插件。点「导入插件」选择 dll，或把插件放进 plugins 文件夹后重启；缺席时在线功能自动降级为离线提示。"));
    }
    for (const plugin of info.plugins) {
      const toggle = el("input", { type: "checkbox", "aria-label": `启用 ${plugin.name}` });
      toggle.checked = plugin.enabled;
      toggle.onchange = async () => {
        toggle.disabled = true;
        try { await api.pluginsToggle(plugin.name, toggle.checked); toast(`${plugin.name} 已${toggle.checked ? "启用" : "停用"}`); await refreshPluginsAvailable(); }
        catch (error) { toast(errorText(error), "error"); toggle.checked = !toggle.checked; }
        finally { toggle.disabled = false; }
      };
      const card = el("article", { class: `plugin-card${plugin.enabled ? "" : " is-off"}` },
        el("div", { class: "plugin-card-head" },
          el("span", { class: "plugin-mark" }, icon("puzzle")),
          el("span", { class: "plugin-id" },
            el("strong", { class: "plugin-name" }, plugin.name),
            el("span", { class: "plugin-meta" }, `v${plugin.version.replace(/^v/, "")} · ABI v${plugin.abi}`)),
          el("label", { class: "plugin-toggle" }, toggle, plugin.enabled ? "已启用" : "已停用")),
        el("div", { class: "plugin-caps" },
          ...plugin.capabilities.map(cap => el("span", { class: "plugin-cap", title: capabilityName(cap) }, icon(capabilityIcon(cap)), capabilityName(cap))),
          plugin.capabilities.length ? null : el("span", { class: "muted small" }, "未声明能力")),
        el("div", { class: "plugin-path-row" }, icon("folder-open"), el("span", { title: plugin.path }, plugin.path)));
      list.append(card);
    }
    failed.replaceChildren();
    if (!info.failed.length) failed.append(el("p", { class: "cast-empty" }, "本次扫描没有加载失败的插件。"));
    for (const item of info.failed) {
      failed.append(el("p", { class: "path-error small" }, icon("triangle-alert"), el("span", {}, `${item.path}：${item.error}`)));
    }
  }

  async function importPlugin(event) {
    const button = event.currentTarget;
    button.disabled = true;
    try {
      await api.pluginsImport();
      toast("插件已导入并重新扫描");
      await refreshPluginsAvailable();
      await refresh();
    } catch (error) { toast(errorText(error), "error"); }
    finally { button.disabled = false; }
  }

  async function openDir(event) {
    const button = event.currentTarget;
    button.disabled = true;
    try { await api.pluginsOpenDir(); }
    catch (error) { toast(errorText(error), "error"); }
    finally { button.disabled = false; }
  }

  await refresh();
  $("#settings-tab-plugins")?.addEventListener("click", () => { refresh().catch(() => {}); });
}
