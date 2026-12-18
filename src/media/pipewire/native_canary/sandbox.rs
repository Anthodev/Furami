//! Additional tripwire for the isolated test executables; bwrap provides isolation.
use std::{env, path::Path};

pub const PROBE: &str = "--probe-silent-v1";
pub const VERSION: u8 = 41;
pub const REMOTE: &str = "furami-native-canary";

pub fn private() -> bool {
    env::current_dir().is_ok_and(|p| p == Path::new("/canary"))
        && env::var("PIPEWIRE_RUNTIME_DIR").as_deref() == Ok("/canary/runtime")
        && env::var("XDG_RUNTIME_DIR").as_deref() == Ok("/canary/runtime")
        && env::var("PIPEWIRE_REMOTE").as_deref() == Ok(REMOTE)
        && env::var("PULSE_SERVER").as_deref() == Ok("unix:/canary/runtime/pulse/native")
        && ["/run", "/dev/snd", "/home", "/sys", "/etc"]
            .iter()
            .all(|p| matches!(Path::new(p).try_exists(), Ok(false)))
}
