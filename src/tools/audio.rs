//! Audio media playback tools via `yt-dlp` and `mpv` (PipeWire) with Unix IPC control.
//!
//! Structured as its own module so a future `video.rs` module can reuse similar `mpv` IPC patterns.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::exec::CmdRunner;
use crate::tools::{ToolHandler, opt_bool, req_str};

const MPV_IPC_SOCK: &str = "/tmp/tvbox-mpv.sock";
const MPV_PID_FILE: &str = "/tmp/tvbox-mpv.pid";
const MPV_LOG_FILE: &str = "/tmp/tvbox-mpv.log";

pub fn tools() -> Vec<Box<dyn ToolHandler>> {
    vec![
        Box::new(AudioPlay),
        Box::new(AudioStop),
        Box::new(AudioPause),
        Box::new(AudioVolume),
        Box::new(AudioStatus),
    ]
}

fn ipc_call(command: Value) -> Option<Value> {
    let mut stream = UnixStream::connect(MPV_IPC_SOCK).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let payload = serde_json::to_string(&command).ok()?;
    stream.write_all(payload.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    stream.flush().ok()?;

    let mut reader = BufReader::new(stream);
    for _ in 0..8 {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&line)
            && v.get("error").is_some()
        {
            return Some(v);
        }
    }
    None
}

fn ipc_get_prop(prop: &str) -> Option<Value> {
    let resp = ipc_call(json!({ "command": ["get_property", prop] }))?;
    if resp.get("error").and_then(Value::as_str) == Some("success") {
        resp.get("data").cloned()
    } else {
        None
    }
}

fn stop_existing_mpv(runner: &dyn CmdRunner) {
    if Path::new(MPV_IPC_SOCK).exists() {
        let _ = ipc_call(json!({ "command": ["quit"] }));
        thread::sleep(Duration::from_millis(150));
    }
    if let Ok(pid_str) = fs::read_to_string(MPV_PID_FILE) {
        let pid = pid_str.trim();
        if !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) {
            let _ = runner.run("kill", &[pid], 3);
        }
    }
    let _ = fs::remove_file(MPV_PID_FILE);
    let _ = fs::remove_file(MPV_IPC_SOCK);
}

fn default_sink_and_volume(runner: &dyn CmdRunner) -> (Option<String>, Option<String>) {
    let sink = runner
        .run("pactl", &["get-default-sink"], 5)
        .ok()
        .map(|o| o.stdout.trim().to_string())
        .filter(|s| !s.is_empty());
    let vol = runner
        .run("pactl", &["get-sink-volume", "@DEFAULT_SINK@"], 5)
        .ok()
        .and_then(|o| {
            o.stdout
                .split('/')
                .nth(1)
                .map(|s| s.trim().to_string())
        });
    (sink, vol)
}

fn resolve_target(query: &str) -> String {
    if query.starts_with("http://") || query.starts_with("https://") {
        query.to_string()
    } else {
        format!("ytsearch1:{query}")
    }
}

struct AudioPlay;
impl ToolHandler for AudioPlay {
    fn name(&self) -> &'static str {
        "audio_play"
    }
    fn description(&self) -> &'static str {
        "Search YouTube or open a media URL with `yt-dlp` and play audio-only via `mpv` to the active PipeWire/Bluetooth sink."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Song/video search query (e.g. 'Another Love Tom Odell') or direct YouTube URL."
                },
                "volume": {
                    "type": "integer",
                    "description": "Optional output sink volume percent (0..=100).",
                    "minimum": 0,
                    "maximum": 100
                }
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let query = req_str(args, "query")?;
        let target = resolve_target(query);

        let meta = runner.run(
            "yt-dlp",
            &[
                "--no-warnings",
                "--no-playlist",
                "--print",
                "%(title)s\t%(webpage_url)s\t%(duration_string)s",
                "--",
                &target,
            ],
            20,
        )?;
        if meta.code != 0 {
            return Err(format!("yt-dlp failed to resolve `{query}`: {}", meta.combined()));
        }

        let first_line = meta
            .stdout
            .lines()
            .find(|l| !l.trim().is_empty())
            .ok_or_else(|| format!("No playable results found for `{query}`"))?;
        let mut parts = first_line.splitn(3, '\t');
        let title = parts.next().unwrap_or(query).trim().to_string();
        let url = parts.next().unwrap_or(&target).trim().to_string();
        let duration = parts.next().unwrap_or("unknown").trim().to_string();

        if let Some(v) = args.get("volume").and_then(Value::as_u64) {
            let pct = format!("{}%", v.clamp(0, 100));
            let _ = runner.run("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &pct], 5);
        }

        stop_existing_mpv(runner);

        let ipc_arg = format!("--input-ipc-server={MPV_IPC_SOCK}");
        let pid = runner.spawn_detached(
            "mpv",
            &[
                "--no-video",
                "--ao=pipewire",
                "--ytdl-format=ba/b",
                "--ytdl-raw-options=no-playlist=",
                "--idle=no",
                &ipc_arg,
                "--",
                &url,
            ],
            Some(MPV_LOG_FILE),
        )?;
        let _ = fs::write(MPV_PID_FILE, pid.to_string());

        for _ in 0..10 {
            if Path::new(MPV_IPC_SOCK).exists() {
                break;
            }
            thread::sleep(Duration::from_millis(150));
        }

        let (sink, sink_volume) = default_sink_and_volume(runner);
        Ok(json!({
            "playing": true,
            "pid": pid,
            "title": title,
            "url": url,
            "duration": duration,
            "sink": sink,
            "volume": sink_volume
        }))
    }
}

