use std::{collections::HashMap, str::FromStr, sync::Arc, sync::LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{
    config::{ConfigType, load_known_yaml},
    subsystem::hid::{
        ALTGR, KEYS_TO_MODS, KeyType, NUM_LOCK, SHIFT, VirtualKey, XkbKeymap, get_key_type,
    },
};

use super::{ChatKind, KeyButtonData};

static MACRO_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_-]+)(?: +(UP|DOWN))?$").unwrap()); // want panic

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(clippy::struct_field_names)]
pub struct Layout {
    pub(super) row_size: f32,
    pub(super) key_sizes: Vec<Vec<f32>>,
    pub(super) main_layout: Vec<Vec<Option<String>>>,
    pub(super) exec_commands: HashMap<String, Vec<String>>,
    pub(super) macros: HashMap<String, Vec<String>>,
    pub(super) labels: HashMap<String, Vec<String>>,
    pub(super) auto_labels: Option<bool>,
}

impl Layout {
    pub(super) fn load_from_disk() -> Self {
        let mut layout = load_known_yaml::<Self>(ConfigType::Keyboard);
        layout.post_load();
        layout
    }

    fn post_load(&mut self) {
        for i in 0..self.key_sizes.len() {
            let row = &self.key_sizes[i];
            let width: f32 = row.iter().sum();
            assert!(
                (width - self.row_size).abs() < 0.001,
                "Row {} has a width of {}, but the row size is {}",
                i,
                width,
                self.row_size
            );
        }

        for i in 0..self.main_layout.len() {
            let row = &self.main_layout[i];
            let width = row.len();
            assert!(
                (width == self.key_sizes[i].len()),
                "Row {} has {} keys, needs to have {} according to key_sizes",
                i,
                width,
                self.key_sizes[i].len()
            );
        }
    }

