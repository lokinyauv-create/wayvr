//! Checks (at most once a week, in the background) whether the Whisper model file on Hugging Face
//! differs in size from the local one. Nothing is downloaded: the user is only told, and decides.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};

pub static UPDATE_AVAILABLE: AtomicBool = AtomicBool::new(false);

pub fn spawn_check(model_file: String) {
    let dir = wlx_common::data_dir::get_path("whisper");
    let local = dir.join(&model_file);
    let stamp = dir.join(".update-check");
    let recent = std::fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|a| a < Duration::from_secs(7 * 24 * 3600));
    if recent || !local.is_file() {
        return;
    }
    let _ = std::thread::Builder::new().name("whisper-update-check".into()).spawn(move || {
        let url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{model_file}");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        let Ok(resp) = agent.head(&url).call() else {
            return;
        };
        let remote = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let _ = std::fs::write(&stamp, b"");
        if let (Some(remote), Ok(meta)) = (remote, std::fs::metadata(&local))
            && remote > 1_000_000
            && remote != meta.len()
        {
            log::info!("Whisper model {model_file}: remote size {remote} differs from local {}", meta.len());
            UPDATE_AVAILABLE.store(true, Ordering::Relaxed);
        }
    });
}
