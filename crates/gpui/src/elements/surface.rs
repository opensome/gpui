use crate::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, ObjectFit,
    Pixels, Style, StyleRefinement, Styled, Window,
};
#[cfg(target_os = "windows")]
use crate::{ContentMask, SharedTexture};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_foundation::CFRetained;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use refineable::Refineable;
#[cfg(target_os = "windows")]
use std::sync::Arc;

/// A source of a surface's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceSource {
    /// A CoreVideo image buffer
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Surface(CFRetained<CVPixelBuffer>),
    /// A Direct3D 11 texture shared by the app
    #[cfg(target_os = "windows")]
    SharedTexture(Arc<SharedTexture>),
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl From<CFRetained<CVPixelBuffer>> for SurfaceSource {
    fn from(value: CFRetained<CVPixelBuffer>) -> Self {
        SurfaceSource::Surface(value)
    }
}

#[cfg(target_os = "windows")]
impl From<Arc<SharedTexture>> for SurfaceSource {
    fn from(value: Arc<SharedTexture>) -> Self {
        SurfaceSource::SharedTexture(value)
    }
}

/// A surface element.
pub struct Surface {
    source: SurfaceSource,
    object_fit: ObjectFit,
    style: StyleRefinement,
}

/// Create a new surface element.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
pub fn surface(source: impl Into<SurfaceSource>) -> Surface {
    Surface {
        source: source.into(),
        object_fit: ObjectFit::Contain,
        style: Default::default(),
    }
}

impl Surface {
    /// Set the object fit for the image.
    pub fn object_fit(mut self, object_fit: ObjectFit) -> Self {
        self.object_fit = object_fit;
        self
    }
}

impl Element for Surface {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style, [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        #[cfg_attr(
            not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
            allow(unused_variables)
        )]
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        #[cfg_attr(
            not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
            allow(unused_variables)
        )]
        window: &mut Window,
        _: &mut App,
    ) {
        match &self.source {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            SurfaceSource::Surface(surface) => {
                let size = crate::size(
                    CVPixelBufferGetWidth(surface).into(),
                    CVPixelBufferGetHeight(surface).into(),
                );
                let new_bounds = self.object_fit.get_bounds(bounds, size);
                // TODO: Add support for corner_radii
                window.paint_surface(new_bounds, surface.clone());
            }
            #[cfg(target_os = "windows")]
            SurfaceSource::SharedTexture(texture) => {
                let new_bounds = self.object_fit.get_bounds(bounds, texture.size());
                let mut style = Style::default();
                style.refine(&self.style);
                let corner_radii = style.corner_radii.to_pixels(window.rem_size());
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    window.paint_surface(new_bounds, corner_radii, texture.clone());
                });
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }
}

impl Styled for Surface {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use crate::{self as gpui, IntoElement, ParentElement, TestAppContext, div, point, px, size};
    use std::fs::File;

    #[gpui::test]
    fn shared_texture_is_fitted_and_clipped_to_element_bounds(cx: &mut TestAppContext) {
        let executable = File::open(std::env::current_exe().unwrap()).unwrap();
        let texture = Arc::new(SharedTexture::new(
            executable.into(),
            size(200.into(), 100.into()),
        ));
        let window = cx.add_empty_window();
        let mut paint = |object_fit| {
            window.draw(point(px(10.), px(20.)), size(px(100.), px(100.)), |_, _| {
                div()
                    .size_full()
                    .opacity(0.5)
                    .child(
                        surface(texture.clone())
                            .object_fit(object_fit)
                            .size_full()
                            .rounded(px(100.)),
                    )
                    .into_any_element()
            });
            window.update(|window, _| {
                let scale_factor = window.scale_factor();
                let surfaces = &window.rendered_frame.scene.surfaces;
                assert_eq!(surfaces.len(), 1);
                assert_eq!(surfaces[0].opacity, 0.5);
                (
                    surfaces[0].bounds.map(|value| value.0 / scale_factor),
                    surfaces[0]
                        .content_mask
                        .bounds
                        .map(|value| value.0 / scale_factor),
                    surfaces[0].corner_radii.top_left.0 / scale_factor,
                )
            })
        };
        let bounds = |x, y, width, height| Bounds {
            origin: point(x, y),
            size: size(width, height),
        };
        let element = bounds(10., 20., 100., 100.);

        assert_eq!(
            paint(ObjectFit::Contain),
            (bounds(10., 45., 100., 50.), element, 25.)
        );
        assert_eq!(
            paint(ObjectFit::Cover),
            (bounds(-40., 20., 200., 100.), element, 50.)
        );
    }
}
