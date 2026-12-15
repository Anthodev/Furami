//! Frame-generation settings page for the GPUI frontend.
//!
//! The page offers Off, two experimental RIFE 4.6 multipliers, and an
//! explicit install action. It dispatches the state and probe tokens as
//! rendered; the runtime owns admission and reports the effective state.
//!
//! The page also never treats a detected GPU as proof of generation: the
//! effective status line is projected by the runtime, and only a rising
//! production counter may project `Generating` there. A pending probe is a
//! neutral state and never reads as active.
//!
//! The list is a page-local disclosure, not a new native window: it grows
//! inside the settings body, so the companion keeps its single overlay
//! surface. Host integration surface is [`paint`] and [`focus_targets`]; the
//! parent owns the header, the popup shell and section navigation.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gpui::{
    App, Context, Div, FocusHandle, Pixels, ScrollHandle, Stateful, WeakEntity, div, prelude::*, px,
};

use crate::{
    media::frame_generation::{FrameGenerationMode, FrameGenerationStatus, uuid_string},
    ui::projection::{
        FRAME_GENERATION_GPU_OFF_HINT, FrameGeneration, FrameGenerationGpu,
        FrameGenerationGpuSelector, RifeInstall,
    },
};

#[cfg(test)]
use crate::ui::projection::FrameGenerationRow;

use super::{
    HostState, brume,
    chrome::Popup,
    companion_view::CompanionView,
    controls::{self, Activate, HitRegions},
    device_settings::{self, LabelVariant},
    top_chrome::{FocusTarget, apply_reveal},
};

/// Stable element identities.
pub(super) const FRAME_GENERATION_SELECTOR_ID: &str = "frameGenerationSelector";
pub(super) const FRAME_GENERATION_GPU_ID: &str = "frameGenerationGpu";
const GPU_SELECTOR_ID: &str = "frameGenerationGpuSelector";
pub(super) const FRAME_GENERATION_PROBING_ID: &str = "frameGenerationProbing";
pub(super) const FRAME_GENERATION_STATUS_ID: &str = "frameGenerationStatus";
pub(super) const FRAME_GENERATION_NOTE_ID: &str = "frameGenerationNote";
const FOUR_TIMES_NOTE_ID: &str = "frameGenerationFourTimesNote";
const INSTALL_ID: &str = "frameGenerationInstall";
const INSTALL_STATUS_ID: &str = "frameGenerationInstallStatus";

const TRIGGER_ACCESSIBLE: &str = "Frame generation";
const GPU_LABEL: &str = "Vulkan GPU";
const GPU_PREFIX: &str = "GPU: ";
const PROBING_NOTE: &str = "Detecting GPUs…";
const NOTE: &str = "Frame generation can add video latency; audio is unchanged.";
const FOUR_TIMES_NOTE: &str = "4× buffers more frames and can add more latency than 2×.";

// Direct children of the page's scroll viewport, in paint order. GPU choices
// are a separate item so revealing them cannot clip their viewport behind the trigger.
const HEADER_ITEM: usize = 0;
const MODE_ITEM: usize = 1;
const GPU_TRIGGER_ITEM: usize = 2;
const GPU_CHOICES_ITEM: usize = 3;

/// One dispatch captured at paint time, with the tokens and mode rendered in
/// that frame.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Intent {
    Select {
        state_token: String,
        probe_generation: String,
        mode: FrameGenerationMode,
    },
    SelectGpu {
        state_token: String,
        probe_generation: String,
        uuid: [u8; 16],
    },
    Install {
        state_token: String,
        probe_generation: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Mode,
    Gpu,
}

/// Page state owned by the companion. Both selectors share one disclosure,
/// so opening either list collapses the other.
pub(super) struct FrameGenerationPage {
    open: Rc<Cell<Option<Choice>>>,
    selector: FocusHandle,
    gpu_selector: FocusHandle,
    scroll: ScrollHandle,
    gpu_scroll: ScrollHandle,
    install: FocusHandle,
    rows: RefCell<HashMap<String, FocusHandle>>,
}

