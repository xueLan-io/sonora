// 批 4 / 批 5 的跨文件契约：源码级断言，防止后续改动把语义改回去。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const source = name => readFileSync(new URL(`../app/${name}`, import.meta.url), "utf8");

test("playlist cover commands exist and are wired to the frontend", () => {
  const api = source("js/api.js");
  assert.match(api, /setPlaylistCover:\s*\(id, source\)\s*=>\s*invoke\("set_playlist_cover"/);
  assert.match(api, /clearPlaylistCover:\s*\(id\)\s*=>\s*invoke\("clear_playlist_cover"/);

  const playlists = source("js/views/playlists.js");
  // 优先级：独立封面 > 指定的那首歌 > 第一首有封面的曲目。
  assert.match(playlists, /const picked = pl\.cover_track_id \? store\.trackMap\?\.get\(pl\.cover_track_id\)\?\.cover_path/);
  assert.match(playlists, /return pl\.cover_path \|\| picked \|\| tracksByIds\(pl\.track_ids\)/);
  assert.match(api, /setPlaylistCoverFromTrack:\s*\(id, trackId\)\s*=>\s*invoke\("set_playlist_cover_from_track"/);
  assert.match(playlists, /openPlaylistCoverEditor\(pl\)/);
  assert.match(playlists, /用作歌单封面/);
  assert.match(playlists, /openPlaylistExport\(pl, allTracks, playlistCoverPath\(pl\)\)/);
  assert.match(playlists, /更换歌曲封面/, "曲目封面入口要与歌单封面区分");

  const covers = source("js/covers.js");
  assert.match(covers, /api\.setPlaylistCover\(playlist\.id, \{ image \}\)/);
  assert.match(covers, /api\.setPlaylistCover\(playlist\.id, \{ url: row\.url \}\)/);
  assert.match(covers, /api\.setPlaylistCoverFromTrack\(playlist\.id, t\.id\)/);
  assert.match(covers, /api\.clearPlaylistCover\(playlist\.id\)/);
  assert.match(covers, /pickCoverImage\("cover", "选择歌单封面"\)/);
});

test("share images have exactly one watermark controlled by the single toggle", () => {
  const code = source("js/playlist-export.js");
  assert.doesNotMatch(code, /\bbrand\s*\(/, "右上角常显品牌必须移除");
  const calls = code.split("\n")
    .filter(line => line.trimStart().startsWith("watermark(ctx,"))
    .map(line => /,\s*(\w+)\)\s*;/.exec(line)?.[1]);
  assert.equal(calls.length, 3);
  assert(calls.every(name => name === "withWatermark"), `水印开关未统一：${calls}`);
  assert.doesNotMatch(code, /fillText\("SONORA"/);
});

test("MV resolution retries after prepareVideo and refresh clears failed cache", () => {
  const card = source("js/views/mv-card.js");
  assert.match(card, /api\.videoResolution\(video\.path\)/);
  assert.match(card, /await api\.prepareVideo\(video\.path\)/);
  assert.match(card, /RESOLUTION_TTL_MS/);
  assert.match(card, /export function clearMvResolutionCache/);
  const media = source("js/views/media.js");
  assert.match(media, /clearMvResolutionCache\(\); mediaView\.refresh\(\)/);
});

test("recent videos and MV page share one pager component and one CSS block", () => {
  const pager = source("js/mv-pager.js");
  assert.match(pager, /export const MV_PAGE_SIZE = 12/);
  assert.match(pager, /export function mvPager/);
  for (const file of ["js/views/media.js", "js/video-history-ui.js"]) {
    assert.match(source(file), /import \{ MV_PAGE_SIZE, mvPager \}/, file);
  }
  for (const file of ["card-design.css", "recent-videos.css"]) {
    assert.doesNotMatch(source(file), /\.recent-mv-pager/, file);
  }
  assert.equal([...source("card-design.css").matchAll(/\.mv-pager\s*\{/g)].length, 1);
});

test("repair rows are compact, batch-selectable, and summary/tidy areas stay separate", () => {
  const repair = source("js/views/repair.js");
  assert.match(repair, /repair-row repair-row-compact/);
  assert.match(repair, /class: "repair-select"/);
  assert.match(repair, /batchRelocateSelected/);
  assert.match(repair, /await call\(api\.relocateTrack, \[id, folder\]/);
  assert.match(repair, /function paintSummary/);
  assert.match(repair, /function renderTidy/);
  assert.match(repair, /title: row\.original_path/);
  const html = source("index.html");
  assert.match(html, /id="repair-start"/);
  assert.match(html, /id="tidy-report"/);
  assert.match(source("card-design.css"), /#view-repair \.repair-row-compact/);
});
