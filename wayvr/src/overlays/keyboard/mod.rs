use std::{
    cell::Cell,
    collections::HashMap,
    process::{Child, Command},
    rc::Rc,
    sync::{Arc, atomic::Ordering},
};

use crate::overlays::toast::Toast;
use crate::{
    KEYMAP_CHANGE,
    backend::{
        input::{HoverResult, PointerHit},
        task::{GlobalChange, OverlayTask, TaskType},
    },
    config::none_if_0,
    gui::panel::{GuiPanel, overlay_list::OverlayList, set_list::SetList},
    overlays::keyboard::builder::create_keyboard_panel,
    state::AppState,
    subsystem::{
        clipboard::ClipboardProvider,
        dbus::DbusConnector,
        hid::{
            ALT, ALTGR, CTRL, KeyModifier, SHIFT, SUPER, VirtualKey, WheelDelta, XkbKeymap,
            get_keymap_wl, get_keymap_x11,
        },
    },
    windowing::{
        backend::{FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender},
        window::{OverlayCategory, OverlayWindowConfig},
    },
};
use anyhow::Context;
use glam::{Affine3A, Quat, Vec3, vec3};
use regex::Regex;
use slotmap::{SlotMap, new_key_type};
use smallvec::SmallVec;
use wgui::{
    color::WguiColor,
    event::{InternalStateChangeEvent, MouseButtonEvent, MouseButtonIndex},
    i18n::Translation,
    layout::WidgetID,
};
use wlx_common::windowing::{OverlayWindowState, Positioning};
use wlx_common::{
    config::AltModifier,
    overlays::{BackendAttrib, BackendAttribValue, ToastTopic},
};

pub mod builder;
mod layout;
mod syslayouts;
pub mod suggest;
pub mod clip;
mod topbar_xml;

/// «Стіл» key: while lit, ← → page through the KDE virtual desktops and ↑ opens the overview
static DESK_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static DESK_NUM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static DESK_COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static DESK_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DESK_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// Runs `wayvr-desk <dir>` (if any) off the render thread, then reads the current desktop number.
fn desk_run(dir: Option<&'static str>) {
    std::thread::spawn(move || {
        if let Some(d) = dir {
            let _ = Command::new("sh")
                .args(["-c", &format!("$HOME/.local/bin/wayvr-desk {d}")])
                .status();
        }
        if let Ok(o) = Command::new("qdbus-qt6")
            .args(["org.kde.KWin", "/KWin", "currentDesktop"])
            .output()
            && let Ok(n) = String::from_utf8_lossy(&o.stdout).trim().parse::<u32>()
        {
            DESK_NUM.store(n, Ordering::Relaxed);
        }
        if let Ok(o) = Command::new("qdbus-qt6")
            .args(["org.kde.KWin", "/VirtualDesktopManager", "count"])
            .output()
            && let Ok(n) = String::from_utf8_lossy(&o.stdout).trim().parse::<u32>()
        {
            DESK_COUNT.store(n, Ordering::Relaxed);
        }
        DESK_VER.fetch_add(1, Ordering::Relaxed);
    });
}

/// ◀ / ▶ in the top strip: the number changes at once (computed here), the real switch follows
pub fn desk_step(dir: i32) {
    let n = DESK_COUNT.load(Ordering::Relaxed) as i32;
    let cur = DESK_NUM.load(Ordering::Relaxed) as i32;
    if n > 0 && cur > 0 {
        DESK_NUM.store((cur - 1 + dir).rem_euclid(n) as u32 + 1, Ordering::Relaxed);
        DESK_VER.fetch_add(1, Ordering::Relaxed);
    }
    desk_run(Some(if dir < 0 { "prev" } else { "next" }));
}

/// KWin tells us when the desktop changes (so a switch made elsewhere shows at once too)
fn desk_watch_start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            use std::io::BufRead;
            let child = Command::new("dbus-monitor")
                .args([
                    "--session",
                    "type='signal',sender='org.kde.KWin',path='/VirtualDesktopManager'",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            let Ok(mut child) = child else { return };
            let Some(out) = child.stdout.take() else { return };
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if line.contains("currentChanged") || line.contains("current") && line.starts_with("signal") {
                    desk_run(None);
                }
            }
        });
    });
}

fn desk_overview() {
    let _ = Command::new("qdbus-qt6")
        .args(["org.kde.kglobalaccel", "/component/kwin", "invokeShortcut", "Overview"])
        .spawn();
}

mod model_update;

/// Set when the user works with a monitor / mirror: VRChat chat mode then switches off
/// and the typing goes to the system again
static CHAT_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static CLIP_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// Key held down on the keyboard: (key, time of the next repeat, repeats so far)
static REPEAT: std::sync::Mutex<Option<(VirtualKey, std::time::Instant, u32)>> = std::sync::Mutex::new(None);
/// the last typed character ended a sentence (. ! ?)
static SENTENCE_END: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn is_modifier_key(vk: VirtualKey) -> bool {
    matches!(
        vk,
        VirtualKey::LShift | VirtualKey::RShift | VirtualKey::LCtrl | VirtualKey::RCtrl | VirtualKey::LAlt
            | VirtualKey::AltGr | VirtualKey::LSuper | VirtualKey::RSuper | VirtualKey::Menu
            | VirtualKey::NumLock
    )
}

/// One repeat step of the held key; Backspace speeds up and after ~1.5 s deletes whole words.
fn repeat_tick(app: &mut AppState) {
    let mut g = REPEAT.lock().unwrap();
    let Some((vk, next, n)) = g.as_mut() else { return };
    if std::time::Instant::now() < *next {
        return;
    }
    *n += 1;
    let (vk, n) = (*vk, *n);
    let word_mode = vk == VirtualKey::BackSpace && n > 24;
    let ms = if word_mode { 170 } else if n > 8 { 35 } else { 60 };
    *next = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    drop(g);
    let mut seq = vec![];
    if word_mode {
        seq.push((VirtualKey::LCtrl, true));
    }
    seq.push((vk, true));
    seq.push((vk, false));
    if word_mode {
        seq.push((VirtualKey::LCtrl, false));
    }
    for (k, d) in seq {
        app.hid_provider.send_key_routed(app.wvr_server.as_mut(), k, d);
    }
}

/// Mirror of the modifiers the keyboard holds towards the system, and of when Super was latched.
static KB_MODS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static SUPER_RELEASED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SUPER_SINCE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
/// A latched Win lets go by itself after this long without another key
const SUPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

/// Let go of Super without KDE reading it as a lone tap (which would open the menu):
/// a harmless F24 tap between press and release cancels the tap.
fn release_super_quiet(app: &mut AppState, mods_without_super: KeyModifier) {
    log::info!("keyboard: releasing latched Super (mods now {mods_without_super:#x})");
    app.hid_provider
        .send_key_routed(app.wvr_server.as_mut(), VirtualKey::F24, true);
    app.hid_provider
        .send_key_routed(app.wvr_server.as_mut(), VirtualKey::F24, false);
    app.hid_provider
        .set_modifiers_routed(app.wvr_server.as_mut(), mods_without_super);
    KB_MODS.store(mods_without_super, Ordering::Relaxed);
    SUPER_RELEASED.store(true, Ordering::Relaxed);
    *SUPER_SINCE.lock().unwrap() = None;
}

/// Mouse clicks on a monitor must never carry a latched Win (KDE would turn them into Meta+drag).
pub fn release_super_for_pointer(app: &mut AppState) {
    let m = KB_MODS.load(Ordering::Relaxed);
    if m & SUPER != 0 {
        release_super_quiet(app, m & !SUPER);
    }
}

pub fn request_chat_off() {
    CHAT_OFF.store(true, Ordering::Relaxed);
}

pub const KEYBOARD_NAME: &str = "kbd";
const AUTO_RELEASE_MODS: [KeyModifier; 5] = [SHIFT, CTRL, ALT, SUPER, ALTGR];
const SYSTEM_LAYOUT_ALIASES: [&str; 5] = ["mozc", "pinyin", "hangul", "sayura", "unikey"];

