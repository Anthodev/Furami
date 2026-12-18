//! Product top chrome for the GPUI frontend: the Brume ribbon and the
//! immediate selector surfaces.
//!
//! The ribbon shows the confirmed live selection; every selection is applied
//! immediately through the checked `RuntimeCoordinator` intents, so nothing
//! here keeps a pending draft. The host (`gpui.rs` and `companion_view.rs`)
//! owns native geometry, input shape, focus transfers and lifetime; this
//! module renders GPUI chrome only, reports the committed selector-panel
//! rectangle for the X input region, and never invents a second navigation or
//! media policy.
//!
//! Identity rules:
//!
//! - Row callbacks bind the opaque row key and the revisions *as rendered*; a
//!   valid stale pair still reaches the runtime guard, which refuses it.
//! - Only the wire-facing decimal tokens are parsed here
//!   (`selectionRevision`, `catalog.revision`, `output.revision`); malformed
//!   values dispatch nothing.
//! - The exact `N` or `N/D` framerate stays unrounded; the only decimal
//!   conversion is the human FPS label, which never feeds a dispatch.
//!
//! Module boundary: everything dispatched from an input event runs through
//! [`HostState`] (the same guarded pattern as `HostState::action()` /
//! `activate()`), because input closures here cannot reach `CompanionView`'s
//! private fields. [`TopChrome`] carries paint-time state and the selector's
//! transient editor buffers.
//!
//! Host integration surface: [`paint`] renders the capture-mode chrome,
//! [`chrome_targets`] feeds the companion's Tab chain, and the companion
//! measures the panel during the same paint.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, Entity, FocusHandle, Pixels, Role,
    ScrollHandle, SharedString, Size, Stateful, Subscription, Toggled, TransformationMatrix,
    WeakEntity, Window, canvas, div, fill, point, prelude::*, px, size,
};

use crate::ui::projection::{Selection, Size as ProjectedSize, Snapshot};

use super::{
    HostState, PendingFullscreen, brume,
    capture_context::capture_incident,
    chrome::Popup,
    companion_view::{CompanionView, PanelBounds, measure_panel},
    controls::{self, Activate, Activation, HitRegions, rate_fps},
    frame_generation,
    text_field::TextField,
};

/// Popup invoker keys for the top-region selectors.
pub(super) const SOURCE_ID: &str = "source";
/// Popup invoker key of the audio output selector.
pub(super) const OUTPUT_ID: &str = "output";
/// Popup invoker key of the resolution selector.
pub(super) const SIZE_ID: &str = "size";
/// Popup invoker key of the framerate selector.
pub(super) const RATE_ID: &str = "rate";

/// Catalog refresh cadence while a source/size/rate popup is open.
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const RIBBON_HEIGHT: f32 = brume::CONTROL_HEIGHT + 2. * brume::DIVIDER_WIDTH;
/// Joint segments touch the ribbon border directly: no container padding
/// and no inter-cell gap, so hover fills a whole segment and only the
/// outer contour is rounded.
const RIBBON_INSET: f32 = brume::DIVIDER_WIDTH;
const RIBBON_INNER_RADIUS: f32 = brume::RADIUS_RIBBON - RIBBON_INSET;
/// Inset of the inner segment seam from the segment's top and bottom
/// edges, so the discreet 1 px trait never touches the ribbon border.
const RIBBON_SEPARATOR_INSET: f32 = 2. * brume::GAP_SMALL;
const RIBBON_ICON: f32 = 16.;
/// Mini lock overlaid on the frame-generation pictogram while disabled.
const FRAME_GENERATION_LOCK_SIZE: f32 = 9.;
const RIBBON_FOCUS_BORDER: f32 = 2.;
const RIBBON_DENSE_PADDING: f32 = 3.;
const RIBBON_OUTPUT_PREVIEW: f32 = 64.;
const PICKER_TITLE_INSET: f32 = 16.;

/// Which selector surface a popup invoker names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SelectorKind {
    Source,
    Output,
    Size,
    Rate,
}

impl SelectorKind {
    /// The popup invoker key that opens this surface.
    pub(super) fn invoker(self) -> &'static str {
        match self {
            Self::Source => SOURCE_ID,
            Self::Output => OUTPUT_ID,
            Self::Size => SIZE_ID,
            Self::Rate => RATE_ID,
        }
    }

    /// The surface named by a popup invoker, or `None` for any other popup
    /// (the Options surface, menu and dialog popups).
    pub(super) fn from_invoker(invoker: &'static str) -> Option<Self> {
        match invoker {
            SOURCE_ID => Some(Self::Source),
            OUTPUT_ID => Some(Self::Output),
            SIZE_ID => Some(Self::Size),
            RATE_ID => Some(Self::Rate),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Source => "Capture source",
            Self::Output => "Playback output",
            Self::Size => "Resolution",
            Self::Rate => "Framerate",
        }
    }
}

/// Element id of the ribbon's frame-generation toggle.
const FRAME_GENERATION_ID: &str = "ribbon-frame-generation";
/// The toggle's painted value; its on/off state is in the cell's styling and
/// accessible name.
const FRAME_GENERATION_VALUE: &str = "2×";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RibbonControl {
    Picker(SelectorKind),
    FrameGeneration,
    Window,
}

const RIBBON_CELLS: usize = RibbonControl::ALL.len();

impl RibbonControl {
    const ALL: [Self; 6] = [
        Self::Picker(SelectorKind::Source),
        Self::Picker(SelectorKind::Output),
        Self::Picker(SelectorKind::Size),
        Self::Picker(SelectorKind::Rate),
        Self::FrameGeneration,
        Self::Window,
    ];

    fn selector(self) -> Option<SelectorKind> {
        match self {
            Self::Picker(kind) => Some(kind),
            Self::FrameGeneration | Self::Window => None,
        }
    }

    /// Whether the cell paints a value after its icon. The window toggle is
    /// icon-only: its state stays in its accessible name and hint.
    fn shows_value(self) -> bool {
        self != Self::Window
    }

    fn presentation(self, fullscreen: bool) -> (&'static str, &'static str, &'static str) {
        use SelectorKind::{Output, Rate, Size, Source};
        let (id, icon) = match self {
            Self::Picker(Source) => ("ribbon-source", "camera"),
            Self::Picker(Output) => ("ribbon-output", "headphones"),
            Self::Picker(Size) => ("ribbon-resolution", "device-desktop"),
            Self::Picker(Rate) => ("ribbon-rate", "activity"),
            // Replaced in `paint_ribbon` by `frame_generation_icon`, the
            // only place that knows both `checked` and `enabled`.
            Self::FrameGeneration => (FRAME_GENERATION_ID, "bolt-off"),
            Self::Window => (
                "ribbon-fullscreen",
                if fullscreen { "minimize" } else { "maximize" },
            ),
        };
        let title = match self {
            Self::Picker(kind) => kind.title(),
            Self::FrameGeneration => frame_generation::SWITCH_LABEL,
            Self::Window if fullscreen => "Exit full screen",
            Self::Window => "Enter full screen",
        };
        (id, icon, title)
    }

    fn focus(self, top: &TopChrome) -> &FocusHandle {
        match self {
            Self::Picker(SelectorKind::Source) => &top.source,
            Self::Picker(SelectorKind::Output) => &top.audio,
            Self::Picker(SelectorKind::Size) => &top.resolution,
            Self::Picker(SelectorKind::Rate) => &top.rate,
            Self::FrameGeneration => &top.frame_generation,
            Self::Window => &top.fullscreen,
        }
    }
}

/// Frame-generation pictogram and its disabled-only lock overlay. Disabled
/// takes precedence over checked (including during reopen): the bolt-off is
/// attenuated (via the caller's `DISABLED_TEXT` tint) and the lock gives a
/// shape cue beyond colour alone. Enabled checked shows the plain bolt,
/// enabled unchecked the plain bolt-off.
fn frame_generation_icon(checked: bool, enabled: bool) -> (&'static str, bool) {
    if enabled && checked {
        ("bolt", false)
    } else if enabled {
        ("bolt-off", false)
    } else {
        ("bolt-off", true)
    }
}

/// One entry of the companion's chrome Tab chain, with the scroll reveal that
/// keeps keyboard focus visible.
#[derive(Clone, Debug)]
pub(super) struct FocusTarget {
    pub(super) handle: FocusHandle,
    outer: Option<(ScrollHandle, usize)>,
    reveal: Option<FocusReveal>,
}

#[derive(Clone, Debug)]
enum FocusReveal {
    Item(ScrollHandle, usize),
    Control(ScrollHandle, PanelBounds),
}

impl FocusTarget {
    pub(super) fn plain(handle: &FocusHandle) -> Self {
        Self {
            handle: handle.clone(),
            outer: None,
            reveal: None,
        }
    }

    pub(super) fn scroll_item(handle: &FocusHandle, scroll: &ScrollHandle, index: usize) -> Self {
        Self {
            reveal: Some(FocusReveal::Item(scroll.clone(), index)),
            ..Self::plain(handle)
        }
    }

    fn within(mut self, scroll: &ScrollHandle, index: usize) -> Self {
        self.outer = Some((scroll.clone(), index));
        self
    }

    pub(super) fn scroll_control(
        handle: &FocusHandle,
        scroll: &ScrollHandle,
        bounds: &PanelBounds,
    ) -> Self {
        Self {
            reveal: Some(FocusReveal::Control(scroll.clone(), Rc::clone(bounds))),
            ..Self::plain(handle)
        }
    }
}

/// Nudge the owning scroll view so the focused target is fully visible.
pub(super) fn apply_reveal(target: &FocusTarget) {
    if let Some((scroll, index)) = &target.outer {
        scroll.scroll_to_item(*index);
    }
    match &target.reveal {
        Some(FocusReveal::Item(scroll, index)) => scroll.scroll_to_item(*index),
        Some(FocusReveal::Control(scroll, bounds)) => {
            if let Some(bounds) = bounds.get() {
                let viewport = scroll.bounds();
                // The measurement canvas is inside the control's border.
                let top = viewport.top() + px(2.);
                let bottom = viewport.bottom() - px(2.);
                let delta = if bounds.top() < top {
                    top - bounds.top()
                } else {
                    (bottom - bounds.bottom()).min(px(0.))
                };
                if delta != px(0.) {
                    let offset = scroll.offset();
                    scroll.set_offset(point(offset.x, offset.y + delta));
                }
            }
        }
        None => {}
    }
}

/// The runtime dispatch a rendered row performs. Every field is bound to the
/// frame that rendered the row: a valid stale pair still reaches the runtime
/// guard, which refuses it; nothing is re-resolved against newer state.
#[derive(Clone, Debug)]
struct RowAction {
    kind: SelectorKind,
    popup: Popup,
    selection_revision: String,
    catalog_revision: String,
    row: String,
    output_revision: Option<u64>,
}

