use std::{
    collections::VecDeque,
    ops::Add,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use glam::{Affine3A, Vec3};
use input::OpenXrInputSource;
use openxr as xr;
use skybox::{Skybox, create_skybox};
use vulkano::{Handle, VulkanObject};
use wgui::i18n::Translation;
use wlx_common::{
    dash_interface::InterfaceFeats,
    overlays::{StereoMode, ToastTopic},
};

use crate::{
    Args, FRAME_COUNTER, RUNNING, XrBackend,
    backend::{
        BackendError, RunParams,
        input::interact,
        openxr::{helpers::try_apply_chroma_key, lines::LinePool, overlay::OpenXrOverlayData},
        task::{OpenXrTask, OverlayTask, TaskType},
    },
    config::{save_settings, save_state},
    graphics::{GpuFutures, init_openxr_graphics},
    overlays::{hand_frame, toast::Toast, watch::WATCH_NAME},
    state::AppState,
    windowing::{
        backend::{RenderResources, RenderTarget, ShouldRender},
        manager::OverlayWindowManager,
    },
};

mod blocker;
mod controller_mesh;
mod controllers;
mod helpers;
mod idle_poweroff;
mod input;
mod lines;
pub mod monado_state;
mod overlay;
mod playspace;
mod skybox;
mod swapchain;
mod tracker_feed;

const VIEW_TYPE: xr::ViewConfigurationType = xr::ViewConfigurationType::PRIMARY_STEREO;

struct XrState {
    instance: xr::Instance,
    session: xr::Session<xr::Vulkan>,
    predicted_display_time: xr::Time,
    fps: f32,
    stage: Arc<xr::Space>,
    view: Arc<xr::Space>,
}

/// True when a client other than wayvr (a game / app, not an overlay) has an active session
fn foreign_client_running(monado: &mut libmonado::Monado) -> bool {
    use libmonado::{ClientLogic, ClientState};
    let Ok(clients) = monado.clients() else {
        return false;
    };
    for mut c in clients {
        let (Ok(name), Ok(state)) = (c.name(), c.state()) else {
            continue;
        };
        if name == "wayvr" || state.contains(ClientState::ClientSessionOverlay) {
            continue;
        }
        if state.contains(ClientState::ClientSessionActive) || state.contains(ClientState::ClientSessionVisible) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
pub fn openxr_run(args: &Args, params: RunParams) -> Result<(), BackendError> {
    idle_poweroff::spawn();
    let (xr_instance, system) = match helpers::init_xr() {
        Ok((xr_instance, system)) => (xr_instance, system),
        Err(e) => {
            if !args.wait {
                log::warn!("Will not use OpenXR: {e}");
            }
            return Err(BackendError::NotSupported);
        }
    };

    let feats = InterfaceFeats {
        passthru: xr_instance
            .exts()
            .fb_composition_layer_alpha_blend
            .is_some(),
        ..InterfaceFeats::default_for_backend(XrBackend::OpenXR)
    };

    let mut app = {
        let (gfx, gfx_extras) = init_openxr_graphics(xr_instance.clone(), system)?;
        AppState::from_graphics(gfx, gfx_extras, feats, params)?
    };

    app.session.no_autostart = args.no_autostart;

    let modes = xr_instance.enumerate_environment_blend_modes(system, VIEW_TYPE)?;

    if args.show {
        app.session.config.tutorial_graduated = true;
        app.tasks.enqueue_at(
            TaskType::Overlay(OverlayTask::ShowHide),
            Instant::now().add(Duration::from_secs(1)),
        );
    }

    let mut overlays = OverlayWindowManager::<OpenXrOverlayData>::new(&mut app, args.headless)?;
    let mut lines = LinePool::new(&app)?;
    // size of one eye of the controller-model layer: what the runtime recommends
    let controller_extent = xr_instance
        .enumerate_view_configuration_views(system, VIEW_TYPE)
        .ok()
        .and_then(|v| v.first().copied())
        .map_or([1440, 1600], |v| {
            [
                v.recommended_image_rect_width.clamp(512, 2400),
                v.recommended_image_rect_height.clamp(512, 2400),
            ]
        });
    let mut controllers = controllers::ControllerRenderer::new(&app, controller_extent)
        .map_err(|e| log::error!("Controller models are off: {e:#}"))
        .ok();
    let mut current_lines = Vec::with_capacity(2);

    let mut delete_queue = vec![];

    app.late_init();

    let mut hmd_placed = false;
    let mut hmd_steady = 0u32;
    let mut hmd_last: Option<glam::Vec3A> = None;
    let mut playspace_mover = playspace::PlayspaceMover::new();

    let mut blocker = app
        .monado_state
        .as_ref()
        .map(|m| blocker::InputBlocker::new(&m.ipc));

    let (session, mut frame_wait, mut frame_stream) = unsafe {
        let raw_session = helpers::create_overlay_session(
            &xr_instance,
            system,
            &xr::vulkan::SessionCreateInfo {
                instance: app.gfx.instance.handle().as_raw() as _,
                physical_device: app.gfx.device.physical_device().handle().as_raw() as _,
                device: app.gfx.device.handle().as_raw() as _,
                queue_family_index: app.gfx.queue_gfx.queue_family_index(),
                queue_index: 0,
            },
        )?;
        xr::Session::from_raw(xr_instance.clone(), raw_session, Box::new(()))
    };

    let stage =
        session.create_reference_space(xr::ReferenceSpaceType::STAGE, xr::Posef::IDENTITY)?;

    let view = session.create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)?;

    let mut xr_state = XrState {
        instance: xr_instance,
        session,
        predicted_display_time: xr::Time::from_nanos(0),
        fps: 30.0,
        stage: Arc::new(stage),
        view: Arc::new(view),
    };

    let mut skybox: Option<Skybox> = None;

    let pointer_lines = [
        lines.allocate(&xr_state, &app)?,
        lines.allocate(&xr_state, &app)?,
    ];
    // the four sides of the picture frame between the hands
    let frame_lines = [
        lines.allocate(&xr_state, &app)?,
        lines.allocate(&xr_state, &app)?,
        lines.allocate(&xr_state, &app)?,
        lines.allocate(&xr_state, &app)?,
    ];

    let watch_id = overlays.lookup(WATCH_NAME).unwrap(); // want panic

    let mut input_source = input::OpenXrInputSource::new(&xr_state)?;

    let mut session_running = false;
    let mut event_storage = xr::EventDataBuffer::new();

    let mut next_device_update = Instant::now();
    let mut idle_check_at = Instant::now();
    let mut no_foreign_client = false;
    let mut due_tasks = VecDeque::with_capacity(4);

    let mut fps_counter: VecDeque<Instant> = VecDeque::new();

    let mut main_session_visible = false;
    let mut environment_blend_mode = modes[0];
    let mut last_frame_time = Instant::now();

    'main_loop: loop {
        let now = Instant::now();
        app.delta_time = (now.duration_since(last_frame_time).as_secs_f32()).clamp(0.001, 0.2); // 5 - 1000 fps
        last_frame_time = now;
        let cur_frame = FRAME_COUNTER.fetch_add(1, Ordering::Relaxed);

        if !RUNNING.load(Ordering::Relaxed) {
            log::warn!("Received shutdown signal.");
            match xr_state.session.request_exit() {
                Ok(()) => log::info!("OpenXR session exit requested."),
                Err(xr::sys::Result::ERROR_SESSION_NOT_RUNNING) => break 'main_loop,
                Err(e) => {
                    log::error!("Failed to request OpenXR session exit: {e}");
                    break 'main_loop;
                }
            }
        }

        while let Some(event) = xr_state.instance.poll_event(&mut event_storage)? {
            match event {
                xr::Event::SessionStateChanged(e) => {
                    // Session state change is where we can begin and end sessions, as well as
                    // find quit messages!
                    log::info!("entered state {:?}", e.state());
                    match e.state() {
                        xr::SessionState::READY => {
                            xr_state.session.begin(VIEW_TYPE)?;
                            session_running = true;
                            reconfigure_environment_blend(
                                &app,
                                &xr_state,
                                &modes,
                                &mut skybox,
                                &mut environment_blend_mode,
                                main_session_visible,
                            );
                        }
                        xr::SessionState::STOPPING => {
                            xr_state.session.end()?;
                            session_running = false;
                        }
                        xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                            break 'main_loop;
                        }
                        _ => {}
                    }
                }
                xr::Event::InstanceLossPending(_) => {
                    break 'main_loop;
                }
                xr::Event::EventsLost(e) => {
                    log::warn!("lost {} events", e.lost_event_count());
                }
                xr::Event::MainSessionVisibilityChangedEXTX(e) => {
                    main_session_visible = e.visible();
                    reconfigure_environment_blend(
                        &app,
                        &xr_state,
                        &modes,
                        &mut skybox,
                        &mut environment_blend_mode,
                        main_session_visible,
                    );
                }
                _ => {}
            }
        }

        if app.monado_state.is_some() && next_device_update <= Instant::now() {
            let changed = OpenXrInputSource::update_devices(&mut app);
            if changed {
                overlays.devices_changed(&mut app)?;
            }
            next_device_update = Instant::now() + Duration::from_secs(8);
        }

        if !session_running {
            std::thread::sleep(Duration::from_millis(100));
            log::trace!("session not running: continue");
            continue 'main_loop;
        }

        log::trace!("xrWaitFrame");
        let xr_frame_state = frame_wait.wait()?;
        log::trace!("xrBeginFrame");
        frame_stream.begin()?;

        xr_state.predicted_display_time = xr_frame_state.predicted_display_time;
        xr_state.fps = {
            fps_counter.push_back(Instant::now());

            while let Some(time) = fps_counter.front() {
                if time.elapsed().as_secs_f32() > 1. {
                    fps_counter.pop_front();
                } else {
                    break;
                }
            }

            let total_elapsed = fps_counter
                .front()
                .map_or(0f32, |time| time.elapsed().as_secs_f32());

            fps_counter.len() as f32 / total_elapsed
        };

        if !xr_frame_state.should_render {
            log::trace!("xrEndFrame");
            frame_stream.end(
                xr_frame_state.predicted_display_time,
                environment_blend_mode,
                &[],
            )?;
            continue 'main_loop;
        }

        app.input_state.pre_update();
        input_source.update(&xr_state, &mut app)?;
        app.input_state.post_update(&app.session);

        if let Some(ref mut blocker) = blocker {
            blocker.update(&mut app);
        }

        // the first placement waits until the head pose is real and steady (about half a second):
        // right after start Monado may still report a zero or jumping pose
        if !hmd_placed {
            let hmd = app.input_state.hmd;
            let sane = hmd.translation.is_finite()
                && hmd.translation.y > 0.3
                && (hmd.matrix3.determinant() - 1.0).abs() < 0.05
                && hmd_last.is_none_or(|p: glam::Vec3A| p.distance(hmd.translation) < 0.05);
            hmd_last = Some(hmd.translation);
            hmd_steady = if sane { hmd_steady + 1 } else { 0 };
            if hmd_steady >= 45 {
                hmd_placed = true;
                overlays.place_for_hmd(&mut app);
            }
        }

        if app
            .input_state
            .pointers
            .iter()
            .any(|p| p.now.show_hide && !p.before.show_hide)
        {
            overlays.show_hide(&mut app);
        }

        if app
            .input_state
            .pointers
            .iter()
            .any(|p| p.now.toggle_dashboard && !p.before.toggle_dashboard)
        {
            app.tasks
                .enqueue(TaskType::Overlay(OverlayTask::ToggleDashboard));
        }

        // The hands and the headset were located under the offset of the last frame; the space may be moved
        // right here, and the layers are put in the moved space. Bring the poses along, or everything that
        // follows a hand (the watch, controller and tracker models) trails by one step of the move.
        playspace_mover.refresh_offset(&mut app);
        let located_under = playspace::offset_now();
        playspace_mover.update(&mut overlays, &mut app);
        let moved = playspace::offset_now();
        wlx_common::room::set_space("monado", &moved, &playspace_mover.home());
        if moved != located_under {
            let d = moved.inverse() * located_under;
            app.input_state.hmd = d * app.input_state.hmd;
            for p in &mut app.input_state.pointers {
                p.pose = d * p.pose;
                p.raw_pose = d * p.raw_pose;
            }
            for g in input_source.grip_poses.iter_mut().flatten() {
                *g = d * *g;
            }
        }

        for o in overlays.values_mut() {
            o.after_input(&mut app)?;
        }

        #[cfg(feature = "osc")]
        if let Some(ref mut sender) = app.osc_sender {
            let _ = sender.send_params(&overlays, &app.input_state.devices);
        }

        let (_, views) = xr_state.session.locate_views(
            VIEW_TYPE,
            xr_frame_state.predicted_display_time,
            &xr_state.stage,
        )?;

        app.input_state.eyes = helpers::eyes_from_views(&views);

        let ipd = helpers::ipd_from_views(&views);
        if (app.input_state.ipd - ipd).abs() > 0.05 {
            log::info!("IPD changed: {} -> {}", app.input_state.ipd, ipd);
            app.input_state.ipd = ipd;
            // one window while the knob is turned: only the first change fades in
            static LAST_IPD_TOAST: std::sync::Mutex<Option<std::time::Instant>> =
                std::sync::Mutex::new(None);
            let visible = LAST_IPD_TOAST
                .lock()
                .ok()
                .and_then(|mut l| {
                    let v = l.is_some_and(|t| t.elapsed().as_secs_f32() < 1.2);
                    *l = Some(std::time::Instant::now());
                    Some(v)
                })
                .unwrap_or(false);
            Toast::new(
                ToastTopic::IpdChange,
                Some(Translation::from_raw_text("IPD")),
                Translation::from_raw_text_string(format!("{ipd:.1} mm")),
            )
            .with_timeout(1.5)
            .with_entry(!visible)
            .submit(&mut app);
        }

        overlays.update_magnets(&mut app);
        overlays.update_room(&mut app);
        overlays.update_new_screens(&mut app);
        overlays.update_hand_frame(&mut app);
        overlays.sync_trackers_to_watch();
        overlays.values_mut().for_each(|o| o.config.tick(&mut app));

        current_lines.clear();

        let haptics = interact(&mut overlays, &mut app, &mut current_lines);
        for (idx, haptics) in haptics.iter().enumerate() {
            if let Some(haptics) = haptics {
                input_source.haptics(&xr_state, idx, haptics);
            }
        }
        for (idx, line) in current_lines.iter().enumerate() {
            lines.draw_between(
                pointer_lines[idx],
                line.a,
                line.b,
                line.mode as usize + 1,
                app.input_state.hmd,
            );
        }
        if let Some(frame) = hand_frame::outline() {
            for (i, line) in frame_lines.iter().enumerate() {
                let (a, b) = (frame.corners[i], frame.corners[(i + 1) % 4]);
                lines.draw_between(*line, a, b, frame.color, app.input_state.hmd);
            }
        }

        app.hid_provider.inner.commit();

        let watch = overlays.mut_by_id(watch_id).unwrap(); // want panic
        if watch.config.active_state.is_none() {
            watch.config.activate(&mut app, true);
        }
        let watch_state = watch.config.active_state.as_mut().unwrap();
        let watch_transform = watch_state.transform;
        if watch_state.alpha < 0.05 || !app.session.config.enable_watch {
            //FIXME: Temporary workaround for Monado bug
            watch_state.transform = Affine3A::from_scale(Vec3 {
                x: 0.001,
                y: 0.001,
                z: 0.001,
            });
            watch_state.alpha = 0.02; // visible but not really. Monado freaks out if no layers are submitted.
        }

        if let Err(e) =
            crate::ipc::events::tick_events::<OpenXrOverlayData>(&mut app, &mut overlays)
        {
            log::error!("WayVR IPC tick_events failed: {e:?}");
        }

        // Begin rendering
        let mut futures = GpuFutures::default();

        if !main_session_visible && let Some(skybox) = skybox.as_mut() {
            skybox.render(&xr_state, &app, &mut futures)?;
        }

        let pointing = app
            .input_state
            .pointers
            .iter()
            .any(|p| p.interaction.hovered_id.is_some() || p.interaction.grabbed.is_some());
        for o in overlays.values_mut() {
            o.data.cur_visible = false;
            if o.config
                .active_state
                .as_ref()
                .is_none_or(|s| s.alpha < 0.01)
            {
                log::trace!("{}: hidden, skip render", o.config.name);
                continue;
            }

            if !o.data.init {
                log::trace!("{}: init", o.config.name);
                o.init(&mut app)?;
                o.data.init = true;
            }

            // eco mode: while nothing is pointed at, redraw each overlay only ~20 times a second
            // (not the real room: it has to be smooth)
            let eco_skip = app.session.config.eco_mode
                && *o.config.name != *crate::overlays::camera::CAMERA_NAME
                && !pointing
                && o.data.swapchain.is_some()
                && o.data
                    .last_eco_render
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(50));
            let should_render = !eco_skip && matches!(o.should_render(&mut app)?, ShouldRender::Should);
            if should_render {
                o.data.last_eco_render = Some(Instant::now());
            }
            log::trace!("{}: should_render returned: {should_render}", o.config.name);

            if should_render {
                log::trace!("{}: render new frame", o.config.name);
                let meta = o.config.backend.frame_meta().unwrap(); // want panic
                let stereo = !matches!(meta.stereo, StereoMode::None);
                let wsi = o.ensure_swapchain_acquire(&app, &xr_state, meta.extent, stereo)?;
                let tgt = RenderTarget { views: wsi.views };
                let mut rdr = RenderResources::new(app.gfx.clone(), tgt, &meta)?;
                o.render(&mut app, &mut rdr)?;
                futures.execute_results(rdr.end()?)?;
            } else if o.data.swapchain.is_none() {
                log::trace!("{}: not showing due to missing swapchain", o.config.name);
                continue;
            } else {
                log::trace!("{}: showing stale frame", o.config.name);
            }
            o.data.cur_visible = true;
        }

        lines.render(&app, &mut futures)?;

        // 3D controller models: while a monitor (screen / mirror) is shown, or in the empty home
        // (no foreign app running). Trackers are drawn by the renderer regardless of this.
        if idle_check_at <= Instant::now() {
            idle_check_at = Instant::now() + Duration::from_millis(250);
            if let Some(m) = app.monado_state.as_mut() {
                no_foreign_client = !foreign_client_running(&mut m.ipc);
            }
        }
        let show_controllers = no_foreign_client
            || overlays.values().any(|o| {
                o.data.cur_visible
                    && matches!(
                        o.config.category,
                        crate::windowing::window::OverlayCategory::Screen
                            | crate::windowing::window::OverlayCategory::Mirror
                    )
            });
        if let Some(c) = controllers.as_mut() {
            c.render(
                &app,
                &xr_state,
                &views,
                &input_source.grip_poses,
                &input_source.hand_inputs,
                show_controllers && !hand_frame::taking_picture(),
                &mut futures,
            );
        }
        futures.wait()?;
        if let Some(c) = controllers.as_mut() {
            c.release()?;
        }
        // End rendering

        if let Some(monado_state) = &mut app.monado_state {
            monado_state.update();
            app.frame_stats = monado_state.frame_stats;
        }

        // Layer composition
        let mut layers = vec![];
        if !main_session_visible && let Some(skybox) = skybox.as_mut() {
            for (idx, layer) in skybox.present(&xr_state, &app)?.into_iter().enumerate() {
                layers.push(((idx as f32).mul_add(-50.0, 200.0), layer));
            }
        }

        // the controller models go just under the watch, so a watch on the wrist is never covered
        let mut watch_key: Option<f32> = None;
        for o in overlays.values_mut() {
            if !o.data.cur_visible {
                continue;
            }
            // unwrap: above if only passes if active_state is some
            let active_state = o.config.active_state.as_ref().unwrap();
            let dist_sq = (app.input_state.hmd.translation - active_state.transform.translation)
                .length_squared()
                + (100f32 - o.config.z_order as f32)
                // the real room is behind everything of ours (walls and menus stay on top of it), but before
                // the sky of the empty home (150 and more)
                + if *o.config.name == *crate::overlays::camera::CAMERA_NAME { 40.0 } else { 0.0 };
            if !dist_sq.is_normal() {
                o.data.swapchain.as_mut().unwrap().ensure_image_released()?;
                continue;
            }
            if *o.config.name == *WATCH_NAME {
                watch_key = Some(dist_sq);
            }
            for layer in o.present(&xr_state)? {
                layers.push((dist_sq, layer));
            }
        }

        let controller_views = controllers.as_ref().and_then(|c| c.layer_views(&views));
        if let Some(cv) = controller_views.as_ref() {
            layers.push((
                watch_key.map_or(0.5, |k| k + 0.001),
                CompositionLayer::Projection(
                    xr::CompositionLayerProjection::new()
                        .layer_flags(xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA)
                        .space(&xr_state.stage)
                        .views(cv),
                ),
            ));
        }

        for layer in lines.present(&xr_state)? {
            layers.push((0.0, layer));
        }
        // End layer composition

        // Begin layer submit
        layers.sort_by(|a, b| b.0.total_cmp(&a.0));

        let frame_ref = layers
            .iter()
            .map(|f| match f.1 {
                CompositionLayer::Quad(ref l) => l as &xr::CompositionLayerBase<xr::Vulkan>,
                CompositionLayer::Projection(ref l) => l as &xr::CompositionLayerBase<xr::Vulkan>,
                CompositionLayer::Cylinder(ref l) => l as &xr::CompositionLayerBase<xr::Vulkan>,
                CompositionLayer::Equirect2(ref l) => l as &xr::CompositionLayerBase<xr::Vulkan>,
            })
            .collect::<Vec<_>>();

        log::trace!("xrEndFrame");
        frame_stream.end(
            xr_state.predicted_display_time,
            environment_blend_mode,
            &frame_ref,
        )?;
        // End layer submit

        app.tick();
        app.tasks.retrieve_due(&mut due_tasks);
        while let Some(task) = due_tasks.pop_front() {
            match task {
                TaskType::Global(task) => {
                    task(&mut app);
                }
                TaskType::Input(task) => {
                    app.input_state.handle_task(task);
                }
                TaskType::Overlay(task) => {
                    overlays.handle_task(&mut app, task)?;
                }
                TaskType::Playspace(task) => {
                    playspace_mover.handle_task(&mut app, &mut overlays, task);
                }
                TaskType::OpenXR(task) => {
                    if matches!(task, OpenXrTask::EnvironmentChanged) {
                        reconfigure_environment_blend(
                            &app,
                            &xr_state,
                            &modes,
                            &mut skybox,
                            &mut environment_blend_mode,
                            main_session_visible,
                        );
                    }
                }
                #[cfg(feature = "openvr")]
                TaskType::OpenVR(_) => {}
            }
        }

        while let Some(o) = overlays.pop_dropped() {
            delete_queue.push((o, cur_frame + 5));
        }

        delete_queue.retain(|(_, frame)| *frame > cur_frame);

        //FIXME: Temporary workaround for Monado bug
        let watch = overlays.mut_by_id(watch_id).unwrap(); // want panic

        if let Some(state) = watch.config.active_state.as_mut() {
            state.transform = watch_transform;
        }
        if !app.session.config.enable_watch {
            watch.config.deactivate();
        }
    } // main_loop

    if let (Some(blocker), Some(monado)) = (blocker, app.monado_state.as_mut()) {
        blocker.unblock(&mut monado.ipc);
    }

    overlays.persist_layout(&mut app);
    if let Err(e) = save_state(&app.session.config) {
        log::error!("Could not save state: {e:?}");
    }
    if app.session.config_dirty {
        save_settings(&app.session.config)?;
        app.session.config_dirty = false;
    }

    Ok(())
}

