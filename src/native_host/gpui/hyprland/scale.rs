use std::{env, time::Instant};

use super::super::x11::X11;

use serde::Deserialize;

use super::{
    PROBE_LIMIT, before, effective_uid, hypr_directory, instance_socket, preferred_instance,
    request,
};

const RESPONSE_LIMIT: usize = 64 * 1024;

/// Resolve GPUI's process-wide X11 scale from the current Hyprland instance only.
pub fn hyprland_startup_scale() -> Option<f32> {
    let instance = preferred_instance()?;
    let uid = effective_uid();
    let socket = instance_socket(&hypr_directory(uid)?.join(instance), uid)?;
    // Nested X servers can inherit the outer session's Hyprland signature.
    // Only the window manager of GPUI's actual DISPLAY controls its scaling.
    if !X11::connect(&env::var("DISPLAY").ok()?).ok()?.is_hyprland() {
        return None;
    }
    let deadline = Instant::now() + PROBE_LIMIT;
    let query = async {
        let mut response = vec![0; RESPONSE_LIMIT];
        let option = "j/getoption xwayland:force_zero_scaling";
        let reply = request(&socket, uid, option, &mut response, deadline)
            .await
            .ok()?;
        if !force_zero_scaling(reply)? {
            // Hyprland already scales XWayland windows.
            return Some(1.0);
        }
        let reply = request(&socket, uid, "j/monitors", &mut response, deadline)
            .await
            .ok()?;
        monitor_scale(reply)
    };
    async_io::block_on(before(deadline, query, None))
}

fn force_zero_scaling(reply: &[u8]) -> Option<bool> {
    #[derive(Deserialize)]
    struct ScalingOption {
        #[serde(rename = "bool")]
        enabled: Option<bool>,
        int: Option<u8>,
    }

    let option: ScalingOption = serde_json::from_slice(reply).ok()?;
    match (option.enabled, option.int) {
        (Some(enabled), None) => Some(enabled),
        (None, Some(0)) => Some(false),
        (None, Some(1)) => Some(true),
        _ => None,
    }
}

fn monitor_scale(reply: &[u8]) -> Option<f32> {
    #[derive(Deserialize)]
    struct Monitor {
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        focused: bool,
        scale: Option<f32>,
    }

    let mut monitors: Vec<Monitor> = serde_json::from_slice(reply).ok()?;
    monitors.retain(|monitor| !monitor.disabled);
    if monitors.len() > 1 {
        monitors.retain(|monitor| monitor.focused);
    }
    let [monitor] = monitors.as_slice() else {
        return None;
    };
    let scale = monitor.scale?;
    (0.25..=8.0).contains(&scale).then_some(scale)
}

#[cfg(test)]
mod tests;
