//! Queue just the previous and current crops while the duplication frame is live.
//! Both copies precede encoding. There is no GPU fence or wait in the send path.
use super::{map_staged_bgra, CachedTexture, ComPtr};
use std::{ffi::c_void, io, ptr};
use winapi::{shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM, um::d3d11::*};

pub struct InteractionReadback {
    context: ComPtr<ID3D11DeviceContext>,
    staging: ComPtr<ID3D11Texture2D>,
    size: (usize, usize),
    pending: bool,
}

impl Default for InteractionReadback {
    fn default() -> Self {
        Self {
            context: ComPtr(ptr::null_mut()),
            staging: ComPtr(ptr::null_mut()),
            size: (0, 0),
            pending: false,
        }
    }
}

impl InteractionReadback {
    /// # Safety
    /// `source` is the current acquired ID3D11Texture2D on the capture thread.
    /// Call before replacing `previous`. Neither source is retained after return.
    pub unsafe fn queue(
        &mut self,
        previous: &CachedTexture,
        source: *mut c_void,
        rotation: usize,
        surface: (usize, usize),
        crop: (usize, usize, usize, usize),
    ) -> io::Result<()> {
        self.pending = false;
        let (x, y, w, h) = crop;
        if source.is_null()
            || previous.texture.is_null()
            || previous.rotation != 0
            || rotation != 0
            || surface != (previous.size.0 as usize, previous.size.1 as usize)
            || !(1..=128).contains(&w)
            || !(1..=128).contains(&h)
            || x.checked_add(w).is_none_or(|end| end > surface.0)
            || y.checked_add(h).is_none_or(|end| end > surface.1)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let source = source.cast::<ID3D11Texture2D>();
        let mut device = ptr::null_mut();
        (*source).GetDevice(&mut device);
        let device = ComPtr(device);
        if device.is_null() || device.0 != previous.device.0 {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let mut desc: D3D11_TEXTURE2D_DESC = std::mem::zeroed();
        for texture in [previous.texture.0, source] {
            (*texture).GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                || desc.SampleDesc.Count != 1
                || desc.ArraySize != 1
                || desc.MipLevels != 1
                || (desc.Width, desc.Height) != previous.size
            {
                return Err(io::ErrorKind::Unsupported.into());
            }
        }
        if self.context.0 != previous.context.0 || self.size != (w, h) {
            desc.Width = w as u32;
            desc.Height = (2 * h) as u32;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            desc.MiscFlags = 0;
            let mut staging = ptr::null_mut();
            super::super::wrap_hresult((*device.0).CreateTexture2D(
                &desc,
                ptr::null(),
                &mut staging,
            ))?;
            let staging = ComPtr(staging);
            if staging.is_null() {
                return Err(io::ErrorKind::NotConnected.into());
            }
            (*previous.context.0).AddRef();
            self.context = ComPtr(previous.context.0);
            self.staging = staging;
            self.size = (w, h);
        }
        let region = D3D11_BOX {
            left: x as _,
            top: y as _,
            front: 0,
            right: (x + w) as _,
            bottom: (y + h) as _,
            back: 1,
        };
        for (top, texture) in [(0, previous.texture.0), (h, source)] {
            (*self.context.0).CopySubresourceRegion(
                self.staging.0.cast(),
                0,
                0,
                top as _,
                0,
                texture.cast(),
                0,
                &region,
            );
        }
        self.pending = true;
        Ok(())
    }

    /// Consume at most once. Busy GPU, unchanged pixels and missing crops all
    /// mean no preview. Never retain stale pixels for a later video frame.
    pub fn try_changed<T>(&mut self, read: impl FnOnce(&[u8], usize) -> T) -> Option<T> {
        if !std::mem::take(&mut self.pending) {
            return None;
        }
        let (w, h) = self.size;
        map_staged_bgra(
            &self.context,
            &self.staging,
            (w, 2 * h),
            D3D11_MAP_FLAG_DO_NOT_WAIT,
            |data, pitch| {
                let (previous, current) = data.split_at(pitch * h);
                previous
                    .chunks_exact(pitch)
                    .zip(current.chunks_exact(pitch))
                    .any(|(old, new)| old[..4 * w] != new[..4 * w])
                    .then(|| read(current, pitch))
            },
        )
        .ok()
        .flatten()
    }
}
