use super::*;
use std::{os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, time::Duration};
use winapi::um::synchapi::{CreateEventW, WaitForSingleObject};
use winapi::shared::{dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM, dxgitype::DXGI_SAMPLE_DESC};

/// Owned by the display's decode thread. The Flutter renderer takes its own
/// COM reference and copies the texture before the next update can begin.
pub struct DesktopCanvas {
    texture: ComPtr<ID3D11Texture2D>,
    back: ComPtr<ID3D11Texture2D>,
    device: ComPtr<ID3D11Device>,
    context: ComPtr<ID3D11DeviceContext>,
    width: usize,
    height: usize,
    tile: Vec<u8>,
    dirty: Vec<[usize; 4]>,
    published: bool,
    event: Option<(ComPtr<IDXGIDevice2>, OwnedHandle)>,
    query: Option<ComPtr<ID3D11Query>>,
}

impl DesktopCanvas {
    pub fn texture(&self) -> *mut c_void { self.texture.0.cast() }

    pub fn new(luid: i64, width: usize, height: usize) -> io::Result<Self> {
        if width == 0 || height == 0 || width.checked_mul(height).is_none_or(|n| n > 3840 * 2160) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        unsafe {
            let mut factory = ptr::null_mut();
            wrap_hresult(CreateDXGIFactory1(&IID_IDXGIFactory1, &mut factory))?;
            let factory = ComPtr(factory.cast::<IDXGIFactory1>());
            for index in 0.. {
                let mut adapter = ptr::null_mut();
                wrap_hresult((*factory.0).EnumAdapters1(index, &mut adapter))?;
                let adapter = ComPtr(adapter);
                let mut desc = mem::zeroed();
                wrap_hresult((*adapter.0).GetDesc1(&mut desc))?;
                let id = (i64::from(desc.AdapterLuid.HighPart) << 32) | i64::from(desc.AdapterLuid.LowPart);
                if id != luid { continue; }
                let (mut dev, mut ctx) = (ptr::null_mut(), ptr::null_mut());
                wrap_hresult(D3D11CreateDevice(adapter.0.cast(), D3D_DRIVER_TYPE_UNKNOWN, ptr::null_mut(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, ptr::null(), 0, D3D11_SDK_VERSION,
                    &mut dev, ptr::null_mut(), &mut ctx))?;
                return Self::with_device(ComPtr(dev), ComPtr(ctx), width, height);
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }

    unsafe fn with_device(device: ComPtr<ID3D11Device>, context: ComPtr<ID3D11DeviceContext>, width: usize, height: usize) -> io::Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width as _, Height: height as _, MipLevels: 1, ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
            CPUAccessFlags: 0, MiscFlags: D3D11_RESOURCE_MISC_SHARED,
        };
        let mut texture = ptr::null_mut();
        wrap_hresult((*device.0).CreateTexture2D(&desc, ptr::null(), &mut texture))?;
        let texture = ComPtr(texture);
        let mut back = ptr::null_mut();
        wrap_hresult((*device.0).CreateTexture2D(&desc, ptr::null(), &mut back))?;
        let mut dxgi: *mut IDXGIDevice2 = ptr::null_mut();
        let event = if (*device.0).QueryInterface(&IID_IDXGIDevice2, &mut dxgi as *mut _ as _) >= 0 {
            let dxgi = ComPtr(dxgi);
            let handle = CreateEventW(ptr::null_mut(), FALSE, FALSE, ptr::null());
            (!handle.is_null()).then(|| (dxgi, OwnedHandle::from_raw_handle(handle.cast())))
        } else { None };
        Ok(Self { texture, back: ComPtr(back), device, context, width, height, tile: Vec::new(),
            dirty: Vec::new(), published: false, event, query: None })
    }

    unsafe fn prepare_back(&mut self, full_upload: bool) -> io::Result<()> {
        if full_upload { return Ok(()); }
        if !self.published { return Err(io::Error::new(io::ErrorKind::InvalidData, "canvas requires a full first frame")); }
        for &[x,y,r,b] in &self.dirty {
            self.copy_region([x,y,r,b], [x,y]);
        }
        Ok(())
    }

    unsafe fn copy_region(&self, [x,y,r,b]: [usize;4], [tx,ty]: [usize;2]) {
        let area = D3D11_BOX { left:x as _, top:y as _, right:r as _, bottom:b as _, front:0, back:1 };
        (*self.context.0).CopySubresourceRegion(self.back.0.cast(), 0, tx as _, ty as _, 0, self.texture.0.cast(), 0, &area);
    }

    unsafe fn publish(&mut self) -> io::Result<*mut c_void> {
        self.publish_with_timeout(1000)
    }

    unsafe fn publish_with_timeout(&mut self, timeout_ms: u32) -> io::Result<*mut c_void> {
        let ctx = &*self.context.0;
        ctx.Flush();
        let signaled = if let Some((dxgi, event)) = &self.event {
            if (*dxgi.0).EnqueueSetEvent(event.as_raw_handle().cast()) >= 0 {
                if WaitForSingleObject(event.as_raw_handle().cast(), timeout_ms) != winapi::um::winbase::WAIT_OBJECT_0 {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                true
            } else { self.event = None; false }
        } else { false };
        if !signaled {
            if self.query.is_none() {
                let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
                let mut query = ptr::null_mut();
                wrap_hresult((*self.device.0).CreateQuery(&desc, &mut query))?;
                self.query = Some(ComPtr(query));
            }
            let query = self.query.as_ref().ok_or(io::ErrorKind::NotConnected)?.0.cast();
            ctx.End(query);
            ctx.Flush();
            let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms.into());
            loop {
                let hr = ctx.GetData(query, ptr::null_mut(), 0, D3D11_ASYNC_GETDATA_DONOTFLUSH);
                if hr == S_OK { break; }
                if hr != S_FALSE { return Err(io::Error::from_raw_os_error(hr)); }
                if std::time::Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        wrap_hresult((*self.device.0).GetDeviceRemovedReason())?;
        mem::swap(&mut self.texture, &mut self.back);
        self.published = true;
        Ok(self.texture())
    }

    pub fn copy_tiles(&mut self, copies: &[([usize; 4], [usize; 2])]) -> io::Result<*mut c_void> {
        const EDGE: usize = 128;
        const LIMIT: usize = 8;
        if copies.is_empty() || copies.len() > LIMIT { return Err(io::ErrorKind::InvalidInput.into()); }
        for &([x, y, right, bottom], [tx, ty]) in copies {
            if x >= right || y >= bottom || right > self.width || bottom > self.height
                || right - x > EDGE || bottom - y > EDGE
                || tx > self.width - (right - x) || ty > self.height - (bottom - y) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        unsafe {
            self.prepare_back(false)?;
            self.dirty.clear();
            for &(area @ [x,y,r,b], dest @ [tx,ty]) in copies {
                self.copy_region(area, dest);
                self.dirty.push([tx,ty,tx+(r-x),ty+(b-y)]);
            }
            self.publish()
        }
    }

    pub fn upload(&mut self, rgba: &[u8], regions: &[[usize; 4]]) -> io::Result<*mut c_void> {
        if rgba.len() != self.width * self.height * 4 { return Err(io::ErrorKind::InvalidInput.into()); }
        if regions.is_empty() && self.published { return Ok(self.texture()); }
        unsafe { self.prepare_back(regions == [[0,0,self.width,self.height]])?; }
        for &[left,top,right,bottom] in regions {
            if left >= right || top >= bottom || right > self.width || bottom > self.height {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            // Bound scratch even when initializing an entire 4K surface. libyuv
            // selects the platform SIMD shuffle, and UpdateSubresource consumes it here.
            let width = right - left;
            for y in (top..bottom).step_by(128) {
                let height = (bottom - y).min(128);
                self.tile.resize(width * height * 4, 0);
                let offset = (y * self.width + left) * 4;
                unsafe {
                    if crate::common::ABGRToARGB(rgba[offset..].as_ptr(), (self.width*4) as _,
                        self.tile.as_mut_ptr(), (width*4) as _, width as _, height as _) != 0 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    let area = D3D11_BOX { left: left as _, right: right as _, top: y as _, bottom: (y+height) as _, front: 0, back: 1 };
                    (*self.context.0).UpdateSubresource(self.back.0.cast(), 0, &area,
                        self.tile.as_ptr().cast(), (width*4) as _, 0);
                }
            }
        }
        self.dirty.clear();
        self.dirty.extend_from_slice(regions);
        unsafe { self.publish() }
    }
}

/// Scratch surfaces on the decoder's device. An optional preview must never
/// change the decoder's output texture or any codec reference surface.
#[derive(Default)]
pub struct PreviewCanvas(Option<DesktopCanvas>, Option<ComPtr<ID3D11Texture2D>>);

impl PreviewCanvas {
    pub fn original(&self) -> Option<*mut c_void> { self.1.as_ref().map(|p| p.0.cast()) }
    pub fn release_original(&mut self) { self.1 = None; }

    /// # Safety
    /// source must be a live D3D11 texture on this decode thread. No decoder
    /// calls may overlap the copy. No borrowed texture survives this call.
    pub unsafe fn overlay(&mut self, source: *mut c_void, [w,h]: [usize;2],
        [x,y,tw,th]: [usize;4], rgba: &[u8]) -> io::Result<*mut c_void> {
        let source = source.cast::<ID3D11Texture2D>();
        if source.is_null() || tw == 0 || th == 0 || tw > 128 || th > 128
            || w > 8192 || h > 8192 || w*h > 3840*2160 || tw > w || th > h
            || x > w-tw || y > h-th || rgba.len() != tw*th*4 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut desc = mem::zeroed();
        (*source).GetDesc(&mut desc);
        if desc.Width as usize != w || desc.Height as usize != h || desc.MipLevels != 1
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count != 1 || desc.ArraySize != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut dev = ptr::null_mut();
        (*source).GetDevice(&mut dev);
        if dev.is_null() { return Err(io::ErrorKind::NotConnected.into()); }
        let device = ComPtr(dev);
        if self.0.as_ref().is_none_or(|c| c.device.0 != dev || c.width != w || c.height != h) {
            let mut ctx = ptr::null_mut();
            (*dev).GetImmediateContext(&mut ctx);
            if ctx.is_null() { return Err(io::ErrorKind::NotConnected.into()); }
            self.0 = Some(DesktopCanvas::with_device(device, ComPtr(ctx), w, h)?);
        }
        let c = self.0.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        c.tile.resize(rgba.len(), 0);
        if crate::common::ABGRToARGB(rgba.as_ptr(), (tw*4) as _, c.tile.as_mut_ptr(),
            (tw*4) as _, tw as _, th as _) != 0 { return Err(io::ErrorKind::InvalidData.into()); }
        let area = D3D11_BOX { left:x as _, top:y as _, right:(x+tw) as _, bottom:(y+th) as _, front:0, back:1 };
        (*c.context.0).CopyResource(c.back.0.cast(), source.cast());
        (*c.context.0).UpdateSubresource(c.back.0.cast(), 0, &area, c.tile.as_ptr().cast(), (tw*4) as _, 0);
        let result = c.publish_with_timeout(4);
        // Never reuse a timed-out event for a different GPU submission.
        if result.is_err() {
            self.0 = None;
        } else {
            (*source).AddRef();
            self.1 = Some(ComPtr(source));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "hwcodec")]
    #[test]
    fn second_device_reads_successive_canvas_surfaces() {
        use super::super::gpu_video_tests::read_shared_bgra;
        unsafe {
            let (mut dev, mut ctx) = (ptr::null_mut(), ptr::null_mut());
            wrap_hresult(D3D11CreateDevice(ptr::null_mut(), winapi::um::d3dcommon::D3D_DRIVER_TYPE_WARP,
                ptr::null_mut(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, ptr::null(), 0, D3D11_SDK_VERSION,
                &mut dev, ptr::null_mut(), &mut ctx)).unwrap();
            let mut canvas = DesktopCanvas::with_device(ComPtr(dev), ComPtr(ctx), 2, 1).unwrap();
            let initial = canvas.upload(&[1;8], &[[0,0,2,1]]).unwrap();
            let mut preview = PreviewCanvas::default();
            let aux = preview.overlay(initial, [2,1], [1,0,1,1], &[2,3,4,5]).unwrap();
            assert_eq!(read_shared_bgra(aux.cast()).2, [1,1,1,1,4,3,2,5]);
            assert!(preview.overlay(initial, [3,1], [1,0,1,1], &[2,3,4,5]).is_err());
            assert_eq!(read_shared_bgra(initial.cast()).2, [1;8]);
            let edited = canvas.upload(&[1,1,1,1,2,3,4,5], &[[1,0,2,1]]).unwrap();
            assert_ne!(initial, edited, "published texture was overwritten");
            assert_eq!(read_shared_bgra(initial.cast()).2, [1;8]);
            assert_eq!(read_shared_bgra(edited.cast()).2, [1,1,1,1,4,3,2,5]);
            let copied = canvas.copy_tiles(&[([1,0,2,1],[0,0])]).unwrap();
            assert_ne!(edited, copied);
            assert_eq!(read_shared_bgra(copied.cast()).2, [4,3,2,5,4,3,2,5]);
            assert_eq!(read_shared_bgra(edited.cast()).2, [1,1,1,1,4,3,2,5]);
        }
    }
    #[test]
    fn partial_upload_keeps_other_gpu_pixels_and_color_channels() {
        unsafe {
            let (mut dev, mut ctx) = (ptr::null_mut(), ptr::null_mut());
            wrap_hresult(D3D11CreateDevice(ptr::null_mut(), winapi::um::d3dcommon::D3D_DRIVER_TYPE_WARP,
                ptr::null_mut(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, ptr::null(), 0, D3D11_SDK_VERSION,
                &mut dev, ptr::null_mut(), &mut ctx)).unwrap();
            let mut canvas = DesktopCanvas::with_device(ComPtr(dev), ComPtr(ctx), 3, 2).unwrap();
            let initial = [123;24];
            canvas.upload(&initial, &[[0,0,3,2]]).unwrap();
            let mut changed = [9;24];
            changed[16..20].copy_from_slice(&[10,20,30,40]);
            canvas.upload(&changed, &[[1,1,2,2]]).unwrap();
            // A cycle must read both sources from the original texture.
            canvas.copy_tiles(&[([1,1,2,2], [0,0]), ([0,0,1,1], [1,1])]).unwrap();
            let mut desc = mem::zeroed();
            (*canvas.texture.0).GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            let mut staging = ptr::null_mut();
            wrap_hresult((*dev).CreateTexture2D(&desc,ptr::null(),&mut staging)).unwrap();
            let staging = ComPtr(staging);
            (*ctx).CopyResource(staging.0.cast(), canvas.texture.0.cast());
            let mut mapped = mem::zeroed();
            wrap_hresult((*ctx).Map(staging.0.cast(),0,D3D11_MAP_READ,0,&mut mapped)).unwrap();
            let first = slice::from_raw_parts(mapped.pData.cast::<u8>(), 12);
            let second = slice::from_raw_parts(mapped.pData.cast::<u8>().add(mapped.RowPitch as usize), 12);
            assert_eq!(first, &[30,20,10,40,123,123,123,123,123,123,123,123]);
            assert_eq!(second, &[123;12]);
            (*ctx).Unmap(staging.0.cast(),0);
        }
    }
}
