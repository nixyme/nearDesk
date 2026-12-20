use super::{ComPtr, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use crate::EncodeInput;
use std::{ffi::c_void, io, ptr};
use winapi::um::d3d11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT};

mod interaction;
pub use interaction::InteractionReadback;

// Desktop-duplication resources may be reused after ReleaseFrame. Keep an
// owned GPU copy for idle refinement; retaining the original COM pointer alone
// does not preserve its pixels.
pub struct CachedTexture {
    texture: ComPtr<ID3D11Texture2D>,
    device: ComPtr<ID3D11Device>,
    context: ComPtr<ID3D11DeviceContext>,
    size: (u32, u32),
    rotation: usize,
}

impl Default for CachedTexture {
    fn default() -> Self {
        Self {
            texture: ComPtr(ptr::null_mut()),
            device: ComPtr(ptr::null_mut()),
            context: ComPtr(ptr::null_mut()),
            size: (0, 0),
            rotation: 0,
        }
    }
}

impl CachedTexture {
    /// # Safety
    /// `source` must be a live ID3D11Texture2D on the capture thread, owned by
    /// the current acquired frame until this call returns.
    pub unsafe fn update(&mut self, source: *mut c_void, rotation: usize) -> io::Result<()> {
        if source.is_null() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let source = source as *mut ID3D11Texture2D;
        let mut desc: D3D11_TEXTURE2D_DESC = std::mem::zeroed();
        (*source).GetDesc(&mut desc);
        if self.texture.is_null() || self.size != (desc.Width, desc.Height) {
            let mut device = ptr::null_mut();
            (*source).GetDevice(&mut device);
            let device = ComPtr(device);
            if device.is_null() {
                return Err(io::ErrorKind::NotConnected.into());
            }
            let mut context = ptr::null_mut();
            (*device.0).GetImmediateContext(&mut context);
            let context = ComPtr(context);
            if context.is_null() {
                return Err(io::ErrorKind::NotConnected.into());
            }
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.CPUAccessFlags = 0;
            desc.MiscFlags = 0;
            let mut texture = ptr::null_mut();
            let result = (*device.0).CreateTexture2D(&desc, ptr::null(), &mut texture);
            let texture = ComPtr(texture);
            if result < 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            if texture.is_null() {
                return Err(io::ErrorKind::NotConnected.into());
            }
            self.size = (desc.Width, desc.Height);
            self.texture = texture;
            self.device = device;
            self.context = context;
        }
        (*self.context.0).CopyResource(self.texture.0 as _, source as _);
        self.rotation = rotation;
        let result = (*self.device.0).GetDeviceRemovedReason();
        if result < 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Ok(())
    }

    /// Read the final unrotated BGRA capture once for a lossless desktop repair.
    /// The mapped rows are borrowed only while the staging resource is live.
    pub fn with_bgra<T>(&self, size: (usize, usize), read: impl FnOnce(&[u8], usize) -> T) -> io::Result<T> {
        use winapi::{shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM, um::d3d11::*};
        if self.texture.is_null() || self.rotation != 0
            || (self.size.0 as usize, self.size.1 as usize) != size {
            return Err(io::ErrorKind::Unsupported.into());
        }
        unsafe {
            let mut desc: D3D11_TEXTURE2D_DESC = std::mem::zeroed();
            (*self.texture.0).GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count != 1 {
                return Err(io::ErrorKind::Unsupported.into());
            }
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            desc.MiscFlags = 0;
            let mut staging = ptr::null_mut();
            super::wrap_hresult((*self.device.0).CreateTexture2D(&desc, ptr::null(), &mut staging))?;
            let staging = ComPtr(staging);
            (*self.context.0).CopyResource(staging.0 as _, self.texture.0 as _);
            read_staged_bgra(&self.context, &staging, size, read)
        }
    }

    pub fn input(&self) -> Option<EncodeInput<'_>> {
        if self.texture.is_null() {
            None
        } else {
            Some(EncodeInput::Texture((
                self.texture.0 as *mut c_void,
                self.rotation,
            )))
        }
    }
}

// Shared by CPU capture (re-map the retained staging texture) and GPU
// capture (one readback from the owned texture). Never retain the mapped rows.
pub(super) fn read_staged_bgra<T>(
    context: &ComPtr<ID3D11DeviceContext>,
    staging: &ComPtr<ID3D11Texture2D>,
    size: (usize, usize),
    read: impl FnOnce(&[u8], usize) -> T,
) -> io::Result<T> {
    map_staged_bgra(context, staging, size, 0, read)
}

