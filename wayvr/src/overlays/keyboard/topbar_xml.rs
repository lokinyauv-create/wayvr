//! Builds the keyboard's top strip from `wlx_common::topbar` (order, hidden, names, sizes).
//! Returns `None` while everything is standard: the built-in `keyboard.xml` is used as it is.

use wlx_common::{topbar, watch_buttons::all_buttons};

use crate::state::AppState;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn snippet(e: &topbar::Entry, config: &wlx_common::config::GeneralConfig, base_px: f32) -> String {
    let px = (base_px * e.scale).round();
    let sz = format!("width=\"{px}\" height=\"{px}\"");
    let name = e.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let face = |icon: &str| match name {
        Some(n) => format!("<label text=\"{}\" size=\"18\" weight=\"bold\" />", esc(n)),
        None => format!("<sprite width=\"38\" height=\"38\" src_builtin=\"{icon}\" />"),
    };
    match e.id.as_str() {
        "dashboard" => format!(
            "<Button macro=\"button_style\" id=\"btn_dashboard\" _press=\"::DashToggle\" {sz}>{}</Button>",
            face("@/watch/wayvr_dashboard_mono.svg")
        ),
        "monitors" => "<div id=\"panels_root\" gap=\"6\"></div>".to_string(),
        "apps" => "<div id=\"apps_root\" gap=\"6\" skip=\"${openvr}\"></div>".to_string(),
        "burger" => format!(
            "<Button macro=\"button_style\" _press=\"::ContextMenuOpen menu_burger\" {sz}>{}</Button>",
            face("@/keyboard/burger.svg")
        ),
        "pencil" => format!(
            "<Button macro=\"button_style\" _press=\"::DashToggle\" tooltip_str=\"Налаштувати цю смугу: Параметри, «Верхня смуга клавіатури»\" {sz}><label text=\"✎\" size=\"26\" /></Button>"
        ),
        "desk" => {
            let w = (118.0 * e.scale).round();
            format!(
                "<div id=\"desk_root\" flex_direction=\"row\" gap=\"4\" align_items=\"center\">\
<Button macro=\"button_style\" _press=\"::DeskStep prev\" tooltip_str=\"Попередня стільниця\" {sz}><label text=\"◀\" size=\"24\" weight=\"bold\" /></Button>\
<Button macro=\"button_style\" _press=\"::ShellExec qdbus-qt6 org.kde.kglobalaccel /component/kwin invokeShortcut Overview\" tooltip_str=\"Огляд усіх стільниць\" min_width=\"{w}\" width=\"{w}\" height=\"{px}\"><label id=\"desk_label\" text=\"Стіл\" size=\"22\" weight=\"bold\" color=\"primary\" /></Button>\
<Button macro=\"button_style\" _press=\"::DeskStep next\" tooltip_str=\"Наступна стільниця\" {sz}><label text=\"▶\" size=\"24\" weight=\"bold\" /></Button></div>"
            )
        }
        "clock" => "<div id=\"clock_root\"><Clock /></div>".to_string(),
        "sep" => "<VerticalSeparator />".to_string(),
        "spacer" => "<div flex_grow=\"1\" />".to_string(),
        id if id.starts_with("act:") => {
            let Some((_, cmd, icon, title, tip)) = crate::overlays::watch::builtin_button(&id[4..]) else {
                return String::new();
            };
            let face = match name {
                Some(n) => format!("<label text=\"{}\" size=\"18\" weight=\"bold\" />", esc(n)),
                None => format!("<sprite width=\"38\" height=\"38\" src_builtin=\"{icon}\" />"),
            };
            let _ = title;
            format!(
                "<Button macro=\"button_style\" _press=\"{}\" tooltip_str=\"{}\" {sz}>{face}</Button>",
                esc(cmd),
                esc(tip)
            )
        }
        id if id.starts_with("plug:") => {
            let pid = &id[5..];
            let label = all_buttons(config)
                .into_iter()
                .find(|b| b.id == pid)
                .and_then(|b| b.plugin.map(|p| p.name))
                .unwrap_or_else(|| pid.to_string());
            let shown = name.map_or(label.clone(), str::to_string);
            format!(
                "<Button macro=\"button_style\" _press=\"::PluginPress {}\" tooltip_str=\"{}\" {sz}><label text=\"{}\" size=\"16\" weight=\"bold\" /></Button>",
                esc(pid),
                esc(&label),
                esc(&shown)
            )
        }
        _ => String::new(),
    }
}

pub fn xml(app: &AppState) -> Option<String> {
    let t = topbar::snapshot();
    if t.is_default() {
        return None;
    }
    xml_from(&t, &app.session.config)
}

pub fn xml_from(t: &topbar::TopBar, config: &wlx_common::config::GeneralConfig) -> Option<String> {
    let base = include_str!("../../assets/gui/keyboard.xml");
    let a = base.find("<!--STRIP_BEGIN-->")?;
    let b = base.find("<!--STRIP_END-->")?;
    let base_px = 60.0 * t.strip_scale.clamp(0.6, 1.6);

    let mut body = String::from("<div id=\"strip_items\" flex_direction=\"row\" gap=\"10\" align_items=\"center\" width=\"100%\">");
    for e in &t.items {
        let s = snippet(e, config, base_px);
        if s.is_empty() {
            continue;
        }
        if e.hidden {
            body.push_str(&format!("<div display=\"none\">{s}</div>"));
        } else {
            body.push_str(&s);
        }
    }
    body.push_str("<div id=\"sets_root\" display=\"none\"></div></div>");

    let mut out = format!("{}{}{}", &base[..a], body, &base[b + "<!--STRIP_END-->".len()..]);
    out = out.replace(
        "padding=\"6\" width=\"60\" height=\"60\" overflow=\"visible\"",
        &format!("padding=\"6\" width=\"{base_px}\" height=\"{base_px}\" overflow=\"visible\""),
    );
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KBD_PREVIEW_DIR=dir cargo test -p wayvr topbar_preview
    #[test]
    fn topbar_preview() {
        let Ok(dir) = std::env::var("KBD_PREVIEW_DIR") else { return };
        let mut t = topbar::TopBar::default();
        t.items.retain(|e| e.id != "apps");
        t.items.insert(1, topbar::Entry { id: "act:fix_floor".into(), hidden: false, name: None, scale: 1.0 });
        t.items.insert(2, topbar::Entry { id: "act:room".into(), hidden: false, name: Some("Кімн.".into()), scale: 1.2 });
        t.items.iter_mut().find(|e| e.id == "burger").unwrap().hidden = true;
        t.strip_scale = 1.15;
        let x = xml_from(&t, &serde_json::from_str::<wlx_common::config::GeneralConfig>("{}").unwrap()).unwrap();
        std::fs::write(format!("{dir}/topbar-custom.xml"), x).unwrap();
    }
}