impl FrameGenerationPage {
    pub(super) fn new(cx: &mut Context<CompanionView>) -> Self {
        Self {
            open: Rc::default(),
            selector: cx.focus_handle(),
            gpu_selector: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            gpu_scroll: ScrollHandle::new(),
            install: cx.focus_handle(),
            rows: RefCell::default(),
        }
    }

    pub(super) fn back_target(&self, handle: &FocusHandle) -> FocusTarget {
        FocusTarget::scroll_item(handle, &self.scroll, HEADER_ITEM)
    }

    fn trigger_target(&self, choice: Choice) -> FocusTarget {
        let (handle, index) = match choice {
            Choice::Mode => (&self.selector, MODE_ITEM),
            Choice::Gpu => (&self.gpu_selector, GPU_TRIGGER_ITEM),
        };
        FocusTarget::scroll_item(handle, &self.scroll, index)
    }

    fn is_open(&self, choice: Choice) -> bool {
        self.open.get() == Some(choice)
    }

    /// Collapse the list. The parent calls this when the popup closes or its
    /// identity is replaced, and when another section paints.
    pub(super) fn close_choice(&self) {
        self.open.set(None);
    }
}

// ── Projection helpers ──────────────────────────────────────────────────────

/// Effective state and its typed reason, kept independent of the requested
/// mode. `Unavailable` is the only state that carries a reason.
fn effective_status(status: FrameGenerationStatus) -> (String, Option<String>) {
    (
        status.label().to_owned(),
        status.reason().map(|reason| reason.label().to_owned()),
    )
}

/// Requested and effective mode, then the effective reason when there is one.
/// The GPU name is a separate line: it names the tentable device, not proof of
/// generation.
fn status_lines(generation: &FrameGeneration) -> Vec<String> {
    let (effective, reason) = effective_status(generation.status);
    let mut lines = vec![
        format!("Requested: {}", generation.requested.label()),
        format!("Effective: {effective}"),
    ];
    if let Some(reason) = reason {
        lines.push(reason);
    }
    lines
}

/// The GPU of the requested mode, when the probe named exactly one card.
fn gpu_line(generation: &FrameGeneration) -> Option<String> {
    if generation.gpu_selector.is_some() {
        return None;
    }
    generation
        .rows
        .iter()
        .find(|row| row.mode == generation.requested)
        .and_then(|row| row.gpu_name.as_deref())
        .map(|name| format!("{GPU_PREFIX}{name}"))
}

fn gpu_caption(selector: &FrameGenerationGpuSelector, candidate: &FrameGenerationGpu) -> String {
    if candidate.name.is_empty() {
        return uuid_string(candidate.uuid);
    }
    if selector
        .candidates
        .iter()
        .any(|other| other.uuid != candidate.uuid && other.name == candidate.name)
    {
        // Put the identifier first so a long model name cannot hide it.
        format!("{} · {}", uuid_string(candidate.uuid), candidate.name)
    } else {
        candidate.name.clone()
    }
}

fn selected_gpu_caption(selector: &FrameGenerationGpuSelector) -> String {
    match selector.selected {
        Some(uuid) => selector
            .candidates
            .iter()
            .find(|candidate| candidate.uuid == uuid)
            .map_or_else(
                || "Selected GPU no longer available".into(),
                |candidate| gpu_caption(selector, candidate),
            ),
        None => "Choose a Vulkan GPU".into(),
    }
}

/// Mode row key: the report token is stable across probe results.
fn row_key(mode: FrameGenerationMode) -> String {
    mode.token().to_owned()
}

/// Row availability from the projection. `Off` is never force-enabled here:
/// the runtime refuses it while a native change is pending or the capture is
/// unverified, and that refusal is projected per row.
fn row_enabled(generation: &FrameGeneration, mode: FrameGenerationMode) -> bool {
    generation
        .rows
        .iter()
        .find(|row| row.mode == mode)
        .is_some_and(|row| row.enabled)
}

