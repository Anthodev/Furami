//! Capture session context and stream statistics for the GPUI frontend.
//!
//! Diagnostics, intent errors, settings and audio-output notices stay beside
//! the bottom-left statistics. Capture recovery paints separately below the
//! ribbon when the projection reports a real incident.
//!
//! Independence rules:
//!
//! - The persisted statistics preference hides only the statistics label, not
//!   the context block: this block never reads the statistics preference.
//! - A logging/diagnostics fault is its own error line, not a capture error,
//!   and does not depend on the statistics preference.
//! - While a chrome popup is open, or a mandatory decision (reset/save/close
//!   confirmation) owns the bottom surface, the whole block is hidden.
//!
//! The recovery rows are the only focusable elements here. Each one binds the
//! rendered candidate key and the rendered generation; an activation re-checks
//! that the projection still shows that exact candidate before dispatching the
//! already-decoded `watch:epoch:candidate` tuple with the rendered attempt, so
//! a stale row can never act on newer recovery state. The key is decoded once
//! at paint time with exactly three unsigned decimal components and no
//! trailing component; a malformed key paints a disabled row and dispatches
//! nothing.
//!
//! Host integration surface:
//!
//! - `CaptureContext::new()` owns only the per-candidate focus handles.
//! - [`targets`] contributes the enabled recovery buttons to the companion's
//!   Tab chain; the companion appends them between the top ribbon and the
//!   bottom tool.
//! - [`paint`] renders the block; the companion calls it inside the root view
//!   only while chrome is painted, after the top chrome and volume rail.
//! - `stats_hidden` is the host's published preference fact (`UiUpdate`), not
//!   something this module polls or persists.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    AccessibleAction, AnyElement, App, ClickEvent, Context, Div, FocusHandle, Role, SharedString,
    Stateful, TransformationMatrix, WeakEntity, Window, canvas, div, prelude::*, px,
};

use crate::ui::projection::Snapshot;

use super::{
    HostState, brume,
    companion_view::CompanionView,
    controls::{Activate, Activation, HitRegions},
    top_chrome::{FocusTarget, below_ribbon},
};

/// Width reserved on the right for the bottom Options trigger: one 48 px hit
/// target plus the shared gap.
const RIGHT_RESERVE: f32 = brume::HIT_TARGET + brume::GAP;
/// Recovery button label and accessible name.
const RECONNECT_LABEL: &str = "Reconnect";
const RECONNECT_ACCESSIBLE: &str = "Reconnect this source";
const SETTINGS_REFUSED: &str = "Settings file refused: changes remain valid for this session.";
const OUTPUT_ACTION: &str =
    "Manual audio output not found: reselect an output in the menu (capture does not restart).";

/// A decoded recovery candidate identity (`RecoveryRow.key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecoveryToken {
    watch: u64,
    epoch: u64,
    candidate: u64,
}

/// One rendered recovery row bound to the frame that painted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecoveryIntent {
    /// The opaque candidate key as rendered (identity guard).
    rendered_key: String,
    /// The state generation token as rendered (`Snapshot::generation`).
    rendered_generation: String,
    /// The rendered attempt, parsed from `rendered_generation`.
    attempt: u64,
    token: RecoveryToken,
}

