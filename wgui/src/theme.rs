use std::sync::atomic::{AtomicBool, Ordering};

static FLAT: AtomicBool = AtomicBool::new(false);

/// "Flat" look (the Sakura theme): no gradients, no glossy highlights
pub fn set_flat(on: bool) {
	FLAT.store(on, Ordering::Relaxed);
}

pub fn is_flat() -> bool {
	FLAT.load(Ordering::Relaxed)
}

#[derive(Clone)]
pub struct WguiTheme {
	pub animation_mult: f32,
	pub rounding_mult: f32,
	pub gradient_intensity: f32, // currently used for buttons
}

impl Default for WguiTheme {
	fn default() -> Self {
		Self {
			animation_mult: 1.0,
			rounding_mult: 1.0,
			gradient_intensity: 0.3,
		}
	}
}

impl WguiTheme {
	/// the button gradient to use: none in the flat look
	/// corner rounding multiplier: rounder in the flat look
	pub fn rounding(&self) -> f32 {
		if is_flat() { self.rounding_mult * 1.6 } else { self.rounding_mult }
	}

	pub fn gradient(&self) -> f32 {
		if is_flat() { 0.0 } else { self.gradient_intensity }
	}
}
