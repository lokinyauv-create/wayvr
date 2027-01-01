use keyvalues_parser::{Obj, Vdf};
use serde::{Deserialize, Serialize};
use std::{
	hash::{Hash, Hasher},
	path::PathBuf,
};

#[derive(Clone)]
pub struct SteamUtils {
	steam_root: PathBuf,
}

pub fn get_steam_root() -> anyhow::Result<PathBuf> {
	let home = PathBuf::from(std::env::var("HOME")?);

	let steam_paths: [&str; 3] = [
		".steam/steam",
		".steam/debian-installation",
		".var/app/com.valvesoftware.Steam/data/Steam",
	];
	let Some(steam_path) = steam_paths.iter().map(|path| home.join(path)).find(|p| p.exists()) else {
		anyhow::bail!("Couldn't find Steam installation in search paths");
	};

	Ok(steam_path)
}

pub type AppID = String;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppManifest {
	pub app_id: AppID,
	pub run_game_id: AppID,
	pub name: String,
	pub raw_state_flags: u64, // documentation: https://github.com/lutris/lutris/blob/master/docs/steam.rst
	pub last_played: Option<u64>, // unix timestamp
}

// TODO @oo8dev: game sort methods
#[allow(dead_code)]
pub enum GameSortMethod {
	None,
	NameAsc,
	NameDesc,
	PlayDateDesc,
}

fn get_obj_first<'a>(obj: &'a Obj<'_>, key: &str) -> Option<&'a Obj<'a>> {
	obj.get(key)?.first()?.get_obj()
}

fn get_str_first<'a>(obj: &'a Obj<'_>, key: &str) -> Option<&'a str> {
	obj.get(key)?.first()?.get_str()
}

/// The folders of all Steam libraries
fn vdf_parse_libraryfolders<'a>(vdf_root: &'a Vdf<'a>) -> Option<Vec<PathBuf>> {
	let folders = vdf_root.value.get_obj()?;
	Some(
		(0..)
			.map_while(|num: u32| get_obj_first(folders, &num.to_string()))
			.filter_map(|f| get_str_first(f, "path").map(PathBuf::from))
			.collect(),
	)
}

/// The games are taken from the manifests themselves: the list inside `libraryfolders.vdf` is written by Steam
/// only now and then, so a game installed a minute ago would be missing
fn find_manifests(libraries: &[PathBuf]) -> Vec<AppEntry> {
	let mut res: Vec<AppEntry> = Vec::new();
	for lib in libraries {
		for e in std::fs::read_dir(lib.join("steamapps")).into_iter().flatten().flatten() {
			let name = e.file_name();
			let Some(id) = name.to_str().and_then(|n| n.strip_prefix("appmanifest_")?.strip_suffix(".acf")) else {
				continue;
			};
			if id.parse::<u64>().is_ok() && res.iter().all(|r| r.app_id != id) {
				res.push(AppEntry { app_id: id.to_string(), manifest: e.path() });
			}
		}
	}
	res.sort_by(|a, b| a.app_id.cmp(&b.app_id));
	res
}

fn vdf_parse_appstate<'a>(app_id: AppID, vdf_root: &'a Vdf<'a>) -> Option<AppManifest> {
	let app_state_obj = vdf_root.value.get_obj()?;

	let name = app_state_obj.get("name")?.first()?.get_str()?;

	let raw_state_flags = app_state_obj
		.get("StateFlags")?
		.first()?
		.get_str()?
		.parse::<u64>()
		.ok()?;

	let last_played = match app_state_obj.get("LastPlayed") {
		Some(s) => Some(s.first()?.get_str()?.parse::<u64>().ok()?),
		None => None,
	};

	Some(AppManifest {
		app_id: app_id.clone(),
		run_game_id: app_id,
		name: String::from(name),
		raw_state_flags,
		last_played,
	})
}

struct AppEntry {
	pub manifest: PathBuf,
	pub app_id: AppID,
}

pub fn launch(app_id: &AppID) -> anyhow::Result<()> {
	let url = super::steam_launch::url_for(app_id);
	log::info!("Launching Steam game: {url}");
	call_steam(&url)?;
	Ok(())
}

pub fn stop(app_id: AppID, force_kill: bool) -> anyhow::Result<()> {
	log::info!("Stopping Steam game with AppID {}", app_id);

	for game in list_running_games()? {
		if game.app_id != app_id {
			continue;
		}

		log::info!("Killing process with PID {} and its children", game.pid);
		let _ = std::process::Command::new("pkill")
			.arg(if force_kill { "-9" } else { "-15" })
			.arg("-P")
			.arg(format!("{}", game.pid))
			.spawn()?;
	}
	Ok(())
}

#[derive(Serialize)]
pub struct RunningGame {
	pub app_id: AppID,
	pub pid: i32,
}