/// Exactly three non-empty unsigned decimal components, nothing else.
///
/// The producer formats the key as `watch:epoch:candidate`; a description
/// suffix, an empty component, a sign, whitespace, a non-ASCII digit or an
/// overflowing component makes the whole key invalid.
fn decode_recovery_key(key: &str) -> Option<RecoveryToken> {
    let mut parts = key.split(':');
    let watch = unsigned_decimal(parts.next()?)?;
    let epoch = unsigned_decimal(parts.next()?)?;
    let candidate = unsigned_decimal(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(RecoveryToken {
        watch,
        epoch,
        candidate,
    })
}

/// Strict unsigned decimal token: no sign, whitespace or non-ASCII byte.
fn unsigned_decimal(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Frame-scoped state owned by `CompanionView`: only the recovery focus
/// handles, keyed by the rendered candidate key so a repaint keeps the same
/// node and a removed candidate drops it.
#[derive(Default)]
pub(super) struct CaptureContext {
    handles: RefCell<HashMap<String, FocusHandle>>,
}

impl CaptureContext {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Get-or-create the focus handle of one rendered recovery row.
    fn handle(&self, key: &str, cx: &App) -> FocusHandle {
        let mut handles = self.handles.borrow_mut();
        handles
            .entry(key.to_owned())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    /// Drop focus handles that are not part of the rendered candidate list.
    fn retain(&self, keys: &[String]) {
        self.handles
            .borrow_mut()
            .retain(|key, _| keys.contains(key));
    }
}

/// The recovery buttons the companion appends to its Tab chain. Mirrors the
/// paint conditions: no popup, no mandatory decision, chrome visible and the
/// candidate eligible with a decoder-valid key.
pub(super) fn targets(context: &CaptureContext, state: &HostState, cx: &App) -> Vec<FocusTarget> {
    let snapshot = state.view.snapshot.as_deref();
    if suppressed(state, snapshot) {
        return Vec::new();
    }
    let Some(snapshot) = snapshot else {
        return Vec::new();
    };
    if unsigned_decimal(&snapshot.generation).is_none() {
        return Vec::new();
    }
    snapshot
        .recovery
        .candidates
        .iter()
        .filter(|row| row.eligible && decode_recovery_key(&row.key).is_some())
        .map(|row| FocusTarget::plain(&context.handle(&row.key, cx)))
        .collect()
}

pub(super) fn capture_incident(snapshot: &Snapshot) -> bool {
    matches!(
        snapshot.product_phase.as_str(),
        "Disconnected" | "Recovering"
    ) || !snapshot.recovery.stage.is_empty()
        || !snapshot.recovery.candidates.is_empty()
}

/// Render the bottom-left context and the capture incident below the ribbon.
///
/// Returns an empty element when the block must not paint. The caller decides
/// whether chrome is painted at all (opacity/blank), exactly like the top
/// chrome; this function checks the popup and mandatory-decision gates itself
/// because they belong to this surface.
pub(super) fn paint(
    context: &CaptureContext,
    host: &Rc<RefCell<HostState>>,
    stats_hidden: bool,
    regions: &HitRegions,
    window: &Window,
    cx: &mut Context<CompanionView>,
) -> Div {
    let state = host.borrow();
    let snapshot = state.view.snapshot.as_deref();
    if suppressed(&state, snapshot) {
        return div();
    }
    let diagnostic = state.view.diagnostic.as_str();
    let incident = snapshot.is_some_and(capture_incident);
    let mut recovery = Vec::new();

    let keys: Vec<String> = snapshot
        .map(|snapshot| {
            snapshot
                .recovery
                .candidates
                .iter()
                .map(|row| row.key.clone())
                .collect()
        })
        .unwrap_or_default();
    context.retain(&keys);

    let mut children: Vec<AnyElement> = Vec::new();
    if let Some(snapshot) = snapshot {
        if let Some(error) = &snapshot.intent_error {
            let text = if error.message.is_empty() {
                error.code.to_owned()
            } else {
                error.message.clone()
            };
            children.push(label(text, Tone::Error, true).w_full().into_any_element());
        }
        if snapshot.diagnostics.has_problem {
            children.push(
                label(snapshot.diagnostics.message, Tone::Error, true)
                    .w_full()
                    .into_any_element(),
            );
        }
    }
    if !diagnostic.is_empty() {
        children.push(
            label(diagnostic, Tone::Note, true)
                .w_full()
                .into_any_element(),
        );
    }
    if let Some(snapshot) = snapshot {
        if snapshot.settings.refused {
            children.push(
                label(SETTINGS_REFUSED, Tone::Error, true)
                    .w_full()
                    .into_any_element(),
            );
        }
        if snapshot.output.needs_action {
            children.push(
                label(OUTPUT_ACTION, Tone::Error, true)
                    .w_full()
                    .into_any_element(),
            );
        }
        if !snapshot.recovery.stage.is_empty() {
            let mut text = snapshot.recovery.stage.clone();
            if !snapshot.recovery.evidence.is_empty() {
                text.push_str(" — ");
                text.push_str(&snapshot.recovery.evidence);
            }
            recovery.push(
                div()
                    .flex()
                    .items_start()
                    .gap(px(brume::GAP))
                    .children(
                        brume::icon("alert-triangle").map(|icon| {
                            glyph(icon, brume::ICON_SIZE, brume::ERROR).flex_shrink_0()
                        }),
                    )
                    .child(label(text, Tone::Error, true).min_w(px(0.)))
                    .into_any_element(),
            );
        }
        // The rendered attempt is the generation token of this same snapshot.
        let attempt = unsigned_decimal(&snapshot.generation);
        for row in &snapshot.recovery.candidates {
            let decoded = decode_recovery_key(&row.key);
            let action = match (row.eligible, decoded, attempt) {
                (true, Some(token), Some(attempt)) => Some(RecoveryIntent {
                    rendered_key: row.key.clone(),
                    rendered_generation: snapshot.generation.clone(),
                    attempt,
                    token,
                }),
                _ => None,
            };
            let focus = action.as_ref().map(|_| context.handle(&row.key, cx));
            recovery.push(
                recovery_row(
                    row.label.clone(),
                    row.detail.clone(),
                    row.key.clone(),
                    focus,
                    action,
                    host,
                    regions,
                    cx,
                )
                .into_any_element(),
            );
        }
    }

    // Recovery snapshots may still carry the last confirmed stream's settings.
    if !stats_hidden
        && !incident
        && let Some(stats) = snapshot.and_then(|snapshot| snapshot.stream_stats.as_ref())
    {
        children.push(
            label(stats_text(stats), Tone::Note, true)
                .w_full()
                .into_any_element(),
        );
    }

    let margin = brume::WINDOW_MARGIN;
    let width = (f32::from(window.viewport_size().width) - 2. * margin).max(1.);
    let column = || {
        div()
            .absolute()
            .left(px(margin))
            .flex()
            .flex_col()
            .items_start()
            .gap(px(brume::GAP_SMALL))
    };
    // Both columns anchor to the chrome box, which fills the viewport. The
    // root must cover that box: a zero-height block-flow wrapper would resolve
    // the bottom-anchored column against the window top instead.
    div()
        .absolute()
        .inset_0()
        .when(!children.is_empty(), |root| {
            root.child(debug_selector(
                column()
                    .bottom(px(margin))
                    .w(px((width - RIGHT_RESERVE).max(1.)))
                    .children(children),
                "capture-context-bottom-left",
            ))
        })
        .when(!recovery.is_empty(), |root| {
            root.child(debug_selector(
                column()
                    .top(px(below_ribbon()))
                    .w(incident_width(window.viewport_size().width))
                    .p(px(brume::EDGE))
                    .rounded(px(brume::RADIUS_SURFACE))
                    .border_1()
                    .border_color(brume::DIVIDER)
                    .bg(brume::MENU_SURFACE)
                    .children(recovery),
                "capture-context-recovery",
            ))
        })
}

/// Attach a layout probe selector in test builds only; a no-op otherwise, so
/// the production scene carries no debug keys.
#[cfg(test)]
fn debug_selector(element: Div, selector: &'static str) -> Div {
    element.debug_selector(move || selector.to_owned())
}

#[cfg(not(test))]
fn debug_selector(element: Div, _selector: &'static str) -> Div {
    element
}

fn incident_width(viewport_width: gpui::Pixels) -> gpui::Pixels {
    let reserved = 2. * brume::WINDOW_MARGIN + brume::VOLUME_WIDTH + brume::GAP;
    (viewport_width - px(reserved)).max(px(1.))
}

/// Hidden while a popup or a mandatory decision owns the bottom surface, or
/// while the host itself refuses input.
fn suppressed(state: &HostState, snapshot: Option<&Snapshot>) -> bool {
    !accepts_chrome(state)
        || state.chrome.popup().is_some()
        || snapshot.is_some_and(|snapshot| snapshot.settings.reset_token != "0")
}

fn accepts_chrome(state: &HostState) -> bool {
    state.accepts_input() && state.view.close_dialog.is_empty() && state.overlay_opacity > 0.
}

/// One candidate row: untrusted label/detail as one plain-text line, then the
/// Reconnect button. Labels never carry input; only an enabled button records
/// a hit region.
#[allow(clippy::too_many_arguments)]
fn recovery_row(
    caption: String,
    detail: String,
    key: String,
    focus: Option<FocusHandle>,
    intent: Option<RecoveryIntent>,
    host: &Rc<RefCell<HostState>>,
    regions: &HitRegions,
    cx: &mut Context<CompanionView>,
) -> Div {
    let mut text = caption;
    if !detail.is_empty() {
        text.push_str(" — ");
        text.push_str(&detail);
    }
    let button = match (focus, intent) {
        (Some(focus), Some(intent)) => {
            let activate = recovery_activation(intent, Rc::clone(host), cx);
            reconnect_button(key, Some(&focus), true, Some(activate), regions).into_any_element()
        }
        _ => reconnect_button(key, None, false, None, regions).into_any_element(),
    };
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(brume::GAP_SMALL))
        .child(label(text, Tone::Note, true).flex_1().min_w(px(0.)))
        .child(button)
}

fn recovery_activation(
    intent: RecoveryIntent,
    host: Rc<RefCell<HostState>>,
    cx: &Context<CompanionView>,
) -> Activate {
    let view = cx.weak_entity();
    Rc::new(move |source, _window, cx| {
        {
            let mut state = host.borrow_mut();
            if !state.dispatch_recovery(&intent) {
                return;
            }
            state.focus_intent |= source == Activation::Accessibility;
        }
        notify(view.clone(), cx);
    })
}

fn notify(view: WeakEntity<CompanionView>, cx: &mut App) {
    let _ = view.update(cx, |_, cx| cx.notify());
}

/// Brume text button with a dynamic element id. `controls::button` requires a
/// `'static` identity, but recovery rows are keyed by their opaque candidate
/// key, so the shared button styling is reproduced here for a `SharedString`
/// identity, with the compact menu A treatment (`controls::menu_row`:
/// 36 px box, 8 px icon gap, borderless at rest, same glyph and focus ring).
fn reconnect_button(
    key: String,
    focus: Option<&FocusHandle>,
    enabled: bool,
    activate: Option<Activate>,
    regions: &HitRegions,
) -> impl IntoElement {
    let id = SharedString::from(format!("context-recovery-{key}"));
    let tint = if enabled {
        brume::FOREGROUND
    } else {
        brume::DISABLED_TEXT
    };
    let mut element = div()
        .id(id.clone())
        .accessibility_id(id)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(brume::GAP))
        .h(px(brume::CONTROL_HEIGHT))
        .py(px(6.0))
        .px(px(brume::EDGE))
        .rounded(px(brume::RADIUS_CONTROL))
        .border_1()
        .border_color(gpui::transparent_black())
        .bg(if enabled {
            brume::CONTROL
        } else {
            brume::DISABLED_FILL
        })
        .text_size(px(brume::FONT_SIZE))
        .text_color(tint)
        .role(Role::Button)
        .aria_label(RECONNECT_ACCESSIBLE)
        .tab_stop(enabled);
    if let Some(focus) = focus {
        element = element
            .track_focus(focus)
            .focus_visible(|style| style.border_2().border_color(brume::ACCENT));
    }
    if let Some(icon) = brume::icon("refresh") {
        element = element.child(glyph(icon, brume::ICON_SIZE, tint));
    }
    element = element.child(RECONNECT_LABEL);
    if enabled {
        element = element
            .hover(|style| style.bg(brume::CONTROL_HOVER))
            .active(|style| style.bg(brume::CONTROL_PRESSED))
            .child(hit_layer(regions));
        if let Some(activate) = activate {
            element = with_activation(element, activate);
        }
    }
    element
}

fn with_activation(element: Stateful<Div>, activate: Activate) -> Stateful<Div> {
    let pointer = activate.clone();
    let accessibility = activate;
    element
        .cursor_pointer()
        .on_click(
            move |event: &ClickEvent, window: &mut Window, cx: &mut App| {
                let source = match event {
                    ClickEvent::Keyboard(_) => Activation::Keyboard,
                    ClickEvent::Mouse(_) | ClickEvent::Touch(_) => Activation::Pointer,
                };
                pointer(source, window, cx);
            },
        )
        .on_a11y_action(
            AccessibleAction::Click,
            move |_: Option<&gpui::accesskit::ActionData>, window, cx| {
                accessibility(Activation::Accessibility, window, cx);
            },
        )
}

fn hit_layer(regions: &HitRegions) -> impl IntoElement {
    let regions = regions.clone();
    canvas(move |bounds, _, _| regions.record(bounds), |_, _, _, _| {})
        .absolute()
        .inset(px(-1.0))
}

/// One bundled SVG glyph painted at its stable asset path, like every other
/// Brume control (the pinned GPUI `Svg` element copies bytes per frame).
fn glyph(icon: brume::Icon, size: f32, tint: gpui::Rgba) -> impl IntoElement + Styled {
    let path = SharedString::new_static(icon.path);
    let color: gpui::Hsla = tint.into();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            if let Err(error) = window.paint_svg(
                bounds,
                path,
                Some(icon.bytes),
                TransformationMatrix::unit(),
                color,
                cx,
            ) {
                tracing::warn!(event_code = "gpui_svg_paint", %error, path = icon.path);
            }
        },
    )
    .size(px(size))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Note,
    Error,
}