struct AudioStop;
impl ToolHandler for AudioStop {
    fn name(&self) -> &'static str {
        "audio_stop"
    }
    fn description(&self) -> &'static str {
        "Stop currently playing background `mpv` audio."
    }
    fn input_schema(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }
    fn call(&self, _args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        stop_existing_mpv(runner);
        Ok(json!({ "stopped": true }))
    }
}

struct AudioPause;
impl ToolHandler for AudioPause {
    fn name(&self) -> &'static str {
        "audio_pause"
    }
    fn description(&self) -> &'static str {
        "Pause, resume, or toggle playback of the active `mpv` audio track."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "paused": {
                    "type": "boolean",
                    "description": "True to pause, false to resume. Omit to toggle."
                }
            },
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, _runner: &dyn CmdRunner) -> Result<Value, String> {
        let resp = if args.get("paused").and_then(Value::as_bool).is_some() {
            let p = opt_bool(args, "paused", true);
            ipc_call(json!({ "command": ["set_property", "pause", p] }))
        } else {
            ipc_call(json!({ "command": ["cycle", "pause"] }))
        };
        if resp.is_none() {
            return Err("No active audio playback found (mpv IPC socket not open)".to_string());
        }
        let paused = ipc_get_prop("pause").and_then(|v| v.as_bool());
        Ok(json!({ "paused": paused }))
    }
}

struct AudioVolume;
impl ToolHandler for AudioVolume {
    fn name(&self) -> &'static str {
        "audio_volume"
    }
    fn description(&self) -> &'static str {
        "Get or set the default PipeWire output volume (0..=100%)."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "percent": {
                    "type": "integer",
                    "description": "Volume percent (0..=100). Omit to only read current volume.",
                    "minimum": 0,
                    "maximum": 100
                }
            },
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        if let Some(p) = args.get("percent").and_then(Value::as_u64) {
            let pct = format!("{}%", p.clamp(0, 100));
            let res = runner.run("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &pct], 5)?;
            if res.code != 0 {
                return Err(format!("Failed to set volume: {}", res.combined()));
            }
        }
        let (sink, volume) = default_sink_and_volume(runner);
        Ok(json!({ "sink": sink, "volume": volume }))
    }
}

struct AudioStatus;
impl ToolHandler for AudioStatus {
    fn name(&self) -> &'static str {
        "audio_status"
    }
    fn description(&self) -> &'static str {
        "Check current active `mpv` playback track, time position, pause state, and PipeWire sink."
    }
    fn input_schema(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }
    fn call(&self, _args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let (sink, volume) = default_sink_and_volume(runner);
        let title = ipc_get_prop("media-title");
        let playing = title.is_some();
        Ok(json!({
            "playing": playing,
            "title": title,
            "time_pos_secs": ipc_get_prop("time-pos"),
            "duration_secs": ipc_get_prop("duration"),
            "paused": ipc_get_prop("pause"),
            "sink": sink,
            "volume": volume
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::CmdOutput;

    #[test]
    fn resolves_search_vs_url() {
        assert_eq!(
            resolve_target("Another Love"),
            "ytsearch1:Another Love"
        );
        assert_eq!(
            resolve_target("https://www.youtube.com/watch?v=b-HvWLU2Va4"),
            "https://www.youtube.com/watch?v=b-HvWLU2Va4"
        );
    }

    struct MockAudioRunner;
    impl CmdRunner for MockAudioRunner {
        fn run(&self, program: &str, _args: &[&str], _t: u64) -> Result<CmdOutput, String> {
            let stdout = match program {
                "yt-dlp" => "Stefan Theme\thttps://www.youtube.com/watch?v=b-HvWLU2Va4\t5:05\n"
                    .to_string(),
                "pactl" => "bluez_output.78:5E:A2:35:AC:7E\n".to_string(),
                _ => String::new(),
            };
            Ok(CmdOutput {
                code: 0,
                stdout,
                stderr: String::new(),
            })
        }
        fn spawn_detached(&self, _p: &str, _a: &[&str], _l: Option<&str>) -> Result<u32, String> {
            Ok(4242)
        }
    }

    #[test]
    fn audio_play_resolves_query_and_spawns() {
        let res = AudioPlay
            .call(&json!({ "query": "Stefan theme" }), &MockAudioRunner)
            .unwrap();
        assert_eq!(res["playing"], true);
        assert_eq!(res["title"], "Stefan Theme");
        assert_eq!(res["duration"], "5:05");
        assert_eq!(res["pid"], 4242);
    }
}
