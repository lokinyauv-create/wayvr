//! «Рамка руками»: hold both grips and make a picture frame with your hands, and what is between them
//! becomes a photo, a translation of the text there, or the content of a QR code.
//! Right trigger = shot, left trigger = another mode, right stick = size, let go = nothing happens.
//!
//! The pose, the frame and the cutting out are in `wlx_common::hand_frame`; here is the part that lives in
//! the headset: the outline, the hint under it, the picture, the file and the card with the result.
//!
//! Everything is the same for both runtimes. Only the picture itself comes from different places:
//! * Monado (our fork): `SIGUSR2` makes it write what the left eye sees, with the overlays;
//! * SteamVR: `IVRScreenshots::TakeStereoScreenshot` writes both eyes of the game.
//!
//! The idea and the gesture are from VRHandsFrame by Eureka Works; the code and the look are our own.
//! Created with Claude (AI).

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use glam::{Affine3A, Quat, Vec3, Vec3A, vec2};
use image::{ColorType, ImageFormat, ImageReader};
use wgui::{
    components::button::ComponentButton,
    event::EventCallback,
    i18n::Translation,
    parser::Fetchable,
    widget::EventResult,
};
use wlx_common::{
    config_io::write_atomic,
    hand_frame::{self, AimEye, Corners, Detector, Eye, Frame, Hand, Mode, Phase, Rgb, SCALE_RANGE, uses_watch},
    overlays::ToastTopic,
    windowing::{OverlayWindowState, Positioning},
};

use crate::{
    backend::{
        input::{Pulse, pulse},
        task::{ModifyPanelCommand, ModifyPanelTask, OverlayTask, SpawnPos, TaskType},
    },
    gui::panel::{
        GuiPanel, NewGuiPanelParams, OnCustomAttribFunc, apply_custom_command,
        button::{BUTTON_EVENT_SUFFIX, BUTTON_EVENTS},
        fixed_scale::FixedScale,
        widget_or_component,
    },
    overlays::{
        toast::{self, TOAST_NAME, Toast},
        watch::WATCH_NAME,
    },
    state::AppState,
    windowing::{
        OverlaySelector, PIXELS_TO_METERS, Z_ORDER_HELP,
        backend::OverlayEventData,
        manager::OverlayWindowManager,
        window::{OverlayCategory, OverlayWindowConfig, OverlayWindowData},
        yaw_frame,
    },
};

const HINT_NAME: &str = "hand-frame";
/// Older cards close when there are more (the photos stay on the disk)
const MAX_CARDS: usize = 8;
/// So many frames go by without the outline before the picture is taken: the runtime may still be
/// showing the last few that had it
const HIDDEN_FRAMES: u32 = 4;
/// ... and it needs up to so many to really take it
const CAPTURE_FRAMES: u32 = HIDDEN_FRAMES * 2;
/// The picture has to come within this time
const PICTURE_TIMEOUT: Duration = Duration::from_secs(8);
/// ... and be cut and saved within this. After that the frame can be used again, whatever happened to it
const LONGEST_SHOT: Duration = Duration::from_secs(20);
/// Stick below this does nothing
const DEAD_ZONE: f32 = 0.15;

/// Card: the photo on it is at most this big, pixels
const PHOTO_ON_CARD: (f32, f32) = (860.0, 700.0);
const NARROWEST_CARD: f32 = 660.0;
const CARD_PADDING: f32 = 24.0;
/// Card: 1000 pixels are this long, metres
const CARD_SCALE: f32 = 0.4;
/// The picture sent to the translator: longer side, pixels
const TRANSLATE_SIDE: u32 = 1280;
/// More text than this does not fit on a card
const MOST_TEXT: usize = 1500;
const MOST_LINES: usize = 45;

/// The frame around the picture, for the line drawing of the runtime
#[derive(Clone, Copy)]
pub struct Outline {
    /// top left, then clockwise
    pub corners: [Vec3A; 4],
    /// index of the colour in the `LinePool` of the backend
    pub color: usize,
}

/// Lines of the frame: red = photo, teal = translation, purple = code, white = not ready
const fn color_of(mode: Mode) -> usize {
    match mode {
        Mode::Photo => 4,
        Mode::Translate => 1,
        Mode::Code => 3,
    }
}
const WHITE: usize = 0;

static OWNS_HANDS: AtomicBool = AtomicBool::new(false);
static KEEPS_GRIPS: AtomicBool = AtomicBool::new(false);
static BLOCKS_GAME: AtomicBool = AtomicBool::new(false);
/// SteamVR said no to the screenshot, there is nothing to wait for
static REFUSED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static RT: RefCell<Runtime> = RefCell::new(Runtime::new());
}

/// The hands are in the pose of a frame: their lasers must not touch anything
pub fn owns_hands() -> bool {
    OWNS_HANDS.load(Ordering::Relaxed)
}

/// The next squeeze of the grips is probably for the frame: it must not take a window
pub fn keeps_grips() -> bool {
    KEEPS_GRIPS.load(Ordering::Relaxed)
}

/// The frame is open: triggers, grips and sticks are for it and not for the game
pub fn blocks_game() -> bool {
    BLOCKS_GAME.load(Ordering::Relaxed)
}

/// What to draw in this frame
pub fn outline() -> Option<Outline> {
    RT.with_borrow(|rt| rt.outline)
}

/// The picture is being taken: nothing of ours that is only a helper (the frame, the controller models)
/// may be in it
pub fn taking_picture() -> bool {
    RT.with_borrow(Runtime::taking_picture)
}

/// Once per frame, after the poses of the hands and the eyes are known and before the lasers
pub fn update<O>(mgr: &mut OverlayWindowManager<O>, app: &mut AppState)
where
    O: Default,
{
    RT.with_borrow_mut(|rt| rt.update(mgr, app));
}

/// The button on the watch: for a while both grips are enough, in any pose. Once more = not wanted any more
pub fn toggle_easy(app: &mut AppState) {
    if RT.with_borrow_mut(|rt| rt.detector.toggle_easy(Instant::now())) {
        how_toast().submit(app);
    }
}

fn how_toast() -> Toast {
    Toast::new(
        ToastTopic::System,
        Some(Translation::from_translation_key("HAND_FRAME.TITLE")),
        Translation::from_translation_key("HAND_FRAME.HOW"),
    )
    .with_timeout(5.0)
    .with_tag(HINT_NAME)
}

/// Called by the SteamVR backend when it cannot take the screenshot
#[cfg(feature = "openvr")]
pub fn picture_refused(why: &str) {
    log::error!("SteamVR did not take the screenshot: {why}");
    REFUSED.store(true, Ordering::Relaxed);
}

/// Makes a window invisible for a while; `before` keeps how visible it was
fn hide<O>(mgr: &mut OverlayWindowManager<O>, name: &str, hidden: bool, before: &mut Option<f32>)
where
    O: Default,
{
    if hidden == before.is_some() {
        return;
    }
    let state = mgr
        .lookup(name)
        .and_then(|id| mgr.mut_by_id(id))
        .and_then(|o| o.config.active_state.as_mut());
    // (it may be switched off just now: then it gets its visibility back as soon as it is there again)
    if let Some(state) = state {
        *before = match before.take() {
            None => Some(std::mem::replace(&mut state.alpha, 0.0)),
            Some(alpha) => {
                state.alpha = alpha;
                None
            }
        };
    }
}

