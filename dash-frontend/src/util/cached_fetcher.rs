use std::{
	path::PathBuf,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::util::{networking::http_client, steam_utils::AppID};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use strum::AsRefStr;
use wlx_common::cache_dir;

fn get_unix_timestamp() -> u64 {
	SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, AsRefStr)]
#[serde(rename_all = "snake_case")]
pub enum SupporterTier {
	Platinum,
	Gold,
	Silver,
	Bronze,
}

impl SupporterTier {
	pub fn pretty_str(self) -> String {
		format!("{self:?} Tier")
	}

	pub const fn color_str(self) -> &'static str {
		match self {
			Self::Platinum => "#aaffff",
			Self::Gold => "#ffffaa",
			Self::Silver => "#cccccc",
			Self::Bronze => "#ffaa66",
		}
	}

	pub const fn tickets(self) -> u32 {
		match self {
			Self::Platinum => 20,
			Self::Gold => 10,
			Self::Silver => 5,
			Self::Bronze => 1,
		}
	}
}

#[derive(Serialize, Deserialize)]
pub struct Supporter {
	pub username: String,
	pub date: String,
	pub tier: SupporterTier,
	pub contribution_count: u32,
}

impl Supporter {
	pub const fn tickets(&self) -> u32 {
		self.tier.tickets()
	}
}

#[derive(Serialize, Deserialize)]
pub struct Supporters {
	pub time_window_days: u32,
	pub supporters: Vec<Supporter>,
}

#[derive(Serialize, Deserialize)]
struct SupportersFile {
	fetch_timestamp: u64,
	supporters: Option<Supporters>, // empty in case of server/network failure
}

pub async fn request_supporters() -> Option<Supporters> {
	let cache_file_path = "supporters_v1.json";
	const CACHE_DURATION_SECS: u64 = 7200;
	let current_timestamp = get_unix_timestamp();

	if let Some(data) = cache_dir::get_data(cache_file_path).await
		&& let Ok(string) = str::from_utf8(&data)
		&& let Ok(file) = serde_json::from_str::<SupportersFile>(string)
		&& file.fetch_timestamp + CACHE_DURATION_SECS > current_timestamp
	{
		return file.supporters;
	}

	// perform request
	let mut supporters_file = SupportersFile {
		fetch_timestamp: current_timestamp,
		supporters: None,
	};

	let url = "https://wayvr.org/files/supporters_v1.json";
	if let Ok(res) = http_client::get_simple(url).await
		&& let Ok(supporters) = res.into_json::<Supporters>()
	{
		supporters_file.supporters = Some(supporters);
	}

	let json = serde_json::to_string_pretty(&supporters_file).unwrap() /* safe */;

	cache_dir::set_data(cache_file_path, json.as_bytes()).await.ok()?;

	supporters_file.supporters
}

pub struct CoverArt {
	// can be empty in case if data couldn't be fetched (use a fallback image then)
	pub compressed_image_data: Vec<u8>,
	/// a wide picture (store header / hero) used because the game has no portrait cover
	pub landscape: bool,
}

impl CoverArt {
	fn portrait(data: Vec<u8>) -> Self {
		Self { compressed_image_data: data, landscape: false }
	}
	fn wide(data: Vec<u8>) -> Self {
		Self { compressed_image_data: data, landscape: true }
	}
}