/// Lexical decimal token check, mirroring the producer's `decimal` contract
/// (`crate::ui::catalog::decimal`): `0` or a non-zero-leading digit string,
/// parsed into `u64` without float conversion.
fn decimal_token(value: &str) -> Option<u64> {
    if value.is_empty()
        || !value.bytes().all(|byte| byte.is_ascii_digit())
        || (value.len() > 1 && value.starts_with('0'))
    {
        None
    } else {
        value.parse().ok()
    }
}

struct RibbonLayout {
    left: f32,
    width: f32,
    cell_widths: [f32; RIBBON_CELLS],
    truncated: [bool; 2],
    padding: f32,
}

impl RibbonLayout {
    /// Cell widths around values `text` wide. A value cell adds the
    /// icon-to-text gap and its value; the icon-only window toggle ignores its
    /// entry.
    fn cells(text: [f32; RIBBON_CELLS], padding: f32) -> [f32; RIBBON_CELLS] {
        let icon = RIBBON_ICON + 2. * padding;
        std::array::from_fn(|index| {
            if RibbonControl::ALL[index].shows_value() {
                icon + brume::GAP_SMALL + text[index]
            } else {
                icon
            }
        })
    }

    /// The border-only insets around the joint cells.
    fn frame() -> f32 {
        2. * RIBBON_INSET
    }

    /// Width of everything but the two device names, the only values that
    /// are ever shortened.
    fn fixed(mut text: [f32; RIBBON_CELLS], padding: f32) -> f32 {
        text[..2].fill(0.);
        Self::frame() + Self::cells(text, padding).iter().sum::<f32>()
    }

    /// A smaller font when the values that are never shortened (resolution,
    /// framerate, frame generation) cannot share one dense line at this
    /// width with two font sizes left for the device names; `None` keeps the
    /// font.
    fn shrunk_font(viewport_width: f32, text: [f32; RIBBON_CELLS], font_size: f32) -> Option<f32> {
        let chrome = Self::fixed([0.; RIBBON_CELLS], RIBBON_DENSE_PADDING);
        let fixed = Self::fixed(text, RIBBON_DENSE_PADDING) - chrome;
        let limit = viewport_width - 2. * brume::WINDOW_MARGIN - chrome - 2. * font_size;
        (fixed > limit && limit > 0.).then(|| font_size * limit / fixed)
    }

    fn fit(window: &Window, texts: &[SharedString; RIBBON_CELLS]) -> (Self, f32) {
        let width = f32::from(window.viewport_size().width);
        let mut font_size = brume::FONT_SIZE;
        let measure = |font_size| {
            texts.each_ref().map(|text| {
                if text.is_empty() {
                    0.
                } else {
                    text_width(window, text, font_size)
                }
            })
        };
        let mut text = measure(font_size);
        if let Some(shrunk) = Self::shrunk_font(width, text, font_size) {
            font_size = shrunk;
            text = measure(font_size);
        }
        (Self::new(width, text), font_size)
    }

    fn new(viewport_width: f32, mut text: [f32; RIBBON_CELLS]) -> Self {
        let available = (viewport_width - 2. * brume::WINDOW_MARGIN).max(1.);
        let natural = Self::frame() + Self::cells(text, 6.).iter().sum::<f32>();
        let padding = if natural <= available {
            6.
        } else {
            RIBBON_DENSE_PADDING
        };

        let [source, output, ..] = text;
        let budget = (available - Self::fixed(text, padding)).max(0.);
        let remaining = budget - source;
        let output_budget = if remaining >= output.min(RIBBON_OUTPUT_PREVIEW) {
            remaining
        } else {
            (budget * 0.5).max(remaining)
        };
        text[1] = output.min(output_budget);
        text[0] = source.min(budget - text[1]);
        let truncated = [text[0] < source, text[1] < output];

        let cell_widths = Self::cells(text, padding);
        let width = Self::frame() + cell_widths.iter().sum::<f32>();
        Self {
            left: (viewport_width - width) * 0.5,
            width,
            cell_widths,
            truncated,
            padding,
        }
    }

    fn cell_left(&self, index: usize) -> f32 {
        self.left + RIBBON_INSET + self.cell_widths[..index].iter().sum::<f32>()
    }

    fn hovered(&self, window: &Window) -> Option<RibbonControl> {
        let pointer = window.mouse_position();
        let top = brume::WINDOW_MARGIN + brume::DIVIDER_WIDTH;
        if !window.is_window_hovered()
            || pointer.y < px(top)
            || pointer.y >= px(top + brume::CONTROL_HEIGHT)
        {
            return None;
        }
        self.cell_widths
            .iter()
            .enumerate()
            .find_map(|(index, width)| {
                let left = self.cell_left(index);
                (pointer.x >= px(left) && pointer.x < px(left + width))
                    .then_some(RibbonControl::ALL[index])
            })
    }

    fn picker(&self, viewport: Size<Pixels>) -> Bounds<Pixels> {
        let margin = brume::WINDOW_MARGIN;
        let width = brume::POPUP_MAX_WIDTH.min((f32::from(viewport.width) - 2. * margin).max(1.));
        let top = below_ribbon();
        Bounds::new(
            gpui::point(
                px(clamp_to_window(self.left, width, f32::from(viewport.width))),
                px(top),
            ),
            gpui::size(px(width), (viewport.height - px(top + margin)).max(px(1.))),
        )
    }
}

fn clamp_to_window(left: f32, width: f32, viewport_width: f32) -> f32 {
    let margin = brume::WINDOW_MARGIN;
    left.min(viewport_width - margin - width).max(margin)
}

pub(super) fn below_ribbon() -> f32 {
    brume::WINDOW_MARGIN + RIBBON_HEIGHT + brume::GAP
}

fn accepts_chrome(state: &HostState) -> bool {
    state.accepts_input() && state.view.close_dialog.is_empty() && state.overlay_opacity > 0.
}

/// The gate every ribbon control dispatches through: chrome input accepted
/// and no popup covering the ribbon.
pub(super) fn ribbon_accepts(state: &HostState) -> bool {
    accepts_chrome(state) && state.chrome.popup().is_none()
}

// ── HostState extension (guarded dispatch, the action()/activate() pattern) ─

impl HostState {
    /// Begin one selector epoch. Opening Source/Size/Rate also refreshes the
    /// catalog immediately and arms the two-second deadline.
    pub(super) fn open_top_selector(&mut self, kind: SelectorKind) -> bool {
        if !accepts_chrome(self) || self.chrome.popup().is_some() || self.view.snapshot.is_none() {
            return false;
        }
        let now = Instant::now();
        self.chrome.open_popup(kind.invoker(), now);
        if kind != SelectorKind::Output {
            dispatch_refresh(self);
            self.top_refresh_due = Some(now + REFRESH_INTERVAL);
        }
        true
    }

    /// Cancel the deadline when Escape or an outside press dismisses a popup.
    pub(super) fn stop_top_refresh(&mut self) {
        self.top_refresh_due = None;
    }

    /// Dispatch one catalog refresh when the two-second schedule is due and a
    /// source/size/rate popup is still open and available.
    pub(super) fn top_refresh_tick(&mut self) {
        let Some(due) = self.top_refresh_due else {
            return;
        };
        let now = Instant::now();
        if now < due {
            return;
        }
        let open = self
            .chrome
            .popup()
            .and_then(|popup| SelectorKind::from_invoker(popup.invoker));
        if matches!(open, None | Some(SelectorKind::Output)) {
            self.top_refresh_due = None;
            return;
        }
        if !accepts_chrome(self) {
            return;
        }
        dispatch_refresh(self);
        self.top_refresh_due = Some(now + REFRESH_INTERVAL);
    }

    /// Fullscreen request from a pointer or keyboard control activation: the
    /// same confirmed native path as F11, without the F11 physical-key latch
    /// that only a real F11 key release clears. May be hoisted into `gpui.rs`.
    pub(super) fn request_fullscreen_from_control(&mut self) -> bool {
        if !self.accepts_input() || !self.fullscreen_restored || self.fullscreen_pending.is_some() {
            return false;
        }
        self.fullscreen_pending = Some(PendingFullscreen::new(
            !self.native_fullscreen,
            true,
            Instant::now(),
        ));
        self.fullscreen_intent = true;
        true
    }
}

/// Dispatch one catalog refresh. Only the closing state is guarded here; the
/// button adds its own busy gate.
fn dispatch_refresh(state: &mut HostState) {
    let update = state.runtime.refresh_catalogs();
    state.consume(update);
}

/// Dispatch one rendered row through the checked runtime intents, guarding on
/// the rendered popup identity. This is the `HostState::action()`/`activate()`
/// pattern: verify the surface still shows what was clicked, then hand the
/// opaque payload to the runtime and consume the projection.
fn dispatch_row(state: &mut HostState, action: &RowAction) -> bool {
    if state.chrome.popup() != Some(action.popup) || !accepts_chrome(state) {
        return false;
    }
    let update = match action.kind {
        SelectorKind::Source => {
            if decimal_token(&action.selection_revision).is_none()
                || decimal_token(&action.catalog_revision).is_none()
            {
                return false;
            }
            state.runtime.select_capture(
                &action.selection_revision,
                &action.catalog_revision,
                &action.row,
            )
        }
        SelectorKind::Size => {
            if decimal_token(&action.selection_revision).is_none()
                || decimal_token(&action.catalog_revision).is_none()
            {
                return false;
            }
            state.runtime.select_size(
                &action.selection_revision,
                &action.catalog_revision,
                &action.row,
            )
        }
        SelectorKind::Rate => {
            if decimal_token(&action.selection_revision).is_none()
                || decimal_token(&action.catalog_revision).is_none()
            {
                return false;
            }
            state.runtime.select_rate(
                &action.selection_revision,
                &action.catalog_revision,
                &action.row,
            )
        }
        SelectorKind::Output => {
            let Some(revision) = action.output_revision else {
                return false;
            };
            // SubmitStatus intents poll and consume so projected refusals
            // render.
            let _status = state.runtime.select_output(&action.row, revision);
            state.runtime.poll()
        }
    };
    state.consume(update);
    true
}

// ── Activation closures ─────────────────────────────────────────────────────
// Every closure checks its rendered surface before dispatch or focus changes.

fn ribbon_activate(
    state: Rc<RefCell<HostState>>,
    view: WeakEntity<CompanionView>,
    kind: Option<SelectorKind>,
) -> Activate {
    Rc::new(move |source, window, cx| {
        let changed = {
            let mut state = state.borrow_mut();
            if !ribbon_accepts(&state) {
                return;
            }
            let changed = match kind {
                Some(kind) => state.open_top_selector(kind),
                None => state.request_fullscreen_from_control(),
            };
            if changed {
                state.focus_intent |= source == Activation::Accessibility;
            }
            changed
        };
        if changed && let Some(view) = view.upgrade() {
            view.update(cx, |view, cx| {
                if kind.is_some() {
                    view.focus_selector(source == Activation::Keyboard, window, cx);
                }
                cx.notify();
            });
        }
    })
}

