#[cfg(feature = "feat-monado-metrics")]
use crate::subsystem::monado_metrics::{self, metrics_fd::MonadoMetricsFd};

use std::time::{Duration, Instant, SystemTime};

use crate::state::FrameStats;

pub struct MonadoState {
    pub ipc: libmonado::Monado,

    /// frame rate of the running game, for the watch (once per second)
    pub frame_stats: Option<FrameStats>,
    window_start: Instant,

    #[cfg(feature = "feat-monado-metrics")]
    pub metrics: Option<MonadoMetricsFd>,
}

impl MonadoState {
    pub fn new() -> anyhow::Result<Self> {
        let ipc = libmonado::Monado::auto_connect().map_err(|s| anyhow::anyhow!("{s}"))?;
        let res = Self {
            ipc,
            frame_stats: None,
            window_start: Instant::now(),
            #[cfg(feature = "feat-monado-metrics")]
            metrics: None,
        };
        Ok(res)
    }

    /// Frame rate of the running game, from the files the `XR_APILAYER_LOKINYA_fps` OpenXR layer
    /// writes (`$XDG_RUNTIME_DIR/xr-fps/<pid>`: "<fps> <display_hz>", once per second).
    /// Called every frame, reads at most once per second.
    pub fn update(&mut self) {
        if self.window_start.elapsed().as_secs_f32() < 0.2 {
            return;
        }
        self.window_start = Instant::now();
        self.frame_stats = read_game_fps();

        #[cfg(feature = "feat-monado-metrics")]
        if let Some(metrics) = &mut self.metrics {
            metrics.update();
            let _ = metrics.dump_records();
        }
    }

    #[allow(clippy::missing_const_for_fn)]
    #[allow(clippy::unused_self)]
    #[allow(clippy::unnecessary_wraps)]
    #[cfg(feature = "feat-monado-metrics")]
    pub fn set_metrics_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        #[cfg(feature = "feat-monado-metrics")]
        {
            if enabled {
                if self.metrics.is_none() {
                    log::info!("Starting Monado metrics");
                    self.metrics = Some(monado_metrics::metrics_fd::MonadoMetricsFd::new(
                        &mut self.ipc,
                    )?);
                }
            } else {
                if self.metrics.is_some() {
                    log::info!("Stopping Monado metrics");
                }
                self.metrics = None;
            }
        }
        #[cfg(not(feature = "feat-monado-metrics"))]
        {
            #[allow(path_statements)]
            enabled;
        }

        Ok(())
    }
}

/// Where the OpenXR layer writes (`/dev/shm` is shared with Proton's container)
pub fn game_fps_dir() -> std::path::PathBuf {
    // SAFETY: getuid has no preconditions
    let uid = unsafe { libc_getuid() };
    std::path::PathBuf::from(format!("/dev/shm/xr-fps-{uid}"))
}

unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

/// pid of the game SteamVR shows now (0 = none); set by the OpenVR backend so that the ping
/// finds the game's server under SteamVR the same way as under Monado
pub static OPENVR_GAME_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// pid of the game that reported its frame rate last (a report younger than 3 s)
pub fn running_game_pid() -> Option<u32> {
    let vr = OPENVR_GAME_PID.load(std::sync::atomic::Ordering::Relaxed);
    if vr != 0 {
        return Some(vr);
    }
    let mut newest: Option<(SystemTime, u32)> = None;
    for entry in std::fs::read_dir(game_fps_dir()).ok()?.flatten() {
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if modified.elapsed().unwrap_or(Duration::MAX) > Duration::from_secs(3) {
            continue;
        }
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if newest.is_none_or(|(t, _)| modified > t) {
            newest = Some((modified, pid));
        }
    }
    newest.map(|(_, pid)| pid)
}

/// The newest report of a running game; stale files (a game that quit) are removed
fn read_game_fps() -> Option<FrameStats> {
    let dir = game_fps_dir();
    let mut newest: Option<(SystemTime, FrameStats)> = None;

    for entry in std::fs::read_dir(&dir).ok()?.flatten() {
        let path = entry.path();
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if modified.elapsed().unwrap_or(Duration::MAX) > Duration::from_secs(3) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut parts = text.split_whitespace().map(str::parse::<f32>);
        let (Some(Ok(fps)), Some(Ok(hz))) = (parts.next(), parts.next()) else {
            continue;
        };
        if newest.as_ref().is_none_or(|(t, _)| modified > *t) {
            newest = Some((
                modified,
                FrameStats {
                    fps,
                    display_hz: hz,
                    // the layer cannot see reprojection; a negative value hides that label
                    reprojected_pct: -1.0,
                },
            ));
        }
    }
    newest.map(|(_, stats)| stats)
}
