# Credits for the «Сакура» / «Фіолет» looks

Everything in these looks, except where the table says otherwise, was **created by Claude (AI, Anthropic)** at the request of Lokinya, who chose what to keep.

| Resource | Source | License |
|---|---|---|
| `dash-frontend/assets/dashboard/sakura_branch_gdj.svg` (cherry blossom branch used in the panel corner) | [«Cherry Blossoms» by GDJ, Openclipart #254453](https://openclipart.org/detail/254453/cherry-blossoms) (downloaded 2026-11-13). Only recoloured: the black branch to plum brown, pure white to soft pink | Public Domain (Openclipart: "100% Public Domain" / CC0) |
| `dash-frontend/assets/dashboard/sakura_branch.svg` (older own branch, unused now) | drawn from scratch by Claude | CC0 1.0 |
| `dash-frontend/assets/dashboard/sakura_flower.svg` (flower) | drawn from scratch by Claude | CC0 1.0 |
| `dash-frontend/assets/dashboard/sakura_petals.svg` (petals) | drawn from scratch by Claude | CC0 1.0 |
| Colour palettes «Сакура», «Фіолет» (`wgui/src/palette.rs`) | chosen by Claude, colours only | no third-party material |

Apart from that cherry blossom branch, no artwork from the internet is in these looks. The fonts are the ones WayVR already ships (Quicksand, SIL OFL).

## Keyboard word suggestions (dictionaries, downloaded at run time)

The virtual keyboard suggests words and fixes typos with Hunspell dictionaries. The dictionaries are **not
shipped** with WayVR: the program downloads them in the background (every few days) from the open
[wooorm/dictionaries](https://github.com/wooorm/dictionaries) repository into
`~/.local/share/wayvr/dictionaries/` together with each dictionary's own `license` file.

- Ukrainian (`uk_UA`): by Andriy Rysin and contributors (the `dict_uk` project), GNU GPL 3 (see `license` next to the dictionary).
- English (`en_US`): derived from SCOWL by Kevin Atkinson, a permissive (MIT / BSD-style) licence (see `license` next to the dictionary).
- Spell-checking engine: [`spellbook`](https://crates.io/crates/spellbook) by Nick Spain, MPL-2.0.
- The authoress's own words go to `~/.config/wayvr/user-dictionary.txt` (stays on her computer).

This feature was written by Claude (AI) for the authoress of this fork.

## «Рамка руками» (a photo, translation or QR code from a frame made with both hands)

The idea is from [VRHandsFrame](https://store.steampowered.com/app/2324090/VRHandsFrame/) by Eureka Works, a program for
Windows that has no version for desktop Linux. Only the *idea* and the way it is used were taken, from its public store
page, videos and manual; no code, pictures or sounds were copied. This is not an official version of VRHandsFrame.
The code, the icons and the shutter sound were made from scratch by Claude (AI) for the authoress of this fork.

- QR codes are read with [`rqrr`](https://crates.io/crates/rqrr) ((MIT or Apache-2.0) and ISC).
- The translation is made by a program that the user chooses (`hand_frame_translator`); nothing is sent anywhere by WayVR itself.

## «Кімната» (drawing the room)

- **RUBY** ([rubyhurricane](https://github.com/rubyhurricane)), the authoress of
  [Home Fortress Redactor](https://github.com/rubyhurricane/Home-Fortress-Redactor): Copyright © 2026 Ruby Hurricane, GNU GPL v3.0
  (the same licence as this fork, full text in [`LICENSE`](LICENSE)).
  - `wlx-common/src/room_chain.rs`: the idea (a line of shared corners, right-angle snapping, undo by snapshots) comes from
    her `WallBuilder.cs`, `WallJointSolver.cs`, `BoxBuildState.cs` and `Build/Ortho`. The code here is written from scratch.
  - `wlx-common/src/room_import.rs`: reads the `room.json` of her program.
  - `wlx-common/tests/hf_samples/*.json`: three sample files copied unchanged from the tests in her repository.
- **yshui** and **scaronni**, `index_camera_passthrough` and its fork (both MIT): how to read the lens data of the Valve Index
  cameras was learnt from them (`wlx-common/src/headset_camera.rs`).
- Some icons in `wayvr/src/assets/room/` and `dash-frontend/assets/dashboard/` name their source inside the file:
  - `more.svg`: [IconaMoon](https://creativecommons.org/licenses/by/4.0/) by Dariush Habibpour, CC BY 4.0;
  - `things.svg`: [Tabler Icons](https://github.com/tabler/tabler-icons/blob/master/LICENSE) by Paweł Kuna;
  - `ok.svg`, `trash.svg`, `watch_recenter.svg`: [Material Symbols](https://github.com/google/material-design-icons/blob/master/LICENSE) by Google.

## Changes taken from WayVR 26.12

Fixes carried over by hand (and adapted) from the original [wayvr-org/wayvr](https://github.com/wayvr-org/wayvr)
(GPL-3.0, the same licence as this fork), written by its authors: 48e4ed66, cf10cd98, 074d2de7, 573bd5da, 82565e97,
5f4c9779, 7394aed3, cc3f57c2, 4c4373bf, 18365366, 9dcdf852, 9bbe0196, a65b33fe, 1425ba20, bfad6821, 419f7c78,
12f466c1, f6ab0ca7, 721e5a77.

## Ideas taken from XSOverlay Tweak

Several small features were inspired by [chaixshot/xsoverlay-tweak](https://github.com/chaixshot/xsoverlay-tweak)
(MIT licence, a BepInEx plugin for XSOverlay): controller vibration on hover / key press / grab / click,
protection against a grabbed window slipping out of the hand, smoothing of hand- and head-following windows,
three presses to close a window, a lockable Ctrl key, a power-saving mode and a keyboard button on window panels.
Only the *ideas* were used; no code was copied. Everything here is written from scratch in Rust by Claude (AI) for
the authoress of this fork.
