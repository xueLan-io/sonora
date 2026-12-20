//! SQLite statistics, event history, MV index and recoverable reference operations.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::models::TrackStats;
mod video;
pub use video::VideoResume;

fn sql(error: rusqlite::Error) -> AppError {
    AppError::Db(format!("SQLite：{error}"))
}

pub struct Statistics {
    connection: Mutex<Connection>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum ReferenceOperation {
    Merge {
        keeper: String,
        aliases: Vec<String>,
    },
    Remove {
        ids: Vec<String>,
    },
    Playback {
        id: String,
        event: String,
        at: i64,
    },
}

#[derive(Serialize, Clone, Debug)]
pub struct RankingRow {
    pub id: String,
    pub play_count: u64,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VideoEntry {
    pub id: String,
    pub path: String,
    pub title: String,
    pub file_size: u64,
    pub modified_ms: u64,
    pub indexed_at: i64,
}

#[derive(Serialize, Clone, Debug)]
pub struct VideoStatus {
    #[serde(flatten)]
    pub video: VideoEntry,
    pub available: bool,
    pub track_ids: Vec<String>,
}

impl Statistics {
    pub fn relocate_release_paths(&self, mappings: &[(String, String)]) -> AppResult<usize> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(sql)?;
        let rows: Vec<(String, String)> = {
            let mut query = tx.prepare("SELECT id,path FROM videos").map_err(sql)?;
            let values = query
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(sql)?;
            values.collect::<Result<_, _>>().map_err(sql)?
        };
        let mut count = 0;
        for (id, path) in rows {
            let mut value = serde_json::Value::String(path);
            if super::release_paths::relocate(&mut value, mappings) > 0 {
                tx.execute(
                    "UPDATE videos SET path=?1 WHERE id=?2",
                    params![value.as_str().unwrap(), id],
                )
                .map_err(sql)?;
                count += 1;
            }
        }
        for (select, update) in [
            ("SELECT rowid,external_subtitle FROM video_resume WHERE external_subtitle IS NOT NULL", "UPDATE video_resume SET external_subtitle=?1 WHERE rowid=?2"),
            ("SELECT rowid,path FROM video_subtitles", "UPDATE video_subtitles SET path=?1 WHERE rowid=?2"),
        ] {
            let rows: Vec<(i64,String)> = {
                let mut query=tx.prepare(select).map_err(sql)?;
                let values=query.query_map([],|r|Ok((r.get(0)?,r.get(1)?))).map_err(sql)?;
                values.collect::<Result<_,_>>().map_err(sql)?
            };
            for (id,path) in rows {
                let mut value=serde_json::Value::String(path);
                if super::release_paths::relocate(&mut value,mappings)>0 {
                    tx.execute(update,params![value.as_str().unwrap(),id]).map_err(sql)?;
                    count+=1;
                }
            }
        }
        tx.commit().map_err(sql)?;
        Ok(count)
    }
    pub fn open(path: &Path) -> AppResult<Self> {
        let connection = Connection::open(path).map_err(sql)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(sql)?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY, applied_at INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS track_stats (id TEXT PRIMARY KEY, favorite INTEGER NOT NULL DEFAULT 0,
              play_count INTEGER NOT NULL DEFAULT 0 CHECK(play_count>=0), skip_count INTEGER NOT NULL DEFAULT 0,
              rating INTEGER NOT NULL DEFAULT 0, last_played INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS play_events (event_id TEXT PRIMARY KEY, track_id TEXT NOT NULL, played_at INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS play_events_time ON play_events(played_at,track_id);
            CREATE TABLE IF NOT EXISTS reference_operations (id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS videos (id TEXT PRIMARY KEY, path TEXT NOT NULL, title TEXT NOT NULL,
              file_size INTEGER NOT NULL, modified_ms INTEGER NOT NULL, indexed_at INTEGER NOT NULL, invalidated INTEGER NOT NULL DEFAULT 0);
            CREATE INDEX IF NOT EXISTS videos_path ON videos(path);
            CREATE TABLE IF NOT EXISTS mv_bindings (track_id TEXT PRIMARY KEY, video_id TEXT NOT NULL REFERENCES videos(id) ON DELETE CASCADE);
            PRAGMA user_version=1;").map_err(sql)?;
        let result = Self {
            connection: Mutex::new(connection),
        };
        result.init_video_playback()?;
        Ok(result)
    }

    /// 一致性快照：`VACUUM INTO` 会读当前连接（含 WAL）的完整状态写出一个新库。
    /// 目标必须不存在；调用方给临时路径。持锁执行，避免并发写把快照撕开。
    pub fn snapshot_to(&self, target: &Path) -> AppResult<()> {
        if target.exists() {
            return Err(AppError::Io("统计库快照目标已存在".into()));
        }
        let connection = self.lock()?;
        connection
            .execute("VACUUM INTO ?1", [target.to_string_lossy().as_ref()])
            .map_err(sql)?;
        Ok(())
    }

    fn lock(&self) -> AppResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|e| AppError::Db(e.to_string()))
    }

    pub fn migrate(&self, old: &HashMap<String, TrackStats>) -> AppResult<()> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(sql)?;
        let done: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name='redb-stats-v1')",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if !done {
            for (id, stats) in old {
                write(&tx, id, stats)?;
            }
            tx.execute(
                "INSERT INTO schema_migrations VALUES ('redb-stats-v1',?1)",
                [crate::util::now_unix()],
            )
            .map_err(sql)?;
        }
        tx.commit().map_err(sql)
    }

    pub fn stats(&self, id: &str) -> AppResult<TrackStats> {
        let connection = self.lock()?;
        read(&connection, id)
    }

    pub fn update(&self, id: &str, update: impl FnOnce(&mut TrackStats)) -> AppResult<TrackStats> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(sql)?;
        let mut stats = read(&tx, id)?;
        update(&mut stats);
        write(&tx, id, &stats)?;
        tx.commit().map_err(sql)?;
        Ok(stats)
    }

    pub fn all(&self) -> AppResult<HashMap<String, TrackStats>> {
        let connection = self.lock()?;
        let mut query = connection
            .prepare("SELECT id,favorite,play_count,skip_count,rating,last_played FROM track_stats")
            .map_err(sql)?;
        let rows = query
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    TrackStats {
                        favorite: r.get(1)?,
                        play_count: r.get(2)?,
                        skip_count: r.get(3)?,
                        rating: r.get(4)?,
                        last_played: r.get(5)?,
                    },
                ))
            })
            .map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    /// Event identity makes retries safe; increment and history commit together.
    pub fn record_play(&self, id: &str, event: &str, at: i64) -> AppResult<()> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(sql)?;
        record(&tx, id, event, at)?;
        tx.commit().map_err(sql)
    }

    pub fn ranking(&self, since: Option<i64>) -> AppResult<Vec<RankingRow>> {
        let connection = self.lock()?;
        let (query, cutoff) = match since {
            Some(at) => ("SELECT track_id,COUNT(*),MAX(played_at) FROM play_events WHERE played_at>=?1 GROUP BY track_id ORDER BY COUNT(*) DESC,MAX(played_at) DESC,track_id COLLATE BINARY ASC", at),
            None => ("SELECT id,play_count,updated_at FROM track_stats WHERE play_count>0 AND ?1=0 ORDER BY play_count DESC,updated_at DESC,id COLLATE BINARY ASC",0),
        };
        let mut statement = connection.prepare(query).map_err(sql)?;
        let rows = statement
            .query_map([cutoff], |r| {
                Ok(RankingRow {
                    id: r.get(0)?,
                    play_count: r.get(1)?,
                    updated_at: r.get(2)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    pub fn history_since(&self) -> AppResult<i64> {
        self.lock()?
            .query_row(
                "SELECT applied_at FROM schema_migrations WHERE name='redb-stats-v1'",
                [],
                |r| r.get(0),
            )
            .map_err(sql)
    }

    /// Replayed from a redb outbox after a crash, without double-merging counts.
    pub fn apply_reference(
        &self,
        operation_id: &str,
        operation: &ReferenceOperation,
    ) -> AppResult<()> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(sql)?;
        if tx
            .execute(
                "INSERT OR IGNORE INTO reference_operations VALUES (?1)",
                [operation_id],
            )
            .map_err(sql)?
            == 0
        {
            return Ok(());
        }
        match operation {
            ReferenceOperation::Playback { id, event, at } => record(&tx, id, event, *at)?,
            ReferenceOperation::Merge { keeper, aliases } => {
                let mut combined = read(&tx, keeper)?;
                for alias in aliases.iter().filter(|id| *id != keeper) {
                    let old = read(&tx, alias)?;
                    combined.favorite |= old.favorite;
                    combined.play_count = combined
                        .play_count
                        .saturating_add(old.play_count)
                        .min(i64::MAX as u64);
                    combined.skip_count = combined
                        .skip_count
                        .saturating_add(old.skip_count)
                        .min(i64::MAX as u64);
                    combined.rating = combined.rating.max(old.rating);
                    combined.last_played = combined.last_played.max(old.last_played);
                    tx.execute(
                        "UPDATE play_events SET track_id=?1 WHERE track_id=?2",
                        params![keeper, alias],
                    )
                    .map_err(sql)?;
                    tx.execute("INSERT OR IGNORE INTO mv_bindings SELECT ?1,video_id FROM mv_bindings WHERE track_id=?2",params![keeper,alias]).map_err(sql)?;
                    tx.execute("DELETE FROM mv_bindings WHERE track_id=?1", [alias])
                        .map_err(sql)?;
                    tx.execute("DELETE FROM track_stats WHERE id=?1", [alias])
                        .map_err(sql)?;
                }
                write(&tx, keeper, &combined)?;
            }
            ReferenceOperation::Remove { ids } => {
                for id in ids {
                    tx.execute("DELETE FROM track_stats WHERE id=?1", [id])
                        .map_err(sql)?;
                    tx.execute("DELETE FROM play_events WHERE track_id=?1", [id])
                        .map_err(sql)?;
                    tx.execute("DELETE FROM mv_bindings WHERE track_id=?1", [id])
                        .map_err(sql)?;
                }
            }
        }
        tx.commit().map_err(sql)
    }

    pub fn index_videos(&self, videos: &[VideoEntry]) -> AppResult<()> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(sql)?;
        for video in videos {
            // Content IDs preserve bindings after a moved file is scanned again.
            tx.execute(
                "UPDATE videos SET invalidated=1 WHERE path=?1 AND id<>?2",
                params![video.path, video.id],
            )
            .map_err(sql)?;
            tx.execute("INSERT INTO videos VALUES (?1,?2,?3,?4,?5,?6,0) ON CONFLICT(id) DO UPDATE SET path=excluded.path,title=excluded.title,file_size=excluded.file_size,modified_ms=excluded.modified_ms,indexed_at=excluded.indexed_at,invalidated=0",params![video.id,video.path,video.title,video.file_size,video.modified_ms,video.indexed_at]).map_err(sql)?;
        }
        tx.commit().map_err(sql)
    }

    pub fn videos(&self) -> AppResult<Vec<VideoStatus>> {
        let connection = self.lock()?;
        let mut statement=connection.prepare("SELECT id,path,title,file_size,modified_ms,indexed_at,invalidated FROM videos ORDER BY title COLLATE NOCASE,id").map_err(sql)?;
        let videos = statement
            .query_map([], |r| {
                Ok((
                    VideoEntry {
                        id: r.get(0)?,
                        path: r.get(1)?,
                        title: r.get(2)?,
                        file_size: r.get(3)?,
                        modified_ms: r.get(4)?,
                        indexed_at: r.get(5)?,
                    },
                    r.get::<_, bool>(6)?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let mut result = Vec::new();
        for (video, invalidated) in videos {
            let mut statement = connection
                .prepare("SELECT track_id FROM mv_bindings WHERE video_id=?1 ORDER BY track_id")
                .map_err(sql)?;
            let track_ids = statement
                .query_map([&video.id], |r| r.get(0))
                .map_err(sql)?
                .collect::<Result<_, _>>()
                .map_err(sql)?;
            result.push(VideoStatus {
                available: !invalidated && video_available(&video),
                video,
                track_ids,
            });
        }
        Ok(result)
    }

    pub fn bind(&self, track: &str, video: Option<&str>) -> AppResult<()> {
        let connection = self.lock()?;
        if let Some(video) = video {
            let entry:Option<VideoEntry>=connection.query_row("SELECT id,path,title,file_size,modified_ms,indexed_at FROM videos WHERE id=?1 AND invalidated=0",[video],|r|Ok(VideoEntry{id:r.get(0)?,path:r.get(1)?,title:r.get(2)?,file_size:r.get(3)?,modified_ms:r.get(4)?,indexed_at:r.get(5)?})).optional().map_err(sql)?;
            if !entry.is_some_and(|entry| video_available(&entry)) {
                return Err(AppError::NotFound(
                    "MV 文件已失效或已改变，请重新扫描或选择其他视频".into(),
                ));
            }
            connection.execute("INSERT INTO mv_bindings VALUES (?1,?2) ON CONFLICT(track_id) DO UPDATE SET video_id=excluded.video_id",params![track,video]).map_err(sql)?;
        } else {
            connection
                .execute("DELETE FROM mv_bindings WHERE track_id=?1", [track])
                .map_err(sql)?;
        }
        Ok(())
    }

    pub fn forget_video(&self, id: &str) -> AppResult<()> {
        self.lock()?
            .execute("DELETE FROM videos WHERE id=?1", [id])
            .map_err(sql)?;
        Ok(())
    }
}
fn video_available(video: &VideoEntry) -> bool {
    std::fs::metadata(&video.path).is_ok_and(|m| {
        m.is_file()
            && m.len() == video.file_size
            && m.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|t| t.as_millis() as u64 == video.modified_ms)
    })
}

fn read(connection: &Connection, id: &str) -> AppResult<TrackStats> {
    connection
        .query_row(
            "SELECT favorite,play_count,skip_count,rating,last_played FROM track_stats WHERE id=?1",
            [id],
            |r| {
                Ok(TrackStats {
                    favorite: r.get(0)?,
                    play_count: r.get(1)?,
                    skip_count: r.get(2)?,
                    rating: r.get(3)?,
                    last_played: r.get(4)?,
                })
            },
        )
        .optional()
        .map(|v| v.unwrap_or_default())
        .map_err(sql)
}
fn write(tx: &Transaction<'_>, id: &str, stats: &TrackStats) -> AppResult<()> {
    tx.execute("INSERT INTO track_stats VALUES (?1,?2,?3,?4,?5,?6,?6) ON CONFLICT(id) DO UPDATE SET favorite=excluded.favorite,play_count=excluded.play_count,skip_count=excluded.skip_count,rating=excluded.rating,last_played=excluded.last_played,updated_at=excluded.updated_at",params![id,stats.favorite,stats.play_count.min(i64::MAX as u64),stats.skip_count.min(i64::MAX as u64),stats.rating,stats.last_played]).map_err(sql)?;
    Ok(())
}
fn record(tx: &Transaction<'_>, id: &str, event: &str, at: i64) -> AppResult<()> {
    if tx
        .execute(
            "INSERT OR IGNORE INTO play_events VALUES (?1,?2,?3)",
            params![event, id, at],
        )
        .map_err(sql)?
        > 0
    {
        tx.execute("INSERT INTO track_stats(id,play_count,last_played,updated_at) VALUES (?1,1,?2,?2) ON CONFLICT(id) DO UPDATE SET play_count=MIN(play_count+1,9223372036854775807),last_played=MAX(last_played,excluded.last_played),updated_at=MAX(updated_at,excluded.updated_at)",params![id,at]).map_err(sql)?;
    }
    Ok(())
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    #[test]
    fn failed_increment_rolls_back_the_event_and_can_retry() {
        let db = Statistics::open(&std::env::temp_dir().join(format!(
            "sonora-sql-failure-{}.sqlite",
            crate::util::new_id()
        )))
        .unwrap();
        db.lock().unwrap().execute_batch("CREATE TRIGGER fail_stats BEFORE INSERT ON track_stats BEGIN SELECT RAISE(ABORT,'disk failure fixture'); END;").unwrap();
        assert!(db.record_play("song", "same-event", 100).is_err());
        assert!(db.ranking(Some(0)).unwrap().is_empty());
        db.lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_stats;")
            .unwrap();
        db.record_play("song", "same-event", 100).unwrap();
        db.record_play("song", "same-event", 100).unwrap();
        assert_eq!(db.stats("song").unwrap().play_count, 1);
    }
}
