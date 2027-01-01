use std::{
	collections::HashMap,
	io::Cursor,
	rc::Rc,
	sync::{
		Arc, OnceLock,
		atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
		mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
	},
	time::{Duration, Instant},
};

use rodio::{MixerDeviceSink, Source, cpal::StreamError};
use wgui::{assets::AssetProvider, sound::WguiSoundType};

use std::io::Read;

pub use rodio;

enum AudioThreadMessage {
	PlaySample(AudioSample),
	/// Only wakes the audio thread up; it then looks at `StreamShared` (broken stream, quit).
	Wake,
}

pub struct AudioSystem {
	receiver: Option<Receiver<AudioThreadMessage>>,
	sender: SyncSender<AudioThreadMessage>,
	shared: Arc<StreamShared>,
}

#[derive(Clone)]
pub struct AudioSample {
	buffer: rodio::buffer::SamplesBuffer,
}

pub struct SamplePlayer {
	samples: HashMap<String, AudioSample>,
}

/// The same audio problem is written to the log at most this often.
const LOG_EVERY_MS: u64 = 60_000;
/// First wait before the output is opened again; it doubles with every failure in a row, up to `REOPEN_MAX`.
const REOPEN_FIRST: Duration = Duration::from_secs(3);
const REOPEN_MAX: Duration = Duration::from_secs(60);
/// An output that worked this long counts as healthy: after its next failure the wait starts at `REOPEN_FIRST` again.
const HEALTHY_AFTER: Duration = Duration::from_secs(30);
/// More buffer underruns than this within one second: the stream is stuck, not just glitching.
const UNDERRUN_FLOOD: u32 = 100;

/// Fatal stream errors, written by the stream's error callback.
static STREAM_ERROR_LOG: LogLimiter = LogLimiter::new();
/// Single buffer underruns (short glitches; cpal recovers from these itself).
static UNDERRUN_LOG: LogLimiter = LogLimiter::new();
/// Failed (re)opens and recoveries, written by the audio thread.
static REOPEN_LOG: LogLimiter = LogLimiter::new();

fn now_ms() -> u64 {
	static START: OnceLock<Instant> = OnceLock::new();
	START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Lets one message through per `LOG_EVERY_MS` and counts the ones it holds back.
/// Lock-free, because a broken stream calls its error callback thousands of times per second
/// (cpal's ALSA thread keeps polling a device that answers POLLERR at once).
struct LogLimiter {
	last_ms: AtomicU64,
	held_back: AtomicU64,
}

impl LogLimiter {
	const NEVER: u64 = u64::MAX;

	const fn new() -> Self {
		Self {
			last_ms: AtomicU64::new(Self::NEVER),
			held_back: AtomicU64::new(0),
		}
	}

	/// `Some(n)`: write the message now; `n` messages were held back since the previous one.
	fn allow(&self, now_ms: u64) -> Option<u64> {
		let last = self.last_ms.load(Ordering::Acquire);
		let due = last == Self::NEVER || now_ms.saturating_sub(last) >= LOG_EVERY_MS;
		if due
			&& self
				.last_ms
				.compare_exchange(last, now_ms, Ordering::AcqRel, Ordering::Acquire)
				.is_ok()
		{
			return Some(self.held_back.swap(0, Ordering::AcqRel));
		}
		self.held_back.fetch_add(1, Ordering::Relaxed);
		None
	}
}

fn held_back_note(held_back: u64) -> String {
	if held_back == 0 {
		String::new()
	} else {
		format!(" ({held_back} more since the previous report were not logged)")
	}
}

/// 3 s, 6 s, 12 s, 24 s, 48 s, then every 60 s.
fn reopen_delay(failures_in_a_row: u32) -> Duration {
	let doublings = failures_in_a_row.saturating_sub(1).min(16);
	REOPEN_FIRST.saturating_mul(1 << doublings).min(REOPEN_MAX)
}

/// Shared by the audio thread and the output stream's error callback (which runs on cpal's own thread).
#[derive(Default)]
struct StreamShared {
	/// Set by the error callback: the stream is broken and must be stopped and opened again.
	broken: AtomicBool,
	/// Set when `AudioSystem` is dropped. The error callback holds a sender too,
	/// so the channel alone never tells the audio thread to stop.
	quit: AtomicBool,
	underrun_window_ms: AtomicU64,
	underruns_in_window: AtomicU32,
}

impl StreamShared {
	/// Counts an underrun; true when they come so fast that the stream is stuck.
	fn underrun_flood(&self, now_ms: u64) -> bool {
		let window_start = self.underrun_window_ms.load(Ordering::Relaxed);
		if now_ms.saturating_sub(window_start) >= 1000 {
			self.underrun_window_ms.store(now_ms, Ordering::Relaxed);
			self.underruns_in_window.store(1, Ordering::Relaxed);
			return false;
		}
		self.underruns_in_window.fetch_add(1, Ordering::Relaxed) + 1 > UNDERRUN_FLOOD
	}
}

/// Replaces rodio's default error callback, which writes every error to stderr: after a short dropout
/// of the headset audio (2026-12-03) the stream answered POLLERR to every poll and WayVR wrote ~71 MB/s
/// of the same line, so journald dropped the logs of every user program.
/// Now: log at most once a minute and ask the audio thread to stop the stream and open it again.
fn stream_error_callback(
	shared: Arc<StreamShared>,
	wake: SyncSender<AudioThreadMessage>,
) -> impl FnMut(StreamError) + Clone + Send + 'static {
	move |err| {
		let now = now_ms();
		let broken = match err {
			StreamError::BufferUnderrun => shared.underrun_flood(now),
			_ => true,
		};

		if broken {
			if let Some(held_back) = STREAM_ERROR_LOG.allow(now) {
				log::error!(
					"audio stream error: {err}. Stopping the stream, it will be opened again in a few seconds{}",
					held_back_note(held_back)
				);
			}
			if !shared.broken.swap(true, Ordering::AcqRel) {
				// The audio thread drops the stream; cpal keeps calling this callback in a loop until then.
				let _ = wake.try_send(AudioThreadMessage::Wake);
			}
		} else if let Some(held_back) = UNDERRUN_LOG.allow(now) {
			log::warn!("audio stream error: {err}{}", held_back_note(held_back));
		}
	}
}

