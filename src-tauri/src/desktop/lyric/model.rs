//! 桌面歌词数据结构、LRC/YRC 解析与旧设置迁移。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Instant;

/// 原生歌词配置键；`lyric` 模块读写同一组字段。
pub(super) const SETTINGS_KEY: &str = "lyricSettings";
pub(super) const CORRECTION_KEY: &str = "lyricCorrectionMap";
pub(super) const SETTINGS_VERSION_KEY: &str = "lyricSettingsVersion";
pub(super) const WINDOW_OPEN_KEY: &str = "lyricWindowOpen";

pub(super) fn should_restore_window(config: &Value) -> bool {
    config[WINDOW_OPEN_KEY].as_bool().unwrap_or(false)
}

pub(super) fn song_key(id: &Value) -> String {
    id.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| id.to_string())
}

pub(super) fn accepts_document(
    current: &Value,
    incoming: &Value,
    generation: u64,
    loaded: Option<u64>,
) -> bool {
    let current = current.get("id").map(song_key);
    let incoming = incoming.get("id").map(song_key);
    current.is_some() && current == incoming && loaded.map_or(true, |loaded| loaded == generation)
}

/// 歌词时钟仅在有效播放、暂停定位或输出恢复时采用内核位置；停止后保留最后一行。
#[derive(Clone, Copy)]
pub(super) struct Playback {
    pub(super) position: f64,
    pub(super) rate: f64,
    pub(super) playing: bool,
    sampled: Instant,
}
impl Default for Playback {
    fn default() -> Self {
        Self {
            position: 0.0,
            rate: 1.0,
            playing: false,
            sampled: Instant::now(),
        }
    }
}
impl Playback {
    pub(super) fn apply(&mut self, status: &Value) {
        let playing = status["playing"].as_bool().unwrap_or(false);
        let paused = status["paused"].as_bool().unwrap_or(false);
        let recovering = status["recoveringOutput"].as_bool().unwrap_or(false);
        let active = playing || paused || recovering || status["type"].as_str() == Some("finished");
        if let Some(position) = status["positionSecs"]
            .as_f64()
            .filter(|value| active && value.is_finite())
        {
            self.position = position.max(0.0);
        } else if self.playing {
            self.position = self.current_time();
        }
        if let Some(rate) = status["rate"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            self.rate = rate;
        }
        self.playing = playing && !paused && !recovering;
        self.sampled = Instant::now();
    }
    pub(super) fn current_time(&self) -> f64 {
        self.position
            + if self.playing {
                self.sampled.elapsed().as_secs_f64() * self.rate
            } else {
                0.0
            }
    }
}

#[derive(Default)]
pub(super) struct Word {
    pub(super) text: String,
    pub(super) start_time: f64,
    pub(super) duration: f64,
}

#[derive(Default)]
pub(super) struct Line {
    pub(super) text: String,
    pub(super) tr_text: String,
    pub(super) words: Vec<Word>,
    pub(super) start_time: f64,
    pub(super) duration: f64,
}

#[derive(Default)]
pub(super) struct Document {
    pub(super) lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Settings {
    pub(super) is_top: bool,
    pub(super) is_lock: bool,
    pub(super) highlight_color: String,
    pub(super) text_color: String,
    pub(super) show_translation: bool,
    pub(super) display_mode: DisplayMode,
    pub(super) font_size: f32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum DisplayMode {
    Single,
    Double,
    #[default]
    #[serde(other)]
    Scroll,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            is_top: true,
            is_lock: false,
            highlight_color: "#1ed760".into(),
            text_color: "#e6e6e6".into(),
            show_translation: true,
            display_mode: DisplayMode::Scroll,
            font_size: 24.0,
        }
    }
}

impl Settings {
    pub(super) fn from_config(config: &Value) -> Self {
        let mut settings: Self = config
            .get(SETTINGS_KEY)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
        settings.validate();
        settings
    }