/// The watch can be seen and she looks or points at it
fn at_watch<O>(mgr: &mut OverlayWindowManager<O>, app: &AppState, hands: &[Hand; 2]) -> bool
where
    O: Default,
{
    let Some(watch) = mgr.lookup(WATCH_NAME).and_then(|id| mgr.mut_by_id(id)) else {
        return false;
    };
    let (Some(state), Some(meta)) = (&watch.config.active_state, watch.config.backend.frame_meta()) else {
        return false;
    };
    let (w, h) = (meta.extent[0] as f32, meta.extent[1] as f32);
    state.alpha > 0.05
        // (with the buttons folded away the picture is smaller than the window, see `FixedScale`)
        && uses_watch(
            &app.input_state.hmd,
            hands,
            &(state.transform * meta.transform),
            vec2(w, h) / (w.max(h).max(1.0) * 2.0),
        )
}

fn toast(app: &mut AppState, key: &'static str, seconds: f32) {
    Toast::new(
        ToastTopic::System,
        Some(Translation::from_translation_key("HAND_FRAME.TITLE")),
        Translation::from_translation_key(key),
    )
    .with_timeout(seconds)
    .submit(app);
}

/// Something went wrong: `key` is the text for the user, the rest goes to the log
struct Trouble {
    key: &'static str,
    error: anyhow::Error,
}

trait OrTrouble<T> {
    fn or_trouble(self, key: &'static str) -> Result<T, Trouble>;
}

impl<T> OrTrouble<T> for anyhow::Result<T> {
    fn or_trouble(self, key: &'static str) -> Result<T, Trouble> {
        self.map_err(|error| Trouble { key, error })
    }
}

/// From the working threads to the main one
enum Event {
    Picture(NewCard),
    /// the shot for this card did not work out
    NoPicture {
        card: Arc<str>,
        trouble: Trouble,
    },
    /// the answer for a card: text to show, and whether it is worth copying
    Text {
        card: Arc<str>,
        text: Said,
        useful: bool,
    },
    Copied {
        card: Arc<str>,
    },
    Trashed {
        card: Arc<str>,
    },
    Failed(Trouble),
}

/// Text of the program itself, or text from outside
#[derive(Clone)]
enum Said {
    Key(&'static str),
    Raw(String),
}

struct Shot {
    frame: Frame,
    mode: Mode,
}

enum Stage {
    Free,
    /// nothing of the frame is drawn any more, soon the picture can be taken
    Hiding { shot: Shot, frames: u32 },
    /// a thread waits for the picture for this card
    Waiting {
        shot: Shot,
        frames: u32,
        card: Arc<str>,
        since: Instant,
    },
}

struct Card {
    name: Arc<str>,
    /// the whole photo, and whether it is one to keep (in the pictures folder)
    photo: PathBuf,
    kept: bool,
    text: Option<String>,
    link: Option<String>,
    /// the button «translate» has been pressed and there is no answer yet
    translating: bool,
    hidden: Option<f32>,
}

struct Runtime {
    detector: Detector,
    phase: Phase,
    stage: Stage,
    mode: Mode,
    outline: Option<Outline>,
    hint_mode: Option<Mode>,
    scale_changed: bool,
    toast_hidden: Option<f32>,
    cards: VecDeque<Card>,
    count: u32,
    tx: Sender<Event>,
    rx: Receiver<Event>,
}

impl Runtime {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            detector: Detector::default(),
            phase: Phase::Idle,
            stage: Stage::Free,
            mode: Mode::Photo,
            outline: None,
            hint_mode: None,
            scale_changed: false,
            toast_hidden: None,
            cards: VecDeque::new(),
            count: 0,
            tx,
            rx,
        }
    }

    fn update<O>(&mut self, mgr: &mut OverlayWindowManager<O>, app: &mut AppState)
    where
        O: Default,
    {
        while let Ok(event) = self.rx.try_recv() {
            self.on_event(app, event);
        }

        let was_open = matches!(self.phase, Phase::Open(_));
        let hands = [0, 1].map(|i| {
            let p = &app.input_state.pointers[i];
            Hand {
                pose: p.pose,
                tracked: p.tracked && !p.handsfree,
                grip: p.now.grab,
            }
        });
        let at_watch = !was_open && at_watch(mgr, app, &hands);
        self.phase = self.follow_hands(app, &hands, at_watch);
        OWNS_HANDS.store(self.phase.owns_hands(), Ordering::Relaxed);
        KEEPS_GRIPS.store(
            matches!(self.phase, Phase::Posed(_)) || (!at_watch && self.detector.is_easy(Instant::now())),
            Ordering::Relaxed,
        );
        BLOCKS_GAME.store(
            matches!(self.phase, Phase::Open(_) | Phase::Done),
            Ordering::Relaxed,
        );

        self.outline = None;
        let mut hint = None;
        match self.phase {
            Phase::Forming(corners, _) => {
                self.outline = self.frame(app, corners).map(|frame| Outline {
                    corners: frame.corners(),
                    color: WHITE,
                });
            }
            Phase::Open(corners) => {
                if !was_open {
                    self.mode = corners.mode();
                    if self.mode == Mode::Translate && !can_translate(app) {
                        self.mode = Mode::Photo;
                    }
                    pulse(app, 0, Pulse::Toggle);
                    pulse(app, 1, Pulse::Toggle);
                    toast::dismiss(app, HINT_NAME);
                }
                hint = self.open_frame(app, corners);
            }
            _ => {}
        }
        if was_open && self.scale_changed && !matches!(self.phase, Phase::Open(_)) {
            self.scale_changed = false;
            app.session.config_dirty = true;
        }

        self.advance_shot(app);
        self.place_hint(mgr, app, hint);
        self.clear_view(mgr);
    }

    const fn taking_picture(&self) -> bool {
        match self.stage {
            Stage::Hiding { .. } => true,
            Stage::Waiting { frames, .. } => frames <= CAPTURE_FRAMES,
            Stage::Free => false,
        }
    }

    /// Nothing of ours stands in front of what she photographs: the older cards are gone while the frame is
    /// there, a message that has just popped up only while the picture is taken
    fn clear_view<O>(&mut self, mgr: &mut OverlayWindowManager<O>)
    where
        O: Default,
    {
        let taking = self.taking_picture();
        let framing = taking || matches!(self.phase, Phase::Forming(..) | Phase::Open(_));
        for card in &mut self.cards {
            hide(mgr, &card.name, framing, &mut card.hidden);
        }
        hide(mgr, &TOAST_NAME, taking, &mut self.toast_hidden);
    }

