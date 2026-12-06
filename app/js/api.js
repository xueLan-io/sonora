// Tauri 命令封装与事件订阅

const tauriObj = window.__TAURI__;
const core = tauriObj?.core;
if (!core) {
  document.getElementById("app").innerHTML =
    '<div style="padding:40px;font-size:16px">未检测到 Tauri 运行时，请在应用中运行。</div>';
  throw new Error("tauri runtime missing");
}

export const invoke = core.invoke.bind(core);
export const convertFileSrc = core.convertFileSrc.bind(core);

/** 调用命令并统一错误提示。`fn` 为 api 中的命令函数，`args` 为参数数组（自动展开）。 */
export async function call(fn, args = [], onError) {
  try {
    return await fn(...args);
  } catch (e) {
    const msg = typeof e === "string" ? e : (e?.message ?? String(e));
    if (onError) onError(msg);
    else ui.toast(msg, "error");
    const error = new Error(msg, { cause: e });
    error.reported = true;
    throw error;
  }
}

async function audioAction(command, args = {}) {
  const waits = [];
  document.dispatchEvent(new CustomEvent("stop-video", {detail:{waits}}));
  await Promise.all(waits);
  return invoke(command,args);
}

/** 新 EQ 曲线 id 里的 UUID：优先走后端命令，拿不到时退回 WebView 自带的实现。 */
export async function newUuid() {
  try {
    const uuid = await api.newUuid();
    if (typeof uuid === "string" && uuid) return uuid;
  } catch { /* 退回 crypto.randomUUID */ }
  return crypto.randomUUID();
}

