//! Live squeeze values of the two grips, for the settings page ("Чутливість захоплення"):
//! the backend writes them every frame, the dashboard reads them.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static VALUE: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static HELD: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static TRIGGER: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static FORCE: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static CURL: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
/// the squeeze at which a grab starts (what is really applied)
static START: AtomicU32 = AtomicU32::new(0);

pub fn publish(hand: usize, value: f32, held: bool) {
	if hand < 2 {
		VALUE[hand].store(value.to_bits(), Ordering::Relaxed);
		HELD[hand].store(held, Ordering::Relaxed);
	}
}

pub fn publish_start(start: f32) {
	START.store(start.to_bits(), Ordering::Relaxed);
}

/// (squeeze 0..1, grab is held) of a hand
pub fn get(hand: usize) -> (f32, bool) {
	(
		f32::from_bits(VALUE[hand.min(1)].load(Ordering::Relaxed)),
		HELD[hand.min(1)].load(Ordering::Relaxed),
	)
}

pub fn start() -> f32 {
	f32::from_bits(START.load(Ordering::Relaxed))
}

/// Fist curl 0..1 of a hand (None = no skeleton from the runtime)
pub fn publish_curl(hand: usize, curl: Option<f32>) {
	if hand < 2 {
		CURL[hand].store(curl.unwrap_or(-1.0).to_bits(), Ordering::Relaxed);
	}
}

pub fn curl(hand: usize) -> Option<f32> {
	let c = f32::from_bits(CURL[hand.min(1)].load(Ordering::Relaxed));
	(c >= 0.0).then_some(c)
}

pub fn publish_trigger(hand: usize, v: f32) {
	if hand < 2 {
		TRIGGER[hand].store(v.to_bits(), Ordering::Relaxed);
	}
}

pub fn trigger(hand: usize) -> f32 {
	f32::from_bits(TRIGGER[hand.min(1)].load(Ordering::Relaxed))
}

/// Squeeze force of a hand (None = no force reading from the runtime)
pub fn publish_force(hand: usize, f: Option<f32>) {
	if hand < 2 {
		FORCE[hand].store(f.unwrap_or(-1.0).to_bits(), Ordering::Relaxed);
	}
}

pub fn force(hand: usize) -> Option<f32> {
	let f = f32::from_bits(FORCE[hand.min(1)].load(Ordering::Relaxed));
	(f >= 0.0).then_some(f)
}