fn row_activation(
    state: Rc<RefCell<HostState>>,
    view: WeakEntity<CompanionView>,
    action: RowAction,
) -> Activate {
    Rc::new(move |source, _window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.finish_mode_editor_for_popup(action.popup, cx)
        });
        {
            let mut state = state.borrow_mut();
            if !dispatch_row(&mut state, &action) {
                return;
            }
            state.focus_intent |= source == Activation::Accessibility;
        }
        let _ = view.update(cx, |_, cx| cx.notify());
    })
}

fn refresh_activation(
    state: Rc<RefCell<HostState>>,
    view: WeakEntity<CompanionView>,
    popup: Popup,
) -> Activate {
    Rc::new(move |source, _window, cx| {
        {
            let mut state = state.borrow_mut();
            if state.chrome.popup() != Some(popup)
                || !accepts_chrome(&state)
                || !state
                    .view
                    .snapshot
                    .as_deref()
                    .is_some_and(|snapshot| !snapshot.catalog.busy && !snapshot.closing)
            {
                return;
            }
            state.focus_intent |= source == Activation::Accessibility;
            dispatch_refresh(&mut state);
        }
        let _ = view.update(cx, |_, cx| cx.notify());
    })
}

// ── Top chrome paint-time state ─────────────────────────────────────────────

/// Top-chrome presentation state owned by `CompanionView`. Holds the fixed
/// ribbon focus handles, the rendered rows' focus handles and the popup
/// surface scroll handles. Everything mutable from an input event lives on
/// [`HostState`] instead, because input closures cannot reach this struct.
pub(super) struct TopChrome {
    source: FocusHandle,
    audio: FocusHandle,
    resolution: FocusHandle,
    rate: FocusHandle,
    frame_generation: FocusHandle,
    fullscreen: FocusHandle,
    popup_root: FocusHandle,
    refresh: FocusHandle,
    /// Focus handles of rendered rows, keyed by their stable element id, so a
    /// catalog refresh that keeps a row keeps its focus node.
    row_handles: RefCell<HashMap<String, FocusHandle>>,
    panel_scroll: ScrollHandle,
    list_scroll: ScrollHandle,
    editor: Option<ModeEditor>,
}

impl TopChrome {
    pub(super) fn new(cx: &mut Context<CompanionView>) -> Self {
        Self {
            source: cx.focus_handle(),
            audio: cx.focus_handle(),
            resolution: cx.focus_handle(),
            rate: cx.focus_handle(),
            frame_generation: cx.focus_handle(),
            fullscreen: cx.focus_handle(),
            popup_root: cx.focus_handle(),
            refresh: cx.focus_handle(),
            row_handles: RefCell::default(),
            panel_scroll: ScrollHandle::new(),
            list_scroll: ScrollHandle::new(),
            editor: None,
        }
    }

    pub(super) fn focused_editor(&self, window: &Window, cx: &App) -> Option<&FocusHandle> {
        self.editor
            .as_ref()
            .filter(|editor| {
                editor.enabled
                    && !editor.group.is_focused(window)
                    && editor.group.contains_focused(window, cx)
            })
            .map(|editor| &editor.group)
    }

    #[cfg(all(test, feature = "gpui-tests"))]
    pub(super) fn first_mode_field(&self) -> Option<&Entity<TextField>> {
        self.editor.as_ref().map(|editor| &editor.first)
    }

    pub(super) fn editor_for_popup(&self, popup: Popup) -> Option<&FocusHandle> {
        self.editor
            .as_ref()
            .filter(|editor| editor.popup == popup)
            .map(|editor| &editor.group)
    }

    pub(super) fn editor_has_field(&self, target: &FocusHandle, cx: &App) -> bool {
        self.editor.as_ref().is_some_and(|editor| {
            std::iter::once(&editor.first)
                .chain(editor.second.iter())
                .any(|field| field.read(cx).handle() == *target)
        })
    }

    pub(super) fn finish_editor(
        &self,
        state: &mut HostState,
        expected: &FocusHandle,
        cx: &mut App,
    ) {
        if let Some(editor) = &self.editor
            && editor.group == *expected
        {
            editor.finish(state, cx);
        }
    }
}

#[derive(PartialEq)]
enum ProjectedMode {
    Size(Option<ProjectedSize>),
    Rate(Option<String>),
}

struct ModeEditor {
    popup: Popup,
    source: String,
    format_policy: &'static str,
    manual_format: String,
    // Interval descriptors depend on the selected size, but size descriptors
    // do not depend on the rate.
    interval_size: Option<ProjectedSize>,
    projected: ProjectedMode,
    revisions: (String, String),
    enabled: bool,
    group: FocusHandle,
    first: Entity<TextField>,
    second: Option<Entity<TextField>>,
    _blur: Subscription,
}

impl ModeEditor {
    fn values(projected: &ProjectedMode) -> (String, Option<String>) {
        match projected {
            ProjectedMode::Size(size) => (
                size.map_or_else(String::new, |size| size.width.to_string()),
                Some(size.map_or_else(String::new, |size| size.height.to_string())),
            ),
            ProjectedMode::Rate(rate) => (rate.clone().unwrap_or_default(), None),
        }
    }

    fn new(
        popup: Popup,
        selection: Option<&Selection>,
        size_mode: bool,
        window: &mut Window,
        cx: &mut Context<CompanionView>,
    ) -> Self {
        let group = cx.focus_handle();
        let observed = group.clone();
        let blur = cx.on_focus_out(&group, window, move |view, _, _, cx| {
            view.finish_mode_editor(&observed, cx);
        });
        let projected = Self::projected(selection, size_mode);
        let (first, second) = Self::values(&projected);
        let first = cx.new(|cx| {
            TextField::new(
                if size_mode {
                    "Width in pixels"
                } else {
                    "Exact framerate: an integer or N/D"
                },
                first,
                cx,
            )
        });
        let second =
            second.map(|height| cx.new(|cx| TextField::new("Height in pixels", height, cx)));
        Self {
            popup,
            source: selection.map_or_else(String::new, |s| s.source_key.clone()),
            format_policy: selection.map_or("", |s| s.format_policy),
            manual_format: selection.map_or_else(String::new, |s| s.manual_format_key.clone()),
            interval_size: Self::interval_size(selection, size_mode),
            projected,
            revisions: (String::new(), String::new()),
            enabled: true,
            group,
            first,
            second,
            _blur: blur,
        }
    }

    fn interval_size(selection: Option<&Selection>, size_mode: bool) -> Option<ProjectedSize> {
        selection.filter(|_| !size_mode).and_then(|s| s.size)
    }

    fn projected(selection: Option<&Selection>, size_mode: bool) -> ProjectedMode {
        if size_mode {
            ProjectedMode::Size(selection.and_then(|s| s.size))
        } else {
            ProjectedMode::Rate(
                selection
                    .and_then(|s| s.rate.as_ref())
                    .map(|r| r.text.clone()),
            )
        }
    }

    fn paint(
        slot: &mut Option<Self>,
        popup: Popup,
        snapshot: &Snapshot,
        size_mode: bool,
        window: &mut Window,
        cx: &mut Context<CompanionView>,
    ) -> Stateful<Div> {
        let selection = snapshot.selection.as_ref();
        if slot.as_ref().is_some_and(|editor| {
            editor.popup != popup
                || editor.source != selection.map_or("", |s| s.source_key.as_str())
                || editor.format_policy != selection.map_or("", |s| s.format_policy)
                || editor.manual_format != selection.map_or("", |s| s.manual_format_key.as_str())
                || editor.interval_size != Self::interval_size(selection, size_mode)
        }) {
            *slot = None;
        }
        let editor = slot.get_or_insert_with(|| Self::new(popup, selection, size_mode, window, cx));
        let projected_changed = match &editor.projected {
            ProjectedMode::Size(size) => *size != selection.and_then(|s| s.size),
            ProjectedMode::Rate(rate) => {
                rate.as_deref()
                    != selection
                        .and_then(|s| s.rate.as_ref())
                        .map(|r| r.text.as_str())
            }
        };
        if projected_changed {
            editor.projected = Self::projected(selection, size_mode);
            let (first, second) = Self::values(&editor.projected);
            editor.first.update(cx, |field, cx| field.reset(first, cx));
            if let Some((field, value)) = editor.second.as_ref().zip(second) {
                field.update(cx, |field, cx| field.reset(value, cx));
            }
        }
        let enabled = snapshot.can_edit_selection && selection.is_some();
        if editor.enabled != enabled {
            editor.enabled = enabled;
            for field in std::iter::once(&editor.first).chain(editor.second.iter()) {
                field.update(cx, |field, cx| field.set_enabled(enabled, cx));
            }
        }
        editor.revisions.0.clone_from(&snapshot.selection_revision);
        editor.revisions.1.clone_from(&snapshot.catalog.revision);
        let field = |title, entity: &Entity<TextField>| {
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(brume::GAP_SMALL))
                .child(label(title, LabelVariant::Secondary, enabled))
                .child(entity.clone())
        };
        controls::status_card()
            .bg(brume::MANTLE)
            .id("mode-editor-group")
            .tab_stop(false)
            .track_focus(&editor.group)
            .w_full()
            .flex()
            .gap(px(brume::GAP_SMALL))
            .child(field(
                if size_mode {
                    "Width"
                } else {
                    "Framerate (e.g. 30000/1001)"
                },
                &editor.first,
            ))
            .children(editor.second.as_ref().map(|entity| field("Height", entity)))
    }

    fn finish(&self, state: &mut HostState, cx: &mut App) {
        if !self.enabled
            || state.chrome.popup() != Some(self.popup)
            || !accepts_chrome(state)
            || decimal_token(&self.revisions.0).is_none()
            || decimal_token(&self.revisions.1).is_none()
        {
            return;
        }
        let first = self.first.read(cx);
        let second = self.second.as_ref().map(|field| field.read(cx));
        if first.is_composing()
            || second.is_some_and(TextField::is_composing)
            || !(first.is_dirty() || second.is_some_and(TextField::is_dirty))
        {
            return;
        }
        let valid = match second {
            Some(height) => positive_u32(first.text()) && positive_u32(height.text()),
            None => valid_exact_rate(first.text()),
        };
        if !valid {
            return;
        }
        // Consume the genuine edit before calling the runtime: Enter followed
        // by blur (or a refusal) must not submit it again.
        let first = self.first.update(cx, |field, _| field.take_edit());
        let second = self
            .second
            .as_ref()
            .map(|field| field.update(cx, |field, _| field.take_edit()));
        let (revision, catalog) = &self.revisions;
        let update = if let Some(height) = second {
            state.runtime.set_size(revision, catalog, &first, &height)
        } else {
            state.runtime.set_rate(revision, catalog, &first)
        };
        state.consume(update);
    }
}

