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
- Dashboard Monado tab, stereo mode of screens (Monado only).
- Grab/hand input source: OpenXR actions vs SteamVR bindings (behaviour must feel the same).

## Audit 2026-11-23 (main loops + input of both backends)
Same in both now: first placement after a steady head pose, ping game pid, floor button (one-shot, 5 s),
keyboard magnet to screens (`update_magnets`, was SteamVR-only), watch FPS, tracker list on the watch.
Still different on purpose: space drag/rotate/gravity/snap-turn (Monado only), `monado_state`, controller/tracker
3D models, idle power-off, skybox/passthrough, dashboard Monado tab.
