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
        if self.window_start.elapsed().as_secs_f32() < 1.0 {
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

/// The newest report of a running game; stale files (a game that quit) are removed
fn read_game_fps() -> Option<FrameStats> {
    let dir = std::path::Path::new(&std::env::var_os("XDG_RUNTIME_DIR")?).join("xr-fps");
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
