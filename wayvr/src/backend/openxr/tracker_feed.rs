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
/// How fast the Monado→WayVR transform follows the headset (per frame)
const FOLLOW: f32 = 0.35;
/// Never guess further ahead than this (seconds)
const MAX_AHEAD: f32 = 0.05;
/// Samples kept per device and the stretch of time the speed is measured over (seconds)
const RING: usize = 64;
const SPEED_WINDOW: f32 = 0.025;
/// Speeds above these are measuring errors (m/s, rad/s)
const MAX_SPEED: f32 = 6.0;
const MAX_TURN: f32 = 25.0;

/// What the recent samples of one device say about how it moves
#[derive(Clone, Copy)]
struct Hist {
    /// (time ns, position, rotation) of the last samples, newest last; rotations kept on one side of the sphere
    ring: [(u64, Vec3, Quat); RING],
    len: usize,
    vel: Vec3,
    ang: Vec3,
}

impl Default for Hist {
    fn default() -> Self {
        Self { ring: [(0, Vec3::ZERO, Quat::IDENTITY); RING], len: 0, vel: Vec3::ZERO, ang: Vec3::ZERO }
    }
}

pub struct TrackerFeed {
    file: Option<File>,
    next_open: Instant,
    /// WayVR space from Monado space
    fit: Option<Affine3A>,
    hist: [Hist; COUNT],
    last_log: Instant,
    /// how many trackers the last line of the log told about
    logged: usize,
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
/// position and rotation (stored as w x y z) of the pose at `pos_at`
fn pos_rot(b: &[u8], pos_at: usize) -> (Vec3, Quat) {
    let p = f64s::<3>(b, pos_at);
    let r = f64s::<4>(b, pos_at + 24);
    (Vec3::from(p), Quat::from_xyzw(r[1], r[2], r[3], r[0]).normalize())
}

impl Hist {
    fn newest(&self) -> (u64, Vec3, Quat) {
        self.ring[self.len - 1]
    }

    /// Takes a new sample (ignored when it is the one already known) and works out the speed from a
    /// stretch of at least `SPEED_WINDOW`, so that the noise of single samples (a millimetre in a
    /// millisecond is a metre per second) does not get multiplied by the look-ahead
    fn feed(&mut self, t: u64, pos: Vec3, mut rot: Quat) {
        if self.len > 0 {
            let (lt, _, lq) = self.newest();
            if t == lt {
                return;
            }
            if t < lt || t - lt > 100_000_000 {
                *self = Self::default(); // time went backwards or a long silence: start over
            } else if rot.dot(lq) < 0.0 {
                rot = -rot; // same rotation, other side: keep the turn between samples short
            }
        }
        if self.len == RING {
            self.ring.copy_within(1.., 0);
            self.len -= 1;
        }
        self.ring[self.len] = (t, pos, rot);
        self.len += 1;

        // oldest sample that is still inside the window and at least SPEED_WINDOW older than the newest
        let (nt, np, nq) = self.newest();
        let mut from = None;
        for i in (0..self.len - 1).rev() {
            let age = (nt - self.ring[i].0) as f32 * 1e-9;
            if age >= SPEED_WINDOW {
                from = Some(i);
                break;
            }
        }
        let Some(i) = from else {
            self.vel = Vec3::ZERO;
            self.ang = Vec3::ZERO;
            return;
        };
        let (ot, op, oq) = self.ring[i];
        let dt = (nt - ot) as f32 * 1e-9;
        let v = (np - op) / dt;
        let mut dq = (nq * oq.inverse()).normalize();
        if dq.w < 0.0 {
            dq = -dq;
        }
        let w = dq.to_scaled_axis() / dt;
        // a person and a tracker on them do not move faster than this
        self.vel = if v.length() < MAX_SPEED { v } else { Vec3::ZERO };
        self.ang = if w.length() < MAX_TURN { w } else { Vec3::ZERO };
    }

    /// Where the device will be `secs` after its last sample, if it goes on moving the same way
    fn ahead(&self, secs: f32) -> Affine3A {
        let (_, pos, rot) = self.newest();
        let s = secs.clamp(0.0, MAX_AHEAD);
        Affine3A::from_rotation_translation((Quat::from_scaled_axis(self.ang * s) * rot).normalize(), pos + self.vel * s)
    }
}

impl TrackerFeed {
    pub fn new() -> Self {
        Self { file: None, next_open: Instant::now(), fit: None, hist: [Hist::default(); COUNT], last_log: Instant::now(), logged: usize::MAX }
    }

    /// Poses (in WayVR space) of the trackers that are tracking now, moved on to the moment the
    /// frame will be shown. `hmd` is the headset in WayVR space (at that moment too); `lead_ns` is
    /// how far ahead of now that moment is.
    pub fn poll(&mut self, hmd: &Affine3A, lead_ns: i64) -> Vec<Affine3A> {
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

        let lead = lead_ns as f32 * 1e-9;
        let mut head: Option<Affine3A> = None;
        let mut trackers = Vec::new();
        let mut speeds: Vec<f32> = Vec::new();
        let mut head_speed = 0.0;
        for i in 0..COUNT {
            let at = AT + i * SIZE;
            let (seq, kind, valid) = (u32_at(&buf, at + 64), u32_at(&buf, at + 68), u32_at(&buf, at + 72));
            let t = u64_at(&buf, at + 80);
            if buf[at] == 0 || seq & 1 == 1 || valid == 0 || now.saturating_sub(t) > STALE_NS {
                self.hist[i] = Hist::default();
                continue;
            }
            if kind != KIND_HMD && kind != KIND_TRACKER {
                continue;
            }
            let (p, r) = pos_rot(&buf, at + 88); // the REAL pose, so the model lies on the physical tracker
            self.hist[i].feed(t, p, r);
            let age = now.saturating_sub(t) as f32 * 1e-9;
            if self.hist[i].len == 0 {
                continue;
            }
            let pose = self.hist[i].ahead(age + lead);
            if kind == KIND_HMD {
                head = Some(pose);
                head_speed = self.hist[i].vel.length();
            } else {
                trackers.push(pose);
                speeds.push(self.hist[i].vel.length());
            }
        }
        let Some(head) = head else {
            return Vec::new();
        };

        // headset and trackers are moved on the same way, so what is left between the two spaces
        // does not depend on how fast the head moves: follow it quickly (a playspace drag moves it)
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
        // (a line every 3 seconds was 70 % of the log, and the log is in memory: /tmp)
        let jump = (now_fit.translation - fit.translation).length();
        let news = self.logged != speeds.len() || jump > 0.05;
        if self.last_log.elapsed() >= Duration::from_secs(if news { 3 } else { 300 }) {
            self.last_log = Instant::now();
            self.logged = speeds.len();
            let (_, rot, pos) = fit.to_scale_rotation_translation();
            log::info!(
                "Tracker feed: space shift ({:.2} {:.2} {:.2}) turn {:.1}°, fit error {:.1} cm, look-ahead {:.1} ms, head {:.2} m/s, trackers {} at {:.2?} m/s",
                pos.x, pos.y, pos.z, rot.to_euler(glam::EulerRot::YXZ).0.to_degrees(), jump * 100.0,
                lead * 1000.0, head_speed, speeds.len(), speeds
            );
        }
        trackers.into_iter().map(|t| fit * t).collect()
    }
}