/// Opens the default output (on a desktop: PipeWire or PulseAudio, which follow the chosen sound device).
/// Unlike rodio's `open_default_sink`, it never falls back to other devices: those are raw hardware
/// devices, and holding one while the sound server restarts would take that device away from it.
fn open_output(
	shared: &Arc<StreamShared>,
	wake: &SyncSender<AudioThreadMessage>,
) -> Result<MixerDeviceSink, rodio::DeviceSinkError> {
	let mut sink = rodio::DeviceSinkBuilder::from_default_device()?
		.with_error_callback(stream_error_callback(shared.clone(), wake.clone()))
		.open_sink_or_fallback()?;
	sink.log_on_drop(false);
	Ok(sink)
}

enum Output {
	Open { sink: MixerDeviceSink, since: Instant },
	Closed { retry_at: Instant },
}

fn audio_thread(
	receiver: Receiver<AudioThreadMessage>,
	wake: SyncSender<AudioThreadMessage>,
	shared: Arc<StreamShared>,
) {
	log::debug!("audio_thread starting");
	let mut output = Output::Closed {
		retry_at: Instant::now(),
	};
	// failed opens and broken streams in a row; sets the wait before the next try
	let mut failures: u32 = 0;

	loop {
		if shared.quit.load(Ordering::Acquire) {
			break;
		}

		if shared.broken.load(Ordering::Acquire) {
			let open_since = match &output {
				Output::Open { since, .. } => Some(*since),
				Output::Closed { .. } => None,
			};
			if let Some(since) = open_since {
				if since.elapsed() >= HEALTHY_AFTER {
					failures = 0;
				}
				failures += 1;
				// Dropping the sink stops cpal's thread, which keeps hitting the error until then.
				output = Output::Closed {
					retry_at: Instant::now() + reopen_delay(failures),
				};
				log::debug!("Audio output stopped, next try in {:?}", reopen_delay(failures));
			}
			// after the drop: the old stream can't set it again
			shared.broken.store(false, Ordering::Release);
		}

		if let Output::Closed { retry_at } = &output
			&& Instant::now() >= *retry_at
		{
			output = match open_output(&shared, &wake) {
				Ok(sink) => {
					if failures > 0
						&& let Some(held_back) = REOPEN_LOG.allow(now_ms())
					{
						log::info!("Audio output opened again{}", held_back_note(held_back));
					}
					Output::Open {
						sink,
						since: Instant::now(),
					}
				}
				Err(err) => {
					failures += 1;
					let delay = reopen_delay(failures);
					if let Some(held_back) = REOPEN_LOG.allow(now_ms()) {
						log::error!(
							"Failed to open audio output: {err}. Next try in {} s{}",
							delay.as_secs(),
							held_back_note(held_back)
						);
					}
					Output::Closed {
						retry_at: Instant::now() + delay,
					}
				}
			};
		}

		let msg = match &output {
			Output::Open { .. } => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
			Output::Closed { retry_at } => receiver.recv_timeout(retry_at.saturating_duration_since(Instant::now())),
		};

		match msg {
			Ok(AudioThreadMessage::PlaySample(audio_sample)) => {
				// while the output is closed the sound is skipped
				if let Output::Open { sink, .. } = &output {
					sink.mixer().add(audio_sample.buffer);
				}
			}
			Ok(AudioThreadMessage::Wake) | Err(RecvTimeoutError::Timeout) => {}
			Err(RecvTimeoutError::Disconnected) => break,
		}
	}

	log::debug!("audio_thread exiting");
}

