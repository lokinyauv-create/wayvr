//! 3D controller models shown by WayVR (OpenXR/Monado) in place of the real controllers.
//!
//! Models live in `~/.config/wayvr/controllers/<folder>/manifest.json` (format: `controllers/README.md`
//! in the source tree, copied next to the models on first start). This file only describes
//! the manifest, lists the models and stores the choice; meshes are loaded by the renderer.
//!
//! Created with Claude (AI).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config_io::get_config_root;

/// Id of the model built from the Valve Index files of an installed SteamVR
pub const BUILTIN_INDEX_ID: &str = "valve-index";

/// Offset of the Index model (it is stored in SteamVR's tracking frame) relative to the OpenXR grip pose
pub const INDEX_OFFSET_POSITION: [f32; 3] = [0.0, -0.013, -0.107];

/// How the example folder looks like when it is created on first start
const EXAMPLE_FILES: &[(&str, &[u8])] = &[
	("manifest.json", include_bytes!("../../controllers/example-wand/manifest.json")),
	("wand.obj", include_bytes!("../../controllers/example-wand/wand.obj")),
	("wand.png", include_bytes!("../../controllers/example-wand/wand.png")),
];
const README: &[u8] = include_bytes!("../../controllers/README.md");

fn one() -> f32 {
	1.0
}

/// One hand of a model
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HandSpec {
	/// `.obj` or `.glb` (or `.gltf` with its files beside it), path relative to the model folder
	pub model: String,
	/// optional picture (PNG/JPG); for `.glb` the picture inside the file is used when this is missing
	#[serde(default)]
	pub texture: Option<String>,
	#[serde(default = "one")]
	pub scale: f32,
	/// offset from the controller's grip pose, meters (x right, y up, z back), in the model's own axes
	#[serde(default)]
	pub position: [f32; 3],
	/// rotation in degrees around x, y, z (applied in that order)
	#[serde(default)]
	pub rotation: [f32; 3],
	/// colour multiplier `[r, g, b, a]` 0..1 (default white); with no texture it is the model's colour
	#[serde(default)]
	pub color: Option<[f32; 4]>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Manifest {
	#[serde(default)]
	pub name: String,
	#[serde(default)]
	pub author: String,
	#[serde(default)]
	pub description: String,
	#[serde(default)]
	pub left: Option<HandSpec>,
	#[serde(default)]
	pub right: Option<HandSpec>,
	/// when only `right` is given: the left controller shows the same model mirrored
	#[serde(default)]
	pub mirror_left_from_right: bool,
	/// `"grip"` (default) or `"aim"`: which controller pose the offsets are measured from
	#[serde(default)]
	pub pose: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ModelEntry {
	/// the folder name (or [`BUILTIN_INDEX_ID`])
	pub id: String,
	pub name: String,
	pub author: String,
	pub description: String,
	/// `None` for the built-in Index model
	pub dir: Option<PathBuf>,
}

/// What the user has chosen; saved to `controllers/selected.json`
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Selection {
	#[serde(default = "def_true")]
	pub enabled: bool,
	#[serde(default = "def_model")]
	pub model: String,
}

fn def_true() -> bool {
	true
}
fn def_model() -> String {
	BUILTIN_INDEX_ID.to_string()
}

impl Default for Selection {
	fn default() -> Self {
		Self {
			enabled: true,
			model: def_model(),
		}
	}
}

pub fn controllers_root() -> PathBuf {
	get_config_root().join("controllers")
}

fn selection_path() -> PathBuf {
	controllers_root().join("selected.json")
}

pub fn load_selection() -> Selection {
	std::fs::read_to_string(selection_path())
		.ok()
		.and_then(|t| serde_json::from_str(&t).ok())
		.unwrap_or_default()
}

pub fn save_selection(sel: &Selection) {
	let _ = std::fs::create_dir_all(controllers_root());
	match serde_json::to_string_pretty(sel) {
		Ok(text) => {
			if let Err(e) = std::fs::write(selection_path(), text) {
				log::error!("Cannot save the controller model choice: {e}");
			}
		}
		Err(e) => log::error!("Cannot save the controller model choice: {e}"),
	}
}

/// Modification time of the choice file, to notice a change made by the settings tab
pub fn selection_mtime() -> Option<std::time::SystemTime> {
	std::fs::metadata(selection_path()).and_then(|m| m.modified()).ok()
}

/// The two folders with the Valve Index models of an installed SteamVR
pub fn find_steamvr_index_dirs() -> Option<(PathBuf, PathBuf)> {
	let home = PathBuf::from(std::env::var_os("HOME")?);
	let candidates = [
		home.join(".local/share/Steam"),
		home.join(".steam/steam"),
		home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
	];
	for steam in candidates {
		let base = steam.join("steamapps/common/SteamVR/drivers/indexcontroller/resources/rendermodels");
		let left = base.join("valve_controller_knu_1_0_left");
		let right = base.join("valve_controller_knu_1_0_right");
		if left.join("valve_controller_knu_1_0_left.obj").is_file()
			&& right.join("valve_controller_knu_1_0_right.obj").is_file()
		{
			return Some((left, right));
		}
	}
	None
}

pub fn read_manifest(dir: &Path) -> Option<Manifest> {
	let text = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
	match serde_json::from_str::<Manifest>(&text) {
		Ok(m) => Some(m),
		Err(e) => {
			log::warn!("Controller model {}: bad manifest.json: {e}", dir.display());
			None
		}
	}
}

/// The built-in model first (when SteamVR is installed), then every folder with a valid manifest
pub fn list_models() -> Vec<ModelEntry> {
	let mut out = Vec::new();
	if find_steamvr_index_dirs().is_some() {
		out.push(ModelEntry {
			id: BUILTIN_INDEX_ID.to_string(),
			name: "Valve Index".to_string(),
			author: "Valve (files of your SteamVR)".to_string(),
			description: "The Knuckles model SteamVR shows".to_string(),
			dir: None,
		});
	}
	if let Ok(rd) = std::fs::read_dir(controllers_root()) {
		let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
		dirs.sort();
		for dir in dirs {
			let Some(id) = dir.file_name().map(|n| n.to_string_lossy().to_string()) else {
				continue;
			};
			let Some(m) = read_manifest(&dir) else {
				continue;
			};
			out.push(ModelEntry {
				name: if m.name.is_empty() { id.clone() } else { m.name },
				author: m.author,
				description: m.description,
				id,
				dir: Some(dir),
			});
		}
	}
	out
}

/// First start: put the template model and the format description into `~/.config/wayvr/controllers`
pub fn install_example_if_missing() {
	let root = controllers_root();
	if root.exists() {
		return;
	}
	let example = root.join("example-wand");
	if std::fs::create_dir_all(&example).is_err() {
		return;
	}
	for (name, data) in EXAMPLE_FILES {
		let _ = std::fs::write(example.join(name), data);
	}
	let _ = std::fs::write(root.join("README.md"), README);
}
