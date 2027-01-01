//! How a Steam game is started. A game with several launch options (VRChat: in VR or on the desktop) makes Steam
//! ask each time, in a window that is hard to reach from the headset. `steam://launch/<id>/<type>` names the option
//! instead, so nothing is asked. The options come from Steam's own `appcache/appinfo`, the choice of the user is
//! kept in `game_launch.json`; until they choose, a game that can run in VR starts in VR.

use std::{collections::BTreeMap, path::Path, path::PathBuf};
use wlx_common::config_io;

/// Stored instead of a type: let Steam ask as before
pub const ASK: &str = "ask";

#[derive(Clone, Debug, PartialEq)]
pub struct LaunchOption {
	pub kind: String, // "vr", "openxr", "default", "option1"...
	pub description: String,
	pub no_vr: bool, // the VR switch of the game is turned off
}

impl LaunchOption {
	pub fn is_vr(&self) -> bool {
		matches!(self.kind.as_str(), "vr" | "openxr")
	}
}

enum Value {
	Obj(Vec<(String, Value)>),
	Str(String),
	Num(u64),
}

impl Value {
	fn get(&self, key: &str) -> Option<&Value> {
		let Value::Obj(items) = self else { return None };
		items.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
	}

	fn text(&self, key: &str) -> String {
		match self.get(key) {
			Some(Value::Str(s)) => s.clone(),
			Some(Value::Num(n)) => n.to_string(),
			_ => String::new(),
		}
	}
}

