//! «Кімната»: pure input logic of the drawing modes (no OpenXR, no GPU, no clock of its own).
//!
//! Two small state machines used by `wayvr/src/overlays/room.rs`:
//! - [`HandLock`]: which hand owns a drawing. The hand that pressed first draws, the other one is ignored
//!   until the drawing ends; the live preview is shown near ONE hand only.
//! - [`ExitGuard`]: a way out of a drawing mode with the physical buttons only, independent of overlays:
//!   hold the exit button (right trackpad press = `alt_click`) for 0.8 s, a short tap = call the menu, both grips held
//!   for 1 s, 90 s without any button, or no tracked hand for 20 s.
//!
//! Time is passed in as seconds (`f64`), so everything here is testable without waiting.

/// the exit button must be held this long (seconds) to leave the mode; a shorter press calls the menu
pub const EXIT_HOLD_S: f64 = 0.8;
/// both grips held for this long leave the mode
pub const BOTH_GRIP_S: f64 = 1.0;
/// no button at all for this long leaves the mode
pub const IDLE_EXIT_S: f64 = 90.0;
/// no tracked controller for this long leaves the mode. Not sooner: a corner behind furniture hides the
/// controllers for a few seconds, and nothing wrong can be drawn meanwhile (`room_touch`)
pub const TRACK_LOST_S: f64 = 20.0;
/// a grip may flicker: it counts as released only after this long
pub const GRIP_GRACE_S: f64 = 0.2;
/// shorter presses than this are contact bounce
pub const MIN_TAP_S: f64 = 0.04;

/// Which hand draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HandLock {
	/// the hand that started the current drawing (None = nobody yet)
	active: Option<usize>,
	/// the hand that pressed last (used for the preview of the corner mode, where any hand may add a point)
	last: Option<usize>,
}

impl HandLock {
	pub const fn active(&self) -> Option<usize> {
		self.active
	}

	/// Remember who pressed (both at once: the lower index wins, so the result never flips between frames).
	pub fn note_press(&mut self, rising: [bool; 2]) {
		if let Some(h) = (0..2).find(|h| rising[*h]) {
			self.last = Some(h);
		}
	}

	/// The press that counts for a drawing owned by one hand. With no owner the first press claims it (a
	/// press of both hands in the same frame goes to the lower index); with an owner only its presses count.
	pub fn accepted(&mut self, rising: [bool; 2]) -> Option<usize> {
		match self.active {
			None => {
				let h = (0..2).find(|h| rising[*h])?;
				self.active = Some(h);
				self.last = Some(h);
				Some(h)
			}
			Some(a) => rising[a].then_some(a),
		}
	}

	/// The drawing ended / was cancelled: the next press may come from any hand.
	pub fn release(&mut self) {
		*self = Self::default();
	}

	/// The ONE hand the live preview follows: the owner, else the hand that pressed last, else the first
	/// tracked hand (right first). Never two hands.
	pub fn preview_hand(&self, tracked: [bool; 2]) -> Option<usize> {
		self.active
			.into_iter()
			.chain(self.last)
			.find(|h| tracked[*h])
			.or_else(|| [1usize, 0].into_iter().find(|h| tracked[*h]))
	}
}

/// What one hand does this frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandIn {
	pub tracked: bool,
	/// its place is really measured (a runtime may keep the last pose of a controller that is switched off)
	pub seen: bool,
	/// trigger
	pub click: bool,
	/// grip
	pub grab: bool,
	/// the exit button (Index: right trackpad press)
	pub exit_btn: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
	Button,
	BothGrips,
	Idle,
	TrackingLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
	None,
	/// short tap of the exit button: the menu comes before the eyes. It must never take anything back: she
	/// tapped in a panic and lost corner after corner (2026-12-30)
	Menu,
	/// leave the mode (a chain that is not closed stays as it is)
	Exit(Why),
}

#[derive(Debug, Clone, Copy)]
pub struct ExitGuard {
	last_input: f64,
	last_tracked: f64,
	btn_since: Option<f64>,
	btn_fired: bool,
	grips_since: Option<f64>,
	grips_last: f64,
}

impl ExitGuard {
	pub const fn new(now: f64) -> Self {
		Self { last_input: now, last_tracked: now, btn_since: None, btn_fired: false, grips_since: None, grips_last: now }
	}

	/// the mode starts / ends: all timers begin again
	pub fn reset(&mut self, now: f64) {
		*self = Self::new(now);
	}

	/// something happened outside the controllers (a button of the settings tab): not idle
	pub fn touch(&mut self, now: f64) {
		self.last_input = now;
	}

