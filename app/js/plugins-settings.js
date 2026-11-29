// 插件管理设置页：多插件列表（启用开关/能力/路径）+ 导入插件 + 诊断排查。
// 启用状态存设置 plugin_enable（name→bool），切换即时生效无需重启。

import { api } from "./api.js";
import { $, el, toast } from "./ui.js";
import { icon } from "./icons.js";
import { refreshPluginsAvailable } from "./store.js";

const errorText = error => error?.message || String(error);
const note = text => el("p", { class: "muted small" }, text);
const card = (parent, title, ...children) => {
  const section = el("section", { class: "settings-card" }, el("h2", {}, title), ...children);
  parent.append(section);
  return section;
};
// 能力标识 → 展示名
const CAPABILITY_NAMES = {
  lyrics_search: "歌词搜索",
  lyrics_fetch: "歌词下载",
  cover_search: "封面检索",
  cover_fetch: "封面下载",
  artist_info: "歌手信息",
};
const capabilityName = cap => CAPABILITY_NAMES[cap] || cap;

export async function initPluginsSettings() {
  const page = $("#settings-plugins");
  if (!page) return;
  const list = el("div", { class: "plugin-list" }, el("p", { class: "muted small", role: "status" }, "正在读取插件状态…"));
  const state = card(page, "扩展插件", list,
    el("div", { class: "option-row" },
      el("button", { class: "btn primary", onclick: importPlugin }, icon("file-plus-2"), "导入插件"),
      el("button", { class: "btn", onclick: openDir }, icon("folder-open"), "打开插件目录")));
  const failed = el("div", { class: "plugin-failed" });
  card(page, "加载诊断", failed, note("插件放在程序目录的 plugins 文件夹内；ABI 版本高于本程序的 dll 会被跳过并在此列出原因。在线查询发生在使用歌词下载或封面修复时，本地播放本身不联网。"));
  // 停用/缺席时的全局影响说明（与各入口的置灰/文案联动一致）
  const availability = el("p", { class: "small", role: "status" });
  const guide = card(page, "能力与兼容",
    availability,
    el("p", { class: "small" }, el("strong", {}, "在线歌词 · "), "LRCLIB / 网易云 / 酷狗 / QQ（经典包与 ABI v2 歌词插件）"),
    el("p", { class: "small" }, el("strong", {}, "在线封面 · "), "Apple Music / 网易云（经典包与 v2 封面插件）"),
    el("p", { class: "small" }, el("strong", {}, "歌手信息 · "), "ABI v2 插件可提供歌手简介的在线获取"),
    note("多插件并存：相同能力按列表顺序取第一个成功的响应；v1 经典包（单个 sonora_plugins.dll）保持兼容，按“经典包”能力集参与分配。停用全部插件后，歌词下载、封面在线搜索与歌手信息入口会置灰并注明原因。"));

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
      ? "在线能力当前可用。"
      : "当前没有启用的歌词插件：歌词下载、封面在线搜索与歌手信息入口已置灰；本地功能不受影响。";
    if (!info.plugins.length) {
      list.append(el("p", { class: "muted small" },
        "尚未安装扩展插件。点“导入插件”选择 dll，或把插件放入 plugins 文件夹后重启——在线歌词、在线封面等功能由插件提供，缺席时自动降级为离线提示。"));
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
      list.append(el("div", { class: "plugin-card" },
        el("div", { class: "plugin-head" },
          el("strong", { class: "plugin-name" }, plugin.name),
          el("span", { class: "muted small" }, `v${plugin.version.replace(/^v/, "")} · ABI v${plugin.abi}`),
          el("label", { class: "plugin-toggle" }, toggle, "启用")),
        el("div", { class: "plugin-caps" },
          ...plugin.capabilities.map(cap => el("span", { class: "badge", title: capabilityName(cap) }, capabilityName(cap))),
          plugin.capabilities.length ? null : el("span", { class: "muted small" }, "未声明能力")),
        el("p", { class: "settings-path muted small" }, plugin.path)));
    }
    failed.replaceChildren();
    if (!info.failed.length) failed.append(note("本次扫描没有加载失败的插件。"));
    for (const item of info.failed) {
      failed.append(el("p", { class: "path-error small" }, `${item.path}：${item.error}`));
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