const MAGIC: u32 = 0x0756_442a;
const HEADER: usize = 44;
const ENTRY: usize = 80;
const SHA1: usize = 20;

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
	Some(u32::from_le_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn read_obj(d: &[u8], at: &mut usize, keys: &[&[u8]], depth: u32) -> Option<Value> {
	if depth > 32 {
		return None;
	}
	let mut items = Vec::new();
	loop {
		let kind = *d.get(*at)?;
		*at += 1;
		if kind == 8 {
			return Some(Value::Obj(items));
		}
		let key = String::from_utf8_lossy(keys.get(u32_at(d, *at)? as usize)?).into_owned();
		*at += 4;
		let value = match kind {
			0 => read_obj(d, at, keys, depth + 1)?,
			1 => {
				let rest = d.get(*at..)?;
				let len = rest.iter().position(|b| *b == 0)?;
				*at += len + 1;
				Value::Str(String::from_utf8_lossy(&rest[..len]).into_owned())
			}
			2 => {
				*at += 4;
				Value::Num(u64::from(u32_at(d, *at - 4)?))
			}
			7 => {
				*at += 8;
				Value::Num(u64::from_le_bytes(d.get(*at - 8..*at)?.try_into().ok()?))
			}
			_ => return None, // a type that Steam did not have when this was written
		};
		items.push((key, value));
	}
}

/// One file of the app cache: header, table of apps, table of key names, then the data of the apps
fn find_app(d: &[u8], app_id: u32) -> Option<Value> {
	if u32_at(d, 0)? != MAGIC {
		return None;
	}
	let (count, table_len, strings_len) = (u32_at(d, 16)? as usize, u32_at(d, 20)? as usize, u32_at(d, 28)? as usize);
	let entry = (0..count).map(|i| HEADER + i * ENTRY).find(|at| u32_at(d, *at) == Some(app_id))?;
	let strings = HEADER.checked_add(table_len)?;
	let data = strings.checked_add(strings_len)?;
	let keys: Vec<&[u8]> = d.get(strings..data)?.split(|b| *b == 0).collect();
	let mut at = data.checked_add(u32_at(d, entry + 4)? as usize)?.checked_add(SHA1)?;
	read_obj(d, &mut at, &keys, 0)
}

fn options_of(app: &Value, beta: &str) -> Vec<LaunchOption> {
	let Some(Value::Obj(launch)) = app.get("appinfo").unwrap_or(app).get("config").and_then(|c| c.get("launch")) else {
		return Vec::new();
	};
	// what Steam would list for the Windows build (Proton) or for the native one, whichever has more to ask
	let list = |os: &str| -> Vec<LaunchOption> {
		launch
			.iter()
			.filter(|(_, o)| {
				let c = |key: &str| o.get("config").map(|c| c.text(key)).unwrap_or_default();
				let oslist = c("oslist");
				let betas = c("BetaKey");
				(oslist.is_empty() || oslist.split(',').any(|s| s.trim() == os))
					&& (betas.is_empty() || betas.split(',').any(|s| s.trim() == beta))
					&& c("ownsdlc").is_empty()
			})
			.map(|(_, o)| {
				let args = o.text("arguments").to_lowercase();
				LaunchOption {
					kind: o.text("type").to_lowercase(),
					description: o.text("description"),
					no_vr: ["-no-vr", "-novr", "-nohmd"].iter().any(|a| args.contains(a)),
				}
			})
			.collect()
	};
	let (windows, linux) = (list("windows"), list("linux"));
	if linux.len() > windows.len() { linux } else { windows }
}

/// Those that can be named in the address, if there is anything to ask at all
fn choices_of(all: Vec<LaunchOption>) -> Vec<LaunchOption> {
	let mut res: Vec<LaunchOption> = Vec::new();
	if all.len() < 2 {
		return res;
	}
	for o in all {
		// "none" has no name of its own; an Oculus runtime does not exist here; of two equal types Steam takes one
		if !matches!(o.kind.as_str(), "" | "none" | "othervr" | "openvroverlay") && res.iter().all(|r| r.kind != o.kind) {
			res.push(o);
		}
	}
	res.sort_by_key(|o| !o.is_vr()); // VR first
	res
}

fn beta_of(steam_root: &Path, app_id: &str) -> String {
	// (the branch is also written for games in other libraries, but only a beta tester misses an option then)
	std::fs::read_to_string(steam_root.join(format!("steamapps/appmanifest_{app_id}.acf")))
		.ok()
		.and_then(|t| {
			let line = t.lines().find(|l| l.trim_start().to_lowercase().starts_with("\"betakey\""))?;
			line.split('"').nth(3).map(str::to_string)
		})
		.unwrap_or_default()
}

/// The ways to start this game; empty if Steam has nothing to ask (or its files look unlike what we know)
pub fn choices_in(steam_root: &Path, app_id: &str) -> Vec<LaunchOption> {
	let Ok(id) = app_id.parse::<u32>() else { return Vec::new() };
	let files = std::fs::read_dir(steam_root.join("appcache/appinfo")).into_iter().flatten().flatten();
	for f in files {
		if let Some(app) = std::fs::read(f.path()).ok().and_then(|d| find_app(&d, id)) {
			return choices_of(options_of(&app, &beta_of(steam_root, app_id)));
		}
	}
	Vec::new()
}

pub fn choices(app_id: &str) -> Vec<LaunchOption> {
	super::steam_utils::get_steam_root().map(|r| choices_in(&r, app_id)).unwrap_or_default()
}

type Store = BTreeMap<String, String>;

fn store_path() -> PathBuf {
	config_io::get_config_root().join("game_launch.json")
}

fn load(path: &Path) -> Store {
	std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save(path: &Path, app_id: &str, kind: &str) -> anyhow::Result<()> {
	let mut store = load(path);
	store.insert(app_id.to_string(), kind.to_string());
	let tmp = path.with_extension("json.new");
	std::fs::write(&tmp, serde_json::to_string_pretty(&store)?)?;
	std::fs::rename(&tmp, path)?;
	Ok(())
}

pub fn remember(app_id: &str, kind: &str) -> anyhow::Result<()> {
	save(&store_path(), app_id, kind)
}

/// What is used now: a type, or `ASK`
fn pick(stored: Option<&str>, choices: &[LaunchOption]) -> String {
	if let Some(s) = stored
		&& (s == ASK || choices.iter().any(|o| o.kind == s))
	{
		return s.to_string();
	}
	choices.iter().find(|o| o.is_vr()).map_or(ASK, |o| &o.kind).to_string()
}

pub fn current(app_id: &str, choices: &[LaunchOption]) -> String {
	pick(load(&store_path()).get(app_id).map(String::as_str), choices)
}

fn url(app_id: &str, kind: &str) -> String {
	match kind {
		ASK => format!("steam://rungameid/{app_id}"),
		"vr" => format!("steam://launch/{app_id}/VR"), // as Steam itself writes it
		kind => format!("steam://launch/{app_id}/{kind}"),
	}
}

/// The address that starts the game the chosen way
pub fn url_for(app_id: &str) -> String {
	url(app_id, &current(app_id, &choices(app_id)))
}

/// A Steam game started from its shortcut in the list of apps: `steam steam://rungameid/438100`
pub fn rewrite_args(args: &str) -> String {
	const PAT: &str = "steam://rungameid/";
	let Some(at) = args.find(PAT) else { return args.to_string() };
	let rest = &args[at + PAT.len()..];
	let id = &rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())];
	if id.is_empty() {
		return args.to_string();
	}
	args.replacen(&format!("{PAT}{id}"), &url_for(id), 1)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Builds a file of the app cache, as Steam writes it
	struct Maker {
		keys: Vec<String>,
		data: Vec<u8>,
	}

	impl Maker {
		fn key(&mut self, kind: u8, k: &str) {
			let i = self.keys.iter().position(|x| x == k).unwrap_or_else(|| {
				self.keys.push(k.into());
				self.keys.len() - 1
			});
			self.data.push(kind);
			self.data.extend((i as u32).to_le_bytes());
		}
		fn text(&mut self, k: &str, v: &str) {
			self.key(1, k);
			self.data.extend(v.as_bytes());
			self.data.push(0);
		}
		fn file(self, id: u32) -> Vec<u8> {
			let strings: Vec<u8> = self.keys.iter().flat_map(|k| k.bytes().chain([0])).collect();
			let mut f = Vec::new();
			let head = [MAGIC, 1, 0, 256, 1, ENTRY as u32, self.keys.len() as u32, strings.len() as u32, self.data.len() as u32, 0, 0];
			f.extend(head.iter().flat_map(|n| n.to_le_bytes()));
			f.extend([id, 0, self.data.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
			f.resize(HEADER + ENTRY, 0);
			f.extend(strings);
			f.extend(self.data);
			f
		}
	}

	/// (type, description, arguments, oslist, beta)
	fn file(id: u32, options: &[[&str; 5]]) -> Vec<u8> {
		let mut m = Maker { keys: vec![], data: vec![0; SHA1] };
		m.key(0, "appinfo");
		m.key(2, "appid");
		m.data.extend(id.to_le_bytes());
		m.key(0, "config");
		m.key(0, "launch");
		for (i, [kind, description, args, os, beta]) in options.iter().enumerate() {
			m.key(0, &i.to_string());
			m.text("type", kind);
			m.text("description", description);
			m.text("arguments", args);
			m.key(0, "config");
			m.text("oslist", os);
			if !beta.is_empty() {
				m.text("BetaKey", beta);
			}
			m.data.extend([8, 8]);
		}
		m.data.extend([8, 8, 8, 8]);
		m.file(id)
	}

	fn kinds(options: &[[&str; 5]]) -> Vec<String> {
		let app = find_app(&file(7, options), 7).unwrap();
		choices_of(options_of(&app, "")).into_iter().map(|o| o.kind).collect()
	}

	const VRCHAT: [[&str; 5]; 3] = [
		["vr", "VRChat", "", "windows", ""],
		["option1", "in Desktop (Non-VR) Mode", "--no-vr", "windows", ""],
		["openxr", "", "", "android", ""],
	];

	#[test]
	fn vrchat_starts_in_vr_until_told_otherwise() {
		let app = find_app(&file(438_100, &VRCHAT), 438_100).unwrap();
		let c = choices_of(options_of(&app, ""));
		assert_eq!(c.len(), 2);
		assert!(c[0].is_vr() && !c[0].no_vr && c[1].no_vr);
		assert_eq!(url("438100", &pick(None, &c)), "steam://launch/438100/VR");
		assert_eq!(url("438100", &pick(Some("option1"), &c)), "steam://launch/438100/option1");
		assert_eq!(url("438100", &pick(Some(ASK), &c)), "steam://rungameid/438100");
		assert_eq!(pick(Some("option9"), &c), "vr"); // the game no longer has it
	}

	#[test]
	fn nothing_to_choose_means_the_old_address() {
		assert!(kinds(&[["vr", "", "", "windows", ""]]).is_empty());
		assert!(kinds(&[["default", "", "", "windows", ""], ["default", "", "", "macos", ""], ["vr", "", "", "windows", "test"]]).is_empty());
		assert_eq!(url("5", &pick(None, &[])), "steam://rungameid/5");
	}

	#[test]
	fn vr_first_and_only_what_can_be_named() {
		assert_eq!(kinds(&[["default", "", "", "windows", ""], ["vr", "", "", "windows", ""], ["none", "x", "", "", ""], ["othervr", "", "", "", ""]]), ["vr", "default"]);
		assert_eq!(kinds(&[["option3", "a", "", "", ""], ["option3", "b", "", "", ""]]), ["option3"]);
	}

	#[test]
	fn broken_files_are_not_followed() {
		let whole = file(7, &VRCHAT);
		for n in 0..whole.len() {
			let _ = find_app(&whole[..n], 7);
			let mut bad = whole.clone();
			bad[n] ^= 0xff;
			let _ = find_app(&bad, 7).map(|a| options_of(&a, ""));
		}
		assert!(find_app(&whole, 8).is_none());
	}

	#[test]
	fn the_choice_is_kept() {
		let p = std::env::temp_dir().join(format!("wayvr-launch-test-{}.json", std::process::id()));
		save(&p, "1", "vr").unwrap();
		save(&p, "2", ASK).unwrap();
		save(&p, "1", "option1").unwrap();
		assert_eq!(load(&p).into_iter().collect::<Vec<_>>(), [("1".into(), "option1".into()), ("2".into(), ASK.into())]);
		std::fs::remove_file(&p).unwrap();
	}

	#[test]
	fn other_shortcuts_stay_as_they_are() {
		assert_eq!(rewrite_args("steam://open/games"), "steam://open/games");
		assert_eq!(rewrite_args("steam://rungameid/"), "steam://rungameid/");
		assert_eq!(rewrite_args("--x"), "--x");
	}

	/// With the files of a real Steam: STEAM_ROOT=~/.steam/steam cargo test real_steam -- --ignored --nocapture
	#[test]
	#[ignore]
	fn real_steam() {
		let root = PathBuf::from(std::env::var("STEAM_ROOT").unwrap());
		for id in ["438100", "275850", "739630", "548430", "221100", "801550", "629730", "2669410", "8500"] {
			let c = choices_in(&root, id);
			println!("{id}: {} <- {c:?}", url(id, &pick(None, &c)));
		}
	}
}