	/// Call every frame while a drawing mode runs.
	pub fn step(&mut self, now: f64, hands: &[HandIn; 2]) -> Cmd {
		if hands.iter().any(|h| h.tracked && (h.click || h.grab) || h.exit_btn) {
			self.last_input = now;
		}

		// tracking
		if hands.iter().any(|h| h.tracked && h.seen || h.click || h.grab || h.exit_btn) {
			self.last_tracked = now;
		} else if now - self.last_tracked >= TRACK_LOST_S {
			return Cmd::Exit(Why::TrackingLost);
		}

		// both grips
		if hands.iter().all(|h| h.tracked && h.grab) {
			self.grips_last = now;
			let since = *self.grips_since.get_or_insert(now);
			if now - since >= BOTH_GRIP_S {
				return Cmd::Exit(Why::BothGrips);
			}
		} else if self.grips_since.is_some() && now - self.grips_last > GRIP_GRACE_S {
			self.grips_since = None;
		}

		// the exit button: held = leave, a tap = the menu
		if hands.iter().any(|h| h.exit_btn) {
			let since = *self.btn_since.get_or_insert(now);
			if !self.btn_fired && now - since >= EXIT_HOLD_S {
				self.btn_fired = true;
				return Cmd::Exit(Why::Button);
			}
		} else if let Some(since) = self.btn_since.take() {
			let tap = !self.btn_fired && now - since >= MIN_TAP_S;
			self.btn_fired = false;
			if tap {
				return Cmd::Menu;
			}
		}

		if now - self.last_input >= IDLE_EXIT_S {
			return Cmd::Exit(Why::Idle);
		}
		Cmd::None
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const T: HandIn = HandIn { tracked: true, seen: true, click: false, grab: false, exit_btn: false };
	const NONE: [HandIn; 2] = [T, T];

	fn with(h: usize, f: impl Fn(&mut HandIn)) -> [HandIn; 2] {
		let mut a = NONE;
		f(&mut a[h]);
		a
	}

	#[test]
	fn first_hand_draws_second_is_ignored() {
		let mut l = HandLock::default();
		assert_eq!(l.accepted([false, true]), Some(1));
		// the other hand presses: nothing
		assert_eq!(l.accepted([true, false]), None);
		assert_eq!(l.active(), Some(1));
		// the owner again
		assert_eq!(l.accepted([false, true]), Some(1));
	}

	#[test]
	fn both_hands_in_one_frame_lower_index_wins() {
		let mut l = HandLock::default();
		assert_eq!(l.accepted([true, true]), Some(0));
		assert_eq!(l.accepted([false, true]), None);
	}

	#[test]
	fn active_hand_changes_only_after_release() {
		let mut l = HandLock::default();
		assert_eq!(l.accepted([true, false]), Some(0));
		assert_eq!(l.accepted([false, true]), None);
		l.release();
		assert_eq!(l.active(), None);
		assert_eq!(l.accepted([false, true]), Some(1));
	}

	#[test]
	fn preview_follows_one_hand_only() {
		let mut l = HandLock::default();
		// nobody pressed: one hand, right first
		assert_eq!(l.preview_hand([true, true]), Some(1));
		assert_eq!(l.preview_hand([true, false]), Some(0));
		assert_eq!(l.preview_hand([false, false]), None);
		// corner mode: the hand that pressed last
		l.note_press([true, false]);
		assert_eq!(l.preview_hand([true, true]), Some(0));
		l.note_press([false, true]);
		assert_eq!(l.preview_hand([true, true]), Some(1));
		// that hand lost tracking: the other one, still a single hand
		assert_eq!(l.preview_hand([true, false]), Some(0));
		// an owner beats "last"
		let mut o = HandLock::default();
		o.accepted([true, false]);
		o.note_press([false, true]);
		assert_eq!(o.preview_hand([true, true]), Some(0));
	}

	#[test]
	fn hold_exit_button_leaves() {
		let mut g = ExitGuard::new(0.0);
		let b = with(1, |h| h.exit_btn = true);
		assert_eq!(g.step(1.0, &b), Cmd::None);
		assert_eq!(g.step(1.5, &b), Cmd::None);
		assert_eq!(g.step(1.81, &b), Cmd::Exit(Why::Button));
		// it fires once; releasing after it is not an undo
		assert_eq!(g.step(1.9, &b), Cmd::None);
		assert_eq!(g.step(2.0, &NONE), Cmd::None);
	}

	#[test]
	fn short_tap_is_undo_and_bounce_is_nothing() {
		let mut g = ExitGuard::new(0.0);
		let b = with(1, |h| h.exit_btn = true);
		assert_eq!(g.step(1.0, &b), Cmd::None);
		assert_eq!(g.step(1.3, &NONE), Cmd::Menu);
		assert_eq!(g.step(1.4, &NONE), Cmd::None);
		// a 10 ms flicker is not an undo
		assert_eq!(g.step(2.0, &b), Cmd::None);
		assert_eq!(g.step(2.01, &NONE), Cmd::None);
	}

	#[test]
	fn both_grips_for_one_second_leave() {
		let mut g = ExitGuard::new(0.0);
		let both = [HandIn { grab: true, ..T }, HandIn { grab: true, ..T }];
		assert_eq!(g.step(1.0, &both), Cmd::None);
		assert_eq!(g.step(1.9, &both), Cmd::None);
		assert_eq!(g.step(2.01, &both), Cmd::Exit(Why::BothGrips));
	}

	#[test]
	fn one_grip_or_a_long_release_does_not_leave() {
		let mut g = ExitGuard::new(0.0);
		let one = with(0, |h| h.grab = true);
		for i in 0..40 {
			assert_eq!(g.step(1.0 + i as f64 * 0.1, &one), Cmd::None);
		}
		let both = [HandIn { grab: true, ..T }, HandIn { grab: true, ..T }];
		let mut g = ExitGuard::new(0.0);
		assert_eq!(g.step(1.0, &both), Cmd::None);
		assert_eq!(g.step(1.8, &both), Cmd::None);
		// released for longer than the grace: the timer starts again
		assert_eq!(g.step(2.1, &one), Cmd::None);
		assert_eq!(g.step(2.2, &both), Cmd::None);
		assert_eq!(g.step(3.0, &both), Cmd::None);
		assert_eq!(g.step(3.25, &both), Cmd::Exit(Why::BothGrips));
	}

	#[test]
	fn a_grip_flicker_keeps_the_timer() {
		let mut g = ExitGuard::new(0.0);
		let both = [HandIn { grab: true, ..T }, HandIn { grab: true, ..T }];
		let one = with(0, |h| h.grab = true);
		assert_eq!(g.step(1.0, &both), Cmd::None);
		assert_eq!(g.step(1.1, &one), Cmd::None);
		assert_eq!(g.step(1.2, &both), Cmd::None);
		assert_eq!(g.step(2.05, &both), Cmd::Exit(Why::BothGrips));
	}

	#[test]
	fn ninety_seconds_without_buttons_leave() {
		let mut g = ExitGuard::new(0.0);
		assert_eq!(g.step(89.0, &NONE), Cmd::None);
		assert_eq!(g.step(90.0, &NONE), Cmd::Exit(Why::Idle));
	}

	#[test]
	fn any_button_or_the_tab_resets_idle() {
		let mut g = ExitGuard::new(0.0);
		let trig = with(0, |h| h.click = true);
		assert_eq!(g.step(80.0, &trig), Cmd::None);
		assert_eq!(g.step(160.0, &NONE), Cmd::None);
		g.touch(165.0);
		assert_eq!(g.step(250.0, &NONE), Cmd::None);
		assert_eq!(g.step(255.0, &NONE), Cmd::Exit(Why::Idle));
	}

	#[test]
	fn lost_tracking_leaves_after_a_while() {
		let mut g = ExitGuard::new(0.0);
		let lost = [HandIn::default(), HandIn::default()];
		assert_eq!(g.step(1.0, &NONE), Cmd::None);
		assert_eq!(g.step(2.0, &lost), Cmd::None);
		assert_eq!(g.step(20.9, &lost), Cmd::None);
		assert_eq!(g.step(21.0, &lost), Cmd::Exit(Why::TrackingLost));
		// one hand is enough
		let mut g = ExitGuard::new(0.0);
		let one = [HandIn::default(), T];
		for i in 0..20 {
			assert_eq!(g.step(i as f64, &one), Cmd::None);
		}
	}

	#[test]
	fn reset_starts_all_timers_again() {
		let mut g = ExitGuard::new(0.0);
		let b = with(1, |h| h.exit_btn = true);
		assert_eq!(g.step(0.5, &b), Cmd::None);
		g.reset(10.0);
		assert_eq!(g.step(10.2, &NONE), Cmd::None);
		assert_eq!(g.step(99.0, &NONE), Cmd::None);
		assert_eq!(g.step(100.0, &NONE), Cmd::Exit(Why::Idle));
	}

	#[test]
	fn a_switched_off_controller_with_a_pose_is_lost() {
		let off = [HandIn { seen: false, ..T }; 2];
		let mut g = ExitGuard::new(0.0);
		assert_eq!(g.step(TRACK_LOST_S - 0.1, &off), Cmd::None);
		assert_eq!(g.step(TRACK_LOST_S, &off), Cmd::Exit(Why::TrackingLost));
		// a held trigger in a dead zone is not an abandoned controller
		let mut g = ExitGuard::new(0.0);
		let held = [HandIn { click: true, ..off[0] }, off[1]];
		assert_eq!(g.step(TRACK_LOST_S + 5.0, &held), Cmd::None);
	}
}