    fn follow_hands(&mut self, app: &AppState, hands: &[Hand; 2], at_watch: bool) -> Phase {
        let config = &app.session.config;
        let now = Instant::now();
        let busy = matches!(self.phase, Phase::Open(_) | Phase::Done);
        if app.input_state.eyes.is_none()
            || !(config.hand_frame || busy || self.detector.is_easy(now))
        {
            self.detector.reset();
            return Phase::Idle;
        }
        let free = matches!(self.stage, Stage::Free)
            && !at_watch
            // (a press can stay unfinished after the trigger is up, when that hand took a window meanwhile)
            && !app
                .input_state
                .pointers
                .iter()
                .any(|p| p.is_grabbing() || (p.is_pressing() && p.now.click))
            && !crate::overlays::room::is_drawing();
        self.detector.update(
            now,
            &app.input_state.hmd,
            hands,
            config.hand_frame_care,
            free,
        )
    }

    /// The frame between the hands as they are now
    fn frame(&self, app: &AppState, corners: Corners) -> Option<Frame> {
        let config = &app.session.config;
        let aim = hand_frame::aim_point(app.input_state.eyes.as_ref()?, config.hand_frame_eye);
        let hands = [0, 1].map(|i| Hand {
            pose: app.input_state.pointers[i].pose,
            tracked: true,
            grip: true,
        });
        Frame::between(
            &app.input_state.hmd,
            aim,
            &hands,
            corners,
            config.hand_frame_scale.clamp(SCALE_RANGE.0, SCALE_RANGE.1),
        )
    }

    /// The frame is open: the triggers and the stick work. Gives the frame that needs a hint.
    fn open_frame(&mut self, app: &mut AppState, corners: Corners) -> Option<Frame> {
        let [left, right] = &app.input_state.pointers;
        let next = left.now.click && !left.before.click;
        let shoot = right.now.click && !right.before.click;
        let stick = right.now.scroll_y;

        if next {
            self.mode = self.mode.next();
            if self.mode == Mode::Translate && !can_translate(app) {
                self.mode = self.mode.next();
            }
            pulse(app, 0, Pulse::Click);
        }
        if stick.abs() > DEAD_ZONE {
            let config = &mut app.session.config;
            let faster = (stick * 1.2 * app.delta_time).exp();
            config.hand_frame_scale = (config.hand_frame_scale * faster).clamp(SCALE_RANGE.0, SCALE_RANGE.1);
            self.scale_changed = true;
        }

        let frame = self.frame(app, corners)?;
        if shoot {
            pulse(app, 1, Pulse::DoubleClick);
            self.detector.finish();
            self.stage = Stage::Hiding {
                shot: Shot {
                    frame,
                    mode: self.mode,
                },
                frames: 0,
            };
            return None;
        }
        self.outline = Some(Outline {
            corners: frame.corners(),
            color: color_of(self.mode),
        });
        Some(frame)
    }

    /// Hide everything → take the picture → a white frame until it is ready
    fn advance_shot(&mut self, app: &mut AppState) {
        self.stage = match std::mem::replace(&mut self.stage, Stage::Free) {
            Stage::Hiding { shot, frames } if frames < HIDDEN_FRAMES => Stage::Hiding {
                shot,
                frames: frames + 1,
            },
            Stage::Hiding { shot, .. } => match self.take_picture(app, &shot) {
                Ok(card) => {
                    app.audio_sample_player
                        .play_sample(&mut app.audio_system, "shutter");
                    Stage::Waiting {
                        shot,
                        frames: 0,
                        card,
                        since: Instant::now(),
                    }
                }
                Err(trouble) => {
                    self.on_event(app, Event::Failed(trouble));
                    Stage::Free
                }
            },
            Stage::Waiting { card, since, .. } if since.elapsed() > LONGEST_SHOT => {
                self.on_event(
                    app,
                    Event::Failed(Trouble {
                        key: "HAND_FRAME.NO_PICTURE",
                        error: anyhow::anyhow!("{card}: nothing for {LONGEST_SHOT:?}"),
                    }),
                );
                Stage::Free
            }
            Stage::Waiting {
                shot,
                frames,
                card,
                since,
            } => {
                if frames > CAPTURE_FRAMES {
                    self.outline = Some(Outline {
                        corners: shot.frame.corners(),
                        color: WHITE,
                    });
                }
                Stage::Waiting {
                    shot,
                    frames: frames.saturating_add(1),
                    card,
                    since,
                }
            }
            Stage::Free => Stage::Free,
        };
    }

    /// Gives the name of the card that the picture will be on
    fn take_picture(&mut self, app: &mut AppState, shot: &Shot) -> Result<Arc<str>, Trouble> {
        let config = &app.session.config;
        let eyes = app
            .input_state
            .eyes
            .context("the runtime has not told where the eyes are")
            .or_trouble("HAND_FRAME.NO_PICTURE")?;
        let aim = config.hand_frame_eye;
        let folder = pictures_dir().join(app.wgui_globals.i18n().translate("HAND_FRAME.FOLDER").as_ref());
        self.count += 1;
        let card: Arc<str> = format!("photo-{}", self.count).into();
        let job = Job {
            card: card.clone(),
            source: Source::ask(app, self.count)?,
            eyes,
            aim_eye: aim,
            frame: shot.frame,
            mode: shot.mode,
            folder,
            translator: Translator::from(app),
        };
        let (tx, name) = (self.tx.clone(), card.clone());
        in_background("photo", tx, move |tx| {
            if let Err(trouble) = job.run(tx) {
                let _ = tx.send(Event::NoPicture { card: name, trouble });
            }
            Ok(())
        })?;
        Ok(card)
    }

    /// The wait for this picture is over. False: it had been given up before.
    fn waited_for(&mut self, card: &str) -> bool {
        let ours = matches!(&self.stage, Stage::Waiting { card: c, .. } if **c == *card);
        if ours {
            self.stage = Stage::Free;
        }
        ours
    }

    fn on_event(&mut self, app: &mut AppState, event: Event) {
        match event {
            Event::Picture(new) => {
                self.waited_for(&new.name);
                self.add_card(app, new);
            }
            Event::NoPicture { card, trouble } => {
                if self.waited_for(&card) {
                    self.on_event(app, Event::Failed(trouble));
                } else {
                    log::error!("Hand frame: {card}, too late: {:?}", trouble.error);
                }
            }
            Event::Text { card, text, useful } => {
                let globals = app.wgui_globals.clone();
                let text = match text {
                    Said::Key(key) => globals.i18n().translate(key).to_string(),
                    Said::Raw(text) => text,
                };
                self.card_says(app, &card, text, useful);
            }
            Event::Copied { card } => {
                let done = app.wgui_globals.i18n().translate("HAND_FRAME.COPIED").to_string();
                panel_command(app, &card, "copy_text", ModifyPanelCommand::SetText(done));
            }
            Event::Trashed { card } => self.close(app, &card),
            Event::Failed(Trouble { key, error }) => {
                log::error!("Hand frame: {error:?}");
                toast(app, key, 5.0);
            }
        }
    }

