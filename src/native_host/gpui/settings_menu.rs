//! Capture settings navigation inside the companion's single popup surface.

use std::{cell::RefCell, rc::Rc, time::Instant};

use gpui::{
    AnyElement, App, Context, Div, FocusHandle, Pixels, Role, SharedString, Stateful, Window, div,
    prelude::*, px,
};

use crate::ui::projection::Snapshot;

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

    pub(super) const fn width(self) -> f32 {
        // Menu surfaces are 20 % wider than the ordinary Brume widths.
        1.2 * match self {
            Self::Root | Self::Index => brume::MENU_WIDTH,
            _ => brume::SETTINGS_WIDTH,
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Root => "Capture",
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
        let back = if section == Section::FrameGeneration {
            self.frame_generation.back_target(&self.back)
        } else {
            FocusTarget::plain(&self.back)
        };
        let mut targets = vec![back];
        match section {
            Section::Index => targets.extend(self.entries.iter().map(FocusTarget::plain)),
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
            self.devices.close_open_choice();
            self.frame_generation.close_choice();
            self.preferences.reset_disclosure();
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
        window: &mut Window,
        cx: &mut Context<CompanionView>,
    ) -> AnyElement {
        let viewport = div()
            .id(section.invoker())
            .max_h(height)
            .overflow_y_scroll()
            .p(px(brume::EDGE));
        if section == Section::Root {
            let on_settings = to_section(navigate, Section::Index);
            return viewport
                .child(playback_menu::paint(
                    &self.playback,
                    state,
                    &MenuInputs {
                        popup,
                        on_settings: &on_settings,
                    },
                    regions,
                    cx,
                ))
                .into_any_element();
        }
        let header = self.header(section, regions, navigate);
        if section == Section::FrameGeneration {
            self.devices.close_open_choice();
            return frame_generation::paint(
                &self.frame_generation,
                state,
                popup,
                regions,
                window,
                cx,
                viewport
                    .flex()
                    .flex_col()
                    .gap(px(brume::GAP))
                    .child(header.flex_shrink_0()),
                height,
            )
            .into_any_element();
        }
        let snapshot = state.borrow().view.snapshot.clone();
        self.frame_generation.close_choice();
        let body = match section {
            Section::Index => self.index(snapshot.as_deref(), regions, navigate),
            Section::Capture | Section::Audio => device_settings::paint(
                &self.devices,
                state,
                device_page(section),
                popup,
                regions,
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
        viewport
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(brume::GAP))
                    .child(header)
                    .child(body),
            )
            .into_any_element()
    }

    fn header(&self, section: Section, regions: &HitRegions, navigate: &Navigate) -> Div {
        let destination = section.back();
        let back = controls::button(
            "menuBack",
            "Back",
            None,
            true,
            regions,
            Some(to_section(navigate, destination)),
        )
        .aria_label(if destination == Section::Root {
            "Back to menu"
        } else {
            "Back to settings"
        })
        .w(px(brume::HIT_TARGET + 2. * brume::EDGE))
        .track_focus(&self.back);
        heading(section.title(), env!("CARGO_PKG_VERSION"), Some(back))
    }

    pub(super) fn index(
        &self,
        snapshot: Option<&Snapshot>,
        regions: &HitRegions,
        navigate: &Navigate,
    ) -> Div {
        let selection = snapshot.and_then(|snapshot| snapshot.selection.as_ref());
        let capture = selection.map_or("No source", |selection| {
            nonempty(&selection.source_label, "No source")
        });
        let audio = selection
            .filter(|selection| selection.audio_enabled)
            .map_or("Disabled", |selection| {
                nonempty(&selection.audio_input_label, "Input to choose")
            });
        let preferences =
            snapshot.map_or("—", |snapshot| nonempty(&snapshot.settings.status, "—"));
        let frame_generation = snapshot.map_or("—", |snapshot| {
            snapshot.frame_generation.requested.label()
        });
        let rows = [
            (
                Section::Capture,
                "settingsCaptureEntry",
                "Capture",
                "Capture settings",
                "camera",
                capture,
            ),
            (
                Section::FrameGeneration,
                "settingsFrameGenerationEntry",
                "Frame generation",
                "Frame generation settings",
                "device-desktop",
                frame_generation,
            ),
            (
                Section::Audio,
                "settingsAudioEntry",
                "Audio",
                "Audio settings",
                "headphones",
                audio,
            ),
            (
                Section::Preferences,
                "settingsPreferencesEntry",
                "Preferences",
                "Preferences",
                "adjustments",
                preferences,
            ),
        ];
        div().flex().flex_col().gap(px(brume::GAP_SMALL)).children(
            rows.into_iter().zip(&self.entries).map(
                |((section, id, label, accessible, icon, summary), focus)| {
                    let summary: SharedString = summary.to_owned().into();
                    controls::button_frame(
                        id,
                        accessible,
                        brume::icon(icon),
                        true,
                        regions,
                        Some(to_section(navigate, section)),
                    )
                    .h(px(52.))
                    .min_w(px(0.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .flex_col()
                            .min_w(px(0.))
                            .text_center()
                            .child(div().truncate().child(label))
                            .child(div().truncate().child(summary.clone())),
                    )
                    .aria_description(summary)
                    .track_focus(focus)
                },
            ),
        )
    }
}

pub(super) fn heading(
    title: &'static str,
    version: &'static str,
    back: Option<Stateful<Div>>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(brume::GAP))
        .children(back)
        .child(
            controls::label(title, LabelVariant::Title)
                .id("menuTitle")
                .flex_1()
                .truncate(),
        )
        .child(
            div()
                .id("menuVersion")
                .flex_none()
                .role(Role::Label)
                .aria_label(format!("Version {version}"))
                .text_size(px(brume::FONT_SIZE_SMALL))
                .text_color(brume::SECONDARY)
                .child(format!("v{version}")),
        )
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
        // Settings pages share the wider body; only Root and Index are narrow.
        assert_eq!(section.width(), Section::Capture.width());
        assert_eq!(SECTIONS[2], Section::Capture);
        assert_eq!(SECTIONS[3], Section::FrameGeneration);
        assert_eq!(SECTIONS[4], Section::Audio);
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
