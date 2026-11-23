//! Clipboard history for the keyboard strip: the last few copied texts, newest first.
//! Source is `wl-paste --watch` (event driven). Anything marked by a password manager
//! (`x-kde-passwordManagerHint`) and anything that is not text is never stored.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const KEEP: usize = 8;
const MAX_BYTES: usize = 4000;
const RS: u8 = 0x1e;

static HIST: Mutex<Vec<String>> = Mutex::new(Vec::new());
static VERSION: AtomicU64 = AtomicU64::new(0);
static STARTED: OnceLock<()> = OnceLock::new();

pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

/// Starts the watcher once (Wayland only; silently nothing without `wl-paste`).
pub fn start() {
    if STARTED.set(()).is_err() || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    std::thread::spawn(|| {
        let script = format!(
            "if wl-paste -l 2>/dev/null | grep -qi passwordmanagerhint || ! wl-paste -l 2>/dev/null | grep -q '^text/'; \
             then printf 'S\\036'; else printf 'T'; head -c {MAX_BYTES}; printf '\\036'; fi"
        );
        let child = Command::new("wl-paste")
            .args(["--watch", "sh", "-c", &script])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .stdin(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            log::info!("clipboard history: wl-paste not available");
            return;
        };
        let Some(mut out) = child.stdout.take() else { return };
        let mut rec: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b == RS {
                    if rec.first() == Some(&b'T') {
                        push(&String::from_utf8_lossy(&rec[1..]));
                    }
                    rec.clear();
                } else {
                    rec.push(b);
                }
            }
        }
        log::info!("clipboard history: watcher stopped");
    });
}

fn push(text: &str) {
    let t = text.trim_end_matches(['\n', '\r']);
    if t.trim().is_empty() {
        return;
    }
    let mut h = HIST.lock().unwrap();
    h.retain(|x| x != t);
    h.insert(0, t.to_string());
    h.truncate(KEEP);
    VERSION.fetch_add(1, Ordering::Relaxed);
}

pub fn get(i: usize) -> Option<String> {
    HIST.lock().unwrap().get(i).cloned()
}

/// Short one-line text for a key
pub fn label(i: usize) -> String {
    let Some(t) = get(i) else { return " ".into() };
    let line = t.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let mut s: String = line.chars().take(22).collect();
    if line.chars().count() > 22 || t.lines().count() > 1 {
        s.push('…');
    }
    s
}

pub fn remove(i: usize) {
    let mut h = HIST.lock().unwrap();
    if i < h.len() {
        h.remove(i);
        VERSION.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn clear() {
    HIST.lock().unwrap().clear();
    VERSION.fetch_add(1, Ordering::Relaxed);
}
