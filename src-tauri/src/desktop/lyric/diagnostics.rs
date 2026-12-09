//! 隔离实例回归使用的歌词状态快照，仅在 debug 构建中启用。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::render::Renderer;

const INTERVAL: Duration = Duration::from_millis(100);

pub(super) struct StatusWriter {
    path: Option<PathBuf>,
    next: Instant,
}

impl StatusWriter {
    pub(super) fn new() -> Self {
        Self {
            path: std::env::var_os("AURALIS_LYRIC_STATUS_FILE").map(Into::into),
            next: Instant::now(),
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.path.as_ref().map(|_| self.next)
    }

    pub(super) fn write(&mut self, song: &Value, renderer: &Renderer) {
        let Some(path) = &self.path else {
            return;
        };
        let now = Instant::now();
        if now < self.next {
            return;
        }
        self.next = now + INTERVAL;
        let time = renderer.playback.current_time();
        let index = renderer
            .doc
            .lines
            .partition_point(|line| line.start_time <= (time + renderer.correction) * 1000.0)
            .saturating_sub(1);
        let line = renderer.doc.lines.get(index);
        let status = json!({
            "song": song,
            "positionSecs": time,
            "playing": renderer.playback.playing,
            "lineCount": renderer.doc.lines.len(),
            "index": index,
            "text": line.map(|line| &line.text),
            "wordCount": line.map_or(0, |line| line.words.len()),
            "translation": line.map(|line| &line.tr_text),
            "settings": renderer.settings,
            "correction": renderer.correction,
        });
        let _ = std::fs::write(path, status.to_string());
    }
}