    pub(super) fn get_key_data(
        &self,
        keymap: Option<&XkbKeymap>,
        has_altgr: bool,
        col: usize,
        row: usize,
        keyboard_layouts: &[Arc<str>],
    ) -> Option<KeyData> {
        let key = self.main_layout[row][col].as_ref()?;
        let mut label = Vec::with_capacity(3);
        let mut cap_type = KeyCapType::Letter;
        let mut case_pair: Option<(String, String)> = None;
        let button_state: KeyButtonData;

        if let Some(kind) = match key.as_str() {
            "VRCHAT_TOGGLE" => Some((ChatKind::Toggle, "Чат VRChat")),
            "VRCHAT_TEXT" => Some((ChatKind::Text, "Натисни «Чат VRChat», щоб писати в чат гри")),
            "VRCHAT_CLEAR" => Some((ChatKind::Clear, "Стерти з чату")),
            _ => None,
        } {
            // «erase the sent message» is a small trash icon (shown in chat mode only)
            let clear = kind.0 == ChatKind::Clear;
            return Some(KeyData {
                label: vec![if clear { "trash".into() } else { kind.1.into() }],
                button_state: KeyButtonData::Chat(kind.0),
                cap_type: if clear { KeyCapType::Special } else { KeyCapType::Other },
                case_pair: None,
            });
        }

        if let Some(idx) = key.strip_prefix("SUGGEST_").map(|r| match r {
            "0" => 0,
            "1" => 1,
            "2" => 2,
            _ => 3, // "ADD"
        }) {
            return Some(KeyData {
                label: vec![if idx == 3 { "+ слово".into() } else { " ".to_string() }],
                button_state: KeyButtonData::Suggest(idx),
                cap_type: KeyCapType::Other,
                case_pair: None,
            });
        }

        if let Some(r) = key.strip_prefix("CLIP_") {
            let idx = if r == "CLEAR" { 99 } else { r.parse().unwrap_or(0) };
            return Some(KeyData {
                label: vec![if idx == 99 { "✕".into() } else { " ".to_string() }],
                button_state: KeyButtonData::Clip(idx),
                cap_type: KeyCapType::Other,
                case_pair: None,
            });
        }

        if key == "TOOLS" {
            return Some(KeyData {
                label: vec!["clip".into()],
                button_state: KeyButtonData::Tools,
                cap_type: KeyCapType::Special,
                case_pair: None,
            });
        }

        if key == "DESK_MODE" {
            return Some(KeyData {
                label: vec!["Стіл".into()],
                button_state: KeyButtonData::DeskMode,
                cap_type: KeyCapType::Other,
                case_pair: None,
            });
        }

        if key == "VOICE" {
            return Some(KeyData {
                label: vec!["Голос".into()],
                button_state: KeyButtonData::Voice,
                cap_type: KeyCapType::Other,
                case_pair: None,
            });
        }

        if key == "KEYMAP_CYCLE" {
            button_state = KeyButtonData::KeymapSwitch {
                layouts: keyboard_layouts.to_vec(),
            };
            let keymap_name = keymap
                .as_ref()
                .and_then(|m| m.get_name())
                .unwrap_or("Layout");
            let short = match super::lang_of(keymap_name) {
                "uk" => "УКР".to_string(),
                "en" if keymap_name.to_lowercase().starts_with("english") || keymap_name == "us" => {
                    "EN".to_string()
                }
                "en" => keymap_name.chars().take(3).collect::<String>().to_uppercase(),
                other => other.to_uppercase(),
            };
            return Some(KeyData {
                label: vec![short],
                button_state,
                cap_type: KeyCapType::Other,
                case_pair: None,
            });
        }

        if let Ok(vk) = VirtualKey::from_str(key) {
            if let Some(keymap) = keymap.as_ref() {
                match get_key_type(vk) {
                    KeyType::Symbol => {
                        let label0 = keymap.label_for_key(vk, 0);
                        let label1 = keymap.label_for_key(vk, SHIFT);

                        if label0.chars().next().is_some_and(char::is_alphabetic) {
                            // letters show lower case; the keycap follows Shift / Caps
                            label.push(label0.clone());
                            case_pair = Some((label0, label1));
                            // AltGr is shown on a letter only when it gives another letter (Polish ą, ę):
                            // @ € µ on q, e, m of the German keyboard would only clutter the keycap
                            // (and only on layouts that need it: the German xkb layout hides æ ð ŋ ħ on AltGr)
                            let lname = keymap.get_name().unwrap_or("").to_lowercase();
                            let letters_need_altgr = ["polish", "czech", "slovak", "lithuan", "latvian", "romanian", "altgr"]
                                .iter()
                                .any(|n| lname.contains(n));
                            let altgr = if has_altgr && letters_need_altgr { keymap.label_for_key(vk, ALTGR) } else { String::new() };
                            if altgr.chars().next().is_some_and(char::is_alphabetic) && altgr != label.first().cloned().unwrap_or_default() {
                                cap_type = KeyCapType::LetterAltGr;
                                label.push(altgr);
                            } else {
                                cap_type = KeyCapType::Letter;
                            }
                        } else {
                            label.push(label0);
                            label.push(label1);
                            if has_altgr {
                                label.push(keymap.label_for_key(vk, ALTGR));
                                cap_type = KeyCapType::SymbolAltGr;
                            } else {
                                cap_type = KeyCapType::Symbol;
                            }
                        }
                    }
                    KeyType::NumPad => {
                        label.push(keymap.label_for_key(vk, NUM_LOCK));
                    }
                    KeyType::Special => {
                        cap_type = KeyCapType::Special;
                        match vk {
                            VirtualKey::RShift | VirtualKey::LShift => {
                                label.push("shift".into());
                            }
                            VirtualKey::RSuper | VirtualKey::LSuper => {
                                label.push("super".into());
                            }
                            VirtualKey::KP_Enter => {
                                label.push("return".into());
                            }
                            _ => label.push(format!("{vk:?}").to_lowercase()),
                        }
                    }
                    KeyType::Other => {
                        cap_type = KeyCapType::Other;
                    }
                }
            }

            if let Some(mods) = KEYS_TO_MODS.get(vk) {
                button_state = KeyButtonData::Modifier {
                    modifier: *mods,
                    sticky: false.into(),
                };
            } else {
                button_state = KeyButtonData::Key {
                    vk,
                    pressed: false.into(),
                };
            }
        } else if let Some(macro_verbs) = self.macros.get(key) {
            button_state = KeyButtonData::Macro {
                verbs: key_events_for_macro(macro_verbs),
            };
        } else if let Some(exec_args) = self.exec_commands.get(key) {
            let mut iter = exec_args.iter().cloned();
            if let Some(program) = iter.next() {
                button_state = KeyButtonData::Exec {
                    program,
                    args: iter.by_ref().take_while(|arg| arg[..] != *"null").collect(),
                    release_program: iter.next(),
                    release_args: iter.collect(),
                };
            } else {
                log::error!("Keyboard: EXEC args empty for {key}");
                return None;
            }
        } else {
            log::error!("Unknown key: {key}");
            return None;
        }

        if label.is_empty() {
            label = self.label_for_key(key);
        }

        Some(KeyData {
            label,
            button_state,
            cap_type,
            case_pair,
        })
    }

    fn label_for_key(&self, key: &str) -> Vec<String> {
        if let Some(label) = self.labels.get(key) {
            return label.clone();
        }
        if key.is_empty() {
            return vec![];
        }
        if key.len() == 1 {
            return vec![key.to_string().to_lowercase()];
        }
        let mut key = key;
        if key.starts_with("KP_") {
            key = &key[3..];
        }
        if key.contains('_') {
            key = key.split('_').next().unwrap_or_else(|| {
                log::error!("keyboard.yaml: Key '{key}' must not start or end with '_'!");
                "???"
            });
        }
        vec![format!(
            "{}{}",
            key.chars().next().unwrap().to_uppercase(), // safe because we checked is_empty
            &key[1..].to_lowercase()
        )]
    }
}

