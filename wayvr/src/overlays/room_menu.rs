//! «Кімната»: the big simple menu opened from the watch. One picture and one short sentence per step.
//!
//! The panel is generated for the current screen, like `tools.rs`. Buttons send `::RoomMenu WORD`; the drawing
//! itself lives in `room.rs`, which tells the step it is at with `tell`. The order of the main buttons is
//! changed right here («Ще» → «Змінити меню») and kept in `~/.config/wayvr/room-menu.json`.
//! Created with Claude (AI).

use std::{
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use glam::{Affine2, Affine3A, Vec3, vec3};
use serde::{Deserialize, Serialize};
use wlx_common::{
    config_io,
    overlays::{BackendAttrib, BackendAttribValue},
    room::{self, RoomAction, RoomData, RoomKind, SOURCE_CHAIN},
    room_things::{self as things, Rest},
    windowing::OverlayWindowState,
};

use crate::{
    backend::input::{HoverResult, PointerHit},
    gui::panel::{GuiPanel, NewGuiPanelParams},
    state::AppState,
    subsystem::hid::WheelDelta,
    windowing::{
        backend::{FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender},
        window::{OverlayCategory, OverlayWindowConfig},
    },
};

pub const ROOM_MENU_NAME: &str = "room-menu";
/// how wide the menu is when it opens, metres
const WIDTH_M: f32 = 0.62;
const PER_PAGE: usize = 6;

/// is a line being drawn now, and do the stations see it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    No,
    Yes,
    Blind,
}

/// what `room.rs` is drawing now
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Step {
    #[default]
    Idle,
    /// corners already there
    Walls(usize),
    /// corners already there
    Trace(usize, Hold),
    Height,
    Line,
    /// the name of the thing, first / second corner
    Box(String, u8),
    /// a door (else a window), first / second corner
    Opening(String, bool, u8),
    /// one touch: a chair (else a small thing)
    Spot(String, bool),
    Handles(String),
    Carry(String),
    Align(u8),
}

#[derive(Clone, Debug, PartialEq, Default)]
enum Screen {
    #[default]
    Home,
    /// how to draw the walls
    Ways,
    Furniture,
    /// page
    List(usize),
    /// id, 0 = the walls drawn by corners
    Item(u32),
    Ask(u32),
    Turn(u32),
    /// the stations know how far the room has gone, cm
    Drift(u32),
    More,
    /// walls were left before the room was closed
    Paused,
    /// the button that was picked first
    Edit(Option<String>),
    /// a drawing has just been finished
    Done(Step),
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(default)]
struct Layout {
    order: Vec<String>,
    hidden: Vec<String>,
}

const MAIN: [(&str, &str, &str); 6] = [
    ("walls", "wall", "Стіни"),
    ("furniture", "bed", "Меблі"),
    ("align", "place", "На місце"),
    ("list", "things", "Мої речі"),
    ("eye", "eye", "Сховати"),
    ("more", "more", "Ще"),
];

impl Default for Layout {
    fn default() -> Self {
        Self { order: MAIN.iter().map(|m| m.0.to_string()).collect(), hidden: Vec::new() }
    }
}

impl Layout {
    /// every button is there exactly once whatever the file says; «Ще» is never hidden (it leads back here)
    fn repaired(mut self) -> Self {
        let mut seen = Vec::new();
        self.order.retain(|o| {
            let ok = MAIN.iter().any(|m| m.0 == o) && !seen.contains(o);
            seen.push(o.clone());
            ok
        });
        for m in MAIN {
            if !self.order.iter().any(|o| o == m.0) {
                self.order.push(m.0.to_string());
            }
        }
        self.hidden.retain(|h| h != "more");
        self
    }
    fn swap(&mut self, a: &str, b: &str) {
        let at = |x: &str| self.order.iter().position(|o| o == x);
        if let (Some(i), Some(j)) = (at(a), at(b)) {
            self.order.swap(i, j);
        }
    }
}

fn layout_path() -> std::path::PathBuf {
    config_io::get_config_root().join("room-menu.json")
}

