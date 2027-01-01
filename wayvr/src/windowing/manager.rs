use std::{
    sync::Arc,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use anyhow::Context;
use glam::{Affine3A, Quat, Vec3};
use slotmap::{Key, SecondaryMap, SlotMap};
use wgui::{i18n::Translation, log::LogErr};
use wlx_common::{
    astr_containers::{AStrMap, AStrMapExt},
    config::SerializedWindowSet,
    overlays::{BackendAttrib, BackendAttribValue, ToastTopic},
    windowing::{OverlayWindowState, Positioning},
};

use crate::{
    FRAME_COUNTER,
    backend::task::{CreateOverlayTask, GlobalChange, OverlayTask, SpawnPos, ToggleMode},
    config::save_state,
    overlays::{
        anchor::{create_alltab_help, create_anchor, create_grab_help},
        custom::create_custom,
        dashboard::{DASH_NAME, create_dash_frontend},
        edit::EditWrapperManager,
        keyboard::{KEYBOARD_NAME, create_keyboard},
        passthrough::{PASSTHRU_PREFIX, new_passthru},
        screen::create_screens,
        stridewalk::{STRIDEWALK_NAME, create_stridewalk},
        toast::Toast,
        trackers::{TRACKERS_NAME, create_trackers},
        watch::{WATCH_NAME, create_watch},
    },
    state::AppState,
    windowing::{
        OverlayID, OverlaySelector,
        backend::{OverlayEventData, OverlayMeta},
        set::OverlayWindowSet,
        gaze_frame, still_there, yaw_frame,
        magnet::{self, ScreenMagnet},
        window::{
            OverlayCategory, OverlayWindowConfig, OverlayWindowData, save_transform, scalar_scale,
            spawn_transform_from_parent,
        },
    },
};

pub const MAX_OVERLAY_SETS: usize = 6;
pub const GLOBAL_SET: &str = "global";

/// Layout reset: distance in front of the gaze, width of a screen, angle between neighbouring screens
const RESET_DISTANCE: f32 = 2.0;
const RESET_SCREEN_WIDTH: f32 = 3.0;
const RESET_SCREEN_STEP_DEG: f32 = 45.0;
/// Keyboard when there are no screens: below and in front of the eyes
const RESET_KEYBOARD_ALONE: Vec3 = Vec3::new(0.0, -0.45, -0.8);

pub struct OverlayWindowManager<T> {
    wrappers: EditWrapperManager,
    overlays: SlotMap<OverlayID, OverlayWindowData<T>>,
    sets: Vec<OverlayWindowSet>,
    global_set: OverlayWindowSet,
    /// The set that is currently visible.
    current_set: Option<usize>,
    /// The set that will be restored by show_hide.
    /// Usually the same as current_set, except it keeps its value when current_set is hidden.
    restore_set: usize,
    anchor_local: Affine3A,
    watch_id: OverlayID,
    keyboard_id: OverlayID,
    edit_mode: bool,
    dropped_overlays: VecDeque<OverlayWindowData<T>>,
    initialized: bool,
    /// The layout on the screen is newer than the one on the disk: when to save it
    autosave_at: Option<Instant>,
    /// Overlays she has just hidden: they come back to the same place (this session only)
    hidden_from: HashMap<Arc<str>, HiddenFrom>,
}

impl<T> OverlayWindowManager<T>
where
    T: Default,
{
    pub fn new(app: &mut AppState, headless: bool) -> anyhow::Result<Self> {
        let mut me = Self {
            wrappers: EditWrapperManager::default(),
            overlays: SlotMap::<OverlayID, OverlayWindowData<T>>::with_key(),
            current_set: Some(0),
            restore_set: 0,
            sets: vec![OverlayWindowSet::default()],
            global_set: OverlayWindowSet::default(),
            anchor_local: Affine3A::from_translation(Vec3::NEG_Z),
            watch_id: OverlayID::null(),    // set down below
            keyboard_id: OverlayID::null(), // set down below
            edit_mode: false,
            dropped_overlays: VecDeque::with_capacity(8),
            initialized: false,
            autosave_at: None,
            hidden_from: HashMap::new(),
        };

        if headless {
            log::info!("Running in headless mode; keyboard will be en-US");
        } else {
            // create one window set for each screen.
            // this is the default and would be overwritten by
            // OverlayWindowManager::restore_layout down below
            match create_screens(app) {
                Ok((data, backend)) => {
                    app.feats.desktop_backend = backend;
                    let last_idx = data.screens.len().saturating_sub(1);
                    for (idx, (meta, mut config)) in data.screens.into_iter().enumerate() {
                        config.show_on_spawn = true;
                        me.add(OverlayWindowData::from_config(config), app);

                        if idx < last_idx {
                            me.sets.push(OverlayWindowSet::default());
                            me.switch_to_set(app, Some(me.current_set.unwrap() + 1), false);
                        }
                        app.screens.push(meta);
                    }
                }
                Err(e) => log::error!("Unable to initialize screens: {e:?}"),
            }
        }

        let mut keyboard = OverlayWindowData::from_config(create_keyboard(app)?);
        keyboard.config.show_on_spawn = true;
        me.keyboard_id = me.add(keyboard, app);

        // is this needed?
        me.switch_to_set(app, None, false);

        // copy keyboard to all sets
        let kbd_state = me
            .sets
            .last()
            .and_then(|s| s.overlays.get(me.keyboard_id))
            .unwrap()
            .clone();
        for set in &mut me.sets {
            set.overlays.insert(me.keyboard_id, kbd_state.clone());
        }

        match crate::overlays::tools::create_tools(app) {
            Ok(t) => {
                me.add(OverlayWindowData::from_config(t), app);
            }
            Err(e) => log::warn!("Could not create the clipboard/symbols panel: {e:?}"),
        }

        if let Some(camera) = crate::overlays::camera::create_camera(app) {
            me.add(OverlayWindowData::from_config(camera), app);
        }

        match crate::overlays::room_menu::create_room_menu(app) {
            Ok(t) => {
                me.add(OverlayWindowData::from_config(t), app);
            }
            Err(e) => log::warn!("Could not create the room menu: {e:?}"),
        }

        let anchor = OverlayWindowData::from_config(create_anchor(app)?);
        me.add(anchor, app);

        let watch = OverlayWindowData::from_config(create_watch(app)?);
        me.watch_id = me.add(watch, app);

        let trackers = OverlayWindowData::from_config(create_trackers(app)?);
        me.add(trackers, app);

        let stridewalk = OverlayWindowData::from_config(create_stridewalk(app)?);
        me.add(stridewalk, app);

        let dash_frontend = OverlayWindowData::from_config(create_dash_frontend(app)?);
        me.add(dash_frontend, app);

        let grab_help = OverlayWindowData::from_config(create_grab_help(app)?);
        me.add(grab_help, app);

        let alttab_help = OverlayWindowData::from_config(create_alltab_help(app)?);
        me.add(alttab_help, app);

        let custom_panels = app.session.config.custom_panels.clone();
        for name in custom_panels {
            let Some(panel) = create_custom(app, name) else {
                continue;
            };
            log::info!("Loaded custom panel '{}'", panel.name);
            me.add(OverlayWindowData::from_config(panel), app);
        }

        // mirrors that were open last time come back (their portal tokens are remembered)
        #[cfg(feature = "wayland")]
        if !headless {
            for name in crate::overlays::screen::mirror::saved_mirrors() {
                match crate::overlays::screen::mirror::new_mirror(name.clone(), app) {
                    Ok(mirror) => {
                        me.add(OverlayWindowData::from_config(mirror), app);
                    }
                    Err(e) => log::warn!("Could not restore mirror {name}: {e:?}"),
                }
            }
        }

        // overwrite default layout with saved layout, if exists
        me.restore_layout(app);
        me.overlays_changed(app)?;

        // recreate saved passthru overlays
        let saved_passthrus: Vec<_> = app
            .session
            .config
            .spawn_overlays
            .iter()
            .filter(|name| name.starts_with(PASSTHRU_PREFIX))
            .cloned()
            .collect();
        for name in saved_passthrus {
            if me.lookup(&name).is_none() {
                let mut config = new_passthru(name.clone(), app);
                config.show_on_spawn = me.global_set.hidden_overlays.arc_get(&name).is_none();

                me.add_with_spawn_pos(
                    OverlayWindowData::from_config(config),
                    app,
                    SpawnPos::FixedNoRealign,
                );
            }
        }

        for id in [me.watch_id, me.keyboard_id] {
            for ev in [
                OverlayEventData::NumSetsChanged(me.sets.len()),
                OverlayEventData::EditModeChanged(false),
                OverlayEventData::DevicesChanged,
            ] {
                me.mut_by_id(id).unwrap().config.backend.notify(app, ev)?;
            }
        }

        me.initialized = true;

        Ok(me)
    }

    #[allow(clippy::too_many_lines)]
    pub fn handle_task(&mut self, app: &mut AppState, task: OverlayTask) -> anyhow::Result<()> {
        if matches!(
            task,
            OverlayTask::ToggleSet(_)
                | OverlayTask::SwitchSet(_)
                | OverlayTask::AddSet
                | OverlayTask::DeleteActiveSet
                | OverlayTask::ResetOverlay(_)
                | OverlayTask::ResetLayout
        ) {
            self.layout_touched();
        }
        match task {
            OverlayTask::ShowHide => self.show_hide(app),
            OverlayTask::ToggleSet(set) => {
                self.switch_or_toggle_set(app, set);
            }
            OverlayTask::SwitchSet(maybe_set) => {
                self.switch_to_set(app, maybe_set, false);
            }
            OverlayTask::ResetOverlay(sel) => {
                if let Some(o) = self.mut_by_selector(&sel) {
                    let was_active = o.config.is_active();
                    o.config.activate(app, true);
                    if !was_active {
                        self.visible_overlays_changed(app)?;
                    }
                }
            }
            OverlayTask::ResetLayout => self.reset_layout(app)?,
            OverlayTask::ResizeOverlay(sel, size) => {
                let Some(id) = self.id_by_selector(&sel) else {
                    log::warn!("Overlay not found for task: {sel:?}");
                    return Ok(());
                };

                let o = &mut self.overlays[id];

                o.config
                    .backend
                    .notify(app, OverlayEventData::ResizeRequest(size))?;
            }
            OverlayTask::ToggleOverlay(sel, mode) => {
                let Some(id) = self.id_by_selector(&sel) else {
                    log::warn!("Overlay not found for task: {sel:?}");
                    return Ok(());
                };

                crate::backend::input::pulse_last_hand(app, crate::backend::input::Pulse::Toggle);
                if id == self.watch_id {
                    // its place may have changed while it was hidden
                    crate::overlays::watch::look_changed();
                }
                let o = &mut self.overlays[id];

                match mode {
                    ToggleMode::EnsureOn if o.config.is_active() => return Ok(()),
                    ToggleMode::EnsureOff if !o.config.is_active() => return Ok(()),
                    _ => {}
                }

                let parent_set = if o.config.global {
                    &mut self.global_set
                } else {
                    &mut self.sets[self.restore_set]
                };

                if let Some(active_state) = o.config.active_state.take() {
                    log::debug!("{}: toggle off", o.config.name);

                    self.hidden_from.insert(
                        o.config.name.clone(),
                        HiddenFrom {
                            head: app.input_state.hmd,
                            transform: active_state.transform,
                        },
                    );
                    parent_set
                        .hidden_overlays
                        .arc_set(o.config.name.clone(), active_state);
                } else if let Some(state) = parent_set.hidden_overlays.arc_rm(&o.config.name) {
                    let o = &mut self.overlays[id];
                    log::debug!("{}: toggle on", o.config.name);
                    o.config.dirty = true;
                    // switched off and on again from about the same spot: exactly the same place and size
                    let same_place = matches!(state.positioning, Positioning::Floating)
                        && self.hidden_from.remove(&o.config.name).is_some_and(|h| {
                            h.transform == state.transform
                                && still_there(&h.head, &app.input_state.hmd, &h.transform)
                        });
                    o.config.active_state = Some(state);
                    if !same_place {
                        o.config.reset(app, false);
                    }
                } else {
                    // no saved state
                    o.config.activate(app, true);
                }
                self.layout_touched();
                self.visible_overlays_changed(app)?;
            }
            OverlayTask::ToggleEditMode => {
                self.set_edit_mode(!self.edit_mode, app)?;
            }
            OverlayTask::ToggleDashboard => {
                if let Some(overlay) =
                    self.mut_by_selector(&OverlaySelector::Name(DASH_NAME.into()))
                {
                    if overlay.config.active_state.is_none() {
                        overlay.config.activate(app, true);
                    } else {
                        overlay.config.deactivate();
                    }
                    self.visible_overlays_changed(app)?;
                }
            }
            OverlayTask::AddSet => {
                let new_idx = self.sets.len();
                if new_idx >= MAX_OVERLAY_SETS {
                    Toast::new(
                        ToastTopic::System,
                        Some(Translation::from_translation_key("TOAST.CANNOT_ADD_SET")),
                        Translation::from_translation_key("TOAST.MAXIMUM_SETS_REACHED"),
                    )
                    .with_timeout(5.)
                    .with_sound(true)
                    .submit(app);
                    return Ok(());
                }
                self.sets.push(OverlayWindowSet::default());
                self.switch_to_set(app, Some(new_idx), false);
                self.overlays[self.keyboard_id].config.activate(app, true);
                self.sets_changed(app);
                self.visible_overlays_changed(app)?;
            }
            OverlayTask::DeleteActiveSet => {
                let Some(set) = self.current_set else {
                    Toast::new(
                        ToastTopic::System,
                        Some(Translation::from_translation_key("TOAST.CANNOT_REMOVE_SET")),
                        Translation::from_translation_key("TOAST.NO_SET_SELECTED"),
                    )
                    .with_timeout(5.)
                    .with_sound(true)
                    .submit(app);
                    return Ok(());
                };

                if self.sets.len() <= 1 {
                    Toast::new(
                        ToastTopic::System,
                        Some(Translation::from_translation_key("TOAST.CANNOT_REMOVE_SET")),
                        Translation::from_translation_key("TOAST.LAST_EXISTING_SET"),
                    )
                    .with_timeout(5.)
                    .with_sound(true)
                    .submit(app);
                    return Ok(());
                }

                self.switch_to_set(app, None, false);
                self.sets.remove(set);
                self.restore_set = 0;
                self.sets_changed(app);
            }
            OverlayTask::GlobalChange(GlobalChange::Settings) => {
                if let Some(watch) = self.mut_by_id(self.watch_id)
                    && app.session.config.enable_watch != watch.config.active_state.is_some()
                {
                    if watch.config.active_state.is_some() {
                        watch.config.deactivate();
                    } else {
                        watch.config.activate(app, true);
                    }
                }

                for o in self.overlays.values_mut() {
                    let _ = o
                        .config
                        .backend
                        .notify(app, OverlayEventData::SettingsChanged)
                        .log_err("Could not notify SettingsChanged");
                }
            }
            OverlayTask::GlobalChange(GlobalChange::Keyboard) => {
                self.overlays_changed(app)?;
                self.sets_changed(app);
            }
            OverlayTask::GlobalChange(GlobalChange::ColorPalette) => {
                {
                    let mut globals = app.wgui_globals.get();
                    globals.palette =
                        wlx_common::palette::load_palette(&app.session.config.color_palette);
                }

                for o in self.overlays.values_mut() {
                    let _ = o
                        .config
                        .backend
                        .notify(app, OverlayEventData::ColorPaletteRefresh);
                }
            }
            OverlayTask::CleanupOverlays(category) => {
                let mut ids_to_remove = vec![];
                for (oid, o) in &self.overlays {
                    if o.config.category == category {
                        continue;
                    }
                    if o.config.active_state.is_some() {
                        continue;
                    }
                    ids_to_remove.push(oid);
                }

                for oid in ids_to_remove {
                    self.remove_by_selector(&OverlaySelector::Id(oid), app);
                }
            }
            OverlayTask::Modify(sel, f) => {
                if let Some(o) = self.mut_by_selector(&sel) {
                    let was_visible = o.config.is_active();
                    f(app, &mut o.config);

                    if was_visible != o.config.is_active() {
                        let _ = self.visible_overlays_changed(app);
                    }
                } else {
                    log::warn!("Overlay not found for task: {sel:?}");
                }
            }
            OverlayTask::Spawn(sel, spawn_pos, f) => {
                self.spawn_overlay(app, sel, spawn_pos, f);
            }
            OverlayTask::Drop(sel) => {
                let (id, name) = match &sel {
                    OverlaySelector::Id(id) => {
                        let id = *id;
                        let name = self.overlays.get(id).map(|o| o.config.name.clone());
                        (Some(id), name)
                    }
                    OverlaySelector::Name(name) => {
                        let id = self.lookup(name);
                        (id, Some(name.clone()))
                    }
                    _ => (None, None),
                };

                if let Some(o) = self.mut_by_selector(&sel)
                    && o.birthframe < FRAME_COUNTER.load(Ordering::Relaxed)
                    && let Some(o) = self.remove_by_selector(&sel, app)
                {
                    log::debug!("Dropping overlay {}", o.config.name);
                    if let (Some(id), Some(name)) = (id, name) {
                        self.remove_saved_state(id, &name);
                    }
                    self.dropped_overlays.push_back(o);
                }
            }
            OverlayTask::ModifyPanel(task) => {
                if let Some(oid) = self.lookup(&task.overlay)
                    && let Some(o) = self.mut_by_id(oid)
                {
                    if !matches!(
                        o.config.category,
                        OverlayCategory::Panel
                            | OverlayCategory::Keyboard
                            | OverlayCategory::Internal
                    ) {
                        log::warn!(
                            "Received command for '{}', but this overlay does not support commands",
                            task.overlay
                        );
                        return Ok(());
                    }

                    o.config.backend.notify(
                        app,
                        OverlayEventData::CustomCommand {
                            element: task.element,
                            command: task.command,
                        },
                    )?;
                }
            }
        }
        Ok(())
    }

    fn spawn_overlay(
        &mut self,
        app: &mut AppState,
        sel: OverlaySelector,
        spawn_pos: SpawnPos,
        f: Box<CreateOverlayTask>,
    ) {
        let None = self.mut_by_selector(&sel) else {
            log::debug!("Could not spawn {sel:?}: exists");
            return;
        };

        let Some(overlay_config) = f(app) else {
            log::debug!("Could not spawn {sel:?}: empty config");
            return;
        };

        self.add_with_spawn_pos(
            OverlayWindowData {
                birthframe: FRAME_COUNTER.load(Ordering::Relaxed),
                ..OverlayWindowData::from_config(overlay_config)
            },
            app,
            spawn_pos,
        );
    }
}

/// How long after the last change the layout is saved
const AUTOSAVE_DELAY: Duration = Duration::from_secs(2);

/// Only what she arranged herself is saved: not messages, hints, the walls of the room or open settings
fn belongs_to_layout(o: &OverlayWindowConfig) -> bool {
    match o.category {
        OverlayCategory::Dashboard => false,
        OverlayCategory::Internal => [WATCH_NAME, TRACKERS_NAME, STRIDEWALK_NAME].contains(&o.name.as_ref()),
        _ => true,
    }
}

/// Where an overlay was, and where she was, at the moment she hid it
struct HiddenFrom {
    head: Affine3A,
    transform: Affine3A,
}

const SAVED_ATTRIBS: &[BackendAttrib] = &[
    BackendAttrib::Stereo,
    BackendAttrib::StereoFullFrame,
    BackendAttrib::MouseTransform,
    BackendAttrib::WindowSize,
];

impl<T> OverlayWindowManager<T> {
    pub fn pop_dropped(&mut self) -> Option<OverlayWindowData<T>> {
        self.dropped_overlays.pop_front()
    }

    fn remove_saved_state(&mut self, id: OverlayID, name: &str) {
        for set in &mut self.sets {
            set.overlays.retain(|k, _| k != id);
            set.inactive_overlays.arc_rm(name);
            set.hidden_overlays.arc_rm(name);
        }
        self.global_set.inactive_overlays.arc_rm(name);
        self.global_set.hidden_overlays.arc_rm(name);
    }

    /// Something was moved, shown or hidden: the layout goes to the disk a moment later
    pub fn layout_touched(&mut self) {
        if self.initialized {
            self.autosave_at = Some(Instant::now() + AUTOSAVE_DELAY);
        }
    }

    /// Her layout survives a crash or a killed VR session: it does not wait for a clean exit
    fn autosave(&mut self, app: &mut AppState) {
        // edit mode wraps the windows and saves when it is left; a window in the hand is not placed yet
        if self.edit_mode
            || self.autosave_at.is_none_or(|t| Instant::now() < t)
            // (a controller that was switched off meanwhile would keep it "in the hand" for ever)
            || app.input_state.pointers.iter().any(|p| p.tracked && p.is_grabbing())
        {
            return;
        }
        self.persist_layout(app);
        if let Err(e) = save_state(&app.session.config) {
            log::error!("Could not save the layout: {e:?}");
        }
    }

    /// Copies the layout into the config. Nothing changes on the screen.
    pub fn persist_layout(&mut self, app: &mut AppState) {
        self.autosave_at = None;
        app.session.config.spawn_overlays.clear();
        app.session.config.sets.clear();
        app.session.config.sets.reserve(self.sets.len());
        app.session.config.last_set = self.restore_set as _;

        for (idx, set) in self.sets.iter().enumerate() {
            let mut overlays: HashMap<_, _> = set
                .overlays
                .iter()
                .filter_map(|(k, v)| {
                    let n = self.overlays.get(k).map(|o| o.config.name.clone())?;
                    Some((n, v.clone()))
                })
                .collect();

            // the set that is on the screen: its overlays are live
            if self.current_set == Some(idx) {
                for o in self.overlays.values() {
                    if let Some(state) = &o.config.active_state
                        && !o.config.global
                        && belongs_to_layout(&o.config)
                    {
                        overlays.insert(o.config.name.clone(), state.clone());
                    }
                }
            }

            // overlays that we haven't seen since startup (e.g. wayvr apps)
            for (k, o) in &set.inactive_overlays {
                if !overlays.contains_key(k) {
                    overlays.insert(k.clone(), o.clone());
                }
            }

            let hidden_overlays: HashMap<_, _> = set
                .hidden_overlays
                .iter()
                .filter(|(k, _)| !overlays.contains_key(k.as_ref()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            let serialized = SerializedWindowSet {
                name: set.name.clone(),
                overlays,
                hidden_overlays,
            };
            app.session.config.sets.push(serialized);
        }

        for o in self.overlays.values() {
            if matches!(o.config.category, OverlayCategory::Passthru) {
                app.session
                    .config
                    .spawn_overlays
                    .push(o.config.name.clone());
            }
        }

        // serialize global set into `sets` with key GLOBAL_SET
        // overlays: active states + inactive states; hidden_overlays: explicitly toggled off
        let mut global_overlays: HashMap<_, _> =
            self.global_set.inactive_overlays.iter().cloned().collect();
        for o in self.overlays.values() {
            if o.config.global
                && belongs_to_layout(&o.config)
                && let Some(state) = &o.config.active_state
            {
                global_overlays.insert(o.config.name.clone(), state.clone());
            }
        }
        let global_hidden: HashMap<_, _> = self
            .global_set
            .hidden_overlays
            .iter()
            .filter(|(k, _)| !global_overlays.contains_key(k.as_ref()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        app.session.config.sets.push(SerializedWindowSet {
            name: GLOBAL_SET.into(),
            overlays: global_overlays,
            hidden_overlays: global_hidden,
        });

        // BackendAttrib
        for o in self.overlays.values() {
            let attrs: Vec<_> = SAVED_ATTRIBS
                .iter()
                .filter_map(|a| o.config.backend.get_attrib(*a))
                .filter(|val| !val.is_default())
                .collect();
            if !attrs.is_empty() {
                app.session
                    .config
                    .attribs
                    .arc_set(o.config.name.clone(), attrs);
            }
        }
    }

    pub fn restore_layout(&mut self, app: &mut AppState) {
        if app.session.config.sets.is_empty() {
            // keep defaults
            return;
        }

        // One-time clean-up of old layouts: their offsets were stored in a tilted frame and many
        // overlays were "Anchored" (followed the old anchor). Everything now opens in front of her
        // and stays where it is put; her own moves are saved again from now on.
        let marker = wlx_common::config_io::get_config_root().join("layout-placement-v2");
        if !marker.exists() {
            for s in &mut app.session.config.sets {
                for o in s.overlays.values_mut().chain(s.hidden_overlays.values_mut()) {
                    if matches!(o.positioning, Positioning::Anchored) {
                        o.positioning = Positioning::Floating;
                    }
                    o.saved_transform = None;
                }
            }
            let _ = std::fs::write(&marker, b"saved placements were reset once\n");
            log::info!("Saved overlay placements reset (layout-placement-v2)");
        }

        // only safe to load when current_set is None
        if self.current_set.is_some() {
            self.switch_to_set(app, None, false);
        }

        self.sets.clear();
        self.sets.reserve(app.session.config.sets.len());

        for (i, s) in app.session.config.sets.iter().enumerate() {
            if s.name.as_ref() == GLOBAL_SET {
                continue;
            }

            let mut overlays = SecondaryMap::new();
            let mut inactive_overlays = AStrMap::new();

            for (name, o) in &s.overlays {
                if let Some(id) = self.lookup(name) {
                    log::debug!("set {i}: loaded state for {name}");
                    overlays.insert(id, o.clone());
                } else {
                    log::debug!(
                        "set {i} has saved state for {name} which doesn't exist. will apply state once added."
                    );
                    inactive_overlays.arc_set(name.clone(), o.clone());
                }
            }

            let hidden_overlays: AStrMap<_> = s
                .hidden_overlays
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            self.sets.push(OverlayWindowSet {
                name: s.name.clone(),
                overlays,
                inactive_overlays,
                hidden_overlays,
            });
        }

        if self.sets.is_empty() {
            log::warn!("The saved layout has no sets, starting with an empty one");
            self.sets.push(OverlayWindowSet::default());
        }

        // global overlays: prefer `sets` with key GLOBAL_SET, fall back to legacy `global_set`
        if let Some(global_s) = app
            .session
            .config
            .sets
            .iter()
            .find(|s| s.name.as_ref() == GLOBAL_SET)
        {
            let global_s = global_s.clone();
            let mut overlays = SecondaryMap::new();
            let mut inactive_overlays = AStrMap::new();

            for (name, o) in &global_s.overlays {
                if let Some(id) = self.lookup(name) {
                    log::debug!("global set: loaded state for {name}");
                    overlays.insert(id, o.clone());
                    if let Some(ov) = self.mut_by_id(id)
                        && ov.config.active_state.is_some()
                    {
                        ov.config.global = true;
                        ov.config.active_state = Some(o.clone());
                        ov.config.reset(app, false);
                    }
                } else {
                    log::debug!(
                        "global set has saved state for {name} which doesn't exist. will apply state once added."
                    );
                    inactive_overlays.arc_set(name.clone(), o.clone());
                }
            }

            let hidden_overlays: AStrMap<_> = global_s
                .hidden_overlays
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            self.global_set.overlays = overlays;
            self.global_set.inactive_overlays = inactive_overlays;
            self.global_set.hidden_overlays = hidden_overlays;
        } else {
            for (name, ows) in app.session.config.global_set.clone() {
                let mut ows = ows.clone();

                // fix angle_fade missing on watch if loading older state
                if name.as_ref() == WATCH_NAME {
                    ows.angle_fade = true;
                }

                if let Some(oid) = self.lookup(&name)
                    && let Some(o) = self.mut_by_id(oid)
                    && o.config.active_state.is_some()
                {
                    o.config.global = true;
                    o.config.active_state = Some(ows);
                    o.config.reset(app, false);
                    log::debug!("global set: loaded state for {name}");
                } else {
                    log::debug!(
                        "global set has saved state for {name} which doesn't exist or is inactive. will apply state once added."
                    );
                    self.global_set.inactive_overlays.arc_set(name.clone(), ows);
                }
            }
        }

        for (name, attribs) in &app.session.config.attribs.clone() {
            let Some(oid) = self.lookup(name) else {
                continue;
            };
            let Some(o) = self.mut_by_id(oid) else {
                continue;
            };

            for value in attribs {
                o.config.backend.set_attrib(app, value.clone());
            }
        }

        self.restore_set = (app.session.config.last_set as usize).min(self.sets.len() - 1);
    }

    pub const fn get_edit_mode(&self) -> bool {
        self.edit_mode
    }

    pub const fn get_current_set(&self) -> Option<usize> {
        self.current_set
    }

    pub const fn get_total_sets(&self) -> usize {
        self.sets.len()
    }

    pub fn list_overlays(&self, visible: bool, hidden: bool) -> Vec<String> {
        let current = self
            .current_set
            .unwrap_or(self.restore_set)
            .min(self.sets.len() - 1);
        let mut names = Vec::new();

        for (id, o) in &self.overlays {
            let active = o.config.is_active();

            // non-global overlays saved in another set belong to that set
            if !o.config.global
                && self
                    .sets
                    .iter()
                    .enumerate()
                    .any(|(i, set)| i != current && set.overlays.contains_key(id))
            {
                continue;
            }

            if (active && visible) || (!active && hidden) {
                names.push(o.config.name.to_string());
            }
        }

        names
    }

    pub fn set_edit_mode(&mut self, enabled: bool, app: &mut AppState) -> anyhow::Result<()> {
        let changed = enabled != self.edit_mode;
        self.edit_mode = enabled;

        if changed && let Some(watch) = self.mut_by_id(self.watch_id) {
            // (whether the watch can be grabbed is up to the lock button on it, not to the edit mode)
            watch
                .config
                .backend
                .notify(app, OverlayEventData::EditModeChanged(enabled))?;
        }

        if !enabled {
            for o in self.overlays.values_mut() {
                self.wrappers.unwrap_edit_mode(&mut o.config, app)?;
            }

            if changed {
                self.persist_layout(app);
                if let Err(e) = save_state(&app.session.config) {
                    log::error!("Could not save state: {e:?}");
                }
            }
        }
        Ok(())
    }

    pub fn edit_overlay(&mut self, id: OverlayID, enabled: bool, app: &mut AppState) {
        if !self.edit_mode {
            return;
        }

        let Some(overlay) = self.overlays.get_mut(id) else {
            return;
        };

        if matches!(
            overlay.config.category,
            OverlayCategory::Internal | OverlayCategory::Dashboard
        ) {
            // watch, anchor, toast, dashboard
            return;
        }

        if enabled {
            self.wrappers
                .wrap_edit_mode(id, &mut overlay.config, app)
                .inspect_err(|e| log::error!("{e:?}"))
                .unwrap();
        } else {
            self.wrappers
                .unwrap_edit_mode(&mut overlay.config, app)
                .inspect_err(|e| log::error!("{e:?}"))
                .unwrap();
        }
    }

    pub fn id_by_selector(&self, selector: &OverlaySelector) -> Option<OverlayID> {
        match selector {
            OverlaySelector::Id(id) => Some(*id),
            OverlaySelector::Name(name) => self.lookup(name),
            _ => None,
        }
    }

    pub fn mut_by_selector(
        &mut self,
        selector: &OverlaySelector,
    ) -> Option<&mut OverlayWindowData<T>> {
        self.id_by_selector(selector)
            .and_then(|id| self.mut_by_id(id))
    }

    fn remove_by_selector(
        &mut self,
        selector: &OverlaySelector,
        app: &mut AppState,
    ) -> Option<OverlayWindowData<T>> {
        let id = match selector {
            OverlaySelector::Id(id) => *id,
            OverlaySelector::Name(name) => self.lookup(name)?,
            _ => return None,
        };

        let ret_val = self.overlays.remove(id);
        if let Some(o) = ret_val.as_ref()
            && matches!(o.config.category, OverlayCategory::Mirror)
        {
            crate::overlays::screen::mirror::forget_mirror(&o.config.name, app);
        }
        let internal = ret_val.as_ref().is_some_and(|o| {
            matches!(
                o.config.category,
                OverlayCategory::Internal | OverlayCategory::Keyboard | OverlayCategory::Dashboard
            )
        });

        if !internal && let Err(e) = self.overlays_changed(app) {
            log::error!("Error while removing overlay: {e:?}");
        }

        ret_val
    }

    /// Really removes an overlay right now (not only hides it): it leaves the manager, its saved state is
    /// forgotten and the backend destroys its swapchain a few frames later (`pop_dropped`).
    /// Without a birth-frame check, unlike `OverlayTask::Drop`: for overlays that the caller owns.
    pub fn remove_now(&mut self, id: OverlayID, app: &mut AppState) {
        let Some(name) = self.overlays.get(id).map(|o| o.config.name.clone()) else {
            return;
        };
        if let Some(o) = self.overlays.get_mut(id) {
            o.config.deactivate();
        }
        if let Some(o) = self.remove_by_selector(&OverlaySelector::Id(id), app) {
            self.remove_saved_state(id, &name);
            log::debug!("Removed overlay {}", o.config.name);
            self.dropped_overlays.push_back(o);
        }
    }

    pub fn mut_by_id(&mut self, id: OverlayID) -> Option<&mut OverlayWindowData<T>> {
        self.overlays.get_mut(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (OverlayID, &'_ OverlayWindowData<T>)> {
        self.overlays.iter()
    }

    #[allow(dead_code)]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (OverlayID, &'_ mut OverlayWindowData<T>)> {
        self.overlays.iter_mut()
    }

    pub fn values(&self) -> impl Iterator<Item = &'_ OverlayWindowData<T>> {
        self.overlays.values()
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &'_ mut OverlayWindowData<T>> {
        self.overlays.values_mut()
    }

    pub fn lookup(&self, name: &str) -> Option<OverlayID> {
        self.overlays
            .iter()
            .find(|(_, v)| v.config.name.as_ref() == name)
            .map(|(k, _)| k)
    }

    pub fn add(&mut self, overlay: OverlayWindowData<T>, app: &mut AppState) -> OverlayID {
        self.add_with_spawn_pos(overlay, app, SpawnPos::Fixed)
    }

    fn add_with_spawn_pos(
        &mut self,
        mut overlay: OverlayWindowData<T>,
        app: &mut AppState,
        spawn_pos: SpawnPos,
    ) -> OverlayID {
        while self.lookup(&overlay.config.name).is_some() {
            log::error!(
                "An overlay with name {} already exists. Deduplicating, but things may break!",
                overlay.config.name
            );
            overlay.config.name = format!("{}_2", overlay.config.name).into();
        }

        let name = overlay.config.name.clone();
        let global = overlay.config.global;
        let internal = matches!(overlay.config.category, OverlayCategory::Internal);
        let show_on_spawn = overlay.config.show_on_spawn;

        let oid = self.overlays.insert(overlay);
        let mut shown = false;

        if !global {
            for (i, set) in self.sets.iter_mut().enumerate() {
                let Some(state) = set.inactive_overlays.arc_rm(&name) else {
                    continue;
                };
                if self.current_set == Some(i) {
                    let o = &mut self.overlays[oid];
                    o.config.active_state = Some(state);
                    o.config.reset(app, false);
                    shown = true;
                    log::debug!("loaded state for {name} to active set!");
                } else {
                    set.overlays.insert(oid, state);
                    log::debug!("loaded state for {name} to set {i}");
                }
            }
        } else if let Some(state) = self.global_set.inactive_overlays.arc_rm(&name) {
            let o = &mut self.overlays[oid];
            o.config.active_state = Some(state);
            o.config.reset(app, false);
            shown = true;
            log::debug!("loaded state for {name} from global_set!");
        }

        let saved_attribs = app.session.config.attribs.arc_get(&name).cloned();
        if let Some(attribs) = saved_attribs {
            for value in attribs {
                self.overlays[oid].config.backend.set_attrib(app, value);
            }
        }

        self.overlays[oid]
            .config
            .backend
            .notify(app, OverlayEventData::IdAssigned(oid))
            .unwrap(); // IdAssigned not expected to fail

        if !shown && show_on_spawn {
            log::debug!("activating {name} due to show_on_spawn");
            self.overlays[oid]
                .config
                .activate(app, !spawn_pos.is_fixed_no_realign());
            self.apply_spawn_pos(app, oid, spawn_pos);
        }
        if !internal && let Err(e) = self.overlays_changed(app) {
            log::error!("Error while adding overlay: {e:?}");
        }
        if !internal && let Err(e) = self.visible_overlays_changed(app) {
            log::error!("Error while adding overlay: {e:?}");
        }
        oid
    }

    fn apply_spawn_pos(&mut self, app: &mut AppState, oid: OverlayID, spawn_pos: SpawnPos) {
        match spawn_pos {
            SpawnPos::Fixed | SpawnPos::FixedNoRealign => {}
            SpawnPos::Spread => {
                let Some(parent_id) = self.spread_parent_for(oid) else {
                    return;
                };
                let parent = OverlaySelector::Id(parent_id);
                let _ = self.offset_spawn_from_parent(app, oid, &parent);
            }
            SpawnPos::Parent(parent) => {
                let _ = self.offset_spawn_from_parent(app, oid, &parent);
            }
        }
    }

    // TODO: this just uses the last spawned overlay as parent, can probably do better?
    fn spread_parent_for(&self, oid: OverlayID) -> Option<OverlayID> {
        self.overlays
            .iter()
            .filter(|(id, overlay)| {
                *id != oid
                    && overlay.config.active_state.is_some()
                    && matches!(
                        overlay.config.category,
                        OverlayCategory::Panel | OverlayCategory::WayVR | OverlayCategory::Screen
                    )
            })
            .max_by_key(|(_, overlay)| overlay.birthframe)
            .map(|(id, _)| id)
    }

    fn offset_spawn_from_parent(
        &mut self,
        app: &mut AppState,
        oid: OverlayID,
        parent: &OverlaySelector,
    ) -> Option<()> {
        let parent_id = self.id_by_selector(parent)?;

        if parent_id == oid {
            return None;
        }

        let parent_transform = self
            .overlays
            .get(parent_id)?
            .config
            .active_state
            .as_ref()?
            .transform;

        let overlay = self.overlays.get_mut(oid)?;
        let state = overlay.config.active_state.as_mut()?;

        let child_scale = scalar_scale(&overlay.config.default_state.transform);
        let spawn_transform =
            spawn_transform_from_parent(&parent_transform, &app.input_state.hmd, child_scale);

        state.transform = spawn_transform;
        save_transform(state, app);
        overlay.config.dirty = true;

        Some(())
    }

    pub fn switch_or_toggle_set(&mut self, app: &mut AppState, set: usize) {
        let new_set = if self.current_set.iter().any(|cur| *cur == set) {
            None
        } else {
            Some(set)
        };

        self.switch_to_set(app, new_set, false);
    }

    pub fn switch_to_set(
        &mut self,
        app: &mut AppState,
        new_set: Option<usize>,
        keep_transforms: bool,
    ) {
        if new_set == self.current_set || new_set.is_some_and(|x| x >= self.sets.len()) {
            return;
        }

        if let Some(current_set) = self.current_set.as_ref() {
            let ws = &mut self.sets[*current_set];
            for (id, data) in self.overlays.iter_mut().filter(|(_, d)| !d.config.global) {
                if let Some(state) = data.config.active_state.take() {
                    log::debug!("{}: active_state → ws{}", data.config.name, current_set);
                    ws.overlays.insert(id, state);
                }
            }
        }

        if let Some(new_set) = new_set {
            let mut num_overlays = 0;
            let ws = &mut self.sets[new_set];
            for (id, data) in self.overlays.iter_mut().filter(|(_, d)| !d.config.global) {
                if let Some(state) = ws.overlays.remove(id) {
                    log::debug!("{}: ws{} → active_state", data.config.name, new_set);
                    data.config.active_state = Some(state);
                    if !keep_transforms {
                        data.config.reset(app, false);
                    }
                    if !matches!(
                        data.config.category,
                        OverlayCategory::Internal
                            | OverlayCategory::Keyboard
                            | OverlayCategory::Dashboard
                    ) {
                        num_overlays += 1;
                    }
                }
            }
            ws.overlays.clear();
            self.restore_set = new_set;

            if !self.edit_mode && self.initialized && num_overlays < 1 {
                Toast::new(
                    ToastTopic::System,
                    Some(Translation::from_translation_key("TOAST.EMPTY_SET")),
                    Translation::from_translation_key("TOAST.LETS_ADD_OVERLAYS"),
                )
                .with_timeout(3.)
                .submit(app);
            }
        }
        self.current_set = new_set;

        for id in [self.watch_id, self.keyboard_id] {
            let _ = self.mut_by_id(id).context("Missing overlay").and_then(|o| {
                o.config
                    .backend
                    .notify(app, OverlayEventData::ActiveSetChanged(new_set))
            });

            let _ = self
                .visible_overlays_changed(app)
                .inspect_err(|e| log::error!("VisibleOverlaysChanged: {e:?}"));
        }
    }

    /// The first moment the headset position is known: everything that was placed relative to the head
    /// before that (restored layout at start-up) was put around the stage origin, i.e. on the floor.
    /// Place it again around the real head.
    pub fn place_for_hmd(&mut self, app: &mut AppState) {
        if self.current_set.is_some() {
            let hmd = yaw_frame(app.input_state.hmd);
            app.anchor = hmd * self.anchor_local;
        }
        for o in self.overlays.values_mut() {
            let follows_hand = o
                .config
                .active_state
                .as_ref()
                .is_some_and(|s| matches!(s.positioning, Positioning::FollowHand { .. }));
            if o.config.is_active() && !follows_hand {
                o.config.reset(app, false);
            }
        }
        log::info!("Overlays placed around the headset (first valid head position)");
    }

    pub fn show_hide(&mut self, app: &mut AppState) {
        if self.current_set.is_none() {
            let hmd = yaw_frame(app.input_state.hmd);
            app.anchor = hmd * self.anchor_local;

            self.switch_to_set(app, Some(self.restore_set), false);
        } else {
            self.switch_to_set(app, None, false);
        }

        let _ = self
            .visible_overlays_changed(app)
            .inspect_err(|e| log::error!("VisibleOverlaysChanged: {e:?}"));
    }

    #[allow(clippy::unnecessary_wraps)]
    fn overlays_changed(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        let mut meta = Vec::with_capacity(self.overlays.len());
        for (id, data) in &self.overlays {
            if matches!(data.config.category, OverlayCategory::Internal) {
                continue;
            }
            let icon = if let Some(BackendAttribValue::Icon(icon)) =
                data.config.backend.get_attrib(BackendAttrib::Icon)
            {
                Some(icon)
            } else {
                None
            };

            meta.push(OverlayMeta {
                id,
                name: data.config.name.clone(),
                category: data.config.category,
                visible: data.config.is_active(),
                icon,
            });
        }

        let meta: Rc<[OverlayMeta]> = meta.into();
        for id in [self.watch_id, self.keyboard_id] {
            let _ = self.mut_by_id(id).context("Missing overlay").and_then(|o| {
                o.config
                    .backend
                    .notify(app, OverlayEventData::OverlaysChanged(meta.clone()))
            });
        }

        Ok(())
    }

    /// The tracker panel slides out of the watch where the watch really is (it may be moved or scaled),
    /// not where the default watch would be
    pub fn sync_trackers_to_watch(&mut self) {
        // the "Ходьба на місці" panel slides out at the same place
        self.sync_panel_to_watch(crate::overlays::trackers::TRACKERS_NAME);
        self.sync_panel_to_watch(crate::overlays::stridewalk::STRIDEWALK_NAME);
    }

    fn sync_panel_to_watch(&mut self, panel: &str) {
        let (Some(w), Some(t)) = (self.lookup(WATCH_NAME), self.lookup(panel)) else {
            return;
        };
        // size in meters of an overlay whose longer side is `s` and whose picture is `ext` pixels
        fn world_size(s: f32, ext: [u32; 2]) -> glam::Vec2 {
            let (x, y) = (ext[0].max(1) as f32, ext[1].max(1) as f32);
            if x >= y { glam::Vec2::new(s, s * y / x) } else { glam::Vec2::new(s * x / y, s) }
        }
        let Some(wd) = self.overlays.get_mut(w) else { return };
        let positioning = wd
            .config
            .active_state
            .as_ref()
            .map_or(wd.config.default_state.positioning, |s| s.positioning);
        let cur = wd
            .config
            .active_state
            .as_ref()
            .and_then(|s| s.saved_transform)
            .unwrap_or(wd.config.default_state.transform);
        let Some(wmeta) = wd.config.backend.frame_meta() else { return };
        let Some(td) = self.overlays.get_mut(t) else { return };
        let Some(text) = td.config.backend.frame_meta().map(|m| m.extent) else { return };
        let s = crate::windowing::window::scalar_scale(&cur);
        // the picture of the watch may be smaller than the overlay and not in its middle (`FixedScale`)
        let ww = world_size(s * wmeta.transform.matrix3.x_axis.length(), wmeta.extent);
        let pw = world_size(s, text);
        // right next to the watch's edge on the forearm side (+z of the hand: left of the watch on the left wrist,
        // right of it on the right one), a small gap between. Its height does not depend on whether the buttons
        // of the watch are folded away
        let gap = 0.004;
        let side = if cur.matrix3.x_axis.z > 0.0 { 1.0 } else { -1.0 };
        let dx = side * (ww.x * 0.5 + pw.x * 0.5 + gap) / s + wmeta.transform.translation.x;
        td.config.default_state.transform = cur * glam::Affine3A::from_translation(glam::Vec3::new(dx, 0.0, 0.0));
        // the panel goes to the other wrist together with the watch
        td.config.default_state.positioning = positioning;
        if let Some(st) = td.config.active_state.as_mut() {
            st.saved_transform = None;
            st.positioning = positioning;
        }
    }

    #[allow(clippy::unnecessary_wraps)]
    /// Refreshes the list of screens the keyboard can cling to and moves a docked keyboard with its screen.
    pub fn update_room(&mut self, app: &mut AppState)
    where
        T: Default,
    {
        crate::overlays::room::update(self, app);
        crate::overlays::camera::update(self, app);
        crate::overlays::watch::apply_look(self, app);
        self.autosave(app);
    }

    /// The picture frame between the hands, its hint and the cards with the photos
    pub fn update_hand_frame(&mut self, app: &mut AppState)
    where
        T: Default,
    {
        crate::overlays::hand_frame::update(self, app);
    }

    /// Monitors that appear after start (e.g. the monitor was briefly disconnected
    /// while WayVR was starting) get their screen too. Checked every 3 s while there is no screen, else every 20 s.
    pub fn update_new_screens(&mut self, app: &mut AppState)
    where
        T: Default,
    {
        #[cfg(feature = "wayland")]
        {
            use std::sync::Mutex;
            use std::time::{Duration, Instant};
            static LAST: Mutex<Option<Instant>> = Mutex::new(None);
            if !app.feats.desktop_backend.is_wayland() {
                return;
            }
            {
                let mut last = LAST.lock().unwrap();
                // no screen at all → look often; otherwise only for an extra monitor
                let every = if app.screens.is_empty() { 3 } else { 20 };
                if last.is_some_and(|t| t.elapsed() < Duration::from_secs(every)) {
                    return;
                }
                *last = Some(Instant::now());
            }
            let Some(mut wl) = wlx_capture::wayland::WlxClient::new() else {
                return;
            };
            if wl
                .outputs
                .values()
                .all(|o| app.screens.iter().any(|s| s.name == o.name))
            {
                return;
            }
            match crate::overlays::screen::create_screens_wayland_pub(&mut wl, app) {
                Ok(data) => {
                    for (meta, mut config) in data.screens {
                        log::info!("{}: monitor appeared after start, adding its screen", meta.name);
                        config.show_on_spawn = true;
                        self.add(OverlayWindowData::from_config(config), app);
                        app.screens.push(meta);
                    }
                }
                Err(e) => log::error!("Could not add new screens: {e:?}"),
            }
        }
    }

    pub fn update_magnets(&mut self, app: &mut AppState) {
        app.screen_magnets.clear();
        for (_, o) in &mut self.overlays {
            if o.config.category != OverlayCategory::Screen {
                continue;
            }
            let Some(transform) = o.config.active_state.as_ref().map(|s| s.transform) else {
                continue;
            };
            let width = scalar_scale(&transform);
            let aspect = o
                .config
                .backend
                .frame_meta()
                .map_or(9.0 / 16.0, |m| m.extent[1] as f32 / m.extent[0].max(1) as f32);
            app.screen_magnets.push(ScreenMagnet {
                name: o.config.name.clone(),
                frame: magnet::unscaled(&transform),
                width,
                height: width * aspect,
            });
        }

        let Some(target) = app
            .keyboard_dock
            .as_ref()
            .and_then(|dock| magnet::follow(&app.screen_magnets, dock))
        else {
            return;
        };
        let Some(kbd_id) = self.lookup(KEYBOARD_NAME) else {
            return;
        };
        let o = &mut self.overlays[kbd_id];
        if o.config.pause_movement {
            return; // being dragged right now
        }
        if let Some(state) = o.config.active_state.as_mut()
            && state.transform != target
        {
            state.positioning = Positioning::Floating;
            state.transform = target;
            save_transform(state, app);
            o.config.dirty = true;
        }
    }

    /// Puts the screens (in an arc) and the keyboard (under the middle screen)
    /// where the user is looking, turned like the head on every axis: with the head
    /// tilted (or lying down) the screens tilt the same way, so they read straight.
    /// Hidden screens and a hidden keyboard are moved too but stay hidden:
    /// they show up at the new place when they are turned on.
    fn reset_layout(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        // where she looks: her turn, height and up/down look (never the sideways tilt of the head)
        let gaze = gaze_frame(app.input_state.hmd);
        let yaw = yaw_frame(app.input_state.hmd);
        let level = (-app.input_state.hmd.z_axis).y.abs() < 15f32.to_radians().sin();

        let mut shown: Vec<(OverlayID, Arc<str>)> = Vec::new();
        let mut hidden: Vec<(OverlayID, Arc<str>)> = Vec::new();
        for (id, o) in &self.overlays {
            if o.config.category != OverlayCategory::Screen {
                continue;
            }
            let entry = (id, o.config.name.clone());
            if o.config.is_active() {
                shown.push(entry);
            } else {
                hidden.push(entry);
            }
        }
        shown.sort_by(|a, b| a.1.cmp(&b.1));
        hidden.sort_by(|a, b| a.1.cmp(&b.1));
        if shown.is_empty() {
            // nothing on: arrange the hidden ones as if they were all on
            std::mem::swap(&mut shown, &mut hidden);
        }

        // visible screens are centred; hidden ones continue the arc, right then left
        let half = (shown.len() as f32 - 1.0) / 2.0;
        let mut slots: Vec<(OverlayID, Arc<str>, f32)> = shown
            .iter()
            .enumerate()
            .map(|(i, (id, name))| (*id, name.clone(), i as f32 - half))
            .collect();
        for (j, (id, name)) in hidden.iter().enumerate() {
            let step = half + 1.0 + (j / 2) as f32;
            slots.push((*id, name.clone(), if j % 2 == 0 { step } else { -step }));
        }

        let mut middle: Option<(Arc<str>, Affine3A, f32)> = None; // name, local transform and height of the middle screen
        for (i, (id, name, slot)) in slots.iter().enumerate() {
            let Some(o) = self.overlays.get_mut(*id) else {
                continue;
            };
            let aspect = o
                .config
                .backend
                .frame_meta()
                .map_or(9.0 / 16.0, |m| m.extent[1] as f32 / m.extent[0].max(1) as f32);
            let angle = slot * RESET_SCREEN_STEP_DEG.to_radians();
            let facing = Quat::from_rotation_y(-angle);
            let pos = facing * Vec3::new(0.0, 0.0, -RESET_DISTANCE);
            let (_, base_rot, _) = o.config.default_state.transform.to_scale_rotation_translation();
            let local = Affine3A::from_scale_rotation_translation(
                Vec3::splat(RESET_SCREEN_WIDTH),
                facing * base_rot,
                pos,
            );
            self.place_overlay(app, *id, gaze * local);
            if i == shown.len() / 2 {
                middle = Some((name.clone(), local, RESET_SCREEN_WIDTH * aspect));
            }
        }

        if let Some(kbd_id) = self.lookup(KEYBOARD_NAME) {
            let o = &mut self.overlays[kbd_id];
            let kbd_width = scalar_scale(&o.config.default_state.transform);
            let kbd_height = o
                .config
                .backend
                .frame_meta()
                .map_or(kbd_width * 0.4, |m| kbd_width * m.extent[1] as f32 / m.extent[0].max(1) as f32);
            let tilt = Quat::from_rotation_x(magnet::TILT_DEG.to_radians());
            let mut base = yaw; // the keyboard is in front of her hands: only her turn counts
            let local = match &middle {
                Some((name, screen_local, height)) if level => {
                    base = gaze;
                    // under the middle screen, in its plane
                    let docked = Affine3A::from_scale_rotation_translation(
                        Vec3::splat(kbd_width),
                        tilt,
                        Vec3::new(0.0, magnet::dock_y(*height, kbd_height), 0.02),
                    );
                    app.keyboard_dock = Some(magnet::KeyboardDock {
                        screen: name.clone(),
                        local: docked,
                    });
                    magnet::unscaled(screen_local) * docked
                }
                _ => {
                    // not looking level (or no screen): chest height in front of her, no dock
                    app.keyboard_dock = None;
                    Affine3A::from_scale_rotation_translation(
                        Vec3::splat(kbd_width),
                        tilt,
                        RESET_KEYBOARD_ALONE,
                    )
                }
            };
            self.place_overlay(app, kbd_id, base * local);
        }
        Ok(())
    }

    /// Moves an overlay to `transform` (floating in the world). A hidden overlay is not shown:
    /// its stored state is updated, so it appears there when it is turned on.
    fn place_overlay(&mut self, app: &mut AppState, id: OverlayID, transform: Affine3A) {
        let set_place = |state: &mut OverlayWindowState, app: &mut AppState| {
            state.positioning = Positioning::Floating;
            state.transform = transform;
            save_transform(state, app);
        };

        let o = &mut self.overlays[id];
        if let Some(state) = o.config.active_state.as_mut() {
            set_place(state, app);
            o.config.dirty = true;
            return;
        }

        let name = o.config.name.clone();
        let default_state = o.config.default_state.clone();
        let parent_set = if o.config.global {
            &mut self.global_set
        } else {
            &mut self.sets[self.restore_set]
        };
        let mut state = parent_set.hidden_overlays.arc_rm(&name).unwrap_or(default_state);
        set_place(&mut state, app);
        parent_set.hidden_overlays.arc_set(name.clone(), state);
        self.hidden_from.insert(
            name,
            HiddenFrom {
                head: app.input_state.hmd,
                transform,
            },
        );
    }

    fn visible_overlays_changed(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        let mut vis = Vec::with_capacity(self.overlays.len());

        for (id, data) in &self.overlays {
            if data.config.active_state.is_none()
                || matches!(data.config.category, OverlayCategory::Internal)
            {
                continue;
            }
            vis.push(id);
        }

        let vis: Rc<[OverlayID]> = vis.into();
        for id in [self.watch_id, self.keyboard_id] {
            let _ = self.mut_by_id(id).context("Missing overlay").and_then(|o| {
                o.config
                    .backend
                    .notify(app, OverlayEventData::VisibleOverlaysChanged(vis.clone()))
            });
        }

        Ok(())
    }

    fn sets_changed(&mut self, app: &mut AppState) {
        let len = self.sets.len();
        for id in [self.watch_id, self.keyboard_id] {
            if let Some(o) = self.mut_by_id(id) {
                let _ = o
                    .config
                    .backend
                    .notify(app, OverlayEventData::NumSetsChanged(len))
                    .log_err("Could not notify NumSetsChanged");
            }
        }
    }

    #[allow(clippy::unnecessary_wraps)]
    pub fn devices_changed(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        if let Some(watch) = self.mut_by_id(self.watch_id) {
            let _ = watch
                .config
                .backend
                .notify(app, OverlayEventData::DevicesChanged);
        }

        Ok(())
    }
}
