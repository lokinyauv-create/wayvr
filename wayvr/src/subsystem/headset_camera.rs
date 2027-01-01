//! The two front cameras of the Valve Index, read straight from the kernel (V4L2): no runtime gives them to a
//! program under Monado. One USB camera sends both pictures side by side, YUYV.
//!
//! The camera only runs while somebody wants it (`want(true)`), nothing is ever saved or sent anywhere.
//! `WAYVR_CAMERA_TEST=file` (a raw YUYV picture) stands in for the headset in tests.
//! Created with Claude (AI).

use std::{
    fs::{File, OpenOptions},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::PathBuf,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};

pub const WIDTH: usize = 1920;
pub const HEIGHT: usize = 960;
const BYTES: usize = WIDTH * HEIGHT * 2;
const USB_ID: (&str, &str) = ("28de", "2400");
const BUFFERS: u32 = 4;
/// the camera goes on for a while after the last need: stepping to and fro does not restart it every time
const LINGER: Duration = Duration::from_secs(5);
/// a camera that could not be opened is tried again only so often
const RETRY: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Frame {
    /// WIDTH × HEIGHT, YUYV
    pub yuyv: Arc<Vec<u8>>,
    /// when the picture was taken
    pub at: Instant,
    pub number: u64,
}

static WANTED: AtomicBool = AtomicBool::new(false);
static LATEST: Mutex<Option<Frame>> = Mutex::new(None);
static PROBLEM: Mutex<Option<String>> = Mutex::new(None);

pub fn want(on: bool) {
    static START: Once = Once::new();
    WANTED.store(on, Relaxed);
    if on {
        START.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("headset-camera".into()).spawn(work) {
                log::warn!("camera: no thread: {e}");
            }
        });
    }
}

/// The newest picture. An old one is never given: a frozen picture of the room is worse than none
pub fn latest() -> Option<Frame> {
    LATEST.lock().unwrap().clone().filter(|f| f.at.elapsed() < Duration::from_millis(400))
}

/// Why there is no picture, if so
pub fn problem() -> Option<String> {
    PROBLEM.lock().unwrap().clone()
}

fn work() {
    let mut number = 0;
    loop {
        if !WANTED.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        let result = match std::env::var("WAYVR_CAMERA_TEST") {
            Ok(path) => run_file(&path, &mut number),
            Err(_) => run_camera(&mut number),
        };
        *LATEST.lock().unwrap() = None;
        match result {
            Ok(()) => log::info!("camera: off"),
            Err(e) => {
                let text = format!("{e:#}");
                let mut p = PROBLEM.lock().unwrap();
                if p.as_deref() != Some(text.as_str()) {
                    log::warn!("camera: {text}");
                }
                *p = Some(text);
                drop(p);
                std::thread::sleep(RETRY);
            }
        }
    }
}

/// right after the start the camera sends plain green: no colour bytes at all
fn is_green(yuyv: &[u8]) -> bool {
    let (mut sum, mut n) = (0usize, 0usize);
    for c in yuyv.chunks_exact(4).step_by(997) {
        sum += c[1] as usize + c[3] as usize;
        n += 2;
    }
    sum < n * 24
}

fn publish(yuyv: Vec<u8>, at: Instant, number: &mut u64) {
    if is_green(&yuyv) {
        return;
    }
    *number += 1;
    if *number == 1 {
        log::info!("camera: first picture");
    }
    *PROBLEM.lock().unwrap() = None;
    *LATEST.lock().unwrap() = Some(Frame { yuyv: Arc::new(yuyv), at, number: *number });
}

/// keeps going until nobody has wanted the camera for a while
struct Need(Instant);

impl Need {
    fn still(&mut self) -> bool {
        if WANTED.load(Relaxed) {
            self.0 = Instant::now();
        }
        self.0.elapsed() < LINGER
    }
}

