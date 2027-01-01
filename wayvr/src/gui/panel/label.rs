use std::rc::Rc;

use chrono::DateTime;
use chrono::Local;
use chrono_tz::Tz;
use wgui::color::WguiColor;
use wgui::globals::WguiGlobals;
use wgui::{
    drawing,
    event::{self, EventCallback},
    i18n::Translation,
    layout::Layout,
    parser::{CustomAttribsInfoOwned, ParserState},
    widget::{EventResult, label::WidgetLabel},
};

use crate::{
    gui::panel::{log_invalid_attrib, log_missing_attrib},
    state::AppState,
};

fn parse_color(
    attribs: &CustomAttribsInfoOwned,
    key: &str,
    globals: &WguiGlobals,
    default: drawing::Color,
) -> WguiColor {
    let Some(value) = attribs.get_value(key) else {
        return default.into();
    };
    if let Some(color) = drawing::Color::from_hex(value) {
        return color.into();
    }
    if let Some(color) = globals.get().palette.find(value) {
        return color;
    }
    default.into()
}

#[allow(clippy::too_many_lines)]
pub(super) fn setup_custom_label<S: 'static>(
    layout: &mut Layout,
    parser_state: &ParserState,
    attribs: &CustomAttribsInfoOwned,
    app: &AppState,
) {
    const TAG: &str = "label";

    let Some(source) = attribs.get_value("_source") else {
        log_missing_attrib(parser_state, TAG, "_source");
        return;
    };

    let callback: EventCallback<AppState, S> = match source {
        "battery" => {
            let Some(device) = attribs.get_value("_device") else {
                log_missing_attrib(parser_state, TAG, "_device");
                return;
            };
            let Ok(device) = device.parse::<usize>() else {
                let msg = format!("expected integer, found \"{device}\"");
                log_invalid_attrib(parser_state, TAG, "_device", &msg);
                return;
            };

            let state = BatteryLabelState {
                low_color: parse_color(attribs, "_low_color", &layout.state.globals, BAT_LOW),
                normal_color: parse_color(
                    attribs,
                    "_normal_color",
                    &layout.state.globals,
                    BAT_NORMAL,
                ),
                charging_color: parse_color(
                    attribs,
                    "_charging_color",
                    &layout.state.globals,
                    BAT_CHARGING,
                ),
                low_threshold: attribs
                    .get_value("_low_threshold")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(BAT_LOW_THRESHOLD),
                device,
            };
            Box::new(move |common, data, app, _| {
                battery_on_tick(&state, common, data, app);
                Ok(EventResult::Pass)
            })
        }
        "battery_set" => {
            // number of the controller set («Пара 1», «Пара 2»), shown only while controllers of
            // two different sets are on the list
            let Some(device) = attribs
                .get_value("_device")
                .and_then(|d| d.parse::<usize>().ok())
            else {
                log_missing_attrib(parser_state, TAG, "_device");
                return;
            };
            Box::new(move |common, data, app, _| {
                let devices = &app.input_state.devices;
                let first = devices.iter().map(|d| d.set).find(|s| *s > 0);
                let mixed = first.is_some_and(|f| devices.iter().any(|d| d.set > 0 && d.set != f));
                let text = match devices.get(device) {
                    Some(d) if mixed && d.set > 0 => d.set.to_string(),
                    _ => String::new(),
                };
                let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();
                label.set_text(common, Translation::from_raw_text(&text));
                Ok(EventResult::Pass)
            })
        }
        "clock" => {
            let Some(display) = attribs.get_value("_display") else {
                log_missing_attrib(parser_state, TAG, "_display");
                return;
            };

            let tz_str = attribs
                .get_value("_timezone")
                .and_then(|tz| {
                    tz.parse::<usize>()
                        .inspect_err(|_| {
                            let msg = format!("expected integer, found \"{tz}\"");
                            log_invalid_attrib(parser_state, TAG, "_timezone", &msg);
                        })
                        .ok()
                })
                .and_then(|tz_idx| {
                    app.session.config.timezones.get(tz_idx).or_else(|| {
                        let msg = format!("timezone index \"{tz_idx}\" is out of range");
                        log_invalid_attrib(parser_state, TAG, "_timezone", &msg);
                        None
                    })
                });

            let format = match display {
                "name" => {
                    let maybe_pretty_tz = tz_str.and_then(|tz_name| {
                        tz_name.split('/').next_back().map(|x| x.replace('_', " "))
                    });

                    let pretty_tz = maybe_pretty_tz.as_ref().map_or("Local", |x| x.as_str());

                    let mut globals = layout.state.globals.get();
                    layout
                        .state
                        .widgets
                        .cast_as::<WidgetLabel>(attribs.widget_id)
                        .unwrap()
                        .set_text_simple(&mut globals, Translation::from_raw_text(pretty_tz));

                    // does not need to be dynamic
                    return;
                }
                "date" => "%x",
                "dow" => "%A",
                "dow_short" => "%a",
                "time" => {
                    if app.session.config.clock_12h {
                        "%I:%M %p"
                    } else {
                        "%H:%M"
                    }
                }
                unk => unk,
            };

            let state = ClockLabelState {
                timezone: tz_str.and_then(|tz| {
                    tz.parse()
                        .inspect_err(|e| log::warn!("Invalid timezone: {e:?}"))
                        .ok()
                }),
                format: format.into(),
                locale: {
                    let i18n = app.wgui_globals.i18n();
                    let locale = i18n.get_locale();
                    match pure_rust_locales::Locale::try_from(locale.to_string().as_str()) {
                        Ok(loc) => loc,
                        Err(_) => pure_rust_locales::Locale::en_US,
                    }
                },
            };

            Box::new(move |common, data, _, _| {
                clock_on_tick(&state, common, data);
                Ok(EventResult::Pass)
            })
        }
        "timer" => {
            let format = attribs.get_value("_format").unwrap_or("%h:%m");

            let state = TimerLabelState {
                start: Local::now(),
                format: format.into(),
            };

            Box::new(move |common, data, _, _| {
                timer_on_tick(&state, common, data);
                Ok(EventResult::Pass)
            })
        }
        "ipd" => Box::new(|common, data, app, _| {
            ipd_on_tick(common, data, app);
            Ok(EventResult::Pass)
        }),
        "fps" => {
            let display = match attribs.get_value("_display").unwrap_or("fps") {
                "fps" => FpsDisplay::Fps,
                "reprojection" => FpsDisplay::Reprojection,
                unk => {
                    log_invalid_attrib(parser_state, TAG, "_display", unk);
                    return;
                }
            };

            let globals = &layout.state.globals;
            let state = FpsLabelState {
                display,
                good_color: parse_color(attribs, "_good_color", globals, FPS_GOOD),
                warn_color: parse_color(attribs, "_warn_color", globals, FPS_WARN),
                bad_color: parse_color(attribs, "_bad_color", globals, FPS_BAD),
            };
            Box::new(move |common, data, app, _| {
                fps_on_tick(&state, common, data, app);
                Ok(EventResult::Pass)
            })
        }
        "ping" => {
            ping::start();
            Box::new(move |common, data, _, _| {
                ping::on_tick(common, data);
                Ok(EventResult::Pass)
            })
        }
        "stridewalk" => Box::new(move |common, data, _app, _| {
            let text = super::stridewalk::status_text();
            let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();
            label.set_text(common, Translation::from_raw_text(&text));
            Ok(EventResult::Pass)
        }),
        "trackers" => {
            let display = match attribs.get_value("_display").unwrap_or("status") {
                "status" => TrackersDisplay::Status,
                "override" => TrackersDisplay::Override,
                "stance" => TrackersDisplay::Stance,
                "mount" => TrackersDisplay::Mount,
                unk => {
                    log_invalid_attrib(parser_state, TAG, "_display", unk);
                    return;
                }
            };
            Box::new(move |common, data, _app, _| {
                trackers_on_tick(&display, common, data);
                Ok(EventResult::Pass)
            })
        }
        unk => {
            log_invalid_attrib(parser_state, TAG, "_source", unk);
            return;
        }
    };

    layout.add_event_listener(
        attribs.widget_id,
        wgui::event::EventListenerKind::InternalStateChange,
        callback,
    );
}