/// The newest picture of a game in Steam's own cache whose name begins with one of `names`:
/// `appcache/librarycache/<id>/…`, in newer Steam inside a hash-named sub folder; older Steam: `<id>_<name>`
/// beside the folders. Steam keeps this cache up to date itself.
fn newest_picture(caches: &[PathBuf], app_id: &str, names: &[&str]) -> Option<(SystemTime, PathBuf)> {
	let wanted = |file: &str| names.iter().any(|n| file.starts_with(n)) && (file.ends_with(".jpg") || file.ends_with(".png"));
	let mut best: Option<(SystemTime, PathBuf)> = None;
	let mut offer = |path: PathBuf| {
		if let Ok(m) = path.metadata()
			&& m.is_file()
			&& m.len() > 0
			&& let Ok(t) = m.modified()
			&& best.as_ref().is_none_or(|b| t > b.0)
		{
			best = Some((t, path));
		}
	};
	for cache in caches {
		for name in names {
			offer(cache.join(format!("{app_id}_{name}.jpg")));
		}
		let dir = cache.join(app_id);
		let mut dirs = vec![dir.clone()];
		if let Ok(rd) = std::fs::read_dir(&dir) {
			dirs.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
		}
		for d in dirs {
			for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
				if e.file_name().to_str().is_some_and(wanted) {
					offer(e.path());
				}
			}
		}
	}
	best
}

fn steam_picture(app_id: &str, names: &[&str]) -> Option<(SystemTime, PathBuf)> {
	let home = PathBuf::from(std::env::var_os("HOME")?);
	let caches = [
		".steam/steam",
		".local/share/Steam",
		".steam/debian-installation",
		".var/app/com.valvesoftware.Steam/data/Steam",
	]
	.map(|root| home.join(root).join("appcache/librarycache"));
	newest_picture(&caches, app_id, names)
}

const PORTRAIT: &[&str] = &["library_600x900", "library_capsule"];
const WIDE: &[&str] = &["header", "library_hero.", "library_header"];

fn find_in_steam_library_cache(app_id: &str, names: &[&str]) -> Option<Vec<u8>> {
	std::fs::read(steam_picture(app_id, names)?.1).ok().filter(|d| !d.is_empty())
}

/// Changes when Steam gets a new cover for the game (to notice it while the list is open)
pub fn cover_stamp(app_id: &str) -> Option<SystemTime> {
	steam_picture(app_id, PORTRAIT).or_else(|| steam_picture(app_id, WIDE)).map(|p| p.0)
}

/// what we downloaded ourselves is asked for again after this long; the old copy stays if that fails
const OWN_COPY_MAX_AGE: Duration = Duration::from_secs(3 * 24 * 3600);
const DETAILS_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// a file of our cache: (data, is it still fresh). Empty files are failures written by older versions
async fn own_copy(path: &str, max_age: Duration) -> Option<(Vec<u8>, bool)> {
	let data = cache_dir::get_data(path).await.filter(|d| !d.is_empty())?;
	let age = cache_dir::get_path(path).metadata().ok()?.modified().ok()?.elapsed().unwrap_or_default();
	Some((data, age < max_age))
}

async fn download(url: &str) -> Option<Vec<u8>> {
	match http_client::get_simple(url).await {
		Ok(r) if !r.data.is_empty() => Some(r.data),
		Ok(_) => None,
		Err(e) => {
			log::debug!("CoverArtFetcher: {url}: {e}");
			None
		}
	}
}

/// Order: Steam's own library cache → our fresh copy → CDN → our old copy; first portrait, then wide pictures.
/// Steam comes first: our copy used to win for ever, so a cover that was changed on Steam never changed here.
/// A failure is never cached (it used to be: one network hiccup or a missing portrait picture meant
/// "no cover" forever).
pub async fn request_cover_art(app_id: AppID) -> anyhow::Result<CoverArt> {
	let cdn = format!("https://shared.steamstatic.com/store_item_assets/steam/apps/{app_id}");
	let kinds: [(&[&str], String, &[&str], fn(Vec<u8>) -> CoverArt); 2] = [
		(PORTRAIT, format!("cover_arts/{app_id}.bin"), &["library_600x900.jpg"], CoverArt::portrait),
		(WIDE, format!("cover_arts/{app_id}.wide.bin"), &["header.jpg", "capsule_616x353.jpg", "library_hero.jpg"], CoverArt::wide),
	];
	for (names, cache, files, make) in kinds {
		if let Some(data) = find_in_steam_library_cache(&app_id, names) {
			return Ok(make(data));
		}
		let own = own_copy(&cache, OWN_COPY_MAX_AGE).await;
		if let Some((data, true)) = own {
			return Ok(make(data));
		}
		for file in files {
			if let Some(data) = download(&format!("{cdn}/{file}")).await {
				cache_dir::set_data(&cache, &data).await?;
				return Ok(make(data));
			}
		}
		if let Some((data, _)) = own {
			return Ok(make(data));
		}
	}

	log::warn!("CoverArtFetcher: no cover picture found for AppID {app_id}");
	Ok(CoverArt::portrait(Vec::new()))
}

