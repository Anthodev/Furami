//! Capture settings navigation inside the companion's single popup surface.

use std::{cell::RefCell, rc::Rc, time::Instant};

use gpui::{
    AnyElement, App, Context, Div, FocusHandle, Pixels, Role, ScrollHandle, SharedString, Stateful,
    Window, div, point, prelude::*, px, relative,
};

use crate::ui::projection::{Selection, Snapshot};

#[path = "choice_overlay.rs"]
pub(super) mod choice_overlay;
use choice_overlay::ChoiceOverlay;

use super::{
    HostState, brume,
    chrome::Popup,
    companion_view::CompanionView,
    controls::{self, Activate, Activation, HitRegions, LabelVariant},
    device_settings::{self, DeviceSettings, Page as DevicePage},
    frame_generation::{self, FrameGenerationPage},
    playback_menu::{self, MenuInputs, PlaybackMenu},
    preferences_page::{self, PreferencesPage},
    top_chrome::FocusTarget,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Root,
    Index,
    Capture,
    FrameGeneration,
    Audio,
    Preferences,
}

impl Section {
    pub(super) const fn invoker(self) -> &'static str {
        match self {
            Self::Root => "menu",
            Self::Index => "menu-settings",
            Self::Capture => "menu-capture",
            Self::FrameGeneration => "menu-framegen",
            Self::Audio => "menu-audio",
            Self::Preferences => "menu-preferences",
        }
    }

    pub(super) fn from_popup(popup: Popup) -> Option<Self> {
        Some(match popup.invoker {
            "menu" => Self::Root,
            "menu-settings" => Self::Index,
            "menu-capture" => Self::Capture,
            "menu-framegen" => Self::FrameGeneration,
            "menu-audio" => Self::Audio,
            "menu-preferences" => Self::Preferences,
            _ => return None,
        })
    }

    pub(super) const fn back(self) -> Self {
        match self {
            Self::Root | Self::Index => Self::Root,
            _ => Self::Index,
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Root => "Furami",
            Self::Index => "Settings",
            Self::Capture => "Capture — format",
            Self::FrameGeneration => "Frame generation",
            Self::Audio => "Audio",
            Self::Preferences => "Preferences",
        }
    }
}

pub(super) type Navigate = Rc<dyn Fn(Section, Activation, &mut Window, &mut App)>;

pub(super) struct SettingsMenu {
    popup: Option<Popup>,
    back: FocusHandle,
    entries: [FocusHandle; 4],
    index_scroll: ScrollHandle,
    playback: PlaybackMenu,
    devices: DeviceSettings,
    frame_generation: FrameGenerationPage,
    preferences: PreferencesPage,
}

impl SettingsMenu {
    pub(super) fn new(cx: &mut Context<CompanionView>) -> Self {
        Self {
            popup: None,
            back: cx.focus_handle(),
            entries: std::array::from_fn(|_| cx.focus_handle()),
            index_scroll: ScrollHandle::new(),
            playback: PlaybackMenu::new(cx),
            devices: DeviceSettings::new(cx),
            frame_generation: FrameGenerationPage::new(cx),
            preferences: PreferencesPage::new(cx),
        }
    }

    pub(super) fn focus_targets(
        &self,
        section: Section,
        state: &HostState,
        cx: &App,
    ) -> Vec<FocusTarget> {
        if section == Section::Root {
            return self.playback.focus_targets(state);
        }
        let back = match section {
            Section::Index => FocusTarget::scroll_item(&self.back, &self.index_scroll, 0),
            Section::Capture | Section::Audio => FocusTarget::scroll_item(
                &self.back,
                self.devices.page_scroll(device_page(section)),
                0,
            ),
            Section::FrameGeneration => self.frame_generation.back_target(&self.back),
            Section::Preferences => {
                FocusTarget::scroll_item(&self.back, self.preferences.scroll(), 0)
            }
            Section::Root => unreachable!(),
        };
        let mut targets = vec![back];
        match section {
            Section::Index => {
                targets.extend(self.entries.iter().enumerate().map(|(index, handle)| {
                    // Header and caption are the first two children.
                    FocusTarget::scroll_item(handle, &self.index_scroll, index + 2)
                }))
            }
            Section::Capture | Section::Audio => targets.extend(device_settings::focus_targets(
                &self.devices,
                state,
                device_page(section),
                cx,
            )),
            Section::FrameGeneration => {
                targets.extend(frame_generation::focus_targets(
                    &self.frame_generation,
                    state,
                    cx,
                ));
            }
            Section::Preferences => targets.extend(self.preferences.focus_targets(state)),
            Section::Root => unreachable!(),
        }
        targets
    }