    fn add_card(&mut self, app: &mut AppState, new: NewCard) {
        while self.cards.len() >= MAX_CARDS {
            let Some(oldest) = self.cards.front().map(|c| c.name.clone()) else {
                break;
            };
            self.close(app, &oldest);
        }
        self.cards.push_back(Card {
            name: new.name.clone(),
            photo: new.photo.clone(),
            kept: new.mode == Mode::Photo,
            text: None,
            link: None,
            translating: false,
            hidden: None,
        });
        pulse(app, 1, Pulse::Click);
        if new.mode == Mode::Photo && app.session.config.hand_frame_copy {
            self.on_action(app, &new.name, Action::Copy);
        }
        app.tasks.enqueue(TaskType::Overlay(OverlayTask::Spawn(
            OverlaySelector::Name(new.name.clone()),
            SpawnPos::FixedNoRealign,
            Box::new(move |app| {
                create_card(app, &new)
                    .inspect_err(|e| log::error!("Could not show the photo: {e:?}"))
                    .ok()
            }),
        )));
    }

    fn card_says(&mut self, app: &mut AppState, name: &Arc<str>, text: String, useful: bool) {
        let Some(card) = self.cards.iter_mut().find(|c| c.name == *name) else {
            return; // closed meanwhile
        };
        let text = shortened(text);
        card.translating = false;
        if useful {
            card.link = link_in(&text);
            card.text = Some(text.clone());
        }
        // (a photo can be copied whatever the translator says)
        let (has_link, can_copy) = (card.link.is_some(), useful || card.kept);
        panel_command(app, name, "result", ModifyPanelCommand::SetText(text));
        panel_command(app, name, "result_box", ModifyPanelCommand::SetVisible(true));
        panel_command(app, name, "copy", ModifyPanelCommand::SetVisible(can_copy));
        panel_command(app, name, "open", ModifyPanelCommand::SetVisible(has_link));
    }

    fn on_action(&mut self, app: &mut AppState, name: &Arc<str>, action: Action) {
        // (closing works for any card, also for one that is not in the list any more)
        match action {
            Action::Close => return self.close(app, name),
            Action::CloseAll => {
                let mut names: Vec<_> = self.cards.iter().map(|c| c.name.clone()).collect();
                if !names.contains(name) {
                    names.push(name.clone());
                }
                return names.iter().for_each(|name| self.close(app, name));
            }
            _ => {}
        }
        let Some(card) = self.cards.iter_mut().find(|c| c.name == *name) else {
            return;
        };
        if action == Action::Translate && std::mem::replace(&mut card.translating, true) {
            return; // it is working on it
        }
        let (photo, text) = (card.photo.clone(), card.text.clone());
        let card = name.clone();
        let tx = self.tx.clone();
        let started = match action {
            Action::Close | Action::CloseAll => return,
            Action::Copy => in_background("copy", tx, move |tx| {
                copy(text.as_deref(), &photo).or_trouble("HAND_FRAME.NOT_COPIED")?;
                let _ = tx.send(Event::Copied { card });
                Ok(())
            }),
            Action::Trash => in_background("trash", tx, move |tx| {
                trash(&photo).or_trouble("HAND_FRAME.NOT_TRASHED")?;
                let _ = tx.send(Event::Trashed { card });
                Ok(())
            }),
            Action::Open => {
                let Some(link) = self.cards.iter().find_map(|c| (c.name == *name).then(|| c.link.clone())?) else {
                    return;
                };
                toast(app, "HAND_FRAME.OPENED", 3.0);
                in_background("open", tx, move |_| {
                    run(Command::new("xdg-open").arg(link)).or_trouble("HAND_FRAME.NOT_OPENED")
                })
            }
            Action::Translate => {
                let translator = Translator::from(app);
                let wait = app.wgui_globals.i18n().translate("HAND_FRAME.WAIT").to_string();
                // (the button stays: she can ask again, and the others do not move under her laser)
                panel_command(app, name, "result", ModifyPanelCommand::SetText(wait));
                panel_command(app, name, "result_box", ModifyPanelCommand::SetVisible(true));
                in_background("translate", tx, move |tx| {
                    match load_rgb(&photo) {
                        Ok(image) => translator.answer(&image, card, tx),
                        Err(e) => {
                            log::error!("Hand frame: {}: {e:?}", photo.display());
                            let _ = tx.send(Event::Text {
                                card,
                                text: Said::Key("HAND_FRAME.NO_PICTURE"),
                                useful: false,
                            });
                        }
                    }
                    Ok(())
                })
            }
        };
        if let Err(trouble) = started {
            self.on_event(app, Event::Failed(trouble));
        }
    }

    fn close(&mut self, app: &mut AppState, name: &Arc<str>) {
        self.cards.retain(|c| {
            if c.name != *name {
                return true;
            }
            if !c.kept {
                let _ = fs::remove_file(&c.photo);
            }
            false
        });
        app.tasks
            .enqueue(TaskType::Overlay(OverlayTask::Drop(OverlaySelector::Name(name.clone()))));
    }

    /// The hint goes under the frame; without a frame it is hidden
    fn place_hint<O>(&mut self, mgr: &mut OverlayWindowManager<O>, app: &mut AppState, frame: Option<Frame>)
    where
        O: Default,
    {
        let id = match (mgr.lookup(HINT_NAME), &frame) {
            (Some(id), _) => id,
            (None, None) => return,
            (None, Some(_)) => match create_hint(app) {
                Ok(config) => {
                    self.hint_mode = None;
                    mgr.add(OverlayWindowData::from_config(config), app)
                }
                Err(e) => {
                    log::error!("Could not create the hint of the hand frame: {e:?}");
                    return;
                }
            },
        };
        let Some(hint) = mgr.mut_by_id(id).map(|o| &mut o.config) else {
            return;
        };
        let Some(frame) = frame else {
            if hint.active_state.is_some() {
                hint.deactivate();
            }
            return;
        };
        if hint.active_state.is_none() {
            hint.activate(app, false);
        }
        if self.hint_mode != Some(self.mode) {
            self.hint_mode = Some(self.mode);
            for mode in [Mode::Photo, Mode::Translate, Mode::Code] {
                let _ = hint.backend.notify(
                    app,
                    OverlayEventData::CustomCommand {
                        element: hint_id(mode).into(),
                        command: ModifyPanelCommand::SetVisible(mode == self.mode),
                    },
                );
            }
        }
        let width = hint.default_state.transform.matrix3.x_axis.length();
        if let Some(state) = hint.active_state.as_mut() {
            state.transform = frame.window(width, frame.size.y * 0.5 + HINT_BELOW);
            hint.dirty = true;
        }
    }
}

/// From the lower side of the frame to the middle of the hint, metres
const HINT_BELOW: f32 = 0.045;

const fn hint_id(mode: Mode) -> &'static str {
    match mode {
        Mode::Photo => "mode_photo",
        Mode::Translate => "mode_translate",
        Mode::Code => "mode_code",
    }
}

