//! "Pick mode": the Зона tab sends the user to the Games / Apps tab; the next tile she taps is added to
//! the games of the play space instead of being launched. Valid for a minute.
//! Created with Claude (AI).

use std::{sync::Mutex, time::{Duration, Instant}};

use wlx_common::playspace_gate::{self as gate, Pick};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
	Steam,
	Apps,
}

static STATE: Mutex<Option<(Kind, Instant)>> = Mutex::new(None);

pub fn start(kind: Kind) {
	if let Ok(mut s) = STATE.lock() {
		*s = Some((kind, Instant::now() + Duration::from_secs(60)));
	}
}

pub fn active(kind: Kind) -> bool {
	STATE
		.lock()
		.ok()
		.and_then(|s| *s)
		.is_some_and(|(k, until)| k == kind && Instant::now() < until)
}

pub fn finish() {
	if let Ok(mut s) = STATE.lock() {
		*s = None;
	}
}

/// Adds the game to the saved choice
pub fn commit(label: &str, patterns: Vec<String>) {
	let mut g = gate::load();
	let pick = Pick { label: label.to_string(), patterns };
	if !g.picks.contains(&pick) {
		g.picks.push(pick);
		gate::save(&g);
	}
	finish();
}
