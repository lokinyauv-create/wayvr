//! Launching programs inside WayVR: logging, and the "carry it into VR" case for single-instance
//! programs (Claude, Discord, browsers...): the new process only wakes the copy that already runs
//! on the desktop and exits. When that happens we close the desktop window politely (never kill),
//! wait a few seconds and start the program again inside WayVR.

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use wayvr_ipc::packet_client::PositionMode;

use super::process::{Process, WayVRProcess};

/// a program that ended sooner than this without ever showing a window is "quick exit"
const QUICK: Duration = Duration::from_secs(15);
const CLOSE_WAIT: Duration = Duration::from_secs(8);

#[derive(Clone)]
pub struct Relaunch {
    pub app_name: String,
    pub exec_path: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub resolution: [u32; 2],
    pub pos_mode: PositionMode,
    pub icon: Option<String>,
    pub userdata: HashMap<String, String>,
}

static RELAUNCH: Mutex<Vec<Relaunch>> = Mutex::new(Vec::new());
static NOTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

pub fn take_relaunches() -> Vec<Relaunch> {
    std::mem::take(&mut *RELAUNCH.lock().unwrap())
}

pub fn take_notes() -> Vec<(String, String)> {
    std::mem::take(&mut *NOTES.lock().unwrap())
}

fn note(title: &str, text: String) {
    NOTES.lock().unwrap().push((title.to_string(), text));
}

/// Reads the program's output into the log and a short tail
pub fn watch_output(
    app_name: &str,
    child: &mut std::process::Child,
) -> Arc<Mutex<VecDeque<String>>> {
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
    let pid = child.id();
    let mut pipes: Vec<Box<dyn std::io::Read + Send>> = Vec::new();
    if let Some(o) = child.stdout.take() {
        pipes.push(Box::new(o));
    }
    if let Some(e) = child.stderr.take() {
        pipes.push(Box::new(e));
    }
    for pipe in pipes {
        let tail = tail.clone();
        let name = app_name.to_string();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                log::info!("[{name} {pid}] {line}");
                let mut t = tail.lock().unwrap();
                if t.len() >= 12 {
                    t.pop_front();
                }
                t.push_back(line);
            }
        });
    }
    tail
}

/// A managed process ended: report it, and handle the single-instance case
pub fn process_ended(p: &WayVRProcess, had_window: bool) {
    let code = p.exit_code;
    let alive_for = p.started.elapsed();
    log::info!(
        "'{}' ({}) ended after {:.1} s, exit code {:?}, window shown: {}",
        p.app_name,
        p.exec_path,
        alive_for.as_secs_f32(),
        code,
        had_window
    );
    if had_window || alive_for > QUICK {
        return;
    }

    let tail: Vec<String> = p.output_tail.lock().unwrap().iter().rev().take(3).cloned().collect();
    let retried = p.userdata.contains_key("wayvr-retried");
    let classes = host_classes(p);
    let relaunch = Relaunch {
        app_name: p.app_name.clone(),
        exec_path: p.exec_path.clone(),
        args: p.args.clone(),
        env: p.env.clone(),
        resolution: p.resolution,
        pos_mode: p.pos_mode,
        icon: p.icon.as_ref().map(|i| i.to_string()),
        userdata: {
            let mut u = p.userdata.clone();
            u.insert("wayvr-retried".into(), "1".into());
            u
        },
    };
    let name = p.app_name.clone();
    std::thread::spawn(move || {
        let windows = if retried { Vec::new() } else { host_windows(&classes) };
        if windows.is_empty() {
            let mut msg = format!("«{name}» закрилась одразу (код {code:?}).");
            if !tail.is_empty() {
                msg.push_str(&format!(" Остання відповідь: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" | ")));
            }
            note("Запуск у VR", msg);
            return;
        }
        // the program is already open on the desktop: close that window the normal way
        log::info!("'{name}' is open on the desktop ({} window(s)); asking it to close", windows.len());
        note("Запуск у VR", format!("«{name}» уже відкрита на стільниці. Закриваю її там і запускаю у VR…"));
        close_windows(&windows);
        let deadline = Instant::now() + CLOSE_WAIT;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            if windows.iter().all(|w| !window_exists(w)) {
                log::info!("desktop copy of '{name}' is closed; starting it in WayVR");
                // let the program finish writing its state
                std::thread::sleep(Duration::from_millis(1500));
                RELAUNCH.lock().unwrap().push(relaunch);
                return;
            }
        }
        note(
            "Запуск у VR",
            format!("«{name}» на стільниці не закрилась за кілька секунд. Закрий її там сама (я її не вбиваю) і запусти ще раз."),
        );
    });
}

/// names the program's windows may have on the host desktop
fn host_classes(p: &WayVRProcess) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    if let Some(json) = p.userdata.get("desktop-entry")
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(json)
    {
        for key in ["app_id", "startup_wm_class"] {
            if let Some(s) = val.get(key).and_then(|x| x.as_str()) {
                v.push(s.trim_end_matches(".desktop").to_lowercase());
            }
        }
    }
    if let Some(base) = p.exec_path.rsplit('/').next() {
        v.push(base.to_lowercase());
    }
    v.sort();
    v.dedup();
    v.retain(|s| !s.is_empty());
    v
}