    pub(super) fn validate(&mut self) {
        if !self.font_size.is_finite() {
            self.font_size = 24.0;
        }
        self.font_size = self.font_size.clamp(12.0, 48.0);
        if parse_color(&self.highlight_color).is_none() {
            self.highlight_color = "#1ed760".into();
        }
        if parse_color(&self.text_color).is_none() {
            self.text_color = "#e6e6e6".into();
        }
    }

    pub(super) fn migrated(legacy: &Value, font_size: Option<f32>) -> Self {
        let mut settings = Self::default();
        // 旧版界面没有置顶开关，localStorage 中的 isTop 与实际置顶状态无关。
        if let Some(value) = legacy.get("isLock").and_then(Value::as_bool) {
            settings.is_lock = value;
        }
        if let Some(value) = legacy.get("highlightColor").and_then(Value::as_str) {
            settings.highlight_color = value.into();
        }
        if let Some(value) = legacy.get("showTranslation").and_then(Value::as_bool) {
            settings.show_translation = value;
        }
        if let Some(value) = legacy.get("displayMode") {
            settings.display_mode = serde_json::from_value(value.clone()).unwrap_or_default();
        }
        if let Some(value) = font_size {
            settings.font_size = value;
        }
        settings.validate();
        settings
    }
}

pub(super) fn parse_host_payload(payload: &Value) -> Option<(Document, Value)> {
    let parsed;
    let payload = if let Some(text) = payload.as_str() {
        parsed = serde_json::from_str::<Value>(text).ok()?;
        &parsed
    } else {
        payload
    };
    let raw_lines = payload.get("lrcArray")?.as_array()?;
    let times = payload.get("lrcTimeArray").and_then(Value::as_array);
    let mut lines: Vec<Line> = raw_lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let text = line.get("text")?.as_str()?.to_string();
            let words = line
                .get("words")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|word| {
                    Some(Word {
                        text: word.get("text")?.as_str()?.to_string(),
                        start_time: word.get("startTime")?.as_f64()?,
                        duration: word.get("duration")?.as_f64()?,
                    })
                })
                .collect::<Vec<_>>();
            Some(Line {
                text,
                tr_text: line
                    .get("trText")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                words,
                start_time: line["startTime"]
                    .as_f64()
                    .or_else(|| times?.get(index)?.as_f64().map(|seconds| seconds * 1000.0))
                    .unwrap_or_default(),
                duration: line.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
            })
        })
        .collect();
    sort_and_fill_durations(&mut lines);
    let song = payload.get("playMusic").cloned().unwrap_or(Value::Null);
    Some((Document { lines }, song))
}

pub(super) fn parse_api_document(data: &Value) -> Document {
    let mut lines = data
        .pointer("/yrc/lyric")
        .and_then(Value::as_str)
        .map(parse_section)
        .unwrap_or_default();
    if lines.iter().all(|line| line.text.is_empty()) {
        lines = data
            .pointer("/lrc/lyric")
            .and_then(Value::as_str)
            .map(parse_section)
            .unwrap_or_default();
    }
    let translated = data
        .pointer("/tlyric/lyric")
        .and_then(Value::as_str)
        .map(parse_section)
        .unwrap_or_default();
    if translated.len() == lines.len() {
        for (line, translation) in lines.iter_mut().zip(&translated) {
            if !line.text.is_empty() {
                line.tr_text.clone_from(&translation.text);
            }
        }
    } else {
        for line in lines.iter_mut().filter(|line| !line.text.is_empty()) {
            line.tr_text = translated
                .iter()
                .filter(|candidate| !candidate.text.is_empty())
                .min_by(|left, right| {
                    (left.start_time - line.start_time)
                        .abs()
                        .total_cmp(&(right.start_time - line.start_time).abs())
                })
                .filter(|candidate| (candidate.start_time - line.start_time).abs() < 2000.0)
                .map(|candidate| candidate.text.clone())
                .unwrap_or_default();
        }
    }
    Document { lines }
}