/// Row reason, shown next to a disabled row and carried by its accessible
/// name.
fn row_reason(generation: &FrameGeneration, mode: FrameGenerationMode) -> Option<String> {
    generation
        .rows
        .iter()
        .find(|row| row.mode == mode)
        .and_then(|row| row.unavailable)
        .map(|reason| reason.label().to_owned())
}

/// The snapshot state token exactly as the runtime emits it (`state:<n>`) and
/// accepts it in `setFrameGeneration`. A bare number can never be admitted, so
/// it dispatches nothing.
fn state_revision(token: &str) -> Option<u64> {
    token
        .strip_prefix("state:")
        .and_then(device_settings::decimal_token)
}

/// Build a choice intent from the tokens rendered in this frame. Both tokens
/// take the shape the runtime emits and re-checks; a malformed token can never
/// be admitted, so it dispatches nothing.
fn intent_tokens(generation: &FrameGeneration) -> Option<(String, String)> {
    state_revision(&generation.state_token)?;
    device_settings::decimal_token(&generation.probe_generation)?;
    Some((
        generation.state_token.clone(),
        generation.probe_generation.clone(),
    ))
}

fn select_intent(generation: &FrameGeneration, mode: FrameGenerationMode) -> Option<Intent> {
    let (state_token, probe_generation) = intent_tokens(generation)?;
    Some(Intent::Select {
        state_token,
        probe_generation,
        mode,
    })
}

fn select_gpu_intent(generation: &FrameGeneration, uuid: [u8; 16]) -> Option<Intent> {
    let (state_token, probe_generation) = intent_tokens(generation)?;
    Some(Intent::SelectGpu {
        state_token,
        probe_generation,
        uuid,
    })
}

fn install_intent(generation: &FrameGeneration) -> Option<Intent> {
    if !matches!(generation.install, RifeInstall::Available { .. }) {
        return None;
    }
    let (state_token, probe_generation) = intent_tokens(generation)?;
    Some(Intent::Install {
        state_token,
        probe_generation,
    })
}

// ── Dispatch ────────────────────────────────────────────────────────────────

impl HostState {
    /// Dispatch one rendered intent. The popup identity is re-checked first;
    /// the runtime guard then owns staleness and availability, and its
    /// refusal is projected by consuming the resulting update.
    fn frame_generation_dispatch(&mut self, popup: Popup, intent: &Intent) -> bool {
        if !device_settings::accepts_settings(self, popup) {
            return false;
        }
        match intent {
            Intent::Select {
                state_token,
                probe_generation,
                mode,
            } => {
                let update =
                    self.runtime
                        .set_frame_generation(state_token, probe_generation, *mode);
                self.consume(update);
            }
            Intent::SelectGpu {
                state_token,
                probe_generation,
                uuid,
            } => {
                let update =
                    self.runtime
                        .select_frame_generation_gpu(state_token, probe_generation, *uuid);
                self.consume(update);
            }
            Intent::Install {
                state_token,
                probe_generation,
            } => {
                let update = self.runtime.install_rife(state_token, probe_generation);
                self.consume(update);
            }
        }
        true
    }
}

/// Activation for one runtime intent: dispatch, then collapse the list and
/// hand focus back to the trigger.
fn intent_activation(
    host: Rc<RefCell<HostState>>,
    view: WeakEntity<CompanionView>,
    popup: Popup,
    open: Rc<Cell<Option<Choice>>>,
    trigger: FocusTarget,
    intent: Intent,
) -> Activate {
    Rc::new(move |_source, window, cx| {
        let dispatched = host.borrow_mut().frame_generation_dispatch(popup, &intent);
        if !dispatched {
            return;
        }
        open.set(None);
        trigger.handle.focus(window, cx);
        apply_reveal(&trigger);
        let _ = view.update(cx, |_, cx| cx.notify());
    })
}