fn positive_u32(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
        && text.parse::<u32>().is_ok_and(|value| value != 0)
}

fn valid_exact_rate(text: &str) -> bool {
    let (numerator, denominator) = text.split_once('/').unwrap_or((text, "1"));
    positive_u32(numerator) && positive_u32(denominator)
}

/// The ribbon focus handle a selector popup returns focus to when it is
/// dismissed.
pub(super) fn restore_handle(top: &TopChrome, invoker: &'static str) -> Option<FocusHandle> {
    SelectorKind::from_invoker(invoker).map(|kind| RibbonControl::Picker(kind).focus(top).clone())
}

/// The popup panel's own focus handle, used when a selector surface has no
/// reachable control and focus lands on the panel itself.
pub(super) fn popup_root(top: &TopChrome) -> FocusHandle {
    top.popup_root.clone()
}

/// The chrome Tab chain contributed by the top chrome: the ribbon cells (the
/// frame-generation toggle only while enabled) when no popup is open,
/// otherwise the open selector surface's reachable controls in visual order. Entries the companion appends after these (the
/// volume rail, later the bottom tool) must only be added while no popup is
/// open, matching their paint conditions.
pub(super) fn chrome_targets(top: &TopChrome, state: &HostState, cx: &App) -> Vec<FocusTarget> {
    if !accepts_chrome(state) {
        return Vec::new();
    }
    match state
        .chrome
        .popup()
        .and_then(|popup| SelectorKind::from_invoker(popup.invoker))
    {
        Some(kind) => popup_targets(top, state, kind, cx),
        None => ribbon_targets(top, state),
    }
}

fn ribbon_targets(top: &TopChrome, state: &HostState) -> Vec<FocusTarget> {
    // The projected snapshot gates every ribbon control.
    let Some(snapshot) = state.view.snapshot.as_deref() else {
        return Vec::new();
    };
    // A disabled frame-generation toggle is no Tab stop, even while it keeps
    // the focus it held when a toggle started the capture reopen.
    let frame_generation = frame_generation::mode_switch(&snapshot.frame_generation).enabled;
    RibbonControl::ALL
        .into_iter()
        .filter(|control| *control != RibbonControl::FrameGeneration || frame_generation)
        .map(|control| FocusTarget::plain(control.focus(top)))
        .collect()
}

fn popup_targets(
    top: &TopChrome,
    state: &HostState,
    kind: SelectorKind,
    cx: &App,
) -> Vec<FocusTarget> {
    let Some(snapshot) = state.view.snapshot.as_deref() else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    // The title is the first child; notices preceding the list are also
    // direct children of the scrollable panel body.
    let list_index = match kind {
        SelectorKind::Source => {
            1 + usize::from(!snapshot.catalog.error.is_empty())
                + usize::from(!snapshot.catalog.capability_reason.is_empty())
        }
        SelectorKind::Output => 1,
        SelectorKind::Size | SelectorKind::Rate => {
            1 + usize::from(!snapshot.catalog.error.is_empty())
        }
    };
    let row_target = |key: &str, index| {
        FocusTarget::scroll_item(&row_handle(top, key, cx), &top.list_scroll, index)
            .within(&top.panel_scroll, list_index)
    };
    match kind {
        SelectorKind::Source => {
            // The refresh button is enabled only while the catalog is not
            // busy and the application is not closing.
            if !snapshot.catalog.busy && !snapshot.closing {
                targets.push(FocusTarget::scroll_item(&top.refresh, &top.panel_scroll, 0));
            }
            for (index, row) in snapshot.catalog.source_rows.iter().enumerate() {
                if snapshot.can_edit_selection && row.eligible {
                    targets.push(row_target(&row.key, index));
                }
            }
        }
        SelectorKind::Output => {
            for (index, row) in snapshot.output.rows.iter().enumerate() {
                if row.eligible {
                    targets.push(row_target(&row.key, index));
                }
            }
        }
        SelectorKind::Size => {
            let editable = snapshot.can_edit_selection && snapshot.selection.is_some();
            for (index, row) in snapshot.catalog.size_rows.iter().enumerate() {
                if editable && row.eligible {
                    targets.push(row_target(&row.key, index));
                }
            }
        }
        SelectorKind::Rate => {
            let editable = snapshot.can_edit_selection && snapshot.selection.is_some();
            for (index, row) in snapshot.catalog.rate_rows.iter().enumerate() {
                if editable && row.eligible {
                    targets.push(row_target(&row.key, index));
                }
            }
        }
    }
    if let Some(editor) = &top.editor
        && Some(editor.popup) == state.chrome.popup()
        && editor.enabled
    {
        let rows_empty = match kind {
            SelectorKind::Size => snapshot.catalog.size_rows.is_empty(),
            SelectorKind::Rate => snapshot.catalog.rate_rows.is_empty(),
            _ => true,
        };
        for field in std::iter::once(&editor.first).chain(editor.second.iter()) {
            targets.push(FocusTarget::scroll_item(
                &field.read(cx).handle(),
                &top.panel_scroll,
                list_index + usize::from(!rows_empty) + 1,
            ));
        }
    }
    targets
}

/// Get-or-create the focus handle of one rendered row.
fn row_handle(top: &TopChrome, key: &str, cx: &App) -> FocusHandle {
    let mut handles = top.row_handles.borrow_mut();
    handles
        .entry(key.to_owned())
        .or_insert_with(|| cx.focus_handle())
        .clone()
}

/// Drop focus handles of rows that are not part of the current list.
fn retain_rows(top: &TopChrome, keys: &[String]) {
    top.row_handles
        .borrow_mut()
        .retain(|key, _| keys.contains(key));
}

// ── Painting ────────────────────────────────────────────────────────────────

/// Render the capture-mode top chrome: the Brume ribbon and, while a selector
/// popup is open, its surface. Qualification mode keeps its own verified
/// companion rendering; `enabled` is the companion's `accepts_chrome` fact.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    top: &mut TopChrome,
    host: &Rc<RefCell<HostState>>,
    popup: Option<Popup>,
    enabled: bool,
    panel: Option<&PanelBounds>,
    regions: &HitRegions,
    window: &mut Window,
    cx: &mut Context<CompanionView>,
) -> Div {
    if top
        .editor
        .as_ref()
        .is_some_and(|editor| Some(editor.popup) != popup)
    {
        top.editor = None;
    }
    if !enabled {
        // Mandatory decisions paint no top chrome while a session dialog owns
        // the window.
        return div();
    }
    let state = host.borrow();
    let snapshot = state.view.snapshot.as_deref();
    let fullscreen = state.view.fullscreen;
    let values = ribbon_values(snapshot);
    let generation = snapshot.map(|snapshot| &snapshot.frame_generation);
    let mode_switch = generation.map(frame_generation::mode_switch);
    let viewport = window.viewport_size();
    let (layout, font_size) = RibbonLayout::fit(window, &values);
    let picker = popup.and_then(|popup| SelectorKind::from_invoker(popup.invoker));
    let interactive = popup.is_none() && snapshot.is_some();
    let hint = (interactive && !snapshot.is_some_and(capture_incident))
        .then(|| {
            if state.chrome.keyboard_focused() || window.last_input_was_keyboard() {
                RibbonControl::ALL
                    .into_iter()
                    .find(|control| control.focus(top).is_focused(window))
            } else {
                layout.hovered(window)
            }
        })
        .flatten();
    let keyboard_focused = state.chrome.keyboard_focused();
    let weak = cx.weak_entity();
    let mut ribbon = div()
        .absolute()
        .left(px(layout.left))
        .top(px(brume::WINDOW_MARGIN))
        .w(px(layout.width))
        .h(px(RIBBON_HEIGHT))
        .flex()
        .items_stretch()
        .overflow_hidden()
        .rounded(px(brume::RADIUS_RIBBON))
        .bg(brume::panel_background())
        .border_1()
        .border_color(brume::SEPARATOR);

    let mut hint_element = None;
    for (index, (control, value)) in RibbonControl::ALL.into_iter().zip(values).enumerate() {
        let (id, icon, title) = control.presentation(fullscreen);
        let is_framegen = control == RibbonControl::FrameGeneration;
        let checked = is_framegen && mode_switch.as_ref().is_some_and(|mode| mode.checked);
        let activation = if !interactive {
            None
        } else if is_framegen {
            generation.and_then(|generation| {
                frame_generation::ribbon_activation(host, weak.clone(), generation)
            })
        } else {
            Some(ribbon_activate(
                Rc::clone(host),
                weak.clone(),
                control.selector(),
            ))
        };
        let enabled = activation.is_some();
        let (icon, show_lock) = if is_framegen {
            frame_generation_icon(checked, enabled)
        } else {
            (icon, false)
        };
        let name: SharedString = if is_framegen {
            let status = if !enabled {
                "Unavailable"
            } else if checked {
                "On"
            } else {
                "Off"
            };
            let reason = mode_switch.as_ref().and_then(|mode| mode.reason.as_deref());
            match reason {
                Some(reason) => format!("{title}: {status} — {reason}"),
                None => format!("{title}: {status}"),
            }
            .into()
        } else if control == RibbonControl::Window {
            title.into()
        } else {
            format!("{title}: {value}").into()
        };
        if hint == Some(control) {
            hint_element = Some(paint_hint(
                name.clone(),
                layout.cell_left(index),
                viewport.width.into(),
                window,
            ));
        }
        let tint = if checked && enabled {
            brume::ACCENT
        } else if snapshot.is_some() && (!is_framegen || enabled) {
            brume::SECONDARY
        } else {
            brume::DISABLED_TEXT
        };
        let focus = control.focus(top);
        let segment = RibbonSegment::at(index);
        let mut cell = div()
            .id(id)
            .accessibility_id(id)
            .w(px(layout.cell_widths[index]))
            .flex()
            .flex_shrink_0()
            .items_center()
            .px(px(layout.padding - RIBBON_FOCUS_BORDER))
            .gap(px(brume::GAP_SMALL))
            .border_2()
            .border_color(
                if interactive && keyboard_focused && focus.is_focused(window) {
                    brume::ACCENT.into()
                } else {
                    gpui::transparent_black()
                },
            )
            .role(Role::Button)
            .aria_label(name)
            .tab_stop(enabled)
            .map(|cell| segment.style(cell))
            .when(checked && enabled, |cell| cell.bg(brume::CONTROL_PRESSED))
            .when(picker.is_some() && picker == control.selector(), |cell| {
                cell.bg(brume::CONTROL_HOVER)
            })
            .child(
                div()
                    .relative()
                    .w(px(RIBBON_ICON))
                    .h(px(RIBBON_ICON))
                    .child(glyph(brume::icon(icon), RIBBON_ICON, tint))
                    .when(show_lock, |badge| {
                        badge.child(div().absolute().right(px(-2.)).bottom(px(-2.)).child(glyph(
                            brume::icon("lock"),
                            FRAME_GENERATION_LOCK_SIZE,
                            brume::FOREGROUND,
                        )))
                    }),
            )
            .when(!control.shows_value(), |cell| cell.justify_center())
            .when(control.shows_value(), |cell| {
                cell.child(
                    div()
                        .text_size(px(font_size))
                        .text_color(if snapshot.is_some() && (!is_framegen || enabled) {
                            brume::FOREGROUND
                        } else {
                            tint
                        })
                        .whitespace_nowrap()
                        .when(layout.truncated.get(index) == Some(&true), |value| {
                            value.flex_1().min_w(px(0.)).truncate()
                        })
                        .child(value),
                )
            });
        if index > 0 {
            // Paint-only seam on the joint with the previous segment: it
            // adds no width, spacing or hit area (see `ribbon_separator`).
            cell = cell.child(ribbon_separator(index));
        }
        if enabled || (interactive && is_framegen && focus.is_focused(window)) {
            cell = cell
                .track_focus(focus)
                .focus_visible(|style| style.border_color(brume::ACCENT));
        }
        if interactive {
            let view = weak.clone();
            cell = cell
                .on_hover(move |_, _, cx| {
                    let _ = view.update(cx, |_, cx| cx.notify());
                })
                .child(hit_layer(regions, -RIBBON_FOCUS_BORDER, segment));
        }
        if let Some(activation) = activation {
            cell = with_activation(
                cell.hover(|style| style.bg(brume::CONTROL_HOVER))
                    .active(|style| style.bg(brume::CONTROL_PRESSED)),
                activation,
            );
        }
        ribbon = ribbon.child(cell.debug_selector(|| id.to_owned()));
    }

    let mut root = div().child(ribbon).children(hint_element);
    if let (Some(kind), Some(popup), Some(snapshot)) = (picker, popup, snapshot) {
        root = root.child(paint_popup(
            top,
            host,
            kind,
            popup,
            snapshot,
            layout.picker(viewport),
            panel,
            regions,
            window,
            cx,
        ));
    }
    root
}