fn create_hint(app: &mut AppState) -> anyhow::Result<OverlayWindowConfig> {
    let mut panel = GuiPanel::new_from_template(app, "gui/hand-frame.xml", (), NewGuiPanelParams::default())?;
    panel.on_notify = Some(Box::new(|panel, app, event| {
        if let OverlayEventData::CustomCommand { element, command } = event {
            apply_custom_command(panel, app, &element, &command)?;
        }
        Ok(())
    }));
    for mode in [Mode::Translate, Mode::Code] {
        let id = panel.parser_state.get_widget_id(hint_id(mode))?;
        panel.layout.common().alterables.set_widget_visible(id, false);
    }
    panel.update_layout(app)?;
    let width = panel.layout.content_size.max_element() * PIXELS_TO_METERS;

    Ok(OverlayWindowConfig {
        name: HINT_NAME.into(),
        z_order: Z_ORDER_HELP,
        default_state: OverlayWindowState {
            interactable: false,
            grabbable: false,
            positioning: Positioning::Static,
            transform: Affine3A::from_scale(Vec3::splat(width)),
            ..OverlayWindowState::default()
        },
        global: true,
        category: OverlayCategory::Internal,
        ..OverlayWindowConfig::from_backend(Box::new(panel))
    })
}

fn panel_command(app: &mut AppState, overlay: &Arc<str>, element: &str, command: ModifyPanelCommand) {
    app.tasks.enqueue(TaskType::Overlay(OverlayTask::ModifyPanel(ModifyPanelTask {
        overlay: overlay.to_string(),
        element: element.to_string(),
        command,
    })));
}

// ---------------------------------------------------------------------------------------------- the card

/// The buttons on a card (`_press="::PhotoCard <name>"` in gui/photo-card.xml)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Copy,
    Translate,
    Open,
    Trash,
    Close,
    CloseAll,
}

impl Action {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "copy" => Self::Copy,
            "translate" => Self::Translate,
            "open" => Self::Open,
            "trash" => Self::Trash,
            "close" => Self::Close,
            "close_all" => Self::CloseAll,
            _ => return None,
        })
    }
}

/// Everything the main thread needs to show the result
#[derive(Clone)]
struct NewCard {
    name: Arc<str>,
    mode: Mode,
    frame: Frame,
    photo: PathBuf,
    /// a small copy for the card and its size in pixels
    preview: PathBuf,
    shown: (u32, u32),
    can_translate: bool,
}

struct CardState {
    name: Arc<str>,
}

fn card_buttons() -> OnCustomAttribFunc {
    Box::new(|layout, parser, attribs, _app| {
        let Ok(button) =
            parser.fetch_component_from_widget_id_as::<ComponentButton>(&layout.state, attribs.widget_id)
        else {
            return;
        };
        for (event, kind, test_button, test_duration) in &BUTTON_EVENTS {
            for suffix in BUTTON_EVENT_SUFFIX {
                let Some(action) = attribs.get_value(&format!("{event}{suffix}")) else {
                    break;
                };
                let Some(action) = action
                    .strip_prefix("::PhotoCard ")
                    .and_then(|name| Action::from_name(name.trim()))
                else {
                    continue;
                };
                let button: Rc<ComponentButton> = button.clone();
                let callback: EventCallback<AppState, CardState> =
                    Box::new(move |_common: &mut _, data, app, state| {
                        if !test_button(data) || !test_duration(&button, app) {
                            return Ok(EventResult::Pass);
                        }
                        RT.with_borrow_mut(|rt| rt.on_action(app, &state.name, action));
                        Ok(EventResult::Consumed)
                    });
                layout.add_event_listener(attribs.widget_id, *kind, callback);
            }
        }
    })
}

fn create_card(app: &mut AppState, new: &NewCard) -> anyhow::Result<OverlayWindowConfig> {
    let (width, height) = (new.shown.0 as f32, new.shown.1 as f32);
    let card_width = width.max(NARROWEST_CARD) + CARD_PADDING;
    let extra_vars: HashMap<Rc<str>, Rc<str>> = [
        ("photo", new.preview.to_string_lossy().into_owned()),
        ("photo_width", width.to_string()),
        ("photo_height", height.to_string()),
        ("card_width", card_width.to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (Rc::from(k), Rc::from(v)))
    .collect();

    let mut panel = GuiPanel::new_from_template(
        app,
        "gui/photo-card.xml",
        CardState {
            name: new.name.clone(),
        },
        NewGuiPanelParams {
            on_custom_attrib: Some(card_buttons()),
            extra_vars,
            ..Default::default()
        },
    )?;
    // (the picture is in the memory of the panel now)
    let _ = fs::remove_file(&new.preview);

    panel.on_notify = Some(Box::new(|panel, app, event| {
        if let OverlayEventData::CustomCommand { element, command } = event
            && let Err(e) = apply_custom_command(panel, app, &element, &command)
        {
            log::warn!("Photo card: {element}: {e:?}");
        }
        Ok(())
    }));

    let photo_mode = new.mode == Mode::Photo;
    {
        let ids = ["result_box", "copy", "translate", "open", "trash"]
            .map(|id| widget_or_component(&panel.parser_state, id));
        let [result, copy, translate, open, trash] = ids;
        let alterables = panel.layout.common().alterables;
        alterables.set_widget_visible(result?, !photo_mode);
        alterables.set_widget_visible(copy?, photo_mode);
        alterables.set_widget_visible(translate?, photo_mode && new.can_translate);
        alterables.set_widget_visible(open?, false);
        alterables.set_widget_visible(trash?, photo_mode);
    }
    // the photo stays where the frame was, whatever appears under it
    panel.fixed_scale = Some(FixedScale {
        anchor_id: "photo",
        px_per_unit: 1000.0,
        anchor_y: height * 0.5 / 1000.0,
    });
    panel.update_layout(app)?;

    let place = Affine3A::from_scale_rotation_translation(
        Vec3::splat(CARD_SCALE),
        Quat::from_mat3a(&new.frame.window(1.0, 0.0).matrix3).normalize(),
        new.frame.center.into(),
    );
    Ok(OverlayWindowConfig {
        name: new.name.clone(),
        default_state: OverlayWindowState {
            interactable: true,
            grabbable: true,
            positioning: Positioning::Floating,
            // (a floating window is placed relative to the head)
            transform: yaw_frame(app.input_state.hmd).inverse() * place,
            ..OverlayWindowState::default()
        },
        global: true,
        show_on_spawn: true,
        category: OverlayCategory::Internal,
        ..OverlayWindowConfig::from_backend(Box::new(panel))
    })
}

/// A web address that the text consists of
fn link_in(text: &str) -> Option<String> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    let web = lower.starts_with("https://") || lower.starts_with("http://");
    (web && text.len() > 10 && !text.contains(|c: char| c.is_whitespace() || c.is_control())).then(|| text.to_string())
}

fn shortened(text: String) -> String {
    let long = text.char_indices().nth(MOST_TEXT).map(|(at, _)| at);
    let tall = text.match_indices('\n').nth(MOST_LINES - 1).map(|(at, _)| at);
    match long.into_iter().chain(tall).min() {
        Some(end) => format!("{}…", &text[..end]),
        None => text,
    }
}

// ------------------------------------------------------------------------------- the work in the background

