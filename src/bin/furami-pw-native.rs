//! Private ABI probe and version-matched fixed-pair helper.
#[cfg(audible_owner)]
#[path = "../media/pipewire/dev_protocol.rs"]
mod dev;
#[cfg(audible_owner)]
#[path = "../media/pipewire/fixed_stream.rs"]
mod fixed_stream;
#[cfg(audible_owner)]
#[path = "../media/pipewire/native_transport.rs"]
mod native_transport;
#[cfg(audible_owner)]
#[path = "../media/pipewire/bridge.rs"]
mod pipewire_bridge;
use std::{
    ffi::{CStr, OsStr, c_char},
    process::ExitCode,
};

unsafe extern "C" {
    fn furami_pw_probe() -> *const c_char;
}

fn is_probe(args: &[impl AsRef<OsStr>]) -> bool {
    matches!(args, [arg] if arg.as_ref() == "--probe")
}

fn compatible(version: &str) -> bool {
    let mut parts = version.split('.');
    parts.next() == Some("1")
        && (0..2).all(|_| {
            parts
                .next()
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        })
        && parts.next().is_none()
}

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).take(6).collect::<Vec<_>>();
    // SAFETY: the shim returns null or a bounded, NUL-terminated library constant.
    let version = unsafe { furami_pw_probe() };
    if version.is_null() {
        return ExitCode::FAILURE;
    }
    // SAFETY: non-null library constant as above; PipeWire is linked for our lifetime.
    let version = unsafe { CStr::from_ptr(version) };
    let Ok(version) = version.to_str() else {
        return ExitCode::FAILURE;
    };
    if !compatible(version) {
        return ExitCode::FAILURE;
    }
    if is_probe(&args) {
        #[cfg(audible_owner)]
        let capability = concat!("dev-fixed-v1=", env!("CARGO_PKG_VERSION"));
        #[cfg(not(audible_owner))]
        let capability = "probe-only";
        println!("furami-pw-native 1 pipewire-0.3 {version} {capability}");
        return ExitCode::SUCCESS;
    }
    #[cfg(audible_owner)]
    if std::env::var_os(dev::OPT_IN).as_deref() == Some(OsStr::new("1")) {
        let Some(args) = args
            .into_iter()
            .map(|arg| arg.into_string().ok())
            .collect::<Option<Vec<_>>>()
        else {
            return ExitCode::FAILURE;
        };
        return run(&args).unwrap_or(ExitCode::FAILURE);
    }
    ExitCode::FAILURE
}

#[cfg(audible_owner)]
fn run(args: &[String]) -> Result<ExitCode, Box<dyn std::error::Error>> {
    // The Pulse receipts and native serials only make sense on one local graph.
    // Reject explicit split-session overrides instead of guessing equivalence.
    let runtime = std::env::var("XDG_RUNTIME_DIR")?;
    if !std::path::Path::new(&runtime).is_absolute()
        || std::env::var_os("PIPEWIRE_RUNTIME_DIR").is_some_and(|v| v != runtime.as_str())
        || std::env::var_os("PULSE_RUNTIME_PATH")
            .is_some_and(|v| v != format!("{runtime}/pulse").as_str())
        || std::env::var_os("PULSE_SERVER")
            .is_some_and(|v| v != format!("unix:{runtime}/pulse/native").as_str())
    {
        return Err("unsupported audio session".into());
    }
    let remote = match std::env::var("PIPEWIRE_REMOTE") {
        Err(std::env::VarError::NotPresent) => "pipewire-0",
        Ok(name) if name == "pipewire-0" => "pipewire-0",
        Ok(name) if name == "furami-native-canary" && runtime == "/canary/runtime" => {
            "furami-native-canary"
        }
        _ => return Err("unsupported remote".into()),
    };
    match args {
        [check] if check == dev::CHECK => Ok(ExitCode::from(dev::READY)),
        [mode, pair @ ..] if mode == dev::RUN && pair.len() == 4 => fixed_stream::run(remote, pair),
        _ => Err("unknown request".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_or_malformed_library_versions() {
        assert!(compatible("1.6.12"));
        for value in ["0.3.75", "2.0.0", "1.6", "1..0", "1.0.0.1", "1.0.0\n"] {
            assert!(!compatible(value));
        }
    }

    #[test]
    fn only_a_single_probe_argument_is_allowed() {
        assert!(is_probe(&["--probe"]));
        for args in [
            &[][..],
            &["--run"],
            &["--probe", "--run"],
            &["--probe", "--probe"],
            &["remote", "1", "1024"],
        ] {
            assert!(!is_probe(args));
        }
    }
}