/// Toggle the page's single list. Opening reads nothing and probes nothing:
/// the probe belongs to section entry.
fn trigger_activation(
    host: Rc<RefCell<HostState>>,
    view: WeakEntity<CompanionView>,
    popup: Popup,
    open: Rc<Cell<Option<Choice>>>,
    choice: Choice,
    trigger: FocusTarget,
) -> Activate {
    Rc::new(move |_source, _window, cx| {
        let state = host.borrow();
        if !device_settings::accepts_settings(&state, popup) {
            return;
        }
        drop(state);
        open.set((open.get() != Some(choice)).then_some(choice));
        apply_reveal(&trigger);
        let _ = view.update(cx, |_, cx| cx.notify());
    })
}

// ── Focus targets ───────────────────────────────────────────────────────────

/// The page's contribution to the popup Tab chain, in paint order and
/// skipping disabled controls. The opened list contributes its enabled rows
/// directly after the trigger.
pub(super) fn focus_targets(
    page: &FrameGenerationPage,
    state: &HostState,
    cx: &App,
) -> Vec<FocusTarget> {
    if !state.accepts_input() || !state.view.close_dialog.is_empty() || state.overlay_opacity <= 0.
    {
        return Vec::new();
    }
    let Some(snapshot) = state.view.snapshot.as_deref() else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    let any_enabled = FrameGenerationMode::ALL
        .iter()
        .copied()
        .any(|mode| row_enabled(&snapshot.frame_generation, mode));
    if any_enabled {
        targets.push(page.trigger_target(Choice::Mode));
        if page.is_open(Choice::Mode) {
            for mode in FrameGenerationMode::ALL
                .iter()
                .copied()
                .filter(|mode| row_enabled(&snapshot.frame_generation, *mode))
            {
                targets.push(FocusTarget::scroll_item(
                    &device_settings::DeviceSettings::handle_row(&page.rows, &row_key(mode), cx),
                    &page.scroll,
                    MODE_ITEM,
                ));
            }
        }
    }
    let gpu_selector = snapshot.frame_generation.gpu_selector.as_ref();
    if let Some(selector) = gpu_selector
        && selector.enabled
    {
        targets.push(page.trigger_target(Choice::Gpu));
        if page.is_open(Choice::Gpu) {
            for (index, candidate) in selector.candidates.iter().enumerate() {
                let focus = device_settings::DeviceSettings::handle_row(
                    &page.rows,
                    &uuid_string(candidate.uuid),
                    cx,
                );
                targets.push(
                    FocusTarget::scroll_item(&focus, &page.gpu_scroll, index)
                        .within(&page.scroll, GPU_CHOICES_ITEM),
                );
            }
        }
    }
    if matches!(
        snapshot.frame_generation.install,
        RifeInstall::Available { .. }
    ) {
        let details_item = GPU_TRIGGER_ITEM
            + usize::from(gpu_selector.is_some())
            + usize::from(gpu_selector.is_some_and(|gpu| gpu.enabled) && page.is_open(Choice::Gpu));
        targets.push(FocusTarget::scroll_item(
            &page.install,
            &page.scroll,
            details_item,
        ));
    }
    targets
}

fn install_status(install: &RifeInstall) -> Option<&str> {
    match install {
        RifeInstall::Available { error: None } => None,
        RifeInstall::Checking => Some("Checking for RIFE 4.6…"),
        RifeInstall::Installing => Some("Installing RIFE 4.6…"),
        RifeInstall::Installed => Some("RIFE 4.6 installed"),
        RifeInstall::Available { error: Some(error) }
        | RifeInstall::Unavailable { error: Some(error) } => Some(error),
        RifeInstall::Unavailable { error: None } => Some("RIFE 4.6 download is not available."),
    }
}

fn four_times_note() -> gpui::Stateful<Div> {
    device_settings::label(FOUR_TIMES_NOTE, LabelVariant::Note)
        .id(FOUR_TIMES_NOTE_ID)
        .w_full()
}

// ── Painting ────────────────────────────────────────────────────────────────

