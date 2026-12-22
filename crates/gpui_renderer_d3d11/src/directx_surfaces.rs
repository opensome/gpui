use std::{
    os::windows::io::{AsHandle, AsRawHandle},
    sync::{Arc, Weak},
};

use anyhow::{Context, Result};
use gpui::{
    AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds, PaintSurface, Point, PolychromeSprite,
    SharedTexture, TileId,
};
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::{HANDLE, S_OK, WAIT_TIMEOUT},
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Device1, ID3D11ShaderResourceView, ID3D11Texture2D},
            Dxgi::IDXGIKeyedMutex,
        },
    },
    core::{HRESULT, Interface},
};

const MUTEX_KEY: u64 = 0;

/// Long enough for an app that is just finishing a frame, short enough to keep the
/// window responsive if the app never lets go of the texture. It doesn't limit the wait
/// for GPU work that the app submitted before letting go.
const MUTEX_TIMEOUT_MS: u32 = 10;

/// The app's shared textures, opened on the renderer's device.
#[derive(Default)]
pub(crate) struct DirectXSurfaces {
    textures: Vec<OpenedTexture>,
}

struct OpenedTexture {
    /// Also keeps the address from being reused by another texture.
    source: Weak<SharedTexture>,
    /// `None` when the texture can't be drawn, so that it's reported only once.
    surface: Option<Surface>,
}

struct Surface {
    view: Option<ID3D11ShaderResourceView>,
    mutex: IDXGIKeyedMutex,
}

/// Keeps the app from writing to a texture until dropped.
pub(crate) struct LockedSurface {
    pub(crate) view: [Option<ID3D11ShaderResourceView>; 1],
    mutex: IDXGIKeyedMutex,
}

impl DirectXSurfaces {
    /// Closes the textures that the app has dropped.
    pub(crate) fn close_dropped(&mut self) {
        self.textures
            .retain(|texture| texture.source.strong_count() > 0);
    }

    /// Closes every texture, because the device they were opened on is going away.
    pub(crate) fn clear(&mut self) {
        self.textures.clear();
    }

    /// Locks a texture for drawing, opening it if it's new. Returns `None` if the
    /// texture has to be left out of this frame.
    pub(crate) fn lock(
        &mut self,
        device: &ID3D11Device,
        source: &Arc<SharedTexture>,
    ) -> Option<LockedSurface> {
        let index = self
            .textures
            .iter()
            .position(|texture| texture.source.as_ptr() == Arc::as_ptr(source))
            .unwrap_or_else(|| {
                self.textures.push(OpenedTexture {
                    source: Arc::downgrade(source),
                    surface: Surface::open(device, source)
                        .context("Opening shared texture")
                        .log_err(),
                });
                self.textures.len() - 1
            });
        let texture = &mut self.textures[index];
        match texture.surface.as_ref()?.lock() {
            Ok(locked) => locked,
            Err(error) => {
                log::error!("Locking shared texture: {error:#}");
                texture.surface = None;
                None
            }
        }
    }
}

impl Surface {
    fn open(device: &ID3D11Device, source: &SharedTexture) -> Result<Self> {
        let device: ID3D11Device1 = device.cast()?;
        let handle = HANDLE(source.as_handle().as_raw_handle());
        // SAFETY: `source` keeps the handle open for the duration of the call.
        let texture: ID3D11Texture2D = unsafe { device.OpenSharedResource1(handle) }
            .context("the texture must be on the adapter that GPUI uses")?;
        let mutex = texture
            .cast()
            .context("the texture must have a keyed mutex")?;
        let mut view = None;
        // SAFETY: `texture` belongs to `device`.
        unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut view)) }?;
        Ok(Self { view, mutex })
    }

    /// Returns `None` if the app is still holding the texture.
    fn lock(&self) -> Result<Option<LockedSurface>> {
        // SAFETY: This is the call that `IDXGIKeyedMutex::AcquireSync` makes, but that
        // turns timeouts and abandoned mutexes, which aren't failure codes, into `Ok`.
        let result = unsafe {
            (self.mutex.vtable().AcquireSync)(self.mutex.as_raw(), MUTEX_KEY, MUTEX_TIMEOUT_MS)
        };
        if result == HRESULT(WAIT_TIMEOUT.0 as i32) {
            log::debug!("leaving out a shared texture that the app is still holding");
            return Ok(None);
        }
        anyhow::ensure!(result == S_OK, "acquiring the keyed mutex: {result:?}");
        Ok(Some(LockedSurface {
            view: [self.view.clone()],
            mutex: self.mutex.clone(),
        }))
    }
}

