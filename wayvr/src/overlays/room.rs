//! «Кімната» in the headset: walls and furniture drawn as faint grids that light up near the
//! headset, the controllers and the trackers. Data and geometry live in `wlx_common::room`.
//! One overlay per face (a wall has 1, a box 5); an overlay is shown only while something is near it.
//! The same code runs under Monado and SteamVR: the backends only feed `tracker_points`.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::Mutex,
    time::{Duration, Instant},
};

use glam::{Affine3A, Vec3, Vec3A};
use wgui::{
    drawing::Color,
    event::EventListenerKind,
    layout::WidgetID,
    parser::Fetchable,
    widget::{EventResult, rectangle::WidgetRectangle},
};
use wlx_common::room_things::{self as things, Rest};
use wlx_common::{
    overlays::{BackendAttrib, BackendAttribValue, ToastTopic},
    room::{self, Anchor, Face, FaceGrid, Handle, Pattern, RoomData, RoomItem, RoomKind, Style, box_vertical, drag_face, effective_opacity, effective_style, handle_world, item_enabled},
    room_align::{self, AlignErr, Drift},
    room_chain::{self, AddResult, Next, Reject},
    room_frame,
    room_input::{Cmd, ExitGuard, HandIn, HandLock, Why},
    room_plan::{Act, GHOST_POOL, MAX_ROOM_OVERLAYS, Planner, Shape, Want, assign_slots, preview_dims},
    room_touch::{Shaky, TouchFilter},
    room_trace::Trace,
    windowing::{OverlayWindowState, Positioning},
};

use super::room_menu::Step;
use crate::{
    backend::input::Haptics,
    gui::panel::{GuiPanel, NewGuiPanelParams},
    overlays::toast::Toast,
    state::AppState,
    windowing::{
        OverlayID,
        manager::OverlayWindowManager,
        window::{OverlayCategory, OverlayWindowConfig, OverlayWindowData},
    },
};

/// grid lines show a little before the thing is really that close
const MARGIN: f32 = 0.05;

type Key = (u32, usize);

/// alphas (0..1) of the cells of each face, written by the tick, read by the face backends
static ALPHAS: Mutex<Option<HashMap<Key, Vec<f32>>>> = Mutex::new(None);

fn alphas() -> std::sync::MutexGuard<'static, Option<HashMap<Key, Vec<f32>>>> {
    ALPHAS.lock().unwrap()
}

/// The shape the planner compares: the grid plus what is baked into the texture (pattern, line thickness).
/// A style change that alters it rebuilds the overlay through the planner (cooldown, one overlay per face).
fn shape_of(g: &FaceGrid, style: &Style) -> Shape {
    Shape { cols: g.cols, rows: g.rows, aspect: g.aspect, look: style.look_key() }
}

/// grid of a face: a preview uses a texture snapped to a ladder of proportions (see `room_plan::preview_dims`)
/// and always the default look; a real face uses the cell size of its style
fn grid_for(preview: bool, w: f32, h: f32, style: &Style) -> FaceGrid {
    if preview {
        let (pw, ph) = preview_dims(w, h);
        room::face_grid(pw, ph)
    } else {
        room::face_grid_cell(w, h, style.cell_m)
    }
}

/// What of a style is applied live, without rebuilding the overlay: colour and fill of the cells
#[derive(Clone, Copy, PartialEq, Debug)]
struct RenderStyle {
    color: Option<[f32; 3]>,
    fill: f32,
}

static STYLES: Mutex<Option<HashMap<Key, RenderStyle>>> = Mutex::new(None);

fn styles() -> std::sync::MutexGuard<'static, Option<HashMap<Key, RenderStyle>>> {
    STYLES.lock().unwrap()
}

/// Which cells of the grid are drawn (the rest stay dark): stripes use every second row / column
fn cell_on(pattern: Pattern, r: usize, c: usize) -> bool {
    match pattern {
        Pattern::Stripes => r % 2 == 0,
        Pattern::VStripes => c % 2 == 0,
        _ => true,
    }
}