/// Plain-text Brume note or error. GPUI text is never
/// interpreted as markup, so device names, diagnostics and recovery text paint
/// directly.
fn label(text: impl Into<SharedString>, tone: Tone, enabled: bool) -> Div {
    let text: SharedString = text.into();
    let (size, color) = match tone {
        Tone::Note => (brume::FONT_SIZE_SMALL, brume::SECONDARY),
        Tone::Error => (brume::FONT_SIZE, brume::ERROR),
    };
    div()
        .text_size(px(size))
        .font_weight(brume::FONT_WEIGHT_NORMAL)
        .text_color(if enabled { color } else { brume::DISABLED_TEXT })
        .child(text)
}

/// The structured statistics block. The human FPS label is the only decimal
/// conversion here; it is derived from the projected rational and never feeds a
/// dispatch.
fn stats_text(stats: &crate::ui::projection::StreamStats) -> String {
    format!(
        "{}\nInput policy: {} · {}×{} · {}\nResolved input: {}\nAudio {}: {}",
        stats.identity_text,
        stats.input_policy,
        stats.size.width,
        stats.size.height,
        super::controls::rate_fps(&stats.rate.text),
        stats.resolved_input,
        if stats.audio_enabled {
            "enabled"
        } else {
            "disabled (retained)"
        },
        if stats.audio_input_label.is_empty() {
            "none"
        } else {
            stats.audio_input_label.as_str()
        },
    )
}

