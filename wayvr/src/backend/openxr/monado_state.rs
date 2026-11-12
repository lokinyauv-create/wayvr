#[cfg(feature = "feat-monado-metrics")]
use crate::subsystem::monado_metrics::{self, metrics_fd::MonadoMetricsFd};

use std::{collections::HashMap, time::Instant};

use libmonado::{ClientLogic, ClientState};

use crate::state::FrameStats;

pub struct MonadoState {
    pub ipc: libmonado::Monado,

    /// frame rate of the running game, for the watch (once per second)
    pub frame_stats: Option<FrameStats>,
    frames: HashMap<i64, u32>,
    display_period_ns: u64,
    window_start: Instant,

    #[cfg(feature = "feat-monado-metrics")]
    pub metrics: Option<MonadoMetricsFd>,
}

impl MonadoState {
    pub fn new() -> anyhow::Result<Self> {
        let ipc = libmonado::Monado::auto_connect().map_err(|s| anyhow::anyhow!("{s}"))?;
        let mut res = Self {
            ipc,
            frame_stats: None,
            frames: HashMap::new(),
            display_period_ns: 0,
            window_start: Instant::now(),
            #[cfg(feature = "feat-monado-metrics")]
            metrics: None,
        };
        #[cfg(feature = "feat-monado-metrics")]
        if let Err(e) = res.set_metrics_enabled(true) {
            log::warn!("Monado metrics (frame rate on the watch) unavailable: {e:?}");
        }
        Ok(res)
    }

    /// Is a game (not WayVR itself) running and visible?
    fn game_running(&mut self) -> bool {
        let Ok(clients) = self.ipc.clients() else {
            return false;
        };
        for mut client in clients {
            let Ok(name) = client.name() else { continue };
            if name == "wayvr" {
                continue;
            }
            if let Ok(state) = client.state()
                && state.contains(ClientState::ClientSessionActive | ClientState::ClientSessionVisible)
            {
                return true;
            }
        }
        false
    }

    #[allow(clippy::missing_const_for_fn)]
    pub fn update(&mut self) {
        #[cfg(feature = "feat-monado-metrics")]
        {
            use crate::subsystem::monado_metrics::proto::record::Record;

            let mut records = Vec::new();
            if let Some(metrics) = &mut self.metrics {
                metrics.update();
                records = metrics.dump_records();
            }
            for record in records {
                if let Some(Record::SessionFrame(f)) = record.record
                    && !f.discarded
                {
                    *self.frames.entry(f.session_id).or_insert(0) += 1;
                    if f.predicted_display_period_ns > 0 {
                        self.display_period_ns = f.predicted_display_period_ns;
                    }
                }
            }

            let secs = self.window_start.elapsed().as_secs_f32();
            if secs >= 1.0 {
                self.window_start = Instant::now();
                let counts = std::mem::take(&mut self.frames);
                // WayVR draws at the display rate, so the slowest session is the game's
                let fps = counts
                    .values()
                    .map(|n| *n as f32 / secs)
                    .filter(|f| *f > 2.0)
                    .fold(f32::MAX, f32::min);
                self.frame_stats = if fps < f32::MAX && self.game_running() {
                    let hz = if self.display_period_ns > 0 {
                        1.0e9 / self.display_period_ns as f32
                    } else {
                        0.0
                    };
                    Some(FrameStats {
                        fps,
                        display_hz: hz,
                        // Monado does not report reprojection; a negative value hides the label
                        reprojected_pct: -1.0,
                    })
                } else {
                    None
                };
            }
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
