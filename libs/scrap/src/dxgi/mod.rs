use std::{io, mem, ptr, slice};
pub mod gdi;
mod changed_tiles;
#[cfg(feature = "vram")]
pub(crate) use changed_tiles::{prepare_comparison, same_picture};
#[cfg(feature = "vram")]
pub mod desktop_canvas;
#[cfg(feature = "vram")]
pub mod cached_texture;
#[cfg(all(test, feature = "vram", feature = "hwcodec"))]
mod gpu_video_tests;
pub use gdi::CapturerGDI;
pub mod mag;

use winapi::{
    shared::{
        dxgi::*,
        dxgi1_2::*,
        dxgitype::*,
        minwindef::{DWORD, FALSE, TRUE, UINT},
        ntdef::LONG,
        windef::{HMONITOR, RECT},
        winerror::*,
        // dxgiformat::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_420_OPAQUE},
    },
    um::{
        d3d11::*, d3dcommon::D3D_DRIVER_TYPE_UNKNOWN, unknwnbase::IUnknown, wingdi::*,
        winnt::HRESULT, winuser::*,
    },
};

use crate::RotationMode::*;

use crate::{AdapterDevice, Frame, PixelBuffer};
use std::ffi::c_void;

pub struct ComPtr<T>(*mut T);
impl<T> ComPtr<T> {
    fn is_null(&self) -> bool {
        self.0.is_null()
    }
}
impl<T> Drop for ComPtr<T> {
    fn drop(&mut self) {
        unsafe {
            if !self.is_null() {
                (*(self.0 as *mut IUnknown)).Release();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum FrameState {
    Idle,
    Acquired,
    Mapped,
}

/// What AcquireNextFrame has actually returned, so a starved DXGI path can be
/// diagnosed from the log: a dead duplication times out forever, while a healthy
/// one on a quiet desktop keeps returning frames whose LastPresentTime is zero.
/// Both look like WouldBlock to the caller; only the counters tell them apart.
#[derive(Default)]
struct AcquireDiag {
    delivered: u32,
    no_present: u32,
    timeouts: u32,
    errors: u32,
    last_error: String,
    warned: Option<std::time::Instant>,
}

impl AcquireDiag {
    fn record_delivered(&mut self) {
        if self.delivered == 0 {
            hbb_common::log::info!(
                "dxgi: first presented frame (after {} no-present, {} timeouts, {} errors)",
                self.no_present,
                self.timeouts,
                self.errors
            );
        }
        self.delivered += 1;
    }

    fn record_no_present(&mut self) {
        self.no_present += 1;
        self.starved();
    }

    fn record_error(&mut self, e: &io::Error) {
        if e.kind() == std::io::ErrorKind::TimedOut {
            self.timeouts += 1;
        } else {
            self.errors += 1;
            self.last_error = e.to_string();
        }
        self.starved();
    }

    fn starved(&mut self) {
        if self.delivered > 0 {
            return;
        }
        let now = std::time::Instant::now();
        let due = self
            .warned
            .map_or(true, |at| now.duration_since(at).as_secs() >= 10);
        if due {
            self.warned = Some(now);
            hbb_common::log::warn!(
                "dxgi: no presented frame yet: timeouts={}, no_present={}, errors={}, last_error={:?}",
                self.timeouts,
                self.no_present,
                self.errors,
                self.last_error
            );
        }
    }
}

fn wide_to_string(w: &[u16]) -> String {
    let len = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..len])
}

pub struct Capturer {
    device: ComPtr<ID3D11Device>,
    display: Display,
    context: ComPtr<ID3D11DeviceContext>,
    duplication: ComPtr<IDXGIOutputDuplication>,
    fastlane: bool,
    surface: ComPtr<IDXGISurface>,
    staging: ComPtr<ID3D11Texture2D>,
    capture_sequence: u64,
    staged_sequence: Option<u64>,
    changed_tiles: Option<changed_tiles::ChangedTiles>,
    try_gpu_diff: bool,
    texture: ComPtr<ID3D11Texture2D>,
    width: usize,
    height: usize,
    rotated: Vec<u8>,
    gdi_capturer: Option<gdi::Stream>,
    output_texture: bool,
    adapter_desc1: DXGI_ADAPTER_DESC1,
    #[cfg(feature = "vram")]
    failed_capture_adapter: Option<i64>,
    rotate: Rotate,
    frame_state: FrameState,
    diag: AcquireDiag,
    capture_wait: Option<std::time::Duration>,
    refresh_hz: u32,
}

impl Capturer {
    pub fn new(display: Display) -> io::Result<Capturer> {
        let mut device = ptr::null_mut();
        let mut context = ptr::null_mut();
        let mut duplication = ptr::null_mut();
        // These Win32 output structs contain only scalars, arrays and raw pointers.
        // Zero is valid even on the GDI path, where DXGI never writes them.
        let mut desc = unsafe { mem::zeroed() };
        let mut adapter_desc1 = unsafe { mem::zeroed() };
        let mut gdi_capturer = None;
        #[cfg(feature = "vram")]
        let mut failed_capture_adapter = None;

        let mut res = if display.gdi {
            wrap_hresult(1)
        } else {
            let res = wrap_hresult(unsafe {
                D3D11CreateDevice(
                    display.adapter.0 as *mut _,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    ptr::null_mut(), // No software rasterizer.
                    0,               // No device flags.
                    ptr::null_mut(), // Feature levels.
                    0,               // Feature levels' length.
                    D3D11_SDK_VERSION,
                    &mut device,
                    ptr::null_mut(),
                    &mut context,
                )
            });
            if res.is_ok() {
                wrap_hresult(unsafe { (*display.adapter.0).GetDesc1(&mut adapter_desc1) })
            } else {
                #[cfg(feature = "vram")]
                { failed_capture_adapter = display.adapter_luid(); }
                res
            }
        };
        let device = ComPtr(device);
        let context = ComPtr(context);

        if res.is_err() {
            hbb_common::log::warn!("dxgi: device creation failed ({res:?}), falling back to GDI at birth");
            gdi_capturer = display.create_gdi();
            if gdi_capturer.is_some() {
                res = Ok(());
            }
        } else {
            res = wrap_hresult(unsafe {
                let hres = (*display.inner.0).DuplicateOutput(device.0 as *mut _, &mut duplication);
                if hres != S_OK {
                    hbb_common::log::warn!(
                        "dxgi: DuplicateOutput failed ({:#X}), falling back to GDI at birth",
                        hres
                    );
                    gdi_capturer = display.create_gdi();
                    if gdi_capturer.is_some() {
                        S_OK
                    } else {
                        hres
                    }
                } else {
                    hres
                }

                // NVFBC(NVIDIA Capture SDK) which xpra used already deprecated, https://developer.nvidia.com/capture-sdk

                // also try high version DXGI for better performance, e.g.
                // https://docs.microsoft.com/zh-cn/windows/win32/direct3ddxgi/dxgi-1-2-improvements
                // dxgi-1-6 may too high, only support win10 (2018)
                // https://docs.microsoft.com/zh-cn/windows/win32/api/dxgiformat/ne-dxgiformat-dxgi_format
                // DXGI_FORMAT_420_OPAQUE
                // IDXGIOutputDuplication::GetFrameDirtyRects and IDXGIOutputDuplication::GetFrameMoveRects
                // can help us update screen incrementally

                /* // not supported on my PC, try in the future
                use winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM;

                let format : Vec<DXGI_FORMAT> = vec![DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_420_OPAQUE];
                (*display.inner).DuplicateOutput1(
                    device as *mut _,
                    0 as UINT,
                    2 as UINT,
                    format.as_ptr(),
                    &mut duplication
                )
                */

                // if above not work, I think below should not work either, try later
                // https://developer.nvidia.com/capture-sdk deprecated
                // examples using directx + nvideo sdk for GPU-accelerated video encoding/decoding
                // https://github.com/NVIDIA/video-sdk-samples
            });
        }

        res?;

        if !duplication.is_null() {
            unsafe {
                (*duplication).GetDesc(&mut desc);
            }
        }
        let rotate = Self::create_rotations(device.0, context.0, &display);

        // The one place the mapping is visible: which display, on which adapter,
        // this duplication actually duplicates. Everything here used to be
        // println!s, which a service never sees.
        hbb_common::log::info!(
            "dxgi capturer created: display {:?} origin {:?} {}x{} rot={} adapter {:?} fastlane={} gdi_at_birth={}",
            wide_to_string(display.name()),
            display.origin(),
            display.width(),
            display.height(),
            display.rotation(),
            if duplication.is_null() {
                String::new()
            } else {
                wide_to_string(&adapter_desc1.Description)
            },
            desc.DesktopImageInSystemMemory == TRUE,
            gdi_capturer.is_some()
        );

        let refresh_hz = unsafe {
            let mut mode: DEVMODEW = mem::zeroed();
            mode.dmSize = mem::size_of::<DEVMODEW>() as _;
            if EnumDisplaySettingsW(display.desc.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
                && mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency } else { 0 }
        };
        Ok(Capturer {
            device,
            context,
            duplication: ComPtr(duplication),
            fastlane: desc.DesktopImageInSystemMemory == TRUE,
            surface: ComPtr(ptr::null_mut()),
            staging: ComPtr(ptr::null_mut()),
            capture_sequence: 0,
            staged_sequence: None,
            changed_tiles: None,
            try_gpu_diff: hbb_common::config::Config::get_option("disable-desktop-gpu-diff") != "Y",
            texture: ComPtr(ptr::null_mut()),
            width: display.width() as usize,
            height: display.height() as usize,
            display,
            rotated: Vec::new(),
            gdi_capturer,
            output_texture: false,
            adapter_desc1,
            #[cfg(feature = "vram")]
            failed_capture_adapter,
            rotate,
            frame_state: FrameState::Idle,
            diag: AcquireDiag::default(),
            capture_wait: None,
            refresh_hz,
        })
    }

    fn create_rotations(
        device: *mut ID3D11Device,
        context: *mut ID3D11DeviceContext,
        display: &Display,
    ) -> Rotate {
        let mut video_context: *mut ID3D11VideoContext = ptr::null_mut();
        let mut video_device: *mut ID3D11VideoDevice = ptr::null_mut();
        let mut video_processor_enum: *mut ID3D11VideoProcessorEnumerator = ptr::null_mut();
        let mut video_processor: *mut ID3D11VideoProcessor = ptr::null_mut();
        let processor_rotation = match display.rotation() {
            DXGI_MODE_ROTATION_ROTATE90 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_90),
            DXGI_MODE_ROTATION_ROTATE180 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_180),
            DXGI_MODE_ROTATION_ROTATE270 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_270),
            _ => None,
        };
        if let Some(processor_rotation) = processor_rotation {
            println!("create rotations");
            if !device.is_null() && !context.is_null() {
                unsafe {
                    (*context).QueryInterface(
                        &IID_ID3D11VideoContext,
                        &mut video_context as *mut *mut _ as *mut *mut _,
                    );
                    if !video_context.is_null() {
                        (*device).QueryInterface(
                            &IID_ID3D11VideoDevice,
                            &mut video_device as *mut *mut _ as *mut *mut _,
                        );
                        if !video_device.is_null() {
                            let (input_width, input_height) = match display.rotation() {
                                DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270 => {
                                    (display.height(), display.width())
                                }
                                _ => (display.width(), display.height()),
                            };
                            let (output_width, output_height) = (display.width(), display.height());
                            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                                InputFrameRate: DXGI_RATIONAL {
                                    Numerator: 30,
                                    Denominator: 1,
                                },
                                InputWidth: input_width as _,
                                InputHeight: input_height as _,
                                OutputFrameRate: DXGI_RATIONAL {
                                    Numerator: 30,
                                    Denominator: 1,
                                },
                                OutputWidth: output_width as _,
                                OutputHeight: output_height as _,
                                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                            };
                            (*video_device).CreateVideoProcessorEnumerator(
                                &content_desc,
                                &mut video_processor_enum,
                            );
                            if !video_processor_enum.is_null() {
                                let mut caps: D3D11_VIDEO_PROCESSOR_CAPS = mem::zeroed();
                                if S_OK == (*video_processor_enum).GetVideoProcessorCaps(&mut caps)
                                {
                                    if caps.FeatureCaps
                                        & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION
                                        != 0
                                    {
                                        (*video_device).CreateVideoProcessor(
                                            video_processor_enum,
                                            0,
                                            &mut video_processor,
                                        );
                                        if !video_processor.is_null() {
                                            (*video_context).VideoProcessorSetStreamRotation(
                                                video_processor,
                                                0,
                                                TRUE,
                                                processor_rotation,
                                            );
                                            (*video_context)
                                                .VideoProcessorSetStreamAutoProcessingMode(
                                                    video_processor,
                                                    0,
                                                    FALSE,
                                                );
                                            (*video_context).VideoProcessorSetStreamFrameFormat(
                                                video_processor,
                                                0,
                                                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                                            );
                                            (*video_context).VideoProcessorSetStreamSourceRect(
                                                video_processor,
                                                0,
                                                TRUE,
                                                &RECT {
                                                    left: 0,
                                                    top: 0,
                                                    right: input_width as _,
                                                    bottom: input_height as _,
                                                },
                                            );
                                            (*video_context).VideoProcessorSetStreamDestRect(
                                                video_processor,
                                                0,
                                                TRUE,
                                                &RECT {
                                                    left: 0,
                                                    top: 0,
                                                    right: output_width as _,
                                                    bottom: output_height as _,
                                                },
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let video_context = ComPtr(video_context);
        let video_device = ComPtr(video_device);
        let video_processor_enum = ComPtr(video_processor_enum);
        let video_processor = ComPtr(video_processor);
        Rotate {
            video_context,
            video_device,
            video_processor_enum,
            video_processor,
            texture: ComPtr(ptr::null_mut()),
            output_view: ComPtr(ptr::null_mut()),
            output_shape: None,
            input_views: Vec::new(),
        }
    }

    pub fn capacity_capture_timing(&self) -> Option<(std::time::Duration, u32)> {
        (self.refresh_hz > 0).then_some((self.capture_wait?, self.refresh_hz))
    }

    pub fn is_gdi(&self) -> bool {
        self.gdi_capturer.is_some()
    }

    #[cfg(feature = "vram")]
    pub(crate) fn failed_capture_adapter(&self) -> Option<i64> {
        self.failed_capture_adapter
    }

    pub fn set_gdi(&mut self) -> bool {
        self.staged_sequence = None;
        self.gdi_capturer = self.display.create_gdi();
        self.is_gdi()
    }

    pub fn cancel_gdi(&mut self) {
        self.staged_sequence = None;
        // Device/DuplicateOutput creation can fail before there is a duplicator.
        // Keep the working GDI capturer in that case; resuming a null COM pointer
        // would crash the next frame request.
        if self.duplication.is_null() {
            return;
        }
        self.gdi_capturer.take();
    }

    #[cfg(feature = "vram")]
    pub fn set_output_texture(&mut self, texture: bool) {
        self.output_texture = texture;
    }

    unsafe fn load_frame(&mut self, timeout: UINT, regions: Option<&mut crate::CaptureRegions>) -> io::Result<(*const u8, i32)> {
        let mut frame = ptr::null_mut();
        let mut info = mem::zeroed();

        let wait_start = std::time::Instant::now();
        if let Err(e) =
            wrap_hresult((*self.duplication.0).AcquireNextFrame(timeout, &mut info, &mut frame))
        {
            self.diag.record_error(&e);
            return Err(e);
        }
        self.capture_wait = Some(wait_start.elapsed());
        self.frame_state = FrameState::Acquired;
        let frame = ComPtr(frame);

        if *info.LastPresentTime.QuadPart() == 0 {
            self.diag.record_no_present();
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        self.diag.record_delivered();
        self.capture_sequence = self.capture_sequence.wrapping_add(1);
        let regions = regions.map(|out| {
            out.sequence = self.capture_sequence;
            out.rects = self.capture_rects();
            out
        });

        // Creating an uninitialized Rust value before Map writes it is UB.
        let mut rect = mem::zeroed();
        if self.fastlane {
            wrap_hresult((*self.duplication.0).MapDesktopSurface(&mut rect))?;
            self.frame_state = FrameState::Mapped;
        } else {
            self.copy_to_staging(frame.0, regions)?;
            wrap_hresult((*self.surface.0).Map(&mut rect, DXGI_MAP_READ))?;
            self.frame_state = FrameState::Mapped;
        }
        Ok((rect.pBits, rect.Pitch))
    }

    // copy from GPU memory to system memory
    unsafe fn copy_to_staging(&mut self, frame: *mut IDXGIResource, mut regions: Option<&mut crate::CaptureRegions>) -> io::Result<()> {
        let mut texture: *mut ID3D11Texture2D = ptr::null_mut();
        wrap_hresult((*frame).QueryInterface(
            &IID_ID3D11Texture2D,
            &mut texture as *mut *mut _ as *mut *mut _,
        ))?;
        let texture = ComPtr(texture);

        let mut texture_desc = mem::zeroed();
        (*texture.0).GetDesc(&mut texture_desc);

        texture_desc.Usage = D3D11_USAGE_STAGING;
        texture_desc.BindFlags = 0;
        texture_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        texture_desc.MiscFlags = 0;

        let mut current: D3D11_TEXTURE2D_DESC = mem::zeroed();
        if !self.staging.is_null() {
            (*self.staging.0).GetDesc(&mut current);
        }
        if current.Width != texture_desc.Width || current.Height != texture_desc.Height
            || current.Format != texture_desc.Format || current.ArraySize != texture_desc.ArraySize
            || current.MipLevels != texture_desc.MipLevels || current.SampleDesc.Count != texture_desc.SampleDesc.Count
            || current.SampleDesc.Quality != texture_desc.SampleDesc.Quality
        {
            let mut staging = ptr::null_mut();
            wrap_hresult((*self.device.0).CreateTexture2D(&texture_desc, ptr::null(), &mut staging))?;
            let staging = ComPtr(staging);
            (*staging.0).SetEvictionPriority(DXGI_RESOURCE_PRIORITY_MAXIMUM);
            let mut surface = ptr::null_mut();
            wrap_hresult((*staging.0).QueryInterface(&IID_IDXGISurface, &mut surface as *mut _ as _))?;
            self.surface = ComPtr(surface);
            self.staging = staging;
            self.staged_sequence = None;
            self.changed_tiles = None;
        }
        if let Some(damage) = regions.as_deref_mut().filter(|_| self.try_gpu_diff) {
            let filtered = (|| {
                if self.changed_tiles.is_none() {
                    self.changed_tiles = Some(changed_tiles::ChangedTiles::new(self.device.0, texture.0)?);
                }
                if let Some(filter) = self.changed_tiles.as_mut() {
                    filter.filter(self.context.0, texture.0, damage)?;
                }
                Ok::<_, io::Error>(())
            })();
            if let Err(error) = filtered {
                hbb_common::log::debug!("desktop GPU comparison unavailable: {error}");
                self.try_gpu_diff = false;
                self.changed_tiles = None;
                damage.rects = None;
            }
        }
        let changes = regions.and_then(|r| r.rects.as_deref());
        if let Some(rects) = changes.filter(|_| self.staged_sequence == Some(self.capture_sequence.wrapping_sub(1))) {
            for &[left, top, right, bottom] in rects {
                let area = D3D11_BOX { left: left as _, top: top as _, right: right as _, bottom: bottom as _, front: 0, back: 1 };
                (*self.context.0).CopySubresourceRegion(self.staging.0 as _, 0, area.left, area.top, 0, texture.0 as _, 0, &area);
            }
        } else {
            (*self.context.0).CopyResource(self.staging.0 as _, texture.0 as _);
        }
        self.staged_sequence = Some(self.capture_sequence);
        Ok(())
    }

    pub fn frame_for_blocks(&mut self, timeout: UINT) -> io::Result<(Frame<'_>, Option<crate::CaptureRegions>)> {
        if self.is_gdi() || self.output_texture || self.display.rotation() != DXGI_MODE_ROTATION_IDENTITY {
            // A timeout leaves the last CPU surface valid. Mode switches and
            // texture acquisitions invalidate it at their own boundaries.
            return self.frame(timeout).map(|frame| (frame, None));
        }
        self.release_frame()?;
        let mut regions = crate::CaptureRegions { sequence: 0, rects: None };
        let (data, pitch) = unsafe { self.load_frame(timeout, Some(&mut regions))? };
        if pitch < 0 || (pitch as usize) < self.width * 4 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid DXGI row pitch"));
        }
        let pixels = unsafe { slice::from_raw_parts(data, pitch as usize * self.height) };
        Ok((Frame::PixelBuffer(PixelBuffer::with_BGRA(pixels, self.width, self.height)), Some(regions)))
    }

    #[cfg(feature = "vram")]
    pub(crate) fn with_last_bgra(&mut self, read: &mut dyn FnMut(&[u8], usize)) -> io::Result<()> {
        if self.output_texture {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if let Some(capture) = &self.gdi_capturer {
            read(capture.last()?, self.width * 4);
            return Ok(());
        }
        if self.staged_sequence != Some(self.capture_sequence) || self.frame_state == FrameState::Mapped {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if !matches!(self.display.rotation(), DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED) {
            read(&self.rotated, self.width * 4);
            return Ok(());
        }
        if self.fastlane {
            return Err(io::ErrorKind::Unsupported.into());
        }
        // Only our staging texture survives ReleaseFrame. Re-map it once on idle,
        // independent of the duplication lease (which may now be cursor-only).
        cached_texture::read_staged_bgra(
            &self.context, &self.staging, (self.width, self.height), read,
        )
    }

    unsafe fn capture_rects(&self) -> Option<Vec<[usize; 4]>> {
        let mut dirty: [RECT; 128] = mem::zeroed();
        let mut moved: [DXGI_OUTDUPL_MOVE_RECT; 128] = mem::zeroed();
        let mut nd = 0;
        let mut nm = 0;
        if (*self.duplication.0).GetFrameDirtyRects(mem::size_of_val(&dirty) as _, dirty.as_mut_ptr(), &mut nd) != S_OK
            || (*self.duplication.0).GetFrameMoveRects(mem::size_of_val(&moved) as _, moved.as_mut_ptr(), &mut nm) != S_OK {
            return None;
        }
        let dirty = dirty.get(..nd as usize / mem::size_of::<RECT>())?;
        let moved = moved.get(..nm as usize / mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>())?;
        let mut changed = Vec::with_capacity(dirty.len() + moved.len());
        // Copy destinations from the latest authoritative texture. Overlapping moves never
        // depend on pixels from a previous CPU readback or the order of compositor moves.
        for r in dirty.iter().chain(moved.iter().map(|m| &m.DestinationRect)) {
            if r.left < 0 || r.top < 0 || r.right <= r.left || r.bottom <= r.top
                || r.right as usize > self.width || r.bottom as usize > self.height { return None; }
            changed.push([r.left as _, r.top as _, r.right as _, r.bottom as _]);
        }
        (!changed.is_empty()).then_some(changed)
    }

    pub fn frame<'a>(&'a mut self, timeout: UINT) -> io::Result<Frame<'a>> {
        self.frame_with_damage(timeout, false).map(|(frame, _)| frame)
    }

    pub fn frame_with_damage(&mut self, timeout: UINT, measure: bool) -> io::Result<(Frame<'_>, crate::DesktopDamage)> {
        self.capture_wait = self.is_gdi().then_some(std::time::Duration::ZERO);
        if self.output_texture {
            let (texture, damage) = self.get_texture(timeout, measure)?;
            Ok((Frame::Texture(texture), damage))
        } else {
            let width = self.width;
            let height = self.height;
            Ok((Frame::PixelBuffer(PixelBuffer::with_BGRA(
                self.get_pixelbuffer(timeout)?,
                width,
                height,
            )), crate::DesktopDamage::Other))
        }
    }

    fn get_pixelbuffer<'a>(&'a mut self, timeout: UINT) -> io::Result<&'a [u8]> {
        if self.gdi_capturer.is_some() {
            return self.gdi_capturer.as_mut().ok_or(io::ErrorKind::NotConnected)?.next();
        }
        unsafe {
            self.release_frame()?;
            let r = self.load_frame(timeout, None)?;
            let rotate = match self.display.rotation() {
                DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED => kRotate0,
                DXGI_MODE_ROTATION_ROTATE90 => kRotate90,
                DXGI_MODE_ROTATION_ROTATE180 => kRotate180,
                DXGI_MODE_ROTATION_ROTATE270 => kRotate270,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        "Unknown rotation".to_string(),
                    ));
                }
            };
            let result = if rotate == kRotate0 {
                slice::from_raw_parts(r.0, r.1 as usize * self.height)
            } else {
                self.rotated.resize(self.width * self.height * 4, 0);
                crate::common::ARGBRotate(
                    r.0,
                    r.1,
                    self.rotated.as_mut_ptr(),
                    4 * self.width as i32,
                    if rotate == kRotate180 {
                        self.width
                    } else {
                        self.height
                    } as _,
                    if rotate != kRotate180 {
                        self.width
                    } else {
                        self.height
                    } as _,
                    rotate,
                );
                &self.rotated[..]
            };
            Ok(result)
        }
    }

    // Only read compositor metadata while its acquired frame is held. A failed
    // or oversized metadata query still returns the captured texture normally.
    unsafe fn desktop_damage(&self) -> crate::DesktopDamage {
        let large = |r: &RECT| {
            let width = (i64::from(r.right) - i64::from(r.left)).max(0) as u64;
            let height = (i64::from(r.bottom) - i64::from(r.top)).max(0) as u64;
            width * height >= (self.width as u64 * self.height as u64).div_ceil(3)
        };
        let mut bytes = 0;
        let mut moved: [DXGI_OUTDUPL_MOVE_RECT; 64] = mem::zeroed();
        if (*self.duplication.0).GetFrameMoveRects(mem::size_of_val(&moved) as _, moved.as_mut_ptr(), &mut bytes) == S_OK {
            let count = (bytes as usize / mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()).min(moved.len());
            if moved[..count].iter().any(|m| large(&m.DestinationRect)) {
                return crate::DesktopDamage::LargeMove;
            }
        }
        let mut dirty: [RECT; 64] = mem::zeroed();
        if (*self.duplication.0).GetFrameDirtyRects(mem::size_of_val(&dirty) as _, dirty.as_mut_ptr(), &mut bytes) == S_OK {
            let count = (bytes as usize / mem::size_of::<RECT>()).min(dirty.len());
            if dirty[..count].iter().any(large) { return crate::DesktopDamage::LargeRedraw; }
        }
        crate::DesktopDamage::Other
    }

    fn get_texture(&mut self, timeout: UINT, measure: bool) -> io::Result<((*mut c_void, usize), crate::DesktopDamage)> {
        // A texture-only acquisition advances duplication without updating CPU staging.
        self.staged_sequence = None;
        self.capture_sequence = self.capture_sequence.wrapping_add(1);
        unsafe {
            if self.duplication.0.is_null() {
                return Err(std::io::ErrorKind::AddrNotAvailable.into());
            }
            self.release_frame()?;
            let mut frame = ptr::null_mut();
            let mut info = mem::zeroed();

            let wait_start = std::time::Instant::now();
            if let Err(e) =
                wrap_hresult((*self.duplication.0).AcquireNextFrame(timeout, &mut info, &mut frame))
            {
                self.diag.record_error(&e);
                return Err(e);
            }
            self.capture_wait = Some(wait_start.elapsed());
            self.frame_state = FrameState::Acquired;
            let frame = ComPtr(frame);

            if info.AccumulatedFrames == 0 || *info.LastPresentTime.QuadPart() == 0 {
                self.diag.record_no_present();
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            self.diag.record_delivered();

            let mut texture: *mut ID3D11Texture2D = ptr::null_mut();
            (*frame.0).QueryInterface(
                &IID_ID3D11Texture2D,
                &mut texture as *mut *mut _ as *mut *mut _,
            );
            let texture = ComPtr(texture);
            self.texture = texture;

            let mut final_texture = self.texture.0 as *mut c_void;
            let mut rotation = match self.display.rotation() {
                DXGI_MODE_ROTATION_ROTATE90 => 90,
                DXGI_MODE_ROTATION_ROTATE180 => 180,
                DXGI_MODE_ROTATION_ROTATE270 => 270,
                _ => 0,
            };
            if rotation != 0
                && !self.texture.is_null()
                && !self.rotate.video_context.is_null()
                && !self.rotate.video_device.is_null()
                && !self.rotate.video_processor_enum.is_null()
                && !self.rotate.video_processor.is_null()
            {
                let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
                (*self.texture.0).GetDesc(&mut desc);
                if rotation == 90 || rotation == 270 {
                    let tmp = desc.Width;
                    desc.Width = desc.Height;
                    desc.Height = tmp;
                }
                if desc.Width == self.width as u32 && desc.Height == self.height as u32 {
                    final_texture = self.rotate.blit(self.device.0, self.texture.0, desc)? as _;
                    rotation = 0;
                }
            }
            let damage = if measure && info.TotalMetadataBufferSize != 0 {
                self.desktop_damage()
            } else {
                crate::DesktopDamage::Other
            };
            Ok(((final_texture, rotation), damage))
        }
    }

    fn release_frame(&mut self) -> io::Result<()> {
        if self.duplication.is_null() {
            return Ok(());
        }
        let mut first_error = None;
        // Unmap before ReleaseFrame invalidates the desktop surface; use the same
        // order for staging surfaces. Cleanup advances Mapped -> Acquired -> Idle,
        // while Idle is a no-op. Advance state even on errors to avoid retrying
        // cleanup, but still attempt ReleaseFrame if unmapping fails.
        unsafe {
            if self.frame_state == FrameState::Mapped {
                let result = if self.fastlane {
                    wrap_hresult((*self.duplication.0).UnMapDesktopSurface())
                } else if !self.surface.is_null() {
                    wrap_hresult((*self.surface.0).Unmap())
                } else {
                    Ok(())
                };
                self.frame_state = FrameState::Acquired;
                if let Err(err) = result {
                    first_error = Some(err);
                }
            }
            if self.frame_state == FrameState::Acquired {
                let result = wrap_hresult((*self.duplication.0).ReleaseFrame());
                self.frame_state = FrameState::Idle;
                if first_error.is_none() {
                    if let Err(err) = result {
                        first_error = Some(err);
                    }
                }
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub fn device(&self) -> AdapterDevice {
        AdapterDevice {
            device: self.device.0 as _,
            vendor_id: self.adapter_desc1.VendorId,
            luid: ((self.adapter_desc1.AdapterLuid.HighPart as i64) << 32)
                | self.adapter_desc1.AdapterLuid.LowPart as i64,
        }
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        if let Err(err) = self.release_frame() {
            eprintln!("DXGI frame cleanup failed: {err}");
        }
    }
}

pub struct Displays {
    factory: ComPtr<IDXGIFactory1>,
    adapter: ComPtr<IDXGIAdapter1>,
    /// Index of the CURRENT adapter.
    nadapter: UINT,
    /// Index of the NEXT display to fetch.
    ndisplay: UINT,
}

/// Called on a worker with only a LUID. Never opens an output or a desktop.
#[cfg(feature = "vram")]
pub fn probe_capture_device(luid: i64) -> bool {
    let Ok(mut adapters) = Displays::new() else { return false };
    unsafe {
        while !adapters.adapter.is_null() {
            let mut desc = mem::zeroed();
            if (*adapters.adapter.0).GetDesc1(&mut desc) == S_OK
                && ((desc.AdapterLuid.HighPart as i64) << 32 | desc.AdapterLuid.LowPart as i64) == luid
            {
                let mut device = ComPtr(ptr::null_mut());
                let mut context = ComPtr(ptr::null_mut());
                return D3D11CreateDevice(adapters.adapter.0.cast(), D3D_DRIVER_TYPE_UNKNOWN,
                    ptr::null_mut(), 0, ptr::null(), 0, D3D11_SDK_VERSION,
                    &mut device.0, ptr::null_mut(), &mut context.0) == S_OK && !device.is_null();
            }
            adapters.nadapter += 1;
            let mut next = ptr::null_mut();
            (*adapters.factory.0).EnumAdapters1(adapters.nadapter, &mut next);
            adapters.adapter = ComPtr(next);
        }
    }
    false
}

impl Displays {
    pub fn new() -> io::Result<Displays> {
        let mut factory = ptr::null_mut();
        wrap_hresult(unsafe { CreateDXGIFactory1(&IID_IDXGIFactory1, &mut factory) })?;

        let factory = factory as *mut IDXGIFactory1;
        let mut adapter = ptr::null_mut();
        unsafe {
            // On error, our adapter is null, so it's fine.
            (*factory).EnumAdapters1(0, &mut adapter);
        };

        Ok(Displays {
            factory: ComPtr(factory),
            adapter: ComPtr(adapter),
            nadapter: 0,
            ndisplay: 0,
        })
    }

    pub fn get_from_gdi() -> Vec<Display> {
        let mut all = Vec::new();
        let mut i: DWORD = 0;
        loop {
            let mut d: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
            d.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as _;
            let ok = unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut d as _, 0) };
            if ok == FALSE {
                break;
            }
            i += 1;
            if 0 == (d.StateFlags & DISPLAY_DEVICE_ACTIVE)
                || (d.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER) > 0
            {
                continue;
            }
            // let is_primary = (d.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) > 0;
            let mut disp = Display {
                inner: ComPtr(std::ptr::null_mut()),
                adapter: ComPtr(std::ptr::null_mut()),
                desc: unsafe { std::mem::zeroed() },
                gdi: true,
            };
            disp.desc.DeviceName = d.DeviceName;
            let mut m: DEVMODEW = unsafe { std::mem::zeroed() };
            m.dmSize = std::mem::size_of::<DEVMODEW>() as _;
            m.dmDriverExtra = 0;
            let ok = unsafe {
                EnumDisplaySettingsExW(
                    disp.desc.DeviceName.as_ptr(),
                    ENUM_CURRENT_SETTINGS,
                    &mut m as _,
                    0,
                )
            };
            if ok == FALSE {
                continue;
            }
            disp.desc.DesktopCoordinates.left = unsafe { m.u1.s2().dmPosition.x };
            disp.desc.DesktopCoordinates.top = unsafe { m.u1.s2().dmPosition.y };
            disp.desc.DesktopCoordinates.right =
                disp.desc.DesktopCoordinates.left + m.dmPelsWidth as i32;
            disp.desc.DesktopCoordinates.bottom =
                disp.desc.DesktopCoordinates.top + m.dmPelsHeight as i32;
            disp.desc.AttachedToDesktop = 1;
            all.push(disp);
        }
        all
    }

    // No Adapter => Some(None)
    // Non-Empty Adapter => Some(Some(OUTPUT))
    // End of Adapter => None
    fn read_and_invalidate(&mut self) -> Option<Option<Display>> {
        // If there is no adapter, there is nothing left for us to do.

        if self.adapter.is_null() {
            return Some(None);
        }

        // Otherwise, we get the next output of the current adapter.

        let output = unsafe {
            let mut output = ptr::null_mut();
            (*self.adapter.0).EnumOutputs(self.ndisplay, &mut output);
            ComPtr(output)
        };

        // If the current adapter is done, we free it.
        // We return None so the caller gets the next adapter and tries again.

        if output.is_null() {
            self.adapter = ComPtr(ptr::null_mut());
            return None;
        }

        // Advance to the next display.

        self.ndisplay += 1;

        // We get the display's details.

        let desc = unsafe {
            let mut desc = mem::zeroed();
            (*output.0).GetDesc(&mut desc);
            desc
        };

        // We cast it up to the version needed for desktop duplication.

        let mut inner: *mut IDXGIOutput1 = ptr::null_mut();
        unsafe {
            (*output.0).QueryInterface(&IID_IDXGIOutput1, &mut inner as *mut *mut _ as *mut *mut _);
        }

        // If it's null, we have an error.
        // So we act like the adapter is done.

        if inner.is_null() {
            self.adapter = ComPtr(ptr::null_mut());
            return None;
        }

        unsafe {
            (*self.adapter.0).AddRef();
        }

        Some(Some(Display {
            inner: ComPtr(inner),
            adapter: ComPtr(self.adapter.0),
            desc,
            gdi: false,
        }))
    }
}

impl Iterator for Displays {
    type Item = Display;
    fn next(&mut self) -> Option<Display> {
        if let Some(res) = self.read_and_invalidate() {
            res
        } else {
            // We need to replace the adapter.

            self.ndisplay = 0;
            self.nadapter += 1;

            self.adapter = unsafe {
                let mut adapter = ptr::null_mut();
                (*self.factory.0).EnumAdapters1(self.nadapter, &mut adapter);
                ComPtr(adapter)
            };

            if let Some(res) = self.read_and_invalidate() {
                res
            } else {
                // All subsequent adapters will also be empty.
                None
            }
        }
    }
}

pub struct Display {
    inner: ComPtr<IDXGIOutput1>,
    adapter: ComPtr<IDXGIAdapter1>,
    desc: DXGI_OUTPUT_DESC,
    gdi: bool,
}

// optimized for updated region
// https://github.com/dchapyshev/aspia/blob/master/source/base/desktop/win/dxgi_output_duplicator.cc
// rotation
// https://github.com/bryal/dxgcap-rs/blob/master/src/lib.rs

impl Display {
    pub fn width(&self) -> LONG {
        self.desc.DesktopCoordinates.right - self.desc.DesktopCoordinates.left
    }

    pub fn height(&self) -> LONG {
        self.desc.DesktopCoordinates.bottom - self.desc.DesktopCoordinates.top
    }

    pub fn attached_to_desktop(&self) -> bool {
        self.desc.AttachedToDesktop != 0
    }

    pub fn rotation(&self) -> DXGI_MODE_ROTATION {
        self.desc.Rotation
    }

    fn create_gdi(&self) -> Option<gdi::Stream> {
        CapturerGDI::new(self.name(), self.width(), self.height()).ok().map(gdi::Stream::new)
    }

    pub fn hmonitor(&self) -> HMONITOR {
        self.desc.Monitor
    }

    pub fn name(&self) -> &[u16] {
        let s = &self.desc.DeviceName;
        let i = s.iter().position(|&x| x == 0).unwrap_or(s.len());
        &s[..i]
    }

    pub fn is_online(&self) -> bool {
        self.desc.AttachedToDesktop != 0
    }

    pub fn origin(&self) -> (LONG, LONG) {
        (
            self.desc.DesktopCoordinates.left,
            self.desc.DesktopCoordinates.top,
        )
    }

    #[cfg(feature = "vram")]
    pub fn adapter_luid(&self) -> Option<i64> {
        unsafe {
            if !self.adapter.is_null() {
                let mut adapter_desc1 = mem::zeroed();
                if wrap_hresult((*self.adapter.0).GetDesc1(&mut adapter_desc1)).is_ok() {
                    let luid = ((adapter_desc1.AdapterLuid.HighPart as i64) << 32)
                        | adapter_desc1.AdapterLuid.LowPart as i64;
                    return Some(luid);
                }
            }
            None
        }
    }
}

fn wrap_hresult(x: HRESULT) -> io::Result<()> {
    use std::io::ErrorKind::*;
    Err((match x {
        S_OK => return Ok(()),
        DXGI_ERROR_ACCESS_LOST => ConnectionReset,
        DXGI_ERROR_WAIT_TIMEOUT => TimedOut,
        DXGI_ERROR_INVALID_CALL => InvalidData,
        E_ACCESSDENIED => PermissionDenied,
        DXGI_ERROR_UNSUPPORTED => ConnectionRefused,
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => Interrupted,
        DXGI_ERROR_SESSION_DISCONNECTED => ConnectionAborted,
        E_INVALIDARG => InvalidInput,
        _ => {
            // 0x8000ffff https://www.auslogics.com/en/articles/windows-10-update-error-0x8000ffff-fixed/
            return Err(io::Error::new(Other, format!("Error code: {:#X}", x)));
        }
    })
    .into())
}

struct Rotate {
    video_context: ComPtr<ID3D11VideoContext>,
    video_device: ComPtr<ID3D11VideoDevice>,
    video_processor_enum: ComPtr<ID3D11VideoProcessorEnumerator>,
    video_processor: ComPtr<ID3D11VideoProcessor>,
    texture: ComPtr<ID3D11Texture2D>,
    output_view: ComPtr<ID3D11VideoProcessorOutputView>,
    output_shape: Option<(u32, u32, winapi::shared::dxgiformat::DXGI_FORMAT)>,
    input_views: Vec<(*mut ID3D11Texture2D, ComPtr<ID3D11VideoProcessorInputView>)>,
}

impl Rotate {
    unsafe fn blit(
        &mut self,
        device: *mut ID3D11Device,
        input: *mut ID3D11Texture2D,
        mut desc: D3D11_TEXTURE2D_DESC,
    ) -> io::Result<*mut ID3D11Texture2D> {
        let shape = (desc.Width, desc.Height, desc.Format);
        if self.output_shape != Some(shape) {
            desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED;
            let mut texture = ptr::null_mut();
            wrap_hresult((*device).CreateTexture2D(&desc, ptr::null(), &mut texture))?;
            let texture = ComPtr(texture);
            let mut view_desc: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC = mem::zeroed();
            view_desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
            let mut view = ptr::null_mut();
            wrap_hresult((*self.video_device.0).CreateVideoProcessorOutputView(
                texture.0 as _, self.video_processor_enum.0, &view_desc, &mut view,
            ))?;
            self.output_view = ComPtr(view);
            self.texture = texture;
            self.output_shape = Some(shape);
            self.input_views.clear();
        }
        let input_view = if let Some((_, view)) = self.input_views.iter().find(|(src, _)| *src == input) {
            view.0
        } else {
            let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Texture2D: D3D11_TEX2D_VPIV { ArraySlice: 0, MipSlice: 0 },
            };
            let mut view = ptr::null_mut();
            wrap_hresult((*self.video_device.0).CreateVideoProcessorInputView(
                input as _, self.video_processor_enum.0, &view_desc, &mut view,
            ))?;
            // The view owns its source resource, so a cached pointer cannot be recycled.
            if self.input_views.len() == 2 {
                self.input_views.remove(0);
            }
            self.input_views.push((input, ComPtr(view)));
            view
        };
        let mut stream: D3D11_VIDEO_PROCESSOR_STREAM = mem::zeroed();
        stream.Enable = TRUE;
        stream.pInputSurface = input_view;
        wrap_hresult((*self.video_context.0).VideoProcessorBlt(
            self.video_processor.0, self.output_view.0, 0, 1, &stream,
        ))?;
        Ok(self.texture.0)
    }
}