/// leftovers of earlier runs (a crash): the XML files are only needed while a panel is built
fn clean_stale_xml() {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        if n.starts_with("wayvr-room-") && n.ends_with(".xml") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn xml(g: &FaceGrid, style: &Style) -> String {
    let (cols, rows) = (g.cols, g.rows);
    let (cw, ch) = (g.cell_px[0], g.cell_px[1]);
    let lp = style.line_px.round().clamp(1.0, 6.0);
    let mut x = String::from("<layout version=\"2\"><elements><div id=\"room_root\" flex_direction=\"column\">");
    for r in 0..rows {
        x.push_str("<div>");
        for c in 0..cols {
            // every cell keeps its id (the colours are set by id); a cell that is not drawn just stays dark
            match style.pattern {
                Pattern::Cells => x.push_str(&format!(
                    "<rectangle id=\"c{r}_{c}\" width=\"{cw}\" height=\"{ch}\" border=\"{lp}\" color=\"primary\" border_color=\"primary\" />"
                )),
                Pattern::Solid => x.push_str(&format!(
                    "<rectangle id=\"c{r}_{c}\" width=\"{cw}\" height=\"{ch}\" border=\"0\" color=\"primary\" />"
                )),
                Pattern::Stripes | Pattern::VStripes | Pattern::Dots => {
                    let (w, h, round) = match style.pattern {
                        Pattern::Stripes => (cw, (lp * 2.0).min(ch), "0"),
                        Pattern::VStripes => ((lp * 2.0).min(cw), ch, "0"),
                        _ => {
                            let d = (cw.min(ch) * 0.3 + lp * 2.0).min(cw.min(ch));
                            (d, d, "50%")
                        }
                    };
                    x.push_str(&format!(
                        "<div width=\"{cw}\" height=\"{ch}\" align_items=\"center\" justify_content=\"center\"><rectangle id=\"c{r}_{c}\" width=\"{w}\" height=\"{h}\" border=\"0\" round=\"{round}\" color=\"primary\" /></div>"
                    ));
                }
            }
        }
        x.push_str("</div>");
    }
    x.push_str("</div></elements></layout>");
    x
}

/// how many pictures of faces were drawn (for the log of the test)
static DRAWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct FaceBackend {
    key: Key,
    panel: GuiPanel<()>,
    shown: Rc<RefCell<Vec<f32>>>,
    seen: Vec<u8>,
    render: Rc<RefCell<RenderStyle>>,
}

impl FaceBackend {
    fn new(app: &mut AppState, key: Key, grid: &FaceGrid, style: &Style) -> anyhow::Result<Self> {
        let (cols, rows) = (grid.cols, grid.rows);
        static BUILD_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = format!(
            "{}/wayvr-room-{}-{}-{}.xml",
            std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()),
            key.0,
            key.1,
            BUILD_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        std::fs::write(&path, xml(grid, style))?;
        let panel = GuiPanel::new_from_template(
            app,
            &path,
            (),
            NewGuiPanelParams {
                external_xml: true,
                ..NewGuiPanelParams::default()
            },
        );
        // the file is only read while the panel is built: nobody has to clean it up later
        let _ = std::fs::remove_file(&path);
        let mut panel = panel?;
        let shown = Rc::new(RefCell::new(vec![0.0f32; cols * rows]));
        let mut ids: Vec<WidgetID> = Vec::with_capacity(cols * rows);
        for r in 0..rows {
            for c in 0..cols {
                ids.push(panel.parser_state.get_widget_id(&format!("c{r}_{c}"))?);
            }
        }
        let root = panel.parser_state.get_widget_id("room_root")?;
        let pattern = style.pattern;
        let mask: Vec<bool> = (0..rows).flat_map(|r| (0..cols).map(move |c| cell_on(pattern, r, c))).collect();
        let render = Rc::new(RefCell::new(RenderStyle { color: style.color, fill: style.fill }));
        panel.add_event_listener(
            root,
            EventListenerKind::InternalStateChange,
            Box::new({
                let shown = shown.clone();
                let render = render.clone();
                move |common, _data, _app, _state| {
                    let palette = common.state.globals.get().palette.clone();
                    let theme = wgui::color::WguiColorName::Primary
                        .to_wgui_color()
                        .resolve(&palette);
                    let rs = *render.borrow();
                    let base = rs.color.map_or((theme.r, theme.g, theme.b), |c| (c[0], c[1], c[2]));
                    // the inside of a cell: the cells keep the old faint fill, lines and dots are solid
                    let fill = match pattern {
                        Pattern::Cells => rs.fill,
                        Pattern::Solid => rs.fill.max(0.25),
                        _ => 1.0,
                    };
                    let vals = shown.borrow();
                    for (i, id) in ids.iter().enumerate() {
                        let a = if mask.get(i).copied().unwrap_or(true) { vals.get(i).copied().unwrap_or(0.0) } else { 0.0 };
                        if let Some(mut rect) = common.state.widgets.get_as::<WidgetRectangle>(*id) {
                            rect.set_color(common, wgui::color::WguiColor::Raw(Color::new(base.0, base.1, base.2, a * fill)));
                            rect.set_border_color(common, wgui::color::WguiColor::Raw(Color::new(base.0, base.1, base.2, a)));
                        }
                    }
                    Ok(EventResult::Pass)
                }
            }),
        );
        panel.update_layout(app)?;
        Ok(Self { key, panel, shown, seen: vec![255; cols * rows], render })
    }
}

impl crate::windowing::backend::OverlayBackend for FaceBackend {
    fn init(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel.init(app)
    }
    fn pause(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel.pause(app)
    }
    fn resume(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        // shown again with the very same light: still has to be drawn (the old picture may be gone)
        self.seen.fill(255);
        self.panel.resume(app)
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<crate::windowing::backend::ShouldRender> {
        let next: Option<Vec<f32>> = alphas().as_ref().and_then(|m| m.get(&self.key).cloned());
        let mut dirty = false;
        if let Some(next) = next {
            let q: Vec<u8> = next.iter().map(|a| (a * 40.0).round() as u8).collect();
            if q != self.seen && q.len() == self.seen.len() {
                self.seen = q;
                *self.shown.borrow_mut() = next;
                dirty = true;
            }
        }
        // colour / fill changes are applied live (no rebuild)
        let rs = styles().as_ref().and_then(|m| m.get(&self.key).copied());
        if let Some(rs) = rs
            && rs != *self.render.borrow()
        {
            *self.render.borrow_mut() = rs;
            dirty = true;
        }
        if dirty {
            self.panel.push_event(
                app,
                &wgui::event::Event::InternalStateChange(wgui::event::InternalStateChangeEvent { metadata: 0 }),
            );
        }
        self.panel.should_render(app)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut crate::windowing::backend::RenderResources) -> anyhow::Result<()> {
        DRAWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.panel.render(app, rdr)
    }
    fn frame_meta(&mut self) -> Option<crate::windowing::backend::FrameMeta> {
        self.panel.frame_meta()
    }
    fn notify(&mut self, app: &mut AppState, e: crate::windowing::backend::OverlayEventData) -> anyhow::Result<()> {
        self.panel.notify(app, e)
    }
    fn on_hover(&mut self, _app: &mut AppState, _hit: &crate::backend::input::PointerHit) -> crate::backend::input::HoverResult {
        crate::backend::input::HoverResult::default()
    }
    fn on_left(&mut self, _app: &mut AppState, _pointer: usize) {}
    fn on_pointer(&mut self, _app: &mut AppState, _hit: &crate::backend::input::PointerHit, _pressed: bool) {}
    fn on_scroll(&mut self, _app: &mut AppState, _hit: &crate::backend::input::PointerHit, _delta: crate::subsystem::hid::WheelDelta) {}
    fn get_interaction_transform(&mut self) -> Option<glam::Affine2> {
        None
    }
    fn get_attrib(&self, attrib: BackendAttrib) -> Option<BackendAttribValue> {
        self.panel.get_attrib(attrib)
    }
    fn set_attrib(&mut self, app: &mut AppState, value: BackendAttribValue) -> bool {
        self.panel.set_attrib(app, value)
    }
}

// ---------------- runtime ----------------

#[derive(Clone)]
enum Auth {
    Idle,
    WallWait { name: String, icon: String, redraw: Option<u32> },
    WallDrag { name: String, icon: String, redraw: Option<u32>, hand: usize, points: Vec<Vec3A>, last_pressed: Instant },
    BoxFirst { name: String, icon: String, redraw: Option<u32>, anchor: Anchor },
    /// `hand` is the hand that set the first corner: only it sets the second one
    BoxSecond { name: String, icon: String, redraw: Option<u32>, anchor: Anchor, first: Vec3A, hand: usize },
    /// «Змінити»: six handles on a finished box; a grip near a handle glues it to the hand until release
    BoxEdit {
        id: u32,
        /// the hand that holds a handle (None = nothing is held)
        hand: Option<usize>,
        face: Option<Handle>,
        /// where the held handle is now (the last pose of the hand while the grip was held)
        at: Vec3A,
        last_held: Instant,
    },
    /// «Перенести»: the thing goes with the hand while it presses
    Carry { id: u32, hand: Option<usize>, from: Vec3A, at: Vec3A, last_held: Instant },
    /// «Стіни по кутах»: touch a real corner + trigger = a corner of the chain; grip near a corner carries it
    Walls {
        /// the next trigger touch sets the height of the walls (a touch of the ceiling)
        height_mode: bool,
        /// (hand, corner index, where the hand holds it now)
        drag: Option<(usize, usize, Vec3A)>,
        last_add: Option<Instant>,
        last_grab: Instant,
    },
    /// «Обвести»: the hand that holds the trigger draws the walls it goes along
    Trace { hand: Option<usize>, line: Trace, held: Instant },
    /// «Повернути на місце»: two real corners are touched, one after the other (the first one, room frame)
    Align { first: Option<Vec3A> },
}

struct FaceRt {
    id: OverlayID,
    cols: usize,
    rows: usize,
    /// texture width / height the overlay was built with
    aspect: f32,
    visible: bool,
    last_flip: bool,
    /// versions of the data and of the place of the room in the play space
    geom_version: (u64, u64),
    /// where the face was put: the window manager may move it (windows placed around the headset, «Центрувати»)
    placed: Affine3A,
}

struct Runtime {
    faces: HashMap<Key, FaceRt>,
    /// which overlays exist (pure logic in `wlx_common::room_plan`)
    plan: Planner,
    frame: u64,
    denied_logged: u64,
    auth: Auth,
    seen_version: u64,
    haptic_at: [Option<Instant>; 2],
    prev_pressed: [bool; 2],
    prev_click: [bool; 2],
    prev_grab: [bool; 2],
    /// which hand draws (the first that pressed) and which one the preview follows
    lock: HandLock,
    /// the way out of a drawing mode with the physical buttons
    guard: ExitGuard,
    /// may the touches of each hand be trusted (lost tracking, jumps, a moving hand)
    touch: [TouchFilter; 2],
    /// when the base stations are compared next, and what the user was already told
    stations_at: Instant,
    told: Drift,
    /// since when the head is away from the bed / the desk of the quiet mode
    rest_away: Option<Instant>,
    /// small things she was warned about: how many buzzes, when the last
    small: HashMap<u32, (u8, Instant)>,
    /// since when the menu is out of sight while something is being drawn
    menu_lost: Option<Instant>,
    /// the menu has to be put before the eyes as soon as it is open
    menu_bring: bool,
    was_drawing: bool,
    /// when she was told last that the stations do not see the drawing hand
    blind_told: Option<Instant>,
}

static RT: Mutex<Option<Runtime>> = Mutex::new(None);

/// ids of the live preview things while drawing
const GHOST_BASE: u32 = 1_000_000;
/// the button may flicker: it counts as released only after this long
/// how close (m) the hand must be to a handle of a box for the grip to take it
const HANDLE_REACH: f32 = 0.12;
/// the notes of the driver about the base stations are looked at this often
const STATIONS_EVERY: Duration = Duration::from_secs(30);
const RELEASE_HOLD: Duration = Duration::from_millis(350);
/// a point of the drawn line every this many metres
const POINT_STEP: f32 = 0.04;
/// corners of the drawn line are found with this tolerance
const CORNER_TOL: f32 = 0.10;
const MIN_SEGMENT: f32 = 0.3;
/// Distance from the controller pose (`raw_pose`) to the point that touches the wall, metres along the
/// controller's forward axis (-Z). 0 = the pose origin itself. TODO: this must be calibrated on the real
/// controllers (Index: the origin is near the grip; the tip of the ring is a few cm in front of it).
const TIP_OFFSET_M: f32 = 0.0;
/// two accepted trigger touches are at least this far apart in time (the trigger used to flicker)
const MIN_TOUCH_INTERVAL: Duration = Duration::from_millis(500);
/// while capturing the buttons for the room tool the overlays must not click / grab
static CAPTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// when `authoring` last ran (ms since `START`): if the tick stops (the session is switched, the manager is
/// replaced) a stale `CAPTURE` must not block overlays and the game for ever
static LAST_TICK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
/// `is_drawing` is false when the tick has not run for this long
const CAPTURE_STALE_MS: u64 = 1500;
/// how to leave a drawing mode, said in the toast that starts it
const EXIT_HINT: &str = "Меню: коротко натисни правий трекпад. Вийти: потримай його (або обидва тримачі)";

/// A word of the drawing tools. While the simple menu is in front of the eyes it says everything itself, and a
/// message on top of it would only cover its buttons
fn toast(app: &mut AppState, title: &str, text: &str, secs: f32) {
    if !super::room_menu::in_view() {
        shout(app, title, text, secs);
    }
}

/// Something went wrong or was refused: the menu shows it in its title, without the menu it is a message
fn warn(app: &mut AppState, title: &str, text: &str, secs: f32) {
    if super::room_menu::in_view() {
        super::room_menu::note(text);
    } else {
        shout(app, title, text, secs);
    }
}

/// Always a message (the room has drifted)
fn shout(app: &mut AppState, title: &str, text: &str, secs: f32) {
    Toast::new(
        ToastTopic::System,
        Some(wgui::i18n::Translation::from_raw_text(title)),
        wgui::i18n::Translation::from_raw_text(text),
    )
    .with_timeout(secs)
    .submit(app);
}

/// The point of the controller that touches things: the pose origin pushed `TIP_OFFSET_M` forward.
/// In the frame of the room: everything that is drawn is kept there (see `room_frame`)
fn hand_pos(app: &AppState, h: usize) -> Vec3A {
    let pose = &app.input_state.pointers[h].raw_pose;
    let p = if TIP_OFFSET_M == 0.0 {
        pose.translation
    } else {
        pose.transform_point3a(Vec3A::new(0.0, 0.0, -TIP_OFFSET_M))
    };
    room_frame::view().inverse().transform_point3a(p)
}

/// The point of a touch, or a word to the user why it does not count
fn touch_point(app: &mut AppState, rt: &Runtime, h: usize) -> Option<Vec3A> {
    match rt.touch[h].touch(START.elapsed().as_secs_f64()) {
        Ok(p) => Some(p),
        Err(why) => {
            log::info!("room: touch refused ({why:?}, hand {h})");
            buzz(app, h, false);
            let text = match why {
                Shaky::NotSeen => "Базові станції не бачать контролер. Підніми його вище або стань збоку й торкнись ще раз.",
                Shaky::Moving => "Рука рухалась. Притримай контролер у куті й натисни ще раз.",
            };
            warn(app, "Кімната: точку не збережено", text, 4.0);
            None
        }
    }
}

/// the laser is on the menu or the watch: the press is meant for it, not for the drawing
fn on_menu(app: &AppState, h: usize) -> bool {
    // (the empty part of the menu does not take a touch away from the wall behind it)
    app.input_state.pointers[h].is_hovering() && !super::room_menu::over_blank(h)
}

/// trigger or grip held (either drives the drawing)
fn pressed(app: &AppState, h: usize) -> bool {
    let p = &app.input_state.pointers[h];
    p.tracked && (p.now.click || p.now.grab)
}

fn buzz(app: &mut AppState, h: usize, strong: bool) {
    app.input_state.pointers[h].pending_haptics = Some(Haptics {
        intensity: if strong { 0.8 } else { 0.4 },
        duration: if strong { 0.18 } else { 0.08 },
        frequency: 120.0,
    });
}

fn beep(app: &mut AppState, start: bool) {
    app.audio_sample_player.play_sample(
        &mut app.audio_system,
        if start { "input_grab" } else { "input_ungrab" },
    );
}

/// Douglas-Peucker on the floor plane (x, z): the corners of the drawn line
fn corners(points: &[Vec3A], tol: f32) -> Vec<Vec3A> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let (a, b) = (points[0], points[points.len() - 1]);
    let (ax, az, bx, bz) = (a.x, a.z, b.x, b.z);
    let len = ((bx - ax).powi(2) + (bz - az).powi(2)).sqrt().max(1e-6);
    let mut worst = (0usize, 0.0f32);
    for (i, p) in points.iter().enumerate().take(points.len() - 1).skip(1) {
        let d = ((bz - az) * p.x - (bx - ax) * p.z + bx * az - bz * ax).abs() / len;
        if d > worst.1 {
            worst = (i, d);
        }
    }
    if worst.1 > tol {
        let mut left = corners(&points[..=worst.0], tol);
        let right = corners(&points[worst.0..], tol);
        left.pop();
        left.extend(right);
        left
    } else {
        vec![a, b]
    }
}

fn wall_between(a: Vec3A, b: Vec3A, height: f32) -> Option<(Affine3A, [f32; 3])> {
    room_chain::wall_pose([a.x, a.z], [b.x, b.z], height)
}

fn ghost(n: u32, kind: RoomKind, pose: Affine3A, size: [f32; 3]) -> RoomItem {
    RoomItem {
        id: GHOST_BASE + n,
        name: String::new(),
        icon: "other".into(),
        kind,
        enabled: true,
        opacity: 1.0,
        distance: 100.0,
        pose,
        size,
        source: None,
        anchor: Anchor::Bottom,
        snap_to_floor: false,
        legroom: false,
        style: None,
        folder: None,
        order: 0,
    }
}

/// live preview while drawing: a marker under the hand, the line on the floor and the growing wall
fn ghosts(app: &AppState, auth: &Auth, snap: &RoomData, hand: Option<usize>) -> Vec<RoomItem> {
    let wall_h = snap.wall_height;
    let mut out = Vec::new();
    let mut n = 0u32;
    let marker = |p: Vec3A, out: &mut Vec<RoomItem>, n: &mut u32| {
        out.push(ghost(*n, RoomKind::Box, Affine3A::from_translation(Vec3::new(p.x, 0.0, p.z)), [0.14, 0.04, 0.14]));
        *n += 1;
    };
    match auth {
        Auth::Idle => {}
        Auth::Walls { drag, .. } => {
            let mut chain = snap.chain.clone();
            let h = chain.height.unwrap_or(wall_h);
            let at = |p: [f32; 2]| Vec3A::new(p[0], 0.0, p[1]);
            if let Some((_, i, pos)) = drag {
                // the corner is carried: show the chain with it moved (both walls follow)
                if chain.move_vertex(*i, [pos.x, pos.z]) {
                    for (pose, size) in chain.walls(h) {
                        out.push(ghost(n, RoomKind::Wall, pose, size));
                        n += 1;
                    }
                }
                marker(Vec3A::new(pos.x, 0.0, pos.z), &mut out, &mut n);
            } else {
                // the wall the next touch would add: from the last corner to the (snapped) hand point
                // ONE hand only (the one that pressed last), never both
                if let Some(hd) = hand {
                    let hp = hand_pos(app, hd);
                    match chain.next([hp.x, hp.z], snap.ortho) {
                        Next::Point(p) => {
                            if let Some(&last) = chain.verts.last()
                                && let Some((pose, size)) = room_chain::wall_pose(last, p, h)
                            {
                                out.push(ghost(n, RoomKind::Wall, pose, size));
                                n += 1;
                                out.push(ghost(n, RoomKind::Wall, pose, [size[0], 0.04, 0.0]));
                                n += 1;
                            }
                            marker(at(p), &mut out, &mut n);
                        }
                        Next::Close => {
                            // the room would close: the closing wall and the first corner
                            if let (Some(&last), Some(&first)) = (chain.verts.last(), chain.verts.first())
                                && let Some((pose, size)) = room_chain::wall_pose(last, first, h)
                            {
                                out.push(ghost(n, RoomKind::Wall, pose, size));
                                n += 1;
                            }
                        }
                        Next::None => marker(hp, &mut out, &mut n),
                    }
                }
            }
            // corner markers: the first (where the room closes) and the last one
            if let Some(&f) = chain.verts.first() {
                marker(at(f), &mut out, &mut n);
            }
            if chain.verts.len() > 1
                && let Some(&l) = chain.verts.last()
            {
                marker(at(l), &mut out, &mut n);
            }
        }
        Auth::BoxFirst { icon, .. } if things::is_spot_icon(icon) => {
            if let Some(p) = hand.map(|h| hand_pos(app, h)) {
                match things::spot(icon, p) {
                    Some((pose, size)) => out.push(ghost(n, RoomKind::Box, pose, size)),
                    None => marker(p, &mut out, &mut n),
                }
            }
        }
        Auth::Trace { hand: owner, line, .. } => {
            let before = &snap.chain.verts;
            let c = line.corners(before);
            let h = snap.chain.height.unwrap_or(wall_h);
            let at = |p: [f32; 2]| Vec3A::new(p[0], 0.0, p[1]);
            if let Some(h) = owner.or(hand) {
                marker(hand_pos(app, h), &mut out, &mut n);
            }
            if let Some(&f) = c.first() {
                marker(at(f), &mut out, &mut n);
            }
            // (there may be more walls than preview faces: the newest come first)
            if owner.is_some() {
                for w in c[before.len().saturating_sub(1)..].windows(2).rev() {
                    if let Some((pose, size)) = room_chain::wall_pose(w[0], w[1], h) {
                        out.push(ghost(n, RoomKind::Wall, pose, size));
                        n += 1;
                    }
                }
            }
        }
        Auth::WallWait { .. } | Auth::BoxFirst { .. } | Auth::Align { first: None } => {
            if let Some(h) = hand {
                marker(hand_pos(app, h), &mut out, &mut n);
            }
        }
        Auth::Align { first: Some(a) } => {
            marker(*a, &mut out, &mut n);
            if let Some(h) = hand {
                marker(hand_pos(app, h), &mut out, &mut n);
            }
        }
        Auth::BoxEdit { id, face, at, .. } => {
            if let Some(it) = snap.items.iter().find(|i| i.id == *id && i.kind == RoomKind::Box) {
                // the pool holds GHOST_POOL overlays: six handles (one face each) while nothing is held,
                // and the held handle + the new box (5 faces) while dragging
                let dot = |p: Vec3A, out: &mut Vec<RoomItem>, n: &mut u32| {
                    out.push(ghost(*n, RoomKind::Box, Affine3A::from_translation(Vec3::new(p.x, p.y - 0.02, p.z)), [0.08, 0.04, 0.08]));
                    *n += 1;
                };
                match face {
                    None => {
                        for hd in Handle::ALL {
                            dot(handle_world(it.pose, it.size, hd), &mut out, &mut n);
                        }
                    }
                    Some(f) => {
                        let (pose, size) = drag_face(it.pose, it.size, *f, *at);
                        out.push(ghost(n, RoomKind::Box, pose, size));
                        n += 1;
                        dot(handle_world(pose, size, *f), &mut out, &mut n);
                    }
                }
            }
        }
        Auth::WallDrag { hand, points, .. } => {
            let mut pts = points.clone();
            pts.push(hand_pos(app, *hand));
            let c = corners(&pts, CORNER_TOL);
            for w in c.windows(2) {
                if let Some((pose, size)) = wall_between(w[0], w[1], wall_h) {
                    out.push(ghost(n, RoomKind::Wall, pose, size));
                    n += 1;
                    out.push(ghost(n, RoomKind::Wall, pose, [size[0], 0.04, 0.0]));
                    n += 1;
                }
            }
            marker(hand_pos(app, *hand), &mut out, &mut n);
        }
        Auth::Carry { id, hand, from, at, .. } => {
            if let Some(it) = snap.items.iter().find(|i| i.id == *id) {
                out.push(ghost(n, it.kind, if hand.is_some() { things::carried(it.pose, *from, *at) } else { it.pose }, it.size));
            }
        }
        Auth::BoxSecond { first, hand: owner, icon, .. } if things::is_opening_icon(icon) => {
            out.push(ghost(n, RoomKind::Box, Affine3A::from_translation(Vec3::new(first.x, first.y - 0.02, first.z)), [0.14, 0.04, 0.14]));
            n += 1;
            if app.input_state.pointers[*owner].tracked
                && let Some((pose, size)) = things::opening(&snap.items, icon == "door", *first, hand_pos(app, *owner))
            {
                out.push(ghost(n, RoomKind::Wall, pose, size));
            }
        }
        Auth::BoxSecond { first, hand: owner, anchor, .. } => {
            let hp = app.input_state.pointers[*owner].tracked.then(|| hand_pos(app, *owner));
            // the markers sit at the real height of the touches: a thing may float in the air
            let marker_air = |p: Vec3A, out: &mut Vec<RoomItem>, n: &mut u32| {
                out.push(ghost(*n, RoomKind::Box, Affine3A::from_translation(Vec3::new(p.x, p.y - 0.02, p.z)), [0.14, 0.04, 0.14]));
                *n += 1;
            };
            marker_air(*first, &mut out, &mut n);
            if let Some(b) = hp {
                let (w, d) = ((b.x - first.x).abs().max(0.05), (b.z - first.z).abs().max(0.05));
                // the height follows the hand directly: no floor, no upper limit
                let (pose_y, height) = box_vertical(*anchor, first.y, b.y);
                out.push(ghost(
                    n,
                    RoomKind::Box,
                    Affine3A::from_translation(Vec3::new((first.x + b.x) * 0.5, pose_y, (first.z + b.z) * 0.5)),
                    [w, height, d],
                ));
                n += 1;
                marker_air(b, &mut out, &mut n);
            }
        }
    }
    out
}

/// the drawing of a wall or a box by hand
fn authoring(app: &mut AppState, rt: &mut Runtime) {
    let now_pressed = [pressed(app, 0), pressed(app, 1)];
    let prev_pressed = rt.prev_pressed;
    let menu = [on_menu(app, 0), on_menu(app, 1)];
    let rising = |h: usize| now_pressed[h] && !prev_pressed[h] && !menu[h];
    let now_click = [now_pressed[0] && app.input_state.pointers[0].now.click, now_pressed[1] && app.input_state.pointers[1].now.click];
    let now_grab = [now_pressed[0] && app.input_state.pointers[0].now.grab, now_pressed[1] && app.input_state.pointers[1].now.grab];
    let now_s = START.elapsed().as_secs_f64();
    let was_idle = matches!(rt.auth, Auth::Idle);
    let was_walls = matches!(rt.auth, Auth::Walls { .. } | Auth::WallDrag { .. } | Auth::Trace { .. });
    if !was_idle {
        for h in 0..2 {
            let (p, seen) = (hand_pos(app, h), app.input_state.pointers[h].tracked && app.input_state.pointers[h].pos_seen);
            rt.touch[h].push(now_s, p, seen);
        }
    }

    // «Стіни по кутах» requests from the settings tab
    if let a @ (room::RoomAction::ChainStart
    | room::RoomAction::TraceStart
    | room::RoomAction::ChainStop
    | room::RoomAction::ChainClose
    | room::RoomAction::ChainUndo
    | room::RoomAction::ChainRedo
    | room::RoomAction::ChainHeight
    | room::RoomAction::Align
    | room::RoomAction::AlignUndo
    | room::RoomAction::StepBack
    | room::RoomAction::Leave
    | room::RoomAction::RestoreCopy) = room::action()
    {
        room::set_action(room::RoomAction::None);
        rt.guard.touch(now_s);
        chain_action(app, rt, a);
    }

    // «Змінити» / «Готово» of the box handles
    match room::action() {
        room::RoomAction::EditBox(id) => {
            room::set_action(room::RoomAction::None);
            rt.guard.touch(now_s);
            let ok = room::snapshot().items.iter().any(|i| i.id == id && i.kind == RoomKind::Box);
            if ok {
                room::make_copy();
                room::geometry_history_clear();
                toast(app, "Кімната: зміна", &format!("Стисни тримач біля ручки (до 12 см) і тягни: ручка йде за рукою. Відпусти — готово. {EXIT_HINT}"), 9.0);
                rt.auth = Auth::BoxEdit { id, hand: None, face: None, at: Vec3A::ZERO, last_held: Instant::now() };
            } else {
                warn(app, "Кімната", "Змінювати ручками можна лише коробку (не стіну).", 4.0);
            }
        }
        room::RoomAction::Carry(id) => {
            room::set_action(room::RoomAction::None);
            rt.guard.touch(now_s);
            if room::snapshot().items.iter().any(|i| i.id == id && i.kind == RoomKind::Box) {
                room::make_copy();
                room::geometry_history_clear();
                toast(app, "Кімната: перенести", &format!("Тримай тригер і веди рукою: річ їде за нею. {EXIT_HINT}"), 7.0);
                rt.auth = Auth::Carry { id, hand: None, from: Vec3A::ZERO, at: Vec3A::ZERO, last_held: Instant::now() };
            }
        }
        room::RoomAction::EditDone => {
            room::set_action(room::RoomAction::None);
            if matches!(rt.auth, Auth::BoxEdit { .. } | Auth::Carry { .. }) {
                rt.auth = Auth::Idle;
                beep(app, false);
                toast(app, "Кімната", "Зміну завершено.", 3.0);
            }
        }
        _ => {}
    }

    // a new request from the settings tab
    match room::action() {
        room::RoomAction::None => {}
        a => {
            room::set_action(room::RoomAction::None);
            let mut anchor = room::snapshot().next_anchor;
            let (kind_wall, name, icon, redraw) = match a {
                room::RoomAction::AddWall { name, icon } => (true, name, icon, None),
                room::RoomAction::AddBox { name, icon } => (false, name, icon, None),
                room::RoomAction::AddOnFloor { name, icon } => {
                    anchor = Anchor::Floor;
                    (false, name, icon, None)
                }
                a @ (room::RoomAction::Redraw(id) | room::RoomAction::RedrawOnFloor(id)) => {
                    let snap = room::snapshot();
                    let Some(it) = snap.items.iter().find(|i| i.id == id) else {
                        rt.prev_pressed = now_pressed;
                        return;
                    };
                    if it.source.as_deref() == Some(room::SOURCE_CHAIN) {
                        // a derived wall cannot be moved alone: the chain walls become ordinary walls first
                        room::edit(room::detach_chain);
                    }
                    anchor = if matches!(a, room::RoomAction::RedrawOnFloor(_)) { Anchor::Floor } else { it.anchor };
                    (it.kind == RoomKind::Wall && !things::is_opening(it), it.name.clone(), it.icon.clone(), Some(id))
                }
                _ => {
                    rt.prev_pressed = now_pressed;
                    return;
                }
            };
            room::make_copy();
            log::info!("room: drawing started ({})", if kind_wall { "wall" } else { "box" });
            if kind_wall {
                toast(app, "Кімната: стіна", &format!("Тримай тригер (або тримач) і веди контролером по підлозі вздовж стіни. Повороти кутів — просто веди далі. Відпусти в кінці. {EXIT_HINT}"), 9.0);
                rt.auth = Auth::WallWait { name, icon, redraw };
            } else {
                let what = if things::is_opening_icon(&icon) { "у верхньому куті" } else { match anchor {
                    Anchor::Bottom => "у нижньому куті",
                    Anchor::Center => "посередині висоти, у куті",
                    Anchor::Top | Anchor::Floor => "у верхньому куті",
                } };
                let text = match icon.as_str() {
                    "chair" => format!("Торкнись сидіння й натисни тригер. {EXIT_HINT}"),
                    "small" => format!("Торкнись речі на підлозі й натисни тригер. {EXIT_HINT}"),
                    _ => format!("Торкнись контролером і натисни тригер {what} предмета (де він стоїть — хоч у повітрі). {EXIT_HINT}"),
                };
                toast(app, "Кімната: річ", &text, 8.0);
                rt.auth = Auth::BoxFirst { name, icon, redraw, anchor };
            }
        }
    }

    // a mode just started (or restarted): the timers and the owner of the drawing begin again
    if was_idle && !matches!(rt.auth, Auth::Idle) {
        rt.guard.reset(now_s);
        rt.lock.release();
    }

    // The way out with the buttons of the controller, independent of any overlay: it reads the raw state of
    // the hands, and `is_drawing` only silences overlays, never this.
    if matches!(rt.auth, Auth::Idle) {
        rt.guard.reset(now_s);
        rt.lock.release();
    } else {
        let hands = [0, 1].map(|h| {
            let p = &app.input_state.pointers[h];
            HandIn { tracked: p.tracked, seen: p.pos_seen, click: p.now.click, grab: p.now.grab, exit_btn: p.now.alt_click }
        });
        match rt.guard.step(now_s, &hands) {
            Cmd::None => {}
            Cmd::Menu => super::room_menu::call(),
            Cmd::Exit(why) => leave_mode(app, rt, why),
        }
    }

    // who draws: in the corner mode any hand may add a point, the preview follows the last one that pressed
    if matches!(rt.auth, Auth::Walls { .. }) {
        rt.lock.note_press([rising(0), rising(1)]);
    }

    let wall_h = if matches!(rt.auth, Auth::WallDrag { .. }) { room::snapshot().wall_height } else { 0.0 };
    match rt.auth.clone() {
        Auth::Idle => {}
        Auth::Walls { .. } => walls_step(app, rt, now_click, now_grab),
        Auth::Trace { .. } => trace_step(app, rt, [rising(0) && now_click[0], rising(1) && now_click[1]]),
        Auth::Align { first } => {
            if let Some(h) = (0..2).find(|h| rising(*h)) {
                align_touch(app, rt, h, first);
            }
        }
        Auth::WallWait { name, icon, redraw } => {
            // the first hand that presses owns the drawing, the other one is ignored until it ends
            if let Some(h) = rt.lock.accepted([rising(0), rising(1)]) {
                if let Some(p) = touch_point(app, rt, h) {
                    log::info!("room: wall drag started with hand {h}");
                    buzz(app, h, true);
                    beep(app, true);
                    rt.auth = Auth::WallDrag { name, icon, redraw, hand: h, points: vec![p], last_pressed: Instant::now() };
                } else {
                    rt.lock.release();
                }
            }
        }
        Auth::WallDrag { name, icon, redraw, hand, mut points, mut last_pressed } => {
            if now_pressed[hand] {
                last_pressed = Instant::now();
                let p = hand_pos(app, hand);
                // a guessed position (the stations lost the controller) draws nothing
                if rt.touch[hand].good(now_s) && points.last().is_none_or(|l| (l.x - p.x).hypot(l.z - p.z) >= POINT_STEP) {
                    points.push(p);
                }
                rt.auth = Auth::WallDrag { name, icon, redraw, hand, points, last_pressed };
            } else if last_pressed.elapsed() < RELEASE_HOLD {
                // the button flickered: wait a little before calling it released
                rt.auth = Auth::WallDrag { name, icon, redraw, hand, points, last_pressed };
            } else {
                if rt.touch[hand].good(now_s) {
                    points.push(hand_pos(app, hand));
                }
                let c = corners(&points, CORNER_TOL);
                log::info!("room: wall drag ended: {} points, {} corners", points.len(), c.len());
                rt.auth = Auth::Idle;
                buzz(app, hand, true);
                beep(app, false);
                let walls: Vec<(Affine3A, [f32; 3])> = c
                    .windows(2)
                    .filter_map(|w| wall_between(w[0], w[1], wall_h))
                    .filter(|(_, s)| s[0] >= MIN_SEGMENT)
                    .collect();
                if walls.is_empty() {
                    warn(app, "Кімната", "Стіна закоротка — спробуй ще раз.", 4.0);
                } else {
                    let total: f32 = walls.iter().map(|(_, s)| s[0]).sum();
                    let many = walls.len() > 1;
                    for (i, (pose, size)) in walls.into_iter().enumerate() {
                        // a redrawn wall keeps its entry for the first piece
                        let nm = if many { format!("{name} {}", i + 1) } else { name.clone() };
                        finish(app, RoomKind::Wall, nm, icon.clone(), if i == 0 { redraw } else { None }, pose, size, false, Anchor::Bottom);
                    }
                    toast(app, "Кімната", &format!("Стіну збережено: {total:.1} м"), 4.0);
                }
            }
        }
        Auth::BoxFirst { name, icon, redraw, anchor } => {
            if let Some(h) = rt.lock.accepted([rising(0), rising(1)]) {
                let touched = touch_point(app, rt, h);
                if let Some(p) = touched
                    && things::is_spot_icon(&icon)
                {
                    rt.lock.release();
                    if let Some((pose, size)) = things::spot(&icon, p) {
                        rt.auth = Auth::Idle;
                        buzz(app, h, true);
                        beep(app, false);
                        finish(app, RoomKind::Box, name, icon, redraw, pose, size, true, Anchor::Bottom);
                    } else {
                        buzz(app, h, false);
                        warn(app, "Кімната", if icon == "chair" { "Це не схоже на сидіння. Торкнись його згори." } else { "Зависоко. Торкнись речі на підлозі." }, 4.0);
                    }
                } else if let Some(first) = touched {
                    buzz(app, h, false);
                    beep(app, true);
                    rt.auth = Auth::BoxSecond { name, icon, redraw, anchor, first, hand: h };
                    let text = match &rt.auth {
                        Auth::BoxSecond { icon, .. } if icon == "door" => "Тепер другого верхнього кута (тією ж рукою).",
                        Auth::BoxSecond { icon, .. } if icon == "window" => "Тепер нижнього кута навскоси (тією ж рукою).",
                        _ => "Тепер протилежний кут (тією ж рукою): висота йде просто за рукою.",
                    };
                    toast(app, "Кімната: річ", text, 5.0);
                } else {
                    rt.lock.release();
                }
            }
        }
        Auth::Carry { id, hand, from, mut at, mut last_held } => {
            let Some(it) = room::snapshot().items.iter().find(|i| i.id == id).cloned() else {
                rt.auth = Auth::Idle;
                rt.prev_pressed = now_pressed;
                return;
            };
            if let Some(h) = hand {
                if now_pressed[h] {
                    last_held = Instant::now();
                    if rt.touch[h].good(now_s) {
                        at = hand_pos(app, h);
                    }
                    rt.auth = Auth::Carry { id, hand, from, at, last_held };
                } else if last_held.elapsed() >= RELEASE_HOLD {
                    room::set_geometry(id, things::carried(it.pose, from, at), it.size);
                    buzz(app, h, true);
                    beep(app, false);
                    rt.lock.release();
                    rt.auth = Auth::Carry { id, hand: None, from: Vec3A::ZERO, at: Vec3A::ZERO, last_held };
                }
            } else if let Some(h) = rt.lock.accepted([rising(0), rising(1)]) {
                if rt.touch[h].good(now_s) {
                    let p = hand_pos(app, h);
                    buzz(app, h, false);
                    beep(app, true);
                    rt.auth = Auth::Carry { id, hand: Some(h), from: p, at: p, last_held: Instant::now() };
                } else {
                    rt.lock.release();
                }
            }
        }
        Auth::BoxEdit { id, hand, face, mut at, mut last_held } => {
            let snap = room::snapshot();
            let Some(it) = snap.items.iter().find(|i| i.id == id && i.kind == RoomKind::Box).cloned() else {
                rt.auth = Auth::Idle;
                warn(app, "Кімната", "Коробку, яку змінювали, видалено.", 4.0);
                rt.prev_pressed = now_pressed;
                return;
            };
            match (hand, face) {
                (Some(h), Some(f)) => {
                    if now_grab[h] {
                        last_held = Instant::now();
                        if rt.touch[h].good(now_s) {
                            at = hand_pos(app, h);
                        }
                        rt.auth = Auth::BoxEdit { id, hand, face, at, last_held };
                    } else if last_held.elapsed() < RELEASE_HOLD {
                        // the grip flickered: wait a little before calling it released
                        rt.auth = Auth::BoxEdit { id, hand, face, at, last_held };
                    } else {
                        // released: the handle stays where the hand let it go; one undo step
                        let (pose, size) = drag_face(it.pose, it.size, f, at);
                        room::set_geometry(id, pose, size);
                        buzz(app, h, true);
                        beep(app, false);
                        rt.auth = Auth::BoxEdit { id, hand: None, face: None, at, last_held };
                    }
                }
                _ => {
                    // a fresh grip within reach of a handle takes it (one hand owns the editing)
                    let near = |app: &AppState, h: usize| -> Option<Handle> {
                        let p = hand_pos(app, h);
                        Handle::ALL
                            .into_iter()
                            .map(|hd| (hd, (handle_world(it.pose, it.size, hd) - p).length()))
                            .filter(|(_, d)| *d <= HANDLE_REACH)
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .map(|(hd, _)| hd)
                    };
                    let fresh = |h: usize| now_grab[h] && !rt.prev_grab[h] && near(app, h).is_some();
                    if let Some(h) = rt.lock.accepted([fresh(0), fresh(1)]) {
                        let f = near(app, h);
                        buzz(app, h, false);
                        beep(app, true);
                        rt.auth = Auth::BoxEdit { id, hand: Some(h), face: f, at: hand_pos(app, h), last_held: Instant::now() };
                    }
                }
            }
        }
        Auth::BoxSecond { name, icon, redraw, anchor, first, hand } => {
            // only the hand that set the first corner counts
            if rt.lock.accepted([rising(0), rising(1)]) == Some(hand) {
                let h = hand;
                if let Some(b) = touch_point(app, rt, h) {
                    let (w, d) = ((b.x - first.x).abs(), (b.z - first.z).abs());
                    // the same maths as the preview: no floor snap, no upper limit
                    let (pose_y, height) = box_vertical(anchor, first.y, b.y);
                    rt.auth = Auth::Idle;
                    buzz(app, h, true);
                    beep(app, false);
                    if things::is_opening_icon(&icon) {
                        match things::opening(&room::snapshot().items, icon == "door", first, b) {
                            Some((pose, size)) => finish(app, RoomKind::Wall, name, icon, redraw, pose, size, true, Anchor::Bottom),
                            None => warn(app, "Кімната", "Кути надто близько — спробуй ще раз.", 4.0),
                        }
                    } else if w < 0.1 || d < 0.1 {
                        warn(app, "Кімната", "Кути надто близько — спробуй ще раз.", 4.0);
                    } else {
                        let pose = Affine3A::from_translation(Vec3::new((first.x + b.x) * 0.5, pose_y, (first.z + b.z) * 0.5));
                        finish(app, RoomKind::Box, name, icon, redraw, pose, [w, height, d], true, anchor);
                    }
                }
            }
        }
    }
    rt.prev_pressed = now_pressed;
    rt.prev_click = now_click;
    rt.prev_grab = now_grab;

    // the mode flag and the hint line for the settings tab; the tool owns the buttons while it runs
    // every exit of a mode (stop, close, a finished drawing, the buttons, the idle timer) ends up here with
    // `auth == Idle`, so the capture flag and the owner of the drawing are always cleared
    if matches!(rt.auth, Auth::Idle) {
        rt.lock.release();
    }
    // the walls are fresh: this is where the base stations belong
    if was_walls && matches!(rt.auth, Auth::Idle) || !was_idle && matches!(rt.auth, Auth::Idle) && room::snapshot().stations.is_empty() {
        room::remember_stations();
        rt.told = Drift::Still;
    }
    let walls = matches!(rt.auth, Auth::Walls { .. } | Auth::Trace { .. });
    room::set_chain_mode(walls);
    room::set_chain_hint(&if walls { chain_hint(&rt.auth, &room::snapshot().chain) } else { String::new() });
    super::room_menu::tell(menu_step(&rt.auth));
    CAPTURE.store(!matches!(rt.auth, Auth::Idle), std::sync::atomic::Ordering::Relaxed);
    LAST_TICK_MS.store(START.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// One touch of «Повернути на місце»
fn align_touch(app: &mut AppState, rt: &mut Runtime, h: usize, first: Option<Vec3A>) {
    let Some(p) = touch_point(app, rt, h) else { return };
    let Some(a) = first else {
        rt.auth = Auth::Align { first: Some(p) };
        buzz(app, h, true);
        beep(app, true);
        toast(app, "Кімната: на місце", "Перший кут є. Тепер торкнись іншого, далекого кута стін.", 6.0);
        return;
    };
    match room_align::find(&room_align::wall_corners(&room::snapshot()), [[a.x, a.z], [p.x, p.z]]) {
        Ok(fix) => {
            let far = fix.transform_point3a(p).distance(p).max(fix.transform_point3a(a).distance(a));
            log::info!("room: put back by {far:.2} m");
            room::align(&fix);
            rt.told = Drift::Still;
            super::room_menu::finished();
            rt.auth = Auth::Idle;
            buzz(app, h, true);
            beep(app, false);
            toast(app, "Кімната на місці", &format!("Зсунуто на {:.0} см. Не так? «Скасувати повернення» в меню.", far * 100.0), 6.0);
        }
        Err(e) => {
            log::info!("room: not put back: {e:?}");
            buzz(app, h, false);
            let text = match e {
                AlignErr::TooClose => {
                    warn(app, "Кімната: на місце", "Ці кути надто близько. Торкнись дальшого кута.", 5.0);
                    return; // the first corner stays
                }
                AlignErr::NoMatch => "Таких двох кутів у намальованій кімнаті немає. Почни знову з першого кута.",
                AlignErr::Unclear => "Підходять різні кути. Спробуй два інші, найкраще навскоси.",
                AlignErr::NoCorners => "Спершу намалюй стіни.",
            };
            warn(app, "Кімната: на місце", text, 6.0);
            rt.auth = Auth::Align { first: None };
        }
    }
}

/// write the faces that are lit into the log once (tests)
static DUMP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tests with a pretend headset have no menu: the word in the file named by `WAYVR_ROOM_TEST` is the button
fn test_buttons(app: &mut AppState) {
    static FILE: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| std::env::var("WAYVR_ROOM_TEST").ok());
    let Some(path) = FILE.as_ref() else { return };
    let Ok(word) = std::fs::read_to_string(path) else { return };
    let _ = std::fs::remove_file(path);
    log::info!("room: test button {word}");
    room::set_action(match word.trim() {
        "walls" => room::RoomAction::ChainStart,
        "stop" => room::RoomAction::ChainStop,
        "align" => room::RoomAction::Align,
        "copy" => room::RoomAction::RestoreCopy,
        "box" => room::RoomAction::AddBox { name: "Шафа".into(), icon: "wardrobe".into() },
        "menu" => {
            super::room_menu::call();
            return;
        }
        w if w.starts_with("menu ") => {
            super::room_menu::command(&w[5..]);
            return;
        }
        "dump" => {
            DUMP.store(true, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        "recenter" => {
            app.tasks.enqueue(crate::backend::task::TaskType::Playspace(crate::backend::task::PlayspaceTask::Recenter));
            return;
        }
        _ => return,
    });
}

/// The menu is always at hand: the button of the watch (or a tap of the trackpad) brings it before the eyes, and
/// while something is being drawn it comes along by itself when it was left behind
fn keep_menu(mgr: &mut OverlayWindowManager<impl Default>, app: &mut AppState, rt: &mut Runtime) {
    use crate::backend::task::{OverlayTask, TaskType, ToggleMode};
    use super::room_menu as menu;
    let drawing = !matches!(rt.auth, Auth::Idle);
    let head = app.input_state.hmd;
    let toggle = |app: &mut AppState, mode| {
        app.tasks.enqueue(TaskType::Overlay(OverlayTask::ToggleOverlay(crate::windowing::OverlaySelector::Name(menu::ROOM_MENU_NAME.into()), mode)));
    };
    let place = mgr.lookup(menu::ROOM_MENU_NAME).and_then(|id| mgr.mut_by_id(id)).and_then(|o| o.config.active_state.as_ref()).map(|s| s.transform.translation - head.translation);
    // near and somewhere before her: a turn of the eyes finds it
    let at_hand = place.is_some_and(|to| to.length() < 1.3 && (-head.matrix3.z_axis).angle_between(to) < 0.85);
    let busy = (0..2).any(|h| app.input_state.pointers[h].is_hovering() || app.input_state.pointers[h].is_grabbing() || pressed(app, h));

    let called = menu::take_call();
    if called && at_hand && !drawing {
        toggle(app, ToggleMode::EnsureOff);
        rt.menu_bring = false;
        return;
    }
    // a drawing has just ended: the menu has to say how, and what now
    let ended = rt.was_drawing && !drawing;
    rt.was_drawing = drawing;
    if !drawing || at_hand {
        rt.menu_lost = None;
    } else if !busy && rt.menu_lost.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(1200) {
        rt.menu_lost = None;
        rt.menu_bring = true;
    }
    if called || ended && !at_hand {
        rt.menu_bring = true;
    }
    if !rt.menu_bring {
        return;
    }
    let Some(o) = mgr.lookup(menu::ROOM_MENU_NAME).and_then(|id| mgr.mut_by_id(id)) else { return };
    let Some(st) = o.config.active_state.as_mut() else {
        toggle(app, ToggleMode::EnsureOn); // (placed when it is there)
        return;
    };
    rt.menu_bring = false;
    st.transform = menu::before(&head, drawing);
    st.positioning = Positioning::Floating;
    o.config.dirty = true;
    log::info!("room: the menu was brought (drawing {drawing}, called {called})");
}

/// The quiet mode («Я сплю», «Я за столом») of this frame. It ends by itself when she gets up or draws
fn rest_step(app: &mut AppState, rt: &mut Runtime, items: &[RoomItem], head: Vec3A) -> Option<Rest> {
    let r = things::rest()?;
    let away = r.away(items, head).is_none_or(|d| d > things::REST_END);
    if !away {
        rt.rest_away = None;
    }
    let long = away && rt.rest_away.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(1500);
    if long || !matches!(rt.auth, Auth::Idle) {
        rt.rest_away = None;
        things::set_rest(None);
        super::room_menu::refresh();
        log::info!("room: quiet mode ended");
        if long {
            shout(app, "Кімната", "Ти встала: стіни й меблі знову світяться.", 4.0);
        }
        return None;
    }
    Some(r)
}

/// how near (m, along the floor) a small thing is felt in the hands, and how far she has to go to be told again
const SMALL_NEAR: f32 = 0.4;
const SMALL_AGAIN: f32 = 0.7;

/// Something small lies near the feet: three strong buzzes in both hands, once for every time she comes near
fn warn_small(app: &mut AppState, rt: &mut Runtime, snap: &RoomData, walkers: &[Vec3A]) {
    for i in snap.items.iter().filter(|i| things::is_small(i) && item_enabled(i, &snap.folders)) {
        let d = things::floor_distance(i, walkers);
        if d > SMALL_AGAIN {
            rt.small.remove(&i.id);
        } else if d < SMALL_NEAR || rt.small.contains_key(&i.id) {
            let (n, last) = rt.small.entry(i.id).or_insert_with(|| {
                log::info!("room: a small thing is near ({})", i.id);
                (0, Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now))
            });
            if *n < 3 && last.elapsed() > Duration::from_millis(350) {
                (*n, *last) = (*n + 1, Instant::now());
                for h in 0..2 {
                    if app.input_state.pointers[h].tracked {
                        buzz(app, h, true);
                    }
                }
            }
        }
    }
}

/// Has the whole room drifted since it was drawn? Said once for every new state
fn watch_stations(app: &mut AppState, rt: &mut Runtime) {
    if Instant::now() < rt.stations_at {
        return;
    }
    rt.stations_at = Instant::now() + STATIONS_EVERY;
    let now = room::check_stations();
    if std::mem::discriminant(&now) == std::mem::discriminant(&rt.told) || now == Drift::Unknown {
        return;
    }
    log::info!("room: base stations: {now:?}");
    match &now {
        Drift::Room(m) => shout(app, "Кімната з'їхала", &format!("Приблизно на {:.0} см: зрушилась базова станція. Меню «Кімната» → «На місце».", m * 100.0), 10.0),
        Drift::OneStation(name, m) => shout(app, "Станцію зрушено", &format!("LHB-{name}: на {:.0} см. Кімната лишилась на місці.", m * 100.0), 6.0),
        Drift::Still | Drift::Unknown => {}
    }
    rt.told = now;
}

/// Leave the drawing mode (buttons of the controller, the idle timer, lost tracking). A chain that is not
/// closed stays as it is: the walls already put down are kept, only the mode ends.
fn leave_mode(app: &mut AppState, rt: &mut Runtime, why: Why) {
    log::info!("room: drawing mode left ({why:?})");
    trace_keep(app, rt);
    let c = room::snapshot().chain;
    if matches!(rt.auth, Auth::Walls { .. } | Auth::Trace { .. }) && !c.closed && !c.verts.is_empty() {
        super::room_menu::paused();
    }
    rt.auth = Auth::Idle;
    rt.lock.release();
    for h in 0..2 {
        buzz(app, h, true);
    }
    beep(app, false);
    let text = match why {
        Why::Button | Why::BothGrips => "Режим розмітки вимкнено.",
        Why::Idle => "Режим розмітки вимкнено: довго не було жодної дії.",
        Why::TrackingLost => "Режим розмітки вимкнено: контролери втратили трекінг.",
    };
    if matches!(why, Why::Button | Why::BothGrips) {
        toast(app, "Кімната", text, 5.0);
    } else {
        warn(app, "Кімната", text, 5.0);
    }
}

/// A short tap of the exit button: take the last step back
fn undo_step(app: &mut AppState, rt: &mut Runtime) {
    match &mut rt.auth {
        Auth::Walls { drag, height_mode, .. } => {
            if drag.take().is_some() || std::mem::take(height_mode) {
                // a corner that is being carried / the ceiling touch is cancelled first
                beep(app, false);
                toast(app, "Стіни по кутах", "Скасовано.", 3.0);
            } else if room::chain_undo() {
                beep(app, false);
                toast(app, "Стіни по кутах", "Останній кут скасовано.", 3.0);
            } else {
                warn(app, "Стіни по кутах", &format!("Нічого скасовувати. {EXIT_HINT}"), 4.0);
            }
        }
        Auth::Trace { hand, line, .. } => {
            let drawing = hand.take().is_some();
            *line = Trace::default();
            if drawing {
                rt.lock.release();
            }
            if drawing || room::chain_undo() {
                beep(app, false);
                toast(app, "Обвести", "Останню лінію скасовано.", 3.0);
            } else {
                warn(app, "Обвести", "Нічого скасовувати.", 4.0);
            }
        }
        Auth::WallDrag { name, icon, redraw, .. } => {
            rt.auth = Auth::WallWait { name: name.clone(), icon: icon.clone(), redraw: *redraw };
            rt.lock.release();
            beep(app, false);
            toast(app, "Кімната: стіна", "Скасовано. Почни стіну знову.", 4.0);
        }
        Auth::BoxEdit { hand, face, .. } => {
            if hand.take().is_some() || face.take().is_some() {
                // a handle that is held is let go without applying
                rt.lock.release();
                beep(app, false);
                toast(app, "Кімната: зміна", "Скасовано.", 3.0);
            } else if room::geometry_undo() {
                beep(app, false);
                toast(app, "Кімната: зміна", "Останню зміну скасовано.", 3.0);
            } else {
                warn(app, "Кімната: зміна", &format!("Нічого скасовувати. {EXIT_HINT}"), 4.0);
            }
        }
        Auth::Carry { hand, .. } => {
            if hand.take().is_some() {
                rt.lock.release();
                beep(app, false);
            } else if room::geometry_undo() {
                beep(app, false);
                toast(app, "Кімната: перенести", "Повернуто назад.", 3.0);
            } else {
                warn(app, "Кімната: перенести", "Нічого скасовувати.", 4.0);
            }
        }
        Auth::BoxSecond { name, icon, redraw, anchor, .. } => {
            rt.auth = Auth::BoxFirst { name: name.clone(), icon: icon.clone(), redraw: *redraw, anchor: *anchor };
            rt.lock.release();
            beep(app, false);
            toast(app, "Кімната: річ", "Скасовано. Торкнись першого кута знову.", 4.0);
        }
        Auth::Align { first } => {
            let had = first.take().is_some();
            beep(app, false);
            toast(app, "Кімната: на місце", if had { "Перший кут скасовано. Торкнись його знову." } else { EXIT_HINT }, 4.0);
        }
        Auth::WallWait { .. } | Auth::BoxFirst { .. } | Auth::Idle => {
            warn(app, "Кімната", &format!("Нічого скасовувати. {EXIT_HINT}"), 4.0);
        }
    }
}

/// what the simple menu shows for this moment
fn menu_step(auth: &Auth) -> Step {
    use super::room_menu::Hold;
    match auth {
        Auth::Idle => Step::Idle,
        Auth::Walls { height_mode: true, .. } => Step::Height,
        Auth::Walls { .. } => Step::Walls(room::snapshot().chain.verts.len()),
        Auth::Trace { hand, line, .. } => Step::Trace(
            room::snapshot().chain.verts.len(),
            match hand {
                None => Hold::No,
                Some(_) if line.is_seen() => Hold::Yes,
                Some(_) => Hold::Blind,
            },
        ),
        Auth::WallWait { .. } | Auth::WallDrag { .. } => Step::Line,
        Auth::BoxFirst { name, icon, .. } if things::is_opening_icon(icon) => Step::Opening(name.clone(), icon == "door", 0),
        Auth::BoxSecond { name, icon, .. } if things::is_opening_icon(icon) => Step::Opening(name.clone(), icon == "door", 1),
        Auth::BoxFirst { name, icon, .. } if things::is_spot_icon(icon) => Step::Spot(name.clone(), icon == "chair"),
        Auth::BoxFirst { name, .. } => Step::Box(name.clone(), 0),
        Auth::BoxSecond { name, .. } => Step::Box(name.clone(), 1),
        Auth::Carry { id, .. } => Step::Carry(room::snapshot().items.iter().find(|i| i.id == *id).map(|i| i.name.clone()).unwrap_or_default()),
        Auth::BoxEdit { id, .. } => Step::Handles(room::snapshot().items.iter().find(|i| i.id == *id).map(|i| i.name.clone()).unwrap_or_default()),
        Auth::Align { first } => Step::Align(u8::from(first.is_some())),
    }
}

fn chain_hint(auth: &Auth, chain: &room_chain::Chain) -> String {
    let Auth::Walls { height_mode, drag, .. } = auth else { return "Тримай тригер і йди вздовж стін".into() };
    if *height_mode {
        "Торкнись стелі і натисни тригер".into()
    } else if drag.is_some() {
        "Віднеси кут і відпусти тримач".into()
    } else if chain.closed {
        "Кімнату замкнено. «Висота» — задати висоту, «Стоп» — вийти".into()
    } else if chain.verts.is_empty() {
        "Торкнись кута і натисни тригер".into()
    } else if chain.verts.len() >= 3 {
        "Торкнись наступного кута. Щоб замкнути — торкнись першого кута або натисни «Замкнути»".into()
    } else {
        "Торкнись наступного кута і натисни тригер".into()
    }
}

fn reject_text(r: Reject) -> &'static str {
    match r {
        Reject::TooClose => "Стіна закоротка (менше 15 см) — торкнись далі.",
        Reject::Crosses => "Ця стіна перетнула б іншу. Торкнись правильного кута.",
        Reject::CannotClose => "Замкнути не вийшло: потрібні щонайменше 3 кути, і остання стіна не коротша за 15 см.",
        Reject::AlreadyClosed => "Кімната вже замкнена.",
    }
}

/// Buttons of the settings tab for the wall-by-corners mode
fn chain_action(app: &mut AppState, rt: &mut Runtime, a: room::RoomAction) {
    use room::RoomAction as A;
    let walls_on = |rt: &Runtime| matches!(rt.auth, Auth::Walls { .. } | Auth::Trace { .. });
    let fresh = || Auth::Walls { height_mode: false, drag: None, last_add: None, last_grab: Instant::now() };
    match a {
        A::Align => {
            if room_align::wall_corners(&room::snapshot()).len() < 2 {
                warn(app, "Кімната: на місце", "Спершу намалюй стіни.", 4.0);
            } else {
                room::make_copy();
                rt.auth = Auth::Align { first: None };
                toast(app, "Кімната: на місце", &format!("Торкнись контролером справжнього кута стін і натисни тригер. Потім другого, далекого. {EXIT_HINT}"), 9.0);
            }
        }
        A::StepBack => {
            if !matches!(rt.auth, Auth::Idle) {
                undo_step(app, rt);
            }
        }
        A::Leave => {
            if !matches!(rt.auth, Auth::Idle) {
                leave_mode(app, rt, Why::Button);
            }
        }
        A::AlignUndo => {
            let ok = room::align_undo();
            toast(app, "Кімната: на місце", if ok { "Повернення скасовано." } else { "Нічого скасовувати." }, 3.0);
        }
        A::RestoreCopy => {
            rt.auth = Auth::Idle;
            let ok = room::restore_copy();
            warn(app, "Кімната", if ok { "Повернуто попередню копію. Натисни ще раз — і буде як щойно." } else { "Копій ще немає." }, 5.0);
        }
        A::ChainStart => {
            room::make_copy();
            if room::snapshot().chain.closed {
                room::chain_new(); // the old closed room stays as ordinary walls
            }
            rt.auth = fresh();
            log::info!("room: walls by corners started");
            toast(app, "Стіни по кутах", &format!("Торкнись кута і натисни тригер. Тримач біля кута — перенести його. {EXIT_HINT}"), 9.0);
        }
        A::TraceStart => {
            room::make_copy();
            if room::snapshot().chain.closed {
                room::chain_new();
            }
            rt.auth = Auth::Trace { hand: None, line: Trace::default(), held: Instant::now() };
            log::info!("room: walls by a line started");
            toast(app, "Обвести", &format!("Приклади контролер до стіни. Тримай тригер і йди вздовж стін по колу. {EXIT_HINT}"), 9.0);
        }
        A::ChainStop => {
            if walls_on(rt) {
                trace_keep(app, rt);
                rt.auth = Auth::Idle;
                toast(app, "Стіни по кутах", "Готово.", 3.0);
            }
        }
        A::ChainClose => {
            trace_keep(app, rt);
            match room::chain_close() {
            Ok(()) => {
                let total = room::snapshot().chain.total_length();
                beep(app, false);
                if walls_on(rt) {
                    super::room_menu::finished();
                    rt.auth = Auth::Idle;
                } else {
                    super::room_menu::closed();
                }
                toast(app, "Стіни по кутах", &format!("Кімнату замкнено: {total:.1} м стін"), 4.0);
            }
            Err(r) => warn(app, "Стіни по кутах", reject_text(r), 5.0),
            }
        }
        A::ChainUndo => {
            if room::chain_undo() {
                beep(app, false);
            } else {
                warn(app, "Стіни по кутах", "Нічого скасовувати.", 3.0);
            }
        }
        A::ChainRedo => {
            if room::chain_redo() {
                beep(app, true);
            } else {
                warn(app, "Стіни по кутах", "Нічого повторювати.", 3.0);
            }
        }
        A::ChainHeight => {
            if room::snapshot().chain.verts.len() < 2 {
                warn(app, "Стіни по кутах", "Спершу постав хоча б два кути.", 4.0);
            } else {
                rt.auth = Auth::Walls { height_mode: true, drag: None, last_add: None, last_grab: Instant::now() };
                toast(app, "Стіни по кутах", "Торкнись стелі (верху стіни) і натисни тригер.", 6.0);
            }
        }
        _ => {}
    }
}

/// The line that is being drawn goes into the room. True: the room is closed
fn trace_keep(app: &mut AppState, rt: &mut Runtime) -> bool {
    let Auth::Trace { hand, line, .. } = &mut rt.auth else { return false };
    let Some(h) = hand.take() else { return false };
    let mut line = std::mem::take(line);
    line.finish();
    rt.lock.release();
    let before = room::snapshot().chain.verts;
    let c = line.corners(&before);
    log::info!("room: a line of {:.1} m, {} corners, unseen {:.1} m", line.length(), c.len(), line.blind());
    if line.length() < MIN_SEGMENT || c.len() < 2 {
        buzz(app, h, false);
        warn(app, "Обвести", "Тримай тригер і йди вздовж стіни.", 4.0);
        return false;
    }
    let done = room::chain_traced(c);
    buzz(app, h, true);
    beep(app, false);
    if line.blind() > 0.5 {
        warn(app, "Обвести", &format!("{:.1} м стіни станції не бачили. Я домалювала сама: глянь, чи рівно.", line.blind()), 6.0);
    }
    done
}

/// One frame of «Обвести»
fn trace_step(app: &mut AppState, rt: &mut Runtime, rising: [bool; 2]) {
    let now = START.elapsed().as_secs_f64();
    let Auth::Trace { hand, line, held } = &mut rt.auth else { return };
    let Some(h) = *hand else {
        if let Some(h) = rt.lock.accepted(rising) {
            (*hand, *line, *held) = (Some(h), Trace::default(), Instant::now());
            rt.blind_told = None;
            log::info!("room: the line begins, hand {h}");
            buzz(app, h, true);
            beep(app, true);
        }
        return;
    };
    let p = &app.input_state.pointers[h];
    // (a controller nobody sees may also lose its buttons for a moment: that does not end the line)
    if !p.tracked || p.now.click {
        *held = Instant::now();
    }
    let good = p.tracked && rt.touch[h].good(now);
    let was_seen = line.is_seen();
    let at = hand_pos(app, h);
    line.push(now, good.then_some([at.x, at.z]));
    let started = line.length() > 0.0;
    let over = held.elapsed() >= RELEASE_HOLD;
    if over || line.came_back(&room::snapshot().chain.verts) {
        if trace_keep(app, rt) {
            let total = room::snapshot().chain.total_length();
            toast(app, "Обвести", &format!("Кімнату замкнено: {total:.1} м стін"), 5.0);
            super::room_menu::finished();
            rt.auth = Auth::Idle;
        }
        return;
    }
    if good {
        if !was_seen && started {
            buzz(app, h, true); // seen again
        }
        rt.blind_told = None;
    } else if started {
        if rt.blind_told.is_none() {
            log::info!("room: the line goes on unseen");
            warn(app, "Обвести", "Станції не бачать контролер. Йди далі, я з'єдную стіну.", 4.0);
        }
        if rt.blind_told.is_none_or(|t| t.elapsed() > Duration::from_millis(600)) {
            rt.blind_told = Some(Instant::now());
            buzz(app, h, false);
        }
    }
}

/// One frame of the wall-by-corners mode
fn walls_step(app: &mut AppState, rt: &mut Runtime, now_click: [bool; 2], now_grab: [bool; 2]) {
    let Auth::Walls { mut height_mode, mut drag, mut last_add, mut last_grab } = rt.auth.clone() else { return };
    let menu = [on_menu(app, 0), on_menu(app, 1)];
    let click_rising = |h: usize| now_click[h] && !rt.prev_click[h] && !menu[h];
    let grab_rising = |h: usize| now_grab[h] && !rt.prev_grab[h];
    let snap = room::snapshot();
    let mut finished = false;

    if let Some((h, idx, _)) = drag {
        if now_grab[h] {
            last_grab = Instant::now();
            // while the stations do not see the hand the corner waits at the last good place
            if rt.touch[h].good(START.elapsed().as_secs_f64()) {
                drag = Some((h, idx, hand_pos(app, h)));
            }
        } else if last_grab.elapsed() >= RELEASE_HOLD {
            // the grip is released (a flicker shorter than the hold does not count): put the corner down
            let (_, _, p) = drag.take().unwrap();
            if room::chain_move_vertex(idx, p.x, p.z) {
                buzz(app, h, true);
                beep(app, false);
            } else {
                buzz(app, h, false);
                warn(app, "Стіни по кутах", "Тут кут не стане: стіна вийшла б закороткою.", 4.0);
            }
        }
    } else {
        for h in 0..2 {
            if app.input_state.pointers[h].tracked && grab_rising(h) {
                let p = hand_pos(app, h);
                if let Some(i) = snap.chain.nearest_vertex([p.x, p.z], room_chain::PICK_DIST) {
                    drag = Some((h, i, p));
                    last_grab = Instant::now();
                    buzz(app, h, false);
                    beep(app, true);
                    break;
                }
            }
        }
    }

    if drag.is_none() {
        for h in 0..2 {
            if !app.input_state.pointers[h].tracked || !click_rising(h) {
                continue;
            }
            // debounce: the trigger may flicker, so a second touch right after the first is ignored
            if last_add.is_some_and(|t| t.elapsed() < MIN_TOUCH_INTERVAL) {
                continue;
            }
            let Some(p) = touch_point(app, rt, h) else { break };
            last_add = Some(Instant::now());
            if height_mode {
                room::chain_set_height(p.y);
                let set = room::snapshot().chain.height.unwrap_or(p.y);
                height_mode = false;
                // the room is complete: nothing more to draw
                if room::snapshot().chain.closed {
                    super::room_menu::finished();
                    finished = true;
                }
                buzz(app, h, true);
                beep(app, false);
                toast(app, "Стіни по кутах", &format!("Висоту стін задано: {set:.2} м"), 4.0);
            } else {
                match room::chain_add_point(p.x, p.z) {
                    AddResult::Added => {
                        buzz(app, h, true);
                        beep(app, true);
                        let c = room::snapshot().chain;
                        if c.wall_count() > 0
                            && let Some((a, b)) = c.wall_ends(c.wall_count() - 1)
                        {
                            let len = (a[0] - b[0]).hypot(a[1] - b[1]);
                            toast(app, "Кімната", &format!("Стіну збережено: {len:.1} м"), 3.0);
                        }
                    }
                    AddResult::Closed => {
                        buzz(app, h, true);
                        beep(app, false);
                        let total = room::snapshot().chain.total_length();
                        toast(app, "Кімната", &format!("Кімнату замкнено: {total:.1} м стін. «Висота» — задати висоту."), 6.0);
                        super::room_menu::finished();
                        finished = true;
                    }
                    AddResult::Rejected(r) => {
                        buzz(app, h, false);
                        warn(app, "Стіни по кутах", reject_text(r), 3.0);
                    }
                }
            }
            break;
        }
    }

    rt.auth = if finished { Auth::Idle } else { Auth::Walls { height_mode, drag, last_add, last_grab } };
}

#[allow(clippy::too_many_arguments)]
fn finish(app: &mut AppState, kind: RoomKind, name: String, icon: String, redraw: Option<u32>, pose: Affine3A, size: [f32; 3], say: bool, anchor: Anchor) {
    let anchor = if anchor == Anchor::Floor { Anchor::Bottom } else { anchor };
    super::room_menu::finished();
    match redraw {
        Some(id) => room::edit(|d| {
            if let Some(it) = d.items.iter_mut().find(|i| i.id == id) {
                it.pose = pose;
                it.size = size;
                it.anchor = anchor;
            }
        }),
        None => {
            let legroom = icon == "desk";
            let id = room::add_item(kind, name, icon, pose, size);
            room::edit(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(|i| (i.anchor, i.legroom) = (anchor, legroom)));
        }
    }
    if say {
        toast(app, "Кімната", "Річ збережено.", 3.0);
    }
}

/// Overlay name of a face. Stable and unique: the old overlay of the same key is really removed
/// (`remove_now`) before a new one is made, so the manager never has to deduplicate.
fn face_name(key: Key) -> String {
    if key.0 >= GHOST_BASE {
        format!("room-ghost-{}", key.0 - GHOST_BASE)
    } else {
        format!("room-{}-{}", key.0, key.1)
    }
}

fn spawn_face(mgr: &mut OverlayWindowManager<impl Default>, app: &mut AppState, key: Key, grid: &FaceGrid, style: &Style) -> Option<FaceRt> {
    let backend = FaceBackend::new(app, key, grid, style)
        .inspect_err(|e| log::warn!("room face: {e:?}"))
        .ok()?;
    let cfg = OverlayWindowConfig {
        name: face_name(key).into(),
        category: OverlayCategory::Internal,
        global: true,
        default_state: OverlayWindowState {
            interactable: false,
            grabbable: false,
            positioning: Positioning::Static,
            transform: Affine3A::from_scale(Vec3::splat(grid.scale)),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    };
    let id = mgr.add(OverlayWindowData::from_config(cfg), app);
    Some(FaceRt { id, cols: grid.cols, rows: grid.rows, aspect: grid.aspect, visible: false, last_flip: false, geom_version: (0, 0), placed: Affine3A::IDENTITY })
}

/// really remove the overlay of a face (its swapchain is freed by the backend a few frames later)
fn remove_face(mgr: &mut OverlayWindowManager<impl Default>, app: &mut AppState, rt: &mut Runtime, key: Key) {
    if let Some(r) = rt.faces.remove(&key) {
        mgr.remove_now(r.id, app);
    }
    if let Some(m) = alphas().as_mut() {
        m.remove(&key);
    }
    if let Some(m) = styles().as_mut() {
        m.remove(&key);
    }
}

/// a quad of a preview thing (one overlay of the pool each)
struct GhostFace {
    world: Affine3A,
    w: f32,
    h: f32,
}

/// The faces of the preview things. A small marker (a flat box) is only its top face: 5 overlays for a
/// dot would be a waste.
fn ghost_faces(items: &[RoomItem]) -> Vec<GhostFace> {
    let mut out = Vec::new();
    for it in items {
        let flat = it.kind == RoomKind::Box && it.size[1] < 0.1;
        for (fi, f) in it.faces().iter().enumerate() {
            if flat && fi != 4 {
                continue;
            }
            out.push(GhostFace { world: it.pose * f.local, w: f.width, h: f.height });
        }
    }
    out
}

struct Entry {
    key: Key,
    item: usize,
    f: Face,
    preview: bool,
    grid: FaceGrid,
    want: bool,
    style: Style,
}

/// Called every frame by both backends
pub fn update<T: Default>(mgr: &mut OverlayWindowManager<T>, app: &mut AppState) {
    let mut guard = RT.lock().unwrap();
    let rt = guard.get_or_insert_with(|| {
        clean_stale_xml();
        Runtime {
            faces: HashMap::new(),
            plan: Planner::default(),
            frame: 0,
            denied_logged: 0,
            auth: Auth::Idle,
            seen_version: 0,
            haptic_at: [None, None],
            prev_pressed: [false, false],
            prev_click: [false, false],
            prev_grab: [false, false],
            lock: HandLock::default(),
            guard: ExitGuard::new(0.0),
            touch: [TouchFilter::new(), TouchFilter::new()],
            stations_at: Instant::now() + STATIONS_EVERY,
            told: Drift::Still,
            rest_away: None,
            small: HashMap::new(),
            menu_lost: None,
            menu_bring: false,
            was_drawing: false,
            blind_told: None,
        }
    });

    // is the simple menu before the eyes and near enough to be read?
    let head = app.input_state.hmd;
    let seen = mgr
        .lookup(super::room_menu::ROOM_MENU_NAME)
        .and_then(|id| mgr.mut_by_id(id))
        .and_then(|o| o.config.active_state.as_ref())
        .is_some_and(|s| {
            let to = s.transform.translation - head.translation;
            to.length() < 2.5 && (-head.matrix3.z_axis).angle_between(to) < 0.6
        });
    super::room_menu::set_in_view(seen);
    super::room_menu::set_head(head.translation);

    test_buttons(app);
    authoring(app, rt);
    keep_menu(mgr, app, rt);
    watch_stations(app, rt);
    rt.frame += 1;
    let frame = rt.frame;

    let snap = room::snapshot();
    let ver = (room::version(), room_frame::view_version());
    // the room is kept in its own frame: whatever comes from the headset is brought there, and only the
    // placement of an overlay goes back into the play space
    let view = room_frame::view();
    let to_room = view.inverse();
    let hmd = to_room.transform_point3a(app.input_state.hmd.translation);
    let mut all_items = snap.items.clone();
    let quiet = rest_step(app, rt, &snap.items, hmd);
    let hush = |it: &RoomItem| quiet.is_some_and(|r| r.quiet(it)) || things::sat_on(it, hmd);
    let reach = |it: &RoomItem| quiet.map_or(it.distance, |r| r.reach(it.distance));
    let holes: Vec<(Affine3A, [f32; 3])> = snap.items.iter().filter(|i| things::is_opening(i) && item_enabled(i, &snap.folders)).map(|i| (i.pose.inverse(), i.size)).collect();

    // live preview: every face goes to a slot of a small fixed pool, a slot that already holds the same
    // texture is kept, so nothing is created while the hand moves
    let gf = ghost_faces(&ghosts(app, &rt.auth, &snap, rt.lock.preview_hand([app.input_state.pointers[0].tracked, app.input_state.pointers[1].tracked])));
    let gshapes: Vec<Shape> = gf.iter().map(|g| shape_of(&grid_for(true, g.w, g.h, &Style::default()), &Style::default())).collect();
    let slots: Vec<Option<Shape>> = (0..GHOST_POOL).map(|i| rt.plan.shape(&(GHOST_BASE + i as u32, 0))).collect();
    let mut slot_used = [false; GHOST_POOL];
    for (g, a) in gf.iter().zip(assign_slots(&slots, &gshapes)) {
        if let Some(s) = a {
            slot_used[s] = true;
            let pose = g.world * Affine3A::from_translation(Vec3::new(-g.w * 0.5, -g.h * 0.5, 0.0));
            all_items.push(ghost(s as u32, RoomKind::Wall, pose, [g.w, g.h, 0.0]));
        }
    }

    // points that light the grid: headset, hands, trackers
    let mut pts: Vec<Vec3A> = vec![hmd];
    for p in &app.input_state.pointers {
        if p.tracked {
            pts.push(to_room.transform_point3a(p.raw_pose.translation));
        }
    }
    let feet: Vec<Vec3A> = room::tracker_points().into_iter().map(|p| to_room.transform_point3a(p)).collect();
    pts.extend(&feet);
    // a small thing on the floor is measured along the floor: the eyes are always far above it
    let walkers: Vec<Vec3A> = std::iter::once(hmd).chain(feet).collect();
    if snap.show_all && snap.haptics && quiet != Some(Rest::Sleep) && matches!(rt.auth, Auth::Idle) {
        warn_small(app, rt, &snap, &walkers);
    }

    // 1. what is wanted this frame
    let mut entries: Vec<Entry> = Vec::new();
    for (ii, it) in all_items.iter().enumerate() {
        let preview = it.id >= GHOST_BASE;
        let inv = it.pose.inverse();
        let local_pts: Vec<Vec3A> = pts.iter().map(|p| inv.transform_point3a(*p)).collect();
        let visible_item = preview || (item_enabled(it, &snap.folders) && snap.show_all && !hush(it));
        let mut style = effective_style(it, &snap.folders);
        style.color = style.color.or(things::own_color(it));
        for (fi, f) in it.faces().into_iter().enumerate() {
            let mut dmin = local_pts.iter().map(|p| f.distance(*p)).fold(f32::INFINITY, f32::min);
            if things::is_small(it) {
                dmin = dmin.min(things::floor_distance(it, &walkers));
            }
            let want = visible_item && (preview || dmin < reach(it) + MARGIN);
            entries.push(Entry { key: (it.id, fi), item: ii, f, preview, grid: grid_for(preview, f.width, f.height, &style), want, style });
        }
    }
    let mut wants: Vec<Want> = entries.iter().map(|e| Want { key: e.key, shape: shape_of(&e.grid, &e.style), wanted: e.want }).collect();
    // pool slots that are not used now stay (hidden) so they can be reused: they are not "gone"
    for (i, used) in slot_used.iter().enumerate() {
        let key = (GHOST_BASE + i as u32, 0);
        if !used && let Some(shape) = rt.plan.shape(&key) {
            wants.push(Want { key, shape, wanted: false });
        }
    }

    // 2. create / rebuild / remove
    for act in rt.plan.plan(frame, &wants, MAX_ROOM_OVERLAYS) {
        match act {
            Act::Remove(k) => remove_face(mgr, app, rt, k),
            Act::Create(k) | Act::Rebuild(k) => {
                remove_face(mgr, app, rt, k);
                let Some(e) = entries.iter().find(|e| e.key == k) else { continue };
                match spawn_face(mgr, app, k, &e.grid, &e.style) {
                    Some(r) => {
                        rt.faces.insert(k, r);
                    }
                    None => rt.plan.failed(k, frame),
                }
            }
        }
    }
    if rt.plan.denied > rt.denied_logged {
        log::warn!(
            "room: too many overlays ({} of {}), {} faces were not created",
            rt.plan.len(),
            MAX_ROOM_OVERLAYS,
            rt.plan.denied - rt.denied_logged
        );
        rt.denied_logged = rt.plan.denied;
    }

    // 3. show / hide / place / light the faces that have an overlay
    let dump = DUMP.swap(false, std::sync::atomic::Ordering::Relaxed);
    if dump {
        log::info!("room: dump: hmd {hmd:.2?}, {} faces built, wanted {:?}, view {view:.2?}", rt.faces.len(), entries.iter().filter(|e| e.want).map(|e| e.key).collect::<Vec<_>>());
    }
    for e in &entries {
        let key = e.key;
        let it = &all_items[e.item];
        let f = &e.f;
        let (preview, want) = (e.preview, e.want);
        let Some(r) = rt.faces.get_mut(&key) else { continue };
        let (cols, rows) = (r.cols, r.rows);
        let thr = reach(it);
        let holed = it.kind == RoomKind::Wall && !preview && !things::is_opening(it);
        let hmd_local = it.pose.inverse().transform_point3a(hmd);

        // which side faces the viewer (walls are seen from both)
        let flip = it.kind == RoomKind::Wall && f.local.inverse().transform_point3a(hmd_local).z < 0.0;

        let Some(o) = mgr.mut_by_id(r.id) else { continue };
        if want && !o.config.is_active() {
            o.config.activate(app, false);
            r.geom_version = (0, 0);
        } else if !want && o.config.is_active() {
            o.config.deactivate();
        }
        r.visible = want;
        if !want {
            if let Some(m) = alphas().as_mut() {
                m.remove(&key);
            }
            continue;
        }

        // placement
        if preview {
            r.geom_version = (0, 0); // the preview moves every frame
        }
        let moved = o.config.active_state.as_ref().is_some_and(|st| st.transform != r.placed);
        if moved && r.geom_version == ver {
            log::info!("room: face {key:?} was moved by the window manager, put back");
        }
        if moved || r.geom_version != ver || r.last_flip != flip {
            let mut local = f.local;
            if flip {
                local *= Affine3A::from_rotation_y(std::f32::consts::PI);
            }
            // the overlay scale is the longer side of the quad, not its width
            let scale = room::placement_scale(r.aspect, f.width, f.height);
            let world = view * it.pose * local * Affine3A::from_scale(Vec3::splat(scale));
            if let Some(st) = o.config.active_state.as_mut() {
                st.transform = world;
                r.placed = world;
                st.positioning = Positioning::Static;
                o.config.dirty = true;
            }
            r.geom_version = ver;
            r.last_flip = flip;
        }

        // cell alphas
        let face_world = it.pose * if flip { f.local * Affine3A::from_rotation_y(std::f32::consts::PI) } else { f.local };
        let mut vals = vec![0.0f32; cols * rows];
        let whole = if things::is_small(it) { (things::floor_distance(it, &walkers) - SMALL_NEAR).max(0.0) } else { f32::INFINITY };
        for row in 0..rows {
            for col in 0..cols {
                let lx = ((col as f32 + 0.5) / cols as f32 - 0.5) * f.width;
                let ly = (0.5 - (row as f32 + 0.5) / rows as f32) * f.height;
                let c = face_world.transform_point3a(Vec3A::new(lx, ly, 0.0));
                let d = pts.iter().map(|p| (*p - c).length()).fold(whole, f32::min);
                vals[row * cols + col] = if preview { 0.5 } else if holed && things::in_opening(c, &holes) { 0.0 } else { glow(d, thr) * effective_opacity(it, &snap.folders) * if things::is_small(it) { 1.0 } else { e.style.glow } };
            }
        }
        if dump {
            let st = o.config.active_state.as_ref().map(|s| (s.alpha, s.transform.translation));
            log::info!("room: dump: face {key:?} flip {flip}, drawn {}, brightest {:.2}, state {st:.2?}", DRAWN.load(std::sync::atomic::Ordering::Relaxed), vals.iter().copied().fold(0.0, f32::max));
        }
        alphas().get_or_insert_with(HashMap::new).insert(key, vals);
        styles().get_or_insert_with(HashMap::new).insert(key, RenderStyle { color: e.style.color, fill: e.style.fill });
    }

    // preview slots that are not used now are only hidden
    for (i, used) in slot_used.iter().enumerate() {
        if *used {
            continue;
        }
        let key = (GHOST_BASE + i as u32, 0);
        if let Some(r) = rt.faces.get_mut(&key) {
            if let Some(o) = mgr.mut_by_id(r.id)
                && o.config.is_active()
            {
                o.config.deactivate();
            }
            r.visible = false;
            if let Some(m) = alphas().as_mut() {
                m.remove(&key);
            }
        }
    }
    rt.seen_version = ver.0;

    // a light buzz when a hand is almost touching something
    if snap.haptics && snap.show_all && quiet != Some(Rest::Sleep) {
        let loud: Vec<RoomItem> = snap.items.iter().filter(|i| !hush(i)).cloned().collect();
        for h in 0..2 {
            let p = &app.input_state.pointers[h];
            if !p.tracked || p.pending_haptics.is_some() {
                continue;
            }
            // things the hand is inside of do not buzz
            let d = room::nearest_outside(&loud, to_room.transform_point3a(p.raw_pose.translation));
            if d < 0.12 && rt.haptic_at[h].is_none_or(|t| t.elapsed() > Duration::from_millis(120)) {
                rt.haptic_at[h] = Some(Instant::now());
                app.input_state.pointers[h].pending_haptics = Some(Haptics {
                    intensity: 0.25 + 0.5 * (1.0 - d / 0.12),
                    duration: 0.06,
                    frequency: 90.0,
                });
            }
        }
    }
}

fn glow(d: f32, thr: f32) -> f32 {
    room::glow(d, thr)
}

/// A drawing tool of the room is running: it owns the trigger / grip, so overlays must not click or be
/// grabbed (see `backend::input`). An atomic, not the `RT` lock: input code runs while `update` may hold it.
pub fn is_drawing() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let age = (START.elapsed().as_millis() as u64).saturating_sub(LAST_TICK_MS.load(Relaxed));
    CAPTURE.load(Relaxed) && age < CAPTURE_STALE_MS
}

#[allow(dead_code)]
fn _unused(_: &RoomItem) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_shaped_line_has_one_corner() {
        let mut pts = Vec::new();
        for i in 0..=50 {
            pts.push(Vec3A::new(i as f32 * 0.04, 0.0, 0.0));
        }
        for i in 1..=40 {
            pts.push(Vec3A::new(2.0, 0.0, i as f32 * 0.04));
        }
        let c = corners(&pts, CORNER_TOL);
        assert_eq!(c.len(), 3);
        assert!((c[1].x - 2.0).abs() < 0.1 && c[1].z.abs() < 0.1);
    }

    #[test]
    fn straight_noisy_line_is_one_segment() {
        let pts: Vec<Vec3A> = (0..60).map(|i| Vec3A::new(i as f32 * 0.04, 0.0, (i as f32 * 0.7).sin() * 0.03)).collect();
        assert_eq!(corners(&pts, CORNER_TOL).len(), 2);
    }
}
