//! Live squeeze values of the two grips, for the settings page ("Чутливість захоплення"):
//! the backend writes them every frame, the dashboard reads them.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static VALUE: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static HELD: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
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