fn ribbon_values(snapshot: Option<&Snapshot>) -> [SharedString; RIBBON_CELLS] {
    let field = |value: &str, fallback: &'static str| {
        if value.is_empty() {
            SharedString::new_static(fallback)
        } else if value.contains(['\n', '\r']) {
            value.replace(['\n', '\r'], " ").into()
        } else {
            value.into()
        }
    };
    let framegen = SharedString::new_static(FRAME_GENERATION_VALUE);
    let window = SharedString::new_static("");
    let Some(snapshot) = snapshot else {
        let unavailable = SharedString::new_static("—");
        return [
            unavailable.clone(),
            "Auto".into(),
            unavailable.clone(),
            unavailable,
            framegen,
            window,
        ];
    };
    let resolved = snapshot.applied.as_ref().or(snapshot.last_valid.as_ref());
    [
        field(&snapshot.live.source_label, "—"),
        field(&snapshot.output.selected_label, "Auto"),
        field(
            resolved
                .and_then(|row| row.size)
                .map_or("", |_| snapshot.live.size_label.as_str()),
            "—",
        ),
        resolved
            .and_then(|row| row.rate.as_ref())
            .map_or_else(|| "—".into(), |rate| rate_fps(&rate.text).into()),
        framegen,
        window,
    ]
}

fn text_width(window: &Window, text: &SharedString, font_size: f32) -> f32 {
    let run = window.text_style().to_run(text.len());
    f32::from(
        window
            .text_system()
            .shape_line(text.clone(), px(font_size), &[run], None)
            .width(),
    )
    .ceil()
}

fn paint_hint(text: SharedString, anchor: f32, viewport_width: f32, window: &Window) -> Div {
    let font_size = 12.;
    let width = (text_width(window, &text, font_size) + 2. * (brume::GAP + brume::DIVIDER_WIDTH))
        .min(viewport_width - 2. * brume::WINDOW_MARGIN);
    div()
        .absolute()
        .left(px(clamp_to_window(anchor, width, viewport_width)))
        .top(px(below_ribbon()))
        .w(px(width))
        .px(px(brume::GAP))
        .py(px(brume::GAP_SMALL))
        .rounded(px(brume::RADIUS_CONTROL))
        .bg(brume::TRACK)
        .border_1()
        .border_color(brume::DIVIDER)
        .text_size(px(font_size))
        .text_color(brume::FOREGROUND)
        .child(text)
}

#[allow(clippy::too_many_arguments)]
fn paint_popup(
    top: &mut TopChrome,
    host: &Rc<RefCell<HostState>>,
    kind: SelectorKind,
    popup: Popup,
    snapshot: &Snapshot,
    bounds: Bounds<Pixels>,
    panel: Option<&PanelBounds>,
    regions: &HitRegions,
    window: &mut Window,
    cx: &mut Context<CompanionView>,
) -> Stateful<Div> {
    div()
        .id("top-selector-popup")
        .absolute()
        .left(bounds.origin.x)
        .top(bounds.origin.y)
        .w(bounds.size.width)
        .max_h(bounds.size.height)
        .rounded(px(brume::RADIUS_SURFACE))
        .bg(brume::panel_background())
        .border_1()
        .border_color(brume::SEPARATOR)
        .role(Role::Group)
        .aria_label(kind.title())
        .tab_stop(false)
        .track_focus(&top.popup_root)
        .children(panel.map(|panel| measure_panel(Rc::clone(panel))))
        .child(
            paint_selector(top, host, kind, popup, snapshot, regions, window, cx)
                .max_h((bounds.size.height - px(2. * brume::DIVIDER_WIDTH)).max(px(1.)))
                .p(px(brume::EDGE))
                .overflow_y_scroll()
                .track_scroll(&top.panel_scroll),
        )
}

#[allow(clippy::too_many_arguments)]
fn paint_selector(
    top: &mut TopChrome,
    host: &Rc<RefCell<HostState>>,
    kind: SelectorKind,
    popup: Popup,
    snapshot: &Snapshot,
    regions: &HitRegions,
    window: &mut Window,
    cx: &mut Context<CompanionView>,
) -> Stateful<Div> {
    let weak = cx.weak_entity();
    let mut panel = div()
        .id("top-selector-body")
        .flex()
        .flex_col()
        .gap(px(brume::GAP));
    let title = || {
        label(kind.title(), LabelVariant::Title, true)
            .pl(px(PICKER_TITLE_INSET - brume::EDGE - brume::DIVIDER_WIDTH))
            .py(px(brume::GAP_SMALL))
    };
    match kind {
        SelectorKind::Source => {
            let refreshable = !snapshot.catalog.busy && !snapshot.closing;
            panel = panel.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(brume::GAP))
                    .child(title().flex_1().min_w(px(0.)))
                    .child(icon_button(
                        "source-refresh",
                        "refresh",
                        "Refresh catalogs",
                        refreshable,
                        &top.refresh,
                        regions,
                        refreshable
                            .then(|| refresh_activation(Rc::clone(host), weak.clone(), popup)),
                    )),
            );
            if !snapshot.catalog.error.is_empty() {
                panel = panel.child(controls::status_card().child(label(
                    snapshot.catalog.error.clone(),
                    LabelVariant::Error,
                    true,
                )));
            }
            if !snapshot.catalog.capability_reason.is_empty() {
                panel = panel.child(
                    label(
                        format!(
                            "Capabilities: {} — {}",
                            snapshot.catalog.capability_status, snapshot.catalog.capability_reason
                        ),
                        LabelVariant::Note,
                        true,
                    )
                    .w_full(),
                );
            }
            let keys: Vec<String> = snapshot
                .catalog
                .source_rows
                .iter()
                .map(|row| row.key.clone())
                .collect();
            retain_rows(top, &keys);
            let rows: Vec<RowModel> = snapshot
                .catalog
                .source_rows
                .iter()
                .map(|row| RowModel {
                    key: row.key.clone(),
                    caption: row.label.clone(),
                    detail: None,
                    reason: row.reason.clone(),
                    show_reason: false,
                    // The column's enabled cascade gates every row.
                    eligible: snapshot.can_edit_selection && row.eligible,
                    selected: row.key == snapshot.catalog.selected_source_key,
                })
                .collect();
            if rows.is_empty() {
                panel = panel.child(controls::status_note(if snapshot.catalog.busy {
                    "Discovering sources…"
                } else {
                    "No source reported by the catalog yet."
                }));
            } else {
                let painted = paint_rows(top, host, rows, kind, popup, snapshot, cx);
                panel = panel.child(list_surface(top, painted));
            }
        }
        SelectorKind::Output => {
            panel = panel.child(title().w_full());
            let keys: Vec<String> = snapshot
                .output
                .rows
                .iter()
                .map(|row| row.key.clone())
                .collect();
            retain_rows(top, &keys);
            let rows: Vec<RowModel> = snapshot
                .output
                .rows
                .iter()
                .map(|row| RowModel {
                    key: row.key.clone(),
                    caption: row.label.clone(),
                    detail: None,
                    reason: row.reason.clone(),
                    show_reason: false,
                    eligible: row.eligible,
                    selected: row.key == snapshot.output.selected_key,
                })
                .collect();
            if rows.is_empty() {
                if snapshot.output.status.is_empty() {
                    panel = panel.child(controls::status_note("No audio output is listed yet."));
                }
            } else {
                let painted = paint_rows(top, host, rows, kind, popup, snapshot, cx);
                panel = panel.child(list_surface(top, painted));
            }
            if snapshot.output.selected_key.is_empty() && !snapshot.output.selected_label.is_empty()
            {
                panel = panel.child(
                    label(
                        format!(
                            "Selected output \"{}\" not found: no automatic substitution.",
                            snapshot.output.selected_label
                        ),
                        LabelVariant::Error,
                        true,
                    )
                    .w_full(),
                );
            }
            if !snapshot.output.status.is_empty() {
                panel = panel.child(output_status_label(snapshot));
            }
        }
        SelectorKind::Size | SelectorKind::Rate => {
            let size_mode = kind == SelectorKind::Size;
            panel = panel.child(title().w_full());
            if !snapshot.catalog.error.is_empty() {
                panel = panel.child(controls::status_card().child(label(
                    snapshot.catalog.error.clone(),
                    LabelVariant::Error,
                    true,
                )));
            }
            let editable = snapshot.can_edit_selection && snapshot.selection.is_some();
            let rows: Vec<RowModel> = if size_mode {
                snapshot
                    .catalog
                    .size_rows
                    .iter()
                    .map(|row| {
                        let selected = snapshot
                            .selection
                            .as_ref()
                            .and_then(|selection| selection.size.as_ref())
                            .is_some_and(|size| {
                                size.width == row.width && size.height == row.height
                            });
                        RowModel {
                            key: row.key.clone(),
                            caption: row.label.clone(),
                            detail: row_detail(
                                &row.label,
                                &format!("{} × {}", row.width, row.height),
                            ),
                            reason: row.reason.clone(),
                            show_reason: true,
                            eligible: editable && row.eligible,
                            selected,
                        }
                    })
                    .collect()
            } else {
                snapshot
                    .catalog
                    .rate_rows
                    .iter()
                    .map(|row| {
                        let selected = snapshot
                            .selection
                            .as_ref()
                            .and_then(|selection| selection.rate.as_ref())
                            .is_some_and(|rate| rate.text == row.exact);
                        RowModel {
                            key: row.key.clone(),
                            caption: rate_fps(&row.exact),
                            detail: row_detail(&row.label, &row.exact),
                            reason: row.reason.clone(),
                            show_reason: true,
                            eligible: editable && row.eligible,
                            selected,
                        }
                    })
                    .collect()
            };
            let keys: Vec<String> = rows.iter().map(|row| row.key.clone()).collect();
            retain_rows(top, &keys);
            // The producer already filters by the policy and runtime support;
            // a manual format keeps only that format's real ranges, and the
            // empty note sees the filtered list.
            let range_texts: Vec<String> = if size_mode {
                filtered_ranges(&snapshot.catalog.size_ranges, snapshot)
                    .iter()
                    .map(|range| size_range_text(snapshot, range))
                    .collect()
            } else {
                filtered_intervals(&snapshot.catalog.interval_ranges, snapshot)
                    .iter()
                    .map(|range| interval_range_text(snapshot, range))
                    .collect()
            };
            if rows.is_empty() {
                if range_texts.is_empty() {
                    panel = panel.child(controls::status_note(if snapshot.catalog.busy {
                        "Reading formats…"
                    } else if snapshot.catalog.capability_reason.is_empty() {
                        "No mode reported for the selected node."
                    } else {
                        snapshot.catalog.capability_reason.as_str()
                    }));
                }
            } else {
                let painted = paint_rows(top, host, rows, kind, popup, snapshot, cx);
                panel = panel.child(list_surface(top, painted));
            }
            if !range_texts.is_empty() {
                panel = panel.child(
                    controls::status_card()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(brume::GAP_SMALL))
                        .children(
                            range_texts
                                .into_iter()
                                .map(|text| label(text, LabelVariant::Secondary, true).w_full()),
                        ),
                );
                panel = panel.child(ModeEditor::paint(
                    &mut top.editor,
                    popup,
                    snapshot,
                    size_mode,
                    window,
                    cx,
                ));
            } else {
                top.editor = None;
            }
            panel = panel.child(label(
                if size_mode {
                    "A value outside the descriptor is refused by the engine's exact validation, never rounded."
                } else {
                    "Discrete rows are exact framerates; the native range is a period in seconds, never converted to frames/s. A framerate outside the descriptor is refused, never rounded."
                },
                LabelVariant::Note,
                true,
            ));
        }
    }
    panel
}