/// Dictionary / speech language of a layout, from its xkb name ("German") or code ("de").
pub(super) fn lang_of(name: &str) -> &'static str {
    let n = name.to_lowercase();
    let n = n.split('(').next().unwrap_or("").trim();
    let has = |keys: &[&str]| keys.iter().any(|k| n == *k || (n.contains(k) && k.len() > 3));
    if has(&["ua", "ukrain"]) {
        "uk"
    } else if has(&["de", "german", "deutsch"]) {
        "de"
    } else if has(&["fr", "french"]) {
        "fr"
    } else if has(&["pl", "polish"]) {
        "pl"
    } else if has(&["es", "spanish"]) {
        "es"
    } else if has(&["it", "italian"]) {
        "it"
    } else if has(&["cz", "czech"]) {
        "cs"
    } else {
        "en"
    }
}

fn layout_file() -> std::path::PathBuf {
    wlx_common::config_io::get_config_root().join("keyboard_layout.txt")
}

fn make_clipboard(app: &AppState) -> Option<Box<dyn ClipboardProvider>> {
    use crate::subsystem::clipboard;
    use wlx_common::DesktopBackend;
    match app.feats.desktop_backend {
        #[cfg(feature = "wayland")]
        DesktopBackend::Wayland => clipboard::wl::Provider::new()
            .ok()
            .map(|p| Box::new(p) as Box<dyn ClipboardProvider>),
        #[cfg(feature = "x11")]
        DesktopBackend::X11 => clipboard::x11::Provider::new()
            .ok()
            .map(|p| Box::new(p) as Box<dyn ClipboardProvider>),
        _ => None,
    }
}

pub fn create_keyboard(app: &mut AppState) -> anyhow::Result<OverlayWindowConfig> {
    let layout = layout::Layout::load_from_disk();

    let auto_labels = layout.auto_labels.unwrap_or(true);

    let width = layout.row_size * 0.05 * app.session.config.keyboard_scale;

    let mut maybe_keymap = KeyboardBackend::get_initial_keymap(app).ok();

    if let Some(keymap) = maybe_keymap.as_ref() {
        app.hid_provider
            .keymap_changed(app.wvr_server.as_mut(), keymap);
    }

    if !auto_labels {
        maybe_keymap = None;
    }

    // the languages are the operating system's (KDE kxkbrc / GNOME / localectl); us + ua if nothing is known
    let sys = syslayouts::start();
    for l in &sys.layouts {
        suggest::engine().want(lang_of(l));
    }
    let kb_layouts: Vec<Arc<str>> = if !sys.layouts.is_empty() {
        sys.layouts.iter().map(|l| Arc::<str>::from(l.as_str())).collect()
    } else if app.session.config.keyboard_layouts.is_empty() {
        vec!["us".into(), "ua".into()]
    } else {
        app.session.config.keyboard_layouts.clone()
    };
    #[cfg(feature = "whisper")]
    model_update::spawn_check(app.session.config.whisper_model.to_string());
    // the layout the system is in now wins over the last one remembered
    let saved_idx = sys
        .current
        .filter(|c| *c < kb_layouts.len())
        .or_else(|| {
            std::fs::read_to_string(layout_file())
                .ok()
                .and_then(|t| kb_layouts.iter().position(|l| **l == *t.trim()))
        });

    let default_state = KeyboardState {
        modifiers: 0,
        alt_modifier: alt_modifier_to_key(app.session.config.keyboard_middle_click_mode),
        processes: vec![],
        overlay_list: OverlayList::default(),
        set_list: SetList::default(),
        clock_12h: app.session.config.clock_12h,
        keymap_switch_layouts: kb_layouts.clone(),
        keymap_switch_index: saved_idx.unwrap_or(kb_layouts.len() - 1),
        keymap_switch_pending: saved_idx.is_some(),
        caps: false,
        ctrl_lock: false,
        last_ctrl_tap: None,
        last_shift_tap: None,
        chat_mode: false,
        chat_text: String::new(),
        word: String::new(),
        suggestions: Vec::new(),
        lang: "en",
        seen_version: 0,
        voice: VoiceState::Idle,
        voice_since: None,
        voice_level: 0.0,
        voice_note: None,
        voice_pressed: None,
        voice_heard: false,
        voice_quiet_since: None,
        voice_text: None,
        clipboard_provider: make_clipboard(app),
    };

    let mut backend = KeyboardBackend {
        layout_panels: SlotMap::default(),
        layout_ids: HashMap::default(),
        active_layout: KeyboardPanelKey::default(),
        default_state,
        wlx_layout: layout,
        wayland: app.feats.desktop_backend.is_wayland(),
        re_fcitx: Regex::new(r"^keyboard-([^-]+)(?:-([^-]+))?$").unwrap(),
        startup_switch: saved_idx.is_some(),
        sys_seen: 0,
        voice_ui_at: std::time::Instant::now(),
        sys_expect: None,
        panel_lang: HashMap::new(),
        re_keymap: Regex::new(r"^([a-zA-Z][a-zA-Z0-9]*)(?:\(([^)]+)\))?$").unwrap(),
    };

    backend.active_layout = backend.add_new_keymap(maybe_keymap.as_ref(), app)?;

    Ok(OverlayWindowConfig {
        name: KEYBOARD_NAME.into(),
        category: OverlayCategory::Keyboard,
        default_state: OverlayWindowState {
            grabbable: true,
            // in front of the hands: below the gaze line, at arm's length, tilted up to her
            positioning: Positioning::Floating,
            interactable: true,
            curvature: none_if_0(app.session.config.default_curvature),
            alpha: app.session.config.default_opacity,
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::ONE * width,
                Quat::from_rotation_x(-35f32.to_radians()),
                vec3(0.0, -0.5, -0.55),
            ),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    })
}

const fn alt_modifier_to_key(m: AltModifier) -> KeyModifier {
    match m {
        AltModifier::Shift => SHIFT,
        AltModifier::Ctrl => CTRL,
        AltModifier::Alt => ALT,
        AltModifier::Super => SUPER,
        AltModifier::AltGr => ALTGR,
        _ => 0,
    }
}

new_key_type! {
    struct KeyboardPanelKey;
}

struct KeyboardBackend {
    layout_panels: SlotMap<KeyboardPanelKey, GuiPanel<KeyboardState>>,
    layout_ids: HashMap<String, KeyboardPanelKey>,
    active_layout: KeyboardPanelKey,
    default_state: KeyboardState,
    wlx_layout: layout::Layout,
    wayland: bool,
    re_fcitx: Regex,
    re_keymap: Regex,
    /// the first (restored) layout switch must not skip to the next layout when it is the one in use
    startup_switch: bool,
    /// version of the system layout picture already applied
    sys_seen: u64,
    voice_ui_at: std::time::Instant,
    /// a switch we asked the system for: do not take the stale answer for a change made elsewhere
    sys_expect: Option<(usize, std::time::Instant)>,
    panel_lang: HashMap<KeyboardPanelKey, &'static str>,
}

impl KeyboardBackend {
    fn add_new_keymap(
        &mut self,
        keymap: Option<&XkbKeymap>,
        app: &mut AppState,
    ) -> anyhow::Result<KeyboardPanelKey> {
        let panel =
            create_keyboard_panel(app, keymap, self.default_state.take(), &self.wlx_layout)?;

        let id = self.layout_panels.insert(panel);
        let lang = lang_of(keymap.and_then(|k| k.get_name()).unwrap_or(""));
        self.panel_lang.insert(id, lang);
        if let Some(p) = self.layout_panels.get_mut(id) {
            p.state.lang = lang;
        }
        if let Some(layout_name) = keymap.and_then(|k| k.get_name()) {
            self.layout_ids.insert(layout_name.into(), id);
        } else {
            log::error!("XKB keymap without a layout!");
        }
        Ok(id)
    }