fn choice_list() -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(brume::GAP_SMALL))
        .p(px(1.0))
        .rounded(px(brume::RADIUS_SURFACE))
        .border_1()
        .border_color(brume::DIVIDER)
        .bg(brume::MENU_SURFACE)
}

fn paint_gpu_selector(
    page: &FrameGenerationPage,
    host: &Rc<RefCell<HostState>>,
    popup: Popup,
    regions: &HitRegions,
    cx: &mut Context<CompanionView>,
    (generation, selector): (&FrameGeneration, &FrameGenerationGpuSelector),
    list_height: Pixels,
) -> (Div, Option<Stateful<Div>>) {
    let open = page.is_open(Choice::Gpu);
    let weak = cx.weak_entity();
    let trigger = device_settings::choice_trigger(
        GPU_SELECTOR_ID,
        GPU_LABEL,
        selected_gpu_caption(selector),
        selector.enabled,
        open,
        &page.gpu_selector,
        regions,
        selector.enabled.then(|| {
            trigger_activation(
                Rc::clone(host),
                weak.clone(),
                popup,
                Rc::clone(&page.open),
                Choice::Gpu,
                page.trigger_target(Choice::Gpu),
            )
        }),
    )
    .debug_selector(|| GPU_SELECTOR_ID.to_owned());
    let control = div()
        .w_full()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(brume::GAP_SMALL))
        .child(device_settings::label(GPU_LABEL, LabelVariant::Secondary).w_full())
        .child(trigger)
        .when(selector.requires_off, |body| {
            body.child(
                device_settings::label(FRAME_GENERATION_GPU_OFF_HINT, LabelVariant::Note).w_full(),
            )
        });
    let list = open.then(|| {
        choice_list()
            .children(selector.candidates.iter().map(|candidate| {
                let key = uuid_string(candidate.uuid);
                let name = format!("{GPU_SELECTOR_ID}_row_{key}");
                let id = format!(
                    "{}:{}:{name}",
                    generation.state_token, generation.probe_generation
                );
                let focus = device_settings::DeviceSettings::handle_row(&page.rows, &key, cx);
                let activate = select_gpu_intent(generation, candidate.uuid).map(|intent| {
                    intent_activation(
                        Rc::clone(host),
                        weak.clone(),
                        popup,
                        Rc::clone(&page.open),
                        page.trigger_target(Choice::Gpu),
                        intent,
                    )
                });
                device_settings::choice_option(
                    (id, name),
                    gpu_caption(selector, candidate),
                    String::new(),
                    selector.selected == Some(candidate.uuid),
                    selector.enabled,
                    &focus,
                    regions,
                    activate,
                )
                .debug_selector(|| format!("{GPU_SELECTOR_ID}_row_{key}"))
            }))
            .id("frameGenerationGpuChoices")
            .debug_selector(|| "frameGenerationGpuChoices".to_owned())
            .flex_shrink_0()
            .max_h(list_height)
            .overflow_y_scroll()
            .track_scroll(&page.gpu_scroll)
    });
    (control, list)
}

