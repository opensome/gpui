use crate::{DevicePixels, Size};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};

/// A Direct3D 11 texture that the app renders on its own device, such as a video frame,
/// and GPUI draws without copying it through main memory.
///
/// Create the texture on the adapter named by [`Window::gpu_specs`](crate::Window::gpu_specs),
/// as a single-sampled `DXGI_FORMAT_B8G8R8A8_UNORM` texture (or another UNORM RGB format) with
/// one mip level, `D3D11_BIND_SHADER_RESOURCE`, `D3D11_RESOURCE_MISC_SHARED_NTHANDLE` and
/// `D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX`. Its colors are sRGB-encoded and not premultiplied
/// by alpha, like those of an image.
///
/// Hold the texture's keyed mutex, with key 0, while writing to it. GPUI holds it while drawing,
/// and leaves the texture out of the frame if the app doesn't let go of it in time. Drawing also
/// waits for the adapter to finish the app's work on the texture, however long that takes, so
/// wait for that on the app's own thread, for example with a `D3D11_QUERY_EVENT` query, before
/// passing the texture to the window.
///
/// Render each frame into a texture that isn't on screen. The window's scene keeps an [`Arc`] to
/// every texture it shows: once the app has the only one, the texture is free.
///
/// Each window closes its side of the texture in the first frame it draws after the last
/// [`Arc`] is dropped. A texture that can't be drawn is logged once and left out. When the
/// adapter is reset, share new textures from a new device.
///
/// [`Arc`]: std::sync::Arc
#[derive(Debug)]
pub struct SharedTexture {
    handle: OwnedHandle,
    size: Size<DevicePixels>,
}

impl SharedTexture {
    /// Wraps the NT handle that `IDXGIResource1::CreateSharedHandle` returned, with read and
    /// write access, for a texture of the given size.
    pub fn new(handle: OwnedHandle, size: Size<DevicePixels>) -> Self {
        Self { handle, size }
    }

    /// The size of the texture.
    pub fn size(&self) -> Size<DevicePixels> {
        self.size
    }
}

impl AsHandle for SharedTexture {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }
}

impl PartialEq for SharedTexture {
    fn eq(&self, other: &Self) -> bool {
        self.handle.as_raw_handle() == other.handle.as_raw_handle()
    }
}

impl Eq for SharedTexture {}
