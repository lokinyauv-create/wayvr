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
pub mod dash_interface_emulated;
pub mod data_dir;
pub mod desktop_finder;
pub mod locale;
pub mod openxr_actions;
pub mod openxr_bindings_schema;
pub mod openxr_controller_profiles;
pub mod overlays;
pub mod palette;
pub mod room;
pub mod timestep;
pub mod topbar;
pub mod watch_buttons;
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