struct RowModel {
    key: String,
    caption: String,
    detail: Option<String>,
    reason: String,
    show_reason: bool,
    eligible: bool,
    selected: bool,
}

fn paint_rows(
    top: &mut TopChrome,
    host: &Rc<RefCell<HostState>>,
    rows: Vec<RowModel>,
    kind: SelectorKind,
    popup: Popup,
    snapshot: &Snapshot,
    cx: &mut Context<CompanionView>,
) -> Vec<AnyElement> {
    let weak = cx.weak_entity();
    rows.into_iter()
        .map(|row| {
            // The activation node is frame-bound even when GPUI keeps the same
            // logical focus handle. A repaint must not retarget a pending click.
            let name = if kind == SelectorKind::Output {
                format!("{popup:?}-row-{}-{}", snapshot.output.revision, row.key)
            } else {
                format!(
                    "{popup:?}-row-{}-{}-{}",
                    snapshot.selection_revision, snapshot.catalog.revision, row.key
                )
            };
            let id = format!("{popup:?}:{}:{name}", popup.epoch);
            let activate = row_action(kind, popup, snapshot, &row)
                .map(|action| row_activation(Rc::clone(host), weak.clone(), action));
            choice_row(
                (id, name),
                row.caption.into(),
                row.detail.map(SharedString::from),
                row.reason.into(),
                row.show_reason,
                row.eligible,
                row.selected,
                row_handle(top, &row.key, cx),
                activate,
            )
            .into_any_element()
        })
        .collect()
}

fn row_action(
    kind: SelectorKind,
    popup: Popup,
    snapshot: &Snapshot,
    row: &RowModel,
) -> Option<RowAction> {
    match kind {
        SelectorKind::Source | SelectorKind::Size | SelectorKind::Rate => {
            let selection_revision = snapshot.selection_revision.clone();
            let catalog_revision = snapshot.catalog.revision.clone();
            (decimal_token(&selection_revision).is_some()
                && decimal_token(&catalog_revision).is_some())
            .then_some(RowAction {
                kind,
                popup,
                selection_revision,
                catalog_revision,
                row: row.key.clone(),
                output_revision: None,
            })
        }
        SelectorKind::Output => {
            decimal_token(&snapshot.output.revision).map(|output_revision| RowAction {
                kind,
                popup,
                selection_revision: String::new(),
                catalog_revision: String::new(),
                row: row.key.clone(),
                output_revision: Some(output_revision),
            })
        }
    }
}

fn list_surface(top: &TopChrome, rows: Vec<AnyElement>) -> Stateful<Div> {
    div()
        .id("top-selector-list")
        .w_full()
        .max_h(px(brume::POPUP_MAX_LIST_HEIGHT))
        .flex()
        .flex_col()
        .gap(px(brume::GAP_SMALL))
        .overflow_y_scroll()
        .track_scroll(&top.list_scroll)
        .children(rows)
}

/// A row detail only repeats the numeric value when it differs from the
/// caption: identical numbers are never shown twice.
fn row_detail(label: &str, extra: &str) -> Option<String> {
    (extra != label).then(|| extra.to_owned())
}

fn filtered_ranges<'a>(
    ranges: &'a [crate::ui::projection::SizeRange],
    snapshot: &'a Snapshot,
) -> Vec<&'a crate::ui::projection::SizeRange> {
    let manual_key = snapshot
        .selection
        .as_ref()
        .filter(|selection| selection.format_policy == "manual")
        .map(|selection| selection.manual_format_key.as_str());
    match manual_key {
        Some(key) => ranges
            .iter()
            .filter(|range| range.format_key == key)
            .collect(),
        None => ranges.iter().collect(),
    }
}

fn filtered_intervals<'a>(
    ranges: &'a [crate::ui::projection::IntervalRange],
    snapshot: &'a Snapshot,
) -> Vec<&'a crate::ui::projection::IntervalRange> {
    let manual_key = snapshot
        .selection
        .as_ref()
        .filter(|selection| selection.format_policy == "manual")
        .map(|selection| selection.manual_format_key.as_str());
    match manual_key {
        Some(key) => ranges
            .iter()
            .filter(|range| range.format_key == key)
            .collect(),
        None => ranges.iter().collect(),
    }
}

fn format_label(snapshot: &Snapshot, format_key: &str) -> String {
    snapshot
        .catalog
        .format_rows
        .iter()
        .find(|row| row.key == format_key)
        .map(|row| row.label.clone())
        .unwrap_or_else(|| format_key.to_owned())
}

fn size_range_text(snapshot: &Snapshot, range: &crate::ui::projection::SizeRange) -> String {
    let kind = if range.kind == "continuous" {
        "Continuous range: "
    } else {
        "Range: "
    };
    let step = range
        .step_width
        .map(|width| format!("   step {} × {}", width, range.step_height.unwrap_or(0)))
        .unwrap_or_default();
    format!(
        "{} · {}{} — {}{}",
        format_label(snapshot, &range.format_key),
        kind,
        size_text(&range.min),
        size_text(&range.max),
        step
    )
}

fn interval_range_text(
    snapshot: &Snapshot,
    range: &crate::ui::projection::IntervalRange,
) -> String {
    let kind = if range.kind == "continuous" {
        "Native continuous interval (period): "
    } else {
        "Native interval (period): "
    };
    let step = range
        .step
        .map(|step| format!("   step {}", rational_text(&step)))
        .unwrap_or_default();
    format!(
        "{} · {}{} — {}{}",
        format_label(snapshot, &range.format_key),
        kind,
        rational_text(&range.min),
        rational_text(&range.max),
        step
    )
}

fn size_text(size: &crate::ui::projection::Size) -> String {
    format!("{} × {}", size.width, size.height)
}

fn rational_text(rational: &crate::ui::projection::Rational) -> String {
    format!("{}/{}", rational.numerator, rational.denominator)
}

fn output_status_label(snapshot: &Snapshot) -> Div {
    let mut lines = vec![snapshot.output.status.clone()];
    if !snapshot.output.effective_label.is_empty() {
        lines.push(format!(
            "Active output: {}",
            snapshot.output.effective_label
        ));
    }
    let mut block = controls::status_card().w_full().flex().flex_col();
    for line in lines {
        block = block.child(label(line, LabelVariant::Note, true).w_full());
    }
    block
}

