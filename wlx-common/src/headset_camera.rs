//! The mathematics of the front cameras of the Valve Index: where a point in front of the head is in the picture.
//!
//! Every headset carries its own measurements, SteamVR keeps them in `config/lighthouse/<serial>/config.json`.
//! The lens is the usual fisheye model with four coefficients (Kannala-Brandt); how to read this file was learnt
//! from index_camera_passthrough by yshui and its fork by scaronni (both MIT).
//! Created with Claude (AI).

use anyhow::Context;
use glam::{Affine3A, Mat3A, Vec3, Vec3A};
use serde_json::Value;

/// a camera: x right, y down, z forward, like in its picture
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
	/// pixels
	pub focal: [f32; 2],
	pub center: [f32; 2],
	pub size: [f32; 2],
	pub k: [f32; 4],
	/// head (x right, y up, z back) → camera
	pub from_head: Affine3A,
}

impl Camera {
	/// the pixel of a point given in the frame of the camera (the shader does the same)
	pub fn pixel(&self, p: Vec3A) -> [f32; 2] {
		let r = p.x.hypot(p.y);
		if r < 1e-6 {
			return self.center;
		}
		let t = r.atan2(p.z);
		let t2 = t * t;
		let d = t * (1.0 + t2 * (self.k[0] + t2 * (self.k[1] + t2 * (self.k[2] + t2 * self.k[3]))));
		[self.focal[0] * d * p.x / r + self.center[0], self.focal[1] * d * p.y / r + self.center[1]]
	}
}

fn num(v: &Value, what: &str) -> anyhow::Result<f32> {
	let n = v[what].as_f64().with_context(|| format!("no {what}"))? as f32;
	anyhow::ensure!(n.is_finite(), "{what} is not a number");
	Ok(n)
}

fn vec3(v: &Value, what: &str) -> anyhow::Result<Vec3A> {
	let a = v[what].as_array().filter(|a| a.len() == 3).with_context(|| format!("no {what}"))?;
	let f = |i: usize| a[i].as_f64().map(|x| x as f32).filter(|x| x.is_finite()).with_context(|| format!("bad {what}"));
	Ok(Vec3A::new(f(0)?, f(1)?, f(2)?))
}

/// a pose written as two axes and a point
fn pose(v: &Value) -> anyhow::Result<Affine3A> {
	let z = vec3(v, "plus_z")?.try_normalize().context("plus_z is zero")?;
	let x = vec3(v, "plus_x")?;
	let x = (x - z * x.dot(z)).try_normalize().context("plus_x is along plus_z")?;
	Ok(Affine3A { matrix3: Mat3A::from_cols(x, z.cross(x), z), translation: vec3(v, "position")? })
}

/// left and right camera from the text of a `config.json`
pub fn parse(text: &str) -> anyhow::Result<[Camera; 2]> {
	let v: Value = serde_json::from_str(text)?;
	let head = pose(&v["head"]).context("head")?;
	let list = v["tracked_cameras"].as_array().context("this device has no cameras")?;
	let one = |name: &str| -> anyhow::Result<Camera> {
		let c = list.iter().find(|c| c["name"] == name).with_context(|| format!("no {name} camera"))?;
		let i = &c["intrinsics"];
		let k = i["distort"]["coeffs"].as_array().filter(|k| k.len() == 4).context("no lens")?;
		let mut kk = [0.0; 4];
		for (a, b) in kk.iter_mut().zip(k) {
			*a = b.as_f64().context("bad lens")? as f32;
		}
		// the file has y up and z back, a picture has y down and z forward
		let flip = Affine3A::from_scale(Vec3::new(1.0, -1.0, -1.0));
		Ok(Camera {
			focal: [num(i, "focal_x")?, num(i, "focal_y")?],
			center: [num(i, "center_x")?, num(i, "center_y")?],
			size: [num(i, "width")?, num(i, "height")?],
			k: kk,
			from_head: flip * pose(&c["extrinsics"])?.inverse() * head,
		})
	};
	Ok([one("left")?, one("right")?])
}

/// The measurements of the headset of this PC (the most recently used one)
pub fn load() -> anyhow::Result<[Camera; 2]> {
	if let Ok(p) = std::env::var("WAYVR_CAMERA_TEST") {
		return parse(&std::fs::read_to_string(p + ".json")?);
	}
	let home = std::env::var("HOME")?;
	let mut found: Vec<(std::time::SystemTime, [Camera; 2])> = Vec::new();
	for root in [".local/share/Steam/config/lighthouse", ".steam/steam/config/lighthouse"] {
		for e in std::fs::read_dir(format!("{home}/{root}")).into_iter().flatten().flatten() {
			let f = e.path().join("config.json");
			if let Ok(Ok(c)) = std::fs::read_to_string(&f).map(|t| parse(&t)) {
				found.push((f.metadata()?.modified()?, c));
			}
		}
	}
	found.into_iter().max_by_key(|f| f.0).map(|f| f.1).context("no measurements of the headset cameras")
}

#[cfg(test)]
mod tests {
	use super::*;

	pub const EXAMPLE: &str = r#"{"head":{"plus_x":[-1,0,0],"plus_z":[0,0,-1],"position":[0,0,-0.01]},"tracked_cameras":[
{"name":"left","extrinsics":{"plus_x":[-1,0,0],"plus_z":[0,0,-1],"position":[0.0675,-0.033,0.069]},"intrinsics":{"center_x":480,"center_y":480,"focal_x":416,"focal_y":416,"width":960,"height":960,"distort":{"coeffs":[0.19,0.03,-0.2,0.08]}}},
{"name":"right","extrinsics":{"plus_x":[-1,0,0],"plus_z":[0,0,-1],"position":[-0.0675,-0.033,0.069]},"intrinsics":{"center_x":480,"center_y":480,"focal_x":416,"focal_y":416,"width":960,"height":960,"distort":{"coeffs":[0.2,0.0,-0.17,0.07]}}}]}"#;

	#[test]
	fn the_cameras_sit_where_they_should() {
		let [l, r] = parse(EXAMPLE).unwrap();
		let place = |c: &Camera| c.from_head.inverse().translation;
		// left is left, both are below the eyes and in front of them
		assert!(place(&l).abs_diff_eq(Vec3A::new(-0.0675, -0.033, -0.079), 1e-4), "{}", place(&l));
		assert!(place(&r).abs_diff_eq(Vec3A::new(0.0675, -0.033, -0.079), 1e-4));
	}

	#[test]
	fn right_is_right_and_up_is_up() {
		let [l, _] = parse(EXAMPLE).unwrap();
		let at = |x: f32, y: f32| l.pixel(l.from_head.transform_point3a(Vec3A::new(x, y, -1.5)));
		let c = at(-0.0675, -0.033);
		assert!((c[0] - 480.0).abs() < 0.5 && (c[1] - 480.0).abs() < 0.5, "{c:?}");
		assert!(at(0.5, 0.0)[0] > 600.0);
		assert!(at(0.0, 0.5)[1] < 360.0);
	}

	#[test]
	fn nonsense_is_refused() {
		assert!(parse("{}").is_err());
		assert!(parse(&EXAMPLE.replace("\"plus_z\":[0,0,-1]", "\"plus_z\":[0,0,0]")).is_err());
		assert!(parse(&EXAMPLE.replace("[0.19,0.03,-0.2,0.08]", "[]")).is_err());
	}
}