fn run_file(path: &str, number: &mut u64) -> anyhow::Result<()> {
    let mut need = Need(Instant::now());
    while need.still() {
        let data = std::fs::read(path).with_context(|| path.to_string())?;
        ensure!(data.len() == BYTES, "{path}: {} bytes instead of {BYTES}", data.len());
        publish(data, Instant::now(), number);
        std::thread::sleep(Duration::from_millis(18));
    }
    Ok(())
}

/// the /dev/videoN of the headset, by its USB numbers: the order of cameras changes at every start
fn find() -> anyhow::Result<PathBuf> {
    let mut found = Vec::new();
    for e in std::fs::read_dir("/sys/class/video4linux").context("no cameras at all")?.flatten() {
        let Ok(interface) = std::fs::canonicalize(e.path().join("device")) else { continue };
        let read = |n: &str| interface.parent().and_then(|p| std::fs::read_to_string(p.join(n)).ok()).unwrap_or_default();
        if (read("idVendor").trim(), read("idProduct").trim()) == USB_ID {
            found.push(PathBuf::from("/dev").join(e.file_name()));
        }
    }
    found.sort();
    // (the first node gives pictures, the second one only their metadata)
    found.into_iter().next().context("the camera of the headset is not connected")
}

// ---------------- V4L2 ----------------

const CAPTURE: u32 = 1; // V4L2_BUF_TYPE_VIDEO_CAPTURE
const MMAP: u32 = 1; // V4L2_MEMORY_MMAP
const YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const TIMESTAMP_MASK: u32 = 0xe000;
const TIMESTAMP_MONOTONIC: u32 = 0x2000;
const BUF_ERROR: u32 = 0x40;

/// v4l2_format: the union is aligned to 8 bytes because one of its variants holds pointers
#[repr(C, align(8))]
struct Format {
    kind: u32,
    pad: u32,
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    rest: [u32; 44],
}

#[repr(C)]
#[derive(Default)]
struct RequestBuffers {
    count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags: u32,
}

#[repr(C)]
struct Buffer {
    index: u32,
    kind: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    offset: u64,
    length: u32,
    reserved: [u32; 2],
}

const _: () = assert!(size_of::<Format>() == 208 && size_of::<RequestBuffers>() == 20 && size_of::<Buffer>() == 88);

impl Buffer {
    fn new(index: u32) -> Self {
        Self {
            index,
            kind: CAPTURE,
            bytesused: 0,
            flags: 0,
            field: 0,
            timestamp: libc::timeval { tv_sec: 0, tv_usec: 0 },
            timecode: [0; 4],
            sequence: 0,
            memory: MMAP,
            offset: 0,
            length: 0,
            reserved: [0; 2],
        }
    }
}

/// `_IOC(dir, 'V', nr, size)`; dir: 1 = write, 3 = both
const fn code(dir: u64, nr: u64, size: usize) -> u64 {
    dir << 30 | (size as u64) << 16 | (b'V' as u64) << 8 | nr
}

fn ioctl<T>(f: &File, code: u64, arg: &mut T, what: &'static str) -> anyhow::Result<()> {
    loop {
        // SAFETY: every caller passes the struct whose size is a part of the code
        if unsafe { libc::ioctl(f.as_raw_fd(), code as _, std::ptr::from_mut(arg)) } == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e).context(what);
        }
    }
}

struct Mapping(*mut libc::c_void, usize);

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: mapped by `run_camera` with this very length
        unsafe { libc::munmap(self.0, self.1) };
    }
}

