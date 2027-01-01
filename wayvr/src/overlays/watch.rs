use crate::{
    backend::task::{ModifyPanelCommand, ModifyPanelTask, OverlayTask, TaskType},
    gui::{
        panel::{
            GuiPanel, NewGuiPanelParams, apply_custom_command, device_list::DeviceList,
            fixed_scale::FixedScale, overlay_list::OverlayList, plugins,
        },
        timer::GuiTimer,
    },
    overlays::toast::Toast,
    state::AppState,
    windowing::{
        OverlaySelector, Z_ORDER_WATCH, backend::OverlayEventData, window::OverlayWindowConfig,
    },
};
use std::time::Duration;
use wgui::{
    assets::AssetPathRef,
    components::button::ComponentButton,
    i18n::Translation,
    parser::{Fetchable, ParseDocumentParams, TemplateParams},
};
use wlx_common::{
    common::LeftRight,
    overlays::ToastTopic,
    watch_buttons::{WatchButton, shown_grid},
    watch_place::WatchLook,
    windowing::{OverlayWindowState, Positioning},
};

pub const WATCH_NAME: &str = "watch";

/// The watch is as big as it was when its picture (batteries on two rows, all the buttons) filled its
/// whole height, but now it stays that big when the buttons are folded away. The clock never moves.
const WATCH_FIXED_SCALE: FixedScale = FixedScale {
    anchor_id: "clock_box",
    px_per_unit: 640.0,
    anchor_y: 0.3,
};

static LAST_LOOK: std::sync::Mutex<Option<WatchLook>> = std::sync::Mutex::new(None);

/// Put the watch in its place again, even if no setting changed
pub fn look_changed() {
    *LAST_LOOK.lock().unwrap() = None;
}

/// Puts the watch where the settings («Годинник») and her own hand put it. Works only after a change.
pub fn apply_look<T: Default>(mgr: &mut crate::windowing::manager::OverlayWindowManager<T>, app: &mut AppState) {
    static STARTED: std::sync::Once = std::sync::Once::new();

    let mut look = WatchLook::of(&app.session.config);
    if *LAST_LOOK.lock().unwrap() == Some(look) {
        return;
    }
    let Some(o) = mgr.lookup(WATCH_NAME).and_then(|id| mgr.mut_by_id(id)) else {
        return;
    };

    // Older versions kept the place of a hand-hung watch in the layout file. It was used only while every
    // slider was at its default: take it over once.
    let mut first_start = false;
    let mut taken_over = false;
    STARTED.call_once(|| first_start = true);
    if first_start
        && look.is_default()
        && let Some(state) = o.config.active_state.as_ref()
        && let Positioning::FollowHand { hand, .. } = state.positioning
        && let Some(saved) = state.saved_transform
    {
        look.right = matches!(hand, LeftRight::Right);
        look.place = look.place_for(&saved);
        app.session.config.watch_right_hand = look.right;
        app.session.config.watch_place = look.place;
        taken_over = true;
        log::info!("Watch: kept the place it was hung at in an older version: {:?}", look.place);
    }

    let transform = look.transform();
    let positioning = Positioning::FollowHand { hand: look.hand(), lerp: 1.0 };
    o.config.default_state.transform = transform;
    o.config.default_state.positioning = positioning;
    o.config.default_state.grabbable = !look.locked;
    if let Some(st) = o.config.active_state.as_mut() {
        st.positioning = positioning;
        st.grabbable = !look.locked;
        // the settings know the place now, the layout file does not need to
        st.saved_transform = None;
    }
    o.config.dirty = true;
    *LAST_LOOK.lock().unwrap() = Some(look);
    if taken_over {
        save_now(app);
    }
}

/// The hand let go of the watch: remember the place. `overlay` holds the new wrist and transform.
pub fn hung_by_hand(overlay: &mut OverlayWindowConfig, app: &mut AppState) {
    let Some(state) = overlay.active_state.as_ref() else {
        return;
    };
    let Positioning::FollowHand { hand, .. } = state.positioning else {
        return;
    };
    let relative = app.input_state.pointers[hand as usize].pose.inverse() * state.transform;
    let look = WatchLook {
        right: matches!(hand, LeftRight::Right),
        ..WatchLook::of(&app.session.config)
    };
    if let Some(place) = look.place_for(&relative) {
        app.session.config.watch_right_hand = look.right;
        app.session.config.watch_place = Some(place);
        log::info!("Watch hung on the {hand:?} hand: {place:?}");
        save_now(app);
    } else {
        // the settings are opened from the watch, so it must not get lost
        log::info!("Watch let go too far from the hand, it goes back");
        Toast::new(
            ToastTopic::System,
            Some(Translation::from_raw_text("Годинник повернувся на руку")),
            Translation::from_raw_text("Відпусти його ближче до руки, на якій він має висіти"),
        )
        .with_timeout(4.)
        .submit(app);
    }
    look_changed();
}

