//! Idle power-off of controllers and trackers (like SteamVR's power settings), run by WayVR.
//!
//! The runtime publishes every device's real pose and a counter of its button/stick changes to
//! `/dev/shm/fbtcal-devices-v2`. A device that stays inside a small box and has no input for the
//! chosen time gets a request file in `$XDG_RUNTIME_DIR/monado-poweroff/<serial>`; the runtime
//! picks it up and puts that device in standby, which powers the hardware off.
//! Times (seconds, 0 = never) are set in the dashboard under Settings → "Шолом" and stored in
//! `~/.config/wayvr/idle-poweroff.conf` (read again every few seconds, no restart needed).
//!
//! Created with Claude (AI).

use std::{
    collections::HashMap,
    fs::File,
    os::unix::fs::FileExt,
    path::PathBuf,
    time::{Duration, Instant},
};

const PATH: &str = "/dev/shm/fbtcal-devices-v2";
const MAGIC: u32 = 0x4642_4d32;
const AT: usize = 16;
const SIZE: usize = 200;
const COUNT: usize = 24;
const KIND_HMD: u32 = 1;
const KIND_TRACKER: u32 = 4;
const DEFAULT_SECS: u64 = 300;
/// moved farther than this (m) or turned more than this (rad) counts as being in use
const MOVE_M: f32 = 0.015;
const TURN_RAD: f32 = 0.07;

fn conf_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("wayvr/idle-poweroff.conf")
}

/// (controllers, trackers) seconds
fn read_conf() -> (u64, u64) {
    let (mut c, mut t) = (DEFAULT_SECS, DEFAULT_SECS);
    if let Ok(text) = std::fs::read_to_string(conf_path()) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if let Ok(v) = v.trim().parse::<u64>() {
                    match k.trim() {
                        "controllers" => c = v,
                        "trackers" => t = v,
                        _ => {}
                    }
                }
            }
        }
    }
    (c, t)
}

struct Watch {
    pos: [f64; 3],
    rot: [f64; 4],
    inputs: u32,
    last_active: Instant,
    sent: bool,
}

fn f64_at(b: &[u8], at: usize) -> f64 {
    f64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn request_power_off(serial: &str) {
    let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") else { return };
    let dir = PathBuf::from(rt).join("monado-poweroff");
    let _ = std::fs::create_dir_all(&dir);
    if std::fs::write(dir.join(serial), b"").is_ok() {
        log::info!("Idle power-off: asked to power off {serial}");
    }
}

pub fn spawn() {
    std::thread::spawn(|| {
        let mut file: Option<File> = None;
        let mut watch: HashMap<String, Watch> = HashMap::new();
        let mut conf = (DEFAULT_SECS, DEFAULT_SECS);
        let mut conf_at = Instant::now() - Duration::from_secs(10);
        let mut buf = vec![0u8; AT + SIZE * COUNT];
        loop {
            std::thread::sleep(Duration::from_millis(500));
            if conf_at.elapsed() > Duration::from_secs(3) {
                conf = read_conf();
                conf_at = Instant::now();
            }
            if file.is_none() {
                file = File::open(PATH).ok();
            }
            let Some(f) = &file else { continue };
            if f.read_exact_at(&mut buf, 0).is_err() || u32::from_le_bytes(buf[0..4].try_into().unwrap()) != MAGIC {
                file = None;
                continue;
            }
            let now_ns = {
                let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
                ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
            };
            let mut seen = Vec::new();
            for i in 0..COUNT {
                let d = &buf[AT + i * SIZE..AT + (i + 1) * SIZE];
                let end = d[..64].iter().position(|&c| c == 0).unwrap_or(64);
                let serial = String::from_utf8_lossy(&d[..end]).to_string();
                let kind = u32::from_le_bytes(d[68..72].try_into().unwrap());
                let valid = u32::from_le_bytes(d[72..76].try_into().unwrap());
                let inputs = u32::from_le_bytes(d[76..80].try_into().unwrap());
                let time_ns = u64::from_le_bytes(d[80..88].try_into().unwrap());
                if serial.is_empty() || kind == KIND_HMD || valid == 0 || now_ns.saturating_sub(time_ns) > 2_000_000_000 {
                    continue; // empty slot, headset, powered off or gone
                }
                seen.push(serial.clone());
                let pos = [f64_at(d, 88), f64_at(d, 96), f64_at(d, 104)];
                let rot = [f64_at(d, 112), f64_at(d, 120), f64_at(d, 128), f64_at(d, 136)];
                let limit = if kind == KIND_TRACKER { conf.1 } else { conf.0 };
                let w = watch.entry(serial.clone()).or_insert(Watch { pos, rot, inputs, last_active: Instant::now(), sent: false });
                let dist = ((pos[0] - w.pos[0]).powi(2) + (pos[1] - w.pos[1]).powi(2) + (pos[2] - w.pos[2]).powi(2)).sqrt();
                let dot = (rot[0] * w.rot[0] + rot[1] * w.rot[1] + rot[2] * w.rot[2] + rot[3] * w.rot[3]).abs().min(1.0);
                let ang = 2.0 * dot.acos();
                if dist as f32 > MOVE_M || ang as f32 > TURN_RAD {
                    w.pos = pos;
                    w.rot = rot;
                    w.last_active = Instant::now();
                }
                if inputs != w.inputs {
                    w.inputs = inputs;
                    w.last_active = Instant::now();
                }
                if limit == 0 {
                    w.last_active = Instant::now(); // never: counting starts when it is switched on
                    continue;
                }
                if !w.sent && w.last_active.elapsed() >= Duration::from_secs(limit) {
                    w.sent = true;
                    request_power_off(&serial);
                }
            }
            // devices that went dark are forgotten: they start counting afresh when they come back
            watch.retain(|s, _| seen.contains(s));
        }
    });
}