#[allow(clippy::too_many_arguments)]
fn choice_row(
    (id, name): (String, String),
    caption: SharedString,
    detail: Option<SharedString>,
    reason: SharedString,
    show_reason: bool,
    enabled: bool,
    selected: bool,
    focus: FocusHandle,
    activate: Option<Activate>,
) -> Stateful<Div> {
    let caption_color = if enabled {
        brume::FOREGROUND
    } else {
        brume::DISABLED_TEXT
    };
    let detail_color = if enabled {
        brume::SECONDARY
    } else {
        brume::DISABLED_TEXT
    };
    let indicator_color = if !enabled {
        brume::DISABLED_TEXT
    } else if selected {
        brume::ACCENT
    } else {
        brume::UNSELECTED_CHOICE_RING
    };
    let mut accessible = caption.to_string();
    if let Some(detail) = &detail
        && !detail.is_empty()
    {
        accessible.push_str(", ");
        accessible.push_str(detail);
    }
    if !reason.is_empty() {
        accessible.push_str(", ");
        accessible.push_str(&reason);
    }
    let mut lines = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .w_full()
                .text_size(px(brume::FONT_SIZE))
                .text_color(caption_color)
                .child(caption),
        );
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        lines = lines.child(
            div()
                .w_full()
                .text_size(px(brume::FONT_SIZE))
                .text_color(detail_color)
                .child(detail),
        );
    }
    if show_reason && !reason.is_empty() {
        lines = lines.child(
            div()
                .w_full()
                .text_size(px(brume::FONT_SIZE_SMALL))
                .text_color(detail_color)
                .child(reason),
        );
    }
    let mut row = div()
        .id(id)
        .accessibility_id(name)
        .w_full()
        .min_h(px(brume::CONTROL_HEIGHT))
        .flex()
        .items_center()
        .gap(px(brume::GAP))
        .py(px(brume::GAP_SMALL))
        .px(px(brume::GAP))
        .rounded(px(brume::RADIUS_CONTROL))
        .border_1()
        .border_color(brume::choice_outline(selected))
        .role(Role::RadioButton)
        .aria_label(accessible)
        .aria_toggled(if selected {
            Toggled::True
        } else {
            Toggled::False
        })
        .tab_stop(enabled)
        .when(enabled, |row| row.track_focus(&focus))
        .child(
            div()
                .w(px(18.))
                .h(px(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(indicator_color)
                .when(selected, |indicator| {
                    indicator.child(div().size(px(8.)).rounded_full().bg(indicator_color))
                }),
        )
        .child(lines);
    if enabled {
        row = row
            .hover(|style| style.bg(brume::CONTROL_HOVER))
            .active(|style| style.bg(brume::CONTROL_PRESSED));
        if selected {
            row = row.bg(brume::CONTROL);
        }
        if let Some(activate) = activate {
            row = with_activation(row, activate);
        }
    }
    row.focus_visible(|style| style.border_1().border_color(brume::ACCENT))
}

#[allow(clippy::too_many_arguments)]
fn icon_button(
    id: &'static str,
    icon: &'static str,
    label_text: &'static str,
    enabled: bool,
    focus: &FocusHandle,
    regions: &HitRegions,
    activate: Option<Activate>,
) -> Stateful<Div> {
    let tint = if enabled {
        brume::SECONDARY
    } else {
        brume::DISABLED_TEXT
    };
    let mut element = div()
        .id(id)
        .w(px(brume::HIT_TARGET))
        .h(px(brume::HIT_TARGET))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(brume::RADIUS_CONTROL))
        .role(Role::Button)
        .aria_label(label_text)
        .aria_description(label_text)
        .text_size(px(brume::FONT_SIZE))
        .text_color(tint)
        .tab_stop(enabled)
        .when(enabled, |button| button.track_focus(focus))
        .child(glyph(brume::icon(icon), brume::RIBBON_ICON_SIZE, tint));
    if enabled {
        element = element
            .hover(|style| style.bg(brume::CONTROL_HOVER))
            .active(|style| style.bg(brume::CONTROL_PRESSED));
        element = element.child(hit_layer(regions, 0., RibbonSegment::Inner));
        if let Some(activate) = activate {
            element = with_activation(element, activate);
        }
    }
    element.focus_visible(|style| style.border_2().border_color(brume::ACCENT))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LabelVariant {
    Secondary,
    Note,
    Error,
    Title,
}

/// Plain-text Brume label. GPUI text is never interpreted as markup, so device
/// names, diagnostics and catalog text paint directly.
fn label(text: impl Into<SharedString>, variant: LabelVariant, enabled: bool) -> Div {
    let text: SharedString = text.into();
    let (size, weight, color) = match variant {
        LabelVariant::Title => (
            brume::FONT_SIZE_TITLE,
            brume::FONT_WEIGHT_STRONG,
            brume::FOREGROUND,
        ),
        LabelVariant::Secondary => (
            brume::FONT_SIZE,
            brume::FONT_WEIGHT_NORMAL,
            brume::SECONDARY,
        ),
        LabelVariant::Note => (
            brume::FONT_SIZE_SMALL,
            brume::FONT_WEIGHT_NORMAL,
            brume::SECONDARY,
        ),
        LabelVariant::Error => (brume::FONT_SIZE, brume::FONT_WEIGHT_NORMAL, brume::ERROR),
    };
    div()
        .text_size(px(size))
        .font_weight(weight)
        .text_color(if enabled { color } else { brume::DISABLED_TEXT })
        .child(text)
}

/// One bundled SVG glyph painted at its stable asset path, matching the shared
/// control primitive (the pinned GPUI `Svg` element hashes and copies bytes on
/// every construction, so `Window::paint_svg` is used instead).
fn glyph(icon: Option<brume::Icon>, size: f32, tint: gpui::Rgba) -> impl IntoElement {
    div()
        .w(px(size))
        .h(px(size))
        .flex()
        .items_center()
        .justify_center()
        .children(icon.map(|icon| svg_glyph(icon, size, tint)))
}

fn svg_glyph(icon: brume::Icon, size: f32, tint: gpui::Rgba) -> impl IntoElement {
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

/// Wire pointer/keyboard click and the AT-SPI `Click` action to one dispatch,
/// matching the shared control primitive.
fn with_activation(element: Stateful<Div>, activate: Activate) -> Stateful<Div> {
    let pointer = activate.clone();
    let accessibility = activate;
    element
        .cursor_pointer()
        .on_click(move |event: &ClickEvent, window, cx| {
            let source = match event {
                ClickEvent::Keyboard(_) => Activation::Keyboard,
                ClickEvent::Mouse(_) | ClickEvent::Touch(_) => Activation::Pointer,
            };
            pointer(source, window, cx);
        })
        .on_a11y_action(
            gpui::AccessibleAction::Click,
            move |_: Option<&gpui::accesskit::ActionData>, window, cx| {
                accessibility(Activation::Accessibility, window, cx);
            },
        )
}

#[derive(Clone, Copy)]
enum RibbonSegment {
    Left,
    Inner,
    Right,
}

impl RibbonSegment {
    fn at(index: usize) -> Self {
        match index {
            0 => Self::Left,
            index if index == RIBBON_CELLS - 1 => Self::Right,
            _ => Self::Inner,
        }
    }

    // GPUI's overflow clip is rectangular. Paint only the two outward
    // corners of each end cell on the curve just inside the common border.
    fn style(self, cell: Stateful<Div>) -> Stateful<Div> {
        let radius = px(RIBBON_INNER_RADIUS);
        match self {
            Self::Left => cell.rounded_l(radius),
            Self::Inner => cell,
            Self::Right => cell.rounded_r(radius),
        }
    }

    fn record_hits(self, bounds: Bounds<Pixels>, regions: &HitRegions) {
        if matches!(self, Self::Inner) {
            regions.record(bounds);
            return;
        }

        // X Shape consumes rectangles, as do GPUI's hitboxes. Approximate
        // the rounded end in the native hit region with 1px-high logical
        // bands inset at their narrowest point. Near the antialias fringe,
        // rounding to device pixels may differ from the painted curve.
        let radius = px(RIBBON_INNER_RADIUS).min(bounds.size.width.min(bounds.size.height) / 2.);
        regions.record(Bounds::new(
            point(bounds.left(), bounds.top() + radius),
            size(bounds.size.width, bounds.size.height - 2. * radius),
        ));
        let radius = f32::from(radius);
        for band in 0..radius.ceil() as u32 {
            let from_end = band as f32;
            let height = px((radius - from_end).min(1.));
            let dy = radius - from_end;
            let inset = px(radius - (radius * radius - dy * dy).sqrt());
            let left = match self {
                Self::Left => bounds.left() + inset,
                _ => bounds.left(),
            };
            for top in [
                bounds.top() + px(from_end),
                bounds.bottom() - px(from_end) - height,
            ] {
                regions.record(Bounds::new(
                    point(left, top),
                    size(bounds.size.width - inset, height),
                ));
            }
        }
    }
}

/// The discreet vertical seam of segment `index` inside its cell bounds:
/// on the joint with the previous segment, 1 px wide, and slightly inset
/// from the top and bottom edges. The first segment (and any index past
/// the ribbon) has none, so no trait touches the ribbon's extremities.
/// Pure geometry: the rectangle is only ever painted, never hit-tested.
fn ribbon_separator_bounds(index: usize, cell: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    if index == 0 || index >= RIBBON_CELLS {
        return None;
    }
    let inset = px(RIBBON_SEPARATOR_INSET);
    Some(Bounds::new(
        point(cell.left(), cell.top() + inset),
        size(
            px(brume::DIVIDER_WIDTH),
            (cell.size.height - 2. * inset).max(px(0.)),
        ),
    ))
}

/// Paint-only segment separator: a canvas covering the cell's border box
/// (like `hit_layer`, so its bounds are the cell's) that fills only the
/// seam rectangle in a softer tint than the ribbon border. As a plain canvas child
/// of the cell it takes no space in the row, intercepts no click, hover
/// or focus, and leaves the cell's full-height hover and outer rounded
/// corners untouched.
fn ribbon_separator(index: usize) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            if let Some(seam) = ribbon_separator_bounds(index, bounds) {
                window.paint_quad(fill(seam, brume::RIBBON_SEPARATOR));
            }
        },
    )
    .absolute()
    .inset(px(-RIBBON_FOCUS_BORDER))
}