#[derive(Deserialize, Clone)]
pub struct AppDetailsJSONData {
	#[allow(dead_code)]
	pub r#type: String, // "game"
	#[allow(dead_code)]
	pub name: String, // "Half-Life 3"
	#[allow(dead_code)]
	pub is_free: Option<bool>, // "false"
	pub detailed_description: Option<String>, //
	pub short_description: Option<String>,    //
	pub developers: Vec<String>,              // ["Valve"]
}

async fn get_app_details_json_internal(cache_file_path: &str, app_id: AppID) -> anyhow::Result<AppDetailsJSONData> {
	// Fetch from Steam API
	log::info!("Fetching app detail ID {}", app_id);
	let url = format!("https://store.steampowered.com/api/appdetails?appids={}", app_id);
	let response = http_client::get_simple(&url).await?;
	let res_utf8 = String::from_utf8(response.data)?;
	let root = serde_json::from_str::<serde_json::Value>(&res_utf8)?;
	let body = root.get(&app_id).context("invalid body")?;

	if !body.get("success").is_some_and(|v| v.as_bool().unwrap_or(false)) {
		anyhow::bail!("Failed");
	}

	let data = body.get("data").context("data null")?;

	let data_bytes = serde_json::to_vec(&data)?;
	let app_details: AppDetailsJSONData = serde_json::from_value(data.clone())?;

	// cache for future use
	cache_dir::set_data(cache_file_path, &data_bytes).await?;

	Ok(app_details)
}

pub async fn get_app_details_json(app_id: AppID) -> Option<AppDetailsJSONData> {
	let cache_file_path = format!("app_details/{}.json", app_id);
	let own = own_copy(&cache_file_path, DETAILS_MAX_AGE)
		.await
		.and_then(|(data, fresh)| Some((serde_json::from_slice::<AppDetailsJSONData>(&data).ok()?, fresh)));
	if let Some((details, true)) = own {
		return Some(details);
	}

	match get_app_details_json_internal(&cache_file_path, app_id).await {
		Ok(r) => Some(r),
		Err(e) => {
			// (nothing is written: the next look tries again)
			log::error!("Failed to get app details: {:?}", e);
			own.map(|o| o.0)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_newest_cover_of_steam_wins() {
		let root = std::env::temp_dir().join(format!("wayvr-cover-test-{}", std::process::id()));
		let put = |path: &str, text: &str, age: u64| {
			let p = root.join(path);
			std::fs::create_dir_all(p.parent().unwrap()).unwrap();
			std::fs::write(&p, text).unwrap();
			std::fs::File::options().write(true).open(&p).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
		};
		let get = |id: &str, names: &[&str]| newest_picture(std::slice::from_ref(&root), id, names).map(|p| std::fs::read_to_string(p.1).unwrap());
		put("7/library_600x900.jpg", "old", 900);
		assert_eq!(get("7", PORTRAIT).as_deref(), Some("old"));
		put("7/abc/library_capsule.jpg", "new", 10);
		put("7/def/library_capsule.jpg", "", 1);
		put("7/library_hero_blur.jpg", "blur", 1);
		assert_eq!(get("7", PORTRAIT).as_deref(), Some("new"));
		assert_eq!(get("7", WIDE), None);
		put("8_library_600x900.jpg", "flat", 5);
		assert_eq!(get("8", PORTRAIT).as_deref(), Some("flat"));
		assert_eq!(get("9", PORTRAIT), None);
		std::fs::remove_dir_all(&root).unwrap();
	}
}
