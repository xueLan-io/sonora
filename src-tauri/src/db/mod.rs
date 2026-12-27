//! 本地持久化（redb）：曲目、播放列表、统计、设置。
//! 值统一以 JSON 字节存储，键为稳定曲目 ID 或列表 ID。

use crate::error::{AppError, AppResult};
use crate::models::{LoudnessMeasurement, Playlist, Track, TrackStats};
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use std::collections::{HashMap, HashSet};
use std::path::Path;
pub mod release_paths;
pub mod statistics;
#[cfg(test)]
mod statistics_tests;
use statistics::ReferenceOperation;

const TRACKS: TableDefinition<&str, &[u8]> = TableDefinition::new("tracks");
const PLAYLISTS: TableDefinition<&str, &[u8]> = TableDefinition::new("playlists");
const STATS: TableDefinition<&str, &[u8]> = TableDefinition::new("stats");
const SETTINGS: TableDefinition<&str, &[u8]> = TableDefinition::new("settings");
/// 歌手附加资料（简介等），键为小写歌手名；歌手本身从曲目标签推导，无实体表。
const ARTIST_META: TableDefinition<&str, &[u8]> = TableDefinition::new("artist_meta");
/// 声纹指纹（Chromaprint，zlib+base64 字符串），键为曲目 id；与曲目记录解耦，可随时重建。
const AUDIO_FP: TableDefinition<&str, &str> = TableDefinition::new("audio_fp");
/// 实测响度（EBU R128，JSON `{lufs,true_peak}`），键为曲目 id；派生缓存，可随时重算。
const LOUDNESS: TableDefinition<&str, &str> = TableDefinition::new("loudness");

pub struct Db {
    db: Database,
    pub statistics: statistics::Statistics,
    references: std::sync::Mutex<()>,
}

