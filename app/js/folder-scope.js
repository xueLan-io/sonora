// 监控文件夹的包含关系：同一路径在不同来源里可能是 / 或 \，比较前统一成
// 小写、正斜杠、结尾不带分隔符，避免误判归属或漏判嵌套。

export const folderKey = (path) => String(path ?? "").replace(/\\/g, "/").replace(/\/+$/u, "").toLowerCase();

/** 某目录（含子目录）里的曲目。 */
export function songsInFolder(tracks, folder) {
  const key = `${folderKey(folder)}/`;
  return (tracks || []).filter((track) => folderKey(track.path || "").startsWith(key));
}

/**
 * 找出被另一个监控目录"完全包含"的目录：A 位于 B 之下，且 A 里的曲目集合
 * 全部也在 B 里。返回 `[{ inner, outer, count }]`，按目录深度从深到浅。
 * 完全包含时继续监控内层目录只是重复扫描，提示用户停掉内层即可。
 */
export function containedFolders(folders, tracks) {
  const list = (folders || []).map((folder) => ({ folder, key: folderKey(folder) }));
  const songs = new Map(list.map(({ folder, key }) => [key, new Set(songsInFolder(tracks, folder).map((track) => track.id))]));
  const hints = [];
  for (const inner of list) {
    if (!inner.key) continue;
    const innerSongs = songs.get(inner.key);
    for (const outer of list) {
      if (outer.key === inner.key) continue;
      // 路径前缀判定：`b/a` 在 `b` 之下；`b2` 不以 `b/` 开头，不会被误判。
      if (!inner.key.startsWith(`${outer.key}/`)) continue;
      const outerSongs = songs.get(outer.key);
      const covered = [...innerSongs].every((id) => outerSongs.has(id));
      // 内层还没扫到曲目时不算"完全包含"——没有证据，不催用户停监控。
      if (!covered || !innerSongs.size) continue;
      hints.push({ inner: inner.folder, outer: outer.folder, count: innerSongs.size });
      break;
    }
  }
  return hints;
}