pub(super) enum CompositionLayer<'a> {
    Projection(xr::CompositionLayerProjection<'a, xr::Vulkan>),
    Quad(xr::CompositionLayerQuad<'a, xr::Vulkan>),
    Cylinder(xr::CompositionLayerCylinderKHR<'a, xr::Vulkan>),
    Equirect2(xr::CompositionLayerEquirect2KHR<'a, xr::Vulkan>),
}

// applies chroma key settings.
// if chroma key or passthrough is enabled, use alpha env blend
// if alpha blend is not used and skybox is enabled, use skybox
fn reconfigure_environment_blend(
    app: &AppState,
    xr_state: &XrState,
    modes: &[xr::EnvironmentBlendMode],
    skybox: &mut Option<Skybox>,
    environment_blend_mode: &mut xr::EnvironmentBlendMode,
    main_session_visible: bool,
) {
    let has_chroma_key = try_apply_chroma_key(app);

    *environment_blend_mode = {
        if modes.contains(&xr::EnvironmentBlendMode::ALPHA_BLEND)
            && (app.session.config.use_passthrough || has_chroma_key)
        {
            xr::EnvironmentBlendMode::ALPHA_BLEND
        } else {
            modes[0]
        }
    };

    let want_skybox = *environment_blend_mode == xr::EnvironmentBlendMode::OPAQUE
        && app.session.config.use_skybox
        && !main_session_visible;

    if want_skybox {
        if let Some(curr_skybox) = skybox.as_ref() {
            if curr_skybox.needs_recreate(app) {
                *skybox = None;
                log::debug!("Allocating skybox.");
                *skybox = create_skybox(xr_state, app);
            }
        } else {
            log::debug!("Allocating skybox.");
            *skybox = create_skybox(xr_state, app);
        }
    } else {
        log::debug!("Destroying skybox.");
        *skybox = None;
    }
}
