//! Pull-out panel next to the keyboard: clipboard history (like Klipper), digits/symbols and emoji.
//! One overlay (`kbd-tools`), three modes; the XML is generated for the current mode and loaded
//! like a custom panel. Buttons use `::ClipPaste`, `::ClipDelete`, `::ClipClear`, `::TextPaste`,
//! `::EditKey` and `::ToolsMode` (see gui/panel/button.rs).

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use glam::{Affine2, Affine3A, Quat, Vec3, vec3};
use wlx_common::{
    overlays::{BackendAttrib, BackendAttribValue},
    windowing::OverlayWindowState,
};

use crate::{
    backend::input::{HoverResult, PointerHit},
    gui::panel::{GuiPanel, NewGuiPanelParams},
    overlays::keyboard::clip,
    state::AppState,
    subsystem::hid::WheelDelta,
    windowing::{
        backend::{FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender},
        window::{OverlayCategory, OverlayWindowConfig},
    },
};

pub const TOOLS_NAME: &str = "kbd-tools";

/// 0 = clipboard, 1 = digits and symbols, 2 = emoji
static MODE: AtomicU8 = AtomicU8::new(0);
static MODE_VER: AtomicU64 = AtomicU64::new(0);

pub fn set_mode(m: u8) {
    MODE.store(m.min(2), Ordering::Relaxed);
    MODE_VER.fetch_add(1, Ordering::Relaxed);
}

const SYMBOLS: &str = "1 2 3 4 5 6 7 8 9 0 - = + * / \\ | ( ) [ ] { } < > ; : ' , . ? ! @ # & _ ^ € £ ¥ © ® ™ ° ± × ÷ № § ¶ … – — « » ← → ↑ ↓ •";
const EMOJI: &str = "☺ ☻ ☹ ♡ ★ ☆ ♪ ♫ ✓ ✘ ✿ ❀ ✎ ⚑ ⚐ ☯ ☮ ☞ ☜ ⏎ ⌫ ♻";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn icon_button(icon: &str, action: &str, tip: &str, danger: bool) -> String {
    let colors = if danger {
        r#" color="danger" border_color="danger(rgb-mult-0.5)" hover_color="danger(rgb-add-0.2)" hover_border_color="danger""#
    } else {
        ""
    };
    format!(
        r#"<Button macro="tb" _release="{action}" tooltip_str="{tip}" tooltip_side="bottom"{colors}><sprite width="30" height="30" src_builtin="@/keyboard/{icon}.svg" /></Button>"#
    )
}