fn get_sample_name_from_wgui_sound_type(sound: WguiSoundType) -> &'static str {
	match sound {
		WguiSoundType::ButtonMouseEnter => "wgui_mouse_enter",
		WguiSoundType::ButtonPress => "wgui_button_press",
		WguiSoundType::ButtonRelease => "wgui_button_release",
		WguiSoundType::CheckboxCheck => "wgui_checkbox_check",
		WguiSoundType::CheckboxUncheck => "wgui_checkbox_uncheck",
	}
}

impl SamplePlayer {
	pub fn new() -> Self {
		Self {
			samples: HashMap::new(),
		}
	}

	pub fn register_sample(&mut self, sample_name: &str, sample: AudioSample) -> anyhow::Result<()> {
		// load only once
		if self.samples.contains_key(sample_name) {
			log::debug!("Audio sample '{sample_name}' already exists.");
			return Ok(());
		}

		log::debug!("Registering audio sample '{sample_name}'");
		self.samples.insert(String::from(sample_name), sample);
		Ok(())
	}

	pub fn register_wgui_samples(&mut self, assets: &mut dyn AssetProvider) -> anyhow::Result<()> {
		let mut load = |sound: WguiSoundType| -> anyhow::Result<()> {
			let sample_name = get_sample_name_from_wgui_sound_type(sound);
			let path = &format!("sound/{}.mp3", sample_name);

			// try loading a custom sound; if one doesn't exist (or it failed to load), use the built-in asset
			let sound_bytes = match AudioSample::try_bytes_from_config(path) {
				Ok(bytes) => bytes,
				Err(_) => assets.load_from_path(path)?.into(),
			};

			self.register_sample(sample_name, AudioSample::from_mp3(&sound_bytes)?)?;
			Ok(())
		};

		load(WguiSoundType::ButtonPress)?;
		load(WguiSoundType::ButtonRelease)?;
		load(WguiSoundType::ButtonMouseEnter)?;
		load(WguiSoundType::CheckboxCheck)?;
		load(WguiSoundType::CheckboxUncheck)?;
		Ok(())
	}

	pub fn play_sample(&mut self, system: &mut AudioSystem, sample_name: &str) {
		let Some(sample) = self.samples.get(sample_name) else {
			log::error!("Failed to play sample by name '{}'", sample_name);
			return;
		};

		system.play_sample(sample);
	}

	pub fn play_wgui_samples(&mut self, system: &mut AudioSystem, samples: Vec<WguiSoundType>) {
		for sample in samples {
			self.play_sample(system, get_sample_name_from_wgui_sound_type(sample));
		}
	}
}

impl Default for SamplePlayer {
	fn default() -> Self {
		Self::new()
	}
}

impl AudioSystem {
	pub fn new() -> Self {
		let (sender, receiver) = sync_channel::<AudioThreadMessage>(8);

		Self {
			receiver: Some(receiver),
			sender,
			shared: Arc::default(),
		}
	}

	fn lazy_start_thread(&mut self) {
		let Some(receiver) = self.receiver.take() else {
			return; // already started
		};

		let wake = self.sender.clone();
		let shared = self.shared.clone();
		if let Err(e) = std::thread::Builder::new()
			.name("wayvr-audio".into())
			.spawn(move || audio_thread(receiver, wake, shared))
		{
			log::error!("Failed to start the audio thread: {e}. Audio will not work.");
		}
	}

	pub fn play_sample(&mut self, sample: &AudioSample) -> Option<()> {
		self.lazy_start_thread();
		let _dont_care = self.sender.try_send(AudioThreadMessage::PlaySample(sample.clone()));
		Some(())
	}
}

impl Default for AudioSystem {
	fn default() -> Self {
		Self::new()
	}
}

impl Drop for AudioSystem {
	fn drop(&mut self) {
		// if the channel is full, the queued messages wake the thread up just as well
		self.shared.quit.store(true, Ordering::Release);
		let _ = self.sender.try_send(AudioThreadMessage::Wake);
	}
}