/// A transparent, full-bleed prepaint listener recording the rendered
/// rectangle, so the companion's X input region names the pixels GPUI actually
/// committed. Rows never record: while a popup is open the input region is the
/// whole panel rectangle.
fn hit_layer(regions: &HitRegions, inset: f32, segment: RibbonSegment) -> impl IntoElement {
    let regions = regions.clone();
    canvas(
        move |bounds, _, _| segment.record_hits(bounds, &regions),
        |_, _, _, _| {},
    )
    .absolute()
    .inset(px(inset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpui_host_top_chrome_rate_fps_stays_whole_for_integral_rates() {
        assert_eq!(rate_fps("60"), "60 FPS");
        assert_eq!(rate_fps("60000/1000"), "60 FPS");
    }

    #[test]
    fn gpui_host_top_chrome_rate_fps_approximates_genuine_fractions() {
        assert_eq!(rate_fps("60000/1001"), "59.94 FPS");
        assert_eq!(rate_fps("30000/1001"), "29.97 FPS");
        assert_eq!(rate_fps("10/4"), "2.5 FPS");
    }

    #[test]
    fn gpui_host_top_chrome_rate_fps_returns_non_rational_text_verbatim() {
        assert_eq!(rate_fps(""), "");
        assert_eq!(rate_fps("60/0"), "60/0");
        assert_eq!(rate_fps("60/"), "60/");
        assert_eq!(rate_fps("abc"), "abc");
        assert_eq!(rate_fps("1/2/3"), "1/2/3");
        assert_eq!(rate_fps("11529215046068469777/1"), "11529215046068469777/1");
    }

    #[test]
    fn gpui_host_top_chrome_decimal_tokens_reject_malformed_values() {
        assert_eq!(decimal_token("0"), Some(0));
        assert_eq!(decimal_token("42"), Some(42));
        assert_eq!(decimal_token(""), None);
        assert_eq!(decimal_token("0042"), None);
        assert_eq!(decimal_token("-1"), None);
        assert_eq!(decimal_token("abc"), None);
    }

    #[test]
    fn gpui_host_mode_editors_require_positive_u32_components() {
        for integer in ["1", "00060", "4294967295"] {
            assert!(positive_u32(integer), "{integer}");
            assert!(valid_exact_rate(integer), "{integer}");
        }
        for invalid in ["", "0", "+1", "-1", " 1", "1 ", "4294967296", "６０"] {
            assert!(!positive_u32(invalid), "{invalid:?}");
            assert!(!valid_exact_rate(invalid), "{invalid:?}");
        }
        assert!(valid_exact_rate("60000/1001"));
        assert!(valid_exact_rate("4294967295/4294967295"));
        for invalid in [
            "60/0",
            "0/60",
            "60/",
            "/60",
            "60/1/1",
            "59.94",
            "60/4294967296",
        ] {
            assert!(!valid_exact_rate(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn gpui_host_monoligne_fits_and_centers_a_natural_width_ribbon() {
        let layout = RibbonLayout::new(960., [86., 29., 80., 63., 16., 0.]);
        let margin = px(brume::WINDOW_MARGIN);
        let popup = layout.picker(gpui::size(px(960.), px(600.)));
        assert_eq!(layout.left + layout.width * 0.5, 480.);
        assert!(layout.left > 200.);
        assert_eq!(popup.origin.x, px(layout.left));
        assert_eq!(popup.origin.y, margin + px(38. + brume::GAP));
        assert_eq!(popup.origin.y + popup.size.height, px(600.) - margin);
    }

    #[test]
    fn gpui_host_monoligne_keeps_the_complete_source_when_the_output_can_shrink() {
        let values = [170., 220., 98., 68., 16., 0.];
        let layout = RibbonLayout::new(640., values);
        let cell = RibbonLayout::cells([0.; RIBBON_CELLS], layout.padding)[0];
        assert!(layout.cell_widths[0] >= values[0] + cell);
        assert!(layout.cell_widths[1] >= RIBBON_OUTPUT_PREVIEW + cell);
        assert_eq!(layout.truncated, [false, true]);
        assert_eq!(RibbonLayout::new(960., values).truncated, [false, false]);
        assert_eq!(RibbonLayout::new(480., values).truncated, [true, true]);
    }

    #[test]
    fn gpui_host_monoligne_at_480_shortens_only_device_values_and_clamps_the_popup() {
        let fixed_values = [98., 68., 16.];
        let layout = RibbonLayout::new(
            480.,
            [
                450.,
                300.,
                fixed_values[0],
                fixed_values[1],
                fixed_values[2],
                0.,
            ],
        );
        let cell_extra = RIBBON_ICON + brume::GAP_SMALL + 2. * layout.padding;
        assert_eq!(layout.left, brume::WINDOW_MARGIN);
        for (i, natural) in fixed_values.into_iter().enumerate() {
            assert_eq!(layout.cell_widths[i + 2] - cell_extra, natural);
        }
        let mut visible_device_widths = layout.cell_widths[..2]
            .iter()
            .map(|width| width - cell_extra);
        assert!(visible_device_widths.all(|width| (24. ..100.).contains(&width)));
        assert_eq!(layout.cell_widths[5], RIBBON_ICON + 2. * layout.padding);
        assert!(layout.cell_left(5) + layout.cell_widths[5] < 480. - brume::WINDOW_MARGIN);

        let short_output = RibbonLayout::new(480., [450., 29., 98., 68., 16., 0.]);
        assert_eq!(short_output.cell_widths[1] - cell_extra, 29.);
        let short = RibbonLayout::new(320., [3., 3., 3., 3., 3., 0.]);
        let wide_panel = short.picker(gpui::size(px(320.), px(540.)));
        assert!(wide_panel.origin.x < px(short.left));
        assert_eq!(wide_panel.origin.x + wide_panel.size.width, px(312.));
    }

    #[test]
    fn gpui_host_ribbon_segments_are_joint_inside_the_outer_radius() {
        // The validated matched ribbon: a centred natural-width capsule whose
        // only rounding is the outer 12 px contour; segments touch each other
        // (no inter-cell gap, no container padding) behind the 1 px border.
        assert_eq!(brume::RADIUS_RIBBON, 12.);
        let layout = RibbonLayout::new(960., [86., 29., 80., 63., 16., 0.]);
        assert_eq!(layout.cell_left(0), layout.left + brume::DIVIDER_WIDTH);
        for index in 0..RIBBON_CELLS - 1 {
            assert_eq!(
                layout.cell_left(index + 1),
                layout.cell_left(index) + layout.cell_widths[index],
                "segments {index} and {} must be joint",
                index + 1
            );
        }
        assert_eq!(
            layout.cell_left(RIBBON_CELLS - 1) + layout.cell_widths[RIBBON_CELLS - 1],
            layout.left + layout.width - brume::DIVIDER_WIDTH
        );
        assert_eq!(
            layout.width,
            2. * brume::DIVIDER_WIDTH + layout.cell_widths.iter().sum::<f32>()
        );
    }

    #[test]
    fn gpui_host_ribbon_separators_sit_on_inner_seams_only() {
        // One discreet 1 px trait per inner seam, painted on the joint
        // between segments, slightly inset top and bottom, and never on
        // the ribbon extremities — at natural and narrow widths alike.
        // The trait is paint-only geometry: it adds no width, gap or cell
        // of its own (the joint-layout assertions above stay in force).
        assert_eq!(brume::DIVIDER_WIDTH, 1.);
        const { assert!(RIBBON_SEPARATOR_INSET > 0.) }
        let cell_top = brume::WINDOW_MARGIN + brume::DIVIDER_WIDTH;
        for viewport_width in [960., 480., 320.] {
            let layout = RibbonLayout::new(viewport_width, [86., 29., 80., 63., 16., 0.]);
            let cell = |index: usize| {
                Bounds::new(
                    point(px(layout.cell_left(index)), px(cell_top)),
                    size(px(layout.cell_widths[index]), px(brume::CONTROL_HEIGHT)),
                )
            };
            assert_eq!(
                ribbon_separator_bounds(0, cell(0)),
                None,
                "no trait on the left extremity at {viewport_width}px"
            );
            assert_eq!(ribbon_separator_bounds(RIBBON_CELLS, cell(0)), None);
            for index in 1..RIBBON_CELLS {
                let seam = ribbon_separator_bounds(index, cell(index))
                    .expect("every inner segment carries its seam");
                assert_eq!(
                    seam.origin.x,
                    px(layout.cell_left(index)),
                    "seam {index} lies exactly on the joint at {viewport_width}px"
                );
                assert_eq!(
                    seam.origin.x,
                    px(layout.cell_left(index - 1) + layout.cell_widths[index - 1])
                );
                assert_eq!(seam.size.width, px(brume::DIVIDER_WIDTH));
                assert_eq!(seam.top(), px(cell_top + RIBBON_SEPARATOR_INSET));
                assert_eq!(
                    seam.bottom(),
                    px(cell_top + brume::CONTROL_HEIGHT - RIBBON_SEPARATOR_INSET)
                );
                assert!(
                    seam.origin.x > px(layout.left + brume::DIVIDER_WIDTH)
                        && seam.origin.x + seam.size.width
                            < px(layout.left + layout.width - brume::DIVIDER_WIDTH),
                    "seam {index} stays inside the outer contour at {viewport_width}px"
                );
            }
        }
    }

    #[test]
    fn gpui_host_ribbon_feedback_rounds_only_outward_inner_corners() {
        let r = Some(px(RIBBON_INNER_RADIUS).into());
        for index in 0..RIBBON_CELLS {
            let mut cell = RibbonSegment::at(index).style(div().id("test-ribbon-cell"));
            let corners = &cell.style().corner_radii;
            let expected = match index {
                0 => [r, None, None, r],
                i if i == RIBBON_CELLS - 1 => [None, r, r, None],
                _ => [None; 4],
            };
            assert_eq!(
                [
                    corners.top_left,
                    corners.top_right,
                    corners.bottom_right,
                    corners.bottom_left
                ],
                expected,
            );
        }
    }

    #[test]
    fn gpui_host_ribbon_input_keeps_empty_corners_and_joint_seams() {
        let bounds = Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(30.), px(36.)));
        for (index, outside, seam) in [(0, 0.5, 29.5), (RIBBON_CELLS - 1, 29.5, 0.5)] {
            let regions = HitRegions::new();
            RibbonSegment::at(index).record_hits(bounds, &regions);
            let hits = regions.rects();
            let hit = |x, y| {
                hits.iter()
                    .any(|rect| rect.contains(&gpui::point(px(x), px(y))))
            };
            assert!(!hit(outside, 0.5) && !hit(outside, 35.5));
            assert!(hit(outside, 18.));
            assert!(hit(seam, 0.5) && hit(seam, 35.5));
        }
        let regions = HitRegions::new();
        RibbonSegment::at(1).record_hits(bounds, &regions);
        assert_eq!(regions.rects(), vec![bounds]);
    }

    #[test]
    fn gpui_host_top_chrome_window_button_advertises_the_next_action() {
        assert_eq!(
            RibbonControl::Window.presentation(false),
            ("ribbon-fullscreen", "maximize", "Enter full screen")
        );
        assert_eq!(
            RibbonControl::Window.presentation(true),
            ("ribbon-fullscreen", "minimize", "Exit full screen")
        );
    }

    #[test]
    fn gpui_host_top_chrome_frame_generation_icon_tracks_checked_and_disabled() {
        assert_eq!(frame_generation_icon(true, true), ("bolt", false));
        assert_eq!(frame_generation_icon(false, true), ("bolt-off", false));
        assert_eq!(frame_generation_icon(false, false), ("bolt-off", true));
        // Disabled wins over checked, e.g. while reopening after a toggle.
        assert_eq!(frame_generation_icon(true, false), ("bolt-off", true));
    }

    #[test]
    fn gpui_host_top_chrome_selector_keys_map_to_the_popup_invokers() {
        assert_eq!(SelectorKind::Source.invoker(), "source");
        assert_eq!(SelectorKind::Output.invoker(), "output");
        assert_eq!(SelectorKind::Size.invoker(), "size");
        assert_eq!(SelectorKind::Rate.invoker(), "rate");
        assert_eq!(
            SelectorKind::from_invoker("gate-options"),
            None,
            "the qualification gate popup stays out of the selector surface"
        );
    }
}