fn gdbus(args: &[&str]) -> Option<String> {
    let out = Command::new("gdbus").args(["call", "--session", "--dest", "org.kde.KWin"]).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

fn uuids_in(text: &str) -> Vec<String> {
    // '0_{uuid}' or '{uuid}'
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        let Some(j) = rest[i..].find('}') else { break };
        let id = &rest[i..i + j + 1];
        if id.len() == 38 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-' || c == '{' || c == '}') {
            out.push(id.to_string());
        }
        rest = &rest[i + j + 1..];
    }
    out.sort();
    out.dedup();
    out
}

/// Windows on the host desktop (KDE) that belong to the program: found by the KRunner window
/// search, then checked by their real class / desktop file name.
fn host_windows(classes: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for q in classes {
        let Some(txt) = gdbus(&["--object-path", "/WindowsRunner", "--method", "org.kde.krunner1.Match", q]) else {
            continue;
        };
        for id in uuids_in(&txt) {
            if found.contains(&id) {
                continue;
            }
            let Some(info) = gdbus(&["--object-path", "/KWin", "--method", "org.kde.KWin.getWindowInfo", &id]) else {
                continue;
            };
            let info = info.to_lowercase();
            let matches = |key: &str| {
                info.split(&format!("'{key}': <'")).nth(1).and_then(|r| r.split('\'').next()).is_some_and(|v| {
                    classes.iter().any(|c| c == v)
                })
            };
            if matches("resourceclass") || matches("desktopfilename") {
                found.push(id);
            }
        }
    }
    found
}

fn window_exists(id: &str) -> bool {
    gdbus(&["--object-path", "/KWin", "--method", "org.kde.KWin.getWindowInfo", id])
        .is_some_and(|t| t.to_lowercase().contains("resourceclass"))
}

/// Closes the windows through a tiny KWin script (the same as clicking the window's X)
fn close_windows(ids: &[String]) {
    let list = ids.iter().map(|i| format!("\"{i}\"")).collect::<Vec<_>>().join(",");
    let js = format!(
        "var ids=[{list}];workspace.windowList().forEach(function(w){{if(ids.indexOf(String(w.internalId))>=0&&w.closeable){{w.closeWindow();}}}});"
    );
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = format!("{dir}/wayvr-close-windows.js");
    if std::fs::write(&path, js).is_err() {
        return;
    }
    let name = "wayvr-close-windows";
    let _ = Command::new("qdbus-qt6").args(["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting.unloadScript", name]).output();
    let id = Command::new("qdbus-qt6")
        .args(["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting.loadScript", &path, name])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<i32>().ok());
    if let Some(id) = id {
        let _ = Command::new("qdbus-qt6")
            .args(["org.kde.KWin", &format!("/Scripting/Script{id}"), "org.kde.kwin.Script.run"])
            .output();
    }
    std::thread::sleep(Duration::from_millis(300));
    let _ = Command::new("qdbus-qt6").args(["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting.unloadScript", name]).output();
}

#[allow(dead_code)]
fn _unused(_: &Process) {}
