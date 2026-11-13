//! Where the real VIVE trackers are (the real pose, so the model lies on the physical tracker), for drawing their 3D models (see `controllers.rs`).
//!
//! On Monado the "Калібрування трекерів" program (fbt-calibrator) has a bridge inside the
//! runtime that publishes every device's pose to `/dev/shm/fbtcal-devices-v2`: the real one and
//! the one apps get after the calibration. Those poses are in Monado's own tracking space, not in
//! the space WayVR draws in, so the headset (known in both) is used to find the way between them.
//!
//! Created with Claude (AI).

use std::{fs::File, os::unix::fs::FileExt, time::{Duration, Instant}};

use glam::{Affine3A, Quat, Vec3};

const PATH: &str = "/dev/shm/fbtcal-devices-v2";
const MAGIC: u32 = 0x4642_4d32; // "FBM2"
const AT: usize = 16;
const SIZE: usize = 200;
const COUNT: usize = 24;
const KIND_HMD: u32 = 1;
const KIND_TRACKER: u32 = 4;
/// A pose older than this is a device that went away
const STALE_NS: u64 = 500_000_000;
/// How fast the Monado→WayVR transform follows the headset (per frame); the headset pose seen here is
/// a little ahead of the published one while the head moves, which averages out
const FOLLOW: f32 = 0.04;

pub struct TrackerFeed {
    file: Option<File>,
    next_open: Instant,
    /// WayVR space from Monado space
    fit: Option<Affine3A>,
}

fn mono_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn f64s<const N: usize>(b: &[u8], at: usize) -> [f32; N] {
    std::array::from_fn(|i| f64::from_le_bytes(b[at + i * 8..at + i * 8 + 8].try_into().unwrap()) as f32)
}
/// pose from the file: position then rotation as w x y z
fn pose(b: &[u8], pos_at: usize) -> Affine3A {
    let p = f64s::<3>(b, pos_at);
    let r = f64s::<4>(b, pos_at + 24);
    Affine3A::from_rotation_translation(Quat::from_xyzw(r[1], r[2], r[3], r[0]).normalize(), Vec3::from(p))
}

impl TrackerFeed {
    pub fn new() -> Self {
        Self { file: None, next_open: Instant::now(), fit: None }
    }

    /// Poses (in WayVR space) of the trackers that are tracking now. `hmd` is the headset in WayVR space.
    pub fn poll(&mut self, hmd: &Affine3A) -> Vec<Affine3A> {
        if self.file.is_none() {
            if Instant::now() < self.next_open {
                return Vec::new();
            }
            self.next_open = Instant::now() + Duration::from_secs(2);
            self.file = File::open(PATH).ok();
        }
        let Some(file) = &self.file else {
            return Vec::new();
        };
        let mut buf = vec![0u8; AT + SIZE * COUNT];
        if file.read_exact_at(&mut buf, 0).is_err() || u32_at(&buf, 0) != MAGIC {
            self.file = None;
            self.fit = None;
            return Vec::new();
        }
        let now = mono_ns();
        if now.saturating_sub(u64_at(&buf, 8)) > 2_000_000_000 {
            self.fit = None; // Monado restarted or the bridge is silent: start over
            return Vec::new();
        }

        let mut head: Option<Affine3A> = None;
        let mut trackers = Vec::new();
        for i in 0..COUNT {
            let at = AT + i * SIZE;
            let (seq, kind, valid) = (u32_at(&buf, at + 64), u32_at(&buf, at + 68), u32_at(&buf, at + 72));
            if buf[at] == 0 || seq & 1 == 1 || valid == 0 || now.saturating_sub(u64_at(&buf, at + 80)) > STALE_NS {
                continue;
            }
            match kind {
                KIND_HMD => head = Some(pose(&buf, at + 88)),
                KIND_TRACKER => trackers.push(pose(&buf, at + 88)),
                _ => {}
            }
        }
        let Some(head) = head else {
            return Vec::new();
        };

        let now_fit = *hmd * head.inverse();
        self.fit = Some(match self.fit {
            None => now_fit,
            Some(old) => {
                let (_, ro, to) = old.to_scale_rotation_translation();
                let (_, rn, tn) = now_fit.to_scale_rotation_translation();
                Affine3A::from_rotation_translation(ro.slerp(rn, FOLLOW), to.lerp(tn, FOLLOW))
            }
        });
        let fit = self.fit.unwrap();
        trackers.into_iter().map(|t| fit * t).collect()
    }
}