    fn switch_keymap(&mut self, keymap: &XkbKeymap, app: &mut AppState) -> anyhow::Result<bool> {
        if !self.wlx_layout.auto_labels.unwrap_or(true) {
            return Ok(false);
        }

        let Some(layout_name) = keymap.get_name() else {
            log::error!("XKB keymap without a layout!");
            return Ok(false);
        };

        if let Some(new_key) = self.layout_ids.get(layout_name) {
            if self.active_layout.eq(new_key) {
                return Ok(false);
            }
            self.internal_switch_keymap(*new_key);
        } else {
            let new_key = self.add_new_keymap(Some(keymap), app)?;
            self.internal_switch_keymap(new_key);
        }
        app.tasks
            .enqueue(TaskType::Overlay(OverlayTask::GlobalChange(
                GlobalChange::Keyboard,
            )));
        Ok(true)
    }

    /// The top strip changed: build the panel again (state, language and typed word are carried over)
    fn rebuild_panels(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        let (metas, visible) = self.panel().state.overlay_list.last_state();
        let keymap = self.get_effective_keymap().ok();
        let old: Vec<KeyboardPanelKey> = self.layout_panels.keys().collect();
        self.layout_ids.clear();
        let new_key = self.add_new_keymap(keymap.as_ref(), app)?;
        self.internal_switch_keymap(new_key);
        for k in old {
            if k != new_key {
                self.layout_panels.remove(k);
                self.panel_lang.remove(&k);
            }
        }
        let panel = self.panel();
        if !panel.initialized {
            panel.init(app)?;
        }
        if let Some(m) = metas {
            let _ = panel.notify(app, crate::windowing::backend::OverlayEventData::OverlaysChanged(m));
        }
        if let Some(v) = visible {
            let _ = panel.notify(app, crate::windowing::backend::OverlayEventData::VisibleOverlaysChanged(v));
        }
        panel.push_event(
            app,
            &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
        );
        Ok(())
    }

    fn internal_switch_keymap(&mut self, new_key: KeyboardPanelKey) {
        let state_from = self
            .layout_panels
            .get_mut(self.active_layout)
            .unwrap()
            .state
            .take();

        self.active_layout = new_key;

        let lang = self.panel_lang.get(&new_key).copied().unwrap_or("en");
        let st = &mut self.layout_panels.get_mut(self.active_layout).unwrap().state;
        *st = state_from;
        st.lang = lang;
        st.word.clear();
        word_changed(st);
    }

    fn get_effective_keymap(&mut self) -> anyhow::Result<XkbKeymap> {
        fn get_system_keymap(wayland: bool) -> anyhow::Result<XkbKeymap> {
            if wayland {
                get_keymap_wl()
            } else {
                get_keymap_x11()
            }
        }

        let Ok(fcitx_layout) = DbusConnector::fcitx_keymap()
            .context("Could not keymap via fcitx5, falling back to wayland")
            .inspect_err(|e| log::info!("{e:?}"))
        else {
            return get_system_keymap(self.wayland);
        };

        if let Some(captures) = self.re_fcitx.captures(&fcitx_layout) {
            XkbKeymap::from_layout_variant(
                captures.get(1).map_or("", |g| g.as_str()),
                captures.get(2).map_or("", |g| g.as_str()),
            )
            .context("layout/variant is invalid")
        } else if SYSTEM_LAYOUT_ALIASES.contains(&fcitx_layout.as_str()) {
            log::debug!("{fcitx_layout} is an IME, switching to system layout.");
            get_system_keymap(self.wayland)
        } else {
            log::warn!("Unknown layout or IME '{fcitx_layout}', using system layout");
            get_system_keymap(self.wayland)
        }
    }

    fn switch_keymap_by_name(
        &mut self,
        keymap_name: &str,
        app: &mut AppState,
    ) -> anyhow::Result<bool> {
        let Some(captures) = self.re_keymap.captures(keymap_name) else {
            anyhow::bail!("invalid layout name for keymap switch: {keymap_name}");
        };
        let layout = captures.get(1).map_or("", |g| g.as_str());
        let variant = captures.get(2).map_or("", |g| g.as_str());
        let keymap = XkbKeymap::from_layout_variant(layout, variant)
            .context("invalid layout/variant for keymap switch")?;
        app.hid_provider
            .keymap_changed(app.wvr_server.as_mut(), &keymap);
        self.switch_keymap(&keymap, app)
    }

    fn get_initial_keymap(app: &AppState) -> anyhow::Result<XkbKeymap> {
        fn get_system_keymap(wayland: bool) -> anyhow::Result<XkbKeymap> {
            if wayland {
                get_keymap_wl()
            } else {
                get_keymap_x11()
            }
        }

        let Ok(fcitx_layout) = DbusConnector::fcitx_keymap()
            .context("Could not keymap via fcitx5, falling back to wayland")
            .inspect_err(|e| log::info!("{e:?}"))
        else {
            return get_system_keymap(app.feats.desktop_backend.is_wayland());
        };

        let re = Regex::new(r"^keyboard-([^-]+)(?:-([^-]+))?$").unwrap();
        if let Some(captures) = re.captures(&fcitx_layout) {
            XkbKeymap::from_layout_variant(
                captures.get(1).map_or("", |g| g.as_str()),
                captures.get(2).map_or("", |g| g.as_str()),
            )
            .context("layout/variant is invalid")
        } else if SYSTEM_LAYOUT_ALIASES.contains(&fcitx_layout.as_str()) {
            log::debug!("{fcitx_layout} is an IME, switching to system layout.");
            get_system_keymap(app.feats.desktop_backend.is_wayland())
        } else {
            log::warn!("Unknown layout or IME '{fcitx_layout}', using system layout");
            get_system_keymap(app.feats.desktop_backend.is_wayland())
        }
    }

    fn auto_switch_keymap(&mut self, app: &mut AppState) -> anyhow::Result<bool> {
        let keymap = self.get_effective_keymap()?;
        app.hid_provider
            .keymap_changed(app.wvr_server.as_mut(), &keymap);
        self.switch_keymap(&keymap, app)
    }

    fn panel(&mut self) -> &mut GuiPanel<KeyboardState> {
        self.layout_panels.get_mut(self.active_layout).unwrap() // want panic
    }
}