fn map_staged_bgra<T>(
    context: &ComPtr<ID3D11DeviceContext>,
    staging: &ComPtr<ID3D11Texture2D>,
    size: (usize, usize),
    flags: u32,
    read: impl FnOnce(&[u8], usize) -> T,
) -> io::Result<T> {
    use winapi::{shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM, um::d3d11::*};
    struct Mapping<'a> {
        context: &'a ComPtr<ID3D11DeviceContext>,
        staging: &'a ComPtr<ID3D11Texture2D>,
    }
    impl Drop for Mapping<'_> {
        fn drop(&mut self) {
            unsafe { (*self.context.0).Unmap(self.staging.0 as _, 0) }
        }
    }
    if context.is_null() || staging.is_null() {
        return Err(io::ErrorKind::NotConnected.into());
    }
    unsafe {
        let mut desc = std::mem::zeroed();
        (*staging.0).GetDesc(&mut desc);
        if (desc.Width as usize, desc.Height as usize) != size
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count != 1 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut mapped = std::mem::zeroed();
        let result = (*context.0).Map(staging.0 as _, 0, D3D11_MAP_READ, flags, &mut mapped);
        if result == winapi::shared::winerror::DXGI_ERROR_WAS_STILL_DRAWING {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        super::wrap_hresult(result)?;
        let _mapping = Mapping { context, staging };
        let pitch = mapped.RowPitch as usize;
        let len = pitch.checked_mul(size.1).filter(|&n| n <= isize::MAX as usize)
            .ok_or(io::ErrorKind::InvalidData)?;
        if mapped.pData.is_null() || pitch < size.0 * 4 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(read(std::slice::from_raw_parts(mapped.pData.cast(), len), pitch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winapi::{
        shared::{dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM, dxgitype::DXGI_SAMPLE_DESC},
        um::{d3d11::*, d3dcommon::D3D_DRIVER_TYPE_WARP},
    };

    fn warp_device() -> (ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>) {
        unsafe {
            let mut device = ptr::null_mut();
            let mut context = ptr::null_mut();
            assert!(
                D3D11CreateDevice(
                    ptr::null_mut(),
                    D3D_DRIVER_TYPE_WARP,
                    ptr::null_mut(),
                    0,
                    ptr::null(),
                    0,
                    D3D11_SDK_VERSION,
                    &mut device,
                    ptr::null_mut(),
                    &mut context
                ) >= 0
            );
            (ComPtr(device), ComPtr(context))
        }
    }

    #[test]
    fn cached_pixels_survive_source_overwrite_and_release() {
        unsafe {
            let (device, context) = warp_device();
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 2,
                Height: 2,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let original: [u8; 16] = [
                8, 32, 64, 255, 16, 48, 96, 255, 24, 80, 128, 255, 32, 96, 160, 255,
            ];
            let initial = D3D11_SUBRESOURCE_DATA {
                pSysMem: original.as_ptr() as _,
                SysMemPitch: 8,
                SysMemSlicePitch: 16,
            };
            let mut source = ptr::null_mut();
            assert!((*device.0).CreateTexture2D(&desc, &initial, &mut source) >= 0);
            let source = ComPtr(source);
            let mut readback = ptr::null_mut();
            let mut cpu = desc;
            cpu.Usage = D3D11_USAGE_STAGING;
            cpu.BindFlags = 0;
            cpu.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            assert!((*device.0).CreateTexture2D(&cpu, ptr::null(), &mut readback) >= 0);
            let readback = ComPtr(readback);
            (*context.0).CopyResource(readback.0.cast(), source.0.cast());
            let mut cache = CachedTexture::default();
            cache.update(source.0 as _, 0).unwrap();
            let replacement = [255u8; 16];
            (*context.0).UpdateSubresource(
                source.0 as _,
                0,
                ptr::null(),
                replacement.as_ptr() as _,
                8,
                16,
            );
            drop(source);

            assert!(cache.with_bgra((1, 2), |_, _| ()).is_err());
            assert!(read_staged_bgra(&context, &readback, (1, 2), |_, _| ()).is_err());
            let check = |bytes: &[u8], pitch: usize| {
                for row in 0..2 {
                    assert_eq!(&bytes[row*pitch..row*pitch+8], &original[row*8..row*8+8]);
                }
            };
            for _ in 0..2 {
                cache.with_bgra((2, 2), check).unwrap();
                read_staged_bgra(&context, &readback, (2, 2), check).unwrap();
            }
        }
    }

    #[test]
    fn interaction_compares_cropped_gpu_rows_once_and_ignores_changes_outside() {
        unsafe {
            let (device, context) = warp_device();
            let mut desc: D3D11_TEXTURE2D_DESC = std::mem::zeroed();
            desc.Width = 129;
            desc.Height = 3;
            desc.MipLevels = 1;
            desc.ArraySize = 1;
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            desc.SampleDesc.Count = 1;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
            let mut source = ptr::null_mut();
            assert!((*device.0).CreateTexture2D(&desc, ptr::null(), &mut source) >= 0);
            let source = ComPtr(source);
            let mut pixels = [0u32; 129 * 3];
            let mut cache = CachedTexture::default();
            let mut preview = InteractionReadback::default();
            let upload = |pixels: &[u32]| {
                (*context.0).UpdateSubresource(source.0.cast(), 0, ptr::null(), pixels.as_ptr().cast(), 129 * 4, 0);
            };
            upload(&pixels);
            cache.update(source.0.cast(), 0).unwrap();
            let size = (129, 3);
            let crop = (128, 1, 1, 2);
            assert!(preview.queue(&cache, source.0.cast(), 90, size, crop).is_err());
            assert!(preview.queue(&cache, source.0.cast(), 0, size, (1, 1, 129, 2)).is_err());
            assert!(preview.queue(&cache, source.0.cast(), 0, size, (128, 1, 2, 2)).is_err());
            pixels[0] = 123;
            upload(&pixels);
            preview.queue(&cache, source.0.cast(), 0, size, crop).unwrap();
            cache.update(source.0.cast(), 0).unwrap();
            // Test-only fence on the same immediate context. The live path can
            // skip this tile if the GPU is still working when encoding finishes.
            cache.with_bgra(size, |_, _| ()).unwrap();
            assert!(preview.try_changed(|_, _| ()).is_none());
            pixels[129 * 2 + 128] = 0x11223344;
            upload(&pixels);
            preview.queue(&cache, source.0.cast(), 0, size, crop).unwrap();
            cache.update(source.0.cast(), 0).unwrap();
            drop(source);
            cache.with_bgra(size, |_, _| ()).unwrap();
            assert_eq!(preview.try_changed(|data, pitch| {
                assert_eq!(&data[..4], &[0u8; 4]);
                data[pitch..pitch + 4].to_vec()
            }).unwrap(), 0x11223344u32.to_le_bytes());
            assert!(preview.try_changed(|_, _| ()).is_none());
        }
    }
}