const BAT_LOW: drawing::Color = drawing::Color::new(0.69, 0.38, 0.38, 1.);
const BAT_NORMAL: drawing::Color = drawing::Color::new(0.55, 0.84, 0.79, 1.);
const BAT_CHARGING: drawing::Color = drawing::Color::new(0.38, 0.50, 0.62, 1.);
const BAT_LOW_THRESHOLD: u32 = 30;

struct BatteryLabelState {
    device: usize,
    low_color: WguiColor,
    normal_color: WguiColor,
    charging_color: WguiColor,
    low_threshold: u32,
}

fn battery_on_tick(
    state: &BatteryLabelState,
    common: &mut event::CallbackDataCommon,
    data: &mut event::CallbackData,
    app: &AppState,
) {
    let device = app.input_state.devices.get(state.device);
    let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();

    if let Some(device) = device
        && let Some(soc) = device.soc
    {
        let soc = (soc * 100.).min(99.) as u32;
        let num_devices = app.input_state.devices.len();
        let suffix = if num_devices > 3 { "" } else { "%" };
        let text = format!("{soc}{suffix}");
        let color = if device.charging {
            state.charging_color
        } else if soc < state.low_threshold {
            state.low_color
        } else {
            state.normal_color
        };
        label.set_color(common, color, false);
        label.set_text(common, Translation::from_raw_text(&text));
        return;
    }
    label.set_text(common, Translation::default());
}

