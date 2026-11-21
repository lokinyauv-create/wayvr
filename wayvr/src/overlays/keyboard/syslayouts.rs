//! The keyboard languages come from the operating system.
//!
//! * KDE: `~/.config/kxkbrc` (`LayoutList` / `VariantList`), the live layout through the
//!   `org.kde.keyboard` D-Bus service (`getLayout` / `setLayout`);
//! * GNOME: `gsettings org.gnome.desktop.input-sources` (`sources`, `current`);
//! * anything else: `XKB_DEFAULT_LAYOUT`, `localectl status`, and finally `us` + `ua`.
//!
//! A background thread keeps the picture fresh (the physical keyboard may switch the layout at any
//! time) and executes the switches asked by the virtual keyboard, so the render thread never waits
//! for D-Bus.

use std::{
    process::Command,
    sync::{
        Mutex, OnceLock,
        mpsc::{Receiver, Sender, channel},
    },
    time::Duration,
};

/// What the system says right now.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SysLayouts {
    /// `us`, `ua`, `de`, `us(intl)`: what `XkbKeymap::from_layout_variant` takes
    pub layouts: Vec<String>,
    /// index of the layout in use, when the desktop tells it
    pub current: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Backend {
    Kde,
    Gnome,
    Static,
}

struct Shared {
    state: Mutex<(u64, SysLayouts)>,
    tx: Mutex<Sender<usize>>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

/// First reading (blocking, a few ms) + start of the watcher thread.
pub fn start() -> SysLayouts {
    let first = read_all().1;
    SHARED.get_or_init(|| {
        let (tx, rx) = channel();
        let s = Shared {
            state: Mutex::new((1, first.clone())),
            tx: Mutex::new(tx),
        };
        let _ = std::thread::Builder::new()
            .name("kbd-syslayouts".into())
            .spawn(move || watcher(&rx));
        s
    });
    first
}

/// (version, layouts); the version changes whenever the picture does.
pub fn snapshot() -> Option<(u64, SysLayouts)> {
    let s = SHARED.get()?;
    let g = s.state.lock().ok()?;
    Some((g.0, g.1.clone()))
}

/// Asks the desktop to switch to layout number `index` (no-op where that is not possible).
pub fn set_current(index: usize) {
    if let Some(s) = SHARED.get()
        && let Ok(tx) = s.tx.lock()
    {
        let _ = tx.send(index);
    }
}

fn watcher(rx: &Receiver<usize>) {
    let mut conn: Option<dbus::blocking::Connection> = None;
    let mut tick = 0u32;
    loop {
        let mut forced = false;
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(index) => {
                let (backend, _) = detect_backend();
                match backend {
                    Backend::Kde => kde_set(&mut conn, index),
                    Backend::Gnome => gnome_set(index),
                    Backend::Static => {}
                }
                forced = true;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        tick = tick.wrapping_add(1);
        // KDE answers in microseconds; gsettings / localectl are processes: look less often
        let (backend, _) = detect_backend();
        if !forced && backend != Backend::Kde && tick % 4 != 0 {
            continue;
        }
        let now = if backend == Backend::Kde {
            let mut l = kde_layouts(&mut conn);
            l.current = kde_get(&mut conn);
            l
        } else {
            read_all().1
        };
        let Some(s) = SHARED.get() else { return };
        if let Ok(mut g) = s.state.lock()
            && g.1 != now
        {
            g.0 += 1;
            g.1 = now;
        }
    }
}

fn detect_backend() -> (Backend, ()) {
    static B: OnceLock<Backend> = OnceLock::new();
    let b = *B.get_or_init(|| {
        if kde_get(&mut None).is_some() {
            Backend::Kde
        } else if gnome_sources().is_some() {
            Backend::Gnome
        } else {
            Backend::Static
        }
    });
    (b, ())
}

fn read_all() -> (Backend, SysLayouts) {
    let (b, ()) = detect_backend();
    let mut out = match b {
        Backend::Kde => {
            let mut conn = None;
            let mut l = kde_layouts(&mut conn);
            l.current = kde_get(&mut conn);
            l
        }
        Backend::Gnome => gnome_sources().unwrap_or_default(),
        Backend::Static => SysLayouts::default(),
    };
    if out.layouts.is_empty() {
        out.layouts = fallback_list();
    }
    if out.current.is_some_and(|c| c >= out.layouts.len()) {
        out.current = None;
    }
    (b, out)
}

fn fallback_list() -> Vec<String> {
    if let Ok(l) = std::env::var("XKB_DEFAULT_LAYOUT")
        && !l.trim().is_empty()
    {
        let v = std::env::var("XKB_DEFAULT_VARIANT").unwrap_or_default();
        let l = join_layouts(&l, &v);
        if !l.is_empty() {
            return l;
        }
    }
    if let Ok(out) = Command::new("localectl").arg("status").output()
        && let Some(l) = parse_localectl(&String::from_utf8_lossy(&out.stdout))
        && !l.is_empty()
    {
        return l;
    }
    vec!["us".into(), "ua".into()]
}

/// `"us,ua,de"` + `",,nodeadkeys"` → `["us", "ua", "de(nodeadkeys)"]`
fn join_layouts(layouts: &str, variants: &str) -> Vec<String> {
    let vs: Vec<&str> = variants.split(',').collect();
    layouts
        .split(',')
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| match vs.get(i).map(|v| v.trim()).filter(|v| !v.is_empty()) {
            Some(v) => format!("{}({v})", l.trim()),
            None => l.trim().to_string(),
        })
        .collect()
}

pub(super) fn parse_kxkbrc(text: &str) -> Option<Vec<String>> {
    let mut in_layout = false;
    let (mut list, mut var, mut used) = (String::new(), String::new(), true);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_layout = line == "[Layout]";
            continue;
        }
        if !in_layout {
            continue;
        }
        if let Some(v) = line.strip_prefix("LayoutList=") {
            list = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("VariantList=") {
            var = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Use=") {
            used = v.trim() != "false";
        }
    }
    if !used || list.is_empty() {
        return None;
    }
    Some(join_layouts(&list, &var))
}