impl OverlayBackend for KeyboardBackend {
    fn init(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel().init(app)
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        {
            let timed_out = SUPER_SINCE
                .lock()
                .unwrap()
                .is_some_and(|t| t.elapsed() >= SUPER_TIMEOUT);
            let st = &mut self.panel().state;
            if timed_out && st.modifiers & SUPER != 0 {
                let m = st.modifiers & !SUPER;
                release_super_quiet(app, m);
            }
            let st = &mut self.panel().state;
            if SUPER_RELEASED.swap(false, Ordering::Relaxed) {
                st.modifiers &= !SUPER;
                self.panel().push_event(
                    app,
                    &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
                );
            }
        }
        if CHAT_OFF.swap(false, Ordering::Relaxed) && self.panel().state.chat_mode {
            self.panel().state.chat_mode = false;
            if !self.panel().state.chat_text.is_empty() {
                chat_typing(app, false);
            }
            self.panel().push_event(
                app,
                &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
            );
        }
        // a different Whisper model file exists online: tell, never download on its own
        if model_update::UPDATE_AVAILABLE.swap(false, Ordering::Relaxed) {
            Toast::new(
                ToastTopic::System,
                Some(Translation::from_raw_text("Розпізнавання мови")),
                Translation::from_raw_text("Є нова версія моделі Whisper. Нічого не завантажено — скажи Claude «онови модель», якщо хочеш."),
            )
            .with_timeout(12.)
            .submit(app);
        }
        // speech from Whisper
        if self.panel().state.voice != VoiceState::Idle {
            let since = self.panel().state.voice_since;
            let mut changed = false;
            if self.panel().state.voice == VoiceState::Recording {
                let level = app.whisper_sst.as_ref().map_or(0.0, crate::subsystem::whisper_stt::WhisperStt::level);
                let silence_ms = app.session.config.voice_silence_s.clamp(1.0, 6.0) * 1000.0;
                let kb = &mut self.panel().state;
                kb.voice_level = level;
                if level > 0.04 {
                    kb.voice_heard = true;
                    kb.voice_quiet_since = None;
                } else if kb.voice_heard && level < 0.02 && kb.voice_quiet_since.is_none() {
                    kb.voice_quiet_since = Some(std::time::Instant::now());
                }
                let elapsed = since.map_or(0, |t| t.elapsed().as_secs());
                let stop = if kb.voice_pressed.is_none()
                    && kb.voice_quiet_since.is_some_and(|t| t.elapsed().as_millis() as f32 > silence_ms)
                {
                    log::info!("Voice: the speech ended, stopping");
                    true
                } else if !kb.voice_heard && elapsed >= 10 {
                    log::warn!("Voice: no sound from the microphone for 10 s, stopping");
                    true
                } else {
                    elapsed > 35
                };
                if stop {
                    voice_stop(app, &mut self.panel().state);
                }
                changed = true;
                if self.voice_ui_at.elapsed().as_millis() < 90 && !stop {
                    changed = false;
                } else {
                    self.voice_ui_at = std::time::Instant::now();
                }
            }
            if let Some(w) = app.whisper_sst.as_mut()
                && self.panel().state.voice == VoiceState::Processing
                && let Some(res) = w.take_result()
            {
                let kb = &mut self.panel().state;
                kb.voice = VoiceState::Idle;
                match res {
                    Ok(text) if !text.trim().is_empty() => {
                        log::info!("Voice: text for the keyboard: {text:?}");
                        voice_result(kb, &text);
                        if !kb.chat_mode
                            && let Some(t) = kb.voice_text.take()
                        {
                            paste_text(app, kb, t.trim());
                            kb.word.clear();
                            word_changed(kb);
                        }
                    }
                    Ok(_) if !kb.voice_heard => {
                        kb.voice_note = Some("Мікрофон не чує звуку — перевір, що він увімкнений і не заглушений".into());
                    }
                    Ok(_) => {
                        kb.voice_note = Some("Звук був, але слів не розібрала — скажи ще раз, трохи довше".into());
                    }
                    Err(e) => {
                        log::error!("Voice: recognition failed: {e}");
                        kb.voice_note = Some(format!("Помилка розпізнавання: {e}"));
                    }
                }
                changed = true;
            } else if self.panel().state.voice == VoiceState::Processing
                && since.is_some_and(|t| t.elapsed().as_secs() > 90)
            {
                let kb = &mut self.panel().state;
                kb.voice = VoiceState::Idle;
                kb.voice_note = Some("Розпізнавання зависло — спробуй ще раз".into());
                changed = true;
            }
            if changed {
                self.panel().push_event(
                    app,
                    &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
                );
            }
        }
        clip::start();
        {
            static TOPBAR_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let tv = wlx_common::topbar::version();
            let seen = TOPBAR_SEEN.swap(tv, Ordering::Relaxed);
            if seen != 0 && seen != tv {
                if let Err(e) = self.rebuild_panels(app) {
                    log::warn!("keyboard top strip rebuild: {e:?}");
                }
            }
        }
        repeat_tick(app);
        {
            // the number of the current desktop, refreshed every two seconds while the keyboard is shown
            static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
            let mut last = LAST.lock().unwrap();
            desk_watch_start();
            if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(10)) {
                *last = Some(std::time::Instant::now());
                desk_run(None);
            }
        }
        let dv = DESK_VER.load(Ordering::Relaxed);
        if dv != DESK_SEEN.swap(dv, Ordering::Relaxed) {
            self.panel().push_event(
                app,
                &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
            );
        }
        let cv = clip::version();
        if cv != CLIP_SEEN.swap(cv, Ordering::Relaxed) {
            self.panel().push_event(
                app,
                &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
            );
        }
        // fresh suggestions from the background thread
        let ver = suggest::engine().version();
        if ver != self.panel().state.seen_version {
            self.panel().state.seen_version = ver;
            let w = self.panel().state.word.clone();
            self.panel().state.suggestions = suggest::engine().result_for(&w);
            self.panel().push_event(
                app,
                &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
            );
        }
        while KEYMAP_CHANGE.swap(false, Ordering::Relaxed) {
            if self
                .auto_switch_keymap(app)
                .inspect_err(|e| log::warn!("{e:?}"))
                .unwrap_or(false)
            {
                let panel = self.panel();
                if !panel.initialized {
                    panel.init(app)?;
                }
                panel.push_event(
                    app,
                    &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
                );
                return Ok(match panel.should_render(app)? {
                    ShouldRender::Should | ShouldRender::Can => ShouldRender::Should,
                    ShouldRender::Unable => ShouldRender::Unable,
                });
            }
        }

        // the system's layouts: a language added / removed, or the physical keyboard switched
        if let Some((ver, sys)) = syslayouts::snapshot()
            && ver != self.sys_seen
        {
            self.sys_seen = ver;
            let st = &mut self.panel().state;
            let list: Vec<Arc<str>> = sys.layouts.iter().map(|l| Arc::<str>::from(l.as_str())).collect();
            if !list.is_empty() && list != st.keymap_switch_layouts {
                log::info!("Keyboard languages from the system: {:?}", sys.layouts);
                for l in &sys.layouts {
                    suggest::engine().want(lang_of(l));
                }
                st.keymap_switch_layouts = list;
                if st.keymap_switch_index >= st.keymap_switch_layouts.len() {
                    st.keymap_switch_index = 0;
                    st.keymap_switch_pending = true;
                }
            }
            let waiting = self
                .sys_expect
                .is_some_and(|(i, t)| t.elapsed().as_millis() < 1500 && sys.current != Some(i));
            if sys.current == self.sys_expect.map(|e| e.0) || !waiting {
                self.sys_expect = None;
            }
            let st = &mut self.panel().state;
            if !waiting
                && let Some(c) = sys.current
                && c < st.keymap_switch_layouts.len()
                && c != st.keymap_switch_index
            {
                log::info!("The system switched the layout to #{c}");
                st.keymap_switch_index = c;
                st.keymap_switch_pending = true;
            }
        }

        if self.panel().state.keymap_switch_pending {
            self.panel().state.keymap_switch_pending = false;
            let layouts = self.panel().state.keymap_switch_layouts.clone();
            let mut switched = false;
            let retry = !std::mem::take(&mut self.startup_switch);
            // the layout in use may already be the next one: then go on to the following
            for _ in 0..layouts.len().max(1) {
                let index = self.panel().state.keymap_switch_index;
                let r = self
                    .switch_keymap_by_name(&layouts[index], app)
                    .inspect_err(|e| log::warn!("{e:?}"));
                if let Ok(true) = r {
                    switched = true;
                    let _ = std::fs::write(layout_file(), &*layouts[index]);
                    if syslayouts::snapshot().is_some_and(|(_, s)| s.current != Some(index)) {
                        self.sys_expect = Some((index, std::time::Instant::now()));
                        syslayouts::set_current(index);
                    }
                    break;
                }
                if !retry || r.is_err() || layouts.len() < 2 {
                    break;
                }
                let n = (index + 1) % layouts.len();
                self.panel().state.keymap_switch_index = n;
            }
            if switched {
                let panel = self.panel();
                if !panel.initialized {
                    panel.init(app)?;
                }
                panel.push_event(
                    app,
                    &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
                );
                return Ok(match panel.should_render(app)? {
                    ShouldRender::Should | ShouldRender::Can => ShouldRender::Should,
                    ShouldRender::Unable => ShouldRender::Unable,
                });
            }
        }

