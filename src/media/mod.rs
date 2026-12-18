//! Responsibility: Serialized owner of libmpv, commands and events, errors.
//! Allowed dependencies: `domain`, FFI confined here.

pub mod controller;
mod ffi;
pub mod frame_generation;
pub(crate) mod gate;
pub mod qualification;
pub mod render_catalog;
pub mod rife_install;
pub mod session;

/// One host-helper audio owner plus application-lifetime output observation.
#[doc(hidden)]
pub mod loopback;
#[doc(hidden)]
pub mod output_catalog;

// Exercise the helper's PCM core in library tests without linking PipeWire.
#[cfg(all(test, target_os = "linux"))]
#[path = "pipewire/bridge.rs"]
mod pipewire_bridge;
