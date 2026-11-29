//! Queue mutations run on the audio engine thread, never on its published snapshot.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    #[serde(default)]
    pub current: Option<crate::models::Track>,
    pub queue: Vec<String>,
    pub keys: Vec<String>,
    pub index: usize,
    pub position_ms: u64,
    pub mode: String,
    pub history: Vec<String>,
    pub last_volume: f64,
}
impl Session {
    pub fn validate(&self) -> Result<(), String> {
        let keys: HashSet<_> = self.keys.iter().collect();
        if self.version != 1
            || self.queue.len() > 100_000
            || self.history.len() > 2048
            || self
                .current
                .as_ref()
                .is_some_and(|track| self.queue.get(self.index) != Some(&track.id))
            || self.queue.len() != self.keys.len()
            || keys.len() != self.keys.len()
            || self.keys.iter().any(String::is_empty)
            || (!self.queue.is_empty() && self.index >= self.queue.len())
            || !["sequential", "shuffle", "repeat-one", "repeat-list"].contains(&self.mode.as_str())
            || !self.last_volume.is_finite()
            || !(0.0..=1.0).contains(&self.last_volume)
        {
            return Err("上次播放记录无效，原记录已保留".into());
        }
        Ok(())
    }
}

struct Deleted {
    id: String,
    key: String,
    before: Option<String>,
    after: Option<String>,
}
#[derive(Default)]
pub struct Book {
    pub keys: Vec<String>,
    pub history: Vec<String>,
    undo: Option<(Instant, Vec<Deleted>)>,
}
impl Book {
    pub fn reset(&mut self, queue: &[String]) {
        self.keys = queue.iter().map(|_| crate::util::new_id()).collect();
        self.history.clear();
        self.undo = None;
    }
    pub fn sync(&mut self, queue: &[String]) {
        if self.keys.len() != queue.len() {
            self.reset(queue);
        }
    }
    pub fn remaining_undo(&self) -> u64 {
        self.undo
            .as_ref()
            .map(|(at, _)| 10u64.saturating_sub(at.elapsed().as_secs()))
            .unwrap_or(0)
    }
    pub fn remember(&mut self, index: usize) {
        if let Some(key) = self.keys.get(index) {
            self.history.push(key.clone());
            if self.history.len() > 2048 {
                self.history.remove(0);
            }
        }
    }
    pub fn previous(&mut self, current: usize) -> Option<usize> {
        while let Some(key) = self.history.pop() {
            if let Some(index) = self.keys.iter().position(|k| *k == key) {
                if index != current {
                    return Some(index);
                }
            }
        }
        None
    }
    pub fn append(
        &mut self,
        queue: &mut Vec<String>,
        current: usize,
        ids: Vec<String>,
        next: bool,
    ) {
        self.sync(queue);
        let at = if next && !queue.is_empty() {
            (current + 1).min(queue.len())
        } else {
            queue.len()
        };
        let keys = ids
            .iter()
            .map(|_| crate::util::new_id())
            .collect::<Vec<_>>();
        queue.splice(at..at, ids);
        self.keys.splice(at..at, keys);
    }
    pub fn shuffle(&mut self, queue: &mut [String], from: usize) {
        let mut seed = crate::util::new_id()
            .bytes()
            .fold(1u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64));
        for i in ((from + 1)..queue.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let j = from + seed as usize % (i - from + 1);
            queue.swap(i, j);
            self.keys.swap(i, j);
        }
    }
    pub fn remove(
        &mut self,
        queue: &mut Vec<String>,
        index: &mut usize,
        keys: &[String],
        protect: bool,
    ) -> Result<(), String> {
        self.sync(queue);
        let chosen: HashSet<_> = keys.iter().collect();
        if keys.iter().any(|k| !self.keys.contains(k)) {
            return Err("队列已变化，请重新选择".into());
        }
        if protect && self.keys.get(*index).is_some_and(|k| chosen.contains(k)) {
            return Err("正在播放的条目不能移除".into());
        }
        let current = self.keys.get(*index).cloned();
        let deleted = self
            .keys
            .iter()
            .enumerate()
            .filter(|(_, k)| chosen.contains(k))
            .map(|(i, k)| Deleted {
                id: queue[i].clone(),
                key: k.clone(),
                before: i.checked_sub(1).map(|n| self.keys[n].clone()),
                after: self.keys[i + 1..]
                    .iter()
                    .find(|k| !chosen.contains(k))
                    .cloned(),
            })
            .collect::<Vec<_>>();
        for i in (0..queue.len()).rev() {
            if chosen.contains(&self.keys[i]) {
                queue.remove(i);
                self.keys.remove(i);
            }
        }
        *index = current
            .and_then(|k| self.keys.iter().position(|x| *x == k))
            .unwrap_or(0);
        if !deleted.is_empty() {
            self.undo = Some((Instant::now(), deleted));
        }
        Ok(())
    }
    pub fn restore(&mut self, queue: &mut Vec<String>, index: &mut usize) -> Result<(), String> {
        let Some((at, deleted)) = self.undo.take() else {
            return Err("没有可撤销的移除".into());
        };
        if at.elapsed() >= Duration::from_secs(10) {
            return Err("撤销时间已过".into());
        }
        let current = self.keys.get(*index).cloned();
        for row in deleted {
            let at = row
                .after
                .as_ref()
                .and_then(|k| self.keys.iter().position(|x| x == k))
                .or_else(|| {
                    row.before
                        .as_ref()
                        .and_then(|k| self.keys.iter().position(|x| x == k).map(|n| n + 1))
                })
                .unwrap_or(queue.len());
            queue.insert(at, row.id);
            self.keys.insert(at, row.key);
        }
        *index = current
            .and_then(|k| self.keys.iter().position(|x| *x == k))
            .unwrap_or(0);
        Ok(())
    }
    pub fn move_before(
        &mut self,
        queue: &mut Vec<String>,
        current: &mut usize,
        keys: &[String],
        before: Option<&str>,
    ) -> Result<(), String> {
        self.sync(queue);
        let chosen: HashSet<_> = keys.iter().collect();
        if keys.is_empty() {
            return Ok(());
        }
        if keys.iter().any(|k| {
            self.keys
                .iter()
                .position(|x| x == k)
                .is_none_or(|i| i <= *current)
        }) {
            return Err("只能编排当前曲目之后的待播条目".into());
        }
        if let Some(key) = before {
            if self
                .keys
                .iter()
                .position(|k| k == key)
                .is_none_or(|i| i <= *current)
            {
                return Err("目标已变化，请重新编排".into());
            }
            if chosen.iter().any(|k| k.as_str() == key) {
                return Ok(());
            }
        }
        let moved = self
            .keys
            .iter()
            .zip(queue.iter())
            .filter(|(k, _)| chosen.contains(k))
            .map(|(k, id)| (k.clone(), id.clone()))
            .collect::<Vec<_>>();
        for i in (0..queue.len()).rev() {
            if chosen.contains(&self.keys[i]) {
                queue.remove(i);
                self.keys.remove(i);
            }
        }
        let at = before
            .and_then(|key| self.keys.iter().position(|k| k == key))
            .unwrap_or(queue.len());
        for (n, (key, id)) in moved.into_iter().enumerate() {
            queue.insert(at + n, id);
            self.keys.insert(at + n, key);
        }
        Ok(())
    }
}

pub fn insert(queue: &mut Vec<String>, current: usize, ids: Vec<String>, next: bool) {
    let at = if next && !queue.is_empty() {
        (current + 1).min(queue.len())
    } else {
        queue.len()
    };
    queue.splice(at..at, ids);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }
    #[test]
    fn next_preserves_current_and_insertion_order() {
        let mut q = ids(&["a", "b", "c"]);
        insert(&mut q, 1, ids(&["x", "y"]), true);
        assert_eq!(q, ids(&["a", "b", "x", "y", "c"]));
    }
    #[test]
    fn append_does_not_replace_existing_queue() {
        let mut q = ids(&["a", "b"]);
        insert(&mut q, 0, ids(&["c"]), false);
        assert_eq!(q, ids(&["a", "b", "c"]));
    }
    #[test]
    fn next_into_empty_queue_is_valid() {
        let mut q = Vec::new();
        insert(&mut q, 0, ids(&["a"]), true);
        assert_eq!(q, ids(&["a"]));
    }
}
