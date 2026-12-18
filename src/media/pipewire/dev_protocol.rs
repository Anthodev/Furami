//! Private child protocol, not an application backend selector.

pub const OPT_IN: &str = "FURAMI_DEV_NATIVE_PW";
pub const CHECK: &str = concat!("--check-fixed-v1=", env!("CARGO_PKG_VERSION"));
pub const RUN: &str = concat!("--run-fixed-v1=", env!("CARGO_PKG_VERSION"));
pub const READY: u8 = 42;
