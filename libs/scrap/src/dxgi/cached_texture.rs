use super::{ComPtr, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use crate::EncodeInput;
use std::{ffi::c_void, io, ptr};
use winapi::um::d3d11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT};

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

#[cfg(test)]
mod tests {
    use super::*;
    use winapi::{
        shared::{dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM, dxgitype::DXGI_SAMPLE_DESC},
        um::{d3d11::*, d3dcommon::D3D_DRIVER_TYPE_WARP},
    };

    #[test]
    fn cached_pixels_survive_source_overwrite_and_release() {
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
            let device = ComPtr(device);
            let context = ComPtr(context);
            let mut desc = D3D11_TEXTURE2D_DESC {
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

            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            let mut staging = ptr::null_mut();
            assert!((*device.0).CreateTexture2D(&desc, ptr::null(), &mut staging) >= 0);
            let staging = ComPtr(staging);
            let Some(EncodeInput::Texture((texture, rotation))) = cache.input() else {
                panic!("missing cached texture");
            };
            assert_eq!(rotation, 0);
            (*context.0).CopyResource(staging.0 as _, texture as _);
            let mut mapped: D3D11_MAPPED_SUBRESOURCE = std::mem::zeroed();
            assert!((*context.0).Map(staging.0 as _, 0, D3D11_MAP_READ, 0, &mut mapped) >= 0);
            for row in 0..2 {
                let bytes = std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(row * mapped.RowPitch as usize),
                    8,
                );
                assert_eq!(bytes, &original[row * 8..row * 8 + 8]);
            }
            (*context.0).Unmap(staging.0 as _, 0);
        }
    }
}
