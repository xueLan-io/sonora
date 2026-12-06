// 全局状态

import { api } from "./api.js";

export const store = {
  tracks: [],            // 全部曲目
  trackMap: new Map(),   // id -> track
  albums: [],
  artists: [],
  playlists: [],
  stats: new Map(),      // id -> TrackStats
  settings: null,
  player: null,          // PlayerState 快照
  activeView: "library",
  libraryTab: "songs",
  libraryFilter: "all",
  activePlaylistId: null,
  renderers: [],
  activeRenderer: null,
  mounts: [],
  coverCache: new Map(), // trackId -> data URL / src
  pluginsAvailable: null, // 扩展插件能力可用性缓存（null=未知，按可用对待，入口点击时有兜底）
};

export function setTracks(tracks) {
  store.tracks = tracks;
  store.trackMap = new Map(tracks.map((t) => [t.id, t]));
}

export function setPlaylists(playlists) {
  store.playlists = playlists;
}

export function trackById(id) {
  return store.trackMap.get(id);
}

export function tracksByIds(ids) {
  return ids.map((id) => store.trackMap.get(id)).filter(Boolean);
}

export function setSettings(settings) {
  store.settings = settings;
}

/** 刷新扩展插件能力缓存并在变化后广播。菜单/面板据此禁用与改写文案，
 *  避免插件停用后界面照旧、点了才知道不可用。 */
export async function refreshPluginsAvailable() {
  const [available, artistInfo] = await Promise.all([
    api.pluginsAvailable().catch(() => false),
    api.pluginsHasCapability("artist_info").catch(() => false),
  ]);
  store.artistInfoAvailable = artistInfo;
  if (store.pluginsAvailable !== available) {
    store.pluginsAvailable = available;
    document.dispatchEvent(new CustomEvent("plugins-availability-changed", { detail: available }));
  }
  document.dispatchEvent(new CustomEvent("artist-info-availability-changed", { detail: artistInfo }));
}

/** 入口构建时的同步判定：null（尚未探测）按可用对待，由功能自身的错误提示兜底。 */
export function pluginsUsable() {
  return store.pluginsAvailable !== false;
}

/** 歌手简介入口单独按 artist_info 能力判定，避免有歌词插件就误开按钮。 */
export function artistInfoUsable() {
  return store.artistInfoAvailable !== false;
}