    pub(super) fn reconcile(&mut self, popup: Option<Popup>) {
        if self.popup != popup {
            self.popup = popup;
            self.index_scroll.set_offset(point(px(0.), px(0.)));
            self.devices.close_open_choice();
            self.frame_generation.close_choice();
            self.preferences.reset_disclosure();
        }
    }

    pub(super) fn close_choice(&self, window: &mut Window, cx: &mut App) -> bool {
        let target = self
            .frame_generation
            .take_choice_focus()
            .or_else(|| self.devices.take_choice_focus());
        if let Some(target) = target {
            if target.handle.is_rendered(window) {
                super::top_chrome::apply_reveal(&target);
                target.handle.focus(window, cx);
            }
            true
        } else {
            false
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint(
        &mut self,
        state: &Rc<RefCell<HostState>>,
        (popup, section): (Popup, Section),
        height: Pixels,
        navigate: &Navigate,
        regions: &HitRegions,
        choices: &ChoiceOverlay,
        window: &mut Window,
        cx: &mut Context<CompanionView>,
    ) -> AnyElement {
        if section == Section::Root {
            let on_settings = to_section(navigate, Section::Index);
            return playback_menu::paint(
                &mut self.playback,
                state,
                &MenuInputs {
                    popup,
                    height,
                    on_settings: &on_settings,
                },
                regions,
                window,
                cx,
            )
            .into_any_element();
        }
        let scroll = match section {
            Section::Index => Some(&self.index_scroll),
            Section::Capture | Section::Audio => {
                Some(self.devices.page_scroll(device_page(section)))
            }
            Section::Preferences => Some(self.preferences.scroll()),
            Section::FrameGeneration => None, // Its painter owns the page viewport.
            Section::Root => unreachable!(),
        };
        let viewport = page_viewport(section.invoker(), height)
            .when_some(scroll, |viewport, scroll| viewport.track_scroll(scroll))
            .child(
                self.header(section, regions, navigate)
                    .mb(px(brume::MENU_GROUP_GAP))
                    .flex_shrink_0(),
            );

        if section == Section::FrameGeneration {
            self.devices.close_open_choice();
            return frame_generation::paint(
                &self.frame_generation,
                state,
                popup,
                regions,
                window,
                cx,
                choices,
                // The header, mode and GPU groups remain direct viewport
                // children so keyboard reveal can scroll to each control.
                viewport,
            )
            .into_any_element();
        }
        let snapshot = state.borrow().view.snapshot.clone();
        self.frame_generation.close_choice();
        let body = match section {
            Section::Index => {
                return self
                    .index(viewport, snapshot.as_deref(), regions, navigate)
                    .into_any_element();
            }
            Section::Capture | Section::Audio => device_settings::paint(
                &self.devices,
                state,
                device_page(section),
                popup,
                regions,
                choices,
                cx,
            ),
            Section::Preferences => div().child(preferences_page::paint(
                &self.preferences,
                state,
                popup,
                regions,
                cx,
            )),
            Section::Root | Section::FrameGeneration => unreachable!(),
        };
        viewport.child(body.flex_shrink_0()).into_any_element()
    }

    fn header(&self, section: Section, regions: &HitRegions, navigate: &Navigate) -> Div {
        let destination = section.back();
        let back = controls::button(
            "menuBack",
            "Back",
            brume::icon("arrow-left"),
            true,
            regions,
            Some(to_section(navigate, destination)),
        )
        .aria_label(if destination == Section::Root {
            "Back to menu"
        } else {
            "Back to settings"
        })
        .flex_none()
        .w(px(80.))
        .h(px(brume::CONTROL_HEIGHT))
        .px(px(brume::MENU_ROW_INSET))
        .gap(px(brume::MENU_ITEM_GAP))
        .text_size(px(14.5))
        .rounded(px(brume::RADIUS_SURFACE))
        .border_color(brume::BACK_BORDER)
        .track_focus(&self.back)
        .debug_selector(|| "menuBack".to_owned());
        heading(section.title(), env!("CARGO_PKG_VERSION"), Some(back))
    }

    fn index(
        &self,
        viewport: Stateful<Div>,
        snapshot: Option<&Snapshot>,
        regions: &HitRegions,
        navigate: &Navigate,
    ) -> Stateful<Div> {
        let rows = index_rows(snapshot);
        let mut body = viewport.child(controls::group_label("SETTINGS", true).flex_shrink_0());
        for (position, (row, focus)) in rows.iter().zip(&self.entries).enumerate() {
            let id = row.id;
            let summary: SharedString = row.summary.clone().into();
            body = body.child(
                controls::menu_row(controls::button_frame(
                    row.id,
                    row.accessible,
                    brume::icon(row.icon),
                    true,
                    regions,
                    Some(to_section(navigate, row.section)),
                ))
                .h(gpui::Length::Auto)
                .min_h(px(brume::MENU_NAV_HEIGHT))
                .py(px(brume::GAP_SMALL))
                .min_w(px(0.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .flex_col()
                        .min_w(px(0.))
                        .child(div().truncate().child(row.label))
                        .child(
                            controls::label(row.summary.clone(), LabelVariant::Note)
                                .text_size(px(12.5))
                                .line_height(px(18.)),
                        ),
                )
                .child(controls::navigation_chevron())
                .aria_description(summary)
                .track_focus(focus)
                .debug_selector(move || id.to_owned())
                .flex_shrink_0()
                .when(position > 0, |row| row.mt(px(brume::MENU_ITEM_GAP))),
            );
        }
        body
    }
}

/// One settings-index entry as painted and announced: destination, stable
/// identity, visible label, accessible name, glyph and projected summary.
struct IndexRow {
    section: Section,
    id: &'static str,
    label: &'static str,
    accessible: &'static str,
    icon: &'static str,
    summary: String,
}

/// The index entries in paint (= Tab) order, with the summaries projected
/// from the rendered snapshot. Presentation grouping changed for compact
/// menu A; the order, identities and projected values did not.
fn index_rows(snapshot: Option<&Snapshot>) -> [IndexRow; 4] {
    let selection: Option<&Selection> = snapshot.and_then(|snapshot| snapshot.selection.as_ref());
    let capture = selection
        .map_or("No source", |selection| {
            nonempty(&selection.source_label, "No source")
        })
        .to_owned();
    let audio = selection
        .filter(|selection| selection.audio_enabled)
        .map_or("Disabled", |selection| {
            nonempty(&selection.audio_input_label, "Input to choose")
        })
        .to_owned();
    let preferences = snapshot
        .map_or("—", |snapshot| nonempty(&snapshot.settings.status, "—"))
        .to_owned();
    let frame_generation = snapshot
        .map_or("—", |snapshot| {
            snapshot.frame_generation.requested.label()
        })
        .to_owned();
    [
        IndexRow {
            section: Section::Capture,
            id: "settingsCaptureEntry",
            label: "Capture",
            accessible: "Capture settings",
            icon: "camera",
            summary: capture,
        },
        IndexRow {
            section: Section::FrameGeneration,
            id: "settingsFrameGenerationEntry",
            label: "Frame generation",
            accessible: "Frame generation settings",
            icon: "device-desktop",
            summary: frame_generation,
        },
        IndexRow {
            section: Section::Audio,
            id: "settingsAudioEntry",
            label: "Audio",
            accessible: "Audio settings",
            icon: "headphones",
            summary: audio,
        },
        IndexRow {
            section: Section::Preferences,
            id: "settingsPreferencesEntry",
            label: "Preferences",
            accessible: "Preferences",
            icon: "adjustments",
            summary: preferences,
        },
    ]
}

/// Shared scroll viewport; the companion positions it above Options, always
/// outside the video layout. Percentage padding scales with the panel width.
pub(super) fn page_viewport(id: &'static str, height: Pixels) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .max_h(height)
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .px(relative(brume::MENU_INSET))
        .py(px(brume::MENU_PAGE_PAD_Y))
}

pub(super) fn heading(
    title: &'static str,
    version: &'static str,
    back: Option<Stateful<Div>>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(brume::MENU_ROW_INSET))
        .children(back)
        .child(
            controls::label(title, LabelVariant::Title)
                .text_size(px(19.))
                .line_height(px(28.))
                .font_weight(brume::FONT_WEIGHT_STRONG)
                .id("menuTitle")
                .debug_selector(|| "menuTitle".to_owned())
                .role(Role::Heading)
                .flex_1()
                .min_w(px(0.))
                .truncate(),
        )
        .child(version_label(version))
}

fn version_label(version: &str) -> Stateful<Div> {
    div()
        .id("menuVersion")
        .flex_none()
        .role(Role::Label)
        .aria_label(format!("Version {version}"))
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(brume::TERTIARY)
        .debug_selector(|| "menuVersion".to_owned())
        .child(format!("v{version}"))
}

pub(super) fn leaf_caption(text: &'static str) -> Div {
    div()
        .text_size(px(11.))
        .line_height(px(15.))
        .font_weight(brume::FONT_WEIGHT_STRONG)
        .text_color(brume::TERTIARY)
        .child(text)
}

pub(super) fn leaf_card() -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(brume::MENU_ITEM_GAP))
        .px(px(brume::MENU_ROW_INSET))
        .py(px(brume::MENU_CARD_PAD_Y))
        .border_1()
        .border_color(brume::DIVIDER)
        .rounded(px(brume::RADIUS_SURFACE))
        .bg(brume::CONTROL)
}