// ---- 各领域命令 ----
export const api = {
  openVideo: open => invoke("open_video", { open }),
  controlVideo: control => invoke("control_video", { control }),
  videoSnapshot: () => invoke("video_snapshot"),
  videoHistory: () => invoke("video_history"),
  pickSubtitle: () => invoke("pick_subtitle"),
  bindVideoSubtitle: (videoId, trackId, path) => invoke("bind_video_subtitle", { videoId, trackId, path }),
  pickVideoFiles: () => invoke("pick_video_files"),
  indexVideoFiles: paths => invoke("index_video_files", { paths }),
  integrationStatus: () => invoke("integration_status"),
  registerPlayer: (audio, video) => invoke("register_player", { audio, video }),
  unregisterPlayer: () => invoke("unregister_player"),
  cleanupLegacy: () => invoke("cleanup_legacy"),
  openDefaultApps: () => invoke("open_default_apps"),
  formatCapabilities: () => invoke("format_capabilities"),
  inspectLocalUpdate: () => invoke("inspect_local_update"),
  installLocalUpdate: () => invoke("install_local_update"),
  localUpdateStatus: () => invoke("local_update_status"),
  startVideoCompat: path => invoke("start_video_compat", { path }),
  videoCompatProgress: () => invoke("video_compat_progress"),
  cancelVideoCompat: () => invoke("cancel_video_compat"),
  clearVideoCache: () => invoke("clear_video_cache"),
  searchCovers: (title, artist, album = "", durationMs = 0, source = "all") => invoke("search_covers", { title, artist, album, durationMs, source }),
  startMetadataBatch: (ids, kind, embed = false) => invoke("start_metadata_batch", { ids, kind, embed }),
  metadataBatchProgress: () => invoke("metadata_batch_progress"),
  cancelMetadataBatch: id => invoke("cancel_metadata_batch", { id }),
  setTrackCover: (id, url) => invoke("set_track_cover", { id, url }),
  importTrackCover: id => invoke("import_track_cover", { id }),
  pickCoverImage: () => invoke("pick_cover_image"),
  setPlaylistTrackCover: (playlistId, trackId, source, force) => invoke("set_playlist_track_cover", { playlistId, trackId, source, force }),
  decryptInfo: () => invoke("decrypt_info"),
  getDecryptProgress: () => invoke("get_decrypt_progress"),
  startDecrypt: (paths, outputDir, autoImport) => invoke("start_decrypt", { paths, outputDir, autoImport }),
  cancelDecrypt: () => invoke("cancel_decrypt"),
  pickEncryptedFiles: () => invoke("pick_encrypted_files"),
  getMissingTracks: () => invoke("get_missing_tracks"),
  repairLibrary: (folder) => invoke("repair_library", { folder }),
  tidyLibrary: (dirs, execute) => invoke("tidy_library", { dirs, execute }),
  pathStatus: (path) => invoke("path_status", { path }),
  copyPath: (path) => invoke("copy_path", { path }),
  getRanking: (period = "total") => invoke("get_ranking", { period }),
  scanVideos: (path) => invoke("scan_videos", { path }),
  getVideos: () => invoke("get_videos"),
  bindMv: (trackId, videoId) => invoke("bind_mv", { trackId, videoId }),
  forgetVideo: (id) => invoke("forget_video", { id }),
  pickVideo: () => invoke("pick_video"),
  videoThumbnail: (path) => invoke("video_thumbnail", { path }),
  setVideoThumbnail: (path, image) => invoke("set_video_thumbnail", { path, image }),
  resetVideoThumbnail: (path) => invoke("reset_video_thumbnail", { path }),
  takeOpenFiles: () => invoke("take_open_files"),
  prepareVideo: (path) => invoke("prepare_video", { path }),
  importBackground: () => invoke("import_background"),
  appearanceStatus: () => invoke("appearance_status"),
  scanWallpapers: (root) => invoke("scan_wallpapers", { root }),
  importWallpaper: (folder) => invoke("import_wallpaper", { folder }),
  prepareScene: (folder) => invoke("prepare_scene_wallpaper", { folder }),
  setWindowOpacity: (value) => invoke("set_window_opacity", { value }),
  getSoundDiagnostics: () => invoke("get_sound_diagnostics"),
  openSoundSettings: (page) => invoke("open_sound_settings", { page }),
  setDesktopLyrics: (patch) => invoke("set_desktop_lyrics", { patch }),
  moveDesktopLyrics: () => invoke("move_desktop_lyrics"),
  openDesktopLyricsSettings: () => invoke("open_desktop_lyrics_settings"),
  importLyrics: (id) => invoke("import_lyrics", { id }),
  clipAudio: (id, startMs, endMs, sessionId = null) => invoke("clip_audio", { id, startMs, endMs, sessionId }),
  openClipSession: id => invoke("open_clip_session", { id }),
  closeClipSession: sessionId => invoke("close_clip_session", { sessionId }),
  loadClipWaveform: sessionId => invoke("load_clip_waveform", { sessionId }),
  clipBounds: (sessionId, startMs, endMs) => invoke("clip_bounds", { sessionId, startMs, endMs }),
  previewClip: (sessionId, startMs, endMs, result = false) => invoke("preview_clip", { sessionId, startMs, endMs, result }),
  editPlaylist: (id, name, description, tags) => invoke("edit_playlist", { id, name, description, tags }),
  // 资料库
  scanFolder: (path) => invoke("scan_folder", { path }),
  scanFiles: (paths) => invoke("scan_files", { paths }),
  getTracks: () => invoke("get_tracks"),
  getAlbums: () => invoke("get_albums"),
  getArtists: () => invoke("get_artists"),
  searchTracks: (query) => invoke("search_tracks", { query }),
  trackCount: () => invoke("track_count"),
  removeTracks: (ids) => invoke("remove_tracks", { ids }),
  removeTrack: (id) => invoke("remove_track", { id }),
  removeFolder: (path) => invoke("remove_folder", { path }),
  relocateTrack: (id, folder) => invoke("relocate_track", { id, folder }),
  pickFolder: () => invoke("pick_folder"),
  pickFiles: () => invoke("pick_files"),
  reveal: (path) => invoke("reveal_in_file_manager", { path }),
  getScanProgress: () => invoke("get_scan_progress"),
  cancelScan: () => invoke("cancel_scan"),

  playbackAction: (action, keys = [], before = null, number = null) => invoke("playback_action", { action, keys, before, number }),
  showMain: () => invoke("show_main"),
  exitApp: () => invoke("exit_app"),
  setShortcutCapture: active => invoke("set_shortcut_capture", { active }),
  adjustLyricsDelay: (id, delta) => invoke("adjust_lyrics_delay", { id, delta }),
  // 播放
  playTracks: (ids, index, startMs = 0) => audioAction("play_tracks", { ids, index, startMs }),
  enqueue: (ids) => invoke("enqueue", { ids }),
  playNext: (ids) => invoke("play_next", { ids }),
  queueJump: index => audioAction("queue_jump", {index}),
  queueRemove: (index) => invoke("queue_remove", { index }),
  queueClearUpcoming: () => invoke("queue_clear_upcoming"),
  pause: () => invoke("pause"),
  resume: () => audioAction("resume"),
  toggle: () => audioAction("toggle"),
  stop: () => invoke("stop"),
  next: () => audioAction("next"),
  prev: () => audioAction("prev"),
  seek: (ms) => invoke("seek", { ms }),
  setVolume: (volume) => invoke("set_volume", { volume }),
  setMuted: (muted) => invoke("set_muted", { muted }),
  setMode: (mode) => invoke("set_mode", { mode }),
  setSpeed: (speed) => invoke("set_speed", { speed }),
  setEq: (gains, enabled) => invoke("set_eq", { gains, enabled }),
  setCrossfade: (ms) => invoke("set_crossfade", { ms }),
  setGapless: (enabled) => invoke("set_gapless", { enabled }),
  setAbLoop: (ab) => invoke("set_ab_loop", { ab }),
  markAbA: () => invoke("mark_ab_a"),
  markAbB: () => invoke("mark_ab_b"),
  setSleepTimer: (seconds) => invoke("set_sleep_timer", { seconds }),
  getPlayerState: () => invoke("get_player_state"),
  getSpectrum: () => invoke("get_spectrum"),
  exportAudioDiagnostics: (id) => invoke("export_audio_diagnostics", { id }),
  switchOutputMode: (exclusive) => invoke("switch_output_mode", { exclusive }),
  analyzeAudioLossless: (id) => invoke("analyze_audio_lossless", { id }),

  // 播放列表
  getPlaylists: () => invoke("get_playlists"),
  getPlaylist: (id) => invoke("get_playlist", { id }),
  createPlaylist: (name) => invoke("create_playlist", { name }),
  createSmartPlaylist: (name, rule) =>
    invoke("create_smart_playlist", { name, rule }),
  refreshSmartPlaylist: (id) => invoke("refresh_smart_playlist", { id }),
  previewSmartRule: (rule) => invoke("preview_smart_rule", { rule }),
  describeSmartRule: (rule) => invoke("describe_smart_rule", { rule }),
  renamePlaylist: (id, name) => invoke("rename_playlist", { id, name }),
  deletePlaylist: (id) => invoke("delete_playlist", { id }),
  addToPlaylist: (id, trackIds) => invoke("add_to_playlist", { id, trackIds }),
  removeFromPlaylist: (id, trackIds) =>
    invoke("remove_from_playlist", { id, trackIds }),
  reorderPlaylist: (id, from, to) =>
    invoke("reorder_playlist", { id, from, to }),
  clearPlaylist: (id) => invoke("clear_playlist", { id }),

  // 歌词
  getLyrics: (id) => invoke("get_lyrics", { id }),
  saveLyricsFile: (id, lrcText) => invoke("save_lyrics_file", { id, lrcText }),
  parseLrcText: (text) => invoke("parse_lrc_text", { text }),
  toLrcText: (lyric) => invoke("to_lrc_text", { lyric }),
  searchLyrics: (id, title, artist) => invoke("search_lyrics", { id, title, artist }),
  downloadLyrics: (provider, remoteId, token) => invoke("download_lyrics", { provider, remoteId, token }),
  storeLyrics: (id, lyric, versionKey, versionLabel) => invoke("store_lyrics", { id, lyric, versionKey, versionLabel }),
  setLyricsDelay: (id, delayMs) => invoke("set_lyrics_delay", { id, delayMs }),
  getLyricsVersions: (id) => invoke("list_lyrics_versions", { id }),
  setLyricsChoice: (id, key) => invoke("set_lyrics_choice", { id, key }),
  exportLyrics: (lyric) => invoke("export_lyrics", { lyric }),
  saveExportFile: (name, data, binary = false) => invoke("save_export_file", { name, data, binary }),
  openExternalUrl: (url) => invoke("open_external_url", { url }),
  coverDataUrl: (path) => invoke("cover_data_url", { path }),

  // 元数据与统计
  getTags: (id) => invoke("get_tags", { id }),
  writeTags: (id, edit) => invoke("write_tags", { id, edit }),
  setRating: (id, rating) => invoke("set_rating", { id, rating }),
  setFavorite: (id, favorite) => invoke("set_favorite", { id, favorite }),
  setFavoritesBatch: (ids, favorite) => invoke("set_favorites_batch", { ids, favorite }),
  getStats: (id) => invoke("get_stats", { id }),
  getAllStats: () => invoke("get_all_stats"),

  // 网络
  dlnaDiscover: (timeoutMs = 3000) => invoke("dlna_discover", { timeoutMs }),
  dlnaCast: (id, rendererId) => invoke("dlna_cast", { id, rendererId }),
  dlnaStop: () => invoke("dlna_stop"),
  dlnaPause: () => invoke("dlna_pause"),
  dlnaResume: () => invoke("dlna_resume"),
  dlnaSetVolume: (volume) => invoke("dlna_set_volume", { volume }),
  lanIp: () => invoke("lan_ip"),
  castServerPort: () => invoke("cast_server_port"),
  mountSmb: (share) => invoke("mount_smb", { share }),
  unmountShare: (mountPoint) => invoke("unmount_share", { mountPoint }),
  scanMount: (mountPoint) => invoke("scan_mount", { mountPoint }),

  // 设置
  getSettings: () => invoke("get_settings"),
  saveSettings: (settings) => invoke("save_settings", { settings }),
  patchSettings: (patch) => invoke("patch_settings", { patch }),
  getNativeDrop: () => invoke("get_native_drop"),
  classifyPaths: (paths) => invoke("classify_paths", { paths }),
  addMusicFolder: (path) => invoke("add_music_folder", { path }),
  removeMusicFolder: (path) => invoke("remove_music_folder", { path }),
  listAudioDevices: () => invoke("list_audio_devices"),
  currentOutputDevice: () => invoke("current_output_device"),
  pluginsAvailable: () => invoke("plugins_available"),
  pluginsHasCapability: (capability) => invoke("plugins_has_capability", { capability }),
  pluginsInfo: () => invoke("plugins_info"),
  pluginsToggle: (name, enabled) => invoke("plugins_toggle", { name, enabled }),
  pluginsImport: () => invoke("plugins_import"),
  pluginsOpenDir: () => invoke("plugins_open_dir"),
  getArtistMeta: (name) => invoke("get_artist_meta", { name }),
  setArtistMeta: (name, bio) => invoke("set_artist_meta", { name, bio }),
  fetchArtistInfo: (name) => invoke("fetch_artist_info", { name }),
  audioOutputStatus: () => invoke("audio_output_status"),
  reconnectAudioOutput: () => invoke("reconnect_audio_output"),
  appDataDir: () => invoke("app_data_dir"),
  coversDir: () => invoke("covers_dir"),
  isSilentMode: () => invoke("is_silent_mode"),
  engineInfo: () => invoke("engine_info"),
  eqCatalog: () => invoke("eq_catalog"),
  newUuid: () => invoke("new_uuid"),
  eqFrequencies: () => invoke("eq_frequencies"),
  exportEqPresets: (profiles) => invoke("export_eq_presets", { profiles }),
  importEqPresets: () => invoke("import_eq_presets"),
  setVizEnabled: (enabled) => invoke("set_viz_enabled", { enabled }),
  vizEnabled: () => invoke("viz_enabled"),
};

import * as ui from "./ui.js";
