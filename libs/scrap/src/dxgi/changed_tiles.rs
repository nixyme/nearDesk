use super::*;
use std::sync::OnceLock;
use winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM;
use winapi::um::{d3dcommon::ID3DBlob, d3dcompiler::D3DCompile};

const EDGE: usize = 128;

#[cfg(feature = "vram")]
pub(crate) fn prepare_comparison() -> bool {
    unsafe { shader_code().is_ok() }
}

/// Both decoder-owned textures are complete and live until the comparison
/// returns. Use the candidate device so the original pipeline is untouched.
#[cfg(feature = "vram")]
pub(crate) unsafe fn same_picture(original: *mut c_void, candidate: *mut c_void) -> io::Result<bool> {
    let original = original.cast::<ID3D11Texture2D>();
    let candidate = candidate.cast::<ID3D11Texture2D>();
    if original.is_null() || candidate.is_null() { return Ok(false); }
    let (mut a, mut b) = (mem::zeroed(), mem::zeroed());
    (*original).GetDesc(&mut a);
    (*candidate).GetDesc(&mut b);
    if a.Width != b.Width || a.Height != b.Height || a.Format != b.Format
        || [a,b].iter().any(|d| d.SampleDesc.Count != 1 || d.MipLevels != 1 || d.ArraySize != 1)
    { return Ok(false); }
    let mut device = ptr::null_mut();
    (*candidate).GetDevice(&mut device);
    let device = ComPtr(device);
    if device.is_null() { return Ok(false); }
    let mut context = ptr::null_mut();
    (*device.0).GetImmediateContext(&mut context);
    let context = ComPtr(context);
    if context.is_null() { return Ok(false); }
    let mut resource: *mut IDXGIResource = ptr::null_mut();
    wrap_hresult((*original).QueryInterface(&IID_IDXGIResource, &mut resource as *mut _ as _))?;
    let resource = ComPtr(resource);
    let mut handle = ptr::null_mut();
    wrap_hresult((*resource.0).GetSharedHandle(&mut handle))?;
    let mut shared: *mut ID3D11Texture2D = ptr::null_mut();
    wrap_hresult((*device.0).OpenSharedResource(handle, &IID_ID3D11Texture2D, &mut shared as *mut _ as _))?;
    let shared = ComPtr(shared);
    let mut filter = ChangedTiles::new(device.0, candidate)?;
    let mut regions = crate::CaptureRegions { sequence: 1, rects: None };
    filter.filter(context.0, shared.0, &mut regions)?;
    regions.sequence = 2;
    filter.compare(context.0, candidate, &mut regions, true)?;
    Ok(regions.rects.is_some_and(|v| v.is_empty()) && (*device.0).GetDeviceRemovedReason() >= 0)
}

pub(super) struct ChangedTiles {
    shader: ComPtr<ID3D11ComputeShader>,
    previous: ComPtr<ID3D11Texture2D>,
    current: ComPtr<ID3D11Texture2D>,
    views: [ComPtr<ID3D11ShaderResourceView>; 3],
    candidates: ComPtr<ID3D11Buffer>,
    flags: ComPtr<ID3D11Buffer>,
    output: ComPtr<ID3D11UnorderedAccessView>,
    readback: ComPtr<ID3D11Buffer>,
    size: (usize, usize),
    mask: Vec<bool>,
    indices: Vec<u32>,
    sequence: u64,
}

unsafe fn shader_code() -> io::Result<&'static [u8]> {
    static CODE: OnceLock<Result<Vec<u8>, i32>> = OnceLock::new();
    match CODE.get_or_init(|| {
        let hlsl = include_bytes!("changed_tiles.hlsl");
        let mut bytes: *mut ID3DBlob = ptr::null_mut();
        let hr = D3DCompile(hlsl.as_ptr().cast(), hlsl.len(), ptr::null(), ptr::null(),
            ptr::null_mut(), b"main\0".as_ptr().cast(), b"cs_5_0\0".as_ptr().cast(),
            0, 0, &mut bytes, ptr::null_mut());
        let bytes = ComPtr(bytes);
        if hr < 0 || bytes.is_null() { return Err(hr); }
        Ok(slice::from_raw_parts((*bytes.0).GetBufferPointer().cast::<u8>(), (*bytes.0).GetBufferSize()).to_vec())
    }) {
        Ok(bytes) => Ok(bytes),
        Err(hr) => Err(io::Error::from_raw_os_error(*hr)),
    }
}