impl Drop for LockedSurface {
    fn drop(&mut self) {
        // SAFETY: `Surface::lock` acquired the mutex with the same key.
        unsafe { self.mutex.ReleaseSync(MUTEX_KEY) }.log_err();
    }
}

/// Describes a surface as an image that fills its own texture, to draw it with the
/// image shader.
pub(crate) fn surface_sprite(surface: &PaintSurface) -> PolychromeSprite {
    PolychromeSprite {
        order: surface.order,
        pad: 0,
        tile: AtlasTile {
            texture_id: AtlasTextureId {
                index: 0,
                kind: AtlasTextureKind::Polychrome,
            },
            tile_id: TileId(0),
            padding: 0,
            bounds: Bounds {
                origin: Point::default(),
                size: surface.texture.size(),
            },
        },
        grayscale: false.into(),
        opacity: surface.opacity,
        bounds: surface.bounds,
        content_mask: surface.content_mask,
        corner_radii: surface.corner_radii,
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::{D3D11Renderer, FontRenderingParams, directx_devices::DirectXDevices};
    use gpui::{
        ContentMask, Corners, DevicePixels, Quad, ScaledPixels, Scene, WindowBackgroundAppearance,
        point, size,
    };
    use std::{
        os::windows::io::{FromRawHandle, OwnedHandle},
        sync::atomic::{AtomicBool, Ordering},
    };
    use windows::{
        Win32::{
            Foundation::{HMODULE, HWND},
            Graphics::{
                Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
                Direct3D11::*,
                Dxgi::{
                    Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIResource1,
                },
            },
            System::Threading::CreateEventW,
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP},
        },
        core::w,
    };

    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    const RED_PIXEL: [u8; 4] = [255, 0, 0, 255];
    const BLUE_PIXEL: [u8; 4] = [0, 0, 255, 255];
    const GREEN_PIXEL: [u8; 4] = [0, 128, 0, 255];
    const SHARED: D3D11_RESOURCE_MISC_FLAG = D3D11_RESOURCE_MISC_FLAG(
        D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0,
    );

    /// A window's renderer, with the devices that the platform would share between windows.
    struct TestWindow {
        hwnd: HWND,
        devices: DirectXDevices,
        renderer: D3D11Renderer,
    }

    impl TestWindow {
        fn new() -> Self {
            Self::with_devices(DirectXDevices::new().unwrap())
        }

        fn with_devices(devices: DirectXDevices) -> Self {
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    64,
                    64,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
            let font_params = FontRenderingParams {
                gamma_ratios: [0.0; 4],
                grayscale_enhanced_contrast: 0.0,
                subpixel_enhanced_contrast: 0.0,
                is_bgr: false,
            };
            let mut renderer =
                D3D11Renderer::new(hwnd, &devices, true, font_params, Default::default()).unwrap();
            renderer.resize(size(DevicePixels(64), DevicePixels(64)));
            Self {
                hwnd,
                devices,
                renderer,
            }
        }

        /// Draws a green window with the textures in a row of 32 pixel squares, and
        /// returns the pixels in the middle of the first two squares.
        fn draw(&mut self, textures: &[&Arc<SharedTexture>]) -> [[u8; 4]; 2] {
            let window = square(0.0, 1024.0);
            let mut scene = Scene::default();
            scene.insert_primitive(Quad {
                bounds: window,
                content_mask: ContentMask { bounds: window },
                background: gpui::green().into(),
                ..Default::default()
            });
            for (index, texture) in textures.iter().enumerate() {
                scene.insert_primitive(PaintSurface {
                    order: 0,
                    bounds: square(32.0 * index as f32, 32.0),
                    content_mask: ContentMask { bounds: window },
                    corner_radii: Corners::default(),
                    opacity: 1.0,
                    texture: Arc::clone(texture),
                });
            }
            scene.finish();
            let image = self
                .renderer
                .render_to_image(&scene, WindowBackgroundAppearance::Opaque)
                .unwrap();
            [image.get_pixel(16, 16).0, image.get_pixel(48, 16).0]
        }

        fn open_textures(&self) -> usize {
            self.renderer.surfaces.textures.len()
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.hwnd) }.unwrap();
        }
    }

    /// The app's side of a shared texture, on a device of its own.
    struct AppTexture {
        context: ID3D11DeviceContext,
        view: ID3D11RenderTargetView,
        mutex: Option<IDXGIKeyedMutex>,
        shared: Arc<SharedTexture>,
    }

    impl AppTexture {
        fn new(window: &TestWindow, misc_flags: D3D11_RESOURCE_MISC_FLAG) -> Self {
            let mut device = None;
            let mut context = None;
            unsafe {
                D3D11CreateDevice(
                    &window.devices.adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            }
            .unwrap();
            let device: ID3D11Device = device.unwrap();
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 256,
                Height: 256,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: misc_flags.0 as u32,
            };
            let mut texture = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.unwrap();
            let texture = texture.unwrap();
            let mut view = None;
            unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut view)) }.unwrap();
            let handle = unsafe {
                texture
                    .cast::<IDXGIResource1>()
                    .unwrap()
                    .CreateSharedHandle(
                        None,
                        DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                        None,
                    )
            }
            .unwrap();
            let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
            Self {
                context: context.unwrap(),
                view: view.unwrap(),
                mutex: texture.cast().ok(),
                shared: Arc::new(SharedTexture::new(
                    handle,
                    size(DevicePixels(256), DevicePixels(256)),
                )),
            }
        }

        fn filled(window: &TestWindow, color: [f32; 4]) -> Self {
            let texture = Self::new(window, SHARED);
            texture.fill(color);
            texture
        }

        fn fill(&self, color: [f32; 4]) {
            self.acquire();
            unsafe { self.context.ClearRenderTargetView(&self.view, &color) };
            self.release();
        }

        fn acquire(&self) {
            let mutex = self.mutex.as_ref().unwrap();
            let result = unsafe { (mutex.vtable().AcquireSync)(mutex.as_raw(), MUTEX_KEY, 5000) };
            assert_eq!(result, S_OK);
        }

        fn release(&self) {
            unsafe { self.mutex.as_ref().unwrap().ReleaseSync(MUTEX_KEY) }.unwrap();
        }
    }

    fn square(x: f32, side: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(0.0)),
            size: size(ScaledPixels(side), ScaledPixels(side)),
        }
    }

    #[test]
    fn draws_the_latest_content_of_each_texture() {
        let mut window = TestWindow::new();
        let first = AppTexture::filled(&window, RED);
        let second = AppTexture::filled(&window, BLUE);

        let pixels = window.draw(&[&first.shared, &second.shared]);
        assert_eq!(pixels, [RED_PIXEL, BLUE_PIXEL]);

        first.fill(BLUE);
        second.fill(RED);
        let pixels = window.draw(&[&first.shared, &second.shared]);
        assert_eq!(pixels, [BLUE_PIXEL, RED_PIXEL]);
        assert_eq!(window.open_textures(), 2);
    }

    #[test]
    fn draws_a_texture_in_two_windows() {
        let mut first = TestWindow::new();
        let mut second = TestWindow::with_devices(first.devices.clone());
        let texture = AppTexture::filled(&first, RED);

        assert_eq!(
            first.draw(&[&texture.shared, &texture.shared]),
            [RED_PIXEL; 2]
        );
        assert_eq!(
            second.draw(&[&texture.shared, &texture.shared]),
            [RED_PIXEL; 2]
        );
        assert_eq!(first.open_textures(), 1);
    }

    #[test]
    fn closes_dropped_textures_on_the_next_frame() {
        let mut window = TestWindow::new();
        let kept = AppTexture::filled(&window, RED);
        let dropped = AppTexture::filled(&window, BLUE);
        window.draw(&[&kept.shared, &dropped.shared]);

        // Textures that are only out of the scene stay open, for apps that cycle through them.
        drop(dropped);
        window.draw(&[]);
        assert_eq!(window.open_textures(), 1);

        drop(kept);
        window.draw(&[]);
        assert_eq!(window.open_textures(), 0);
    }

    #[test]
    fn leaves_out_textures_that_the_app_is_holding() {
        let mut window = TestWindow::new();
        let held = AppTexture::filled(&window, RED);
        let free = AppTexture::filled(&window, BLUE);

        held.acquire();
        let pixels = window.draw(&[&held.shared, &free.shared]);
        assert_eq!(pixels, [GREEN_PIXEL, BLUE_PIXEL]);

        held.release();
        let pixels = window.draw(&[&held.shared, &free.shared]);
        assert_eq!(pixels, [RED_PIXEL, BLUE_PIXEL]);
    }

    #[test]
    fn leaves_out_textures_that_cannot_be_drawn() {
        let mut window = TestWindow::new();
        let texture = AppTexture::filled(&window, BLUE);

        let event = unsafe { CreateEventW(None, false, false, None) }.unwrap();
        let not_a_texture = Arc::new(SharedTexture::new(
            unsafe { OwnedHandle::from_raw_handle(event.0) },
            size(DevicePixels(256), DevicePixels(256)),
        ));
        let pixels = window.draw(&[&not_a_texture, &texture.shared]);
        assert_eq!(pixels, [GREEN_PIXEL, BLUE_PIXEL]);

        // The app's device goes away while it's writing.
        let AppTexture { shared, .. } = {
            let abandoned = AppTexture::filled(&window, RED);
            abandoned.acquire();
            abandoned
        };
        let pixels = window.draw(&[&shared, &texture.shared]);
        assert_eq!(pixels, [GREEN_PIXEL, BLUE_PIXEL]);
    }

    #[test]
    fn draws_after_resizing_and_device_recovery() {
        let mut window = TestWindow::new();
        let texture = AppTexture::filled(&window, RED);
        assert_eq!(window.draw(&[&texture.shared])[0], RED_PIXEL);

        for side in 65..100 {
            window
                .renderer
                .resize(size(DevicePixels(side), DevicePixels(side)));
            assert_eq!(window.draw(&[&texture.shared])[0], RED_PIXEL);
        }

        window.devices = DirectXDevices::new().unwrap();
        window.renderer.handle_device_lost(&window.devices).unwrap();
        assert_eq!(window.open_textures(), 0);
        window.renderer.mark_drawable();
        assert_eq!(window.draw(&[&texture.shared])[0], RED_PIXEL);
    }

    #[test]
    fn never_draws_a_half_written_texture() {
        let mut window = TestWindow::new();
        let texture = AppTexture::filled(&window, RED);
        let shared = texture.shared.clone();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let texture = texture;
                while !stop.load(Ordering::Relaxed) {
                    // Each frame is briefly green, which must never be seen.
                    texture.acquire();
                    for color in [[0.0, 1.0, 0.0, 1.0], RED] {
                        unsafe { texture.context.ClearRenderTargetView(&texture.view, &color) };
                        unsafe { texture.context.Flush() };
                    }
                    texture.release();
                    std::thread::yield_now();
                }
            });
            let mut pixels = Vec::new();
            for _ in 0..300 {
                pixels.push(window.draw(&[&shared])[0]);
            }
            stop.store(true, Ordering::Relaxed);
            assert!(pixels.iter().all(|pixel| *pixel == RED_PIXEL), "{pixels:?}");
        });
    }
}