fn run_camera(number: &mut u64) -> anyhow::Result<()> {
    let path = find()?;
    let f = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(&path).with_context(|| format!("{}", path.display()))?;

    let mut fmt = Format { kind: CAPTURE, pad: 0, width: WIDTH as _, height: HEIGHT as _, pixelformat: YUYV, field: 1, bytesperline: 0, sizeimage: 0, rest: [0; 44] };
    ioctl(&f, code(3, 5, size_of::<Format>()), &mut fmt, "the size of the picture (is another program using the camera?)")?;
    if (fmt.width as usize, fmt.height as usize, fmt.pixelformat) != (WIDTH, HEIGHT, YUYV) {
        bail!("the camera gives {}x{} {:?} instead of {WIDTH}x{HEIGHT} YUYV", fmt.width, fmt.height, fmt.pixelformat.to_le_bytes().map(char::from));
    }
    let stride = (fmt.bytesperline as usize).max(WIDTH * 2);

    let mut req = RequestBuffers { count: BUFFERS, kind: CAPTURE, memory: MMAP, ..Default::default() };
    ioctl(&f, code(3, 8, size_of::<RequestBuffers>()), &mut req, "buffers")?;
    let mut maps = Vec::new();
    for i in 0..req.count {
        let mut b = Buffer::new(i);
        ioctl(&f, code(3, 9, size_of::<Buffer>()), &mut b, "a buffer")?;
        // (a union in C: the offset is its first 32 bits)
        let offset = (b.offset & 0xffff_ffff) as libc::off_t;
        // SAFETY: the length and the offset come from the driver, the result is checked
        let p = unsafe { libc::mmap(std::ptr::null_mut(), b.length as _, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, f.as_raw_fd(), offset) };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("memory of a buffer");
        }
        maps.push(Mapping(p, b.length as _));
        ioctl(&f, code(3, 15, size_of::<Buffer>()), &mut b, "queue")?;
    }
    let mut kind = CAPTURE as i32;
    ioctl(&f, code(1, 18, size_of::<i32>()), &mut kind, "start")?;
    log::info!("camera: on, {}", path.display());

    let result = stream(&f, &maps, stride, number);
    let _ = ioctl(&f, code(1, 19, size_of::<i32>()), &mut kind, "stop");
    result
}

fn stream(f: &File, maps: &[Mapping], stride: usize, number: &mut u64) -> anyhow::Result<()> {
    let mut need = Need(Instant::now());
    let mut last = Instant::now();
    while need.still() {
        let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd
        let n = unsafe { libc::poll(&raw mut p, 1, 200) };
        if n > 0 && p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            bail!("the camera went away");
        }
        if n <= 0 {
            ensure!(last.elapsed() < Duration::from_secs(4), "the camera is on but sends nothing (is the headset asleep?)");
            continue;
        }
        let mut b = Buffer::new(0);
        ioctl(f, code(3, 17, size_of::<Buffer>()), &mut b, "a picture")?;
        last = Instant::now();
        let m = maps.get(b.index as usize).context("a buffer nobody asked for")?;
        let need_bytes = stride * (HEIGHT - 1) + WIDTH * 2;
        if b.flags & BUF_ERROR == 0 && b.bytesused as usize >= need_bytes && m.1 >= need_bytes {
            // SAFETY: the driver does not write into a buffer between DQBUF and QBUF; the length is checked above
            let raw = unsafe { std::slice::from_raw_parts(m.0.cast::<u8>(), need_bytes) };
            let mut out = Vec::with_capacity(BYTES);
            for y in 0..HEIGHT {
                out.extend_from_slice(&raw[y * stride..][..WIDTH * 2]);
            }
            publish(out, taken_at(&b), number);
        }
        ioctl(f, code(3, 15, size_of::<Buffer>()), &mut b, "queue")?;
    }
    Ok(())
}

/// the time of the picture as told by the kernel
fn taken_at(b: &Buffer) -> Instant {
    let now = Instant::now();
    if b.flags & TIMESTAMP_MASK != TIMESTAMP_MONOTONIC {
        return now;
    }
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid pointer
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut t) };
    let us = (t.tv_sec - b.timestamp.tv_sec) * 1_000_000 + t.tv_nsec / 1000 - b.timestamp.tv_usec;
    now.checked_sub(Duration::from_micros(us.clamp(0, 300_000) as u64)).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_first_green_pictures_are_dropped() {
        assert!(super::is_green(&vec![0u8; 100_000]));
        assert!(!super::is_green(&[16u8, 128, 16, 128].repeat(25_000)));
    }
}
