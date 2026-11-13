//! "Зона лише в грі": the play space may be moved (drag / turn / floor) only while a chosen game is
//! running. When the game closes the space goes back to the default place. The choice is stored in
//! `~/.config/wayvr/playspace_games.json` and read by the settings tab and by the OpenXR backend.
//!
//! Created with Claude (AI).

use serde::{Deserialize, Serialize};

use crate::config_io::get_config_root;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Gate {
	/// off = the space can always be moved (old behaviour)
	#[serde(default = "yes")]
	pub enabled: bool,
	/// lower-case pieces of a process name or command line, e.g. "vrchat"
	#[serde(default = "default_games")]
	pub games: Vec<String>,
	/// games chosen from the Steam library / the apps list: a name for the chip and what to look for
	#[serde(default)]
	pub picks: Vec<Pick>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Pick {
	pub label: String,
	/// lower-case; a piece with `=`, `/`, `.` or a space is searched in the whole command line, others in the process name
	pub patterns: Vec<String>,
}

impl Gate {
	pub fn all_patterns(&self) -> Vec<String> {
		let mut v = self.games.clone();
		for p in &self.picks {
			v.extend(p.patterns.iter().cloned());
		}
		v
	}
}

fn yes() -> bool {
	true
}
fn default_games() -> Vec<String> {
	vec!["vrchat".to_string()]
}

impl Default for Gate {
	fn default() -> Self {
		Self {
			enabled: true,
			games: default_games(),
			picks: Vec::new(),
		}
	}
}

fn path() -> std::path::PathBuf {
	get_config_root().join("playspace_games.json")
}

pub fn load() -> Gate {
	std::fs::read_to_string(path())
		.ok()
		.and_then(|t| serde_json::from_str(&t).ok())
		.unwrap_or_default()
}

pub fn save(gate: &Gate) {
	if let Ok(text) = serde_json::to_string_pretty(gate)
		&& let Err(e) = std::fs::write(path(), text)
	{
		log::error!("Cannot save playspace_games.json: {e}");
	}
}

pub fn mtime() -> Option<std::time::SystemTime> {
	std::fs::metadata(path()).and_then(|m| m.modified()).ok()
}

/// Names that are VR runtime / helpers, not games
const NOT_GAMES: &[&str] = &["vrserver", "vrcompositor", "vrmonitor", "monado", "wayvr", "steam", "vrstartup"];

/// Games the user may pick: the ones the VR Auto Launcher already waits for (its `when` lists), plus the current choice
pub fn candidates(current: &[String]) -> Vec<String> {
	let mut out: Vec<String> = vec!["vrchat".to_string()];
	if let Some(home) = std::env::var_os("HOME")
		&& let Ok(text) = std::fs::read_to_string(std::path::Path::new(&home).join(".config/vr-autolauncher/config.json"))
		&& let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
		&& let Some(apps) = v.get("apps").and_then(|a| a.as_array())
	{
		for app in apps {
			for w in app.get("when").and_then(|w| w.as_array()).into_iter().flatten() {
				if let Some(s) = w.as_str() {
					out.push(s.to_lowercase());
				}
			}
		}
	}
	out.extend(current.iter().cloned());
	out.retain(|s| !NOT_GAMES.contains(&s.as_str()));
	let mut seen = std::collections::HashSet::new();
	out.retain(|s| seen.insert(s.clone()));
	out
}

/// Is a process whose name or command line contains one of `games` running?
pub fn any_running(games: &[String]) -> bool {
	let Ok(rd) = std::fs::read_dir("/proc") else {
		return false;
	};
	for e in rd.flatten() {
		let name = e.file_name();
		let name = name.to_string_lossy();
		if !name.bytes().all(|b| b.is_ascii_digit()) {
			continue;
		}
		let p = e.path();
		let comm = std::fs::read_to_string(p.join("comm")).unwrap_or_default().to_lowercase();
		let hit = |s: &str| games.iter().any(|g| !g.is_empty() && s.contains(g.as_str()));
		if hit(&comm) {
			return true;
		}
		let Ok(cmd) = std::fs::read(p.join("cmdline")) else {
			continue;
		};
		// the program path (Wine games: comm is cut to 15 characters)
		if let Some(first) = cmd.split(|b| *b == 0).next()
			&& hit(&String::from_utf8_lossy(first).to_lowercase())
		{
			return true;
		}
		// pieces like "appid=438100 " (Steam games) or a path are looked for in the whole command line
		if !cmd.is_empty() {
			let whole = String::from_utf8_lossy(&cmd).replace('\0', " ").to_lowercase();
			if games.iter().any(|g| g.contains(['=', '/', ' ', '.']) && whole.contains(g.as_str())) {
				return true;
			}
		}
	}
	false
}
