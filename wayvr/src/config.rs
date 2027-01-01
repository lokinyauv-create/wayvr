use config::{Config, File};
use log::error;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use wayvr_ipc::packet_client::WvrProcessLaunchParams;
use wlx_common::{
    astr_containers::AStrMap,
    config::{
        AltModifier, CaptureMethod, ChromaKeyParams, DefaultPositioning, GeneralConfig,
        HandsfreeAltTab, HandsfreePointer, InputCaptureMethod, InputEmulationMethod, PinnedApp,
        SerializedWindowSet,
    },
    config_io,
    locale::Language,
    overlays::BackendAttribValue,
};

const FALLBACKS: [&str; 1] = [include_str!("res/keyboard.yaml")];

const FILES: [&str; 1] = ["keyboard.yaml"];

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum ConfigType {
    Keyboard,
}

pub fn load_known_yaml<T>(config_type: ConfigType) -> T
where
    T: for<'de> Deserialize<'de>,
{
    let fallback = FALLBACKS[config_type as usize];
    let file_name = FILES[config_type as usize];
    let maybe_override = config_io::load(file_name);

    for yaml in [maybe_override.as_deref(), Some(fallback)].iter().flatten() {
        match serde_yaml::from_str::<T>(yaml) {
            Ok(d) => return d,
            Err(e) => {
                error!("Failed to parse {file_name}, falling back to defaults.");
                error!("{e}");
            }
        }
    }
    // can only get here if internal fallback is broken
    panic!("No usable config found.");
}

const SUPPORTED_EXTESIONS: [&str; 4] = ["yaml", "yml", "json", "json5"];