static LAYOUT: LazyLock<Mutex<Layout>> = LazyLock::new(|| {
    let l: Layout = std::fs::read_to_string(layout_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    Mutex::new(l.repaired())
});
static SCREEN: Mutex<Screen> = Mutex::new(Screen::Home);
static STEP: Mutex<Step> = Mutex::new(Step::Idle);
/// where the head is (play space), told by `room.rs` every frame
static HEAD: Mutex<glam::Vec3A> = Mutex::new(glam::Vec3A::ZERO);
static FINISHED: AtomicBool = AtomicBool::new(false);
static VERSION: AtomicU64 = AtomicU64::new(1);
static PAUSED: AtomicBool = AtomicBool::new(false);
static CALLED: AtomicBool = AtomicBool::new(false);
/// the laser of this hand is on a part of the menu without buttons
static BLANK: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
/// while drawing all buttons are below this line (part of the height of the panel)
const BUTTONS_FROM: f32 = 0.8;
static IN_VIEW: AtomicBool = AtomicBool::new(false);
/// what went wrong, shown in the title for a while
static NOTE: Mutex<Option<(String, Instant)>> = Mutex::new(None);
const NOTE_FOR: Duration = Duration::from_secs(6);

/// The button of the watch: the menu comes before the eyes; if it is there already, it is put away
pub fn call() {
    CALLED.store(true, Relaxed);
}

pub fn take_call() -> bool {
    CALLED.swap(false, Relaxed)
}

pub fn over_blank(hand: usize) -> bool {
    BLANK[hand].load(Relaxed)
}

/// Where the menu belongs: before the eyes; while drawing smaller, to the left and lower, out of the way of the hand
pub fn before(head: &Affine3A, drawing: bool) -> Affine3A {
    let f = -head.matrix3.z_axis;
    // (looking straight down or up: the top of the head says where she faces)
    let f = if f.x.hypot(f.z) > 0.2 { f } else { head.matrix3.y_axis * -f.y.signum() };
    let yaw = (-f.x).atan2(-f.z);
    let (at, size) = if drawing { (vec3(-0.26, -0.2, -0.62), WIDTH_M * 0.75) } else { (vec3(0.0, -0.08, -0.75), WIDTH_M) };
    let turn = glam::Quat::from_rotation_y((-at.x).atan2(-at.z)) * glam::Quat::from_rotation_x((at.y / 0.7).atan());
    Affine3A::from_rotation_translation(glam::Quat::from_rotation_y(yaw), head.translation.into()) * Affine3A::from_scale_rotation_translation(Vec3::splat(size), turn, at)
}

/// `room.rs`: the walls were left unfinished (called before the step goes back to `Idle`)
pub fn paused() {
    PAUSED.store(true, Relaxed);
}

/// `room.rs`: the room was closed from the menu, not while drawing
pub fn closed() {
    show(Screen::Done(Step::Walls(4)));
}

pub fn in_view() -> bool {
    IN_VIEW.load(Relaxed)
}

pub fn set_head(p: glam::Vec3A) {
    *HEAD.lock().unwrap() = p;
}

pub fn set_in_view(on: bool) {
    IN_VIEW.store(on, Relaxed);
}

pub fn note(text: &str) {
    *NOTE.lock().unwrap() = Some((text.to_string(), Instant::now()));
    VERSION.fetch_add(1, Relaxed);
}

/// something the menu shows has changed
pub fn refresh() {
    VERSION.fetch_add(1, Relaxed);
}

fn show(s: Screen) {
    *SCREEN.lock().unwrap() = s;
    VERSION.fetch_add(1, Relaxed);
}

/// `room.rs`: what was being drawn is saved (called before the step goes back to `Idle`)
pub fn finished() {
    FINISHED.store(true, Relaxed);
}

/// `room.rs`, every frame: the step the drawing is at
pub fn tell(now: Step) {
    let mut g = STEP.lock().unwrap();
    if *g == now {
        return;
    }
    let was = std::mem::replace(&mut *g, now);
    let idle = *g == Step::Idle;
    drop(g);
    let done = FINISHED.swap(false, Relaxed);
    if idle {
        // (a note stays: it may be the reason why the drawing has ended)
        let paused = PAUSED.swap(false, Relaxed);
        show(if done { Screen::Done(was) } else if paused { Screen::Paused } else { Screen::Home });
    }
    if !idle {
        *NOTE.lock().unwrap() = None;
    }
    VERSION.fetch_add(1, Relaxed);
}

fn edit_layout(f: impl FnOnce(&mut Layout)) {
    let mut g = LAYOUT.lock().unwrap();
    f(&mut g);
    match serde_json::to_string_pretty(&*g) {
        Ok(t) => {
            let _ = std::fs::write(layout_path(), t).inspect_err(|e| log::warn!("room menu: {e}"));
        }
        Err(e) => log::warn!("room menu: {e}"),
    }
}

fn remove(id: u32) {
    room::make_copy();
    room::edit(|d| {
        if id == 0 {
            let chain = std::mem::take(&mut d.chain);
            d.items.retain(|i| !chain.wall_ids.contains(&i.id));
        } else {
            d.items.retain(|i| i.id != id);
        }
    });
}

/// A button of the menu was pressed
pub fn command(word: &str) {
    let (what, arg) = word.split_once(':').unwrap_or((word, ""));
    *NOTE.lock().unwrap() = None;
    let id = arg.parse::<u32>().unwrap_or(0);
    let screen = SCREEN.lock().unwrap().clone();
    match what {
        "home" => show(Screen::Home),
        "walls" => {
            let c = room::snapshot().chain;
            show(if c.closed || c.verts.is_empty() { Screen::Ways } else { Screen::Paused });
        }
        "ways" => show(Screen::Ways),
        "corners" => room::set_action(RoomAction::ChainStart),
        "trace" => room::set_action(RoomAction::TraceStart),
        "furniture" => show(Screen::Furniture),
        "align" => match room::stations_offer() {
            Some(m) => show(Screen::Drift((m * 100.0).round() as u32)),
            None => room::set_action(RoomAction::Align),
        },
        "align-touch" => room::set_action(RoomAction::Align),
        "align-stations" => {
            if room::follow_stations() {
                log::info!("room: moved with the base stations");
                show(Screen::Done(Step::Align(1)));
            } else {
                show(Screen::Home);
                note("Станції вже кажуть інше. Торкнись кутів.");
            }
        }
        "sleep" | "desk" => {
            let r = if what == "sleep" { Rest::Sleep } else { Rest::Desk };
            if things::rest() == Some(r) {
                things::set_rest(None);
            } else {
                let head = wlx_common::room_frame::view().inverse().transform_point3a(*HEAD.lock().unwrap());
                match r.away(&room::snapshot().items, head) {
                    None => note(if r == Rest::Sleep { "Спершу намалюй ліжко: «Меблі»." } else { "Спершу намалюй стіл: «Меблі»." }),
                    Some(d) if d > things::REST_START => note(if r == Rest::Sleep { "Спершу ляж або сядь на ліжко." } else { "Спершу сядь за стіл." }),
                    Some(_) => things::set_rest(Some(r)),
                }
            }
            refresh();
        }
        "legs" => {
            room::edit(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(|i| i.legroom = !i.legroom));
            show(Screen::Item(id));
        }
        "carry" => room::set_action(RoomAction::Carry(id)),
        "twin" => {
            room::make_copy();
            if let Some(new) = room::edit(|d| things::copy_item(d, id)) {
                let spot = room::snapshot().items.iter().any(|i| i.id == new && things::is_spot_icon(&i.icon));
                room::set_action(if spot { RoomAction::Redraw(new) } else { RoomAction::Carry(new) });
            }
        }
        "turn" => {
            room::make_copy();
            show(Screen::Turn(id));
        }
        "turn-by" => {
            if let Some((id, by)) = arg.split_once(':').and_then(|(i, b)| Some((i.parse::<u32>().ok()?, b))) {
                let d = room::snapshot();
                if let Some(it) = d.items.iter().find(|i| i.id == id) {
                    let pose = match by.parse::<f32>() {
                        Ok(deg) => Some(things::turned(it.pose, deg)),
                        Err(_) => things::along_wall(&d.items, it),
                    };
                    match pose {
                        Some(p) => {
                            room::set_geometry(id, p, it.size);
                        }
                        None => note("Спершу намалюй стіни."),
                    }
                }
            }
        }
        "align-undo" => {
            room::set_action(RoomAction::AlignUndo);
            show(Screen::Home);
        }
        "list" => show(Screen::List(id as usize)),
        "eye" => {
            room::edit(|d| d.show_all = !d.show_all);
            show(Screen::Home);
        }
        "more" => show(Screen::More),
        "add" => {
            if let Some((icon, _, name)) = FURNITURE.iter().find(|f| f.0 == arg) {
                let (name, icon) = ((*name).to_string(), (*icon).to_string());
                room::set_action(if arg == "wall" { RoomAction::AddWall { name, icon } } else { RoomAction::AddOnFloor { name, icon } });
            }
        }
        "item" => show(Screen::Item(id)),
        "item-eye" => {
            room::edit(|d| {
                let on = !shown(d, id);
                let ids = d.chain.wall_ids.clone();
                for i in d.items.iter_mut().filter(|i| i.id == id || id == 0 && ids.contains(&i.id)) {
                    i.enabled = on;
                }
            });
            show(Screen::Item(id));
        }
        "redraw" => {
            let is_box = room::snapshot().items.iter().any(|i| i.id == id && i.kind == RoomKind::Box);
            if id == 0 {
                show(Screen::Ways);
                return;
            }
            room::set_action(match id {
                _ if is_box => RoomAction::RedrawOnFloor(id),
                _ => RoomAction::Redraw(id),
            });
        }
        "handles" => room::set_action(RoomAction::EditBox(id)),
        "handles-done" => room::set_action(RoomAction::EditDone),
        "height" => room::set_action(RoomAction::ChainHeight),
        "ask" => show(Screen::Ask(id)),
        "remove" => {
            remove(id);
            show(Screen::List(0));
        }
        "drop" => {
            remove(0);
            show(Screen::Home);
        }
        "copy" => {
            room::set_action(RoomAction::RestoreCopy);
            show(Screen::Home);
        }
        "undo" => room::set_action(RoomAction::StepBack),
        "close" => room::set_action(RoomAction::ChainClose),
        "exit" => room::set_action(RoomAction::Leave),
        "peek" => {
            super::camera::set_peek(!super::camera::peeking());
            show(Screen::More);
        }
        "camera" => {
            room::edit(|d| d.camera = !d.camera);
            show(Screen::More);
        }
        "edit" => show(Screen::Edit(None)),
        "edit-pick" => {
            let next = match screen {
                Screen::Edit(Some(a)) if a != arg => {
                    edit_layout(|l| l.swap(&a, arg));
                    None
                }
                Screen::Edit(None) => Some(arg.to_string()),
                _ => None,
            };
            show(Screen::Edit(next));
        }
        "edit-hide" => {
            if let Screen::Edit(Some(a)) = screen
                && a != "more"
            {
                edit_layout(|l| {
                    if l.hidden.contains(&a) { l.hidden.retain(|h| *h != a) } else { l.hidden.push(a) }
                });
            }
            show(Screen::Edit(None));
        }
        "edit-reset" => {
            edit_layout(|l| *l = Layout::default());
            show(Screen::Edit(None));
        }
        _ => log::warn!("room menu: unknown button {word}"),
    }
}

// ---------------- the pictures ----------------

/// icon, picture, name
const FURNITURE: [(&str, &str, &str); 10] = [
    ("bed", "bed", "Ліжко"),
    ("wardrobe", "wardrobe", "Шафа"),
    ("desk", "desk", "Стіл"),
    ("computer", "computer", "Комп'ютер"),
    ("chair", "chair", "Стілець"),
    ("small", "small", "Дрібниця"),
    // (these are the small buttons below)
    ("wall", "wall", "Стіна"),
    ("door", "door", "Двері"),
    ("window", "window", "Вікно"),
    ("other", "other", "Інше"),
];

fn shown(d: &RoomData, id: u32) -> bool {
    d.items.iter().find(|i| i.id == id || id == 0 && d.chain.wall_ids.contains(&i.id)).is_some_and(|i| i.enabled)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

const PRIMARY: &str = r#" color="primary""#;
const DANGER: &str = r#" color="danger""#;

fn big(icon: &str, text: &str, cmd: &str, look: &str) -> String {
    let ink = if look == PRIMARY { "on_primary" } else { "on_background" };
    let tint = if look == PRIMARY { "on_primary" } else { "tertiary" };
    format!(
        r#"<Button macro="big" _release="::RoomMenu {}"{look}><sprite width="112" height="112" src_builtin="@/room/{icon}.svg" color="{tint}" /><label text="{}" size="30" weight="bold" align="center" wrap="1" width="100%" color="{ink}" /></Button>"#,
        esc(cmd),
        esc(text)
    )
}

fn bar(icon: &str, text: &str, cmd: &str, look: &str) -> String {
    let ink = match look {
        PRIMARY => "on_primary",
        DANGER => "on_danger",
        _ => "on_background",
    };
    format!(
        r#"<Button macro="bar" _release="::RoomMenu {}"{look}><sprite width="44" height="44" src_builtin="@/room/{icon}.svg" color="{ink}" /><label text="{}" size="30" weight="bold" color="{ink}" /></Button>"#,
        esc(cmd),
        esc(text)
    )
}

fn grid(cells: &[String]) -> String {
    let mut x = String::new();
    for row in cells.chunks(3) {
        x.push_str(r#"<div gap="16">"#);
        x.push_str(&row.concat());
        x.push_str("</div>");
    }
    x
}

fn row(bars: &[String]) -> String {
    format!(r#"<div flex_grow="1" /><div gap="16" width="100%">{}</div>"#, bars.concat())
}

/// a sprite is always drawn square: the pictures are square with empty strips above and below, which reach over
/// the edges of the frame unseen
fn picture(name: &str, text: &str) -> String {
    format!(
        r#"<rectangle width="100%" height="340" flex_shrink="0" round="16" color="shadow" align_items="center" justify_content="center"><sprite width="640" height="640" flex_shrink="0" src_builtin="@/room/pic-{name}.svg" /></rectangle><label text="{}" size="38" weight="bold" align="center" wrap="1" width="100%" color="on_background" />"#,
        esc(text)
    )
}

/// title, the button «back» leads to, body
fn body(screen: &Screen, step: &Step, d: &RoomData, l: &Layout) -> (String, Option<&'static str>, String) {
    let back_exit = || row(&[bar("undo", "Крок назад", "undo", ""), bar("exit", "Вийти", "exit", "")]);
    match step {
        Step::Idle => {}
        Step::Walls(n) => {
            let text = match n {
                0 => "Торкнись кута кімнати й натисни тригер",
                1 | 2 => "Тепер наступний кут",
                _ => "Далі. Усі кути є? Натисни «Готово»",
            };
            let mut bars = vec![bar("undo", "Крок назад", "undo", "")];
            if *n >= 3 {
                bars.push(bar("ok", "Готово", "close", PRIMARY));
            }
            bars.push(bar("exit", "Вийти", "exit", ""));
            let title = if *n == 0 { "Стіни".into() } else { format!("Стіни. Кутів: {n}") };
            return (title, None, picture(&format!("walls{}", n.min(&4)), text) + &row(&bars));
        }
        Step::Trace(n, hold) => {
            let text = match (hold, n) {
                (Hold::Yes, _) => "Йди вздовж стін. Відпусти, коли треба пауза",
                (Hold::Blind, _) => "Станції не бачать. Йди далі, я з'єдную",
                (Hold::No, 0) => "Приклади до стіни, тримай тригер і йди",
                (Hold::No, _) => "Тримай тригер і йди далі. Усе? «Готово»",
            };
            let mut bars = vec![bar("undo", "Крок назад", "undo", "")];
            if *n >= 3 {
                bars.push(bar("ok", "Готово", "close", PRIMARY));
            }
            bars.push(bar("exit", "Вийти", "exit", ""));
            return ("Обвести".into(), None, picture(if *hold == Hold::No { "line0" } else { "line1" }, text) + &row(&bars));
        }
        Step::Height => return ("Висота".into(), None, picture("height", "Торкнись стелі й натисни тригер") + &back_exit()),
        Step::Line => return ("Стіна".into(), None, picture("line0", "Тримай тригер і веди вздовж стіни") + &back_exit()),
        Step::Box(name, n) => {
            let text = if *n == 0 { "Торкнись верхнього кута" } else { "Тепер кута навскоси" };
            return (name.clone(), None, picture(&format!("box{n}"), text) + &back_exit());
        }
        Step::Opening(name, door, n) => {
            let text = match (door, n) {
                (_, 0) => "Торкнись верхнього кута",
                (true, _) => "Тепер другого верхнього кута",
                (false, _) => "Тепер нижнього кута навскоси",
            };
            return (name.clone(), None, picture(&format!("{}{n}", if *door { "door" } else { "window" }), text) + &back_exit());
        }
        Step::Spot(name, chair) => return (name.clone(), None, if *chair { picture("chair", "Торкнись сидіння й натисни тригер") } else { picture("small", "Торкнись речі на підлозі й натисни тригер") } + &back_exit()),
        Step::Carry(name) => return (name.clone(), None, picture("carry", "Тримай тригер і веди: річ їде за рукою") + &row(&[bar("undo", "Крок назад", "undo", ""), bar("ok", "Готово", "handles-done", PRIMARY)])),
        Step::Handles(name) => return (name.clone(), None, picture("box1", "Стисни тримач біля ручки й тягни") + &row(&[bar("undo", "Крок назад", "undo", ""), bar("ok", "Готово", "handles-done", PRIMARY)])),
        Step::Align(n) => {
            let text = if *n == 0 { "Торкнись одного кута кімнати" } else { "Тепер далекого кута" };
            return ("На місце".into(), None, picture(&format!("align{n}"), text) + &back_exit());
        }
    }
    let main = |id: &str| MAIN.iter().find(|m| m.0 == id).copied().unwrap_or(MAIN[5]);
    match screen {
        Screen::Home => {
            let cells: Vec<String> = l
                .order
                .iter()
                .filter(|o| !l.hidden.contains(o))
                .enumerate()
                .map(|(i, o)| {
                    let (id, icon, text) = main(o);
                    let text = if id == "eye" && !d.show_all { "Показати" } else { text };
                    big(icon, text, id, if i == 0 { PRIMARY } else { "" })
                })
                .collect();
            let on = |r: Rest| if things::rest() == Some(r) { PRIMARY } else { "" };
            ("Кімната".into(), None, grid(&cells) + &row(&[bar("sleep", "Я сплю", "sleep", on(Rest::Sleep)), bar("desk", "Я за столом", "desk", on(Rest::Desk))]))
        }
        Screen::Ways => {
            let cells = [big("trace", "Обвести", "trace", PRIMARY), big("wall", "По кутах", "corners", "")];
            let text = r#"<label text="Обвести: тримаєш тригер і йдеш вздовж стін. Швидко." size="32" weight="bold" align="center" wrap="1" width="100%" color="on_background" /><label text="По кутах: торкаєшся кожного кута. Точно." size="32" weight="bold" align="center" wrap="1" width="100%" color="on_background" />"#;
            ("Як малювати стіни?".into(), Some("home"), grid(&cells) + text)
        }
        Screen::Furniture => {
            let cells: Vec<String> = FURNITURE[..6].iter().map(|(id, icon, name)| big(icon, name, &format!("add:{id}"), "")).collect();
            let wide: Vec<String> = FURNITURE[6..].iter().map(|(id, icon, name)| bar(icon, name, &format!("add:{id}"), "")).collect();
            ("Що додати?".into(), Some("home"), grid(&cells) + &row(&wide))
        }
        Screen::List(page) => {
            let mut all: Vec<(u32, &str, &str)> = Vec::new();
            if !d.chain.wall_ids.is_empty() {
                all.push((0, "wall", "Стіни кімнати"));
            }
            all.extend(d.items.iter().filter(|i| i.source.as_deref() != Some(SOURCE_CHAIN)).map(|i| {
                let icon = FURNITURE.iter().find(|f| f.0 == i.icon).map_or("other", |f| f.1);
                (i.id, icon, i.name.as_str())
            }));
            if all.is_empty() {
                return ("Мої речі".into(), Some("home"), r#"<label text="Тут ще порожньо" size="38" weight="bold" />"#.into());
            }
            let pages = all.len().div_ceil(PER_PAGE);
            let page = (*page).min(pages - 1);
            let cells: Vec<String> = all[page * PER_PAGE..].iter().take(PER_PAGE).map(|(id, icon, name)| big(icon, name, &format!("item:{id}"), "")).collect();
            let mut x = grid(&cells);
            if pages > 1 {
                x += &row(&[bar("next", &format!("Далі ({} з {pages})", page + 1), &format!("list:{}", (page + 1) % pages), "")]);
            }
            ("Мої речі".into(), Some("home"), x)
        }
        Screen::Item(id) => {
            let it = d.items.iter().find(|i| i.id == *id);
            let name = if *id == 0 { "Стіни кімнати".to_string() } else { it.map_or_else(String::new, |i| i.name.clone()) };
            let eye = big("eye", if shown(d, *id) { "Сховати" } else { "Показати" }, &format!("item-eye:{id}"), "");
            let trash = big("trash", "Прибрати", &format!("ask:{id}"), "");
            if it.is_some_and(|i| i.kind == RoomKind::Box) {
                let cells = [
                    big("place", "Перенести", &format!("carry:{id}"), ""),
                    big("turn_right", "Повернути", &format!("turn:{id}"), ""),
                    big("copy", "Ще одна така", &format!("twin:{id}"), ""),
                    big("size", "Змінити розмір", &format!("handles:{id}"), ""),
                    eye,
                    trash,
                ];
                let icon = it.map_or("", |i| i.icon.as_str());
                if things::is_spot_icon(icon) {
                    let [_, _, _, _, eye, trash] = cells;
                    let copy = big("copy", if icon == "chair" { "Ще один такий" } else { "Ще одна така" }, &format!("twin:{id}"), "");
                    let here = big("place", if icon == "chair" { "Стілець тепер тут" } else { "Тепер вона тут" }, &format!("redraw:{id}"), PRIMARY);
                    return (name, Some("list"), grid(&[here, copy, eye, trash]));
                }
                let mut bars = vec![bar("redo", "Малювати знов", &format!("redraw:{id}"), "")];
                if icon == "desk" {
                    let on = it.is_some_and(|i| i.legroom);
                    bars.push(bar("chair", if on { "Місце для ніг: є" } else { "Місце для ніг: ні" }, &format!("legs:{id}"), if on { PRIMARY } else { "" }));
                }
                return (name, Some("list"), grid(&cells) + &row(&bars));
            }
            let mut cells = vec![big("redo", "Малювати знов", &format!("redraw:{id}"), "")];
            if *id == 0 {
                cells.push(big("up", "Висота", "height", ""));
            }
            cells.push(eye);
            cells.push(trash);
            (name, Some("list"), grid(&cells))
        }
        Screen::Turn(id) => {
            let name = d.items.iter().find(|i| i.id == *id).map_or("", |i| i.name.as_str());
            let b = |icon: &str, text: &str, by: &str| big(icon, text, &format!("turn-by:{id}:{by}"), "");
            let cells = [b("turn_left", "Ліворуч", "15"), b("wall", "Рівно до стіни", "wall"), b("turn_right", "Праворуч", "-15"), b("turn_left", "Трішки ліворуч", "3"), b("turn_right", "Трішки праворуч", "-3")];
            (format!("Повернути: {name}"), None, grid(&cells) + &row(&[bar("ok", "Готово", &format!("item:{id}"), PRIMARY)]))
        }
        Screen::Drift(cm) => ("На місце".into(), Some("home"), picture("align0", &format!("Станції кажуть: кімната з'їхала на {cm} см")) + &row(&[bar("place", "Торкнутись кутів", "align-touch", ""), bar("ok", "Підсунути", "align-stations", PRIMARY)])),
        Screen::Ask(id) => {
            let name = d.items.iter().find(|i| i.id == *id).map_or("Стіни кімнати", |i| i.name.as_str());
            (format!("Прибрати: {name}?"), None, row(&[bar("back", "Ні, лишити", &format!("item:{id}"), ""), bar("trash", "Так, прибрати", &format!("remove:{id}"), DANGER)]))
        }
        Screen::More => {
            let dash = big("settings", "Налаштування", "@", "").replace("::RoomMenu @", "::DashToggle");
            ("Ще".into(), Some("home"), grid(&[
                big("camera", if super::camera::peeking() { "Досить" } else { "Глянути" }, "peek", if super::camera::peeking() { PRIMARY } else { "" }),
                big("wall", if d.camera { "Камера: є" } else { "Камера: ні" }, "camera", if d.camera { PRIMARY } else { "" }),
                dash,
                big("undo", "Як було раніше", "copy", ""),
                big("redo", "Змінити меню", "edit", ""),
            ]))
        }
        Screen::Paused => {
            let n = d.chain.verts.len();
            let mut cells = Vec::new();
            if n >= 3 {
                cells.push(big("ok", "Готово, замкнути", "close", PRIMARY));
            }
            cells.push(big("wall", "Малювати далі", "ways", if n < 3 { PRIMARY } else { "" }));
            cells.push(big("trash", "Прибрати ці кути", "drop", ""));
            let text = r#"<label text="Нічого не зникло: усі кути збережено." size="34" weight="bold" align="center" wrap="1" width="100%" color="on_background" />"#;
            (format!("Кутів є: {n}. Що далі?"), Some("home"), grid(&cells) + text)
        }
        Screen::Edit(picked) => {
            let cells: Vec<String> = l
                .order
                .iter()
                .map(|o| {
                    let (id, icon, text) = main(o);
                    let text = if l.hidden.contains(o) { format!("({text})") } else { text.to_string() };
                    big(icon, &text, &format!("edit-pick:{id}"), if picked.as_deref() == Some(id) { PRIMARY } else { "" })
                })
                .collect();
            let bars = match picked {
                None => vec![bar("undo", "Як було спочатку", "edit-reset", ""), bar("ok", "Готово", "home", PRIMARY)],
                Some(p) if p == "more" => vec![bar("exit", "Не чіпати", "edit", "")],
                Some(p) => {
                    let text = if l.hidden.contains(p) { "Показати кнопку" } else { "Сховати кнопку" };
                    vec![bar("eye", text, "edit-hide", ""), bar("exit", "Не чіпати", "edit", "")]
                }
            };
            let title = if picked.is_some() { "Натисни, з чим поміняти" } else { "Вибери кнопку" };
            (title.into(), None, grid(&cells) + &row(&bars))
        }
        Screen::Done(was) => {
            let ok = bar("ok", "Добре", "home", PRIMARY);
            let (title, pic, text, bars) = match was {
                Step::Align(_) => ("На місце", "walls5", "Готово! Кімната на місці", vec![bar("undo", "Не так, повернути", "align-undo", ""), ok]),
                Step::Walls(_) | Step::Trace(..) => ("Стіни", "walls5", "Готово! Стіни стоять", vec![bar("up", "Задати висоту", "height", ""), ok]),
                Step::Height => ("Висота", "walls5", "Готово!", vec![ok]),
                Step::Line => ("Стіна", "line1", "Готово!", vec![ok]),
                Step::Opening(_, true, _) => ("Двері", "door2", "Готово!", vec![bar("door", "Додати ще", "furniture", ""), ok]),
                Step::Opening(..) => ("Вікно", "window2", "Готово!", vec![bar("window", "Додати ще", "furniture", ""), ok]),
                Step::Spot(_, chair) => (if *chair { "Стілець" } else { "Дрібниця" }, if *chair { "chair" } else { "small" }, "Готово!", vec![bar("bed", "Додати ще", "furniture", ""), ok]),
                _ => ("Меблі", "box2", "Готово!", vec![bar("bed", "Додати ще", "furniture", ""), ok]),
            };
            (title.into(), None, picture(pic, text) + &row(&bars))
        }
    }
}

fn gen_xml(screen: &Screen, step: &Step, d: &RoomData, l: &Layout, note: Option<&str>) -> String {
    let (title, back, body) = body(screen, step, d, l);
    let back = back.map_or_else(String::new, |b| {
        format!(r#"<Button macro="head" _release="::RoomMenu {b}"><sprite width="40" height="40" src_builtin="@/room/back.svg" color="on_background" /></Button>"#)
    });
    // the cross only while nothing is being drawn: a drawing is left with «Вийти»
    let close = if *step == Step::Idle {
        r#"<Button macro="head" _release="::OverlayToggle room-menu"><sprite width="40" height="40" src_builtin="@/room/exit.svg" color="on_background" /></Button>"#
    } else {
        ""
    };
    let title = match note {
        Some(n) => format!(r#"<label text="{}" size="27" weight="bold" wrap="1" width="780" color="danger" />"#, esc(n)),
        None => format!(r#"<label text="{}" size="42" weight="bold" color="on_background" />"#, esc(&title)),
    };
    format!(
        r#"<layout version="2">
<macro name="big" width="290" height="230" padding="12" gap="12" round="20" flex_direction="column" align_items="center" justify_content="center" />
<macro name="bar" flex_grow="1" height="92" gap="14" round="20" align_items="center" justify_content="center" />
<macro name="head" width="76" height="76" round="20" align_items="center" justify_content="center" />
<elements>
<rectangle width="958" height="760" color="background" border="2" border_color="outline" round="28" padding="28" gap="16" flex_direction="column">
<div gap="16" height="76" width="100%" align_items="center">{back}{title}<div flex_grow="1" />{close}</div>
{body}
</rectangle></elements></layout>"#
    )
}

// ---------------- the overlay ----------------

fn build(app: &mut AppState) -> anyhow::Result<GuiPanel<()>> {
    let note = NOTE.lock().unwrap().as_ref().map(|n| n.0.clone());
    let xml = gen_xml(&SCREEN.lock().unwrap().clone(), &STEP.lock().unwrap().clone(), &room::snapshot(), &LAYOUT.lock().unwrap().clone(), note.as_deref());
    let path = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()) + "/wayvr-room-menu.xml";
    std::fs::write(&path, xml)?;
    let mut panel = GuiPanel::new_from_template(app, &path, (), NewGuiPanelParams { external_xml: true, ..NewGuiPanelParams::default() })?;
    panel.update_layout(app)?;
    Ok(panel)
}

struct MenuBackend {
    panel: GuiPanel<()>,
    seen: u64,
}

impl OverlayBackend for MenuBackend {
    fn init(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel.init(app)
    }
    fn pause(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.panel.pause(app)
    }
    fn resume(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        // opened again: from the beginning, with what the room holds now
        if *STEP.lock().unwrap() == Step::Idle {
            show(Screen::Home);
        }
        self.panel.resume(app)
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        if NOTE.lock().unwrap().take_if(|n| n.1.elapsed() > NOTE_FOR).is_some() {
            VERSION.fetch_add(1, Relaxed);
        }
        let v = VERSION.load(Relaxed);
        if v != self.seen {
            self.seen = v;
            match build(app) {
                Ok(mut p) => {
                    p.init(app)?;
                    self.panel = p;
                }
                Err(e) => log::warn!("room menu: {e:?}"),
            }
        }
        self.panel.should_render(app)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        self.panel.render(app, rdr)
    }
    fn frame_meta(&mut self) -> Option<FrameMeta> {
        self.panel.frame_meta()
    }
    fn notify(&mut self, app: &mut AppState, event_data: OverlayEventData) -> anyhow::Result<()> {
        self.panel.notify(app, event_data)
    }
    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        if let Some(b) = BLANK.get(hit.pointer) {
            b.store(*STEP.lock().unwrap() != Step::Idle && hit.uv.y < BUTTONS_FROM, Relaxed);
        }
        self.panel.on_hover(app, hit)
    }
    fn on_left(&mut self, app: &mut AppState, pointer: usize) {
        if let Some(b) = BLANK.get(pointer) {
            b.store(false, Relaxed);
        }
        self.panel.on_left(app, pointer);
    }
    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        self.panel.on_pointer(app, hit, pressed);
    }
    fn on_scroll(&mut self, app: &mut AppState, hit: &PointerHit, delta: WheelDelta) {
        self.panel.on_scroll(app, hit, delta);
    }
    fn get_interaction_transform(&mut self) -> Option<Affine2> {
        self.panel.get_interaction_transform()
    }
    fn get_attrib(&self, attrib: BackendAttrib) -> Option<BackendAttribValue> {
        self.panel.get_attrib(attrib)
    }
    fn set_attrib(&mut self, app: &mut AppState, value: BackendAttribValue) -> bool {
        self.panel.set_attrib(app, value)
    }
}

pub fn create_room_menu(app: &mut AppState) -> anyhow::Result<OverlayWindowConfig> {
    let backend = MenuBackend { panel: build(app)?, seen: VERSION.load(Relaxed) };
    Ok(OverlayWindowConfig {
        name: ROOM_MENU_NAME.into(),
        category: OverlayCategory::Panel,
        default_state: OverlayWindowState {
            interactable: true,
            grabbable: true,
            transform: Affine3A::from_scale_rotation_translation(Vec3::ONE * WIDTH_M, glam::Quat::IDENTITY, vec3(0.0, -0.08, -0.75)),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_layout_file_is_repaired() {
        let l = Layout { order: vec!["eye".into(), "eye".into(), "nonsense".into()], hidden: vec!["more".into(), "eye".into()] }.repaired();
        assert_eq!(l.order.len(), MAIN.len());
        assert_eq!(l.order[0], "eye");
        assert_eq!(l.hidden, vec!["eye".to_string()]);
    }

    #[test]
    fn every_screen_is_valid_xml_with_icons_that_exist() {
        let d = RoomData::default();
        let l = Layout::default();
        let screens = [Screen::Home, Screen::Furniture, Screen::List(3), Screen::Item(0), Screen::Ask(0), Screen::Turn(1), Screen::Drift(12), Screen::Done(Step::Opening("x".into(), true, 1)), Screen::Done(Step::Opening("x".into(), false, 1)), Screen::More, Screen::Ways, Screen::Paused, Screen::Edit(None), Screen::Edit(Some("walls".into())),
            Screen::Done(Step::Walls(4)), Screen::Done(Step::Align(1)), Screen::Done(Step::Line), Screen::Done(Step::Height), Screen::Done(Step::Box("x".into(), 1))];
        let steps = [Step::Trace(0, Hold::No), Step::Trace(5, Hold::Yes), Step::Trace(4, Hold::Blind), Step::Walls(0), Step::Walls(3), Step::Walls(9), Step::Height, Step::Line, Step::Box("<Шафа & \"я\">".into(), 0), Step::Box("a".into(), 1), Step::Handles("a".into()), Step::Carry("a".into()), Step::Spot("a".into(), true), Step::Spot("a".into(), false), Step::Opening("a".into(), true, 0), Step::Opening("a".into(), true, 1), Step::Opening("a".into(), false, 0), Step::Opening("a".into(), false, 1), Step::Align(0), Step::Align(1)];
        let all = screens.iter().map(|s| (s.clone(), Step::Idle)).chain(steps.iter().map(|s| (Screen::Home, s.clone())));
        for (s, st) in all {
            let x = gen_xml(&s, &st, &d, &l, None);
            for part in x.split("@/room/").skip(1) {
                let f = part.split('"').next().unwrap();
                assert!(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/assets/room").join(f).exists(), "{f}");
            }
            assert_eq!(x.matches("<div").count(), x.matches("</div>").count() + x.matches("<div flex_grow=\"1\" />").count(), "{s:?} {st:?}");
            assert!(!x.contains("<Шафа"));
        }
    }

    #[test]
    fn the_menu_comes_before_the_eyes() {
        for (yaw, pitch) in [(0.0, 0.0), (2.5, 0.0), (-1.2, -1.5), (1.0, 1.4)] {
            let head = Affine3A::from_rotation_translation(glam::Quat::from_rotation_y(yaw) * glam::Quat::from_rotation_x(pitch), vec3(1.0, 1.6, -2.0));
            for drawing in [false, true] {
                let m = before(&head, drawing);
                let to = m.translation - head.translation;
                assert!((0.6..0.8).contains(&to.length()));
                // before her, and its front is turned to her
                let ahead = glam::Quat::from_rotation_y(yaw) * Vec3::NEG_Z;
                assert!(ahead.angle_between(Vec3::new(to.x, 0.0, to.z)) < 0.45, "{yaw} {pitch}");
                assert!(m.matrix3.z_axis.angle_between(-to) < 0.12, "{yaw} {pitch} {drawing}");
            }
        }
    }
}
