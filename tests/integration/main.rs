//! Integration tests exercising `doxite` library contracts and CLI binary.

mod boundary_guards;
mod emcdproj_parity;
mod helpers;
#[cfg(feature = "live-lfs")]
mod live_lfs;
mod robustness_and_cli;
mod setup_doxite_action;
mod setup_doxite_windows;
mod windows_safety;