pub(super) fn parse_localectl(text: &str) -> Option<Vec<String>> {
    let mut layout = None;
    let mut variant = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("X11 Layout:") {
            layout = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("X11 Variant:") {
            variant = v.trim().to_string();
        }
    }
    let l = layout.filter(|l| !l.is_empty() && l != "n/a")?;
    Some(join_layouts(&l, if variant == "n/a" { "" } else { &variant }))
}

pub(super) fn parse_gsettings_sources(text: &str) -> Vec<String> {
    // [('xkb', 'us'), ('xkb', 'ua'), ('xkb', 'de+nodeadkeys')]
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("('xkb', '") {
        rest = &rest[i + 9..];
        let Some(e) = rest.find('\'') else { break };
        let id = &rest[..e];
        out.push(match id.split_once('+') {
            Some((l, v)) => format!("{l}({v})"),
            None => id.to_string(),
        });
        rest = &rest[e..];
    }
    out
}

/// What KWin really has loaded (`getLayoutsList`); kxkbrc when KWin does not answer. A language
/// added to kxkbrc only appears here once KWin has applied it, so the virtual keyboard never
/// offers a layout the system cannot switch to.
fn kde_layouts(conn: &mut Option<dbus::blocking::Connection>) -> SysLayouts {
    if let Some(c) = kde_proxy(conn) {
        let p = c.with_proxy("org.kde.keyboard", "/Layouts", Duration::from_millis(400));
        let r: Result<(Vec<(String, String, String)>,), dbus::Error> =
            p.method_call("org.kde.KeyboardLayouts", "getLayoutsList", ());
        if let Ok((list,)) = r
            && !list.is_empty()
        {
            let layouts = list
                .into_iter()
                .map(|(l, v, _)| if v.is_empty() { l } else { format!("{l}({v})") })
                .collect();
            return SysLayouts { layouts, current: None };
        }
    }
    let path = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .map(|p| p.join("kxkbrc"));
    let layouts = path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| parse_kxkbrc(&t))
        .unwrap_or_default();
    SysLayouts { layouts, current: None }
}

