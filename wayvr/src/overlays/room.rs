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
    WallDrag { name: String, icon: String, redraw: Option<u32>, start: Vec3A, hand: usize },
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
}

static RT: Mutex<Option<Runtime>> = Mutex::new(None);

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

fn rising(app: &AppState, h: usize) -> bool {
    let p = &app.input_state.pointers[h];
    p.tracked && p.now.click && !p.before.click
}

/// the drawing of a wall or a box by hand
fn authoring(app: &mut AppState, rt: &mut Runtime) {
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
                    let Some(it) = snap.items.iter().find(|i| i.id == id) else { return };
                    (it.kind == RoomKind::Wall, it.name.clone(), it.icon.clone(), Some(id))
                }
                room::RoomAction::None => return,
            };
            if kind_wall {
                toast(app, "Кімната: стіна", "Тримай тригер і веди контролером по підлозі вздовж стіни. Відпусти в кінці.", 8.0);
                rt.auth = Auth::WallWait { name, icon, redraw };
            } else {
                toast(app, "Кімната: річ", "Торкнись контролером і натисни тригер у першому верхньому куті поверхні.", 8.0);
                rt.auth = Auth::BoxFirst { name, icon, redraw };
            }
        }
    }

    let snap_h = room::snapshot().wall_height;
    match rt.auth.clone() {
        Auth::Idle => {}
        Auth::WallWait { name, icon, redraw } => {
            for h in 0..2 {
                if rising(app, h) {
                    rt.auth = Auth::WallDrag { name, icon, redraw, start: hand_pos(app, h), hand: h };
                    break;
                }
            }
        }
        Auth::WallDrag { name, icon, redraw, start, hand } => {
            if !app.input_state.pointers[hand].now.click {
                let end = hand_pos(app, hand);
                let (dx, dz) = (end.x - start.x, end.z - start.z);
                let len = (dx * dx + dz * dz).sqrt();
                rt.auth = Auth::Idle;
                if len < 0.3 {
                    toast(app, "Кімната", "Стіна закоротка — спробуй ще раз.", 4.0);
                    return;
                }
                let yaw = (-dz).atan2(dx);
                let pose = Affine3A::from_rotation_translation(Quat::from_rotation_y(yaw), Vec3::new(start.x, 0.0, start.z));
                let size = [len, snap_h, 0.0];
                finish(app, RoomKind::Wall, name, icon, redraw, pose, size);
            }
        }
        Auth::BoxFirst { name, icon, redraw } => {
            for h in 0..2 {
                if rising(app, h) {
                    rt.auth = Auth::BoxSecond { name, icon, redraw, first: hand_pos(app, h) };
                    toast(app, "Кімната: річ", "Тепер протилежний верхній кут.", 5.0);
                    break;
                }
            }
        }
        Auth::BoxSecond { name, icon, redraw, first } => {
            for h in 0..2 {
                if rising(app, h) {
                    let b = hand_pos(app, h);
                    let (w, d) = ((b.x - first.x).abs(), (b.z - first.z).abs());
                    let height = ((first.y + b.y) * 0.5).max(0.1);
                    rt.auth = Auth::Idle;
                    if w < 0.1 || d < 0.1 {
                        toast(app, "Кімната", "Кути надто близько — спробуй ще раз.", 4.0);
                        return;
                    }
                    let pose = Affine3A::from_translation(Vec3::new((first.x + b.x) * 0.5, 0.0, (first.z + b.z) * 0.5));
                    finish(app, RoomKind::Box, name, icon, redraw, pose, [w, height, d]);
                    break;
                }
            }
        }
    }
}

fn finish(app: &mut AppState, kind: RoomKind, name: String, icon: String, redraw: Option<u32>, pose: Affine3A, size: [f32; 3]) {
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
    toast(app, "Кімната", "Готово — додано.", 3.0);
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
    });

    authoring(app, rt);

    let snap = room::snapshot();
    let ver = room::version();

    // points that light the grid: headset, hands, trackers
    let mut pts: Vec<Vec3A> = vec![app.input_state.hmd.translation];
    for p in &app.input_state.pointers {
        if p.tracked {
            pts.push(p.raw_pose.translation);
        }
    }
    pts.extend(room::tracker_points());

    let mut active: Vec<Key> = Vec::new();
    for it in &snap.items {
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

            let visible_item = it.enabled && snap.show_all;
            let thr = it.distance;
            let dmin = local_pts.iter().map(|p| f.distance(*p)).fold(f32::INFINITY, f32::min);
            let want = visible_item && dmin < thr + MARGIN;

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
                    vals[row * cols + col] = glow(d, thr) * it.opacity;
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
