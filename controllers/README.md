# 3D controller models for WayVR (Monado / OpenXR)

WayVR can draw a 3D model over each real controller while its screens and menus are shown
(like SteamVR does). By default it shows the **Valve Index** controllers, using the model files
of your installed SteamVR. You can add your own models and textures.

> This feature and this document were created by an AI (Claude, by Anthropic) for the
> Lokinya build of WayVR. Please check the result with your own eyes.

## Where models live

```
~/.config/wayvr/controllers/
    README.md                 <- this file (copied on the first start)
    selected.json             <- the choice made in the settings tab (written by WayVR)
    example-wand/             <- the template; copy it to start your own
        manifest.json
        wand.obj
        wand.png
    my-model/                 <- your model: any folder name with a manifest.json
        manifest.json
        ...
```

In VR: WayVR menu -> Settings -> **Контролери** (Controllers): on/off and a card per model.
The choice is applied at once, no restart. Press "Оновити список" after adding a folder.

## manifest.json

```json
{
  "name": "My controllers",
  "author": "Your name",
  "description": "Optional, one line",
  "pose": "grip",
  "left":  { "model": "left.glb" },
  "right": {
    "model": "right.obj",
    "texture": "right.png",
    "scale": 1.0,
    "position": [0.0, 0.0, 0.0],
    "rotation": [0.0, 0.0, 0.0],
    "color": [1.0, 1.0, 1.0, 1.0]
  },
  "mirror_left_from_right": false
}
```

| Field | Meaning |
|---|---|
| `name`, `author`, `description` | Shown on the card. |
| `pose` | `"grip"` (default; the hand holding the controller) or `"aim"` (the pointing ray). Offsets are measured from it. |
| `left`, `right` | One entry per hand. A hand without an entry is not drawn. |
| `mirror_left_from_right` | `true`: no `left` entry needed, the left controller shows the `right` model mirrored. |
| `model` | `.obj` or `.glb` (binary glTF). `.gltf` works if its `.bin` and pictures lie beside it. Path is relative to the folder. |
| `texture` | PNG or JPG, optional. For `.glb` the picture inside the file is used when this is not set. Big pictures are shrunk to 1024 px. |
| `scale` | Multiplier (default 1). **The model must be in meters**: a controller is about 0.15 m long. |
| `position` | Offset in meters from the pose, in the model's own axes. |
| `rotation` | Degrees around x, y, z (applied in that order). |
| `color` | `[r, g, b, a]`, 0..1, multiplies the texture (with no texture it is the colour of the model). Default white. |

## Axes (important)

The model is placed with the OpenXR **grip** pose as its origin:

* `+X` to the right, `+Y` up, **`-Z` forward** (the way the fingers/pointer point), `+Z` towards your wrist.
* The origin should be the middle of the palm. In Blender (Y up when exporting glTF) a controller
  that lies flat, its front pointing to `-Z`, and its palm at the origin, needs no `position`/`rotation`.
* For OBJ exported from Blender use: Forward = `-Z`, Up = `Y`. Check the **UV** is exported.

If the model sits in the wrong place in your hand, tweak `position` (a few millimeters at a time)
and `rotation` and press "Оновити список" / re-select the model — the change is read when the model is selected again.

## What is supported

* Triangles, normals and one UV set (`TEXCOORD_0`). Quads/polygons in OBJ are split into triangles.
  OBJ without normals gets flat shading. `.mtl` files are ignored: use `texture` and `color`.
* **One texture and one colour for the whole model** (the first material of the file). Merge your
  materials/atlas into one picture for now.
* glTF: node transforms are applied; no skins, animations or moving buttons (the model is static).
* Fixed simple lighting; no transparency sorting (the alpha of `color` fades the whole model).
* Big models are fine (the Index one has 26 000 triangles), but keep textures under 2048 px.

## Making a model with a generator (for scripts/AI)

Write an `.obj` (`v`, `vt`, `vn`, `f v/vt/vn`) and a PNG, then a `manifest.json` as above.
`example-wand/` was produced exactly like this: ~20 lines of Python made the OBJ and the PNG.

## The built-in Valve Index model

Id `valve-index`. It reads `valve_controller_knu_1_0_{left,right}.obj` and `..._diff.png` from
`<Steam>/steamapps/common/SteamVR/drivers/indexcontroller/resources/rendermodels/` and is only listed when
SteamVR is installed (the files belong to Valve and are not part of WayVR). It is animated like in SteamVR: trigger, grip, thumbstick, trackpad touch, A, B and system buttons move. User models are static for now. Its offset from the OpenXR
grip pose is `INDEX_OFFSET_POSITION` in `wlx-common/src/controller_models.rs`.