/// Append the page directly to its scroll viewport, after the parent's header.
pub(super) fn paint(
    page: &FrameGenerationPage,
    host: &Rc<RefCell<HostState>>,
    popup: Popup,
    regions: &HitRegions,
    cx: &mut Context<CompanionView>,
    viewport: Stateful<Div>,
    height: Pixels,
) -> Stateful<Div> {
    let viewport = viewport
        .debug_selector(|| "frameGenerationViewport".to_owned())
        .track_scroll(&page.scroll);
    let weak = cx.weak_entity();
    let state = host.borrow();
    let Some(snapshot) = state.view.snapshot.as_deref() else {
        return viewport;
    };
    let generation = &snapshot.frame_generation;

    let gpu_selector = generation.gpu_selector.as_ref();
    let keys: Vec<String> = FrameGenerationMode::ALL
        .into_iter()
        .map(row_key)
        .chain(
            gpu_selector
                .into_iter()
                .flat_map(|selector| &selector.candidates)
                .map(|candidate| uuid_string(candidate.uuid)),
        )
        .collect();
    device_settings::DeviceSettings::retain_rows(&page.rows, &keys);

    let any_enabled = FrameGenerationMode::ALL
        .iter()
        .copied()
        .any(|mode| row_enabled(generation, mode));
    if (!any_enabled && page.is_open(Choice::Mode))
        || (gpu_selector.is_none_or(|selector| !selector.enabled) && page.is_open(Choice::Gpu))
    {
        page.close_choice();
    }
    let mode_open = page.is_open(Choice::Mode);

    let trigger = device_settings::choice_trigger(
        FRAME_GENERATION_SELECTOR_ID,
        TRIGGER_ACCESSIBLE,
        generation.requested.label().to_owned(),
        any_enabled,
        mode_open,
        &page.selector,
        regions,
        any_enabled.then(|| {
            trigger_activation(
                Rc::clone(host),
                weak.clone(),
                popup,
                Rc::clone(&page.open),
                Choice::Mode,
                page.trigger_target(Choice::Mode),
            )
        }),
    );

    let mut list = choice_list();
    for mode in FrameGenerationMode::ALL.iter().copied() {
        let enabled = row_enabled(generation, mode);
        let selected = mode == generation.requested;
        let reason = row_reason(generation, mode).unwrap_or_default();
        let name = format!("{FRAME_GENERATION_SELECTOR_ID}_row_{}", row_key(mode));
        let id = format!(
            "{}:{}:{name}",
            generation.state_token, generation.probe_generation
        );
        let focus = device_settings::DeviceSettings::handle_row(&page.rows, &row_key(mode), cx);
        let activate = select_intent(generation, mode)
            .filter(|_| enabled)
            .map(|intent| {
                intent_activation(
                    Rc::clone(host),
                    weak.clone(),
                    popup,
                    Rc::clone(&page.open),
                    page.trigger_target(Choice::Mode),
                    intent,
                )
            });
        list = list.child(device_settings::choice_option(
            (id, name),
            mode.label().to_owned(),
            reason.clone(),
            selected,
            enabled,
            &focus,
            regions,
            activate,
        ));
        if mode == FrameGenerationMode::Quadruple {
            list = list.child(four_times_note());
        }
        // A disabled mode keeps its typed reason visible.
        if !enabled && !reason.is_empty() {
            list = list.child(
                device_settings::label(&reason, LabelVariant::Note)
                    .id(format!(
                        "{FRAME_GENERATION_SELECTOR_ID}_reason_{}",
                        row_key(mode)
                    ))
                    .w_full(),
            );
        }
    }

    let lines = status_lines(generation);
    let install = install_intent(generation).map(|intent| {
        let host = Rc::clone(host);
        let activate: Activate = Rc::new(move |_, _, _| {
            host.borrow_mut().frame_generation_dispatch(popup, &intent);
        });
        controls::button(
            INSTALL_ID,
            "Install RIFE 4.6",
            None,
            true,
            regions,
            Some(activate),
        )
        .track_focus(&page.install)
        .w_full()
    });

    let mode = page_group()
        .child(device_settings::label("Frame generation", LabelVariant::Secondary).w_full())
        .child(trigger)
        .when(mode_open, |body| body.child(list))
        .when(
            !mode_open && generation.requested == FrameGenerationMode::Quadruple,
            |body| body.child(four_times_note()),
        );
    let mut viewport = viewport.child(mode);
    if let Some(selector) = gpu_selector {
        // A nested list no taller than the outer viewport can be revealed
        // there in one step; its own handle then reveals the focused option.
        let list_height =
            (height - px(2. * brume::EDGE)).clamp(px(1.), px(brume::POPUP_MAX_LIST_HEIGHT));
        let (control, choices) = paint_gpu_selector(
            page,
            host,
            popup,
            regions,
            cx,
            (generation, selector),
            list_height,
        );
        viewport = viewport.child(control).children(choices);
    }
    let details = page_group()
        .children(install)
        .when_some(install_status(&generation.install), |body, text| {
            body.child(
                device_settings::label(text, LabelVariant::Note)
                    .id(INSTALL_STATUS_ID)
                    .w_full(),
            )
        })
        .when(generation.probing, |body| {
            body.child(
                device_settings::label(PROBING_NOTE, LabelVariant::Note)
                    .id(FRAME_GENERATION_PROBING_ID)
                    .w_full(),
            )
        })
        .when_some(gpu_line(generation), |body, text| {
            body.child(
                device_settings::label(&text, LabelVariant::Note)
                    .id(FRAME_GENERATION_GPU_ID)
                    .w_full(),
            )
        })
        .child(device_settings::status_block(
            lines,
            FRAME_GENERATION_STATUS_ID,
        ))
        .child(
            device_settings::label(NOTE, LabelVariant::Note)
                .id(FRAME_GENERATION_NOTE_ID)
                .w_full(),
        );
    viewport.child(details)
}