        self.panel().should_render(app)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        self.panel().render(app, rdr)
    }
    fn frame_meta(&mut self) -> Option<FrameMeta> {
        self.panel().frame_meta()
    }
    fn pause(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel().state.modifiers = 0;
        self.panel().state.caps = false;
        self.panel().state.ctrl_lock = false;
        app.hid_provider
            .set_modifiers_routed(app.wvr_server.as_mut(), 0);
        KB_MODS.store(0, Ordering::Relaxed);
        *SUPER_SINCE.lock().unwrap() = None;
        self.panel().pause(app)
    }
    fn resume(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel().resume(app)?;
        self.panel().push_event(
            app,
            &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
        );
        Ok(())
    }

    fn notify(&mut self, app: &mut AppState, event_data: OverlayEventData) -> anyhow::Result<()> {
        self.panel().notify(app, event_data)
    }

    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        self.panel().on_pointer(app, hit, pressed);
        self.panel().push_event(
            app,
            &wgui::event::Event::InternalStateChange(InternalStateChangeEvent { metadata: 0 }),
        );
    }
    fn on_scroll(&mut self, app: &mut AppState, hit: &PointerHit, delta: WheelDelta) {
        self.panel().on_scroll(app, hit, delta);
    }
    fn on_left(&mut self, app: &mut AppState, pointer: usize) {
        self.panel().on_left(app, pointer);
    }
    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        self.panel().on_hover(app, hit)
    }
    fn get_interaction_transform(&mut self) -> Option<glam::Affine2> {
        self.panel().get_interaction_transform()
    }
    fn get_attrib(&self, _attrib: BackendAttrib) -> Option<BackendAttribValue> {
        None
    }
    fn set_attrib(&mut self, _app: &mut AppState, _value: BackendAttribValue) -> bool {
        false
    }
}

struct KeyboardState {
    modifiers: KeyModifier,
    alt_modifier: KeyModifier,
    processes: Vec<Child>,
    overlay_list: OverlayList,
    set_list: SetList,
    clock_12h: bool,
    keymap_switch_layouts: Vec<Arc<str>>,
    keymap_switch_index: usize,
    keymap_switch_pending: bool,
    /// VRChat chat mode: keys build `chat_text` instead of going to the system
    chat_mode: bool,
    chat_text: String,
    /// the word being typed and what is suggested for it
    word: String,
    suggestions: Vec<String>,
    lang: &'static str,
    seen_version: u64,
    voice: VoiceState,
    voice_since: Option<std::time::Instant>,
    /// loudness of the microphone while recording (0..1)
    voice_level: f32,
    /// what went wrong / what was heard, shown instead of the hint
    voice_note: Option<String>,
    /// set while the voice key is held down (a long hold = push to talk, a tap = toggle)
    voice_pressed: Option<std::time::Instant>,
    voice_heard: bool,
    voice_quiet_since: Option<std::time::Instant>,
    /// recognized speech waiting to be corrected and pasted (system mode)
    voice_text: Option<String>,
    clipboard_provider: Option<Box<dyn ClipboardProvider>>,
    /// Caps Lock (double tap on Shift): Shift stays held until tapped again
    caps: bool,
    last_shift_tap: Option<std::time::Instant>,
    /// Ctrl locked by a double tap: stays held over several keys until tapped again
    ctrl_lock: bool,
    last_ctrl_tap: Option<std::time::Instant>,
}

macro_rules! take_and_leave_default {
    ($what:expr) => {{
        let mut x = Default::default();
        std::mem::swap(&mut x, $what);
        x
    }};
}

impl KeyboardState {
    fn take(&mut self) -> Self {
        Self {
            modifiers: self.modifiers,
            alt_modifier: self.alt_modifier,
            processes: take_and_leave_default!(&mut self.processes),
            overlay_list: OverlayList::default(),
            set_list: SetList::default(),
            clock_12h: self.clock_12h,
            keymap_switch_layouts: self.keymap_switch_layouts.clone(),
            keymap_switch_index: self.keymap_switch_index,
            keymap_switch_pending: false,
            caps: self.caps,
            last_shift_tap: self.last_shift_tap,
            ctrl_lock: self.ctrl_lock,
            last_ctrl_tap: self.last_ctrl_tap,
            chat_mode: self.chat_mode,
            chat_text: std::mem::take(&mut self.chat_text),
            word: std::mem::take(&mut self.word),
            suggestions: std::mem::take(&mut self.suggestions),
            lang: self.lang,
            seen_version: self.seen_version,
            voice: self.voice,
            voice_since: self.voice_since,
            voice_level: self.voice_level,
            voice_note: self.voice_note.take(),
            voice_pressed: self.voice_pressed,
            voice_heard: self.voice_heard,
            voice_quiet_since: self.voice_quiet_since,
            voice_text: self.voice_text.take(),
            clipboard_provider: self.clipboard_provider.take(),
        }
    }
}

fn play_key_click(app: &mut AppState) {
    if app.session.config.keyboard_sound_enabled {
        app.audio_sample_player
            .play_sample(&mut app.audio_system, "key_click");
    }
}

struct ChildWidget {
    id: WidgetID,
    base_color: WguiColor,
}

struct KeyState {
    button_state: KeyButtonData,
    color: WguiColor,
    color2: WguiColor,
    base_border_color: WguiColor,
    cur_border_color: Cell<WguiColor>,
    border: f32,
    drawn_state: Cell<bool>,
    labels: SmallVec<[ChildWidget; 3]>,
    sprites: SmallVec<[ChildWidget; 1]>,
    /// (lower, upper) label of a letter key
    case_pair: Option<(String, String)>,
    /// characters for the VRChat chat (normal, shifted)
    chat_chars: Option<(String, String)>,
    shown_text: std::cell::RefCell<String>,
    /// every character the keyboard can type: (key, needs Shift) - for applying a suggestion
    char_map: Rc<std::cell::RefCell<HashMap<char, (VirtualKey, bool)>>>,
    shown_upper: Cell<bool>,
    /// 0 off, 1 one-shot, 2 caps (what the Shift icon shows)
    shown_shift: Cell<u8>,
}