impl ChangedTiles {
    pub(super) unsafe fn new(dev: *mut ID3D11Device, texture: *mut ID3D11Texture2D) -> io::Result<Self> {
        let mut desc = mem::zeroed();
        (*texture).GetDesc(&mut desc);
        let (width, height) = (desc.Width as usize, desc.Height as usize);
        if width == 0 || height == 0 || width * height > 3840 * 2160 || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let slots = width.div_ceil(EDGE) * height.div_ceil(EDGE);
        let mut shader = ptr::null_mut();
        let code = shader_code()?;
        wrap_hresult((*dev).CreateComputeShader(code.as_ptr().cast(), code.len(), ptr::null_mut(), &mut shader))?;
        let shader = ComPtr(shader);
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
        desc.MiscFlags = 0;
        desc.CPUAccessFlags = 0;
        let make_texture = || {
            let mut t = ptr::null_mut();
            wrap_hresult((*dev).CreateTexture2D(&desc, ptr::null(), &mut t))?;
            Ok::<_, io::Error>(ComPtr(t))
        };
        let previous = make_texture()?;
        let current = make_texture()?;
        let buffer = |bind, staging| {
            let desc = D3D11_BUFFER_DESC { ByteWidth: (slots * 4) as _, Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
                BindFlags: bind, CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ } else { 0 },
                MiscFlags: if staging { 0 } else { D3D11_RESOURCE_MISC_BUFFER_STRUCTURED }, StructureByteStride: if staging { 0 } else { 4 } };
            let mut raw = ptr::null_mut();
            wrap_hresult((*dev).CreateBuffer(&desc, ptr::null(), &mut raw))?;
            Ok::<_,io::Error>(ComPtr(raw))
        };
        let candidates = buffer(D3D11_BIND_SHADER_RESOURCE, false)?;
        let flags = buffer(D3D11_BIND_UNORDERED_ACCESS, false)?;
        let readback = buffer(0, true)?;
        let mut output = ptr::null_mut();
        wrap_hresult((*dev).CreateUnorderedAccessView(flags.0.cast(), ptr::null(), &mut output))?;
        let output = ComPtr(output);
        let srv = |resource| {
            let mut view = ptr::null_mut();
            wrap_hresult((*dev).CreateShaderResourceView(resource, ptr::null(), &mut view))?;
            Ok::<_,io::Error>(ComPtr(view))
        };
        let views = [srv(previous.0.cast())?, srv(current.0.cast())?, srv(candidates.0.cast())?];
        Ok(Self { shader, previous, current, views, candidates, flags, output, readback,
            size: (width, height), mask: vec![false; slots], indices: Vec::with_capacity(slots), sequence: 0 })
    }

    fn bounds(&self, index: u32) -> [usize; 4] {
        let columns = self.size.0.div_ceil(EDGE);
        let x = (index as usize % columns) * EDGE;
        let y = (index as usize / columns) * EDGE;
        [x, y, (x + EDGE).min(self.size.0), (y + EDGE).min(self.size.1)]
    }

    unsafe fn copy(context: *mut ID3D11DeviceContext, dst: *mut ID3D11Texture2D, src: *mut ID3D11Texture2D, [x,y,r,b]: [usize; 4]) {
        let area = D3D11_BOX { left: x as _, top: y as _, right: r as _, bottom: b as _, front: 0, back: 1 };
        (*context).CopySubresourceRegion(dst.cast(), 0, area.left, area.top, 0, src.cast(), 0, &area);
    }

    pub(super) unsafe fn filter(&mut self, ctx: *mut ID3D11DeviceContext, texture: *mut ID3D11Texture2D, regions: &mut crate::CaptureRegions) -> io::Result<()> {
        self.compare(ctx, texture, regions, false)
    }

    unsafe fn compare(&mut self, ctx: *mut ID3D11DeviceContext, texture: *mut ID3D11Texture2D, regions: &mut crate::CaptureRegions, bounded: bool) -> io::Result<()> {
        let previous = self.sequence;
        self.sequence = regions.sequence;
        if previous == 0 || previous != regions.sequence.wrapping_sub(1) {
            (*ctx).CopyResource(self.previous.0.cast(), texture.cast());
            regions.rects = None;
            return Ok(());
        }
        let columns = self.size.0.div_ceil(EDGE);
        self.mask.fill(regions.rects.is_none());
        if let Some(rects) = &regions.rects {
            for &[x,y,r,b] in rects {
                for row in y/EDGE..b.div_ceil(EDGE) {
                    self.mask[row*columns+x/EDGE..row*columns+r.div_ceil(EDGE)].fill(true);
                }
            }
        }
        self.indices.clear();
        self.indices.extend(self.mask.iter().enumerate().filter_map(|(i,&v)| v.then_some(i as u32)));
        // A handful of authoritative dirty tiles costs less to read directly than
        // synchronizing an additional GPU query. Keep the GPU comparison base current.
        if !bounded && self.indices.len() <= 4 {
            for &i in &self.indices { Self::copy(ctx, self.previous.0, texture, self.bounds(i)); }
            return Ok(());
        }
        if self.indices.len() * 2 >= self.mask.len() {
            (*ctx).CopyResource(self.current.0.cast(), texture.cast());
        } else {
            for &i in &self.indices { Self::copy(ctx, self.current.0, texture, self.bounds(i)); }
        }
        let bytes = D3D11_BOX { left: 0, top: 0, front: 0, right: (4*self.indices.len()) as _, bottom: 1, back: 1 };
        (*ctx).UpdateSubresource(self.candidates.0.cast(), 0, &bytes, self.indices.as_ptr().cast(), 0, 0);
        let srvs = [self.views[0].0, self.views[1].0, self.views[2].0];
        (*ctx).CSSetShader(self.shader.0, ptr::null(), 0);
        (*ctx).CSSetShaderResources(0, 3, srvs.as_ptr());
        (*ctx).CSSetUnorderedAccessViews(0, 1, &self.output.0, ptr::null());
        (*ctx).Dispatch(self.indices.len() as _, 1, 1);
        (*ctx).CSSetUnorderedAccessViews(0, 1, &ptr::null_mut(), ptr::null());
        (*ctx).CSSetShaderResources(0, 3, [ptr::null_mut(); 3].as_ptr());
        (*ctx).CSSetShader(ptr::null_mut(), ptr::null(), 0);
        (*ctx).CopySubresourceRegion(self.readback.0.cast(), 0, 0, 0, 0, self.flags.0.cast(), 0, &bytes);
        let mut mapped = mem::zeroed();
        if bounded {
            let start = std::time::Instant::now();
            (*ctx).Flush();
            loop {
                let hr = (*ctx).Map(self.readback.0.cast(), 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, &mut mapped);
                if hr != DXGI_ERROR_WAS_STILL_DRAWING { wrap_hresult(hr)?; break; }
                if start.elapsed() >= std::time::Duration::from_millis(4) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::yield_now();
            }
        } else {
            wrap_hresult((*ctx).Map(self.readback.0.cast(), 0, D3D11_MAP_READ, 0, &mut mapped))?;
        }
        let flags = slice::from_raw_parts(mapped.pData.cast::<u32>(), self.indices.len());
        let changed = regions.rects.get_or_insert_with(Vec::new);
        changed.clear();
        changed.extend(self.indices.iter().zip(flags).filter_map(|(&i,&f)| (f != 0).then(|| self.bounds(i))));
        (*ctx).Unmap(self.readback.0.cast(), 0);
        for &area in changed.iter() { Self::copy(ctx, self.previous.0, texture, area); }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winapi::um::d3dcommon::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};

    unsafe fn compare(adapter: *mut IDXGIAdapter, driver: D3D_DRIVER_TYPE) {
        let (mut device, mut ctx) = (ptr::null_mut(), ptr::null_mut());
        wrap_hresult(D3D11CreateDevice(adapter, driver, ptr::null_mut(), 0,
            ptr::null(), 0, D3D11_SDK_VERSION, &mut device, ptr::null_mut(), &mut ctx)).unwrap();
        let (device, ctx) = (ComPtr(device), ComPtr(ctx));
        let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
        desc.Width = 1025;
        desc.Height = 129;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.SampleDesc.Count = 1;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.Usage = D3D11_USAGE_DEFAULT;
        let mut texture = ptr::null_mut();
        let zero = vec![0u32; desc.Width as usize * desc.Height as usize];
        let initial = D3D11_SUBRESOURCE_DATA { pSysMem: zero.as_ptr().cast(), SysMemPitch: desc.Width * 4, SysMemSlicePitch: 0 };
        wrap_hresult((*device.0).CreateTexture2D(&desc, &initial, &mut texture)).unwrap();
        let texture = ComPtr(texture);
        let mut filter = ChangedTiles::new(device.0, texture.0).unwrap();
        let all = [0, 0, desc.Width as usize, desc.Height as usize];
        let mut regions = crate::CaptureRegions { sequence: 1, rects: Some(vec![all]) };
        filter.filter(ctx.0, texture.0, &mut regions).unwrap();
        assert!(regions.rects.is_none());
        // A one-LSB change in one channel, in the last partial tile on both axes.
        let area = D3D11_BOX { left: 1024, right: 1025, top: 128, bottom: 129, front: 0, back: 1 };
        (*ctx.0).UpdateSubresource(texture.0.cast(), 0, &area, (&1u32 as *const u32).cast(), 4, 0);
        regions.sequence = 2;
        regions.rects = Some(vec![all]);
        filter.filter(ctx.0, texture.0, &mut regions).unwrap();
        assert_eq!(regions.rects, Some(vec![[1024,128,1025,129]]));
        regions.sequence = 3;
        regions.rects = Some(vec![all]);
        filter.filter(ctx.0, texture.0, &mut regions).unwrap();
        assert_eq!(regions.rects, Some(Vec::new()));
        regions.sequence = 5;
        filter.filter(ctx.0, texture.0, &mut regions).unwrap();
        assert!(regions.rects.is_none());
    }

    #[test]
    fn exact_tiles_on_warp() { unsafe { compare(ptr::null_mut(), D3D_DRIVER_TYPE_WARP); } }

    #[cfg(feature = "vram")]
    #[test]
    fn cross_device_decoder_handoff_compares_every_channel() {
        unsafe fn picture(last: u32) -> ComPtr<ID3D11Texture2D> {
            let mut device = ptr::null_mut();
            wrap_hresult(D3D11CreateDevice(ptr::null_mut(), D3D_DRIVER_TYPE_WARP,
                ptr::null_mut(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, ptr::null(), 0,
                D3D11_SDK_VERSION, &mut device, ptr::null_mut(), ptr::null_mut())).unwrap();
            let device = ComPtr(device);
            let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
            desc.Width = 2;
            desc.Height = 1;
            desc.MipLevels = 1;
            desc.ArraySize = 1;
            desc.SampleDesc.Count = 1;
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
            desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED;
            let mut texture = ptr::null_mut();
            let pixels = [0u32, last];
            let initial = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: 8, SysMemSlicePitch: 0 };
            wrap_hresult((*device.0).CreateTexture2D(&desc, &initial, &mut texture)).unwrap();
            ComPtr(texture)
        }
        unsafe {
            let (a, b, c) = (picture(0), picture(0), picture(1));
            assert!(same_picture(a.0.cast(), b.0.cast()).unwrap());
            assert!(!same_picture(a.0.cast(), c.0.cast()).unwrap());
        }
    }

    #[test]
    #[ignore = "requires a physical D3D11 compute adapter"]
    fn exact_tiles_on_hardware() { unsafe { compare(ptr::null_mut(), D3D_DRIVER_TYPE_HARDWARE); } }

    // A hybrid laptop may capture on a different adapter than Windows' default.
    // Keep the default-adapter test separate so a failure there remains visible.
    #[test]
    #[ignore = "requires the physical adapter selected by NEARDESK_TEST_DXGI_INDEX"]
    fn exact_tiles_on_selected_adapter() {
        let index: u32 = std::env::var("NEARDESK_TEST_DXGI_INDEX").unwrap().parse().unwrap();
        unsafe {
            let mut factory = ptr::null_mut();
            wrap_hresult(CreateDXGIFactory1(&IID_IDXGIFactory1, &mut factory)).unwrap();
            let factory = ComPtr(factory.cast::<IDXGIFactory1>());
            let mut adapter = ptr::null_mut();
            wrap_hresult((*factory.0).EnumAdapters1(index, &mut adapter)).unwrap();
            let adapter = ComPtr(adapter);
            let mut desc = mem::zeroed();
            wrap_hresult((*adapter.0).GetDesc1(&mut desc)).unwrap();
            assert_eq!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE, 0);
            eprintln!("adapter index={} vendor={:04x}", index, desc.VendorId);
            compare(adapter.0.cast(), D3D_DRIVER_TYPE_UNKNOWN);
        }
    }
}