fn in_background(
    name: &str,
    tx: Sender<Event>,
    work: impl FnOnce(&Sender<Event>) -> Result<(), Trouble> + Send + 'static,
) -> Result<(), Trouble> {
    thread::Builder::new()
        .name(format!("frame-{name}"))
        .spawn(move || {
            if let Err(trouble) = work(&tx) {
                let _ = tx.send(Event::Failed(trouble));
            }
        })
        .context("could not start a thread")
        .or_trouble("HAND_FRAME.NO_PICTURE")?;
    Ok(())
}

/// Runs a small program to its end
fn run(command: &mut Command) -> anyhow::Result<()> {
    let status = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("could not start {:?}", command.get_program()))?;
    if !status.success() {
        bail!("{:?}: {status}", command.get_program());
    }
    Ok(())
}

/// The text of the card, or the photo itself
fn copy(text: Option<&str>, photo: &Path) -> anyhow::Result<()> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let mut command = Command::new(if wayland { "wl-copy" } else { "xclip" });
    if !wayland {
        command.args(["-selection", "clipboard"]);
    }
    match text {
        Some(text) => {
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("no program for the clipboard")?;
            child
                .stdin
                .take()
                .context("no input")?
                .write_all(text.as_bytes())?;
            let status = child.wait()?;
            if !status.success() {
                bail!("clipboard: {status}");
            }
            Ok(())
        }
        None => run(command
            .args(if wayland { ["--type", "image/png"] } else { ["-t", "image/png"] })
            .stdin(File::open(photo)?)),
    }
}

/// Into the trash can of the desktop, so it can be brought back
fn trash(photo: &Path) -> anyhow::Result<()> {
    if !photo.exists() {
        return Ok(());
    }
    run(Command::new("gio").arg("trash").arg("--").arg(photo))
}

/// Where the picture of the headset will appear
enum Source {
    /// what the left eye sees
    #[cfg_attr(not(feature = "openxr"), allow(dead_code))]
    LeftEye { file: PathBuf, before: Option<FileMark> },
    /// both eyes side by side, one of these names
    #[cfg_attr(not(feature = "openvr"), allow(dead_code))]
    BothEyes { files: Vec<PathBuf>, extra: Vec<PathBuf> },
}

/// Tells a new file from the one that was there before
type FileMark = (u64, i64, i64, u64);

fn mark(file: &Path) -> Option<FileMark> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(file).ok()?;
    Some((m.ino(), m.mtime(), m.mtime_nsec(), m.size()))
}

impl Source {
    /// Asks the runtime for a picture of this very moment
    fn ask(app: &mut AppState, _count: u32) -> Result<Self, Trouble> {
        if app.feats.xr_backend.is_open_xr() {
            return ask_monado().or_trouble("HAND_FRAME.NOT_SUPPORTED");
        }
        #[cfg(feature = "openvr")]
        {
            REFUSED.store(false, Ordering::Relaxed);
            let dir = scratch_dir().or_trouble("HAND_FRAME.NO_PICTURE")?;
            let names = ["eye", "eyes"].map(|n| dir.join(format!("steamvr-{_count}-{n}")));
            let with_png = |p: &PathBuf| p.with_extension("png");
            let source = Self::BothEyes {
                files: vec![with_png(&names[1]), names[1].clone()],
                extra: vec![with_png(&names[0]), names[0].clone()],
            };
            app.tasks
                .enqueue(TaskType::OpenVR(crate::backend::task::OpenVrTask::Screenshot(names)));
            Ok(source)
        }
        #[cfg(not(feature = "openvr"))]
        Err(Trouble {
            key: "HAND_FRAME.NOT_SUPPORTED",
            error: anyhow::anyhow!("no runtime"),
        })
    }

    /// Waits for the picture. Gives it together with the eye it was seen with.
    fn wait(&self, eyes: &[Eye; 2], aim: AimEye) -> anyhow::Result<(Rgb, Eye)> {
        let until = Instant::now() + PICTURE_TIMEOUT;
        while Instant::now() < until {
            thread::sleep(Duration::from_millis(8));
            match self {
                Self::LeftEye { file, before } => {
                    // (it is renamed into place, so a new file is always a whole one)
                    let now = mark(file);
                    if now.is_some() && now != *before {
                        return Ok((load_rgb(file)?, eyes[0]));
                    }
                }
                Self::BothEyes { files, extra } => {
                    if REFUSED.swap(false, Ordering::Relaxed) {
                        bail!("SteamVR refused");
                    }
                    // (this one grows while it is written: until it can be read it is not ready)
                    let Some(image) = files.iter().find_map(|f| load_rgb(f).ok()) else {
                        continue;
                    };
                    for f in files.iter().chain(extra) {
                        let _ = fs::remove_file(f);
                    }
                    let right = aim == AimEye::Right;
                    return Ok((half(&image, right)?, eyes[usize::from(right)]));
                }
            }
        }
        bail!("no picture within {PICTURE_TIMEOUT:?}");
    }
}

/// The view of one eye out of a side by side picture
fn half(image: &Rgb, right: bool) -> anyhow::Result<Rgb> {
    let width = image.width / 2;
    let from = if right { image.width - width } else { 0 } as usize * 3;
    let row = image.width as usize * 3;
    let mut data = Vec::with_capacity(width as usize * image.height as usize * 3);
    for line in image.data.chunks_exact(row) {
        data.extend_from_slice(&line[from..from + width as usize * 3]);
    }
    Rgb::new(width, image.height, data).context("empty picture")
}

/// The Monado fork writes the view of the left eye when it gets SIGUSR2
fn ask_monado() -> anyhow::Result<Source> {
    let dir = match std::env::var_os("MONADO_CAPTURE_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => runtime_dir()?.join("monado-capture"),
    };
    let pid: libc::pid_t = fs::read_to_string(dir.join("ready"))
        .context("this Monado does not take pictures on request")?
        .trim()
        .parse()
        .context("the file `ready` has no process id")?;
    // a leftover of an old run may name any other program, and this signal would end it
    let exe = fs::read_link(format!("/proc/{pid}/exe")).context("Monado is not running")?;
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    if pid <= 1 || !name.starts_with("monado-service") {
        bail!("process {pid} is {name}, not Monado");
    }
    let file = dir.join("latest.png");
    let before = mark(&file);
    // SAFETY: a plain system call with a checked process id
    if unsafe { libc::kill(pid, libc::SIGUSR2) } != 0 {
        bail!("could not ask Monado: {}", std::io::Error::last_os_error());
    }
    Ok(Source::LeftEye { file, before })
}

fn runtime_dir() -> anyhow::Result<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .context("XDG_RUNTIME_DIR is not set")
}

/// For pictures that nobody keeps: in memory, only for this user, gone after a restart
fn scratch_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = runtime_dir()?.join("wayvr-photos");
    if !dir.is_dir() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// The user's folder for pictures
fn pictures_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(|| home.join(".config"), PathBuf::from);
    fs::read_to_string(config.join("user-dirs.dirs"))
        .ok()
        .and_then(|text| pictures_from(&text, &home))
        .unwrap_or_else(|| home.join("Pictures"))
}

