//! Loads the Whisper engine for the voice key of the virtual keyboard.
//! (The old stand-alone dictation panel was removed: the keyboard is the only voice input.)

use wgui::{i18n::Translation, log::LogErr};
use wlx_common::{data_dir, overlays::ToastTopic};

use crate::{
    overlays::toast::Toast,
    state::AppState,
    subsystem::whisper_stt::WhisperStt,
};

/// Loads the Whisper engine when it is not loaded yet (toasts when the model is missing).
/// Used by the voice key of the keyboard.
pub fn ensure_whisper(app: &mut AppState) -> bool {
    if app.whisper_sst.is_some() {
        return true;
    }
    let model_path = data_dir::get_path("whisper").join(app.session.config.whisper_model.as_ref());
    if !model_path.is_file() {
        Toast::new(
            ToastTopic::System,
            Some(Translation::from_translation_key("WHISPER.MODEL_NOT_DOWNLOADED")),
            Translation::from_translation_key("WHISPER.DOWNLOAD_GUIDANCE"),
        )
        .with_timeout(5.)
        .with_sound(true)
        .submit(app);
        return false;
    }
    match WhisperStt::new(model_path).log_err("Error while starting Whisper engine") {
        Ok(x) => {
            app.whisper_sst = Some(x);
            true
        }
        Err(e) => {
            Toast::new(
                ToastTopic::System,
                Some(Translation::from_translation_key("WHISPER.INIT_ERROR")),
                Translation::from_raw_text_string(e.to_string()),
            )
            .with_timeout(5.)
            .with_sound(true)
            .submit(app);
            false
        }
    }
}