struct ClockLabelState {
    timezone: Option<Tz>,
    format: Rc<str>,
    locale: chrono::Locale,
}

fn clock_on_tick(
    state: &ClockLabelState,
    common: &mut event::CallbackDataCommon,
    data: &mut event::CallbackData,
) {
    let date_time = state.timezone.as_ref().map_or_else(
        || {
            format!(
                "{}",
                Local::now().format_localized(&state.format, state.locale)
            )
        },
        |tz| {
            format!(
                "{}",
                Local::now()
                    .with_timezone(tz)
                    .format_localized(&state.format, state.locale)
            )
        },
    );

    let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();
    label.set_text(common, Translation::from_raw_text(&date_time));
}

struct TimerLabelState {
    start: DateTime<Local>,
    format: Rc<str>,
}

fn timer_on_tick(
    state: &TimerLabelState,
    common: &mut event::CallbackDataCommon,
    data: &mut event::CallbackData,
) {
    let duration = Local::now()
        .signed_duration_since(state.start)
        .num_seconds();

    let time = &state
        .format
        .replace("%s", &format!("{:02}", (duration % 60)))
        .replace("%m", &format!("{:02}", ((duration / 60) % 60)))
        .replace("%h", &format!("{:02}", ((duration / 60) / 60)));

    let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();
    label.set_text(common, Translation::from_raw_text(time));
}

fn ipd_on_tick(
    common: &mut event::CallbackDataCommon,
    data: &mut event::CallbackData,
    app: &AppState,
) {
    let text = app.input_state.ipd.to_string();
    let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();
    label.set_text(common, Translation::from_raw_text(&text));
}

const FPS_GOOD: drawing::Color = drawing::Color::new(0.55, 0.84, 0.55, 1.);
const FPS_WARN: drawing::Color = drawing::Color::new(0.90, 0.78, 0.40, 1.);
const FPS_BAD: drawing::Color = drawing::Color::new(0.88, 0.42, 0.42, 1.);

enum FpsDisplay {
    Fps,
    Reprojection,
}

struct FpsLabelState {
    display: FpsDisplay,
    good_color: WguiColor,
    warn_color: WguiColor,
    bad_color: WguiColor,
}

