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

/// Own helper programs named after the game ("vrchat-rejoin", "vrchat-kicks", ..). They outlive the game
/// (the auto-rejoin by 3 minutes), so they must not count as the game itself.
const HELPER_PREFIXES: &[&str] = &["vrchat-"];

/// Does a process with this `comm` and command line (NUL separated) belong to one of `games`?
fn matches(comm: &str, cmd: &[u8], games: &[String]) -> bool {
	let comm = comm.trim().to_lowercase();
	let first = cmd.split(|b| *b == 0).next().unwrap_or_default();
	let first = String::from_utf8_lossy(first).to_lowercase();
	// only the file name: a folder called "vrchat-something" is not the game
	let exe = first.rsplit(['/', '\\']).next().unwrap_or_default();
	// the program name too: comm of Wine games is cut to 15 characters
	for name in [comm.as_str(), exe] {
		if !HELPER_PREFIXES.iter().any(|h| name.starts_with(h))
			&& games.iter().any(|g| !g.is_empty() && name.contains(g.as_str()))
		{
			return true;
		}
	}
	// pieces like "appid=438100 " (Steam games) or a path are looked for in the whole command line
	if cmd.is_empty() {
		return false;
	}
	let whole = String::from_utf8_lossy(cmd).replace('\0', " ").to_lowercase();
	games
		.iter()
		.any(|g| g.contains(['=', '/', ' ', '.']) && whole.contains(g.as_str()))
}

fn process_matches(pid: u32, games: &[String]) -> bool {
	let p = std::path::Path::new("/proc").join(pid.to_string());
	let Ok(comm) = std::fs::read(p.join("comm")) else {
		return false;
	};
	let cmd = std::fs::read(p.join("cmdline")).unwrap_or_default();
	matches(&String::from_utf8_lossy(&comm), &cmd, games)
}

/// The process of a running game from `games`. `last` = the one found before: while it lives only
/// that one is looked at (cheap), so the caller can ask often and notice the exit at once.
pub fn find_running(games: &[String], last: Option<u32>) -> Option<u32> {
	if let Some(pid) = last
		&& process_matches(pid, games)
	{
		return last;
	}
	std::fs::read_dir("/proc")
		.ok()?
		.flatten()
		.filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
		.find(|pid| process_matches(*pid, games))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn m(comm: &str, cmd: &str) -> bool {
		matches(comm, cmd.as_bytes(), &["vrchat".to_string(), "appid=620980 ".to_string()])
	}

	#[test]
	fn game_counts() {
		assert!(m("VRChat.exe\n", "Z:\\common\\VRChat\\VRChat.exe\0--no-vr\0"));
		assert!(m("Main", "C:\\x\\VRChat.exe\0"));
		assert!(m("reaper", "/x/reaper\0SteamLaunch\0AppId=620980\0--\0game\0"));
	}

	#[test]
	fn helpers_do_not_count() {
		assert!(!m("vrchat-rejoin\n", "/usr/bin/python3\0/home/u/.local/share/vrchat-auto-rejoin/auto_rejoin.py\0"));
		assert!(!m("vrchat-kicks", "python3\0/home/u/.local/bin/vrchat-kicks\0"));
		assert!(!m("python3", "/home/u/vrchat-stream/.venv/bin/python3\0x.py\0"));
		assert!(!m("java", "/usr/lib/jvm/jre-25/bin/java\0-Dx=minecraft\0"));
	}
}
