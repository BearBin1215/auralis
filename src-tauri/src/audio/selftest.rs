//! 音频内核端到端自检（仅排障用）。
//!
//! 设 `AURALIS_AUDIO_SELFTEST=1` 启动应用后，会在后台取一首真实歌曲、走完
//! 探测 → 播放 → 进度 → 跳转 → 暂停/恢复 → EQ → 停止 全流程，并逐条打印结果。
//! 用来在没有音箱/截图的环境里确认「解码 + 输出 + 状态机」确实在工作。

use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use serde_json::Value;

use super::AudioEngine;

pub fn run(engine: Arc<AudioEngine>, app: tauri::AppHandle) {
    // 等本地 API 与窗口都就绪。
    sleep(Duration::from_secs(2));

    let Some(id) = pick_song(&app) else {
        println!("[selftest] 没取到歌曲，跳过自检");
        return;
    };
    let Some(url) = song_url(&app, id) else {
        println!("[selftest] 没取到播放地址，跳过自检");
        return;
    };
    println!("[selftest] 曲目 id={id}");

    match engine.play(&url, 0.0) {
        Ok(info) => println!(
            "[selftest] play ok 时长={}ms 采样率={} 声道={}",
            info.duration_ms, info.sample_rate, info.channels
        ),
        Err(err) => {
            println!("[selftest] play 失败: {err}");
            return;
        }
    }

    sleep(Duration::from_secs(3));
    let a = position(&engine);
    sleep(Duration::from_secs(2));
    let b = position(&engine);
    println!(
        "[selftest] 进度推进 {a:.2}s -> {b:.2}s（差 {:.2}s，应接近 2s）",
        b - a
    );

    match engine.seek(30.0) {
        Ok(pos) => {
            sleep(Duration::from_secs(1));
            let after = position(&engine);
            println!("[selftest] seek 到 {pos:.1}s，实际 {after:.2}s");
        }
        Err(err) => println!("[selftest] seek 失败: {err}"),
    }

    if let Err(err) = engine.pause() {
        println!("[selftest] pause 失败: {err}");
    }
    sleep(Duration::from_secs(1));
    let paused_pos = position(&engine);
    sleep(Duration::from_secs(1));
    let paused_pos2 = position(&engine);
    println!("[selftest] 暂停后位置应不动 {paused_pos:.2}s -> {paused_pos2:.2}s");

    if let Err(err) = engine.resume() {
        println!("[selftest] resume 失败: {err}");
    }
    sleep(Duration::from_secs(1));
    println!("[selftest] 恢复后位置 {:.2}s", position(&engine));

    engine.set_eq(true, &[12.0, 6.0, 0.0, -3.0, 0.0, 0.0, 2.0, 4.0, 6.0, 8.0]);
    engine.set_volume(0.35);
    sleep(Duration::from_secs(1));
    println!(
        "[selftest] EQ/音量下发后位置 {:.2}s（仍在推进说明链路未断）",
        position(&engine)
    );

    engine.stop();
    sleep(Duration::from_millis(300));
    println!("[selftest] stop 后状态 {}", engine.status());
    println!("[selftest] 完成");
}

fn position(engine: &AudioEngine) -> f64 {
    engine.status()["positionSecs"].as_f64().unwrap_or_default()
}

fn pick_song(app: &tauri::AppHandle) -> Option<i64> {
    let value = crate::api_server::request_blocking(
        app,
        "/search",
        serde_json::json!({"keywords":"周杰伦", "limit":1}),
    )
    .ok()?;
    value
        .pointer("/result/songs/0/id")
        .or_else(|| value.pointer("/songs/0/id"))
        .and_then(Value::as_i64)
}
fn song_url(app: &tauri::AppHandle, id: i64) -> Option<String> {
    let value = crate::api_server::request_blocking(
        app,
        "/song/url/v1",
        serde_json::json!({"id":id,"level":"exhigh"}),
    )
    .ok()?;
    value
        .pointer("/data/0/url")
        .and_then(Value::as_str)
        .map(str::to_string)
}