impl AudioSample {
	pub fn from_mp3(encoded_bin: &[u8]) -> anyhow::Result<Self> {
		// SAFETY: this is safe
		// rodio requires us to provide 'static data to decode it
		// we are casting &T into &'static T just to prevent unnecessary memory copy into Vec<u8>.
		// `encoded_bin` data will be always valid, because we are dropping `decoder` in this scope afterwards.
		// Compliant and slower version would be: Cursor::new(encoded_bin.to_vec())
		let cursor = unsafe { Cursor::new(std::mem::transmute::<&[u8], &'static [u8]>(encoded_bin)) };

		let decoder = rodio::Decoder::new_mp3(cursor)?;
		Ok(Self {
			buffer: rodio::buffer::SamplesBuffer::new(
				decoder.channels(),
				decoder.sample_rate(),
				decoder.collect::<Vec<rodio::Sample>>(),
			),
		})
	}

	pub fn try_bytes_from_config(path: &str) -> anyhow::Result<Rc<[u8]>> {
		let real_path = crate::config_io::get_config_root().join(path);

		let mut file = std::fs::File::open(&real_path)
			.inspect_err(|e| log::debug!("Could not open file '{}': {e:?}", real_path.display()))?;
		let mut file_buffer = vec![];
		file
			.read_to_end(&mut file_buffer)
			.inspect_err(|e| log::debug!("Could not read file '{}': {e:?}", real_path.display()))?;
		Ok(file_buffer.into())
	}

	pub fn bytes_from_config_or_default(path: &str, default: &'static [u8]) -> Rc<[u8]> {
		match AudioSample::try_bytes_from_config(path) {
			Ok(value) => value,
			Err(_) => {
				log::trace!("File '{}' not found, using default.", path);
				default.into()
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn log_limiter_lets_one_message_through_per_minute() {
		let limiter = LogLimiter::new();
		assert_eq!(limiter.allow(5_000), Some(0));
		for t in [5_001, 30_000, 64_999] {
			assert_eq!(limiter.allow(t), None);
		}
		assert_eq!(limiter.allow(65_000), Some(3));
		assert_eq!(limiter.allow(65_001), None);
		assert_eq!(limiter.allow(125_000), Some(1));
	}

	#[test]
	fn reopen_waits_longer_after_each_failure() {
		let secs: Vec<u64> = (1..=8).map(|n| reopen_delay(n).as_secs()).collect();
		assert_eq!(secs, [3, 6, 12, 24, 48, 60, 60, 60]);
		assert_eq!(reopen_delay(0), REOPEN_FIRST);
		assert_eq!(reopen_delay(u32::MAX), REOPEN_MAX);
	}

	#[test]
	fn only_a_flood_of_underruns_counts_as_broken() {
		let shared = StreamShared::default();
		// a few glitches spread over time
		for t in (0..10).map(|i| 10_000 + i * 1_500) {
			assert!(!shared.underrun_flood(t));
		}
		// a stuck stream: hundreds within one second
		let start = 100_000;
		let first_broken = (0..200).position(|i| shared.underrun_flood(start + i));
		assert_eq!(first_broken, Some(UNDERRUN_FLOOD as usize));
	}

	/// Plays silence through the real default output for `AUDIO_TEST_SECONDS` (default 20) and logs to stderr.
	/// Break the stream while it runs to see the recovery, e.g. on PipeWire destroy the test's output
	/// stream with `pw-cli destroy <id>`: one error per minute, the stream is stopped and opened again.
	/// `cargo test -p wlx-common real_output -- --ignored --nocapture`
	#[test]
	#[ignore = "needs a sound server; break the stream by hand while it runs"]
	fn real_output_reopens_after_errors() {
		struct StderrLogger;
		impl log::Log for StderrLogger {
			fn enabled(&self, _: &log::Metadata) -> bool {
				true
			}
			fn log(&self, record: &log::Record) {
				if record.target().starts_with("wlx_common") {
					eprintln!("[{:8.3} s] {} {}", now_ms() as f64 / 1000.0, record.level(), record.args());
				}
			}
			fn flush(&self) {}
		}
		static LOGGER: StderrLogger = StderrLogger;
		let _ = log::set_logger(&LOGGER).map(|()| log::set_max_level(log::LevelFilter::Debug));

		let seconds = std::env::var("AUDIO_TEST_SECONDS")
			.ok()
			.and_then(|s| s.parse().ok())
			.unwrap_or(20);
		let silence = AudioSample {
			buffer: rodio::buffer::SamplesBuffer::new(
				std::num::NonZero::new(2).unwrap(),
				std::num::NonZero::new(48_000).unwrap(),
				vec![0.0 as rodio::Sample; 4_800],
			),
		};
		let mut system = AudioSystem::new();
		let end = Instant::now() + Duration::from_secs(seconds);
		while Instant::now() < end {
			system.play_sample(&silence);
			std::thread::sleep(Duration::from_millis(500));
		}
	}
}
