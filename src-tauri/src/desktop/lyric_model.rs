//! 桌面歌词数据结构、LRC/YRC 解析与旧设置迁移。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Instant;

pub fn song_key(id: &Value) -> String {
    id.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| id.to_string())
}

pub fn accepts_document(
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
pub struct Playback {
    pub position: f64,
    pub rate: f64,
    pub playing: bool,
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
    pub fn apply(&mut self, status: &Value) {
        let playing = status["playing"].as_bool().unwrap_or(false);
        let paused = status["paused"].as_bool().unwrap_or(false);
        let recovering = status["recoveringOutput"].as_bool().unwrap_or(false);
        let active = playing || paused || recovering || status["type"].as_str() == Some("finished");
        if active {
            if let Some(position) = status["positionSecs"].as_f64().filter(|v| v.is_finite()) {
                self.position = position.max(0.0);
            }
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
    pub fn current_time(&self) -> f64 {
        self.position
            + if self.playing {
                self.sampled.elapsed().as_secs_f64() * self.rate
            } else {
                0.0
            }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Word {
    pub text: String,
    pub start_time: f64,
    pub duration: f64,
    pub space: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Line {
    pub text: String,
    pub tr_text: String,
    pub words: Vec<Word>,
    pub has_word_by_word: bool,
    pub start_time: f64,
    pub duration: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Document {
    pub lines: Vec<Line>,
    pub all_time: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub is_top: bool,
    pub theme: String,
    pub is_lock: bool,
    pub highlight_color: String,
    pub show_translation: bool,
    pub display_mode: String,
    pub font_size: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            is_top: true,
            theme: "dark".into(),
            is_lock: false,
            highlight_color: "#1ed760".into(),
            show_translation: true,
            display_mode: "scroll".into(),
            font_size: 24.0,
        }
    }
}

impl Settings {
    pub fn from_config(config: &Value) -> Self {
        let mut settings: Self =
            serde_json::from_value(config.get("lyricSettings").cloned().unwrap_or(Value::Null))
                .unwrap_or_default();
        settings.validate();
        settings
    }

    pub fn validate(&mut self) {
        if !matches!(self.theme.as_str(), "light" | "dark") {
            self.theme = "dark".into();
        }
        if !matches!(self.display_mode.as_str(), "scroll" | "single" | "double") {
            self.display_mode = "scroll".into();
        }
        if !self.font_size.is_finite() {
            self.font_size = 24.0;
        }
        self.font_size = self.font_size.clamp(12.0, 48.0);
        if parse_color(&self.highlight_color).is_none() {
            self.highlight_color = "#1ed760".into();
        }
    }

    pub fn migrated(legacy: &Value, font_size: Option<f32>) -> Self {
        let mut settings = Self::default();
        if let Some(value) = legacy.get("isTop").and_then(Value::as_bool) {
            settings.is_top = value;
        }
        if let Some(value) = legacy.get("theme").and_then(Value::as_str) {
            settings.theme = value.into();
        }
        if let Some(value) = legacy.get("isLock").and_then(Value::as_bool) {
            settings.is_lock = value;
        }
        if let Some(value) = legacy.get("highlightColor").and_then(Value::as_str) {
            settings.highlight_color = value.into();
        }
        if let Some(value) = legacy.get("showTranslation").and_then(Value::as_bool) {
            settings.show_translation = value;
        }
        if let Some(value) = legacy.get("displayMode").and_then(Value::as_str) {
            settings.display_mode = value.into();
        }
        if let Some(value) = font_size {
            settings.font_size = value;
        }
        settings.validate();
        settings
    }
}

pub fn parse_host_payload(payload: &Value) -> Option<(Document, Value)> {
    let payload = match payload {
        Value::String(text) => serde_json::from_str::<Value>(text).ok()?,
        value => value.clone(),
    };
    let raw_lines = payload.get("lrcArray")?.as_array()?;
    let mut lines: Vec<Line> = raw_lines
        .iter()
        .filter_map(|line| {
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
                        space: word.get("space").and_then(Value::as_bool).unwrap_or(false),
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
                has_word_by_word: !words.is_empty(),
                words,
                start_time: line.get("startTime").and_then(Value::as_f64).unwrap_or(0.0),
                duration: line.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
            })
        })
        .collect();
    if lines.iter().all(|line| line.start_time == 0.0) {
        if let Some(times) = payload.get("lrcTimeArray").and_then(Value::as_array) {
            for (line, time) in lines.iter_mut().zip(times) {
                if let Some(time) = time.as_f64() {
                    line.start_time = time * 1000.0;
                }
            }
        }
    }
    lines.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));
    let song = payload.get("playMusic").cloned().unwrap_or(Value::Null);
    Some((
        Document {
            lines,
            all_time: payload
                .get("allTime")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        },
        song,
    ))
}

pub fn parse_api_document(data: &Value) -> Document {
    let main_text = data
        .pointer("/yrc/lyric")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .or_else(|| data.pointer("/lrc/lyric").and_then(Value::as_str))
        .unwrap_or_default();
    let use_yrc = data
        .pointer("/yrc/lyric")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty());
    let translated = data
        .pointer("/tlyric/lyric")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut lines = parse_section(main_text, use_yrc);
    let translated = parse_section(translated, false);
    if translated.len() == lines.len() {
        for (line, translation) in lines.iter_mut().zip(&translated) {
            line.tr_text.clone_from(&translation.text);
        }
    } else {
        for line in &mut lines {
            line.tr_text = translated
                .iter()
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
    Document {
        lines,
        all_time: 0.0,
    }
}

fn parse_section(source: &str, prefer_yrc: bool) -> Vec<Line> {
    let mut lines: Vec<Line> = source
        .lines()
        .flat_map(|raw| {
            let raw = raw.trim();
            if raw.is_empty()
                || raw.starts_with("{\"t\":")
                || raw.starts_with("[ar:")
                || raw.starts_with("[ti:")
                || raw.starts_with("[al:")
                || raw.starts_with("[by:")
                || raw.starts_with("[offset:")
            {
                return Vec::new();
            }
            if let Some(line) = parse_yrc_line(raw).filter(|_| prefer_yrc || !raw.contains(':')) {
                vec![line]
            } else {
                parse_lrc_lines(raw)
            }
        })
        .collect();
    lines.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));
    for index in 0..lines.len() {
        if lines[index].duration <= 0.0 {
            lines[index].duration = lines
                .get(index + 1)
                .map(|next| (next.start_time - lines[index].start_time).max(0.0))
                .unwrap_or(3000.0);
        }
    }
    lines
}