impl HostState {
    /// Dispatch one rendered recovery choice through the checked runtime
    /// intent.
    ///
    /// Re-checks the rendered identity before acting: the projection must still
    /// carry the same generation and still offer the same eligible candidate.
    /// The attempt handed to `choose_recovery` is the rendered one, never the
    /// current attempt, and the runtime keeps its own stale guard.
    pub(super) fn dispatch_recovery(&mut self, intent: &RecoveryIntent) -> bool {
        if !accepts_chrome(self) || self.chrome.popup().is_some() {
            return false;
        }
        let Some(snapshot) = self.view.snapshot.as_deref() else {
            return false;
        };
        if snapshot.generation != intent.rendered_generation
            || !snapshot
                .recovery
                .candidates
                .iter()
                .any(|row| row.key == intent.rendered_key && row.eligible)
        {
            return false;
        }
        let update = self.runtime.choose_recovery(
            intent.attempt,
            intent.token.watch,
            intent.token.epoch,
            intent.token.candidate,
        );
        self.consume(update);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpui_host_recovery_panel_leaves_the_volume_column_clear_at_minimum_width() {
        let viewport = px(480.);
        let window_margin = px(brume::WINDOW_MARGIN);
        let volume_left = viewport - window_margin - px(brume::VOLUME_WIDTH);
        let recovery_right = window_margin + incident_width(viewport);
        assert_eq!(recovery_right + px(brume::GAP), volume_left);
    }

    #[test]
    fn gpui_host_capture_context_decodes_exact_three_component_keys() {
        assert_eq!(
            decode_recovery_key("7:42:3"),
            Some(RecoveryToken {
                watch: 7,
                epoch: 42,
                candidate: 3,
            })
        );
        // Zero is a valid unsigned component here; the runtime refuses zero
        // identifiers with its own guard.
        assert_eq!(
            decode_recovery_key("0:0:0"),
            Some(RecoveryToken {
                watch: 0,
                epoch: 0,
                candidate: 0,
            })
        );
        assert_eq!(
            decode_recovery_key("18446744073709551615:1:2"),
            Some(RecoveryToken {
                watch: u64::MAX,
                epoch: 1,
                candidate: 2,
            })
        );
    }

    #[test]
    fn gpui_host_capture_context_refuses_malformed_recovery_keys() {
        for key in [
            "",
            "1:2",
            "1:2:3:4",
            "1:2:3|USB",
            "1:2:3 ",
            " 1:2:3",
            "1::3",
            ":1:3",
            "1:2:",
            "+1:2:3",
            "1:-2:3",
            "1:2:3x",
            "１:2:3",
            "18446744073709551616:1:1",
        ] {
            assert_eq!(decode_recovery_key(key), None, "{key:?}");
        }
    }
}

// The debug bounds probes rely on GPUI selector recording, which is disabled
// without debug assertions even in test builds (release tests would panic).
#[cfg(all(test, feature = "gpui-tests", debug_assertions))]
mod layout_tests {
    use super::*;
    use crate::ui::projection::{Rate, RecoveryRow, Size as StatsSize, StreamStats};
    use gpui::TestAppContext;