fn fps_on_tick(
    state: &FpsLabelState,
    common: &mut event::CallbackDataCommon,
    data: &mut event::CallbackData,
    app: &AppState,
) {
    let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();

    let Some(stats) = app.frame_stats else {
        let text = match state.display {
            FpsDisplay::Fps => "— FPS",
            FpsDisplay::Reprojection => "",
        };
        label.set_color(common, state.good_color, true);
        label.set_text(common, Translation::from_raw_text(text));
        return;
    };

    let (text, color) = match state.display {
        FpsDisplay::Fps => {
            let ratio = if stats.display_hz > 0.0 {
                stats.fps / stats.display_hz
            } else {
                1.0
            };
            let color = if ratio >= 0.9 {
                state.good_color
            } else if ratio >= 0.7 {
                state.warn_color
            } else {
                state.bad_color
            };
            (format!("{:.0} FPS", stats.fps), color)
        }
        FpsDisplay::Reprojection if stats.reprojected_pct < 0.0 => (String::new(), state.good_color),
        FpsDisplay::Reprojection => {
            let pct = stats.reprojected_pct;
            let color = if pct <= 10.0 {
                state.good_color
            } else if pct <= 30.0 {
                state.warn_color
            } else {
                state.bad_color
            };
            (format!("репр. {pct:.0}%"), color)
        }
    };
    label.set_color(common, color, true);
    label.set_text(common, Translation::from_raw_text(&text));
}

enum TrackersDisplay {
    Status,
    Override,
    Stance,
    Mount,
}

fn trackers_on_tick(
    display: &TrackersDisplay,
    common: &mut event::CallbackDataCommon,
    data: &mut event::CallbackData,
) {
    let text = match super::trackers::status() {
        None => match display {
            TrackersDisplay::Status => "Програма калібрування не запущена".to_string(),
            _ => String::new(),
        },
        Some(s) => match display {
            TrackersDisplay::Status => {
                let mut lines = Vec::new();
                if !s.vr {
                    lines.push("Чекаю на SteamVR…".to_string());
                } else if !s.driver {
                    lines.push("Драйвер не працює — перезапусти SteamVR".to_string());
                }
                if s.trackers.is_empty() {
                    lines.push("Ще не відкалібровано — відкалібруйся у VRChat".to_string());
                }
                for t in &s.trackers {
                    lines.push(format!("{} {}", if t.ok { "●" } else { "○" }, t.role));
                }
                if let Some(place) = &s.waist_place {
                    lines.push(format!("Трекер на поясі: {place}"));
                }
                lines.join("\n")
            }
            TrackersDisplay::Override => match (s.override_left, &s.note) {
                (Some(left), _) => format!("Трекери тримаються в Т-позі ще {left} с"),
                (None, Some(note)) => note.clone(),
                _ => String::new(),
            },
            TrackersDisplay::Stance => format!("Для цього аватара: {}", s.stance_cm),
            TrackersDisplay::Mount => match (s.waist_mount.as_deref(), s.waist_angle, s.waist_dist_cm) {
                (Some("auto") | None, _, _) => "Авто: центр вгадується з голови".to_string(),
                (_, Some(a), Some(cm)) => format!("Трекер: {a:.0}°, {cm:.0} см від центру тіла"),
                _ => String::new(),
            },
        },
    };
    let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();
    label.set_text(common, Translation::from_raw_text(&text));
}

/// Ping on the watch, `_source="ping"`: to the server of the game that is running (found from the
/// game's own network connections, so it works for every game without setup); without a game,
/// to the internet (Cloudflare).
mod ping {
    use std::{
        process::{Command, Stdio},
        sync::{
            Mutex, Once,
            atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        },
        time::{Duration, Instant},
    };

    use wgui::{drawing, event, i18n::Translation, widget::label::WidgetLabel};

    use crate::backend::openxr::monado_state::running_game_pid;

