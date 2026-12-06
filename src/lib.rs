//! brightctl library core: DDC/CI monitor control and the WMI laptop-panel
//! fallback. Shared by the `brightctl` CLI and the `brightgui` GUI binaries.

pub mod autostart;
pub mod config;
pub mod icon;
pub mod monitors;
pub mod wmi;
