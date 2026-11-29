//! Private resume records are deliberately separate from indexed/public video history.
use super::*;

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
pub struct VideoResume {
    pub id: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub completed: bool,
    pub audio_track: Option<i64>,
    pub subtitle_track: Option<i64>,
    pub external_subtitle: Option<String>,
    pub last_played: i64,
}

impl Statistics {
    pub(super) fn init_video_playback(&self) -> AppResult<()> {
        self.lock()?
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS video_resume (
                id TEXT PRIMARY KEY, position_ms INTEGER NOT NULL DEFAULT 0,
                duration_ms INTEGER NOT NULL DEFAULT 0, completed INTEGER NOT NULL DEFAULT 0,
                audio_track INTEGER, subtitle_track INTEGER, external_subtitle TEXT,
                last_played INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS video_subtitles (
                video_id TEXT NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
                track_id TEXT NOT NULL, path TEXT NOT NULL,
                PRIMARY KEY(video_id,track_id));",
            )
            .map_err(sql)
    }

    pub fn video_resume(&self, id: &str) -> AppResult<VideoResume> {
        Ok(self.lock()?.query_row(
            "SELECT id,position_ms,duration_ms,completed,audio_track,subtitle_track,external_subtitle,last_played
             FROM video_resume WHERE id=?1", [id], |r| Ok(VideoResume {
                id:r.get(0)?, position_ms:r.get(1)?, duration_ms:r.get(2)?, completed:r.get(3)?,
                audio_track:r.get(4)?, subtitle_track:r.get(5)?, external_subtitle:r.get(6)?, last_played:r.get(7)?
            })
        ).optional().map_err(sql)?.unwrap_or_else(||VideoResume {id:id.into(),..Default::default()}))
    }

    pub fn save_video_resume(&self, value: &VideoResume, mark_played: bool) -> AppResult<()> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(sql)?;
        // A temporary open must never create a visible history row, even if it is later indexed.
        let indexed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM videos WHERE id=?1 AND invalidated=0)",
                [&value.id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        let at = if indexed && mark_played {
            crate::util::now_unix()
        } else {
            0
        };
        tx.execute("INSERT INTO video_resume (id,position_ms,duration_ms,completed,audio_track,subtitle_track,external_subtitle,last_played,updated_at)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(id) DO UPDATE SET
            position_ms=excluded.position_ms,duration_ms=excluded.duration_ms,completed=excluded.completed,
            audio_track=excluded.audio_track,subtitle_track=excluded.subtitle_track,external_subtitle=excluded.external_subtitle,
            last_played=MAX(video_resume.last_played,excluded.last_played),updated_at=excluded.updated_at",
            params![value.id,value.position_ms,value.duration_ms,value.completed,value.audio_track,value.subtitle_track,value.external_subtitle,at,crate::util::now_unix()]).map_err(sql)?;
        tx.commit().map_err(sql)
    }

    pub fn video_history(&self) -> AppResult<Vec<VideoResume>> {
        let connection = self.lock()?;
        let mut query=connection.prepare("SELECT r.id,r.position_ms,r.duration_ms,r.completed,r.audio_track,r.subtitle_track,r.external_subtitle,r.last_played
            FROM video_resume r JOIN videos v ON v.id=r.id WHERE r.last_played>0 AND v.invalidated=0 ORDER BY r.last_played DESC").map_err(sql)?;
        let rows = query
            .query_map([], |r| {
                Ok(VideoResume {
                    id: r.get(0)?,
                    position_ms: r.get(1)?,
                    duration_ms: r.get(2)?,
                    completed: r.get(3)?,
                    audio_track: r.get(4)?,
                    subtitle_track: r.get(5)?,
                    external_subtitle: r.get(6)?,
                    last_played: r.get(7)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sql)
    }

    pub fn video_subtitle(&self, video: &str, track: &str) -> AppResult<Option<String>> {
        self.lock()?
            .query_row(
                "SELECT path FROM video_subtitles WHERE video_id=?1 AND track_id=?2",
                params![video, track],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)
    }

    pub fn bind_video_subtitle(
        &self,
        video: &str,
        track: &str,
        path: Option<&str>,
    ) -> AppResult<()> {
        let connection = self.lock()?;
        let bound: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM mv_bindings WHERE video_id=?1 AND track_id=?2)",
                params![video, track],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if !bound {
            return Err(AppError::Invalid("请先绑定歌曲与该 MV".into()));
        }
        if let Some(path) = path {
            connection.execute("INSERT INTO video_subtitles VALUES (?1,?2,?3) ON CONFLICT(video_id,track_id) DO UPDATE SET path=excluded.path",params![video,track,path]).map_err(sql)?;
        } else {
            connection
                .execute(
                    "DELETE FROM video_subtitles WHERE video_id=?1 AND track_id=?2",
                    params![video, track],
                )
                .map_err(sql)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subtitle_paths_relocate_without_losing_private_resume_or_song_binding() {
        let stats = Statistics::open(std::path::Path::new(":memory:")).unwrap();
        stats
            .index_videos(&[VideoEntry {
                id: "mv".into(),
                title: "MV".into(),
                path: r"D:\old\movie.mkv".into(),
                file_size: 1,
                modified_ms: 1,
                indexed_at: 1,
            }])
            .unwrap();
        stats
            .lock()
            .unwrap()
            .execute("INSERT INTO mv_bindings VALUES ('song','mv')", [])
            .unwrap();
        stats
            .bind_video_subtitle("mv", "song", Some(r"D:\old\subtitle.ass"))
            .unwrap();
        stats
            .save_video_resume(
                &VideoResume {
                    id: "private".into(),
                    position_ms: 12345,
                    external_subtitle: Some(r"D:\old\private.srt".into()),
                    ..Default::default()
                },
                false,
            )
            .unwrap();
        let mappings = vec![(r"D:\old".into(), r"D:\new".into())];
        assert_eq!(stats.relocate_release_paths(&mappings).unwrap(), 3);
        assert_eq!(stats.relocate_release_paths(&mappings).unwrap(), 0);
        assert_eq!(
            stats.video_subtitle("mv", "song").unwrap().as_deref(),
            Some(r"D:\new\subtitle.ass")
        );
        let resume = stats.video_resume("private").unwrap();
        assert_eq!(resume.position_ms, 12345);
        assert_eq!(
            resume.external_subtitle.as_deref(),
            Some(r"D:\new\private.srt")
        );
        assert!(stats.video_history().unwrap().is_empty());
    }
    #[test]
    fn temporary_resume_survives_restart_without_becoming_history_and_promotes_by_identity() {
        let root = std::env::temp_dir().join(format!("video-resume-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("stats.sqlite");
        let record = VideoResume {
            id: "video:abc".into(),
            position_ms: 43000,
            duration_ms: 90000,
            audio_track: Some(2),
            external_subtitle: Some("sub.ass".into()),
            ..Default::default()
        };
        {
            let stats = Statistics::open(&db).unwrap();
            stats.save_video_resume(&record, true).unwrap();
            assert!(stats.video_history().unwrap().is_empty());
        }
        {
            let stats = Statistics::open(&db).unwrap();
            assert_eq!(stats.video_resume(&record.id).unwrap().position_ms, 43000);
            stats
                .index_videos(&[VideoEntry {
                    id: record.id.clone(),
                    title: "MV".into(),
                    path: "gone.mkv".into(),
                    file_size: 1,
                    modified_ms: 1,
                    indexed_at: 1,
                }])
                .unwrap();
            assert!(stats.video_history().unwrap().is_empty());
            stats.save_video_resume(&record, true).unwrap();
            assert_eq!(stats.video_history().unwrap().len(), 1);
            assert_eq!(
                stats.video_resume("video:different").unwrap().position_ms,
                0
            );
            stats.forget_video(&record.id).unwrap();
            assert!(stats.video_history().unwrap().is_empty());
            assert_eq!(stats.video_resume(&record.id).unwrap().position_ms, 43000);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