fn grid(items: &str, cols: usize) -> String {
    let mut out = String::new();
    let all: Vec<&str> = items.split(' ').collect();
    for row in all.chunks(cols) {
        out.push_str(r#"<div gap="4">"#);
        for ch in row {
            out.push_str(&format!(
                r#"<Button macro="cell" _release="::TextPaste {c}"><label text="{c}" size="26" /></Button>"#,
                c = esc(ch)
            ));
        }
        out.push_str("</div>");
    }
    out
}

/// XML of the panel for a mode, with the given clipboard entries
pub fn gen_xml(mode: u8, clips: &[String]) -> String {
    let mut x = String::from(
        r#"<layout version="2">
<macro name="tb" min_width="52" min_height="52" padding="6" margin="2" align_items="center" justify_content="center" />
<macro name="cell" min_width="62" min_height="62" padding="4" margin="1" align_items="center" justify_content="center" />
<elements>
<rectangle width="640" height="520" color="background" border="2" border_color="outline" round="12" padding="10" gap="8" flex_direction="column">
<div gap="6" align_items="center">"#,
    );
    for (m, icon, label, tip) in [
        (0, "clip", "Буфер", "Буфер обміну"),
        (1, "symbols", "123 Символи", "Цифри та символи"),
        (2, "emoji", "Смайли", "Смайли та значки"),
    ] {
        let active = if mode == m { r#" color="primary" "# } else { "" };
        x.push_str(&format!(
            r#"<Button macro="tb" _release="::ToolsMode {m}" tooltip_str="{tip}" tooltip_side="bottom" gap="6"{active}><sprite width="28" height="28" src_builtin="@/keyboard/{icon}.svg" /><label text="{label}" size="19" weight="bold" /></Button>"#
        ));
    }
    x.push_str(r#"<div flex_grow="1" />"#);
    x.push_str(&icon_button("close", "::OverlayToggle kbd-tools", "Закрити", true));
    x.push_str("</div><div flex_direction=\"column\" flex_grow=\"1\" gap=\"4\">");
    match mode {
        0 => {
            for i in 0..5 {
                match clips.get(i) {
                    Some(t) => {
                        let one: String = t
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            .take(3)
                            .collect::<Vec<_>>()
                            .join(" ⏎ ");
                        let mut s: String = one.chars().take(110).collect();
                        if one.chars().count() > 110 {
                            s.push('…');
                        }
                        x.push_str(&format!(
                            r#"<div gap="4" height="64"><Button macro="tb" flex_grow="1" min_width="0" _release="::ClipPaste {i}" justify_content="flex_start"><label wrap="1" size="19" text="{}" /></Button>{}</div>"#,
                            esc(&s),
                            icon_button("trash", &format!("::ClipDelete {i}"), "Видалити запис", true)
                        ));
                    }
                    None => x.push_str(r#"<div height="64" />"#),
                }
            }
            if clips.is_empty() {
                x.push_str(r#"<label text="Буфер порожній: скопіюй щось" size="20" />"#);
            }
        }
        1 => x.push_str(&grid(SYMBOLS, 9)),
        _ => x.push_str(&grid(EMOJI, 9)),
    }
    x.push_str(r#"</div><div gap="6" align_items="center">"#);
    for (ic, act, tip) in [
        ("copy", "copy", "Копіювати"),
        ("cut", "cut", "Вирізати"),
        ("paste", "paste", "Вставити"),
        ("selectall", "all", "Виділити все"),
        ("undo", "undo", "Скасувати"),
        ("redo", "redo", "Повторити"),
    ] {
        x.push_str(&icon_button(ic, &format!("::EditKey {act}"), tip, false));
    }
    x.push_str(r#"<div flex_grow="1" />"#);
    if mode == 0 {
        x.push_str(r#"<Button macro="tb" _release="::ClipClear"><label text="Очистити все" size="20" /></Button>"#);
    }
    x.push_str("</div></rectangle></elements></layout>");
    x
}

fn build(app: &mut AppState, mode: u8) -> anyhow::Result<GuiPanel<()>> {
    let clips: Vec<String> = (0..5).filter_map(clip::get).collect();
    let xml = gen_xml(mode, &clips);
    let path = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()) + "/wayvr-kbd-tools.xml";
    std::fs::write(&path, xml)?;
    let mut panel = GuiPanel::new_from_template(
        app,
        &path,
        (),
        NewGuiPanelParams {
            external_xml: true,
            ..NewGuiPanelParams::default()
        },
    )?;
    panel.update_layout(app)?;
    Ok(panel)
}

struct ToolsBackend {
    panel: GuiPanel<()>,
    mode: u8,
    seen_mode: u64,
    seen_clip: u64,
}

impl OverlayBackend for ToolsBackend {
    fn init(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel.init(app)
    }
    fn pause(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel.pause(app)
    }
    fn resume(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel.resume(app)
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        let mv = MODE_VER.load(Ordering::Relaxed);
        let cv = clip::version();
        let mode = MODE.load(Ordering::Relaxed);
        if mv != self.seen_mode || (mode == 0 && cv != self.seen_clip) {
            self.seen_mode = mv;
            self.seen_clip = cv;
            self.mode = mode;
            match build(app, mode) {
                Ok(mut p) => {
                    p.init(app)?;
                    self.panel = p;
                }
                Err(e) => log::warn!("tools panel: {e:?}"),
            }
        }
        self.panel.should_render(app)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        self.panel.render(app, rdr)
    }
    fn frame_meta(&mut self) -> Option<FrameMeta> {
        self.panel.frame_meta()
    }
    fn notify(&mut self, app: &mut AppState, event_data: OverlayEventData) -> anyhow::Result<()> {
        self.panel.notify(app, event_data)
    }
    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        self.panel.on_hover(app, hit)
    }
    fn on_left(&mut self, app: &mut AppState, pointer: usize) {
        self.panel.on_left(app, pointer);
    }
    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        self.panel.on_pointer(app, hit, pressed);
    }
    fn on_scroll(&mut self, app: &mut AppState, hit: &PointerHit, delta: WheelDelta) {
        self.panel.on_scroll(app, hit, delta);
    }
    fn get_interaction_transform(&mut self) -> Option<Affine2> {
        self.panel.get_interaction_transform()
    }
    fn get_attrib(&self, attrib: BackendAttrib) -> Option<BackendAttribValue> {
        self.panel.get_attrib(attrib)
    }
    fn set_attrib(&mut self, app: &mut AppState, value: BackendAttribValue) -> bool {
        self.panel.set_attrib(app, value)
    }
}

pub fn create_tools(app: &mut AppState) -> anyhow::Result<OverlayWindowConfig> {
    let panel = build(app, 0)?;
    let scale = panel.layout.content_size.x / 40.0 * 0.05;
    let backend = ToolsBackend {
        panel,
        mode: 0,
        seen_mode: MODE_VER.load(Ordering::Relaxed),
        seen_clip: clip::version(),
    };
    Ok(OverlayWindowConfig {
        name: TOOLS_NAME.into(),
        category: OverlayCategory::Panel,
        default_state: OverlayWindowState {
            interactable: true,
            grabbable: true,
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::ONE * scale,
                Quat::from_rotation_x(-35f32.to_radians()),
                vec3(0.0, -0.18, -0.5),
            ),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// KBD_PREVIEW_DIR=dir cargo test -p wayvr tools_preview
    #[test]
    fn tools_preview() {
        let Ok(dir) = std::env::var("KBD_PREVIEW_DIR") else { return };
        let clips = vec![
            "https://example.com/very/long/link/that/does/not/fit/on/one/line/at/all/really".to_string(),
            "Привіт!\nДругий рядок\nТретій рядок\nЧетвертий".to_string(),
            "коротко".to_string(),
        ];
        for (m, n) in [(0u8, "tools-clip"), (1, "tools-symbols"), (2, "tools-emoji")] {
            std::fs::write(format!("{dir}/{n}.xml"), gen_xml(m, &clips)).unwrap();
        }
    }
}