fn page_group() -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(brume::GAP))
}

/// Inert projection used by the other GPUI test snapshots: every mode
/// tentable, nothing in service.
#[cfg(test)]
pub(super) fn test_projection() -> FrameGeneration {
    FrameGeneration {
        requested: FrameGenerationMode::Off,
        status: FrameGenerationStatus::Off,
        state_token: "state:1".into(),
        probe_generation: "1".into(),
        probing: false,
        gpu_selector: None,
        install: RifeInstall::Installed,
        rows: FrameGenerationMode::ALL
            .iter()
            .copied()
            .map(|mode| FrameGenerationRow {
                mode,
                enabled: true,
                gpu_name: None,
                unavailable: None,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        media::frame_generation::{
            FrameGenerationMode, FrameGenerationStatus, FrameGenerationUnavailable,
        },
        ui::projection::FrameGeneration,
    };

    fn base() -> FrameGeneration {
        test_projection()
    }

    #[test]
    fn frame_generation_status_separates_requested_from_effective() {
        let mut value = base();
        value.requested = FrameGenerationMode::Twice;
        for (status, effective) in [
            (FrameGenerationStatus::Off, "Effective: Off"),
            (
                FrameGenerationStatus::WaitingForRepeatedFrames,
                "Effective: Waiting for repeated frames",
            ),
            (
                FrameGenerationStatus::WaitingForMotion,
                "Effective: Waiting for motion",
            ),
            (FrameGenerationStatus::Generating, "Effective: Generating"),
        ] {
            value.status = status;
            assert_eq!(
                status_lines(&value),
                ["Requested: 2× — Experimental", effective]
            );
        }
    }

    #[test]
    fn frame_generation_unavailable_reason_is_its_own_line() {
        let mut value = base();
        value.requested = FrameGenerationMode::Quadruple;
        value.status = FrameGenerationStatus::Unavailable(FrameGenerationUnavailable::Unsupported);
        let lines = status_lines(&value);
        assert_eq!(lines[0], "Requested: 4× — Experimental");
        assert_eq!(lines[1], "Effective: Unavailable");
        assert_eq!(lines[2], FrameGenerationUnavailable::Unsupported.label());
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn frame_generation_gpu_name_is_not_a_status() {
        let mut value = base();
        value.requested = FrameGenerationMode::Quadruple;
        assert_eq!(gpu_line(&value), None);
        value.rows[2].gpu_name = Some("Test GPU".into());
        assert_eq!(gpu_line(&value).as_deref(), Some("GPU: Test GPU"));
        // The GPU line never implies an effective mode.
        assert_eq!(status_lines(&value)[1], "Effective: Off");
    }

    #[test]
    fn frame_generation_gpu_caption_distinguishes_identically_named_adapters() {
        let selector = FrameGenerationGpuSelector {
            candidates: vec![
                FrameGenerationGpu {
                    uuid: [1; 16],
                    name: "Identical GPU".into(),
                },
                FrameGenerationGpu {
                    uuid: [2; 16],
                    name: "Identical GPU".into(),
                },
            ],
            selected: Some([2; 16]),
            enabled: true,
            requires_off: false,
        };
        assert_eq!(
            gpu_caption(&selector, &selector.candidates[0]),
            "01010101-0101-0101-0101-010101010101 · Identical GPU",
        );
        assert_eq!(
            selected_gpu_caption(&selector),
            "02020202-0202-0202-0202-020202020202 · Identical GPU",
        );
    }

    #[test]
    fn frame_generation_disabled_rows_carry_their_reasons() {
        let mut value = base();
        value.rows[2].enabled = false;
        value.rows[2].unavailable = Some(FrameGenerationUnavailable::AmbiguousGpu);
        assert!(!row_enabled(&value, FrameGenerationMode::Quadruple));
        assert_eq!(
            row_reason(&value, FrameGenerationMode::Quadruple).as_deref(),
            Some(FrameGenerationUnavailable::AmbiguousGpu.label())
        );
        assert!(row_reason(&value, FrameGenerationMode::Off).is_none());
    }

    #[test]
    fn frame_generation_off_follows_the_projected_row() {
        let mut value = base();
        assert!(row_enabled(&value, FrameGenerationMode::Off));
        // A pending native change disables every row, Off included; the UI
        // never re-enables it on its own.
        for row in &mut value.rows {
            row.enabled = false;
        }
        for mode in FrameGenerationMode::ALL.iter().copied() {
            assert!(!row_enabled(&value, mode));
        }
    }

    #[test]
    fn frame_generation_intent_binds_rendered_tokens_and_mode() {
        let mut value = base();
        value.state_token = "state:7".into();
        value.probe_generation = "3".into();
        assert_eq!(
            select_intent(&value, FrameGenerationMode::Quadruple),
            Some(Intent::Select {
                state_token: "state:7".into(),
                probe_generation: "3".into(),
                mode: FrameGenerationMode::Quadruple,
            })
        );
        // The runtime only admits `state:<decimal>`; neither a bare sequence
        // nor a malformed prefix may dispatch.
        for token in ["", "7", "state:", "state:007", "state:-1", "state: 1"] {
            value.state_token = token.into();
            assert!(
                select_intent(&value, FrameGenerationMode::Off).is_none(),
                "state token {token:?} must not dispatch"
            );
        }
        value.state_token = "state:7".into();
        for probe in ["", "latest", "01", "-1"] {
            value.probe_generation = probe.into();
            assert!(
                select_intent(&value, FrameGenerationMode::Off).is_none(),
                "probe token {probe:?} must not dispatch"
            );
        }
        // The runtime emits the probe revision as a plain decimal, including
        // its initial zero.
        value.probe_generation = "0".into();
        assert!(select_intent(&value, FrameGenerationMode::Off).is_some());
    }

    #[test]
    fn frame_generation_install_dispatches_only_from_current_actionable_projection() {
        let mut value = base();
        assert_eq!(install_intent(&value), None);
        value.install = RifeInstall::Available { error: None };
        assert_eq!(
            install_intent(&value),
            Some(Intent::Install {
                state_token: "state:1".into(),
                probe_generation: "1".into()
            })
        );
        value.probe_generation = "stale".into();
        assert_eq!(install_intent(&value), None);
        value.probe_generation = "1".into();
        value.install = RifeInstall::Installing;
        assert_eq!(install_intent(&value), None);
        // A broken cache is reported with its recovery text and cannot
        // dispatch another deterministic-failure install attempt.
        value.install = RifeInstall::Unavailable {
            error: Some("Remove the RIFE cache and reopen the page.".into()),
        };
        assert_eq!(install_intent(&value), None);
        assert_eq!(
            install_status(&value.install),
            Some("Remove the RIFE cache and reopen the page.")
        );
    }
}