    use crate::native_host::gpui::companion_view::CompanionView;

    /// Build the production companion over a projector snapshot mutated by the
    /// fixture, exactly like the interaction tests.
    fn host_with(configure: impl FnOnce(&mut Snapshot)) -> Rc<RefCell<HostState>> {
        let mut runtime = crate::ui::runtime::RuntimeCoordinator::for_companion_view_test();
        let mut snapshot = runtime
            .poll()
            .ui_snapshot
            .expect("initial capture projection");
        configure(Rc::make_mut(&mut snapshot));
        let mut host = HostState::new(runtime, None, "");
        host.view.snapshot = Some(snapshot);
        host.overlay_opacity = 1.;
        host.started = true;
        Rc::new(RefCell::new(host))
    }

    #[gpui::test]
    fn gpui_host_capture_context_pins_stream_statistics_to_the_viewport_bottom_left(
        cx: &mut TestAppContext,
    ) {
        let state = host_with(|snapshot| {
            snapshot.product_phase = "Live".into();
            snapshot.stream_stats = Some(StreamStats {
                identity_text: "Fixture capture".into(),
                input_policy: "auto".into(),
                size: StatsSize {
                    width: 1920,
                    height: 1080,
                },
                rate: Rate {
                    numerator: 60,
                    denominator: 1,
                    text: "60/1".into(),
                },
                resolved_input: "NV12".into(),
                audio_enabled: false,
                audio_input_label: String::new(),
            });
        });
        let mailbox = Rc::clone(&state.borrow().companion_paint);
        let (_view, cx) = cx.add_window_view(|window, cx| {
            CompanionView::new(Rc::clone(&state), mailbox, window, cx)
        });
        let viewport = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.viewport_size()
        });
        let margin = px(brume::WINDOW_MARGIN);
        let bounds = cx
            .debug_bounds("capture-context-bottom-left")
            .expect("statistics column painted");
        assert!(
            (bounds.bottom() - (viewport.height - margin)).abs() < px(1.),
            "statistics column bottom {:?} is not the viewport bottom {:?} minus margin {:?} (bounds {:?})",
            bounds.bottom(),
            viewport.height,
            margin,
            bounds
        );
        assert!(
            (bounds.left() - margin).abs() < px(1.),
            "statistics column left {:?} is not the margin {:?} (bounds {:?})",
            bounds.left(),
            margin,
            bounds
        );
        assert!(
            bounds.top() >= px(0.),
            "statistics column starts above the viewport (bounds {:?})",
            bounds
        );
    }

    #[gpui::test]
    fn gpui_host_capture_context_pins_recovery_below_the_ribbon(cx: &mut TestAppContext) {
        let state = host_with(|snapshot| {
            snapshot.product_phase = "Disconnected".into();
            snapshot.recovery.stage = "Source lost".into();
            snapshot.recovery.candidates.push(RecoveryRow {
                key: "1:2:3".into(),
                label: "Fixture source".into(),
                detail: String::new(),
                eligible: true,
            });
        });
        let mailbox = Rc::clone(&state.borrow().companion_paint);
        let (_view, cx) = cx.add_window_view(|window, cx| {
            CompanionView::new(Rc::clone(&state), mailbox, window, cx)
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let margin = px(brume::WINDOW_MARGIN);
        let bounds = cx
            .debug_bounds("capture-context-recovery")
            .expect("recovery column painted");
        assert!(
            (bounds.top() - px(below_ribbon())).abs() < px(1.),
            "recovery column top {:?} is not below the ribbon {:?} (bounds {:?})",
            bounds.top(),
            below_ribbon(),
            bounds
        );
        assert!(
            (bounds.left() - margin).abs() < px(1.),
            "recovery column left {:?} is not the margin {:?} (bounds {:?})",
            bounds.left(),
            margin,
            bounds
        );
    }
}