#[derive(Debug)]
enum KeyButtonData {
    Key {
        vk: VirtualKey,
        pressed: Cell<bool>,
    },
    Modifier {
        modifier: KeyModifier,
        sticky: Cell<bool>,
    },
    Macro {
        verbs: Vec<(VirtualKey, bool)>,
    },
    Exec {
        program: String,
        args: Vec<String>,
        release_program: Option<String>,
        release_args: Vec<String>,
    },
    KeymapSwitch {
        layouts: Vec<Arc<str>>,
    },
    Chat(ChatKind),
    /// 0..2 = a suggestion, 3 = "add the word to my dictionary"
    Suggest(usize),
    /// 0..4 = a clipboard history entry (right click deletes it), 99 = clear the history
    Clip(usize),
    /// the «Стіл» mode key
    DeskMode,
    /// opens the clipboard / symbols / emoji panel
    Tools,
    /// push to talk (Whisper)
    Voice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceState {
    Idle,
    Recording,
    Processing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatKind {
    Toggle,
    Text,
    Clear,
}


fn is_word_char(c: &str) -> bool {
    let mut it = c.chars();
    match (it.next(), it.next()) {
        (Some(ch), None) => ch.is_alphabetic() || matches!(ch, '\'' | '\u{2BC}' | '\u{2019}'),
        _ => false,
    }
}

/// The word at the end of the typed text
fn trailing_word(text: &str) -> String {
    let rev: String = text
        .chars()
        .rev()
        .take_while(|c| is_word_char(&c.to_string()))
        .collect();
    rev.chars().rev().collect()
}

/// The word buffer changed: ask the suggestion thread (not on the render thread)
fn word_changed(kb: &mut KeyboardState) {
    kb.suggestions.clear();
    suggest::engine().query(kb.lang, &kb.word);
}

/// What a key types now (letters follow Shift / Caps, symbols follow Shift)
fn typed_char(key: &KeyState, kb: &KeyboardState, button: MouseButtonEvent) -> Option<String> {
    let is_letter = key.case_pair.is_some();
    let shift = (kb.modifiers & SHIFT != 0 && (!kb.caps || is_letter))
        || matches!(button.index, MouseButtonIndex::Right);
    key.chat_chars
        .as_ref()
        .map(|(a, b)| if shift { b.clone() } else { a.clone() })
}

/// Keeps the word buffer in step with a key that goes to the system
fn track_system_key(kb: &mut KeyboardState, key: &KeyState, vk: VirtualKey, button: MouseButtonEvent) {
    let before = kb.word.clone();
    if kb.modifiers & (CTRL | ALT | SUPER) != 0 {
        kb.word.clear();
    } else {
        match vk {
            VirtualKey::BackSpace => {
                kb.word.pop();
            }
            VirtualKey::Space | VirtualKey::Return | VirtualKey::KP_Enter | VirtualKey::Tab | VirtualKey::Escape => {
                kb.word.clear();
            }
            _ => match typed_char(key, kb, button) {
                Some(c) if is_word_char(&c) => kb.word.push_str(&c),
                _ => kb.word.clear(),
            },
        }
    }
    if kb.word != before {
        word_changed(kb);
    }
}

fn tap_key(app: &mut AppState, vk: VirtualKey, shift: bool) {
    app.hid_provider
        .set_modifiers_routed(app.wvr_server.as_mut(), if shift { SHIFT } else { 0 });
    app.hid_provider.send_key_routed(app.wvr_server.as_mut(), vk, true);
    app.hid_provider.send_key_routed(app.wvr_server.as_mut(), vk, false);
}

/// A suggestion was tapped: the word being typed is replaced by it (and a space follows)
fn apply_suggestion(app: &mut AppState, key: &KeyState, kb: &mut KeyboardState, new: &str) {
    if kb.chat_mode {
        for _ in 0..kb.word.chars().count() {
            kb.chat_text.pop();
        }
        kb.chat_text.push_str(new);
        kb.chat_text.push(' ');
    } else if let Some(t) = kb.voice_text.as_mut() {
        for _ in 0..kb.word.chars().count() {
            t.pop();
        }
        t.push_str(new);
        t.push(' ');
    } else {
        for _ in 0..kb.word.chars().count() {
            tap_key(app, VirtualKey::BackSpace, false);
        }
        for ch in new.chars() {
            if let Some((vk, shift)) = key.char_map.borrow().get(&ch).copied() {
                tap_key(app, vk, shift);
            }
        }
        tap_key(app, VirtualKey::Space, false);
        app.hid_provider
            .set_modifiers_routed(app.wvr_server.as_mut(), kb.modifiers);
    }
    kb.word.clear();
    word_changed(kb);
}


/// Recognized speech is typed into the system: through the clipboard and Ctrl+V
fn paste_text(app: &mut AppState, kb: &mut KeyboardState, text: &str) {
    use crate::subsystem::input::InputFocus;
    let ok = match app.hid_provider.get_input_focus() {
        InputFocus::WayVR => {
            if let Some(wvr) = app.wvr_server.as_mut() {
                wvr.set_clipboard(text);
                true
            } else {
                false
            }
        }
        InputFocus::PhysicalScreen => kb.clipboard_provider.as_mut().is_some_and(|c| {
            c.set_clipboard_utf8(text);
            true
        }),
    };
    if ok {
        for (vk, down) in [
            (VirtualKey::LCtrl, true),
            (VirtualKey::V, true),
            (VirtualKey::V, false),
            (VirtualKey::LCtrl, false),
        ] {
            app.hid_provider.send_key_routed(app.wvr_server.as_mut(), vk, down);
        }
    }
}

/// Keys edit the recognized text before it is pasted
fn compose_key(app: &mut AppState, key: &KeyState, kb: &mut KeyboardState, vk: VirtualKey, button: MouseButtonEvent) {
    let Some(mut text) = kb.voice_text.take() else {
        return;
    };
    match vk {
        VirtualKey::BackSpace => {
            text.pop();
        }
        VirtualKey::Return | VirtualKey::KP_Enter => {
            if !text.trim().is_empty() {
                paste_text(app, kb, text.trim());
            }
            kb.word.clear();
            word_changed(kb);
            return; // voice_text stays None: done
        }
        VirtualKey::Escape => {
            kb.word.clear();
            word_changed(kb);
            return;
        }
        VirtualKey::Space => text.push(' '),
        _ => {
            if let Some(c) = typed_char(key, kb, button) {
                text.push_str(&c);
            }
        }
    }
    let w = trailing_word(&text);
    kb.voice_text = Some(text);
    if w != kb.word {
        kb.word = w;
        word_changed(kb);
    }
}

/// Speech arrived from Whisper
fn voice_stop(app: &mut AppState, kb: &mut KeyboardState) {
    app.audio_sample_player
        .play_sample(&mut app.audio_system, "input_ungrab");
    if let Some(w) = app.whisper_sst.as_mut() {
        let _ = w.ptt_end();
    }
    log::info!("Voice: recording stopped, recognising (heard sound: {})", kb.voice_heard);
    kb.voice = VoiceState::Processing;
    kb.voice_since = Some(std::time::Instant::now());
    kb.voice_pressed = None;
}

fn voice_result(kb: &mut KeyboardState, text: &str) {
    let t = text.trim();
    if t.is_empty() {
        return;
    }
    if kb.chat_mode {
        if !kb.chat_text.is_empty() && !kb.chat_text.ends_with(' ') {
            kb.chat_text.push(' ');
        }
        kb.chat_text.push_str(t);
        let cut: String = kb.chat_text.chars().take(CHAT_MAX).collect();
        kb.chat_text = cut;
        kb.word = trailing_word(&kb.chat_text);
    } else {
        kb.voice_text = Some(t.to_string());
        kb.word = trailing_word(t);
    }
    word_changed(kb);
}

/// Sends the held modifiers to the system (not in chat mode: nothing may reach the game)
fn sync_mods(app: &mut AppState, keyboard: &KeyboardState) {
    if keyboard.chat_mode || keyboard.voice_text.is_some() {
        return;
    }
    app.hid_provider
        .set_modifiers_routed(app.wvr_server.as_mut(), keyboard.modifiers);
    KB_MODS.store(keyboard.modifiers, Ordering::Relaxed);
    let mut since = SUPER_SINCE.lock().unwrap();
    if keyboard.modifiers & SUPER == 0 {
        *since = None;
    } else if since.is_none() {
        *since = Some(std::time::Instant::now());
    }
}

/// VRChat chat: append / erase / send
fn chat_key(app: &mut AppState, key: &KeyState, kb: &mut KeyboardState, vk: VirtualKey, button: MouseButtonEvent) {
    let was_empty = kb.chat_text.is_empty();
    let is_letter = key.case_pair.is_some();
    let shift = (kb.modifiers & SHIFT != 0 && (!kb.caps || is_letter))
        || matches!(button.index, MouseButtonIndex::Right);
    match vk {
        VirtualKey::BackSpace => {
            if kb.chat_text.is_empty() {
                // nothing left to erase: clear the already sent message from the chatbox
                #[cfg(feature = "osc")]
                if let Some(s) = app.osc_sender.as_ref() {
                    let _ = s.send_message(
                        "/chatbox/input".into(),
                        vec![rosc::OscType::String(String::new()), rosc::OscType::Bool(true)],
                    );
                }
            }
            kb.chat_text.pop();
        }
        VirtualKey::Return | VirtualKey::KP_Enter => {
            chat_send(app, kb);
            return;
        }
        VirtualKey::Space => {
            if kb.chat_text.chars().count() < CHAT_MAX {
                kb.chat_text.push(' ');
            }
        }
        _ => {
            if let Some((a, b)) = &key.chat_chars
                && kb.chat_text.chars().count() < CHAT_MAX
            {
                kb.chat_text.push_str(if shift { b } else { a });
            }
        }
    }
    if was_empty != kb.chat_text.is_empty() {
        chat_typing(app, !kb.chat_text.is_empty());
    }
    let w = trailing_word(&kb.chat_text);
    if w != kb.word {
        kb.word = w;
        word_changed(kb);
    }
}

const CHAT_MAX: usize = 144;

fn chat_typing(app: &mut AppState, typing: bool) {
    #[cfg(feature = "osc")]
    if let Some(s) = app.osc_sender.as_ref() {
        let _ = s.send_message("/chatbox/typing".into(), vec![rosc::OscType::Bool(typing)]);
    }
    #[cfg(not(feature = "osc"))]
    let _ = (app, typing);
}

fn chat_send(app: &mut AppState, kb: &mut KeyboardState) {
    let text: String = kb.chat_text.trim().chars().take(CHAT_MAX).collect();
    if text.is_empty() {
        return;
    }
    #[cfg(feature = "osc")]
    {
        let ok = app.osc_sender.as_ref().is_some_and(|s| {
            s.send_message(
                "/chatbox/input".into(),
                vec![rosc::OscType::String(text), rosc::OscType::Bool(true)],
            )
            .is_ok()
        });
        if !ok {
            Toast::new(
                ToastTopic::System,
                Some(Translation::from_raw_text("Чат VRChat")),
                Translation::from_raw_text("Не вдалося надіслати (OSC недоступний)"),
            )
            .with_timeout(4.)
            .submit(app);
            return;
        }
    }
    chat_typing(app, false);
    kb.chat_text.clear();
    kb.word.clear();
    word_changed(kb);
}

fn handle_press(
    app: &mut AppState,
    key: &KeyState,
    keyboard: &mut KeyboardState,
    button: MouseButtonEvent,
) {
    if let Some(hand) = button.device.to_index() {
        // a key press buzzes harder than hovering it; latching a modifier buzzes longest
        let sticky = matches!(key.button_state, KeyButtonData::Modifier { .. });
        crate::backend::input::pulse(
            app,
            hand,
            if sticky { crate::backend::input::Pulse::Sticky } else { crate::backend::input::Pulse::Key },
        );
    }
    match &key.button_state {
        KeyButtonData::Key { vk, pressed } if !keyboard.chat_mode && keyboard.voice_text.is_some() => {
            compose_key(app, key, keyboard, *vk, button);
            pressed.set(true);
            play_key_click(app);
        }
        KeyButtonData::Voice => {
            match keyboard.voice {
                // a second tap stops the recording
                VoiceState::Recording => voice_stop(app, keyboard),
                VoiceState::Idle if crate::overlays::whisper::ensure_whisper(app) => {
                    let lang = keyboard.lang;
                    if let Some(w) = app.whisper_sst.as_mut() {
                        w.set_language(lang);
                        match w.ptt_start() {
                            Ok(_progress) => {
                                log::info!("Voice: recording started (language {lang})");
                                keyboard.voice = VoiceState::Recording;
                                app.audio_sample_player.play_sample(&mut app.audio_system, "input_grab");
                                keyboard.voice_since = Some(std::time::Instant::now());
                                keyboard.voice_pressed = Some(std::time::Instant::now());
                                keyboard.voice_heard = false;
                                keyboard.voice_quiet_since = None;
                                keyboard.voice_level = 0.0;
                                keyboard.voice_note = None;
                            }
                            Err(e) => {
                                log::error!("Could not start Whisper transcription: {e:?}");
                                keyboard.voice_note = Some(format!("Не вдалося увімкнути мікрофон: {e}"));
                            }
                        }
                    }
                }
                _ => {}
            }
            play_key_click(app);
        }
        KeyButtonData::Key { vk, pressed } if keyboard.chat_mode => {
            chat_key(app, key, keyboard, *vk, button);
            pressed.set(true);
            play_key_click(app);
        }
        KeyButtonData::Suggest(idx) => {
            if *idx == 3 {
                if !keyboard.word.is_empty() {
                    suggest::engine().add_user_word(&keyboard.word);
                    Toast::new(
                        ToastTopic::System,
                        Some(Translation::from_raw_text("Словник")),
                        Translation::from_raw_text(&format!("Додано: {}", keyboard.word)),
                    )
                    .with_timeout(2.)
                    .submit(app);
                    word_changed(keyboard);
                }
            } else if let Some(new) = keyboard.suggestions.get(*idx).cloned() {
                apply_suggestion(app, key, keyboard, &new);
            }
            play_key_click(app);
        }
        KeyButtonData::Tools => {
            app.tasks
                .enqueue(crate::backend::task::TaskType::Overlay(
                    crate::backend::task::OverlayTask::ToggleOverlay(
                        crate::windowing::OverlaySelector::Name(crate::overlays::tools::TOOLS_NAME.into()),
                        crate::backend::task::ToggleMode::Toggle,
                    ),
                ));
            play_key_click(app);
        }
        KeyButtonData::DeskMode => {
            let on = !DESK_ON.load(Ordering::Relaxed);
            DESK_ON.store(on, Ordering::Relaxed);
            if on {
                desk_run(None);
            }
            DESK_VER.fetch_add(1, Ordering::Relaxed);
            play_key_click(app);
        }
        KeyButtonData::Key { vk, pressed }
            if DESK_ON.load(Ordering::Relaxed)
                && matches!(vk, VirtualKey::Left | VirtualKey::Right | VirtualKey::Up) =>
        {
            match vk {
                VirtualKey::Left => desk_run(Some("prev")),
                VirtualKey::Right => desk_run(Some("next")),
                _ => desk_overview(),
            }
            pressed.set(true);
            play_key_click(app);
        }
        KeyButtonData::Clip(idx) => {
            if *idx == 99 {
                clip::clear();
            } else if matches!(button.index, wgui::event::MouseButtonIndex::Right) {
                clip::remove(*idx);
            } else if let Some(text) = clip::get(*idx) {
                paste_text(app, keyboard, &text);
            }
            play_key_click(app);
        }
        KeyButtonData::Chat(kind) => {
            match kind {
                ChatKind::Toggle => {
                    keyboard.chat_mode = !keyboard.chat_mode;
                    keyboard.word = if keyboard.chat_mode { trailing_word(&keyboard.chat_text) } else { String::new() };
                    word_changed(keyboard);
                    if keyboard.chat_mode {
                        // what was held for the system is let go; nothing goes to the game now
                        keyboard.modifiers = 0;
                        keyboard.caps = false;
                        app.hid_provider
                            .set_modifiers_routed(app.wvr_server.as_mut(), 0);
                    } else if !keyboard.chat_text.is_empty() {
                        chat_typing(app, false);
                    }
                }
                ChatKind::Clear => {
                    // clears the typed text and also the bubble of an already sent message
                    keyboard.chat_text.clear();
                    keyboard.voice_text = None;
                    #[cfg(feature = "osc")]
                    if let Some(s) = app.osc_sender.as_ref() {
                        let _ = s.send_message(
                            "/chatbox/input".into(),
                            vec![rosc::OscType::String(String::new()), rosc::OscType::Bool(true)],
                        );
                    }
                    chat_typing(app, false);
                }
                ChatKind::Text => {
                    // a tap on the text bar pastes the recognized speech
                    if !keyboard.chat_mode
                        && let Some(t) = keyboard.voice_text.take()
                    {
                        if !t.trim().is_empty() {
                            paste_text(app, keyboard, t.trim());
                        }
                        keyboard.word.clear();
                        word_changed(keyboard);
                    }
                }
            }
            play_key_click(app);
        }
        KeyButtonData::Key { vk, pressed } => {
            keyboard.modifiers |= match button.index {
                MouseButtonIndex::Right => SHIFT,
                MouseButtonIndex::Middle => keyboard.alt_modifier,
                _ => 0,
            };

            // Caps Lock only affects letters (not digits and symbols)
            let eff = if keyboard.caps && key.case_pair.is_none() {
                keyboard.modifiers & !SHIFT
            } else {
                keyboard.modifiers
            };
            app.hid_provider
                .set_modifiers_routed(app.wvr_server.as_mut(), eff);
            app.hid_provider
                .send_key_routed(app.wvr_server.as_mut(), *vk, true);
            if !is_modifier_key(*vk) {
                // a tap now; the repeat while it is held is done here (not by the compositor)
                app.hid_provider
                    .send_key_routed(app.wvr_server.as_mut(), *vk, false);
                *REPEAT.lock().unwrap() = Some((
                    *vk,
                    std::time::Instant::now() + std::time::Duration::from_millis(450),
                    0,
                ));
            }
            if app.session.config.auto_capital {
                let shifted = keyboard.modifiers & SHIFT != 0;
                let ch = key
                    .chat_chars
                    .as_ref()
                    .and_then(|(a, b)| if shifted { b.chars().next() } else { a.chars().next() });
                if *vk == VirtualKey::Space && SENTENCE_END.swap(false, Ordering::Relaxed) {
                    keyboard.modifiers |= SHIFT;
                    sync_mods(app, keyboard);
                } else {
                    SENTENCE_END.store(matches!(ch, Some('.' | '!' | '?')), Ordering::Relaxed);
                }
            }
            pressed.set(true);
            play_key_click(app);
            track_system_key(keyboard, key, *vk, button);
        }
        KeyButtonData::Modifier { modifier, sticky } if *modifier == SHIFT => {
            // Android-style Shift: tap = one letter, double tap = Caps Lock, tap again = off
            let now = std::time::Instant::now();
            let double = keyboard
                .last_shift_tap
                .is_some_and(|t| now.duration_since(t) < std::time::Duration::from_millis(500));
            if keyboard.caps {
                keyboard.caps = false;
                keyboard.last_shift_tap = None;
                sticky.set(false); // released with this tap
            } else if keyboard.modifiers & SHIFT != 0 && double {
                keyboard.caps = true;
                keyboard.last_shift_tap = None;
                sticky.set(true);
            } else {
                sticky.set(keyboard.modifiers & SHIFT == 0);
                keyboard.last_shift_tap = Some(now);
            }
            keyboard.modifiers |= SHIFT;
            sync_mods(app, keyboard);
            play_key_click(app);
        }
        KeyButtonData::Modifier { modifier, sticky } if *modifier == CTRL => {
            // Ctrl: tap = for one key, double tap = locked over several keys (Ctrl+C, Ctrl+V, ...),
            // tap again = off
            let now = std::time::Instant::now();
            let double = keyboard
                .last_ctrl_tap
                .is_some_and(|t| now.duration_since(t) < std::time::Duration::from_millis(500));
            if keyboard.ctrl_lock {
                keyboard.ctrl_lock = false;
                keyboard.last_ctrl_tap = None;
                keyboard.modifiers &= !CTRL;
                sticky.set(false);
            } else if keyboard.modifiers & CTRL != 0 && double {
                keyboard.ctrl_lock = true;
                keyboard.last_ctrl_tap = None;
                sticky.set(true);
            } else {
                sticky.set(keyboard.modifiers & CTRL == 0);
                keyboard.last_ctrl_tap = Some(now);
                keyboard.modifiers |= CTRL;
            }
            sync_mods(app, keyboard);
            play_key_click(app);
        }
        KeyButtonData::Modifier { modifier, sticky } => {
            // every modifier latches (stays down and lit) until the next key; tapping Super a second
            // time lets go of it without another key, which is the single Super tap: KDE opens its menu
            sticky.set(keyboard.modifiers & *modifier == 0);
            keyboard.modifiers |= *modifier;
            sync_mods(app, keyboard);
            play_key_click(app);
        }
        KeyButtonData::Macro { verbs } => {
            // a latched Win/Ctrl/Alt/Shift would turn Ctrl+C into Win+Ctrl+C and the like
            if keyboard.modifiers != 0 {
                keyboard.modifiers = 0;
                if keyboard.ctrl_lock {
                    keyboard.ctrl_lock = false;
                }
                sync_mods(app, keyboard);
            }
            for (vk, press) in verbs {
                app.hid_provider
                    .send_key_routed(app.wvr_server.as_mut(), *vk, *press);
            }
            play_key_click(app);
        }
        KeyButtonData::Exec { program, args, .. } => {
            // Reap previous processes
            keyboard
                .processes
                .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));

            if let Ok(child) = Command::new(program).args(args).spawn() {
                keyboard.processes.push(child);
            }
            play_key_click(app);
        }
        KeyButtonData::KeymapSwitch { .. } => {
            let layouts = keyboard.keymap_switch_layouts.clone();
            if layouts.is_empty() {
                Toast::new(
                    ToastTopic::System,
                    Some(Translation::from_translation_key(
                        "TOAST.NO_KEYMAPS_CONFIGURED",
                    )),
                    Translation::from_translation_key("TOAST.NO_KEYMAPS_CONFIGURED_HELP"),
                )
                .with_timeout(5.)
                .submit(app);
                return;
            }
            keyboard.keymap_switch_index = (keyboard.keymap_switch_index + 1) % layouts.len();
            keyboard.keymap_switch_pending = true;
            play_key_click(app);
        }
    }
}

