# Monado ↔ SteamVR parity (rule: ONE codebase, ONE AppImage)

- Development happens on branch `monado-build` only. `lokinya-build` is kept equal to it. No separate SteamVR build.
- Build + install: `./build-install.sh` (both backends, installs `~/Applications/WayVR-monado.AppImage`).
- A new feature goes into shared code (`overlays/`, `gui/`, `windowing/`, `backend/input.rs`), never only into
  `backend/openxr/`. If it needs runtime data, add the same data source to `backend/openvr/` in the same commit
  (example: game pid for ping — OpenXR layer file on Monado, `GetCumulativeStats` pid on SteamVR).
- After each change run `./scripts-parity-check.sh`: it lists code that depends on the runtime. Every line must
  be on the allowed list below.

## Allowed runtime differences
- 3D controller/tracker models, tracker feed (SteamVR draws its own).
- Zone/floor moving (SteamVR: never, by decision; Monado: fix floor, gravity).
- Watch button «Я тут» (`recenter`, `::PlayspaceRecenter`): moves the zone on Monado only (exempt from the «Зона лише в грі» gate);
  on SteamVR the press shows a toast «Лише в Monado» (openvr/playspace.rs) instead of doing nothing.
- Dashboard Monado tab, stereo mode of screens (Monado only).
- Grab/hand input source: OpenXR actions vs SteamVR bindings (behaviour must feel the same).
- «Рамка руками» (`overlays/hand_frame.rs`): one code for both, only the source of the picture differs (`Source`).
  Monado: the quiet screenshot of our Monado fork (SIGUSR2, `latest.png`) = the whole left eye with every overlay in it.
  SteamVR: `IVRScreenshots::TakeStereoScreenshot` = the picture of the game for both eyes, without overlays.
  So only on Monado our own things are hidden while the picture is taken (`taking_picture()`: outline, hint,
  controller models, messages); on SteamVR that costs nothing.

## 2026-12-30
«Кімната» finds its place from the raw tracking space (`wlx_common::room::set_space`). One code; only the source of
the offset differs: Monado = the stage offset, SteamVR = the headset asked in the raw and in the standing universe.
`Pointer::pos_seen` (measured, not guessed): Monado = POSITION_TRACKED, SteamVR = `TrackingResult_Running_OK`.
**Not checked in a headset yet.**

## 2026-12-26
Same on both: the watch stays where it was hung (`watch_place`, kept between runs), «Закріпити», folding the buttons
without a change of the scale (`gui/panel/fixed_scale.rs`), «Рамка руками», the new watch button.
Also: the side panels stay on the forearm side of a watch on the right wrist, `ping` waits 2 s when there is no network.
Checked with a simulated headset on Monado (its `remote` driver). **Not checked on SteamVR yet**: the screenshot of
«Рамка руками», smoothing of the lasers (`backend/openvr/input.rs`) and the new scroll binding (`res/actions_binding_*.json`).

## Audit 2026-11-23 (main loops + input of both backends)
Same in both now: first placement after a steady head pose, ping game pid, floor button (one-shot, 5 s),
keyboard magnet to screens (`update_magnets`, was SteamVR-only), watch FPS, tracker list on the watch.
Still different on purpose: space drag/rotate/gravity/snap-turn (Monado only), `monado_state`, controller/tracker
3D models, idle power-off, skybox/passthrough, dashboard Monado tab.

## Headset camera near a wall (2026-12-30)
`overlays/camera.rs` is shared and is fed by `subsystem/headset_camera.rs` (V4L2, not the runtime). Difference: OpenXR shows
each eye its own camera, OpenVR one (left) picture for both eyes: the overlay crate has no side-by-side flag yet.
The OpenVR side has only been compiled, never run.