impl Db {
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(path).map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        // 建表（幂等）
        let tx = db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let _ = tx.open_table(TRACKS);
            let _ = tx.open_table(PLAYLISTS);
            let _ = tx.open_table(STATS);
            let _ = tx.open_table(SETTINGS);
            let _ = tx.open_table(ARTIST_META);
            let _ = tx.open_table(AUDIO_FP);
            let _ = tx.open_table(LOUDNESS);
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let statistics = statistics::Statistics::open(&path.with_extension("stats.sqlite"))?;
        let result = Self {
            db,
            statistics,
            references: std::sync::Mutex::new(()),
        };
        result.statistics.migrate(&result.legacy_stats()?)?;
        result.replay_references()?;
        Ok(result)
    }

    /// 把当前已提交状态复制成一个新的 redb。
    ///
    /// 不能直接拷 `library.redb`：运行中的 redb 对文件持有字节范围锁，
    /// 另一个句柄读它会直接报 ERROR_LOCK_VIOLATION；就算读得到，边提交边拷
    /// 也会拿到半截数据（0.6.0 出过 3.8 MB 拷成 1.5 MB）。
    /// 这里改用读事务做逻辑快照：读事务看到的是一致版本，逐表写入新库即可。
    pub fn snapshot_to(&self, target: &Path) -> AppResult<()> {
        let err = |e: String| AppError::Db(e);
        let copy = Database::create(target).map_err(|e| err(e.to_string()))?;
        let read = self.db.begin_read().map_err(|e| err(e.to_string()))?;
        let write = copy.begin_write().map_err(|e| err(e.to_string()))?;
        {
            for definition in [TRACKS, PLAYLISTS, STATS, SETTINGS, ARTIST_META] {
                let Ok(source) = read.open_table(definition) else {
                    continue;
                };
                let mut destination = write.open_table(definition).map_err(|e| err(e.to_string()))?;
                for entry in source.iter().map_err(|e| err(e.to_string()))? {
                    let (key, value) = entry.map_err(|e| err(e.to_string()))?;
                    destination
                        .insert(key.value(), value.value())
                        .map_err(|e| err(e.to_string()))?;
                }
            }
            if let Ok(source) = read.open_table(AUDIO_FP) {
                let mut destination = write.open_table(AUDIO_FP).map_err(|e| err(e.to_string()))?;
                for entry in source.iter().map_err(|e| err(e.to_string()))? {
                    let (key, value) = entry.map_err(|e| err(e.to_string()))?;
                    destination
                        .insert(key.value(), value.value())
                        .map_err(|e| err(e.to_string()))?;
                }
            }
            if let Ok(source) = read.open_table(LOUDNESS) {
                let mut destination: redb::Table<'_, &str, &str> =
                    write.open_table(LOUDNESS).map_err(|e| err(e.to_string()))?;
                for entry in source.iter().map_err(|e| err(e.to_string()))? {
                    let (key, value) = entry.map_err(|e| err(e.to_string()))?;
                    destination
                        .insert(key.value(), value.value())
                        .map_err(|e| err(e.to_string()))?;
                }
            }
        }
        write.commit().map_err(|e| err(e.to_string()))?;
        Ok(())
    }

    // ---------- 曲目 ----------

    /// Prefer the cache copied with this profile over an absolute path into an older profile.
    pub fn relocate_cached_covers(&self, covers: &Path) -> AppResult<()> {
        let mut updates = Vec::new();
        for mut track in self.all_tracks()? {
            let Some(old) = track.cover_path.as_deref().map(Path::new) else {
                continue;
            };
            if old.parent().and_then(Path::file_name) != Some(std::ffi::OsStr::new("covers")) {
                continue;
            }
            let Some(name) = old.file_name() else {
                continue;
            };
            let local = covers.join(name);
            if local != old && local.is_file() {
                track.cover_path = Some(local.to_string_lossy().into());
                updates.push(track);
            }
        }
        if updates.is_empty() {
            return Ok(());
        }
        let db_error = |e: String| crate::error::AppError::Db(e);
        let tx = self.db.begin_write().map_err(|e| db_error(e.to_string()))?;
        {
            let mut table = tx.open_table(TRACKS).map_err(|e| db_error(e.to_string()))?;
            for track in updates {
                let json = serde_json::to_vec(&track).map_err(|e| db_error(e.to_string()))?;
                table
                    .insert(track.id.as_str(), json.as_slice())
                    .map_err(|e| db_error(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| db_error(e.to_string()))?;
        Ok(())
    }

    pub fn upsert_track(&self, track: &Track) -> AppResult<()> {
        let json =
            serde_json::to_vec(track).map_err(|e| crate::error::AppError::Other(e.to_string()))?;
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut t = tx
                .open_table(TRACKS)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            t.insert(track.id.as_str(), json.as_slice())
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    /// Replace duplicate identities and migrate all references in one transaction.
    pub fn merge_tracks(&self, track: &Track, aliases: &[String]) -> AppResult<()> {
        if aliases.is_empty() {
            return self.upsert_track(track);
        }
        let _guard = self
            .references
            .lock()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        self.replay_references()?;
        let db_error = |e: String| crate::error::AppError::Db(e);
        let victims: HashSet<&str> = aliases
            .iter()
            .map(String::as_str)
            .filter(|id| *id != track.id)
            .collect();
        let tx = self.db.begin_write().map_err(|e| db_error(e.to_string()))?;
        {
            let mut tracks = tx.open_table(TRACKS).map_err(|e| db_error(e.to_string()))?;
            let json = serde_json::to_vec(track).map_err(|e| db_error(e.to_string()))?;
            tracks
                .insert(track.id.as_str(), json.as_slice())
                .map_err(|e| db_error(e.to_string()))?;
            for id in &victims {
                tracks.remove(*id).map_err(|e| db_error(e.to_string()))?;
            }
            {
                // 被并入库的旧记录不再保留声纹指纹（胜者保留自己的）
                let mut audio_fp = tx.open_table(AUDIO_FP).map_err(|e| db_error(e.to_string()))?;
                for id in &victims {
                    audio_fp.remove(*id).map_err(|e| db_error(e.to_string()))?;
                }
            }
            {
                // 实测响度同理：旧记录移除，胜者保留自己的测量值
                let mut loudness = tx.open_table(LOUDNESS).map_err(|e| db_error(e.to_string()))?;
                for id in &victims {
                    loudness.remove(*id).map_err(|e| db_error(e.to_string()))?;
                }
            }
            Self::queue_reference(
                &tx,
                &ReferenceOperation::Merge {
                    keeper: track.id.clone(),
                    aliases: aliases.to_vec(),
                },
            )?;
            let mut playlists = tx
                .open_table(PLAYLISTS)
                .map_err(|e| db_error(e.to_string()))?;
            let mut updates = Vec::new();
            for item in playlists.iter().map_err(|e| db_error(e.to_string()))? {
                let (key, value) = item.map_err(|e| db_error(e.to_string()))?;
                let mut playlist: Playlist =
                    serde_json::from_slice(value.value()).map_err(|e| db_error(e.to_string()))?;
                let mut changed = false;
                for ids in [
                    &mut playlist.track_ids,
                    &mut playlist.pinned_track_ids,
                    &mut playlist.excluded_track_ids,
                ] {
                    if ids.iter().any(|id| victims.contains(id.as_str())) {
                        changed = true;
                        let mut seen = HashSet::new();
                        *ids = ids
                            .drain(..)
                            .map(|id| {
                                if victims.contains(id.as_str()) {
                                    track.id.clone()
                                } else {
                                    id
                                }
                            })
                            .filter(|id| seen.insert(id.clone()))
                            .collect();
                    }
                }
                if !changed {
                    continue;
                }
                updates.push((
                    key.value().to_string(),
                    serde_json::to_vec(&playlist).map_err(|e| db_error(e.to_string()))?,
                ));
            }
            for (key, json) in updates {
                playlists
                    .insert(key.as_str(), json.as_slice())
                    .map_err(|e| db_error(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| db_error(e.to_string()))?;
        self.replay_references()?;
        Ok(())
    }

    pub fn remove_track(&self, id: &str) -> AppResult<()> {
        self.remove_tracks(&[id.to_string()]).map(|_| ())
    }

    /// Atomically remove library records, stats and playlist references; audio files are retained.
    pub fn remove_tracks(&self, ids: &[String]) -> AppResult<usize> {
        let _guard = self
            .references
            .lock()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        self.replay_references()?;
        let victims: HashSet<&str> = ids.iter().map(String::as_str).collect();
        if victims.is_empty() {
            return Ok(0);
        }
        let db_error = |e: String| crate::error::AppError::Db(e);
        let tx = self.db.begin_write().map_err(|e| db_error(e.to_string()))?;
        let mut removed = 0;
        {
            let mut tracks = tx.open_table(TRACKS).map_err(|e| db_error(e.to_string()))?;
            for id in &victims {
                if tracks
                    .remove(*id)
                    .map_err(|e| db_error(e.to_string()))?
                    .is_some()
                {
                    removed += 1;
                }
            }
            {
                // 记录移除后声纹指纹一并清理，避免孤儿缓存
                let mut audio_fp = tx.open_table(AUDIO_FP).map_err(|e| db_error(e.to_string()))?;
                for id in &victims {
                    audio_fp.remove(*id).map_err(|e| db_error(e.to_string()))?;
                }
            }
            {
                // 记录移除后实测响度一并清理，避免孤儿缓存
                let mut loudness = tx.open_table(LOUDNESS).map_err(|e| db_error(e.to_string()))?;
                for id in &victims {
                    loudness.remove(*id).map_err(|e| db_error(e.to_string()))?;
                }
            }
            Self::queue_reference(&tx, &ReferenceOperation::Remove { ids: ids.to_vec() })?;
            let mut playlists = tx
                .open_table(PLAYLISTS)
                .map_err(|e| db_error(e.to_string()))?;
            let mut updates = Vec::new();
            for item in playlists.iter().map_err(|e| db_error(e.to_string()))? {
                let (key, value) = item.map_err(|e| db_error(e.to_string()))?;
                let mut playlist: Playlist =
                    serde_json::from_slice(value.value()).map_err(|e| db_error(e.to_string()))?;
                let mut changed = false;
                for ids in [
                    &mut playlist.track_ids,
                    &mut playlist.pinned_track_ids,
                    &mut playlist.excluded_track_ids,
                ] {
                    let before = ids.len();
                    ids.retain(|id| !victims.contains(id.as_str()));
                    changed |= before != ids.len();
                }
                if changed {
                    updates.push((
                        key.value().to_string(),
                        serde_json::to_vec(&playlist).map_err(|e| db_error(e.to_string()))?,
                    ));
                }
            }
            for (key, json) in updates {
                playlists
                    .insert(key.as_str(), json.as_slice())
                    .map_err(|e| db_error(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| db_error(e.to_string()))?;
        self.replay_references()?;
        Ok(removed)
    }

    /// 删除某个目录前缀下的所有曲目（文件夹取消监控时用），返回删除数量
    pub fn remove_tracks_under(&self, dir_prefix: &str) -> AppResult<usize> {
        let prefix = crate::util::path_id(Path::new(dir_prefix));
        let prefix = format!("{}/", prefix.trim_end_matches('/'));
        let ids = self
            .all_tracks()?
            .into_iter()
            .filter(|t| crate::util::path_id(Path::new(&t.path)).starts_with(&prefix))
            .map(|t| t.id)
            .collect::<Vec<_>>();
        self.remove_tracks(&ids)
    }

    pub fn all_tracks(&self) -> AppResult<Vec<Track>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(TRACKS) {
            Ok(t) => t,
            Err(_) => return Ok(Vec::new()),
        };
        let mut out = Vec::new();
        for (_, v) in t
            .iter()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .flatten()
        {
            if let Ok(mut track) = serde_json::from_slice::<Track>(v.value()) {
                track.supported = crate::util::is_supported_format(Path::new(&track.path));
                out.push(track);
            }
        }
        Ok(out)
    }

    pub fn track(&self, id: &str) -> AppResult<Option<Track>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(TRACKS) {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        Ok(t.get(id)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .and_then(|g| serde_json::from_slice::<Track>(g.value()).ok())
            .map(|mut track| {
                track.supported = crate::util::is_supported_format(Path::new(&track.path));
                track
            }))
    }

    pub fn track_count(&self) -> AppResult<usize> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(TRACKS) {
            Ok(t) => t,
            Err(_) => return Ok(0),
        };
        Ok(t.len()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))? as usize)
    }

    // ---------- 播放列表 ----------

    pub fn edit_playlist_members(
        &self,
        id: &str,
        track_ids: &[String],
        add: bool,
    ) -> AppResult<Playlist> {
        let mut pl = self
            .playlist(id)?
            .ok_or_else(|| crate::error::AppError::NotFound(format!("歌单不存在: {id}")))?;
        for tid in track_ids {
            if add {
                if self.track(tid)?.is_none() {
                    continue;
                }
                if pl.is_smart {
                    pl.excluded_track_ids.retain(|id| id != tid);
                    if !pl.pinned_track_ids.contains(tid) {
                        pl.pinned_track_ids.push(tid.clone());
                    }
                }
                if !pl.track_ids.contains(tid) {
                    pl.track_ids.push(tid.clone());
                }
            } else {
                pl.track_ids.retain(|id| id != tid);
                if pl.is_smart {
                    pl.pinned_track_ids.retain(|id| id != tid);
                    if !pl.excluded_track_ids.contains(tid) {
                        pl.excluded_track_ids.push(tid.clone());
                    }
                }
            }
        }
        self.upsert_playlist(&pl)?;
        self.resolve_playlist(pl)
    }

    pub fn resolve_playlist(&self, mut playlist: Playlist) -> AppResult<Playlist> {
        if playlist.is_smart {
            crate::smart::resolve(&mut playlist, &self.all_tracks()?, &self.all_stats()?);
        }
        Ok(playlist)
    }

    pub fn resolved_playlist(&self, id: &str) -> AppResult<Option<Playlist>> {
        self.playlist(id)?
            .map(|p| self.resolve_playlist(p))
            .transpose()
    }

    pub fn resolved_playlists(&self) -> AppResult<Vec<Playlist>> {
        let mut playlists = self.playlists()?;
        if playlists.iter().any(|p| p.is_smart) {
            let tracks = self.all_tracks()?;
            let stats = self.all_stats()?;
            for playlist in &mut playlists {
                crate::smart::resolve(playlist, &tracks, &stats);
            }
        }
        Ok(playlists)
    }

    pub fn upsert_playlist(&self, pl: &Playlist) -> AppResult<()> {
        let json =
            serde_json::to_vec(pl).map_err(|e| crate::error::AppError::Other(e.to_string()))?;
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut t = tx
                .open_table(PLAYLISTS)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            t.insert(pl.id.as_str(), json.as_slice())
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    pub fn delete_playlist(&self, id: &str) -> AppResult<()> {
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut t = tx
                .open_table(PLAYLISTS)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            t.remove(id)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    pub fn playlists(&self) -> AppResult<Vec<Playlist>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(PLAYLISTS) {
            Ok(t) => t,
            Err(_) => return Ok(Vec::new()),
        };
        let mut out = Vec::new();
        for (_, v) in t
            .iter()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .flatten()
        {
            if let Ok(pl) = serde_json::from_slice::<Playlist>(v.value()) {
                out.push(pl);
            }
        }
        out.sort_by_key(|p| p.created);
        Ok(out)
    }

    pub fn playlist(&self, id: &str) -> AppResult<Option<Playlist>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(PLAYLISTS) {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        Ok(t.get(id)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .and_then(|g| serde_json::from_slice::<Playlist>(g.value()).ok()))
    }

    // ---------- 统计 ----------

    pub fn update_stats(
        &self,
        id: &str,
        update: impl FnOnce(&mut TrackStats),
    ) -> AppResult<TrackStats> {
        let _guard = self
            .references
            .lock()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        self.replay_references()?;
        self.statistics.update(id, update)
    }

    pub fn upsert_stats(&self, id: &str, stats: &TrackStats) -> AppResult<()> {
        self.update_stats(id, |value| *value = stats.clone())
            .map(|_| ())
    }

    pub fn stats(&self, id: &str) -> AppResult<TrackStats> {
        let _guard = self
            .references
            .lock()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        self.replay_references()?;
        self.statistics.stats(id)
    }

    pub fn all_stats(&self) -> AppResult<HashMap<String, TrackStats>> {
        let _guard = self
            .references
            .lock()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        self.replay_references()?;
        self.statistics.all()
    }

    pub fn record_play(&self, id: &str, event: &str, at: i64) -> AppResult<()> {
        let _guard = self
            .references
            .lock()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        self.replay_references()?;
        let key = format!("stats_op:play:{event}");
        let operation = ReferenceOperation::Playback {
            id: id.into(),
            event: event.into(),
            at,
        };
        self.set_setting(
            &key,
            &serde_json::to_string(&operation)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?,
        )?;
        self.replay_references()
    }

    fn queue_reference(
        tx: &redb::WriteTransaction,
        operation: &ReferenceOperation,
    ) -> AppResult<()> {
        let key = format!("stats_op:{}", crate::util::new_id());
        let json =
            serde_json::to_vec(operation).map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        tx.open_table(SETTINGS)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .insert(key.as_str(), json.as_slice())
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    fn replay_references(&self) -> AppResult<()> {
        let read = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let table = read
            .open_table(SETTINGS)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let mut pending = Vec::new();
        for row in table
            .iter()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
        {
            let (key, value) = row.map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            if key.value().starts_with("stats_op:") {
                let operation: ReferenceOperation = serde_json::from_slice(value.value())
                    .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
                pending.push((key.value().to_string(), operation));
            }
        }
        drop(table);
        drop(read);
        for (key, operation) in pending {
            self.statistics.apply_reference(&key, &operation)?;
            let tx = self
                .db
                .begin_write()
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            {
                tx.open_table(SETTINGS)
                    .map_err(|e| crate::error::AppError::Db(e.to_string()))?
                    .remove(key.as_str())
                    .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            }
            tx.commit()
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        }
        Ok(())
    }

    fn legacy_stats(&self) -> AppResult<HashMap<String, TrackStats>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(STATS) {
            Ok(t) => t,
            Err(_) => return Ok(HashMap::new()),
        };
        let mut out = HashMap::new();
        for (k, v) in t
            .iter()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .flatten()
        {
            if let Ok(s) = serde_json::from_slice::<TrackStats>(v.value()) {
                out.insert(k.value().to_string(), s);
            }
        }
        Ok(out)
    }

    // ---------- 设置 ----------

    pub fn get_setting(&self, key: &str) -> AppResult<Option<String>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(SETTINGS) {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        Ok(t.get(key)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .map(|g| String::from_utf8_lossy(g.value()).to_string()))
    }

    pub fn set_setting(&self, key: &str, value: &str) -> AppResult<()> {
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut t = tx
                .open_table(SETTINGS)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            t.insert(key, value.as_bytes())
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    // ---------- 歌手资料 ----------

    pub fn get_artist_meta(&self, key: &str) -> AppResult<Option<String>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let t = match tx.open_table(ARTIST_META) {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        Ok(t.get(key)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .map(|g| String::from_utf8_lossy(g.value()).to_string()))
    }

    pub fn set_artist_meta(&self, key: &str, value: &str) -> AppResult<()> {
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut t = tx
                .open_table(ARTIST_META)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            t.insert(key, value.as_bytes())
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    // ---------- 声纹指纹 ----------

    pub fn audio_fingerprint(&self, track_id: &str) -> AppResult<Option<String>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let table = match tx.open_table(AUDIO_FP) {
            Ok(table) => table,
            Err(_) => return Ok(None),
        };
        Ok(table
            .get(track_id)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
            .map(|value| value.value().to_string()))
    }

    /// 写入或清除某条曲目的声纹指纹。
    pub fn set_audio_fingerprint(&self, track_id: &str, value: Option<&str>) -> AppResult<()> {
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut table = tx
                .open_table(AUDIO_FP)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            match value {
                Some(text) => {
                    table
                        .insert(track_id, text)
                        .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
                }
                None => {
                    table
                        .remove(track_id)
                        .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
                }
            }
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    /// 一次读事务取回全部声纹指纹（track_id → zlib+base64）。
    pub fn all_audio_fingerprints(&self) -> AppResult<std::collections::HashMap<String, String>> {
        let mut out = std::collections::HashMap::new();
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let table = match tx.open_table(AUDIO_FP) {
            Ok(table) => table,
            Err(_) => return Ok(out),
        };
        for item in table
            .iter()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
        {
            let (key, value) = item.map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            out.insert(key.value().to_string(), value.value().to_string());
        }
        Ok(out)
    }

    /// 批量写入声纹指纹（单次提交；供整理/补算阶段集中落盘）。
    pub fn set_audio_fingerprints(&self, entries: &[(String, String)]) -> AppResult<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut table = tx
                .open_table(AUDIO_FP)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            for (id, text) in entries {
                table
                    .insert(id.as_str(), text.as_str())
                    .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            }
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }

    // ---------- 实测响度（ReplayGain 回退） ----------

    /// 读取某条曲目的实测响度；无记录或数据损坏返回 None。
    pub fn loudness_measurement(&self, track_id: &str) -> AppResult<Option<LoudnessMeasurement>> {
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let table = match tx.open_table(LOUDNESS) {
            Ok(table) => table,
            Err(_) => return Ok(None),
        };
        let Some(raw) = table
            .get(track_id)
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
        else {
            return Ok(None);
        };
        Ok(serde_json::from_str::<LoudnessMeasurement>(raw.value())
            .ok()
            .filter(|m| m.lufs.is_finite() && m.true_peak.is_finite() && m.true_peak >= 0.0))
    }

    /// 一次读事务取回全部实测响度（track_id → 测量值）；损坏条目忽略。
    pub fn all_loudness(&self) -> AppResult<HashMap<String, LoudnessMeasurement>> {
        let mut out = HashMap::new();
        let tx = self
            .db
            .begin_read()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        let table = match tx.open_table(LOUDNESS) {
            Ok(table) => table,
            Err(_) => return Ok(out),
        };
        for item in table
            .iter()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?
        {
            let (key, value) = item.map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            if let Ok(measurement) = serde_json::from_str::<LoudnessMeasurement>(value.value()) {
                if measurement.lufs.is_finite()
                    && measurement.true_peak.is_finite()
                    && measurement.true_peak >= 0.0
                {
                    out.insert(key.value().to_string(), measurement);
                }
            }
        }
        Ok(out)
    }

    /// 批量写入实测响度（单次提交；供批量补算阶段集中落盘）。
    pub fn set_loudness_measurements(
        &self,
        entries: &[(String, LoudnessMeasurement)],
    ) -> AppResult<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let tx = self
            .db
            .begin_write()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        {
            let mut table = tx
                .open_table(LOUDNESS)
                .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            for (id, measurement) in entries {
                let json = serde_json::to_string(measurement)
                    .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
                table
                    .insert(id.as_str(), json.as_str())
                    .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
            }
        }
        tx.commit()
            .map_err(|e| crate::error::AppError::Db(e.to_string()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_db(name: &str) -> Db {
        let dir = std::env::temp_dir().join(format!("sonora-test-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        Db::open(&dir.join("test.redb")).expect("open db")
    }

    fn sample_track(id: &str) -> Track {
        Track {
            fingerprint: None,
            file_modified_ms: None,
            id: id.to_string(),
            path: id.to_string(),
            title: format!("Song {id}"),
            artist: "Artist".into(),
            album: "Album".into(),
            album_artist: "Artist".into(),
            genre: "Pop".into(),
            year: Some(2024),
            track_no: Some(1),
            disc_no: None,
            duration_ms: 180_000,
            sample_rate: 44100,
            channels: 2,
            bit_depth: None,
            bitrate_kbps: Some(320),
            format: "MP3".into(),
            cover_path: None,
            file_size: 5_000_000,
            date_added: 1_700_000_000,
            supported: true,
            cue_start_ms: 0,
            replay_gain_db: None,
            replay_gain_peak: None,
        }
    }

    #[test]
    fn track_crud() {
        let db = tmp_db("tracks");
        let t = sample_track("d:/music/a.mp3");
        db.upsert_track(&t).unwrap();
        assert_eq!(db.track_count().unwrap(), 1);
        let got = db.track("d:/music/a.mp3").unwrap().unwrap();
        assert_eq!(got.title, "Song d:/music/a.mp3");
        // 覆盖更新
        let mut t2 = t.clone();
        t2.title = "Renamed".into();
        db.upsert_track(&t2).unwrap();
        assert_eq!(db.track_count().unwrap(), 1);
        assert_eq!(
            db.track("d:/music/a.mp3").unwrap().unwrap().title,
            "Renamed"
        );
        // 删除
        db.remove_track("d:/music/a.mp3").unwrap();
        assert_eq!(db.track_count().unwrap(), 0);
    }

    #[test]
    fn remove_tracks_under_prefix() {
        let db = tmp_db("prefix");
        db.upsert_track(&sample_track("d:/music/a.mp3")).unwrap();
        db.upsert_track(&sample_track("d:/music/sub/b.mp3"))
            .unwrap();
        db.upsert_track(&sample_track("d:/other/c.mp3")).unwrap();
        let n = db.remove_tracks_under("D:\\Music").unwrap();
        assert_eq!(n, 2);
        assert_eq!(db.track_count().unwrap(), 1);
    }

    #[test]
    fn remove_track_cleans_playlists() {
        let db = tmp_db("plclean");
        db.upsert_track(&sample_track("d:/m/a.mp3")).unwrap();
        db.upsert_track(&sample_track("d:/m/b.mp3")).unwrap();
        let pl = Playlist {
            id: "p1".into(),
            name: "fav".into(),
            track_ids: vec!["d:/m/a.mp3".into(), "d:/m/b.mp3".into()],
            created: 1,
            is_smart: false,
            rule: None,
            description: String::new(),
            tags: Vec::new(),
            pinned_track_ids: Vec::new(),
            excluded_track_ids: Vec::new(),
            cover_path: None,
            cover_track_id: None,
        };
        db.upsert_playlist(&pl).unwrap();
        db.remove_track("d:/m/a.mp3").unwrap();
        let pls = db.playlists().unwrap();
        assert_eq!(pls.len(), 1);
        assert_eq!(pls[0].track_ids, vec!["d:/m/b.mp3".to_string()]);
    }

    #[test]
    fn batch_remove_deduplicates_and_cleans_all_references() {
        let db = tmp_db("batch-remove");
        let audio = std::env::temp_dir().join("sonora-batch-retained.wav");
        std::fs::write(&audio, b"retained audio").unwrap();
        for id in ["a", "b", "c"] {
            let mut t = sample_track(id);
            t.path = audio.to_string_lossy().into_owned();
            db.upsert_track(&t).unwrap();
            db.upsert_stats(
                id,
                &TrackStats {
                    favorite: true,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        for smart in [false, true] {
            db.upsert_playlist(&Playlist {
                id: format!("p-{smart}"),
                name: "test".into(),
                track_ids: vec!["a".into(), "b".into(), "c".into(), "a".into()],
                created: 1,
                is_smart: smart,
                rule: None,
                ..Default::default()
            })
            .unwrap();
        }
        assert_eq!(
            db.remove_tracks(&["a".into(), "b".into(), "a".into(), "missing".into()])
                .unwrap(),
            2
        );
        assert_eq!(
            db.all_tracks()
                .unwrap()
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            vec!["c"]
        );
        assert!(!db.all_stats().unwrap().contains_key("a"));
        assert!(db.all_stats().unwrap().contains_key("c"));
        assert!(db
            .playlists()
            .unwrap()
            .iter()
            .all(|p| p.track_ids == vec!["c".to_string()]));
        assert_eq!(std::fs::read(&audio).unwrap(), b"retained audio");
        assert_eq!(db.remove_tracks(&[]).unwrap(), 0);
        std::fs::remove_file(audio).unwrap();
    }

    #[test]
    fn live_smart_members_follow_import_stats_and_persist_manual_choices() {
        let path =
            std::env::temp_dir().join(format!("sonora-smart-{}.redb", crate::util::new_id()));
        let db = Db::open(&path).unwrap();
        let mut a = sample_track("a");
        a.title = "A".into();
        let mut b = sample_track("b");
        b.title = "B".into();
        db.upsert_track(&a).unwrap();
        db.upsert_track(&b).unwrap();
        let old = serde_json::json!({"id":"smart","name":"Smart","created":1,"is_smart":true,
            "track_ids":[],"rule":{"field":"rating","op":"gte","value":"4","limit":1,"sort_by":"title","order":"asc"}});
        db.upsert_playlist(&serde_json::from_value(old).unwrap())
            .unwrap();
        assert!(db
            .resolved_playlist("smart")
            .unwrap()
            .unwrap()
            .track_ids
            .is_empty());
        db.update_stats("a", |s| s.rating = 5).unwrap();
        assert_eq!(
            db.resolved_playlist("smart").unwrap().unwrap().track_ids,
            ["a"]
        );
        let added = db
            .edit_playlist_members("smart", &["b".into(), "b".into(), "missing".into()], true)
            .unwrap();
        assert_eq!(added.track_ids, ["a", "b"]); // manual additions may exceed rule limit
        assert_eq!(added.pinned_track_ids, ["b"]);
        db.edit_playlist_members("smart", &["a".into()], false)
            .unwrap();
        let mut c = sample_track("c");
        c.title = "C".into();
        db.upsert_track(&c).unwrap();
        db.update_stats("c", |s| s.rating = 5).unwrap();
        assert_eq!(
            db.resolved_playlist("smart").unwrap().unwrap().track_ids,
            ["c", "b"]
        );
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(
            db.resolved_playlist("smart").unwrap().unwrap().track_ids,
            ["c", "b"]
        );
        let readded = db
            .edit_playlist_members("smart", &["a".into()], true)
            .unwrap();
        assert!(readded.excluded_track_ids.is_empty());
        assert_eq!(readded.track_ids, ["a", "b"]);
        db.update_stats("a", |s| s.rating = 0).unwrap();
        assert_eq!(
            db.resolved_playlist("smart").unwrap().unwrap().track_ids,
            ["c", "b", "a"]
        );
    }

    #[test]
    fn smart_pins_and_exclusions_follow_identity_merge_and_removal() {
        let db = tmp_db("smart-identity");
        db.upsert_track(&sample_track("old")).unwrap();
        db.upsert_playlist(&Playlist {
            id: "p".into(),
            is_smart: true,
            pinned_track_ids: vec!["old".into()],
            excluded_track_ids: vec!["old".into()],
            ..Playlist::default()
        })
        .unwrap();
        db.merge_tracks(&sample_track("new"), &["old".into()])
            .unwrap();
        let pl = db.playlist("p").unwrap().unwrap();
        assert_eq!(pl.pinned_track_ids, ["new"]);
        assert_eq!(pl.excluded_track_ids, ["new"]);
        db.remove_track("new").unwrap();
        let pl = db.playlist("p").unwrap().unwrap();
        assert!(pl.pinned_track_ids.is_empty());
        assert!(pl.excluded_track_ids.is_empty());
    }

    #[test]
    fn playlist_crud() {
        let db = tmp_db("pl");
        let pl = Playlist {
            id: "p1".into(),
            name: "fav".into(),
            track_ids: vec!["a".into()],
            created: 10,
            is_smart: false,
            rule: None,
            description: String::new(),
            tags: Vec::new(),
            pinned_track_ids: Vec::new(),
            excluded_track_ids: Vec::new(),
            cover_path: None,
            cover_track_id: None,
        };
        db.upsert_playlist(&pl).unwrap();
        assert_eq!(db.playlists().unwrap().len(), 1);
        db.delete_playlist("p1").unwrap();
        assert!(db.playlists().unwrap().is_empty());
    }

    #[test]
    fn stats_and_settings() {
        let db = tmp_db("misc");
        let s = TrackStats {
            favorite: true,
            play_count: 3,
            skip_count: 1,
            rating: 5,
            last_played: 123,
        };
        db.upsert_stats("x", &s).unwrap();
        let got = db.stats("x").unwrap();
        assert_eq!(got.play_count, 3);
        assert_eq!(got.rating, 5);
        assert!(got.favorite);
        assert_eq!(db.all_stats().unwrap().len(), 1);
        assert_eq!(db.stats("missing").unwrap().play_count, 0);

        db.set_setting("theme", "dark").unwrap();
        assert_eq!(db.get_setting("theme").unwrap().unwrap(), "dark");
        db.set_setting("theme", "light").unwrap();
        assert_eq!(db.get_setting("theme").unwrap().unwrap(), "light");
        assert!(db.get_setting("nope").unwrap().is_none());
    }

    #[test]
    fn concurrent_stats_edits_preserve_favorite_and_play_count() {
        let db = std::sync::Arc::new(tmp_db("concurrent-stats"));
        let writer = db.clone();
        let plays = std::thread::spawn(move || {
            for _ in 0..40 {
                writer.update_stats("song", |s| s.play_count += 1).unwrap();
            }
        });
        for _ in 0..40 {
            db.update_stats("song", |s| {
                s.favorite = true;
                s.rating = 4;
            })
            .unwrap();
        }
        plays.join().unwrap();
        let stats = db.stats("song").unwrap();
        assert_eq!(stats.play_count, 40);
        assert!(stats.favorite);
        assert_eq!(stats.rating, 4);
    }
}

#[cfg(test)]
mod migration_recovery_tests {
    use super::*;
    #[test]
    fn actual_legacy_redb_upgrade_and_committed_outbox_recovery_are_repeatable() {
        let path =
            std::env::temp_dir().join(format!("sonora-upgrade-{}.redb", crate::util::new_id()));
        {
            let db = Database::create(&path).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let mut table = tx.open_table(STATS).unwrap();
                let value = serde_json::to_vec(&TrackStats {
                    favorite: true,
                    play_count: 17,
                    last_played: 9,
                    ..Default::default()
                })
                .unwrap();
                table.insert("song", value.as_slice()).unwrap();
            }
            tx.commit().unwrap();
        }
        {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.stats("song").unwrap().play_count, 17);
            let op = ReferenceOperation::Playback {
                id: "song".into(),
                event: "receipt".into(),
                at: 50,
            };
            db.set_setting("stats_op:receipt", &serde_json::to_string(&op).unwrap())
                .unwrap();
            // SQLite committed, but the redb acknowledgement was lost in a simulated crash.
            db.statistics
                .apply_reference("stats_op:receipt", &op)
                .unwrap();
        }
        for _ in 0..2 {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.stats("song").unwrap().play_count, 18);
            assert!(db.stats("song").unwrap().favorite);
            assert!(db.get_setting("stats_op:receipt").unwrap().is_none());
            assert_eq!(db.statistics.ranking(Some(0)).unwrap()[0].play_count, 1);
        }
    }
}