fn handle_release(app: &mut AppState, key: &KeyState, keyboard: &mut KeyboardState) -> bool {
    match &key.button_state {
        KeyButtonData::Voice => {
            // held for a while = push to talk (let go to recognise); a short tap keeps recording,
            // it stops by itself after the speech or with the next tap
            if keyboard.voice == VoiceState::Recording
                && keyboard.voice_pressed.is_some_and(|t| t.elapsed().as_millis() >= 600)
            {
                voice_stop(app, keyboard);
            }
            keyboard.voice_pressed = None;
            true
        }
        KeyButtonData::Key { pressed, .. } if keyboard.chat_mode || keyboard.voice_text.is_some() => {
            pressed.set(false);
            for m in &AUTO_RELEASE_MODS {
                if (*m == SHIFT && keyboard.caps) || (*m == CTRL && keyboard.ctrl_lock) {
                    continue;
                }
                keyboard.modifiers &= !*m;
            }
            true
        }
        KeyButtonData::Key { vk, pressed }
            if DESK_ON.load(Ordering::Relaxed)
                && matches!(vk, VirtualKey::Left | VirtualKey::Right | VirtualKey::Up) =>
        {
            pressed.set(false);
            true
        }
        KeyButtonData::Key { vk, pressed } => {
            pressed.set(false);
            *REPEAT.lock().unwrap() = None;

            for m in &AUTO_RELEASE_MODS {
                if (*m == SHIFT && keyboard.caps) || (*m == CTRL && keyboard.ctrl_lock) {
                    continue;
                }
                if keyboard.modifiers & *m != 0 {
                    keyboard.modifiers &= !*m;
                }
            }
            app.hid_provider
                .send_key_routed(app.wvr_server.as_mut(), *vk, false);
            sync_mods(app, keyboard);
            true
        }
        KeyButtonData::Modifier { modifier, sticky } => {
            if sticky.get() {
                false
            } else {
                keyboard.modifiers &= !*modifier;
                sync_mods(app, keyboard);
                true
            }
        }
        KeyButtonData::Exec {
            release_program,
            release_args,
            ..
        } => {
            // Reap previous processes
            keyboard
                .processes
                .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));

            if let Some(program) = release_program
                && let Ok(child) = Command::new(program).args(release_args).spawn()
            {
                keyboard.processes.push(child);
            }
            true
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> KeyboardState {
        KeyboardState {
            modifiers: 0,
            alt_modifier: 0,
            processes: vec![],
            overlay_list: OverlayList::default(),
            set_list: SetList::default(),
            clock_12h: false,
            keymap_switch_layouts: vec!["us".into(), "ua".into()],
            keymap_switch_index: 1,
            keymap_switch_pending: false,
            chat_mode: false,
            chat_text: String::new(),
            word: String::new(),
            suggestions: Vec::new(),
            lang: "en",
            seen_version: 0,
            voice: VoiceState::Idle,
            voice_since: None,
            voice_level: 0.0,
            voice_note: None,
            voice_pressed: None,
            voice_heard: false,
            voice_quiet_since: None,
            voice_text: None,
            clipboard_provider: None,
            caps: false,
            ctrl_lock: false,
            last_ctrl_tap: None,
            last_shift_tap: None,
        }
    }

    /// The panel that takes over after a layout switch must still know both layouts,
    /// otherwise the EN/UK key says "no layouts configured".
    #[test]
    fn layouts_survive_state_take() {
        let mut s = state();
        let t = s.take();
        assert_eq!(t.keymap_switch_layouts.len(), 2);
        assert_eq!(s.keymap_switch_layouts.len(), 2);
        let t2 = { let mut t = t; t.take() };
        assert_eq!(t2.keymap_switch_layouts.len(), 2);
    }

    #[test]
    fn en_and_uk_keymaps_differ_and_ua_has_no_altgr_captions() {
        let us = XkbKeymap::from_layout_variant("us", "").unwrap();
        let ua = XkbKeymap::from_layout_variant("ua", "").unwrap();
        assert_ne!(us.get_name(), ua.get_name());
        assert_eq!(us.label_for_key(VirtualKey::Q, 0), "q");
        assert_eq!(ua.label_for_key(VirtualKey::Q, 0), "й");
        assert!(!ua.show_altgr());
    }
}