/// `XDG_PICTURES_DIR="$HOME/Картинки"` in user-dirs.dirs
fn pictures_from(user_dirs: &str, home: &Path) -> Option<PathBuf> {
    let value = user_dirs
        .lines()
        .filter_map(|l| l.trim().strip_prefix("XDG_PICTURES_DIR="))
        .next_back()?
        .trim()
        .trim_matches('"');
    let dir = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(value),
    };
    // ("$HOME/" alone means: no such folder)
    (dir.is_absolute() && dir != *home).then_some(dir)
}

fn load_rgb(file: &Path) -> anyhow::Result<Rgb> {
    let image = ImageReader::new(BufReader::new(File::open(file)?))
        .with_guessed_format()?
        .decode()?
        .into_rgb8();
    let (width, height) = image.dimensions();
    Rgb::new(width, height, image.into_raw()).context("empty picture")
}

fn png(image: &Rgb) -> anyhow::Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut out,
        &image.data,
        image.width,
        image.height,
        ColorType::Rgb8,
        ImageFormat::Png,
    )?;
    Ok(out.into_inner())
}

/// `<folder>/2026-12/2026-12-26 03-15-20.png`, with a number if there is one already
fn photo_file(folder: &Path, now: &chrono::NaiveDateTime) -> PathBuf {
    let dir = folder.join(now.format("%Y-%m").to_string());
    let stem = now.format("%Y-%m-%d %H-%M-%S").to_string();
    let mut file = dir.join(format!("{stem}.png"));
    let mut n = 2;
    while file.exists() {
        file = dir.join(format!("{stem} ({n}).png"));
        n += 1;
    }
    file
}

struct Job {
    card: Arc<str>,
    source: Source,
    eyes: [Eye; 2],
    aim_eye: AimEye,
    frame: Frame,
    mode: Mode,
    folder: PathBuf,
    translator: Translator,
}

impl Job {
    fn run(self, tx: &Sender<Event>) -> Result<(), Trouble> {
        let (image, eye) = self
            .source
            .wait(&self.eyes, self.aim_eye)
            .or_trouble("HAND_FRAME.NO_PICTURE")?;
        let aim = hand_frame::aim_point(&self.eyes, self.aim_eye);
        let aspect = self.frame.size.x / self.frame.size.y;
        let photo = hand_frame::quad(&self.frame, aim, &eye)
            .and_then(|corners| hand_frame::crop(&image, &corners, aspect))
            .context("the frame is not in the picture")
            .or_trouble("HAND_FRAME.OUT_OF_VIEW")?;
        drop(image);

        let scratch = scratch_dir().or_trouble("HAND_FRAME.NOT_SAVED")?;
        let file = if self.mode == Mode::Photo {
            photo_file(&self.folder, &chrono::Local::now().naive_local())
        } else {
            scratch.join(format!("{}.png", self.card))
        };
        save(&file, &photo).or_trouble("HAND_FRAME.NOT_SAVED")?;
        if self.mode == Mode::Photo {
            log::info!("Photo {}x{}: {}", photo.width, photo.height, file.display());
        }

        let shown = fit(photo.width, photo.height);
        let preview = scratch.join(format!("{}-small.png", self.card));
        // (finer than the card, so it stays sharp when it is brought closer; but the main thread has to read it
        // within a frame: 7 ms like this, 13 ms if it were twice as fine)
        save(&preview, &photo.shrunk(shown.0.max(shown.1) * 3 / 2)).or_trouble("HAND_FRAME.NOT_SAVED")?;
        let _ = tx.send(Event::Picture(NewCard {
            name: self.card.clone(),
            mode: self.mode,
            frame: self.frame,
            photo: file,
            preview,
            shown,
            can_translate: self.translator.exists(),
        }));

        match self.mode {
            Mode::Photo => {}
            Mode::Code => {
                let codes = read_codes(&photo);
                let _ = tx.send(Event::Text {
                    card: self.card,
                    useful: !codes.is_empty(),
                    text: if codes.is_empty() {
                        Said::Key("HAND_FRAME.NO_CODE")
                    } else {
                        Said::Raw(codes.join("\n"))
                    },
                });
            }
            Mode::Translate => {
                let _ = tx.send(Event::Text {
                    card: self.card.clone(),
                    text: Said::Key("HAND_FRAME.WAIT"),
                    useful: false,
                });
                self.translator.answer(&photo, self.card, tx);
            }
        }
        Ok(())
    }
}

fn save(file: &Path, image: &Rgb) -> anyhow::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    write_atomic(file, &png(image)?).with_context(|| format!("could not write {}", file.display()))
}

/// How big the photo is on the card, pixels
fn fit(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (PHOTO_ON_CARD.0 / w).min(PHOTO_ON_CARD.1 / h);
    (((w * scale).round() as u32).max(1), ((h * scale).round() as u32).max(1))
}