fn kde_proxy(conn: &mut Option<dbus::blocking::Connection>) -> Option<&dbus::blocking::Connection> {
    if conn.is_none() {
        *conn = dbus::blocking::Connection::new_session().ok();
    }
    conn.as_ref()
}

fn kde_get(conn: &mut Option<dbus::blocking::Connection>) -> Option<usize> {
    let c = kde_proxy(conn)?;
    let p = c.with_proxy("org.kde.keyboard", "/Layouts", Duration::from_millis(400));
    let r: Result<(u32,), dbus::Error> = p.method_call("org.kde.KeyboardLayouts", "getLayout", ());
    match r {
        Ok((i,)) => Some(i as usize),
        Err(_) => {
            *conn = None;
            None
        }
    }
}

fn kde_set(conn: &mut Option<dbus::blocking::Connection>, index: usize) {
    let Some(c) = kde_proxy(conn) else { return };
    let p = c.with_proxy("org.kde.keyboard", "/Layouts", Duration::from_millis(800));
    let r: Result<(bool,), dbus::Error> =
        p.method_call("org.kde.KeyboardLayouts", "setLayout", (index as u32,));
    match r {
        Ok((true,)) => log::info!("System keyboard layout -> #{index}"),
        Ok((false,)) => log::warn!("KDE refused layout #{index}"),
        Err(e) => {
            log::warn!("Could not switch the KDE layout: {e}");
            *conn = None;
        }
    }
}

fn gsettings(args: &[&str]) -> Option<String> {
    let out = Command::new("gsettings").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn gnome_sources() -> Option<SysLayouts> {
    let s = gsettings(&["get", "org.gnome.desktop.input-sources", "sources"])?;
    let layouts = parse_gsettings_sources(&s);
    if layouts.is_empty() {
        return None;
    }
    let current = gsettings(&["get", "org.gnome.desktop.input-sources", "current"])
        .and_then(|c| c.trim_start_matches("uint32").trim().parse::<usize>().ok());
    Some(SysLayouts { layouts, current })
}

fn gnome_set(index: usize) {
    let _ = gsettings(&[
        "set",
        "org.gnome.desktop.input-sources",
        "current",
        &index.to_string(),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kxkbrc() {
        let t = "[Layout]\nLayoutList=us,ua,de\nOptions=srvrkeys:none\nUse=true\nVariantList=,,\n";
        assert_eq!(parse_kxkbrc(t).unwrap(), ["us", "ua", "de"]);
        let t = "[Layout]\nLayoutList=us,de\nUse=true\nVariantList=intl,nodeadkeys\n";
        assert_eq!(parse_kxkbrc(t).unwrap(), ["us(intl)", "de(nodeadkeys)"]);
        assert!(parse_kxkbrc("[Layout]\nUse=false\nLayoutList=us\n").is_none());
        assert!(parse_kxkbrc("[Other]\nLayoutList=us\n").is_none());
    }

    #[test]
    fn localectl_and_gnome() {
        let t = "   System Locale: LANG=uk_UA.UTF-8\n    X11 Layout: us,ua\n    X11 Variant: ,\n";
        assert_eq!(parse_localectl(t).unwrap(), ["us", "ua"]);
        assert_eq!(
            parse_gsettings_sources("[('xkb', 'us'), ('xkb', 'ua'), ('xkb', 'de+nodeadkeys')]"),
            ["us", "ua", "de(nodeadkeys)"]
        );
    }
}
