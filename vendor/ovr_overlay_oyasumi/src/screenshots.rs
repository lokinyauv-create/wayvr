use std::ffi::CStr;
use std::marker::PhantomData;
use std::pin::Pin;

use crate::{errors::EVRScreenshotError, sys, Context};

pub struct ScreenshotsManager<'c> {
    ctx: PhantomData<&'c Context>,
    inner: Pin<&'c mut sys::IVRScreenshots>,
}

type Result<T> = std::result::Result<T, EVRScreenshotError>;

impl<'c> ScreenshotsManager<'c> {
    /// `None`: this SteamVR has no screenshots
    pub(super) fn new(_ctx: &'c Context) -> Option<Self> {
        let inner = unsafe { sys::VRScreenshots().as_mut::<'c>()? };
        Some(Self {
            ctx: Default::default(),
            inner: unsafe { Pin::new_unchecked(inner) },
        })
    }

    /// Writes what the running application shows now: one eye into `preview`, both eyes side by side
    /// (left | right) into `stereo`. Names without an extension; the files get `.png` and are ready a
    /// little later.
    pub fn take_stereo_screenshot(&mut self, preview: &CStr, stereo: &CStr) -> Result<()> {
        let mut handle: sys::ScreenshotHandle_t = 0;
        let err = unsafe {
            self.inner
                .as_mut()
                .TakeStereoScreenshot(&mut handle, preview.as_ptr(), stereo.as_ptr())
        };
        EVRScreenshotError::new(err)
    }
}
