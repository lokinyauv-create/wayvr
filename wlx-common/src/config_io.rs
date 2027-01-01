use log::error;
use std::{
	collections::HashMap,
	io::Write,
	path::{Path, PathBuf},
	sync::{Condvar, LazyLock, Mutex},
};

pub enum ConfigRoot {
	Generic,
}

const FALLBACK_CONFIG_PATH: &str = "/tmp/wayvr";

static CONFIG_ROOT_PATH: LazyLock<PathBuf> = LazyLock::new(|| {
	if let Some(mut dir) = xdg::BaseDirectories::new().get_config_home() {
		dir.push("wayvr");
		return dir;
	}
	//Return fallback config path
	error!("Err: Failed to find config path, using {FALLBACK_CONFIG_PATH}");
	PathBuf::from(FALLBACK_CONFIG_PATH)
});

pub fn get_config_root() -> PathBuf {
	CONFIG_ROOT_PATH.clone()
}

pub fn get_skymaps_root() -> PathBuf {
	get_config_root().join("skymaps")
}

pub fn get_palettes_root() -> PathBuf {
	get_config_root().join("palettes")
}

pub fn get_skymaps_uuids() -> anyhow::Result<Vec<String>> {
	let data = std::fs::read_to_string(get_skymaps_root().join("skymaps.txt"))?;
	Ok(data.lines().filter(|line| !line.is_empty()).map(String::from).collect())
}

pub fn set_skymaps_uuids(uuids: &[String]) -> anyhow::Result<()> {
	let skymaps_root = get_skymaps_root();
	let _ = std::fs::create_dir_all(&skymaps_root);
	let data = String::from_iter(uuids.iter().map(|uuid| format!("{}\n", uuid)));
	std::fs::write(skymaps_root.join("skymaps.txt"), data)?;
	Ok(())
}

impl ConfigRoot {
	pub fn get_conf_d_path(&self) -> PathBuf {
		get_config_root().join(match self {
			Self::Generic => "conf.d",
		})
	}

	// Make sure config directory is present and return root config path
	pub fn ensure_dir(&self) -> PathBuf {
		let path = get_config_root();
		let _ = std::fs::create_dir(&path);

		let path_conf_d = self.get_conf_d_path();
		let _ = std::fs::create_dir(path_conf_d);
		path
	}
}

pub fn get_config_file_path(filename: &str) -> PathBuf {
	get_config_root().join(filename)
}

pub fn load(filename: &str) -> Option<String> {
	let path = get_config_file_path(filename);
	log::info!("Loading config: {}", path.to_string_lossy());

	std::fs::read_to_string(path).ok()
}

pub fn save(filename: &str, content: &str) -> anyhow::Result<()> {
	write_atomic(&get_config_file_path(filename), content.as_bytes())?;
	Ok(())
}

/// Replaces a whole file in one step. After a crash or a power cut there is either the old text or the
/// new one, never an empty file or a half of it.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
	// a link (settings kept in another folder) stays a link
	let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
	let mut name = std::ffi::OsString::from(".");
	name.push(path.file_name().unwrap_or_default());
	name.push(".tmp");
	let tmp = path.with_file_name(name);

	let written = std::fs::File::create(&tmp).and_then(|mut file| {
		file.write_all(data)?;
		file.sync_all()
	});
	if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &path)) {
		let _ = std::fs::remove_file(&tmp);
		return Err(e);
	}
	Ok(())
}

#[derive(Default)]
struct WriteQueue {
	waiting: HashMap<PathBuf, String>,
	busy: bool,
	started: bool,
}

static WRITE_QUEUE: LazyLock<(Mutex<WriteQueue>, Condvar)> = LazyLock::new(Default::default);

/// `write_atomic` on a background thread: waiting for the disk must not freeze the picture in the headset.
/// When the same file is saved many times in a row (a slider is being dragged) only the newest text is written.
pub fn write_later(path: PathBuf, text: String) {
	let (queue, changed) = &*WRITE_QUEUE;
	let mut q = queue.lock().unwrap();
	q.waiting.insert(path, text);
	if !q.started {
		q.started = std::thread::Builder::new()
			.name("settings-writer".into())
			.spawn(write_loop)
			.inspect_err(|e| error!("No background thread for saving the settings: {e}"))
			.is_ok();
	}
	let started = q.started;
	drop(q);
	changed.notify_all();
	if !started {
		flush_here();
	}
}

/// Waits until everything given to `write_later` is on the disk. Call it before the program ends.
pub fn flush() {
	let (queue, changed) = &*WRITE_QUEUE;
	let mut q = queue.lock().unwrap();
	while q.started && (q.busy || !q.waiting.is_empty()) {
		q = changed.wait(q).unwrap();
	}
}

fn write_loop() {
	let (queue, changed) = &*WRITE_QUEUE;
	loop {
		let mut q = queue.lock().unwrap();
		let batch = loop {
			if !q.waiting.is_empty() {
				q.busy = true;
				break std::mem::take(&mut q.waiting);
			}
			q = changed.wait(q).unwrap();
		};
		drop(q);
		write_batch(batch);
		queue.lock().unwrap().busy = false;
		changed.notify_all();
	}
}

fn flush_here() {
	let batch = std::mem::take(&mut WRITE_QUEUE.0.lock().unwrap().waiting);
	write_batch(batch);
}

fn write_batch(batch: HashMap<PathBuf, String>) {
	for (path, text) in batch {
		if let Err(e) = write_atomic(&path, text.as_bytes()) {
			error!("Could not save {}: {e}", path.display());
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn temp_dir(name: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("wayvr-config-io-{}-{name}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn a_file_is_replaced_and_nothing_is_left_behind() {
		let dir = temp_dir("replace");
		let file = dir.join("settings.json5");
		write_atomic(&file, b"first, a much longer text").unwrap();
		write_atomic(&file, b"second").unwrap();
		assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");
		assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

		// no such folder: an error, and the old file is untouched
		assert!(write_atomic(&dir.join("missing/settings.json5"), b"x").is_err());
		assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_link_stays_a_link() {
		let dir = temp_dir("link");
		let real = dir.join("real.json5");
		let link = dir.join("link.json5");
		std::fs::write(&real, "old").unwrap();
		std::os::unix::fs::symlink(&real, &link).unwrap();
		write_atomic(&link, b"new").unwrap();
		assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
		assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn the_newest_text_wins_and_flush_waits_for_it() {
		let dir = temp_dir("later");
		let file = dir.join("settings.json5");
		for i in 0..200 {
			write_later(file.clone(), format!("{i}"));
		}
		flush();
		assert_eq!(std::fs::read_to_string(&file).unwrap(), "199");
		let _ = std::fs::remove_dir_all(&dir);
	}
}
