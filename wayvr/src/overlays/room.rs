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

use glam::{Affine3A, Quat, Vec3, Vec3A};
use wgui::{
    drawing::Color,
    event::EventListenerKind,
    layout::WidgetID,
    parser::Fetchable,
    widget::{EventResult, rectangle::WidgetRectangle},
};
use wlx_common::{
    overlays::{BackendAttrib, BackendAttribValue, ToastTopic},
    room::{self, Face, RoomItem, RoomKind},
    windowing::{OverlayWindowState, Positioning},
};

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

const CELL_M: f32 = 0.25;
const CELL_PX: f32 = 32.0;
/// grid lines show a little before the thing is really that close
const MARGIN: f32 = 0.05;

type Key = (u32, usize);

/// alphas (0..1) of the cells of each face, written by the tick, read by the face backends
static ALPHAS: Mutex<Option<HashMap<Key, Vec<f32>>>> = Mutex::new(None);

fn alphas() -> std::sync::MutexGuard<'static, Option<HashMap<Key, Vec<f32>>>> {
    ALPHAS.lock().unwrap()
}

fn grid_for(f: &Face) -> (usize, usize) {
    (
        ((f.width / CELL_M).round() as usize).max(1),
        ((f.height / CELL_M).round() as usize).max(1),
    )
}

fn xml(cols: usize, rows: usize) -> String {
    let mut x = String::from("<layout version=\"2\"><elements><div id=\"room_root\" flex_direction=\"column\">");
    for r in 0..rows {
        x.push_str("<div>");
        for c in 0..cols {
            x.push_str(&format!(
                "<rectangle id=\"c{r}_{c}\" width=\"{CELL_PX}\" height=\"{CELL_PX}\" border=\"2\" color=\"primary\" border_color=\"primary\" />"
            ));
        }
        x.push_str("</div>");
    }
    x.push_str("</div></elements></layout>");
    x
}

struct FaceBackend {
    key: Key,
    panel: GuiPanel<()>,
    shown: Rc<RefCell<Vec<f32>>>,
    seen: Vec<u8>,
}

