import { icon } from "./icons.js";

const glyphs = [
  [/解密/, "file-key"], [/下载歌词|歌词/, "captions"], [/封面|图片/, "image"],
  [/MV|视频/, "clapperboard"], [/标签|重命名/, "tags"], [/剪|片段/, "scissors"],
  [/定位|修复/, "folder-search"], [/智能|规则/, "list-filter"], [/歌单|歌曲|选择/, "list-music"],
  [/输出|音频|声音|设备/, "headphones"], [/报告|详情|声明|许可/, "file-text"],
];
export function dialogGlyph(title) { return glyphs.find(([rule]) => rule.test(title))?.[1] || "panels-top-left"; }
export function decorateDialog(title, body) {
  const modal = document.querySelector("#modal");
  modal.dataset.kind = body.classList.contains("decrypt-workbench") ? "decrypt"
    : body.classList.contains("track-picker") ? "picker"
    : /剪取/.test(title) ? "clip" : /歌词|封面|补全|绑定|智能/.test(title) ? "workbench" : "standard";
  body.classList.add("dialog-content");
  modal.querySelector(".dialog-title-icon")?.remove();
  modal.querySelector(".modal-header").prepend(icon(dialogGlyph(title), "dialog-title-icon"));
}

// Explicit icons take precedence; primary text labels remain visible.
const actions = [
  [/^开始解密/, "file-key"], [/^(开始补全|重试未完成)/, "wand-sparkles"],
  [/^(搜索|查找)/, "search"], [/^(选择文件夹|添加文件夹|更改文件夹|扫描文件夹)/, "folder-plus"],
  [/^(选择文件|添加视频文件|选择具体)/, "file-plus-2"], [/^选择本地图片/, "image-plus"], [/^(保存|应用|使用此)/, "check"],
  [/^(开始|播放|切换到 MV)/, "play"], [/^(重试|刷新|重新连接)/, "refresh-cw"],
  [/^(打开|查看完整报告)/, "external-link"], [/^复制/, "copy"], [/^(关闭|取消|清空)/, "x"],
  [/^(移除|删除)/, "trash-2"], [/^绑定/, "link"], [/^解除/, "unlink"],
  [/^(返回|上一页)/, "arrow-left"], [/^下一页/, "arrow-right"], [/^(导入|下载)/, "download"],
  [/^发现设备/, "radar"], [/^挂载/, "folder-input"], [/^手动核对/, "scan-search"],
  [/^(重新定位|失效检查)/, "folder-search"], [/^读取设备/, "headphones"], [/^添加所选/, "list-plus"],
];
export function initDesignSystem() {
  const scan = root => {
    root.querySelectorAll?.("button.btn:not([data-icon]):not([data-design-icon])").forEach(button => {
      if (button.querySelector("svg")) return;
      const match = actions.find(([rule]) => rule.test(button.textContent.trim()));
      if (!match) return;
      button.prepend(icon(match[1], "action-glyph")); button.dataset.designIcon = match[1];
    });
  };
  scan(document);
  const observer = new MutationObserver(records => {
    for (const record of records) {
      if (record.target instanceof HTMLButtonElement && record.target.dataset.designIcon && !record.target.querySelector("svg")) {
        record.target.prepend(icon(record.target.dataset.designIcon, "action-glyph"));
      }
      for (const node of record.addedNodes) if (node instanceof HTMLElement) scan(node.parentElement || node);
    }
  });
  observer.observe(document.body, { childList: true, subtree: true });
  window.addEventListener("pagehide", () => observer.disconnect(), { once: true });
}
