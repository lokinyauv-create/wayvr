//! A panel normally gets the size of its overlay along its longer side, so it grows or shrinks as soon as
//! rows appear in it or fold away. With `FixedScale` its pixels always have the same size in the world
//! and one element of it never moves. Pure maths. Created with Claude (AI).

use glam::{Affine2, Affine3A, Quat, Vec2, Vec3, vec2, vec3};

#[derive(Clone, Copy, Debug)]
pub struct FixedScale {
    /// id of the element whose top edge keeps its place
    pub anchor_id: &'static str,
    /// this many pixels are as long as the scale of the overlay
    pub px_per_unit: f32,
    /// how high over the origin of the overlay that edge is, in units (1 unit = the scale of the overlay)
    pub anchor_y: f32,
}

/// Where the picture of the panel is, relative to the overlay's own transform
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// length of the longer side of the picture, in units
    pub scale: f32,
    /// middle of the picture, in units (x right, y up)
    pub offset: Vec2,
}

impl Default for Fit {
    fn default() -> Self {
        Self {
            scale: 1.0,
            offset: Vec2::ZERO,
        }
    }
}

impl FixedScale {
    /// `extent` = size of the picture, `anchor_top` = the anchor's top edge from the top of the picture (pixels)
    pub fn fit(&self, extent: [u32; 2], anchor_top: f32) -> Fit {
        let longer = extent[0].max(extent[1]).max(1) as f32;
        let up_from_middle = (extent[1] as f32).mul_add(0.5, -anchor_top) / self.px_per_unit;
        Fit {
            scale: longer / self.px_per_unit,
            offset: vec2(0.0, self.anchor_y - up_from_middle),
        }
    }
}

impl Fit {
    /// Goes after the overlay's own transform
    pub fn transform(&self) -> Affine3A {
        Affine3A::from_scale_rotation_translation(
            Vec3::splat(self.scale),
            Quat::IDENTITY,
            vec3(self.offset.x, self.offset.y, 0.0),
        )
    }

    /// A point of the overlay's plane → the same point relative to the picture (for the laser)
    pub fn to_picture(&self) -> Affine2 {
        Affine2::from_scale_angle_translation(
            Vec2::splat(1.0 / self.scale),
            0.0,
            -self.offset / self.scale,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windowing::backend::ui_transform;

    const FIXED: FixedScale = FixedScale {
        anchor_id: "clock",
        px_per_unit: 640.0,
        anchor_y: 0.3,
    };

    /// size of one pixel and the place of the pixel (x, y) in the overlay's units
    fn place(extent: [u32; 2], fit: Fit, px: Vec2) -> (f32, Vec2) {
        // how both VR backends size the picture: the longer side is the scale of the transform
        let longer = extent[0].max(extent[1]) as f32;
        let t = fit.transform();
        let one = t.matrix3.x_axis.length() / longer;
        let from_middle = vec2(
            px.x - extent[0] as f32 * 0.5,
            extent[1] as f32 * 0.5 - px.y,
        );
        (one, from_middle * one + vec2(t.translation.x, t.translation.y))
    }

    #[test]
    fn folding_changes_neither_the_size_nor_the_place() {
        // (picture, top of the clock): open, folded, batteries on two rows, folded with two rows
        let states = [
            ([466, 627], 81.0),
            ([466, 314], 81.0),
            ([466, 671], 125.0),
            ([466, 358], 125.0),
        ];
        let first = place(states[0].0, FIXED.fit(states[0].0, states[0].1), vec2(100.0, 81.0));
        for (extent, top) in states {
            let (one, at) = place(extent, FIXED.fit(extent, top), vec2(100.0, top));
            assert!((one - first.0).abs() < 1e-7, "pixel size changed at {extent:?}");
            assert!((at - first.1).length() < 1e-6, "the clock moved at {extent:?}: {at} {}", first.1);
        }
        assert!((first.0 - 1.0 / 640.0).abs() < 1e-7);
        assert!((first.1.y - FIXED.anchor_y).abs() < 1e-6);
    }

    #[test]
    fn the_laser_hits_what_is_drawn() {
        for (extent, top) in [([466u32, 627u32], 81.0), ([466, 314], 81.0), ([900, 200], 20.0)] {
            let fit = FIXED.fit(extent, top);
            let to_uv = ui_transform(extent) * fit.to_picture();
            for px in [vec2(0.0, 0.0), vec2(233.0, 97.0), vec2(extent[0] as f32, extent[1] as f32)] {
                let (_, at) = place(extent, fit, px);
                let uv = to_uv.transform_point2(at);
                let want = px / vec2(extent[0] as f32, extent[1] as f32);
                assert!((uv - want).length() < 1e-5, "{extent:?} {px}: {uv} instead of {want}");
            }
        }
    }

    #[test]
    fn without_a_fixed_scale_nothing_changes() {
        let fit = Fit::default();
        assert!(fit.transform().abs_diff_eq(Affine3A::IDENTITY, 0.0));
        assert!(fit.to_picture().abs_diff_eq(Affine2::IDENTITY, 0.0));
    }
}