    const INTERNET: &str = "1.1.1.1";
    /// latest ping in whole milliseconds, -1 = no answer
    static LAST_MS: AtomicI32 = AtomicI32::new(-1);
    static START: Once = Once::new();
    /// the number is the last answering router on the way to the game, not the server itself
    static APPROX: AtomicBool = AtomicBool::new(false);

    /// when the last answer came (ms since START_AT), so a silent target shows "—"
    static LAST_ANSWER_MS: AtomicU64 = AtomicU64::new(0);
    static TARGET: Mutex<String> = Mutex::new(String::new());

    fn now_ms() -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
    }

    pub fn start() {
        START.call_once(|| {
            // 1) every 2 s: decide what to ping (the game's server, the last router before it, or the internet)
            std::thread::spawn(|| {
                loop {
                    let (target, approx) = match running_game_pid() {
                        Some(pid) => game_target(pid),
                        None => (Some(INTERNET.to_string()), false),
                    };
                    APPROX.store(approx, Ordering::Relaxed);
                    if let Ok(mut t) = TARGET.lock() {
                        *t = target.unwrap_or_default();
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            });
            // 2) a continuous ping (4 per second) to that target: the number follows the line live
            std::thread::spawn(|| {
                loop {
                    let target = TARGET.lock().map(|t| t.clone()).unwrap_or_default();
                    if target.is_empty() {
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                    let started = Instant::now();
                    stream_ping(&target);
                    // without a network `ping` ends at once: this used to start it a thousand times a second
                    if started.elapsed() < Duration::from_secs(1) {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            });
        });
    }

    /// pings `target` 4 times a second for ~10 s (or until the target changes); every answer updates the number
    fn stream_ping(target: &str) {
        use std::io::{BufRead, BufReader};
        let Ok(mut child) = Command::new("ping")
            .args(["-n", "-c", "40", "-i", "0.25", "-W", "1", target])
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            std::thread::sleep(Duration::from_secs(2));
            return;
        };
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(ms) = line
                    .split("time=")
                    .nth(1)
                    .and_then(|r| r.split_whitespace().next())
                    .and_then(|v| v.parse::<f32>().ok())
                {
                    LAST_MS.store(ms.round() as i32, Ordering::Relaxed);
                    LAST_ANSWER_MS.store(now_ms(), Ordering::Relaxed);
                }
                let changed = TARGET.lock().map(|t| *t != target).unwrap_or(true);
                if changed {
                    break;
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// what to ping for a game: its server if that answers ICMP, else the last router before it
    /// (approximate: the real in-game ping cannot be seen from outside); None = nothing to ping
    fn game_target(pid: u32) -> (Option<String>, bool) {
        let Ok(out) = Command::new("ss")
            .args(["-tunpiH"])
            .stderr(Stdio::null())
            .output()
        else {
            return (None, false);
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let needle = format!("pid={pid},");

        let mut udp_peers: Vec<String> = Vec::new();
        for line in text.lines() {
            if !line.starts_with("udp") || !line.contains(&needle) {
                continue;
            }
            let peer = line.split_whitespace().nth(5).unwrap_or("*");
            let peer_ip = peer.rsplit_once(':').map_or(peer, |(ip, _)| ip).trim_matches(['[', ']']);
            if is_public(peer_ip) && !udp_peers.iter().any(|p| p == peer_ip) {
                udp_peers.push(peer_ip.to_string());
            }
        }

        for peer in udp_peers.iter().take(3) {
            if answers_icmp(peer) {
                return (Some(peer.clone()), false);
            }
        }
        for peer in udp_peers.iter().take(1) {
            if let Some(hop) = last_hop(peer) {
                return (Some(hop), true);
            }
        }
        (None, false)
    }

    /// does the host answer ICMP (cached per host, a router that is silent now may answer later, so rechecked every 30 s)
    fn answers_icmp(host: &str) -> bool {
        static CACHE: Mutex<Vec<(String, bool, u64)>> = Mutex::new(Vec::new());
        let now = now_ms();
        if let Ok(c) = CACHE.lock() {
            if let Some((_, ok, at)) = c.iter().find(|(h, _, _)| h == host) {
                if now.saturating_sub(*at) < 30_000 {
                    return *ok;
                }
            }
        }
        let ok = icmp_n(host, 2) >= 0;
        if let Ok(mut c) = CACHE.lock() {
            c.retain(|(h, _, _)| h != host);
            c.push((host.to_string(), ok, now));
        }
        ok
    }

    fn icmp(host: &str) -> i32 {
        icmp_n(host, 1)
    }

    /// `count` probes, the first answer counts (routers drop many ICMP probes, so one is not enough)
    fn icmp_n(host: &str, count: u32) -> i32 {
        let count = count.to_string();
        let Ok(out) = Command::new("ping")
            .args(["-n", "-c", &count, "-i", "0.2", "-W", "1", host])
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            return -1;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        text.split("time=")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|ms| ms.trim_end_matches("ms").parse::<f32>().ok())
            .map_or(-1, |ms| ms.round() as i32)
    }

    fn is_public(ip: &str) -> bool {
        !(ip.starts_with("127.")
            || ip.starts_with("10.")
            || ip.starts_with("192.168.")
            || ip.starts_with("169.254.")
            || ip.starts_with("::")
            || ip.starts_with("fe80")
            || ip.starts_with("fd")
            || ip.starts_with("[::")
            || ip.starts_with("172.16.")
            || ip.starts_with("172.17.")
            || ip.starts_with("172.18.")
            || ip.starts_with("172.19.")
            || ip.starts_with("172.2")
            || ip.starts_with("172.30.")
            || ip.starts_with("172.31.")
            || ip == "*")
    }

    /// last router before `target` that answers ICMP (found once per server with mtr, then cached)
    fn last_hop(target: &str) -> Option<String> {
        static CACHE: Mutex<Option<(String, Option<String>)>> = Mutex::new(None);
        if let Some((t, hop)) = CACHE.lock().ok()?.as_ref() {
            if t == target {
                return hop.clone();
            }
        }
        let out = Command::new("mtr")
            .args(["-n", "-r", "-c", "3", "-m", "25", "-w", target])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        log::info!("Watch ping: mtr to {target}: {} bytes, status {:?}", text.len(), out.status.code());
        let mut found = None;
        for line in text.lines() {
            let mut it = line.split_whitespace();
            let (Some(num), Some(ip), Some(loss)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            if !num.ends_with("|--") {
                continue;
            }
            if ip != target && ip != "???" && is_public(ip) && loss != "100.0%" && loss != "100.0" {
                found = Some(ip.to_string());
            }
        }
        log::info!("Watch ping: last answering router {found:?}");
        if let Ok(mut c) = CACHE.lock() {
            *c = Some((target.to_string(), found.clone()));
        }
        found
    }

    pub fn on_tick(common: &mut event::CallbackDataCommon, data: &mut event::CallbackData) {
        let label = data.obj.get_as_mut::<WidgetLabel>().unwrap();
        let fresh = now_ms().saturating_sub(LAST_ANSWER_MS.load(Ordering::Relaxed)) < 3000;
        let ms = if fresh { LAST_MS.load(Ordering::Relaxed) } else { -1 };
        let tilde = if APPROX.load(Ordering::Relaxed) { "~" } else { "" };
        let (text, color) = if ms < 0 {
            ("пінг —".to_string(), drawing::Color::new(0.60, 0.60, 0.62, 1.))
        } else if ms <= 60 {
            (format!("пінг {}{ms} мс", tilde), drawing::Color::new(0.55, 0.84, 0.79, 1.))
        } else if ms <= 120 {
            (format!("пінг {}{ms} мс", tilde), drawing::Color::new(0.90, 0.78, 0.45, 1.))
        } else {
            (format!("пінг {}{ms} мс", tilde), drawing::Color::new(0.69, 0.38, 0.38, 1.))
        };
        label.set_color(common, wgui::color::WguiColor::Raw(color), true);
        label.set_text(common, Translation::from_raw_text(&text));
    }
}