/// Written at once: her watch stays in its place even if VR is closed badly
fn save_now(app: &mut AppState) {
    match crate::config::save_settings(&app.session.config) {
        Ok(()) => app.session.config_dirty = false,
        Err(e) => {
            log::warn!("Could not save the settings of the watch: {e:?}");
            app.session.config_dirty = true;
        }
    }
}

/// The «Закріпити / Закріплено» button on the watch
pub(crate) fn toggle_lock(app: &mut AppState) {
    let locked = !app.session.config.watch_locked;
    app.session.config.watch_locked = locked;
    log::info!("Watch {}", if locked { "locked in its place" } else { "can be moved" });
    save_now(app);
    // the button itself is redrawn on `SettingsChanged`
    app.tasks.enqueue(TaskType::Overlay(OverlayTask::Modify(
        OverlaySelector::Name(WATCH_NAME.into()),
        Box::new(|app, o| {
            if let Err(e) = o.backend.notify(app, OverlayEventData::SettingsChanged) {
                log::warn!("Could not refresh the watch: {e:?}");
            }
        }),
    )));
}

/// What the lock changes in the panel
fn lock_commands(locked: bool) -> [(&'static str, ModifyPanelCommand); 4] {
    [
        ("ico_watch_unlocked", ModifyPanelCommand::SetVisible(!locked)),
        ("ico_watch_locked", ModifyPanelCommand::SetVisible(locked)),
        (
            "lbl_watch_lock",
            ModifyPanelCommand::SetText(if locked { "Закріплено" } else { "Закріпити" }.into()),
        ),
        ("btn_watch_lock", ModifyPanelCommand::SetStickyState(locked)),
    ]
}

/// Several changes of the panel at once, before it is on screen or while it handles an event
fn apply_commands<const N: usize>(
    panel: &mut GuiPanel<WatchState>,
    app: &mut AppState,
    commands: [(&'static str, ModifyPanelCommand); N],
) {
    for (element, command) in commands {
        if let Err(e) = apply_custom_command(panel, app, element, &command) {
            log::warn!("Could not change {element} of the watch: {e:?}");
        }
    }
}

static COLLAPSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static COLLAPSED_LOADED: std::sync::Once = std::sync::Once::new();

/// Marker file: exists = the button grid of the watch is folded (kept across restarts)
fn collapsed_file() -> std::path::PathBuf {
    wlx_common::config_io::get_config_root().join("watch_buttons_collapsed")
}

/// Is the button grid of the watch folded away right now
pub(crate) fn buttons_collapsed() -> bool {
    COLLAPSED_LOADED.call_once(|| {
        COLLAPSED.store(collapsed_file().exists(), std::sync::atomic::Ordering::Relaxed);
    });
    COLLAPSED.load(std::sync::atomic::Ordering::Relaxed)
}

/// What the folded / unfolded state changes in the panel: the grid and the toggle's label
fn collapse_commands(collapsed: bool) -> [(&'static str, ModifyPanelCommand); 2] {
    [
        ("buttons_root", ModifyPanelCommand::SetVisible(!collapsed)),
        (
            "lbl_toggle_buttons",
            ModifyPanelCommand::SetText(if collapsed { "Показати кнопки ▼" } else { "Сховати кнопки ▲" }.into()),
        ),
    ]
}

/// The «Сховати / Показати кнопки» button under the clock
pub(crate) fn toggle_buttons(app: &mut AppState) {
    let collapsed = !buttons_collapsed();
    COLLAPSED.store(collapsed, std::sync::atomic::Ordering::Relaxed);
    let file = collapsed_file();
    if collapsed {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(std::path::Path::new(".")));
        if let Err(e) = std::fs::write(&file, "1") {
            log::warn!("Could not save the folded state of the watch: {e}");
        }
    } else {
        let _ = std::fs::remove_file(&file);
    }
    for (element, command) in collapse_commands(collapsed) {
        app.tasks.enqueue(TaskType::Overlay(OverlayTask::ModifyPanel(ModifyPanelTask {
            overlay: WATCH_NAME.into(),
            element: element.into(),
            command,
        })));
    }
}

#[derive(Default)]
struct WatchState {
    device_list: DeviceList,
    overlay_list: OverlayList,
    clock_12h: bool,
    edit_mode: bool,
    /// what the lock button shows
    locked: bool,
    /// the cells of `buttons_root` right now (None = an empty cell)
    buttons: Vec<Option<WatchButton>>,
}

/// Built-in watch buttons: element id, action, icon, short name and tooltip
pub(crate) fn builtin_button(id: &str) -> Option<(&'static str, &'static str, &'static str, &'static str, &'static str)> {
    Some(match id {
        "center" => (
            "btn_reset_layout",
            "::ResetLayout",
            "@/watch/center.svg",
            "Центрувати",
            "Поставити монітори й клавіатуру туди, куди дивишся",
        ),
        "keyboard" => (
            "btn_keyboard",
            "::OverlayToggle kbd",
            "@/watch/keyboard.svg",
            "Клавіатура",
            "Показати або сховати клавіатуру",
        ),
        "trackers" => (
            "btn_ovl_trackers",
            "::OverlayToggle trackers",
            "@/watch/track.svg",
            "Трекери",
            "Калібрування трекерів",
        ),
        "stridewalk" => (
            "btn_ovl_stridewalk",
            "::OverlayToggle stridewalk",
            "@/watch/walk.svg",
            "Ходьба",
            "Ходьба на місці: увімкнути, ходьба по кімнаті, запис",
        ),
        "dashboard" => (
            "btn_dashboard",
            "::DashToggle",
            "@/watch/wayvr_dashboard_mono.svg",
            "Параметри",
            "Кольори, кнопки годинника, вигляд",
        ),
        "fix_floor" => (
            "btn_fix_floor",
            "::PlayspaceFixFloor",
            "@/watch/fix-floor.svg",
            "Підлога",
            "Виправити підлогу: поклади контролер на підлогу, є 5 секунд",
        ),
        "desk_prev" => (
            "btn_desk_prev",
            "::DeskStep prev",
            "@/watch/home.svg",
            "Стіл ◀",
            "Попередня віртуальна стільниця",
        ),
        "desk_next" => (
            "btn_desk_next",
            "::DeskStep next",
            "@/watch/home.svg",
            "Стіл ▶",
            "Наступна віртуальна стільниця",
        ),
        "hand_frame" => (
            "btn_hand_frame",
            "::HandFrame",
            "@/watch/frame.svg",
            "Рамка",
            "Фото, переклад чи QR: рамка з двох рук",
        ),
        "recenter" => (
            "btn_recenter",
            "::PlayspaceRecenter",
            "@/watch/recenter.svg",
            "Я тут",
            "Скинути моє положення сюди",
        ),
        "room" => (
            "btn_room",
            "::OverlayToggle room-menu",
            "@/watch/room.svg",
            "Кімната",
            "Меню кімнати: стіни, меблі, показати чи сховати",
        ),
        "edit" => (
            "btn_edit_mode",
            "::EditToggle",
            "@/watch/edit.svg",
            "Редагувати",
            "Режим редагування вікон",
        ),
        _ => return None,
    })
}

/// Fills `buttons_root` with the buttons the user chose, each in its own cell of the grid
fn build_buttons(
    panel: &mut GuiPanel<WatchState>,
    app: &mut AppState,
    doc_params: &ParseDocumentParams,
    buttons: Vec<Option<WatchButton>>,
) -> anyhow::Result<()> {
    let root = panel.parser_state.get_widget_id("buttons_root")?;
    panel.layout.remove_children(root);

    let plugin_list: Vec<_> = buttons
        .iter()
        .flatten()
        .filter_map(|b| Some((b.id.clone(), b.plugin.clone()?)))
        .collect();
    plugins::set_plugins(&plugin_list);

    for (i, cell) in buttons.iter().enumerate() {
        let mut params = TemplateParams::new();
        let Some(button) = cell else {
            // an empty cell keeps the buttons after it in their places
            panel
                .parser_state
                .instantiate_template(doc_params, "TileEmpty", &mut panel.layout, root, params)?;
            continue;
        };
        let template = if let Some((elem, press, icon, text, tooltip)) = builtin_button(&button.id) {
            params.insert("id", elem);
            params.insert("press", press);
            params.insert("icon", icon);
            params.insert("text", text);
            params.insert("tooltip", tooltip);
            "Tile"
        } else if let Some(plugin) = &button.plugin {
            params.insert_rc("id", format!("btn_plugin_{i}").into());
            params.insert_rc("press", format!("::PluginPress {}", button.id).into());
            params.insert("text", &plugin.name);
            params.insert(
                "tooltip",
                plugin.tooltip.as_deref().unwrap_or(&plugin.name),
            );
            match plugin.icon_path().filter(|p| p.is_file()) {
                Some(icon) => {
                    params.insert_rc("icon", icon.to_string_lossy().into());
                    "TileFile"
                }
                None => "TileText",
            }
        } else {
            continue;
        };
        panel
            .parser_state
            .instantiate_template(doc_params, template, &mut panel.layout, root, params)?;
    }
    panel.state.buttons = buttons;

    // the new buttons must show what is on right now
    panel.state.overlay_list.refresh(
        &mut panel.layout,
        &mut panel.parser_state,
        doc_params,
    )?;
    if let Ok(btn) = panel
        .parser_state
        .fetch_component_as::<ComponentButton>("btn_edit_mode")
    {
        btn.set_sticky_state(&mut panel.layout.common(), panel.state.edit_mode);
    }
    panel.process_custom_elems(app);
    Ok(())
}

fn visible_buttons(app: &AppState) -> Vec<Option<WatchButton>> {
    shown_grid(&app.session.config)
}

pub fn create_watch(app: &mut AppState) -> anyhow::Result<OverlayWindowConfig> {
    let state = WatchState {
        clock_12h: app.session.config.clock_12h,
        ..Default::default()
    };
    let watch_xml = "gui/watch.xml";

    let mut panel =
        GuiPanel::new_from_template(app, watch_xml, state, NewGuiPanelParams::default())?;

    let doc_params = ParseDocumentParams {
        globals: panel.layout.state.globals.clone(),
        path: AssetPathRef::FileOrBuiltIn(watch_xml),
        extra: panel.doc_extra.take().unwrap_or_default(),
    };

    let buttons = visible_buttons(app);
    build_buttons(&mut panel, app, &doc_params, buttons)?;

    if buttons_collapsed() {
        apply_commands(&mut panel, app, collapse_commands(true));
    }
    if app.session.config.watch_locked {
        panel.state.locked = true;
        apply_commands(&mut panel, app, lock_commands(true));
    }
    panel.fixed_scale = Some(WATCH_FIXED_SCALE);

    panel.on_notify = Some(Box::new({
        let name = WATCH_NAME;
        move |panel, app, event_data| {
            let mut elems_changed = panel.state.overlay_list.on_notify(
                &mut panel.layout,
                &mut panel.parser_state,
                &event_data,
                &doc_params,
            )?;

            elems_changed |= panel.state.device_list.on_notify(
                app,
                &mut panel.layout,
                &mut panel.parser_state,
                &event_data,
                &doc_params,
            )?;

            match event_data {
                OverlayEventData::EditModeChanged(edit_mode) => {
                    panel.state.edit_mode = edit_mode;
                    if let Ok(btn_edit_mode) = panel
                        .parser_state
                        .fetch_component_as::<ComponentButton>("btn_edit_mode")
                    {
                        btn_edit_mode.set_sticky_state(&mut panel.layout.common(), edit_mode);
                    }
                }
                OverlayEventData::SettingsChanged => {
                    panel.layout.mark_redraw();

                    let locked = app.session.config.watch_locked;
                    if locked != panel.state.locked {
                        panel.state.locked = locked;
                        apply_commands(panel, app, lock_commands(locked));
                    }

                    let buttons = visible_buttons(app);
                    if buttons != panel.state.buttons {
                        build_buttons(panel, app, &doc_params, buttons)?;
                        elems_changed = true;
                    }

                    if app.session.config.clock_12h != panel.state.clock_12h {
                        panel.state.clock_12h = app.session.config.clock_12h;

                        let clock_root = panel.parser_state.get_widget_id("clock_root")?;
                        panel.layout.remove_children(clock_root);

                        panel.parser_state.instantiate_template(
                            &doc_params,
                            "Clock",
                            &mut panel.layout,
                            clock_root,
                            Default::default(),
                        )?;

                        elems_changed = true;
                    }
                }
                OverlayEventData::CustomCommand { element, command } => {
                    if let Err(e) = apply_custom_command(panel, app, &element, &command) {
                        log::warn!("Could not apply {command:?} on {name}/{element}: {e:?}");
                    } else {
                        elems_changed = true;
                    }
                }
                _ => {}
            }

            if elems_changed {
                panel.process_custom_elems(app);
            }

            Ok(())
        }
    }));

    panel
        .timers
        .push(GuiTimer::new(Duration::from_millis(100), 0));

    panel.update_layout(app)?;

    let look = WatchLook::of(&app.session.config);

    Ok(OverlayWindowConfig {
        name: WATCH_NAME.into(),
        z_order: Z_ORDER_WATCH,
        default_state: OverlayWindowState {
            grabbable: !look.locked,
            interactable: true,
            positioning: Positioning::FollowHand {
                hand: look.hand(),
                lerp: 1.0,
            },
            transform: look.transform(),
            angle_fade: true,
            ..OverlayWindowState::default()
        },
        show_on_spawn: app.session.config.enable_watch,
        global: true,
        ..OverlayWindowConfig::from_backend(Box::new(panel))
    })
}