pub(super) fn parse_embedded_document(lyric: &Value) -> Option<Document> {
    let document = parse_host_payload(lyric)
        .map(|(document, _)| document)
        .or_else(|| {
            lyric.as_str().map(|text| Document {
                lines: parse_section(text),
            })
        })?;
    document
        .lines
        .iter()
        .any(|line| !line.text.is_empty())
        .then_some(document)
}

fn parse_section(source: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = source
        .lines()
        .flat_map(|raw| {
            let raw = raw.trim();
            if let Some(line) = parse_yrc_line(raw) {
                vec![line]
            } else {
                parse_lrc_lines(raw)
            }
        })
        .collect();
    sort_and_fill_durations(&mut lines);
    lines
}

fn sort_and_fill_durations(lines: &mut [Line]) {
    lines.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));
    for index in 0..lines.len() {
        if lines[index].duration <= 0.0 {
            lines[index].duration = lines
                .get(index + 1)
                .map(|next| (next.start_time - lines[index].start_time).max(0.0))
                .unwrap_or(3000.0);
        }
    }
}

fn parse_yrc_line(raw: &str) -> Option<Line> {
    let (timing, content) = raw.strip_prefix('[')?.split_once(']')?;
    let (start, duration) = timing.split_once(',')?;
    let start_time = start.parse::<u64>().ok()? as f64;
    let duration = duration.parse::<u64>().ok()? as f64;
    let mut timings = content
        .match_indices('(')
        .filter_map(|(offset, _)| {
            let suffix = &content[offset + 1..];
            let end = suffix.find(|ch: char| !ch.is_ascii_digit() && ch != ',')?;
            if suffix.as_bytes()[end] != b')' {
                return None;
            }
            let timing = &suffix[..end];
            let mut fields = timing.splitn(3, ',');
            let start = fields.next()?.parse::<u64>().ok()? as f64;
            let duration = fields.next()?.parse::<u64>().ok()? as f64;
            fields.next()?.parse::<u64>().ok()?;
            Some((offset, offset + end + 2, start, duration))
        })
        .peekable();
    let mut words = Vec::new();
    let mut text = String::new();
    if let Some(&(first, _, _, _)) = timings.peek() {
        text.push_str(&content[..first]);
    } else {
        text.push_str(content);
    }
    while let Some((_, text_start, start_time, duration)) = timings.next() {
        let next = timings.peek().map_or(content.len(), |timing| timing.0);
        let raw_text = &content[text_start..next];
        text.push_str(raw_text);
        let word = raw_text.trim();
        if !word.is_empty() {
            words.push(Word {
                text: word.into(),
                start_time,
                duration,
            });
        }
    }
    Some(Line {
        text: text.trim().into(),
        words,
        start_time,
        duration,
        ..Line::default()
    })
}

fn parse_lrc_lines(raw: &str) -> Vec<Line> {
    let mut rest = raw;
    let mut times = Vec::new();
    while let Some((timestamp, text)) = rest.strip_prefix('[').and_then(|rest| rest.split_once(']'))
    {
        let Some((minutes, seconds)) = timestamp
            .split_once(':')
            .and_then(|(m, s)| Some((m.parse::<u64>().ok()?, s.parse::<f64>().ok()?)))
        else {
            break;
        };
        if !(0.0..60.0).contains(&seconds) {
            break;
        }
        times.push(minutes as f64 * 60_000.0 + seconds * 1000.0);
        rest = text;
    }
    let text = rest.trim().to_string();
    times
        .into_iter()
        .map(|start_time| Line {
            text: text.clone(),
            start_time,
            ..Line::default()
        })
        .collect()
}

pub(super) fn parse_color(color: &str) -> Option<(f32, f32, f32, f32)> {
    let hex = color.trim().strip_prefix('#')?;
    let channels = if hex.len() == 3 || hex.len() == 4 {
        hex.chars()
            .map(|ch| ch.to_digit(16).map(|n| (n * 17) as u8))
            .collect::<Option<Vec<_>>>()?
    } else if hex.len() == 6 || hex.len() == 8 {
        (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(hex.get(index..index + 2)?, 16).ok())
            .collect::<Option<Vec<_>>>()?
    } else {
        return None;
    };
    Some((
        channels[0] as f32 / 255.0,
        channels[1] as f32 / 255.0,
        channels[2] as f32 / 255.0,
        if channels.len() == 4 {
            channels[3] as f32 / 255.0
        } else {
            1.0
        },
    ))
}

