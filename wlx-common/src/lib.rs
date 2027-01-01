use strum::{EnumIs, EnumString};

pub mod astr_containers;
pub mod async_executor;
pub mod audio;
pub mod cache_dir;
pub mod common;
pub mod config;
pub mod config_io;
pub mod controller_models;
pub mod playspace_gate;
pub mod dash_interface;
pub mod grab_live;
pub mod hand_frame;
pub mod dash_interface_emulated;
pub mod data_dir;
pub mod desktop_finder;
pub mod locale;
pub mod openxr_actions;
pub mod openxr_bindings_schema;
pub mod openxr_controller_profiles;
pub mod overlays;
pub mod palette;
pub mod headset_camera;
pub mod room;
pub mod room_things;
pub mod room_align;
pub mod room_chain;
pub mod room_edit;
pub mod room_frame;
pub mod room_import;
pub mod room_input;
pub mod room_plan;
#[cfg(test)]
mod room_robot;
pub mod room_style;
pub mod room_touch;
pub mod room_trace;
pub mod timestep;
pub mod topbar;
pub mod watch_buttons;
pub mod watch_place;
pub mod windowing;

#[derive(Clone, Copy, EnumIs, EnumString, PartialEq, Eq)]
pub enum XrBackend {
	OpenXR,
	OpenVR,
}

#[derive(Clone, Copy, EnumIs, EnumString, PartialEq, Eq)]
pub enum DesktopBackend {
	Headless,
	Wayland,
	X11,
}