pub fn list_running_games() -> anyhow::Result<Vec<RunningGame>> {
	let mut res = Vec::<RunningGame>::new();

	let entries = std::fs::read_dir("/proc")?;
	for entry in entries.into_iter().flatten() {
		let path_cmdline = entry.path().join("cmdline");
		let Ok(cmdline) = std::fs::read(path_cmdline) else {
			continue;
		};

		let proc_file_name = entry.file_name();
		let Some(pid) = proc_file_name.to_str() else {
			continue;
		};

		let Ok(pid) = pid.parse::<i32>() else {
			continue;
		};

		let args: Vec<&str> = cmdline
			.split(|byte| *byte == 0x00)
			.filter_map(|arg| std::str::from_utf8(arg).ok())
			.collect();

		let mut has_steam_launch = false;
		for arg in &args {
			if *arg == "SteamLaunch" {
				has_steam_launch = true;
				break;
			}
		}

		if !has_steam_launch {
			continue;
		}

		// Running game process found. Parse AppID
		for arg in &args {
			let pat = "AppId=";
			let Some(pos) = arg.find(pat) else {
				continue;
			};

			if pos != 0 {
				continue;
			}

			let Some((_, second)) = arg.split_at_checked(pat.len()) else {
				continue;
			};

			let Ok(app_id_num) = second.parse::<u64>() else {
				continue;
			};

			// AppID found. Add it to the list
			res.push(RunningGame {
				app_id: app_id_num.to_string(),
				pid,
			});

			break;
		}
	}

	Ok(res)
}

fn call_steam(arg: &str) -> anyhow::Result<()> {
	match std::process::Command::new("xdg-open").arg(arg).spawn() {
		Ok(_) => Ok(()),
		Err(_) => {
			std::process::Command::new("steam").arg(arg).spawn()?;
			Ok(())
		}
	}
}

impl SteamUtils {
	fn get_dir_steamapps(&self) -> PathBuf {
		self.steam_root.join("steamapps")
	}

	pub fn new() -> anyhow::Result<Self> {
		let steam_root = get_steam_root()?;

		Ok(Self { steam_root })
	}

	fn get_app_manifest(&self, app_entry: &AppEntry) -> anyhow::Result<AppManifest> {
		let vdf_data = std::fs::read_to_string(&app_entry.manifest)?;
		let vdf_root = keyvalues_parser::parse(&vdf_data)?.into_vdf();

		let Some(manifest) = vdf_parse_appstate(app_entry.app_id.clone(), &vdf_root) else {
			anyhow::bail!("Failed to parse AppState");
		};

		Ok(manifest)
	}

	fn libraries(&self) -> anyhow::Result<Vec<PathBuf>> {
		let vdf_data = std::fs::read_to_string(self.get_dir_steamapps().join("libraryfolders.vdf"))?;
		let vdf_root = keyvalues_parser::parse(&vdf_data)?.into_vdf();
		vdf_parse_libraryfolders(&vdf_root).ok_or_else(|| anyhow::anyhow!("Failed to fetch Steam libraries"))
	}

	/// Changes when a manifest is written, added or removed: cheap, nothing is read but the dates
	pub fn manifests_stamp(&self) -> u64 {
		let mut h = std::hash::DefaultHasher::new();
		for e in find_manifests(&self.libraries().unwrap_or_default()) {
			e.app_id.hash(&mut h);
			e.manifest.metadata().and_then(|m| m.modified()).ok().hash(&mut h);
		}
		h.finish()
	}

	pub fn list_installed_games(&self, sort_method: GameSortMethod) -> anyhow::Result<Vec<AppManifest>> {
		let apps = find_manifests(&self.libraries()?);

		let mut games: Vec<AppManifest> = apps
			.iter()
			.filter_map(|app_entry| {
				let manifest = match self.get_app_manifest(app_entry) {
					Ok(manifest) => manifest,
					Err(e) => {
						log::warn!(
							"Failed to get app manifest for AppID {}: {}. This entry won't show.",
							app_entry.app_id,
							e
						);
						return None;
					}
				};
				Some(manifest)
			})
			.collect();

		match sort_method {
			GameSortMethod::None => {}
			GameSortMethod::NameAsc => {
				games.sort_by(|a, b| a.name.cmp(&b.name));
			}
			GameSortMethod::NameDesc => {
				games.sort_by(|a, b| b.name.cmp(&a.name));
			}
			GameSortMethod::PlayDateDesc => {
				games.sort_by_key(|b| std::cmp::Reverse(b.last_played));
			}
		}

		Ok(games)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_new_game_is_seen_at_once_and_a_removed_one_is_gone() {
		let root = std::env::temp_dir().join(format!("wayvr-steam-test-{}", std::process::id()));
		let apps = root.join("steamapps");
		std::fs::create_dir_all(&apps).unwrap();
		// (the list of apps in this file is out of date, as in life)
		std::fs::write(apps.join("libraryfolders.vdf"), format!("\"libraryfolders\"\n{{\n\"0\"\n{{\n\"path\" \"{}\"\n\"apps\"\n{{\n\"1\" \"5\"\n}}\n}}\n}}\n", root.display())).unwrap();
		let put = |id: u32, name: &str, played: u32| std::fs::write(apps.join(format!("appmanifest_{id}.acf")), format!("\"AppState\"\n{{\n\"name\" \"{name}\"\n\"StateFlags\" \"4\"\n\"LastPlayed\" \"{played}\"\n}}\n")).unwrap();
		let s = SteamUtils { steam_root: root.clone() };
		let names = || s.list_installed_games(GameSortMethod::PlayDateDesc).unwrap().into_iter().map(|g| g.name).collect::<Vec<_>>();
		put(1, "One", 10);
		let before = s.manifests_stamp();
		assert_eq!(names(), ["One"]);
		assert_eq!(s.manifests_stamp(), before);
		put(2, "Two", 20);
		assert_ne!(s.manifests_stamp(), before);
		assert_eq!(names(), ["Two", "One"]);
		std::fs::remove_file(apps.join("appmanifest_1.acf")).unwrap();
		assert_eq!(names(), ["Two"]);
		std::fs::remove_dir_all(&root).unwrap();
	}
}
