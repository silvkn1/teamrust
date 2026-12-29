use std::{mem, ops::Range};

use collections::FxHashSet;
use refineable::Refineable as _;

use crate::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Element, ElementId, ElementScale,
    EntityId, GlobalElementId, InspectorElementId, IntoElement, LayoutId, PaintIndex, Pixels,
    PrepaintStateIndex, Size, Style, StyleRefinement, Styled as _, TextStyle, Window, px,
};

type Build = Box<dyn FnOnce(&mut Window, &mut App) -> AnyElement>;

/// A part that does not move while something beside it scrolls or animates.
///
/// In a frame that was asked for with [`App::notify_moved`] alone, what it drew in the frame
/// before is taken over and `build` does not run. In every other frame it is drawn as usual,
/// so nothing it shows can get stale. Use it inside a view that has to be drawn again for the
/// moving part.
pub fn still(
    id: impl Into<ElementId>,
    build: impl FnOnce(&mut Window, &mut App) -> AnyElement + 'static,
) -> Still {
    Still {
        id: id.into(),
        build: Some(Box::new(build)),
    }
}

/// See [`still`].
pub struct Still {
    id: ElementId,
    build: Option<Build>,
}

#[derive(Default)]
struct StillState {
    /// The frame the ranges belong to. A cached view around this element takes itself over
    /// without drawing it, and then they point into a frame that is gone.
    frame: u64,
    drawn: Option<Drawn>,
}

struct Drawn {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    element_scale: ElementScale,
    layout_range: Range<PrepaintStateIndex>,
    prepaint_range: Range<PrepaintStateIndex>,
    paint_range: Range<PaintIndex>,
    accessed_entities: FxHashSet<EntityId>,
}

#[doc(hidden)]
pub struct StillLayout {
    element: Option<AnyElement>,
    range: Range<PrepaintStateIndex>,
    accessed_entities: FxHashSet<EntityId>,
}

impl Still {
    fn build<R>(
        &mut self,
        window: &mut Window,
        cx: &mut App,
        lay_out: impl FnOnce(&mut AnyElement, &mut Window, &mut App) -> R,
    ) -> (R, StillLayout) {
        let build = self.build.take().expect("a still element is built once");
        let start = window.prepaint_index();
        let ((laid_out, element), accessed_entities) = draw_inside(window, |window| {
            cx.detect_accessed_entities(|cx| {
                let mut element = build(window, cx);
                (lay_out(&mut element, window, cx), element)
            })
        });
        let range = start..window.prepaint_index();
        (
            laid_out,
            StillLayout {
                element: Some(element),
                range,
                accessed_entities,
            },
        )
    }
}

impl IntoElement for Still {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Still {
    type RequestLayoutState = StillLayout;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let size =
            window.with_element_state::<StillState, _>(global_id.unwrap(), |state, window| {
                let state = state.unwrap_or_default();
                let usable = window.only_moved && state.frame + 1 == window.drawn_frames;
                let size = state.drawn.as_ref().filter(|_| usable);
                (size.map(|drawn| drawn.bounds.size), state)
            });
        let Some(size) = size else {
            return self.build(window, cx, |element, window, cx| {
                element.request_layout(window, cx)
            });
        };
        let mut style = Style::default();
        style.refine(
            &StyleRefinement::default()
                .w(size.width)
                .h(size.height)
                .flex_none(),
        );
        let here = window.prepaint_index();
        let layout = StillLayout {
            element: None,
            range: here.clone()..here,
            accessed_entities: FxHashSet::default(),
        };
        (window.request_layout(style, None, cx), layout)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        window.with_element_state::<StillState, _>(global_id.unwrap(), |state, window| {
            let mut state = state.unwrap_or_default();
            state.frame = window.drawn_frames;
            let content_mask = window.content_mask();
            let text_style = window.text_style();
            let element_scale = window.element_scale;
            if layout.element.is_none()
                && let Some(drawn) = state.drawn.as_mut()
                && same_place(drawn.bounds, bounds)
                && drawn.content_mask == content_mask
                && drawn.text_style == text_style
                && drawn.element_scale == element_scale
            {
                let start = window.prepaint_index();
                window.reuse_prepaint(drawn.layout_range.clone());
                let between = window.prepaint_index();
                window.reuse_prepaint(drawn.prepaint_range.clone());
                cx.entities.extend_accessed(&drawn.accessed_entities);
                drawn.layout_range = start..between.clone();
                drawn.prepaint_range = between..window.prepaint_index();
                return (None, state);
            }
            // Its place changed after all: it is laid out here, into the size it was given.
            let root = layout.element.is_none();
            if root {
                let space = Size::<AvailableSpace>::from(bounds.size);
                (_, *layout) = self.build(window, cx, |element, window, cx| {
                    element.layout_as_root(space, window, cx);
                });
            }
            let mut element = layout.element.take();
            let start = window.prepaint_index();
            let ((), accessed) = draw_inside(window, |window| {
                cx.detect_accessed_entities(|cx| {
                    if let Some(element) = element.as_mut() {
                        if root {
                            element.prepaint_at(bounds.origin, window, cx);
                        } else {
                            element.prepaint(window, cx);
                        }
                    }
                })
            });
            let mut accessed_entities = mem::take(&mut layout.accessed_entities);
            accessed_entities.extend(accessed);
            state.drawn = Some(Drawn {
                bounds,
                content_mask,
                text_style,
                element_scale,
                layout_range: layout.range.clone(),
                prepaint_range: start..window.prepaint_index(),
                paint_range: PaintIndex::default()..PaintIndex::default(),
                accessed_entities,
            });
            (element, state)
        })
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_state::<StillState, _>(global_id.unwrap(), |state, window| {
            let mut state = state.unwrap_or_default();
            let start = window.paint_index();
            match (element, state.drawn.as_ref()) {
                (Some(element), _) => {
                    draw_inside(window, |window| element.paint(window, cx));
                }
                (None, Some(drawn)) => window.reuse_paint(drawn.paint_range.clone()),
                (None, None) => {}
            }
            if let Some(drawn) = state.drawn.as_mut() {
                drawn.paint_range = start..window.paint_index();
            }
            ((), state)
        })
    }
}

/// Views cached inside were not drawn in every frame, so they are drawn again as well.
fn draw_inside<R>(window: &mut Window, draw: impl FnOnce(&mut Window) -> R) -> R {
    let refreshing = mem::replace(&mut window.refreshing, true);
    let inside_still = mem::replace(&mut window.inside_still, true);
    let result = draw(window);
    window.refreshing = refreshing;
    window.inside_still = inside_still;
    result
}

/// Layout gives the taken-over size back only up to rounding.
fn same_place(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    let near = |a: Pixels, b: Pixels| (a - b).abs() < px(0.01);
    near(a.origin.x, b.origin.x)
        && near(a.origin.y, b.origin.y)
        && near(a.size.width, b.size.width)
        && near(a.size.height, b.size.height)
}
