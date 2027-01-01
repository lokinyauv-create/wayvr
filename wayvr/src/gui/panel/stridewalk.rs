//! Link to the "Ходьба на місці" program (stridewalk): it writes its state into
//! `~/.cache/stridewalk/status.json`; the switches are plain files in `~/.config/stridewalk/`
//! (the program looks at them every 0.25 s), recording goes through its `record.sh`.

use serde::Deserialize;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const REFRESH: Duration = Duration::from_millis(250);
/// The program rewrites the status about every second; older than this means it is not running
const STALE_SECS: f64 = 4.0;

#[derive(Deserialize, Default, Clone)]
pub struct StrideStatus {
    pub ts: f64,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub room: bool,
    #[serde(default)]
    pub recording: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub feet: u32,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub stick: f64,
    #[serde(default = "one")]
    pub speed: f64,
    #[serde(default = "yes")]
    pub jump: bool,
    #[serde(default)]
    pub calibrated: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub battery: Vec<Option<f64>>,
    #[serde(default)]
    pub charging: Vec<bool>,
    #[serde(default)]
    pub feet_seen: Vec<bool>,
    /// the black box is holding the last 2 minutes (VR runs)
    #[serde(rename = "box", default)]
    pub black_box: bool,
}

fn one() -> f64 {
    1.0
}

fn yes() -> bool {
    true
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

struct Cache {
    read_at: Option<Instant>,
    status: Option<Arc<StrideStatus>>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    read_at: None,
    status: None,
});

/// Current state of the program, or `None` if it is not running
pub fn status() -> Option<Arc<StrideStatus>> {
    let mut cache = CACHE.lock().ok()?;
    if cache.read_at.is_none_or(|t| t.elapsed() >= REFRESH) {
        cache.read_at = Some(Instant::now());
        let parsed = std::fs::read_to_string(home().join(".cache/stridewalk/status.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<StrideStatus>(&text).ok());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        cache.status = parsed.filter(|s| now - s.ts < STALE_SECS).map(Arc::new);
    }
    cache.status.clone()
}

/// Flips a switch file: present = `present_means_on` state
fn flip(file: &str) {
    let path = home().join(".config/stridewalk").join(file);
    let res = if path.exists() {
        std::fs::remove_file(&path)
    } else {
        std::fs::create_dir_all(path.parent().unwrap_or(&path)).and_then(|()| std::fs::write(&path, b""))
    };
    if let Err(e) = res {
        log::warn!("stridewalk: could not flip {}: {e:?}", path.display());
    }
    // the status file lags up to a second: read it again soon
    if let Ok(mut c) = CACHE.lock() {
        c.read_at = None;
    }
}

/// A command for the program itself (speed, calibration, jump, black box): one small file in
/// `~/.config/stridewalk/cmd/`, picked up within a quarter of a second
fn queue(command: &str) {
    let dir = home().join(".config/stridewalk/cmd");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("stridewalk: could not create {}: {e:?}", dir.display());
        return;
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = dir.join(format!(".{stamp}.tmp"));
    let file = dir.join(format!("{stamp}.cmd"));
    if let Err(e) = std::fs::write(&tmp, command).and_then(|()| std::fs::rename(&tmp, &file)) {
        log::warn!("stridewalk: could not send {command:?}: {e:?}");
    }
    if let Ok(mut c) = CACHE.lock() {
        c.read_at = None;
    }
}

/// `toggle enabled` | `toggle room` | `toggle rec` | `toggle jump` | `speed +` | `speed -` |
/// `calibrate` | `calib reset` | `box`
pub fn send(command: &str) {
    match command {
        "toggle jump" | "speed +" | "speed -" | "speed reset" | "calibrate" | "calib reset" | "box" => queue(command),
        "toggle enabled" => flip("disabled"),
        "toggle room" => flip("room-walk"),
        "toggle rec" => {
            let script = home().join("вайп-кодерка/stridewalk/record.sh");
            if let Err(e) = std::process::Command::new(script)
                .arg("toggle")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                log::warn!("stridewalk: could not run record.sh: {e:?}");
            }
        }
        other => log::warn!("stridewalk: unknown command {other:?}"),
    }
}

/// Status lines for the panel, in plain words
pub fn status_text() -> String {
    let Some(s) = status() else {
        return "Програма ходьби не запущена".to_string();
    };
    let mut lines = Vec::new();
    lines.push(if s.enabled { "Увімкнено".to_string() } else { "Вимкнено".to_string() });
    lines.push(match (s.source.as_str(), s.mode.as_str()) {
        ("-" | "", _) => "Чекаю на VR…".to_string(),
        (_, "legs") if s.feet >= 2 => "Бачу обидві ноги".to_string(),
        (_, "legs") => "Бачу одну ногу — друга загубилась".to_string(),
        (_, "head") => "Трекерів на ногах не бачу — йду за рухами голови".to_string(),
        _ => String::new(),
    });
    if s.enabled {
        let why = match s.why.as_str() {
            "seated" => "Зараз не рухає: ти сидиш або присіла",
            "room" => "Зараз не рухає: ти ходиш по кімнаті",
            "jump" => "Зараз не рухає: стрибок",
            "joystick" => "Зараз не рухає: ти тримаєш стік",
            _ if s.stick > 0.05 => "Іду",
            _ if s.stick < -0.05 => "Іду назад",
            _ => "",
        };
        if !why.is_empty() {
            lines.push(why.to_string());
        }
    }
    if s.recording {
        lines.push("● Іде запис рухів".to_string());
    }
    // feet trackers: lost one, battery
    let side = ["ліва", "права"];
    for (i, name) in side.iter().enumerate() {
        if s.mode == "legs" && s.feet_seen.get(i) == Some(&false) {
            lines.push(format!("⚠ Не бачу трекер: {name} нога"));
        }
    }
    let bat: Vec<String> = s
        .battery
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            b.map(|b| {
                let charging = s.charging.get(i).copied().unwrap_or(false);
                format!("{} {:.0}%{}", side.get(i).unwrap_or(&""), b * 100.0, if charging { " ⚡" } else { "" })
            })
        })
        .collect();
    if !bat.is_empty() {
        let low = s.battery.iter().flatten().any(|b| *b < 0.15);
        lines.push(format!("{}Батарея трекерів: {}", if low { "⚠ " } else { "" }, bat.join(", ")));
    }
    lines.push(format!(
        "Швидкість: {:.0}%{}",
        s.speed * 100.0,
        if s.calibrated { " · налаштована під тебе" } else { "" }
    ));
    if !s.message.is_empty() {
        lines.push(s.message.clone());
    } else if !s.black_box && s.source != "-" && !s.source.is_empty() {
        lines.push("Чорна скринька ще не пише (немає звуку з шолома?)".to_string());
    }
    lines.retain(|l| !l.is_empty());
    lines.join("\n")
}
