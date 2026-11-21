# Credits for the «Сакура» / «Фіолет» looks

Everything in these looks was **created by Claude (AI, Anthropic)** at the request of Lokinya, who chose what to keep.

| Resource | Source | License |
|---|---|---|
| `dash-frontend/assets/dashboard/sakura_branch_gdj.svg` (cherry blossom branch used in the panel corner) | [«Cherry Blossoms» by GDJ, Openclipart #254453](https://openclipart.org/detail/254453/cherry-blossoms) (downloaded 2026-11-13). Only recoloured: the black branch to plum brown, pure white to soft pink | Public Domain (Openclipart: "100% Public Domain" / CC0) |
| `dash-frontend/assets/dashboard/sakura_branch.svg` (older own branch, unused now) | drawn from scratch by Claude | CC0 1.0 |
| `dash-frontend/assets/dashboard/sakura_flower.svg` (flower) | drawn from scratch by Claude | CC0 1.0 |
| `dash-frontend/assets/dashboard/sakura_petals.svg` (petals) | drawn from scratch by Claude | CC0 1.0 |
| Colour palettes «Сакура», «Фіолет» (`wgui/src/palette.rs`) | chosen by Claude, colours only | no third-party material |

No images or artwork from the internet were used, so no third-party licenses apply. The fonts are the ones WayVR already ships (Quicksand, SIL OFL).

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

## Ideas taken from XSOverlay Tweak

Several small features were inspired by [chaixshot/xsoverlay-tweak](https://github.com/chaixshot/xsoverlay-tweak)
(MIT licence, a BepInEx plugin for XSOverlay): controller vibration on hover / key press / grab / click,
protection against a grabbed window slipping out of the hand, smoothing of hand- and head-following windows,
three presses to close a window, a lockable Ctrl key, a power-saving mode and a keyboard button on window panels.
Only the *ideas* were used; no code was copied. Everything here is written from scratch in Rust by Claude (AI) for
the authoress of this fork.