fn is_supported_config_file(path: &Path) -> bool {
    if path.is_dir() {
        return false;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    if SUPPORTED_EXTESIONS.iter().any(|sup| sup.eq_ignore_ascii_case(ext)) {
        return true;
    }
    // copies kept next to the settings are not a mistake
    if !["", "bak", "old", "orig", "tmp", "broken"].iter().any(|known| {
        ext.split('-').next().is_some_and(|start| start.eq_ignore_ascii_case(known))
    }) {
        log::warn!("Unsupported file extension, ignoring {}", path.display());
    }
    false
}

/// Copies of the settings that worked at the last start
fn last_good_dir() -> PathBuf {
    config_io::get_config_root().join("last-good")
}

/// Reads the settings, each file on top of the ones before it. A file that cannot be used (power went off
/// while it was being saved, a typo) must not keep WayVR from starting: its copy from `last_good` is taken
/// instead, or the file is left out. Returns the settings and the files that were not usable.
fn read_layers<ConfigData>(files: &[PathBuf], last_good: &Path) -> (ConfigData, Vec<PathBuf>)
where
    ConfigData: for<'de> Deserialize<'de>,
{
    fn build<C: for<'de> Deserialize<'de>>(files: &[PathBuf]) -> Result<C, config::ConfigError> {
        files
            .iter()
            .fold(Config::builder(), |b, f| b.add_source(File::from(f.as_path())))
            .build()?
            .try_deserialize::<C>()
    }

    let mut good: Vec<PathBuf> = vec![];
    let mut broken = vec![];
    for file in files {
        good.push(file.clone());
        let Err(e) = build::<ConfigData>(&good) else {
            continue;
        };
        error!("Could not read {}: {e}", file.display());
        good.pop();
        broken.push(file.clone());

        let copy = last_good.join(file.file_name().unwrap_or_default());
        if copy.is_file() {
            good.push(copy);
            if build::<ConfigData>(&good).is_ok() {
                log::warn!("Using the last good copy of {}", file.display());
            } else {
                good.pop();
            }
        }
    }

    match build(&good) {
        Ok(config) => (config, broken),
        Err(e) => panic!("Failed to deserialize settings: {e}"),
    }
}

pub fn load_config_with_conf_d<ConfigData>(
    root_config_filename: &str,
    ctype: config_io::ConfigRoot,
) -> ConfigData
where
    ConfigData: for<'de> Deserialize<'de>,
{
    let mut files = vec![];

    // Add files from conf.d directory
    let path_conf_d = ctype.get_conf_d_path();

    for mut base_conf in [config_io::get_config_root(), path_conf_d.clone()] {
        base_conf.push(root_config_filename);
        if base_conf.exists() {
            files.push(base_conf);
        }
    }

    if let Ok(paths_unsorted) = std::fs::read_dir(path_conf_d) {
        let mut paths: Vec<_> = paths_unsorted
            .filter_map(|r| match r {
                Ok(entry) if is_supported_config_file(&entry.path()) => Some(entry.path()),
                Ok(_other) => None,
                Err(e) => {
                    error!("Failed to read conf.d directory: {e}");
                    None
                }
            })
            .collect();
        // Sort paths alphabetically
        paths.sort();
        files.extend(paths);
    }
    for file in &files {
        log::info!("Loading config file: {}", file.to_string_lossy());
    }

    let last_good = last_good_dir();
    let (config, broken) = read_layers(&files, &last_good);

    for file in &broken {
        // kept for a look later; WayVR saves a new one in its place
        let _ = std::fs::copy(file, file.with_added_extension("broken"));
    }
    if broken.is_empty() {
        let _ = std::fs::create_dir_all(&last_good);
        for file in [get_settings_path(), get_state_path()] {
            if let (Ok(text), Some(name)) = (std::fs::read(&file), file.file_name()) {
                let copy = last_good.join(name);
                if std::fs::read(&copy).ok().as_ref() != Some(&text) {
                    let _ = config_io::write_atomic(&copy, &text);
                }
            }
        }
    }
    config
}

pub fn load_general_config() -> GeneralConfig {
    load_config_with_conf_d::<GeneralConfig>("config.yaml", config_io::ConfigRoot::Generic)
}

#[derive(Serialize)]
pub struct AutoSettings {
    pub ui_animation_speed: f32,
    pub ui_round_multiplier: f32,
    pub ui_gradient_intensity: f32,
    pub click_freeze_time_ms: i32,
    pub invert_scroll_direction_x: bool,
    pub invert_scroll_direction_y: bool,
    pub scroll_speed: f32,
    pub long_press_duration: f32,
    pub notifications_enabled: bool,
    pub notifications_sound_enabled: bool,
    pub keyboard_sound_enabled: bool,
    pub upright_screen_fix: bool,
    pub double_cursor_fix: bool,
    pub enable_watch: bool,
    pub sets_on_watch: bool,
    pub hide_grab_help: bool,
    pub allow_sliding: bool,
    pub focus_follows_mouse_mode: bool,
    pub left_handed_mouse: bool,
    pub block_game_input: bool,
    pub block_game_input_ignore_watch: bool,
    pub watch_scale: f32,
    pub watch_right_hand: bool,
    pub watch_inner_side: bool,
    pub watch_offset_x: f32,
    pub watch_offset_y: f32,
    pub watch_offset_z: f32,
    pub watch_tilt_deg: f32,
    pub watch_opacity: f32,
    pub watch_autohide: bool,
    pub watch_place: Option<wlx_common::watch_place::WatchPlace>,
    pub watch_locked: bool,
    pub hand_frame: bool,
    pub hand_frame_eye: wlx_common::hand_frame::AimEye,
    pub hand_frame_care: wlx_common::hand_frame::PoseCare,
    pub hand_frame_scale: f32,
    pub hand_frame_copy: bool,
    pub block_game_input_on_click_only: bool,
    pub scroll_with_left_stick: bool,
    pub block_poses_on_kbd_interaction: bool,
    pub space_drag_multiplier: f32,
    pub watch_view_angle_min: f32,
    pub watch_view_angle_max: f32,
    pub use_skybox: bool,
    pub skybox_texture: Arc<str>,
    pub grid_opacity: f32,
    pub use_passthrough: bool,
    pub screen_render_down: bool,
    pub pointer_lerp_factor: f32,
    pub space_drag_unlocked: bool,
    pub space_drag_affects_world: bool,
    pub space_gravity_damping: f32,
    pub space_gravity_enabled: bool,
    pub space_gravity_fling_strength: f32,
    pub space_gravity_gravity: f32,
    pub space_gravity_ground_friction: f32,
    pub space_gravity_floor_height: f32,
    pub space_rotate_unlocked: bool,
    pub space_snap_turn_angle: f32,
    pub clock_12h: bool,
    pub watch_buttons_order: Vec<Arc<str>>,
    pub watch_buttons_hidden: Vec<Arc<str>>,
    pub opaque_background: bool,
    pub xwayland_by_default: bool,
    pub context_menu_hold_and_release: bool,
    pub capture_method: CaptureMethod,
    pub keyboard_middle_click_mode: AltModifier,
    pub autostart_apps: Vec<WvrProcessLaunchParams>,
    pub pinned_apps: Vec<PinnedApp>,
    pub handsfree_pointer: HandsfreePointer,
    pub handsfree_alt_tab: HandsfreeAltTab,
    pub language: Option<Language>,
    pub chroma_key_params: ChromaKeyParams,
    pub input_emulation_method: InputEmulationMethod,
    pub tutorial_graduated: bool,
    pub whisper_model: Arc<str>,
    pub default_overlay_scale: f32,
    pub color_palette: Arc<str>,
    pub snap_angle_deg: f32,
    pub grab_sensitivity: f32,
    pub grab_force: f32,
    pub haptics_enabled: bool,
    pub eco_mode: bool,
    pub grab_anti_slip: bool,
    pub overlay_smoothing: f32,
    pub auto_capital: bool,
    pub voice_silence_s: f32,
    pub haptics_strength: f32,
    pub wvr_mouse_acceleration: bool,
    pub wvr_mouse_speed: f32,
    pub wvr_input_capture: InputCaptureMethod,
    pub default_curvature: f32,
    pub default_opacity: f32,
    pub default_positioning: DefaultPositioning,
}

fn get_settings_path() -> PathBuf {
    config_io::ConfigRoot::Generic
        .get_conf_d_path()
        .join("zz-saved-config.json5")
}

pub fn save_settings(config: &GeneralConfig) -> anyhow::Result<()> {
    let conf = AutoSettings {
        ui_animation_speed: config.ui_animation_speed,
        ui_round_multiplier: config.ui_round_multiplier,
        ui_gradient_intensity: config.ui_gradient_intensity,
        click_freeze_time_ms: config.click_freeze_time_ms,
        invert_scroll_direction_x: config.invert_scroll_direction_x,
        invert_scroll_direction_y: config.invert_scroll_direction_y,
        scroll_speed: config.scroll_speed,
        long_press_duration: config.long_press_duration,
        notifications_enabled: config.notifications_enabled,
        notifications_sound_enabled: config.notifications_sound_enabled,
        keyboard_sound_enabled: config.keyboard_sound_enabled,
        upright_screen_fix: config.upright_screen_fix,
        double_cursor_fix: config.double_cursor_fix,
        enable_watch: config.enable_watch,
        sets_on_watch: config.sets_on_watch,
        hide_grab_help: config.hide_grab_help,
        allow_sliding: config.allow_sliding,
        focus_follows_mouse_mode: config.focus_follows_mouse_mode,
        left_handed_mouse: config.left_handed_mouse,
        block_game_input: config.block_game_input,
        block_game_input_ignore_watch: config.block_game_input_ignore_watch,
        watch_scale: config.watch_scale,
        watch_right_hand: config.watch_right_hand,
        watch_inner_side: config.watch_inner_side,
        watch_offset_x: config.watch_offset_x,
        watch_offset_y: config.watch_offset_y,
        watch_offset_z: config.watch_offset_z,
        watch_tilt_deg: config.watch_tilt_deg,
        watch_opacity: config.watch_opacity,
        watch_autohide: config.watch_autohide,
        watch_place: config.watch_place,
        watch_locked: config.watch_locked,
        hand_frame: config.hand_frame,
        hand_frame_eye: config.hand_frame_eye,
        hand_frame_care: config.hand_frame_care,
        hand_frame_scale: config.hand_frame_scale,
        hand_frame_copy: config.hand_frame_copy,
        block_game_input_on_click_only: config.block_game_input_on_click_only,
        scroll_with_left_stick: config.scroll_with_left_stick,
        block_poses_on_kbd_interaction: config.block_poses_on_kbd_interaction,
        space_drag_multiplier: config.space_drag_multiplier,
        watch_view_angle_min: config.watch_view_angle_min,
        watch_view_angle_max: config.watch_view_angle_max,
        use_skybox: config.use_skybox,
        skybox_texture: config.skybox_texture.clone(),
        grid_opacity: config.grid_opacity,
        use_passthrough: config.use_passthrough,
        screen_render_down: config.screen_render_down,
        pointer_lerp_factor: config.pointer_lerp_factor,
        space_drag_unlocked: config.space_drag_unlocked,
        space_drag_affects_world: config.space_drag_affects_world,
        space_gravity_damping: config.space_gravity_damping,
        space_gravity_enabled: config.space_gravity_enabled,
        space_gravity_fling_strength: config.space_gravity_fling_strength,
        space_gravity_gravity: config.space_gravity_gravity,
        space_gravity_ground_friction: config.space_gravity_ground_friction,
        space_gravity_floor_height: config.space_gravity_floor_height,
        space_rotate_unlocked: config.space_rotate_unlocked,
        space_snap_turn_angle: config.space_snap_turn_angle,
        clock_12h: config.clock_12h,
        watch_buttons_order: config.watch_buttons_order.clone(),
        watch_buttons_hidden: config.watch_buttons_hidden.clone(),
        opaque_background: config.opaque_background,
        xwayland_by_default: config.xwayland_by_default,
        context_menu_hold_and_release: config.context_menu_hold_and_release,
        capture_method: config.capture_method,
        keyboard_middle_click_mode: config.keyboard_middle_click_mode,
        autostart_apps: config.autostart_apps.clone(),
        pinned_apps: config.pinned_apps.clone(),
        handsfree_pointer: config.handsfree_pointer,
        handsfree_alt_tab: config.handsfree_alt_tab,
        language: config.language,
        chroma_key_params: config.chroma_key_params.clone(),
        input_emulation_method: config.input_emulation_method,
        tutorial_graduated: config.tutorial_graduated,
        whisper_model: config.whisper_model.clone(),
        default_overlay_scale: config.default_overlay_scale,
        color_palette: config.color_palette.clone(),
        snap_angle_deg: config.snap_angle_deg,
        grab_sensitivity: config.grab_sensitivity,
        grab_force: config.grab_force,
        haptics_enabled: config.haptics_enabled,
        eco_mode: config.eco_mode,
        grab_anti_slip: config.grab_anti_slip,
        overlay_smoothing: config.overlay_smoothing,
        auto_capital: config.auto_capital,
        voice_silence_s: config.voice_silence_s,
        haptics_strength: config.haptics_strength,
        wvr_mouse_acceleration: config.wvr_mouse_acceleration,
        wvr_mouse_speed: config.wvr_mouse_speed,
        wvr_input_capture: config.wvr_input_capture,
        default_curvature: config.default_curvature,
        default_opacity: config.default_opacity,
        default_positioning: config.default_positioning,
    };

    let json = serde_json::to_string_pretty(&conf).unwrap(); // want panic
    config_io::write_later(get_settings_path(), json);

    log::info!("Saved settings.");
    Ok(())
}

// Config that is saved after manipulating overlays

#[derive(Serialize)]
pub struct AutoState {
    pub sets: Vec<SerializedWindowSet>,
    pub spawn_overlays: Vec<Arc<str>>,
    pub last_set: u32,
    pub attribs: AStrMap<Vec<BackendAttribValue>>,
}

fn get_state_path() -> PathBuf {
    config_io::ConfigRoot::Generic
        .get_conf_d_path()
        .join("zz-saved-state.json5")
}

pub fn save_state(config: &GeneralConfig) -> anyhow::Result<()> {
    let conf = AutoState {
        sets: config.sets.clone(),
        last_set: config.last_set,
        spawn_overlays: config.spawn_overlays.clone(),
        attribs: config.attribs.clone(),
    };

    let json = serde_json::to_string_pretty(&conf).unwrap(); // want panic
    config_io::write_later(get_state_path(), json);

    log::info!("State was saved successfully.");
    Ok(())
}

pub fn none_if_0(val: f32) -> Option<f32> {
    if val.abs() < f32::EPSILON {
        None
    } else {
        Some(val)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wlx_common::watch_place::WatchPlace;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wayvr-config-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("last-good")).unwrap();
        dir
    }

    fn write(path: PathBuf, text: &str) -> PathBuf {
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_new_user_gets_the_defaults() {
        let (config, broken) = read_layers::<GeneralConfig>(&[], Path::new("/nonexistent"));
        assert!(broken.is_empty());
        assert!(config.watch_place.is_none() && !config.watch_locked);
    }

    #[test]
    fn the_place_of_the_watch_survives_a_restart() {
        let dir = temp_dir("watch");
        let (mut config, _) = read_layers::<GeneralConfig>(&[], &dir);
        let place = WatchPlace {
            pos: [-0.08, 0.05, 0.2],
            rot: [0.5, -0.5, 0.5, 0.5],
            scale: 1.17,
        };
        config.watch_place = Some(place);
        config.watch_locked = true;
        let file = write(
            dir.join("zz-saved-config.json5"),
            &serde_json::to_string_pretty(&config).unwrap(),
        );
        let (again, broken) = read_layers::<GeneralConfig>(&[file], &dir);
        assert!(broken.is_empty(), "{broken:?}");
        assert_eq!(again.watch_place, Some(place));
        assert!(again.watch_locked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_file_does_not_stop_the_start() {
        let dir = temp_dir("broken");
        let last_good = dir.join("last-good");
        let mine = write(dir.join("a.yaml"), "scroll_speed: 2.5\n");
        for half in ["", "{ \"watch_scale\": 1.2", "{ \"watch_scale\": \"big\" }", "\0\0\0\0"] {
            let saved = write(dir.join("zz-saved-config.json5"), half);
            let files = [mine.clone(), saved.clone()];

            // no good copy yet: this file is left out, the others count
            let _ = std::fs::remove_file(last_good.join("zz-saved-config.json5"));
            let (config, broken) = read_layers::<GeneralConfig>(&files, &last_good);
            assert_eq!(config.scroll_speed, 2.5);
            assert_eq!(config.watch_scale, 1.0);
            assert_eq!(broken, if half.is_empty() && broken.is_empty() { vec![] } else { vec![saved.clone()] });

            // with a good copy the settings come back
            if !broken.is_empty() {
                write(last_good.join("zz-saved-config.json5"), "{ \"watch_scale\": 1.25 }");
                let (config, broken) = read_layers::<GeneralConfig>(&files, &last_good);
                assert_eq!(config.scroll_speed, 2.5);
                assert_eq!(config.watch_scale, 1.25);
                assert_eq!(broken, vec![saved]);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copies_next_to_the_settings_are_not_settings() {
        for (name, yes) in [
            ("zz-saved-config.json5", true),
            ("pw_tokens.YAML", true),
            ("zz-saved-config.json5.bak-before-grid", false),
            ("zz-saved-config.json5.broken", false),
            (".zz-saved-config.json5.tmp", false),
            ("readme", false),
        ] {
            assert_eq!(is_supported_config_file(Path::new(name)), yes, "{name}");
        }
    }
}