impl FaceBackend {
    fn new(app: &mut AppState, key: Key, cols: usize, rows: usize) -> anyhow::Result<Self> {
        let path = format!(
            "{}/wayvr-room-{}-{}.xml",
            std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()),
            key.0,
            key.1
        );
        std::fs::write(&path, xml(cols, rows))?;
        let mut panel = GuiPanel::new_from_template(
            app,
            &path,
            (),
            NewGuiPanelParams {
                external_xml: true,
                ..NewGuiPanelParams::default()
            },
        )?;
        let shown = Rc::new(RefCell::new(vec![0.0f32; cols * rows]));
        let mut ids: Vec<WidgetID> = Vec::with_capacity(cols * rows);
        for r in 0..rows {
            for c in 0..cols {
                ids.push(panel.parser_state.get_widget_id(&format!("c{r}_{c}"))?);
            }
        }
        let root = panel.parser_state.get_widget_id("room_root")?;
        panel.add_event_listener(
            root,
            EventListenerKind::InternalStateChange,
            Box::new({
                let shown = shown.clone();
                move |common, _data, _app, _state| {
                    let palette = common.state.globals.get().palette.clone();
                    let base = wgui::color::WguiColorName::Primary
                        .to_wgui_color()
                        .resolve(&palette);
                    let vals = shown.borrow();
                    for (i, id) in ids.iter().enumerate() {
                        let a = vals.get(i).copied().unwrap_or(0.0);
                        if let Some(mut rect) = common.state.widgets.get_as::<WidgetRectangle>(*id) {
                            rect.set_color(common, wgui::color::WguiColor::Raw(Color::new(base.r, base.g, base.b, a * 0.18)));
                            rect.set_border_color(common, wgui::color::WguiColor::Raw(Color::new(base.r, base.g, base.b, a)));
                        }
                    }
                    Ok(EventResult::Pass)
                }
            }),
        );
        panel.update_layout(app)?;
        Ok(Self { key, panel, shown, seen: vec![255; cols * rows] })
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
        self.panel.resume(app)
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<crate::windowing::backend::ShouldRender> {
        let next: Option<Vec<f32>> = alphas().as_ref().and_then(|m| m.get(&self.key).cloned());
        if let Some(next) = next {
            let q: Vec<u8> = next.iter().map(|a| (a * 40.0).round() as u8).collect();
            if q != self.seen && q.len() == self.seen.len() {
                self.seen = q;
                *self.shown.borrow_mut() = next;
                self.panel.push_event(
                    app,
                    &wgui::event::Event::InternalStateChange(wgui::event::InternalStateChangeEvent { metadata: 0 }),
                );
            }
        }
        self.panel.should_render(app)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut crate::windowing::backend::RenderResources) -> anyhow::Result<()> {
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
    BoxFirst { name: String, icon: String, redraw: Option<u32> },
    BoxSecond { name: String, icon: String, redraw: Option<u32>, first: Vec3A },
}

struct FaceRt {
    id: OverlayID,
    cols: usize,
    rows: usize,
    visible: bool,
    last_flip: bool,
    geom_version: u64,
}

struct Runtime {
    faces: HashMap<Key, FaceRt>,
    auth: Auth,
    seen_version: u64,
    haptic_at: [Option<Instant>; 2],
    prev_pressed: [bool; 2],
}

static RT: Mutex<Option<Runtime>> = Mutex::new(None);

/// ids of the live preview things while drawing
const GHOST_BASE: u32 = 1_000_000;
/// the button may flicker: it counts as released only after this long
const RELEASE_HOLD: Duration = Duration::from_millis(350);
/// a point of the drawn line every this many metres
const POINT_STEP: f32 = 0.04;
/// corners of the drawn line are found with this tolerance
const CORNER_TOL: f32 = 0.10;
const MIN_SEGMENT: f32 = 0.3;

fn toast(app: &mut AppState, title: &str, text: &str, secs: f32) {
    Toast::new(
        ToastTopic::System,
        Some(wgui::i18n::Translation::from_raw_text(title)),
        wgui::i18n::Translation::from_raw_text(text),
    )
    .with_timeout(secs)
    .submit(app);
}

fn hand_pos(app: &AppState, h: usize) -> Vec3A {
    app.input_state.pointers[h].raw_pose.translation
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
        if start { "wvr_input_capture_grabbed" } else { "wvr_input_capture_ungrabbed" },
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
    let (dx, dz) = (b.x - a.x, b.z - a.z);
    let len = (dx * dx + dz * dz).sqrt();
    if len < 0.02 {
        return None;
    }
    let yaw = (-dz).atan2(dx);
    Some((
        Affine3A::from_rotation_translation(Quat::from_rotation_y(yaw), Vec3::new(a.x, 0.0, a.z)),
        [len, height, 0.0],
    ))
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
    }
}