fn device_page(section: Section) -> DevicePage {
    match section {
        Section::Capture => DevicePage::Capture,
        Section::Audio => DevicePage::Audio,
        _ => unreachable!(),
    }
}

impl HostState {
    pub(super) fn open_capture_menu(&mut self, section: Section, now: Instant) {
        self.volume.reset();
        self.chrome.open_popup(section.invoker(), now);
        self.redraw = true;
        self.settings_refresh_due = None;
        let opened = self
            .chrome
            .popup()
            .is_some_and(|popup| popup.invoker == section.invoker());
        if !opened {
            return;
        }
        if matches!(section, Section::Capture | Section::Audio) {
            self.settings_refresh_due = Some(now + std::time::Duration::from_secs(2));
            let update = self.runtime.refresh_catalogs();
            self.consume(update);
        } else if section == Section::FrameGeneration {
            // The runtime checks Vulkan and the local install off-thread.
            let update = self.runtime.request_frame_generation_probe();
            self.consume(update);
        }
    }

    pub(super) fn tick_settings_refresh(&mut self, now: Instant) {
        let Some(due) = self.settings_refresh_due else {
            return;
        };
        if !matches!(
            self.chrome.popup().and_then(Section::from_popup),
            Some(Section::Capture | Section::Audio)
        ) {
            self.settings_refresh_due = None;
        } else if now >= due && self.accepts_input() && self.overlay_opacity > 0. {
            self.settings_refresh_due = Some(now + std::time::Duration::from_secs(2));
            let update = self.runtime.refresh_catalogs();
            self.consume(update);
        }
    }
}