/// All QR codes in the picture
fn read_codes(photo: &Rgb) -> Vec<String> {
    // a code that is very big or very small in pixels is not always found at the first try
    let smaller = (photo.width.max(photo.height) > 900).then(|| photo.shrunk(700));
    for image in std::iter::once(photo).chain(&smaller) {
        let gray = image.gray();
        let width = image.width as usize;
        let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(width, image.height as usize, |x, y| {
            gray[y * width + x]
        });
        let mut found: Vec<String> = Vec::new();
        for grid in prepared.detect_grids() {
            if let Ok((_, content)) = grid.decode()
                && !found.contains(&content)
            {
                found.push(content);
            }
        }
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Reads the text of a picture and translates it: a command of the user, or `ask-helper` with a local model
struct Translator {
    command: Arc<str>,
    language: &'static str,
}

impl Translator {
    fn from(app: &AppState) -> Self {
        Self {
            command: app.session.config.hand_frame_translator.clone(),
            language: language_name(app.wgui_globals.i18n().get_locale().get_matched()),
        }
    }

    fn exists(&self) -> bool {
        !self.command.is_empty() || ask_helper().is_some()
    }

    fn answer(&self, photo: &Rgb, card: Arc<str>, tx: &Sender<Event>) {
        let (text, useful) = match self.translate(photo, &card) {
            Ok(text) => (Said::Raw(text), true),
            Err(e) => {
                log::error!("Hand frame: no translation: {e:?}");
                (Said::Key("HAND_FRAME.NO_TRANSLATION"), false)
            }
        };
        let _ = tx.send(Event::Text { card, text, useful });
    }

    fn translate(&self, photo: &Rgb, card: &str) -> anyhow::Result<String> {
        let file = scratch_dir()?.join(format!("{card}-text.png"));
        save(&file, &photo.shrunk(TRANSLATE_SIDE))?;
        let mut command = if self.command.is_empty() {
            let mut c = Command::new(ask_helper().context("no ask-helper")?);
            c.args(["-m", "qwen35", "-n", "900", "--timeout", "240", "--image"])
                .arg(&file)
                .arg(format!(
                    "Прочитай увесь текст на картинці й переклади його {}. Напиши лише переклад, без пояснень. \
                     Якщо тексту на картинці немає, коротко скажи це.",
                    self.language
                ));
            c
        } else {
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg(format!("{} \"$1\"", self.command))
                .arg("sh")
                .arg(&file);
            c
        };
        let out = command.stdin(Stdio::null()).output().context("could not start the translator");
        let _ = fs::remove_file(&file);
        let out = out?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || text.is_empty() {
            bail!("{}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(text)
    }
}

/// The language of the program, for the request to the model
fn language_name(code: &str) -> &'static str {
    match code.split('_').next().unwrap_or_default() {
        "uk" => "українською",
        "de" => "німецькою (Deutsch)",
        "es" => "іспанською (Español)",
        "it" => "італійською (Italiano)",
        "ja" => "японською (日本語)",
        "pl" => "польською (Polski)",
        "zh" => "спрощеною китайською (简体中文)",
        _ => "англійською (English)",
    }
}

fn can_translate(app: &AppState) -> bool {
    Translator::from(app).exists()
}

/// The program that asks a local model
fn ask_helper() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/bin"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(home)
        .map(|dir| dir.join("ask-helper"))
        .find(|file| file.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_pictures_folder() {
        let home = Path::new("/home/someone");
        let text = "# comment\nXDG_MUSIC_DIR=\"$HOME/Музика\"\nXDG_PICTURES_DIR=\"$HOME/Картинки\"\n";
        assert_eq!(pictures_from(text, home), Some(home.join("Картинки")));
        assert_eq!(
            pictures_from("XDG_PICTURES_DIR=\"/mnt/photos\"", home),
            Some("/mnt/photos".into())
        );
        assert_eq!(pictures_from("XDG_PICTURES_DIR=\"$HOME/\"", home), None);
        assert_eq!(pictures_from("", home), None);
    }

    #[test]
    fn names_never_repeat() {
        let dir = std::env::temp_dir().join(format!("wayvr-frame-test-{}", std::process::id()));
        let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 26)
            .unwrap()
            .and_hms_opt(3, 5, 9)
            .unwrap();
        let first = photo_file(&dir, &now);
        assert!(first.ends_with("2026-12/2026-12-26 03-05-09.png"), "{first:?}");
        let photo = Rgb::new(2, 1, vec![255, 0, 0, 0, 0, 255]).unwrap();
        save(&first, &photo).unwrap();
        assert_eq!(load_rgb(&first).unwrap(), photo);
        let second = photo_file(&dir, &now);
        assert!(second.ends_with("2026-12-26 03-05-09 (2).png"), "{second:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_eye_out_of_two() {
        let both = Rgb::new(4, 2, (0..24).collect()).unwrap();
        assert_eq!(half(&both, false).unwrap().data, [0, 1, 2, 3, 4, 5, 12, 13, 14, 15, 16, 17]);
        assert_eq!(half(&both, true).unwrap().data, [6, 7, 8, 9, 10, 11, 18, 19, 20, 21, 22, 23]);
    }

    #[test]
    fn the_photo_fits_on_the_card() {
        assert_eq!(fit(860, 700), (860, 700));
        assert_eq!(fit(1720, 700), (860, 350));
        assert_eq!(fit(100, 400), (175, 700));
        let (w, h) = fit(3000, 11);
        assert!(w == 860 && h >= 1);
    }

    #[test]
    fn only_a_web_address_is_a_link() {
        assert!(link_in("https://vrchat.com/home").is_some());
        assert!(link_in(" HTTP://example.org/a?b=c \n").is_some());
        for text in ["file:///etc/passwd", "javascript:alert(1)", "https://", "see https://a.bc now", "WIFI:S:x;;"] {
            assert!(link_in(text).is_none(), "{text}");
        }
        assert_eq!(shortened("ї".repeat(MOST_TEXT)).chars().count(), MOST_TEXT);
        assert_eq!(shortened("ї".repeat(MOST_TEXT + 9)).chars().count(), MOST_TEXT + 1);
        // a long list: the card would become taller than a window can be
        let menu = shortened("чай\n".repeat(200));
        assert_eq!(menu.lines().count(), MOST_LINES);
        assert!(menu.ends_with("чай…"));
        assert_eq!(shortened("чай\n".repeat(MOST_LINES - 1)), "чай\n".repeat(MOST_LINES - 1));
    }

    #[test]
    fn only_its_own_picture_ends_a_shot() {
        let mut rt = Runtime::new();
        rt.stage = Stage::Waiting {
            shot: Shot {
                frame: Frame {
                    center: Vec3A::ZERO,
                    right: Vec3A::X,
                    up: Vec3A::Y,
                    size: glam::vec2(0.2, 0.1),
                },
                mode: Mode::Photo,
            },
            frames: 0,
            card: "photo-2".into(),
            since: Instant::now(),
        };
        // the one before was given up, its picture comes now
        assert!(!rt.waited_for("photo-1"));
        assert!(matches!(rt.stage, Stage::Waiting { .. }));
        assert!(rt.waited_for("photo-2"));
        assert!(matches!(rt.stage, Stage::Free));
        assert!(!rt.waited_for("photo-2"));
    }

    #[test]
    fn every_button_of_the_card_does_something() {
        let xml = include_str!("../assets/gui/photo-card.xml");
        let mut n = 0;
        for part in xml.split("action=\"").chain(xml.split("::PhotoCard ")).filter(|p| !p.starts_with('<')) {
            let name = part.split('"').next().unwrap();
            if name != "${action}" {
                assert!(Action::from_name(name).is_some(), "{name}");
                n += 1;
            }
        }
        assert_eq!(n, 6);
    }

    /// The picture that Monado would write: the outline of the frame was exactly around the red part
    #[test]
    fn from_the_picture_to_the_photo() {
        use wlx_common::hand_frame::Fov;
        let (w, h) = (400u32, 300u32);
        let red = |x: u32, y: u32| (100..200).contains(&x) && (120..180).contains(&y);
        let data = (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| if red(x, y) { [250, 10, 10] } else { [10, 10, 250] }))
            .collect();
        let image = Rgb::new(w, h, data).unwrap();
        // (what happens when she aims with the other eye is tested next to `quad`)
        let eye = |x: f32| Eye {
            pose: Affine3A::from_translation(Vec3::new(x, 1.6, 0.0)),
            fov: Fov { left: -1.0, right: 1.0, up: 0.75, down: -0.75 },
        };
        let eyes = [eye(-0.032), eye(0.032)];
        let aim = hand_frame::aim_point(&eyes, AimEye::Left);
        // x 100..200 of 400 is -0.5..0 of the tangents, y 120..180 of 300 is 0.15..-0.15
        let frame = Frame {
            center: aim + Vec3A::new(-0.25, 0.0, -1.0) * 0.5,
            right: Vec3A::X,
            up: Vec3A::Y,
            size: glam::vec2(0.25, 0.15),
        };
        let corners = hand_frame::quad(&frame, aim, &eyes[0]).unwrap();
        let photo = hand_frame::crop(&image, &corners, frame.size.x / frame.size.y).unwrap();
        assert_eq!((photo.width, photo.height), (100, 60));
        assert!(photo.data.chunks_exact(3).all(|p| p == [250, 10, 10]));
    }
}