fn parse_yrc_line(raw: &str) -> Option<Line> {
    let close = raw.find(']')?;
    let timing = raw.strip_prefix('[')?.get(..close - 1)?;
    let (start, duration) = timing.split_once(',')?;
    if !start.bytes().all(|byte| byte.is_ascii_digit())
        || !duration.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let start_time = start.parse::<f64>().ok()?;
    let duration = duration.parse::<f64>().ok()?;
    let content = raw.get(close + 1..)?;
    let mut words = Vec::new();
    let mut raw_text_parts = Vec::new();
    let mut cursor = 0;
    while let Some(relative_open) = content.get(cursor..)?.find('(') {
        let open = cursor + relative_open;
        let close_word = content.get(open + 1..)?.find(')')? + open + 1;
        let timing = content.get(open + 1..close_word)?;
        let mut fields = timing.split(',');
        let word_start = fields.next()?.parse::<f64>().ok()?;
        let word_duration = fields.next()?.parse::<f64>().ok()?;
        let text_start = close_word + 1;
        let next = content
            .get(text_start..)?
            .find('(')
            .map(|offset| text_start + offset)
            .unwrap_or(content.len());
        let raw_text = content.get(text_start..next)?;
        let text = raw_text.trim().to_string();
        if !text.is_empty() {
            words.push(Word {
                text,
                start_time: word_start,
                duration: word_duration,
                space: false,
            });
            raw_text_parts.push(raw_text.to_string());
        }
        cursor = next;
        if cursor >= content.len() {
            break;
        }
    }
    let text = raw_text_parts.concat().trim().to_string();
    let mut cursor = 0usize;
    for word in &mut words {
        if let Some(relative) = text.get(cursor..).and_then(|text| text.find(&word.text)) {
            let end = cursor + relative + word.text.len();
            word.space = text.get(end..).is_some_and(|tail| tail.starts_with(' '));
            cursor = end;
        }
    }
    let text = words
        .iter()
        .enumerate()
        .fold(String::new(), |mut text, (index, word)| {
            if index > 0 && words[index - 1].space {
                text.push(' ');
            }
            text.push_str(&word.text);
            text
        });
    Some(Line {
        text,
        tr_text: String::new(),
        has_word_by_word: !words.is_empty(),
        words,
        start_time,
        duration,
    })
}

