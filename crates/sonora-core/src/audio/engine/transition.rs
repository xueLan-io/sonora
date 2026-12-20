//! Bounded outgoing/incoming mixing and the audible track handoff.
use super::*;
use std::path::PathBuf;
use crate::audio::pipeline::TrackPipeline;
use std::sync::atomic::Ordering;

impl Engine {
    pub(super) fn fill_ring(&mut self) {
        // Once the outgoing tail is queued, let that tail drain. Feeding the
        // incoming decoder alone here prevents the ring ever becoming empty,
        // so audio advances while every published field still names the old song.
        if self.pipeline.as_ref().is_none_or(TrackPipeline::is_drained) {
            self.shared.audio_expected.store(false, Ordering::Release);
            return;
        }
        let free_frames = self.producer.slots() / self.out_channels();
        if free_frames < 1024 {
            return;
        }
        let mut want = free_frames.min(FILL_CHUNK);

        // 启动交叉淡入
        if self.crossfade_ms > 0
            && self.incoming.is_none()
            && self.pipeline.is_some()
            && !self.stop_here()
            && self.ab_loop.is_none()
            && self.experience.pending_a.is_none()
            && self.mode != "repeat-one"
        {
            if let Some(next_idx) = self.peek_next_index() {
                if next_idx != self.queue_index || self.mode == "repeat-one" {
                    // Decode may run four seconds ahead of the speaker. Schedule
                    // the overlap against the produced frames, never the output
                    // cursor; split the chunk that reaches the overlap boundary.
                    let remaining = self
                        .ms_to_frames(self.duration_ms)
                        .saturating_sub(self.frames_played);
                    let fade_frames = self.ms_to_frames(self.crossfade_ms as u64).max(1);
                    if remaining > fade_frames {
                        want = want.min((remaining - fade_frames) as usize);
                    } else if remaining > 0 {
                        if let Some(track) = self.track_by_id(&self.queue[next_idx]) {
                            if let Ok(mut p) = TrackPipeline::open(
                                &PathBuf::from(&track.path),
                                self.out_rate,
                                self.out_channels(),
                                self.speed,
                            ) {
                                // 交叉淡入的下一首同样要过卷积校正
                                let coefficients = self.fir_for_session();
                                if let Err(error) = p.set_fir(coefficients) {
                                    self.notice = Some(format!("卷积校正未生效：{error}"));
                                }
                                self.fade_total = remaining.min(fade_frames);
                                self.fade_done = 0;
                                self.experience.incoming_key =
                                    self.experience.book.keys.get(next_idx).cloned();
                                self.experience.incoming_frames = 0;
                                self.incoming = Some((track, p));
                                self.incoming_counted = false;
                            }
                        }
                    }
                }
            }
        }

        let channels = self.out_channels();
        let mut buf: Vec<f32> = Vec::with_capacity(want * channels);
        let Some(pipeline) = self.pipeline.as_mut() else {
            return;
        };
        self.shared.audio_expected.store(true, Ordering::Release);
        if let Err(e) = pipeline.pull(&mut buf, want) {
            self.shared.audio_expected.store(false, Ordering::Release);
            self.notice = Some(e);
            self.pipeline = None;
            self.advance(true);
            self.state_dirty = true;
            return;
        }
        // An empty outgoing pull is EOF, not permission to start producing the
        // rest of the incoming song under the outgoing song's identity.
        if buf.is_empty() {
            self.shared.audio_expected.store(false, Ordering::Release);
            return;
        }

        let mut incoming_audible = false;
        // 交叉淡入混音
        if let Some((_, inc)) = self.incoming.as_mut() {
            let mut buf2: Vec<f32> = Vec::with_capacity(buf.len());
            if let Err(error) = inc.pull(&mut buf2, buf.len() / channels) {
                self.notice = Some(error);
                self.state_dirty = true;
            }
            self.experience.incoming_frames += (buf2.len() / channels) as u64;
            let n = buf.len().min(buf2.len());
            for i in 0..n {
                let frame = (i / channels) as u64;
                let p = ((self.fade_done + frame) as f32 / self.fade_total as f32).clamp(0.0, 1.0);
                buf[i] = buf[i] * (1.0 - p) + buf2[i] * p;
            }
            incoming_audible = n > channels || (n > 0 && self.fade_done > 0);
            self.fade_done += (n / channels) as u64;
        }

        // 写入环形缓冲
        let mut pushed = 0usize;
        for s in &buf {
            if self.producer.push(*s).is_err() {
                break;
            }
            pushed += 1;
        }
        self.frames_played += (pushed / channels) as u64;
        self.shared.audio_expected.store(
            self.pipeline.as_ref().is_some_and(|p| !p.is_drained()),
            Ordering::Release,
        );
        if pushed > 0 {
            if self.current_needs_count {
                if let Some(id) = self.current.as_ref().map(|t| t.id.clone()) {
                    self.record_play(&id);
                }
                self.current_needs_count = false;
            }
            if !self.incoming_counted && incoming_audible {
                if let Some(id) = self.incoming.as_ref().map(|(t, _)| t.id.clone()) {
                    self.record_play(&id);
                    self.incoming_counted = true;
                }
            }
        }
    }

    pub(super) fn check_track_end(&mut self) {
        let Some(pipeline) = self.pipeline.as_ref() else {
            return;
        };
        if !pipeline.is_drained() {
            return;
        }
        // 等环形缓冲播放完再切换，保证无缝
        if self.producer.slots() < self.producer.buffer().capacity() - 4 {
            return;
        }
        // 交叉淡入完成：提升 incoming
        if let Some((track, p)) = self.incoming.take() {
            self.experience.book.remember(self.queue_index);
            if let Some(idx) = self
                .experience
                .incoming_key
                .as_ref()
                .and_then(|key| self.experience.book.keys.iter().position(|k| k == key))
            {
                self.queue_index = idx;
            }
            self.current = Some(track.clone());
            self.duration_ms = track.duration_ms;
            self.pipeline = Some(p);
            self.frames_played = self.experience.incoming_frames;
            self.request_reset(self.frames_played);
            self.experience.incoming_key = None;
            self.experience.incoming_frames = 0;
            self.fade_done = 0;
            self.fade_total = 0;
            self.current_needs_count = !self.incoming_counted;
            self.incoming_counted = false;
            self.state_dirty = true;
            return;
        }
        self.advance(true);
    }
}