fn key_events_for_macro(macro_verbs: &Vec<String>) -> Vec<(VirtualKey, bool)> {
    let mut key_events = vec![];
    for verb in macro_verbs {
        if let Some(caps) = MACRO_REGEX.captures(verb) {
            if let Ok(virtual_key) = VirtualKey::from_str(&caps[1]) {
                if let Some(state) = caps.get(2) {
                    if state.as_str() == "UP" {
                        key_events.push((virtual_key, false));
                    } else if state.as_str() == "DOWN" {
                        key_events.push((virtual_key, true));
                    } else {
                        log::error!(
                            "Unknown key state in macro: {}, looking for UP or DOWN.",
                            state.as_str()
                        );
                        return vec![];
                    }
                } else {
                    key_events.push((virtual_key, true));
                    key_events.push((virtual_key, false));
                }
            } else {
                log::error!("Unknown virtual key: {}", &caps[1]);
                return vec![];
            }
        }
    }
    key_events
}

pub(super) struct KeyData {
    pub(super) label: Vec<String>,
    pub(super) button_state: KeyButtonData,
    pub(super) cap_type: KeyCapType,
    /// (lower, upper) for letter keys
    pub(super) case_pair: Option<(String, String)>,
}

#[derive(Debug)]
pub enum KeyCapType {
    /// Label an SVG
    Special,
    /// Label is in center of keycap
    Letter,
    /// Label on the top
    /// AltGr symbol on bottom
    LetterAltGr,
    /// Primary symbol on bottom
    /// Shift symbol on top
    Symbol,
    /// Primary symbol on bottom-left
    /// Shift symbol on top-left
    /// AltGr symbol on bottom-right
    SymbolAltGr,
    /// Label has text in the center, e.g. Home
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    }

    /// Writes a static XML of the keyboard for `uidev` (previews without a headset).
    /// Only runs when KBD_PREVIEW_DIR is set: KBD_PREVIEW_DIR=/some/dir cargo test ... kbd_preview
    #[test]
    fn kbd_preview() {
        let Ok(dir) = std::env::var("KBD_PREVIEW_DIR") else {
            return;
        };
        let tpl = include_str!("../../assets/gui/keyboard.xml");
        let head = &tpl[..tpl.find("<elements>").unwrap()];
        let layout = Layout::load_from_disk();
        for (file, name, upper) in [
            ("keyboard-en", "us", false),
            ("keyboard-en-shift", "us", true),
            ("keyboard-uk", "ua", false),
            ("keyboard-uk-shift", "ua", true),
            ("keyboard-de", "de", false),
            ("keyboard-de-shift", "de", true),
            ("keyboard-pl", "pl", false),
        ] {
            let keymap = XkbKeymap::from_layout_variant(name, "").expect("keymap");
            let has_altgr = keymap.show_altgr();
            let mut xml = String::from(head);
            xml.push_str("<elements><rectangle macro=\"bg_rect\" flex_direction=\"column\" padding=\"10\" width=\"1420\">");
            for row in 0..layout.key_sizes.len() {
                xml.push_str("<div flex_direction=\"row\">");
                for col in 0..layout.key_sizes[row].len() {
                    let w = 60.0 * layout.key_sizes[row][col];
                    let Some(key) = layout.get_key_data(Some(&keymap), has_altgr, col, row, &["us".into(), "ua".into()]) else {
                        xml.push_str(&format!("<div width=\"{w}\" height=\"60\" />"));
                        continue;
                    };
                    let mut labels = key.label.clone();
                    if upper && let Some((_, up)) = &key.case_pair {
                        labels[0] = up.clone();
                    }
                    let mut tpl_name = format!("Key{:?}", key.cap_type);
                    if tpl_name == "KeySpecial" {
                        tpl_name = "KeyOther".into();
                    }
                    let l = |i: usize| xml_escape(labels.get(i).map_or("", String::as_str));
                    let attrs = match key.cap_type {
                        KeyCapType::LetterAltGr => format!("text=\"{}\" text_altgr=\"{}\"", l(0), l(1)),
                        KeyCapType::Symbol => format!("text=\"{}\" text_shift=\"{}\"", l(0), l(1)),
                        KeyCapType::SymbolAltGr => {
                            format!("text=\"{}\" text_shift=\"{}\" text_altgr=\"{}\"", l(0), l(1), l(2))
                        }
                        _ => format!("text=\"{}\"", l(0)),
                    };
                    xml.push_str(&format!(
                        "<{tpl_name} id=\"k-{row}-{col}\" width=\"{w}\" height=\"60\" {attrs} />"
                    ));
                }
                xml.push_str("</div>");
            }
            xml.push_str("</rectangle></elements></layout>");
            std::fs::write(format!("{dir}/{file}.xml"), xml).unwrap();
        }
    }
}
