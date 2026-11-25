//! The top strip of the keyboard (monitors, clock, desktop switch...): which elements, in what order,
//! their names and sizes. Saved in `~/.config/wayvr/topbar.json`; the keyboard rebuilds the strip
//! when this changes. Created with Claude (AI).

use std::sync::{
	LazyLock, Mutex,
	atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use crate::config_io;

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Entry {
	/// `dashboard`, `monitors`, `apps`, `burger`, `desk`, `clock`, `pencil`, `sep`, `spacer`,
	/// `act:<watch button id>` or `plug:<plugin file>`
	pub id: String,
	#[serde(default)]
	pub hidden: bool,
	/// own name (monitors: the word before the number; buttons: shown instead of the icon)
	#[serde(default)]
	pub name: Option<String>,
	/// width/height of the element's buttons, 1.0 = normal
	#[serde(default = "one")]
	pub scale: f32,
}

const fn one() -> f32 {
	1.0
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct TopBar {
	pub items: Vec<Entry>,
	/// height of the whole strip (size of its buttons), 1.0 = normal
	#[serde(default = "one")]
	pub strip_scale: f32,
}

pub const DEFAULT_IDS: &[&str] = &[
	"dashboard", "sep", "monitors", "sep", "apps", "spacer", "pencil", "burger", "sep", "desk", "sep", "clock",
];

impl Default for TopBar {
	fn default() -> Self {
		Self {
			items: DEFAULT_IDS
				.iter()
				.map(|id| Entry { id: (*id).into(), hidden: false, name: None, scale: 1.0 })
				.collect(),
			strip_scale: 1.0,
		}
	}
}

impl TopBar {
	/// true while nothing differs from the built-in strip (the keyboard then uses its own file)
	pub fn is_default(&self) -> bool {
		*self == Self::default()
	}

	pub fn name_of(&self, id: &str) -> Option<String> {
		self.items.iter().find(|e| e.id == id).and_then(|e| e.name.clone()).filter(|n| !n.trim().is_empty())
	}
}

static STORE: LazyLock<Mutex<TopBar>> = LazyLock::new(|| Mutex::new(load()));
static VERSION: AtomicU64 = AtomicU64::new(1);

fn path() -> std::path::PathBuf {
	config_io::get_config_root().join("topbar.json")
}

fn load() -> TopBar {
	let mut t: TopBar = std::fs::read_to_string(path())
		.ok()
		.and_then(|t| serde_json::from_str(&t).ok())
		.unwrap_or_default();
	// the standard elements that an older file does not know yet are added at the end
	for id in DEFAULT_IDS {
		if *id != "sep" && *id != "spacer" && !t.items.iter().any(|e| e.id == *id) {
			t.items.push(Entry { id: (*id).into(), hidden: false, name: None, scale: 1.0 });
		}
	}
	t
}

pub fn version() -> u64 {
	VERSION.load(Ordering::Relaxed)
}

pub fn snapshot() -> TopBar {
	STORE.lock().unwrap().clone()
}

pub fn edit<R>(f: impl FnOnce(&mut TopBar) -> R) -> R {
	let mut g = STORE.lock().unwrap();
	let r = f(&mut g);
	if let Ok(t) = serde_json::to_string_pretty(&*g) {
		let _ = std::fs::write(path(), t);
	}
	VERSION.fetch_add(1, Ordering::Relaxed);
	r
}

pub fn reset() {
	edit(|t| *t = TopBar::default());
}

/// Name of the monitor group's word, e.g. "Монітор"
pub fn monitor_word() -> String {
	snapshot().name_of("monitors").unwrap_or_else(|| "Монітор".to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn default_is_default() {
		assert!(TopBar::default().is_default());
		let mut t = TopBar::default();
		t.items[0].hidden = true;
		assert!(!t.is_default());
	}

	#[test]
	fn roundtrip() {
		let t = TopBar::default();
		let s = serde_json::to_string(&t).unwrap();
		assert_eq!(serde_json::from_str::<TopBar>(&s).unwrap(), t);
	}
}