fn parse_lrc_lines(raw: &str) -> Vec<Line> {
    parse_lrc_times(raw).unwrap_or_default()
}

fn parse_lrc_times(raw: &str) -> Option<Vec<Line>> {
    let mut rest = raw;
    let mut times = Vec::new();
    while rest.starts_with('[') {
        let close = rest.find(']')?;
        let tag = &rest[1..close];
        let (minutes, seconds) = tag.split_once(':')?;
        let minutes = minutes.parse::<f64>().ok()?;
        let seconds = seconds.parse::<f64>().ok()?;
        if !minutes.is_finite()
            || !seconds.is_finite()
            || minutes < 0.0
            || !(0.0..60.0).contains(&seconds)
        {
            return None;
        }
        times.push(minutes * 60_000.0 + seconds * 1000.0);
        rest = &rest[close + 1..];
    }
    if times.is_empty() {
        return None;
    }
    let text = rest.trim().to_string();
    Some(
        times
            .into_iter()
            .map(|start_time| Line {
                text: text.clone(),
                tr_text: String::new(),
                words: Vec::new(),
                has_word_by_word: false,
                start_time,
                duration: 0.0,
            })
            .collect(),
    )
}

pub fn parse_color(color: &str) -> Option<(f32, f32, f32, f32)> {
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

pub fn migrate_config(
    config: &mut Value,
    legacy: Value,
    font_size: Option<f32>,
    corrections: Value,
) {
    if config.get("lyricSettingsVersion").and_then(Value::as_u64) == Some(1) {
        return;
    }
    if !config.get("lyricSettings").is_some_and(Value::is_object) {
        let settings = Settings::migrated(&legacy, font_size);
        config["lyricSettings"] = serde_json::to_value(settings).unwrap_or_else(|_| json!({}));
    }
    if !config
        .get("lyricCorrectionMap")
        .is_some_and(Value::is_object)
        && corrections.is_object()
    {
        config["lyricCorrectionMap"] = corrections;
    }
    config["lyricSettingsVersion"] = json!(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_and_empty_snapshots_preserve_position_until_valid_seek_or_new_playback() {
        let mut clock = Playback::default();
        clock.apply(&json!({"positionSecs":25,"playing":true,"rate":1.5}));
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
            "lrcArray":[{"text":"First"},{"text":"Second"}],"lrcTimeArray":[1.2,3]
        }))
        .unwrap();
        assert_eq!(document.lines[0].start_time, 1200.0);
        assert_eq!(document.lines[1].start_time, 3000.0);
        let lines = parse_section("[00:01.20][00:03.00]Repeated", false);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].start_time, 3000.0);
    }

    #[test]
    fn settings_migration_preserves_native_changes_and_runs_once() {
        let mut config = json!({});
        migrate_config(
            &mut config,
            json!({"isLock":true,"highlightColor":"#abc"}),
            Some(32.0),
            json!({"42":0.2}),
        );
        assert_eq!(config["lyricSettings"]["fontSize"], 32.0);
        assert_eq!(config["lyricSettings"]["isLock"], true);
        assert_eq!(config["lyricCorrectionMap"]["42"], 0.2);
        let saved = config.clone();
        migrate_config(&mut config, json!({}), None, json!({}));
        assert_eq!(config, saved);
        let mut config = json!({"lyricSettings":{"fontSize":40},"lyricCorrectionMap":{"42":1}});
        migrate_config(&mut config, json!({}), None, json!({}));
        assert_eq!(config["lyricSettings"]["fontSize"], 40);
        assert_eq!(config["lyricCorrectionMap"]["42"], 1);
    }

    #[test]
    fn parses_yrc_words_and_lrc_durations() {
        let yrc = parse_section("[1000,800](1000,300,0)Hello (1300,500,0) world", true);
        assert_eq!(yrc[0].text, "Hello world");
        assert!(yrc[0].words[0].space);
        assert_eq!(yrc[0].words.len(), 2);
        let lrc = parse_section("[00:01.20]第一行\n[00:03.00]第二行", false);
        assert_eq!(lrc[0].duration, 1800.0);
        assert_eq!(lrc[1].duration, 3000.0);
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
            &json!({"theme":"light","displayMode":"double","showTranslation":false}),
            Some(30.0),
        );
        assert_eq!(settings.theme, "light");
        assert_eq!(settings.display_mode, "double");
        assert_eq!(settings.font_size, 30.0);
        assert!(!settings.show_translation);
    }
}
