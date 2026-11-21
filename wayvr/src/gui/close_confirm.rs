//! Closing a window by accident is annoying, so the close buttons need three presses in a row
//! (at most four seconds apart; a toast counts down "ще N"). Same idea as the «Вийти» watch
//! button. Idea from chaixshot/xsoverlay-tweak (MIT); own code.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use wgui::i18n::Translation;
use wlx_common::overlays::ToastTopic;

use crate::{
    backend::input::{Pulse, pulse_last_hand},
    overlays::toast::Toast,
    state::AppState,
};

const NEED: u8 = 3;
const WINDOW: Duration = Duration::from_secs(4);

/// what is being closed, how many presses so far, and when the last one was
static PENDING: Mutex<Option<(String, u8, Instant)>> = Mutex::new(None);

/// Call on every press of a close button. True on the third press in a row on the same target.
pub fn press(app: &mut AppState, target: &str, title: &str) -> bool {
    let mut pending = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let count = match pending.as_ref() {
        Some((t, n, at)) if t == target && at.elapsed() < WINDOW => n + 1,
        _ => 1,
    };
    if count >= NEED {
        *pending = None;
        return true;
    }
    *pending = Some((target.to_string(), count, Instant::now()));
    drop(pending);

    let left = NEED - count;
    Toast::new(
        ToastTopic::System,
        Some(Translation::from_raw_text(&format!("Закрити «{title}»?"))),
        Translation::from_raw_text(&format!(
            "Ще {left} {} — натискай далі за 4 секунди",
            if left == 1 { "клік" } else { "кліки" }
        )),
    )
    .with_timeout(4.0)
    .submit(app);
    pulse_last_hand(app, Pulse::Toggle);
    false
}