/// live preview while drawing: a marker under the hand, the line on the floor and the growing wall
fn ghosts(app: &AppState, auth: &Auth, wall_h: f32) -> Vec<RoomItem> {
    let mut out = Vec::new();
    let mut n = 0u32;
    let mut marker = |p: Vec3A, out: &mut Vec<RoomItem>, n: &mut u32| {
        out.push(ghost(*n, RoomKind::Box, Affine3A::from_translation(Vec3::new(p.x, 0.0, p.z)), [0.14, 0.04, 0.14]));
        *n += 1;
    };
    match auth {
        Auth::Idle => {}
        Auth::WallWait { .. } | Auth::BoxFirst { .. } => {
            for h in 0..2 {
                if app.input_state.pointers[h].tracked {
                    marker(hand_pos(app, h), &mut out, &mut n);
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
        Auth::BoxSecond { first, .. } => {
            let hp = (0..2).filter(|h| app.input_state.pointers[*h].tracked).map(|h| hand_pos(app, h)).next();
            marker(*first, &mut out, &mut n);
            if let Some(b) = hp {
                let (w, d) = ((b.x - first.x).abs().max(0.05), (b.z - first.z).abs().max(0.05));
                let height = ((first.y + b.y) * 0.5).max(0.1);
                out.push(ghost(
                    n,
                    RoomKind::Box,
                    Affine3A::from_translation(Vec3::new((first.x + b.x) * 0.5, 0.0, (first.z + b.z) * 0.5)),
                    [w, height, d],
                ));
                n += 1;
                marker(b, &mut out, &mut n);
            }
        }
    }
    out
}

/// the drawing of a wall or a box by hand
fn authoring(app: &mut AppState, rt: &mut Runtime) {
    let now_pressed = [pressed(app, 0), pressed(app, 1)];
    let rising = |h: usize| now_pressed[h] && !rt.prev_pressed[h];

    // a new request from the settings tab
    match room::action() {
        room::RoomAction::None => {}
        a => {
            room::set_action(room::RoomAction::None);
            let (kind_wall, name, icon, redraw) = match a {
                room::RoomAction::AddWall { name, icon } => (true, name, icon, None),
                room::RoomAction::AddBox { name, icon } => (false, name, icon, None),
                room::RoomAction::Redraw(id) => {
                    let snap = room::snapshot();
                    let Some(it) = snap.items.iter().find(|i| i.id == id) else {
                        rt.prev_pressed = now_pressed;
                        return;
                    };
                    (it.kind == RoomKind::Wall, it.name.clone(), it.icon.clone(), Some(id))
                }
                room::RoomAction::None => {
                    rt.prev_pressed = now_pressed;
                    return;
                }
            };
            log::info!("room: drawing started ({})", if kind_wall { "wall" } else { "box" });
            if kind_wall {
                toast(app, "Кімната: стіна", "Тримай тригер (або тримач) і веди контролером по підлозі вздовж стіни. Повороти кутів — просто веди далі. Відпусти в кінці.", 9.0);
                rt.auth = Auth::WallWait { name, icon, redraw };
            } else {
                toast(app, "Кімната: річ", "Торкнись контролером і натисни тригер у першому верхньому куті поверхні.", 8.0);
                rt.auth = Auth::BoxFirst { name, icon, redraw };
            }
        }
    }

    let wall_h = room::snapshot().wall_height;
    match rt.auth.clone() {
        Auth::Idle => {}
        Auth::WallWait { name, icon, redraw } => {
            for h in 0..2 {
                if rising(h) {
                    log::info!("room: wall drag started with hand {h}");
                    buzz(app, h, true);
                    beep(app, true);
                    rt.auth = Auth::WallDrag { name, icon, redraw, hand: h, points: vec![hand_pos(app, h)], last_pressed: Instant::now() };
                    break;
                }
            }
        }
        Auth::WallDrag { name, icon, redraw, hand, mut points, mut last_pressed } => {
            if now_pressed[hand] {
                last_pressed = Instant::now();
                let p = hand_pos(app, hand);
                if points.last().is_none_or(|l| (l.x - p.x).hypot(l.z - p.z) >= POINT_STEP) {
                    points.push(p);
                }
                rt.auth = Auth::WallDrag { name, icon, redraw, hand, points, last_pressed };
            } else if last_pressed.elapsed() < RELEASE_HOLD {
                // the button flickered: wait a little before calling it released
                rt.auth = Auth::WallDrag { name, icon, redraw, hand, points, last_pressed };
            } else {
                points.push(hand_pos(app, hand));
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
                    toast(app, "Кімната", "Стіна закоротка — спробуй ще раз.", 4.0);
                } else {
                    let total: f32 = walls.iter().map(|(_, s)| s[0]).sum();
                    let many = walls.len() > 1;
                    for (i, (pose, size)) in walls.into_iter().enumerate() {
                        // a redrawn wall keeps its entry for the first piece
                        let nm = if many { format!("{name} {}", i + 1) } else { name.clone() };
                        finish(app, RoomKind::Wall, nm, icon.clone(), if i == 0 { redraw } else { None }, pose, size, false);
                    }
                    toast(app, "Кімната", &format!("Стіну збережено: {total:.1} м"), 4.0);
                }
            }
        }
        Auth::BoxFirst { name, icon, redraw } => {
            for h in 0..2 {
                if rising(h) {
                    buzz(app, h, false);
                    beep(app, true);
                    rt.auth = Auth::BoxSecond { name, icon, redraw, first: hand_pos(app, h) };
                    toast(app, "Кімната: річ", "Тепер протилежний верхній кут.", 5.0);
                    break;
                }
            }
        }
        Auth::BoxSecond { name, icon, redraw, first } => {
            for h in 0..2 {
                if rising(h) {
                    let b = hand_pos(app, h);
                    let (w, d) = ((b.x - first.x).abs(), (b.z - first.z).abs());
                    let height = ((first.y + b.y) * 0.5).max(0.1);
                    rt.auth = Auth::Idle;
                    buzz(app, h, true);
                    beep(app, false);
                    if w < 0.1 || d < 0.1 {
                        toast(app, "Кімната", "Кути надто близько — спробуй ще раз.", 4.0);
                        break;
                    }
                    let pose = Affine3A::from_translation(Vec3::new((first.x + b.x) * 0.5, 0.0, (first.z + b.z) * 0.5));
                    finish(app, RoomKind::Box, name, icon, redraw, pose, [w, height, d], true);
                    break;
                }
            }
        }
    }
    rt.prev_pressed = now_pressed;
}

#[allow(clippy::too_many_arguments)]
fn finish(app: &mut AppState, kind: RoomKind, name: String, icon: String, redraw: Option<u32>, pose: Affine3A, size: [f32; 3], say: bool) {
    match redraw {
        Some(id) => room::edit(|d| {
            if let Some(it) = d.items.iter_mut().find(|i| i.id == id) {
                it.pose = pose;
                it.size = size;
            }
        }),
        None => {
            room::add_item(kind, name, icon, pose, size);
        }
    }
    if say {
        toast(app, "Кімната", "Річ збережено.", 3.0);
    }
}

fn spawn_face(
    mgr: &mut OverlayWindowManager<impl Default>,
    app: &mut AppState,
    key: Key,
    f: &Face,
) -> Option<FaceRt> {
    let (cols, rows) = grid_for(f);
    let backend = FaceBackend::new(app, key, cols, rows)
        .inspect_err(|e| log::warn!("room face: {e:?}"))
        .ok()?;
    let cfg = OverlayWindowConfig {
        name: format!("room-{}-{}", key.0, key.1).into(),
        category: OverlayCategory::Internal,
        global: true,
        default_state: OverlayWindowState {
            interactable: false,
            grabbable: false,
            positioning: Positioning::Static,
            transform: Affine3A::from_scale(Vec3::splat(f.width)),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    };
    let id = mgr.add(OverlayWindowData::from_config(cfg), app);
    Some(FaceRt { id, cols, rows, visible: false, last_flip: false, geom_version: 0 })
}

/// Called every frame by both backends
pub fn update<T: Default>(mgr: &mut OverlayWindowManager<T>, app: &mut AppState) {
    let mut guard = RT.lock().unwrap();
    let rt = guard.get_or_insert_with(|| Runtime {
        faces: HashMap::new(),
        auth: Auth::Idle,
        seen_version: 0,
        haptic_at: [None, None],
        prev_pressed: [false, false],
    });

    authoring(app, rt);

    let snap = room::snapshot();
    let ver = room::version();
    let mut all_items = snap.items.clone();
    all_items.extend(ghosts(app, &rt.auth, snap.wall_height));

    // points that light the grid: headset, hands, trackers
    let mut pts: Vec<Vec3A> = vec![app.input_state.hmd.translation];
    for p in &app.input_state.pointers {
        if p.tracked {
            pts.push(p.raw_pose.translation);
        }
    }
    pts.extend(room::tracker_points());

    let mut active: Vec<Key> = Vec::new();
    for it in &all_items {
        let preview = it.id >= GHOST_BASE;
        let faces = it.faces();
        let inv = it.pose.inverse();
        let local_pts: Vec<Vec3A> = pts.iter().map(|p| inv.transform_point3a(*p)).collect();
        let hmd_local = inv.transform_point3a(app.input_state.hmd.translation);
        for (fi, f) in faces.iter().enumerate() {
            let key = (it.id, fi);
            active.push(key);
            let (cols, rows) = grid_for(f);
            // (re)create the overlay when the grid changed
            let needs_new = rt.faces.get(&key).is_none_or(|r| r.cols != cols || r.rows != rows);
            if needs_new {
                if let Some(old) = rt.faces.remove(&key)
                    && let Some(o) = mgr.mut_by_id(old.id)
                {
                    o.config.deactivate();
                    // the overlay stays (names are unique); a new backend replaces the old one below
                    let backend = FaceBackend::new(app, key, cols, rows);
                    if let Ok(b) = backend {
                        o.config.backend = Box::new(b);
                        rt.faces.insert(key, FaceRt { id: old.id, cols, rows, visible: false, last_flip: false, geom_version: 0 });
                    }
                } else if let Some(r) = spawn_face(mgr, app, key, f) {
                    rt.faces.insert(key, r);
                }
            }
            let Some(r) = rt.faces.get_mut(&key) else { continue };

            let visible_item = preview || (it.enabled && snap.show_all);
            let thr = it.distance;
            let dmin = local_pts.iter().map(|p| f.distance(*p)).fold(f32::INFINITY, f32::min);
            let want = visible_item && (preview || dmin < thr + MARGIN);

            // which side faces the viewer (walls are seen from both)
            let flip = it.kind == RoomKind::Wall && f.local.inverse().transform_point3a(hmd_local).z < 0.0;

            let Some(o) = mgr.mut_by_id(r.id) else { continue };
            if want && !o.config.is_active() {
                o.config.activate(app, false);
                r.geom_version = 0;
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
                r.geom_version = 0; // the preview moves every frame
            }
            if r.geom_version != ver || r.last_flip != flip {
                let mut local = f.local;
                if flip {
                    local *= Affine3A::from_rotation_y(std::f32::consts::PI);
                }
                let world = it.pose * local * Affine3A::from_scale(Vec3::splat(f.width));
                if let Some(st) = o.config.active_state.as_mut() {
                    st.transform = world;
                    st.positioning = Positioning::Static;
                    o.config.dirty = true;
                }
                r.geom_version = ver;
                r.last_flip = flip;
            }

            // cell alphas
            let face_world = it.pose * if flip { f.local * Affine3A::from_rotation_y(std::f32::consts::PI) } else { f.local };
            let mut vals = vec![0.0f32; cols * rows];
            for row in 0..rows {
                for col in 0..cols {
                    let lx = ((col as f32 + 0.5) / cols as f32 - 0.5) * f.width;
                    let ly = (0.5 - (row as f32 + 0.5) / rows as f32) * f.height;
                    let c = face_world.transform_point3a(Vec3A::new(lx, ly, 0.0));
                    let d = pts.iter().map(|p| (*p - c).length()).fold(f32::INFINITY, f32::min);
                    vals[row * cols + col] = if preview { 0.5 } else { glow(d, thr) * it.opacity };
                }
            }
            alphas().get_or_insert_with(HashMap::new).insert(key, vals);
        }
    }

    // items that were deleted
    let gone: Vec<Key> = rt.faces.keys().filter(|k| !active.contains(k)).copied().collect();
    for k in gone {
        if let Some(r) = rt.faces.remove(&k)
            && let Some(o) = mgr.mut_by_id(r.id)
        {
            o.config.deactivate();
        }
        if let Some(m) = alphas().as_mut() {
            m.remove(&k);
        }
    }
    rt.seen_version = ver;

    // a light buzz when a hand is almost touching something
    if snap.haptics && snap.show_all {
        for h in 0..2 {
            let p = &app.input_state.pointers[h];
            if !p.tracked || p.pending_haptics.is_some() {
                continue;
            }
            let d = snap
                .items
                .iter()
                .filter(|i| i.enabled)
                .map(|i| i.distance_to(p.raw_pose.translation))
                .fold(f32::INFINITY, f32::min);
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

pub fn is_drawing() -> bool {
    RT.lock().unwrap().as_ref().is_some_and(|r| !matches!(r.auth, Auth::Idle))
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
