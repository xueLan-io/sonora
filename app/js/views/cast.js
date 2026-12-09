// 投送与共享视图：DLNA 发现/投送 + SMB 挂载

import { api, call } from "../api.js";
import { $, el, toast } from "../ui.js";
import { icon } from "../icons.js";
import { store } from "../store.js";
import { refreshLibrary } from "../main.js";
import { updateFolders } from "../settings-state.js";

export const castView = {
  init() {
    $("#btn-dlna-discover").addEventListener("click", discover);
    $("#btn-cast-stop").addEventListener("click", () => call(api.dlnaStop, [], (m) => toast(m, "error")));
    $("#btn-cast-pause").addEventListener("click", () => call(api.dlnaPause, [], (m) => toast(m, "error")));
    $("#btn-cast-resume").addEventListener("click", () => call(api.dlnaResume, [], (m) => toast(m, "error")));
    $("#cast-volume").addEventListener("change", (e) => {
      call(api.dlnaSetVolume, [Number(e.target.value)], (m) => toast(m, "error"));
    });

    $("#btn-mount").addEventListener("click", mountSmb);
    $("#smb-path").addEventListener("keydown", (e) => {
      if (e.key === "Enter") mountSmb();
    });

    renderRenderers();
    renderMounts();
  },
};

async function discover() {
  toast("正在搜索局域网渲染器…");
  const list = await call(api.dlnaDiscover, [3000], (m) => toast(m, "error"));
  store.renderers = list ?? [];
  if (!store.renderers.length) toast("未发现 DLNA 渲染器");
  renderRenderers();
}

function renderRenderers() {
  const wrap = $("#renderer-list");
  wrap.innerHTML = "";
  if (!store.renderers.length) {
    wrap.append(el("p", { class: "cast-empty" }, "点击右上角「发现设备」搜索同一局域网的电视或音箱；列表出现后点卡片即可投送。"));
    return;
  }
  const currentId = store.player?.track?.id;
  store.renderers.forEach((r) => {
    const item = el("button", {
      type: "button",
      class: `renderer-item${store.activeRenderer?.id === r.id ? " active" : ""}`,
      onclick: async () => {
        if (!currentId) {
          toast("请先在资料库中播放一首歌曲", "error");
          return;
        }
        const title = await call(api.dlnaCast, [currentId, r.id], (m) => toast(m, "error"));
        if (title) {
          store.activeRenderer = r;
          $("#renderer-actions").hidden = false;
          renderRenderers();
          toast(`正在投送「${title}」到 ${r.name}`);
        }
      },
    },
      el("span", { class: "cast-device-icon" }, icon("monitor")),
      el("span", { class: "cast-device-id" },
        el("span", {}, r.name),
        el("small", {}, r.location)),
      el("span", { class: "cast-hint" }, "投送"),
    );
    wrap.append(item);
  });
}

async function mountSmb() {
  const share = $("#smb-path").value.trim();
  if (!share) return;
  const info = await call(api.mountSmb, [share], (m) => toast(`挂载失败: ${m}`, "error"));
  if (info) {
    store.mounts.push(info);
    renderMounts();
    toast(`已挂载 ${info.share} -> ${info.mount_point}`);
    // 询问是否扫描
    const result = await call(api.scanMount, [info.mount_point], (m) => toast(m, "error"));
    if (result) {
      toast(`扫描完成：新增 ${result.added} 首`);
      await refreshLibrary();
    }
    await updateFolders(info.mount_point);
    $("#smb-path").value = "";
  }
}

function renderMounts() {
  const wrap = $("#mount-list");
  wrap.innerHTML = "";
  if (!store.mounts.length) {
    wrap.append(el("p", { class: "cast-empty" }, "还没有挂载共享。填入上面的路径后会自动扫描并把曲目加入监控目录。"));
    return;
  }
  store.mounts.forEach((m) => {
    wrap.append(el("div", { class: "mount-item" },
      el("span", { class: "cast-device-icon" }, icon("folder-open")),
      el("span", { class: "cast-device-id" },
        el("span", {}, m.share),
        el("small", {}, m.mount_point)),
      el("button", {
        class: "btn",
        onclick: async () => {
          await call(api.unmountShare, [m.mount_point], (msg) => toast(msg, "error"));
          store.mounts = store.mounts.filter((x) => x !== m);
          renderMounts();
        },
      }, "卸载"),
    ));
  });
}