pub(super) fn to_section(navigate: &Navigate, section: Section) -> Activate {
    let navigate = Rc::clone(navigate);
    Rc::new(move |source, window, cx| navigate(section, source, window, cx))
}

fn nonempty<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTIONS: [Section; 6] = [
        Section::Root,
        Section::Index,
        Section::Capture,
        Section::FrameGeneration,
        Section::Audio,
        Section::Preferences,
    ];

    #[test]
    fn frame_generation_section_navigates_from_between_capture_and_audio() {
        let section = Section::FrameGeneration;
        assert_eq!(
            Section::from_popup(Popup {
                epoch: 3,
                invoker: section.invoker(),
            }),
            Some(section)
        );
        assert_eq!(section.back(), Section::Index);
        assert_eq!(section.title(), "Frame generation");

        assert_eq!(SECTIONS[2], Section::Capture);
        assert_eq!(SECTIONS[3], Section::FrameGeneration);
        assert_eq!(SECTIONS[4], Section::Audio);
    }

    fn index_snapshot(selection: Option<Selection>) -> Snapshot {
        use crate::ui::projection::{
            Catalog, Diagnostics, Live, Output, Recovery, Renderer, Settings,
        };
        Snapshot {
            schema: 2,
            session_kind: crate::ui::projection::SessionKind::Capture,
            state_token: "state:1".into(),
            generation: "7".into(),
            product_phase: "Active".into(),
            gate_phase: "Ready".into(),
            paused: false,
            opening: false,
            closing: false,
            can_edit_selection: true,
            can_restart: false,
            can_reconnect: false,
            can_toggle_pause: true,
            can_set_gain: true,
            selection_revision: "1".into(),
            selection,
            applied: None,
            last_valid: None,
            live: Live::default(),
            stream_stats: None,
            catalog: Catalog::default(),
            renderer: Renderer::default(),
            output: Output {
                revision: "1".into(),
                ..Default::default()
            },
            recovery: Recovery::default(),
            settings: Settings {
                status: "Saved".into(),
                ..Default::default()
            },
            diagnostics: Diagnostics {
                status: "Healthy",
                path: String::new(),
                message: "",
                has_problem: false,
                dropped_events: "0".into(),
                oversized_records: "0".into(),
                oversized_reports: "0".into(),
                folder_state: "Idle",
            },
            frame_generation: super::super::frame_generation::test_projection(),
            intent_error: None,
        }
    }

    #[test]
    fn index_rows_keep_order_labels_icons_and_projected_summaries() {
        let absent = index_rows(None);
        let sections: Vec<_> = absent.iter().map(|row| row.section).collect();
        assert_eq!(
            sections,
            [
                Section::Capture,
                Section::FrameGeneration,
                Section::Audio,
                Section::Preferences
            ]
        );
        let ids: Vec<_> = absent.iter().map(|row| row.id).collect();
        assert_eq!(
            ids,
            [
                "settingsCaptureEntry",
                "settingsFrameGenerationEntry",
                "settingsAudioEntry",
                "settingsPreferencesEntry"
            ]
        );
        let summaries: Vec<&str> = absent.iter().map(|row| row.summary.as_str()).collect();
        assert_eq!(summaries, ["No source", "—", "Disabled", "—"]);

        let selection = Selection {
            source_key: "source:1".into(),
            source_label: "ShadowCast 3".into(),
            source_available: true,
            size: None,
            rate: None,
            format_policy: "auto",
            manual_format_key: String::new(),
            requested_format_label: String::new(),
            resolved_format_label: String::new(),
            audio_enabled: true,
            audio_input_key: "input:1".into(),
            audio_input_label: "USB Audio".into(),
            renderer: Default::default(),
        };
        let snapshot = index_snapshot(Some(selection));
        let rows = index_rows(Some(&snapshot));
        let summaries: Vec<&str> = rows.iter().map(|row| row.summary.as_str()).collect();
        assert_eq!(summaries, ["ShadowCast 3", "Off", "USB Audio", "Saved"]);
        let icons: Vec<_> = rows.iter().map(|row| row.icon).collect();
        assert_eq!(
            icons,
            ["camera", "device-desktop", "headphones", "adjustments"]
        );
        let labels: Vec<_> = rows.iter().map(|row| row.label).collect();
        assert_eq!(
            labels,
            ["Capture", "Frame generation", "Audio", "Preferences"]
        );
    }

    #[cfg(all(feature = "gpui-tests", debug_assertions))]
    #[gpui::test]
    fn gpui_host_update_preference_switch_dispatches_from_preferences(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::native_host::gpui::RuntimeCoordinator;
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, point, px, size};
        use std::{cell::RefCell, rc::Rc, time::Instant};

        let mut runtime = RuntimeCoordinator::for_companion_view_test();
        let snapshot = runtime.poll().ui_snapshot;
        let mut host = HostState::new(runtime, None, "");
        host.view.snapshot = snapshot;
        host.overlay_opacity = 1.;
        host.started = true;
        let now = Instant::now();
        host.chrome
            .reconcile(true, host.view.snapshot.as_deref(), now);
        host.chrome.open_popup(Section::Preferences.invoker(), now);

        let mailbox = Rc::clone(&host.companion_paint);
        let state = Rc::new(RefCell::new(host));
        let (_, cx) = cx.add_window_view(|window, cx| {
            CompanionView::new(Rc::clone(&state), mailbox, window, cx)
        });
        cx.simulate_resize(size(px(480.), px(540.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let switch = cx
            .debug_bounds(preferences_page::UPDATE_CHECK_ID)
            .expect("launch switch");
        let stats = cx
            .debug_bounds(preferences_page::STATS_ID)
            .expect("stats switch");
        let diagnostics = cx
            .debug_bounds(preferences_page::LOGGING_ID)
            .expect("logging switch");
        let back = cx.debug_bounds("menuBack").expect("Back button");
        let title = cx.debug_bounds("menuTitle").expect("Preferences heading");
        let version = cx.debug_bounds("menuVersion").expect("version");
        assert_eq!(back.center().y, title.center().y);
        assert_eq!(title.center().y, version.center().y);
        assert_eq!(back.size, size(px(80.), px(brume::CONTROL_HEIGHT)));
        assert_eq!(stats.size.height, px(brume::MENU_ROW_HEIGHT));
        assert!(diagnostics.size.height > stats.size.height);
        assert!(switch.size.height > stats.size.height);
        assert_eq!(diagnostics.left(), stats.left());
        assert_eq!(switch.left(), stats.left());
        assert_eq!(state.borrow().runtime.check_updates_at_launch(), Some(true));
        // The visual track at the right and the label at the left are
        // painted inside the same control and must each activate it once.
        cx.simulate_click(
            point(switch.right() - px(brume::EDGE + 20.), switch.center().y),
            Modifiers::default(),
        );
        assert_eq!(
            state.borrow().runtime.check_updates_at_launch(),
            Some(false)
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(
            point(switch.left() + px(brume::EDGE + 20.), switch.center().y),
            Modifiers::default(),
        );
        assert_eq!(state.borrow().runtime.check_updates_at_launch(), Some(true));
        assert!(state.borrow().updates.notice().is_none());

        // The legacy-audio backend choice moved to the Audio menu; it is
        // no longer painted (or dispatchable) from Preferences.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds(crate::native_host::gpui::device_settings::LEGACY_AUDIO_ID)
                .is_none(),
            "Legacy audio must not remain in Preferences"
        );
        assert_eq!(state.borrow().runtime.legacy_audio(), Some(false));

        // Reset remains in its own group above the disclosure at the
        // minimum width, and collapsed details don't paint technical data.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let reset = cx.debug_bounds(preferences_page::RESET_ID).expect("Reset");
        let disclosure = cx
            .debug_bounds(preferences_page::DETAILS_ID)
            .expect("Details");
        assert!(switch.bottom() < reset.top() && reset.bottom() < disclosure.top());
        assert!(cx.debug_bounds(preferences_page::STATUS_ID).is_none());
        cx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: switch.center(),
                    delta: ScrollDelta::Pixels(point(px(0.), px(-500.))),
                    ..Default::default()
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });
        let disclosure = cx
            .debug_bounds(preferences_page::DETAILS_ID)
            .expect("Disclosure after scrolling");
        cx.simulate_click(disclosure.center(), Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            state.borrow().chrome.popup().map(|popup| popup.invoker),
            Some(Section::Preferences.invoker()),
            "click at {disclosure:?} must stay in Preferences"
        );
        let status = cx
            .debug_bounds(preferences_page::STATUS_ID)
            .unwrap_or_else(|| {
                panic!(
                    "Expanded details missing; clicked {disclosure:?}, now {:?}",
                    cx.debug_bounds(preferences_page::DETAILS_ID)
                )
            });
        let expanded_disclosure = cx
            .debug_bounds(preferences_page::DETAILS_ID)
            .expect("Details button stays visible");
        assert!(status.top() > expanded_disclosure.bottom());
    }

    #[cfg(all(feature = "gpui-tests", debug_assertions))]
    #[gpui::test]
    fn gpui_host_legacy_audio_dispatches_from_audio_menu(cx: &mut gpui::TestAppContext) {
        use crate::native_host::gpui::RuntimeCoordinator;
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, point, px, size};
        use std::{cell::RefCell, rc::Rc, time::Instant};

        const LEGACY_AUDIO_ID: &str = crate::native_host::gpui::device_settings::LEGACY_AUDIO_ID;

        let mut runtime = RuntimeCoordinator::for_companion_view_test();
        let mut snapshot = runtime.poll().ui_snapshot;
        // Capture audio off and not editable: the global backend choice
        // must stay controllable (no live stream / helper is required).
        if let Some(view) = snapshot.as_mut() {
            let view = Rc::make_mut(view);
            view.can_edit_selection = false;
            if let Some(selection) = view.selection.as_mut() {
                selection.audio_enabled = false;
            }
        }
        let mut host = HostState::new(runtime, None, "");
        host.view.snapshot = snapshot;
        host.overlay_opacity = 1.;
        host.started = true;
        let now = Instant::now();
        host.chrome
            .reconcile(true, host.view.snapshot.as_deref(), now);
        host.chrome.open_popup(Section::Preferences.invoker(), now);

        let mailbox = Rc::clone(&host.companion_paint);
        let state = Rc::new(RefCell::new(host));
        let (_, cx) = cx.add_window_view(|window, cx| {
            CompanionView::new(Rc::clone(&state), mailbox, window, cx)
        });
        cx.simulate_resize(size(px(1000.), px(850.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds(LEGACY_AUDIO_ID).is_none(),
            "Legacy audio must not remain in Preferences"
        );

        // The existing Audio section surface hosts the moved control; no
        // concurrent menu is created.
        state
            .borrow_mut()
            .chrome
            .open_popup(Section::Audio.invoker(), Instant::now());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            state.borrow().chrome.popup().map(|popup| popup.invoker),
            Some(Section::Audio.invoker())
        );
        let mut legacy = cx
            .debug_bounds(LEGACY_AUDIO_ID)
            .expect("Legacy audio in Audio menu");
        let mut panel = cx.debug_bounds("capture-menu-panel").expect("Audio panel");
        if legacy.bottom() > panel.bottom() {
            // Bounds can lie outside the viewport: scroll, then remeasure
            // before clicking (project UI-test guidance).
            cx.update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: panel.center(),
                        delta: ScrollDelta::Pixels(point(px(0.), px(-1000.))),
                        ..Default::default()
                    }),
                    cx,
                );
                window.draw(cx).clear(cx);
            });
            legacy = cx
                .debug_bounds(LEGACY_AUDIO_ID)
                .expect("Legacy audio after scroll");
            panel = cx
                .debug_bounds("capture-menu-panel")
                .expect("Audio panel after scroll");
        }
        assert!(
            legacy.top() >= panel.top() && legacy.bottom() <= panel.bottom(),
            "Legacy audio {legacy:?} must be visible inside panel {panel:?}"
        );
        assert_eq!(state.borrow().runtime.legacy_audio(), Some(false));
        for expected in [true, false] {
            cx.simulate_click(legacy.center(), Modifiers::default());
            assert_eq!(
                state.borrow().runtime.legacy_audio(),
                Some(expected),
                "Audio-menu toggle must dispatch the global legacy preference"
            );
            assert_eq!(
                state.borrow().chrome.popup().map(|popup| popup.invoker),
                Some(Section::Audio.invoker()),
                "toggle must stay in the Audio menu"
            );
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
    }

    #[cfg(all(feature = "gpui-tests", debug_assertions))]
    #[gpui::test]
    fn gpui_host_settings_index_rows_use_descriptive_rhythm(cx: &mut gpui::TestAppContext) {
        use crate::native_host::gpui::RuntimeCoordinator;
        use gpui::{Modifiers, point, px, size};
        use std::{cell::RefCell, rc::Rc, time::Instant};

        let (runtime, cleanup) =
            crate::ui::runtime::CaptureRuntime::for_frame_generation_gpu_test();
        let mut host = HostState::new(RuntimeCoordinator::Capture(runtime), None, "");
        let mut snapshot = index_snapshot(None);
        snapshot.settings.status =
            "First-use session preferences (not restored); they save at safe application close."
                .into();
        host.view.snapshot = Some(Rc::new(snapshot));
        host.overlay_opacity = 1.;
        host.started = true;
        host.chrome
            .reconcile(true, host.view.snapshot.as_deref(), Instant::now());
        let mailbox = Rc::clone(&host.companion_paint);
        let state = Rc::new(RefCell::new(host));
        let (_, cx) = cx.add_window_view(|window, cx| {
            CompanionView::new(Rc::clone(&state), mailbox, window, cx)
        });
        cx.simulate_resize(size(px(1000.), px(850.)));
        let options = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewport = window.viewport_size();
            point(
                viewport.width - px(brume::WINDOW_MARGIN + brume::EDGE),
                viewport.height - px(brume::WINDOW_MARGIN + brume::CONTROL_HEIGHT / 2.),
            )
        });
        cx.simulate_click(options, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let settings = cx
            .debug_bounds("menuSettings")
            .expect("Settings row laid out");
        cx.simulate_click(settings.center(), Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let panel = cx
            .debug_bounds("capture-menu-panel")
            .expect("Settings panel");
        assert!(panel.size.width <= px(510.), "{panel:?}");
        assert!(panel.size.height <= px(352.), "{panel:?}");

        let entries = [
            "settingsCaptureEntry",
            "settingsFrameGenerationEntry",
            "settingsAudioEntry",
            "settingsPreferencesEntry",
        ];
        let mut previous: Option<gpui::Bounds<gpui::Pixels>> = None;
        for entry in entries {
            let bounds = cx.debug_bounds(entry).expect("index entry laid out");
            if entry == "settingsPreferencesEntry" {
                assert!(
                    bounds.size.height > px(brume::MENU_NAV_HEIGHT),
                    "{entry} grows for its longer summary: {bounds:?}"
                );
            } else {
                assert_eq!(
                    bounds.size.height,
                    px(brume::MENU_NAV_HEIGHT),
                    "{entry} has room for its projected summary"
                );
            }
            if let Some(previous) = previous {
                assert_eq!(bounds.left(), previous.left(), "{entry} stays left-aligned");
                assert!(
                    bounds.top() > previous.bottom(),
                    "{entry} follows in paint order"
                );
            }
            previous = Some(bounds);
        }

        if let RuntimeCoordinator::Capture(runtime) = &mut state.borrow_mut().runtime {
            cleanup(runtime);
        }
    }

    #[test]
    fn every_settings_section_keeps_a_distinct_invoker() {
        for (index, section) in SECTIONS.iter().enumerate() {
            assert_eq!(
                Section::from_popup(Popup {
                    epoch: 1,
                    invoker: section.invoker(),
                }),
                Some(*section)
            );
            assert!(
                SECTIONS[..index]
                    .iter()
                    .all(|other| other.invoker() != section.invoker())
            );
        }
        assert_eq!(
            Section::from_popup(Popup {
                epoch: 1,
                invoker: "menu-unknown",
            }),
            None
        );
    }
}
