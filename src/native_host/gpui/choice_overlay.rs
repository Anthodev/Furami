//! Dropdown lists drawn above capture settings in the same GPUI window.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{
    App, AvailableSpace, Bounds, Div, Pixels, Point, Role, ScrollHandle, Stateful, Window, canvas,
    div, point, prelude::*, px, size,
};

use super::brume;

#[derive(Clone, Copy)]
struct Placement {
    trigger: Bounds<Pixels>,
    list: Bounds<Pixels>,
}

struct ChoiceList {
    element: Stateful<Div>,
    on_unplaced: Box<dyn FnOnce()>,
}

// A frame-local bridge between the trigger's clipped prepaint bounds and
// the list drawn at the companion root (outside the page's scroll viewport).
#[derive(Clone, Default)]
pub(in super::super) struct ChoiceOverlay {
    trigger: Rc<Cell<Option<Bounds<Pixels>>>>,
    list: Rc<RefCell<Option<ChoiceList>>>,
    placement: Rc<Cell<Option<Placement>>>,
}

impl ChoiceOverlay {
    pub(in super::super) fn attach(
        &self,
        trigger: Stateful<Div>,
        id: &'static str,
        scroll: &ScrollHandle,
        list: Div,
        on_unplaced: impl FnOnce() + 'static,
    ) -> Stateful<Div> {
        self.list.replace(Some(ChoiceList {
            element: list
                .id(id)
                .accessibility_id(id)
                .debug_selector(|| id.to_owned())
                .role(Role::ListBox)
                .w_full()
                .flex()
                .flex_col()
                .gap(px(brume::GAP_SMALL))
                .p(px(2.))
                .rounded(px(brume::RADIUS_SURFACE))
                .border_1()
                .border_color(brume::SEPARATOR)
                .bg(brume::MENU_SURFACE)
                .occlude()
                .overflow_y_scroll()
                .track_scroll(scroll),
            on_unplaced: Box::new(on_unplaced),
        }));
        let anchor = Rc::clone(&self.trigger);
        trigger.child(
            canvas(
                move |bounds, window, _| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    anchor.set(
                        (visible.size.height > px(0.) && visible.size.width > px(0.))
                            .then_some(visible),
                    );
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
    }

    pub(in super::super) fn paint(&self) -> Option<impl IntoElement + use<>> {
        let ChoiceList {
            element: list,
            on_unplaced,
        } = self.list.take()?;
        let anchor = Rc::clone(&self.trigger);
        let placement = Rc::clone(&self.placement);
        Some(
            canvas(
                move |_, window, cx| {
                    if let Some(trigger) = anchor.get() {
                        place_list(trigger, list, &placement, window, cx);
                    }
                    if placement.get().is_none() {
                        // Drop the options from keyboard traversal in this frame.
                        // Repaint the collapsed trigger without undoing the scroll.
                        on_unplaced();
                        window.request_animation_frame();
                    }
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0(),
        )
    }

    pub(in super::super) fn is_placed(&self) -> bool {
        self.placement.get().is_some()
    }

    pub(in super::super) fn contains_list(&self, point: &Point<Pixels>) -> bool {
        self.placement.get().is_some_and(|p| p.list.contains(point))
    }

    pub(in super::super) fn contains_trigger(&self, point: &Point<Pixels>) -> bool {
        self.placement
            .get()
            .is_some_and(|p| p.trigger.contains(point))
    }
}

fn place_list(
    trigger: Bounds<Pixels>,
    list: Stateful<Div>,
    placement: &Cell<Option<Placement>>,
    window: &mut Window,
    cx: &mut App,
) {
    let viewport = window.viewport_size();
    let gap = px(brume::GAP_SMALL);
    let margin = px(brume::WINDOW_MARGIN);
    let right = viewport.width - margin;
    let bottom = viewport.height - margin;
    let below = bottom - (trigger.bottom() + gap);
    let above = trigger.top() - gap - margin;
    let max_height = below
        .max(above)
        .min(px(brume::POPUP_MAX_LIST_HEIGHT))
        .floor();
    let width = trigger.size.width.min(right - margin).floor();
    if max_height < px(1.) || width < px(1.) {
        return;
    }
    let mut list = div()
        .w(width)
        .child(list.max_h(max_height))
        .into_any_element();
    let size = list.layout_as_root(
        size(AvailableSpace::Definite(width), AvailableSpace::MaxContent),
        window,
        cx,
    );
    let origin = point(
        trigger.left().clamp(margin, right - size.width),
        if size.height <= below {
            trigger.bottom() + gap
        } else {
            trigger.top() - gap - size.height
        }
        .clamp(margin, bottom - size.height),
    );
    placement.set(Some(Placement {
        trigger,
        list: Bounds { origin, size },
    }));
    // Defer this subtree without inheriting the settings page's scroll mask.
    window.defer_draw(list, origin, 1, None);
}