pub(super) fn migrate_config(
    config: &mut Value,
    legacy: Value,
    font_size: Option<f32>,
    corrections: Value,
) {
    if config.get(SETTINGS_VERSION_KEY).and_then(Value::as_u64) == Some(1) {
        return;
    }
    if !config.get(SETTINGS_KEY).is_some_and(Value::is_object) {
        let settings = Settings::migrated(&legacy, font_size);
        config[SETTINGS_KEY] = json!(settings);
    }
    if let Value::Object(legacy) = corrections {
        if !config[CORRECTION_KEY].is_object() {
            config[CORRECTION_KEY] = json!({});
        }
        if let Some(current) = config[CORRECTION_KEY].as_object_mut() {
            for (song, correction) in legacy {
                if let Some(seconds) = correction.as_f64() {
                    current
                        .entry(song)
                        .or_insert_with(|| json!(seconds.clamp(-10.0, 10.0)));
                }
            }
        }
    }
    config[SETTINGS_VERSION_KEY] = json!(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicitly_enabled_lyrics_are_restored() {
        assert!(!should_restore_window(&json!({})));
        assert!(!should_restore_window(&json!({"lyricWindowOpen": "true"})));
        assert!(!should_restore_window(&json!({"lyricWindowOpen": false})));
        assert!(should_restore_window(&json!({"lyricWindowOpen": true})));
    }

    #[test]
    fn stopped_and_empty_snapshots_preserve_position_until_valid_seek_or_new_playback() {
        let mut clock = Playback::default();
        clock.apply(&json!({"positionSecs":25,"paused":true,"rate":1.5}));
        clock.apply(&json!({"positionSecs":0,"playing":false,"paused":false,"url":null}));
        assert_eq!(clock.position, 25.0);
        assert!(!clock.playing);
        clock.apply(&json!({"type":"finished","positionSecs":100,"playing":false}));
        clock.apply(&json!({"positionSecs":0,"playing":false,"volume":0.3}));
        assert_eq!(clock.position, 100.0);
        clock.apply(&json!({"positionSecs":0,"paused":true}));
        assert_eq!(clock.position, 0.0);
        clock.apply(&json!({"positionSecs":35,"paused":true}));
        assert_eq!(clock.current_time(), 35.0);
        clock.apply(&json!({"positionSecs":0,"playing":true}));
        assert_eq!(clock.position, 0.0);
        assert!(clock.playing);
    }

    #[test]
    fn recovering_output_and_errors_freeze_valid_position_and_preserve_rate() {
        let mut clock = Playback::default();
        clock.apply(&json!({"positionSecs":35,"recoveringOutput":true,"rate":1.5}));
        clock.apply(&json!({"type":"error"}));
        assert_eq!(clock.current_time(), 35.0);
        assert_eq!(clock.rate, 1.5);
        assert!(!clock.playing);
    }

    #[test]
    fn stale_loader_cannot_replace_a_new_song_or_host_document() {
        let current = json!({"id":2});
        assert!(!accepts_document(&current, &json!({"id":1}), 3, Some(3)));
        assert!(!accepts_document(&current, &current, 3, Some(2)));
        assert!(accepts_document(&current, &json!({"id":"2"}), 3, Some(3)));
        assert!(accepts_document(&current, &current, 3, None));
        assert!(!accepts_document(&Value::Null, &Value::Null, 0, None));
    }

    #[test]
    fn host_timestamps_in_seconds_and_repeated_lrc_tags_use_milliseconds() {
        let (document, _) = parse_host_payload(&json!({
            "lrcArray":[{"text":"First","startTime":1200},{"text":"Second"}],"lrcTimeArray":[1.2,3]
        }))
        .unwrap();
        assert_eq!(document.lines[0].start_time, 1200.0);
        assert_eq!(document.lines[1].start_time, 3000.0);
        let lines = parse_section("[00:01.20][00:03.00]Repeated");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].start_time, 3000.0);
    }

    #[test]
    fn settings_migration_preserves_native_changes_and_runs_once() {
        let mut config = json!({});
        migrate_config(
            &mut config,
            json!({"isLock":true,"isTop":false,"highlightColor":"#abc"}),
            Some(32.0),
            json!({"42":0.2}),
        );
        assert_eq!(config["lyricSettings"]["fontSize"], 32.0);
        assert_eq!(config["lyricSettings"]["isLock"], true);
        assert_eq!(config["lyricSettings"]["isTop"], true);
        assert_eq!(config["lyricCorrectionMap"]["42"], 0.2);
        let saved = config.clone();
        migrate_config(&mut config, json!({}), None, json!({}));
        assert_eq!(config, saved);
        let mut config = json!({"lyricSettings":{"fontSize":40},"lyricCorrectionMap":{"42":1}});
        migrate_config(&mut config, json!({}), None, json!({"42":0.2,"43":-0.5}));
        assert_eq!(config["lyricSettings"]["fontSize"], 40);
        assert_eq!(config["lyricCorrectionMap"]["42"], 1);
        assert_eq!(config["lyricCorrectionMap"]["43"], -0.5);
    }

    #[test]
    fn parses_yrc_words_and_lrc_durations() {
        let yrc = parse_section("[1000,800](1000,300,0)Hello (live) (1300,500,0) world");
        assert_eq!(yrc[0].text, "Hello (live)  world");
        assert_eq!(yrc[0].words[0].text, "Hello (live)");
        assert_eq!(yrc[0].words.len(), 2);
        let lrc = parse_section("[00:01.20]第一行\n[00:03.00]第二行");
        assert_eq!(lrc[0].duration, 1800.0);
        assert_eq!(lrc[1].duration, 3000.0);
    }

    #[test]
    fn falls_back_to_lrc_when_yrc_has_no_timed_lines() {
        let document = parse_api_document(&json!({
            "yrc": {"lyric": "{\"t\":0,\"c\":[]}"},
            "lrc": {"lyric": "[00:01.00][和声]第一行"}
        }));
        assert_eq!(document.lines[0].text, "[和声]第一行");
    }

    #[test]
    fn aligns_translations_with_lrc_timestamps_in_milliseconds() {
        let document = parse_api_document(&json!({
            "lrc": {"lyric": "[00:01.00]First\n[00:04.00]Second"},
            "tlyric": {"lyric": "[00:01.50]译文一\n[00:04.50]译文二"}
        }));
        assert_eq!(document.lines[0].tr_text, "译文一");
        assert_eq!(document.lines[1].tr_text, "译文二");
    }

    #[test]
    fn migrates_legacy_settings_without_replacing_them_with_defaults() {
        let settings = Settings::migrated(
            &json!({"displayMode":"double","showTranslation":false}),
            Some(30.0),
        );
        assert_eq!(settings.display_mode, DisplayMode::Double);
        assert_eq!(settings.font_size, 30.0);
        assert_eq!(settings.text_color, "#e6e6e6");
        assert!(!settings.show_translation);
    }

    #[test]
    fn unknown_modes_preserve_other_saved_settings_and_serialize_as_strings() {
        let settings = Settings::from_config(&json!({
            "lyricSettings": {
                "displayMode": "obsolete", "textColor": "obsolete",
                "fontSize": 32, "isLock": true, "highlightColor": "#abc"
            }
        }));
        assert_eq!(settings.display_mode, DisplayMode::Scroll);
        assert_eq!(settings.font_size, 32.0);
        assert!(settings.is_lock);
        assert_eq!(settings.highlight_color, "#abc");
        assert_eq!(settings.text_color, "#e6e6e6");
        let serialized = json!(settings);
        assert_eq!(serialized["displayMode"], "scroll");
    }
}
