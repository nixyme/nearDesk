use super::*;
use std::sync::OnceLock;
use winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM;
use winapi::um::{d3dcommon::ID3DBlob, d3dcompiler::D3DCompile};

const EDGE: usize = 128;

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
        if self.indices.len() <= 4 {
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
        wrap_hresult((*ctx).Map(self.readback.0.cast(), 0, D3D11_MAP_READ, 0, &mut mapped))?;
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

    unsafe fn compare(driver: D3D_DRIVER_TYPE) {
        let (mut device, mut ctx) = (ptr::null_mut(), ptr::null_mut());
        wrap_hresult(D3D11CreateDevice(ptr::null_mut(), driver, ptr::null_mut(), 0,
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
    fn exact_tiles_on_warp() { unsafe { compare(D3D_DRIVER_TYPE_WARP); } }

    #[test]
    #[ignore = "requires a physical D3D11 compute adapter"]
    fn exact_tiles_on_hardware() { unsafe { compare(D3D_DRIVER_TYPE_HARDWARE); } }
}
