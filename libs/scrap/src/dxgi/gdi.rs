use std::mem::size_of;
use winapi::{
    shared::windef::{HBITMAP, HDC},
    um::wingdi::{
        BitBlt,
        CreateCompatibleBitmap,
        CreateCompatibleDC,
        CreateDCW,
        CreateDIBSection,
        DeleteDC,
        DeleteObject,
        GdiFlush,
        GetDIBits,
        SelectObject,
        BITMAPINFO,
        BITMAPINFOHEADER,
        BI_RGB,
        CAPTUREBLT,
        DIB_RGB_COLORS, //CAPTUREBLT,
        HGDI_ERROR,
        RGBQUAD,
        SRCCOPY,
    },
};

const PIXEL_WIDTH: i32 = 4;

/// GDI 采集是否把 CAPTUREBLT 并入 BitBlt 光栅操作（即是否抓取分层窗口）。
///
/// 默认 `false`：CAPTUREBLT 会把系统光标一起抓进帧里，导致两个问题——
/// ① 光标闪烁；② **鼠标每次移动都改变采集帧内容**，触发整帧编码与发送。
/// Windows 上 `is_cursor_embedded()` 恒为 false（光标由主控端本地绘制），
/// 采集端本就无需光标，故默认关闭。
///
/// 代价：某些分层窗口（自绘菜单、悬浮提示）可能漏采。需要时设
/// `RUSTDESK_GDI_CAPTUREBLT=1` 恢复上游行为。
fn captureblt_enabled() -> bool {
    std::env::var("RUSTDESK_GDI_CAPTUREBLT")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

pub struct CapturerGDI {
    screen_dc: HDC,
    dc: HDC,
    bmp: HBITMAP,
    width: i32,
    height: i32,
    capture_layered: bool,
}

impl CapturerGDI {
    pub fn new(name: &[u16], width: i32, height: i32) -> Result<Self, Box<dyn std::error::Error>> {
        unsafe {
            if name.is_empty() {
                return Err("Empty display name".into());
            }
            if width <= 0 || height <= 0 {
                return Err("Invalid capture dimensions".into());
            }
            let name: Vec<_> = name.iter().copied().chain(std::iter::once(0)).collect();
            let screen_dc = CreateDCW(name.as_ptr(), 0 as _, 0 as _, 0 as _);
            if screen_dc.is_null() {
                return Err("Failed to create dc from monitor name".into());
            }

            // Create a Windows Bitmap, and copy the bits into it
            let dc = CreateCompatibleDC(screen_dc);
            if dc.is_null() {
                DeleteDC(screen_dc);
                return Err("Can't get a Windows display".into());
            }

            let bmp = CreateCompatibleBitmap(screen_dc, width, height);
            if bmp.is_null() {
                DeleteDC(screen_dc);
                DeleteDC(dc);
                return Err("Can't create a Windows buffer".into());
            }

            Ok(Self {
                screen_dc,
                dc,
                bmp,
                width,
                height,
                capture_layered: captureblt_enabled(),
            })
        }
    }

    fn blit(&self, bitmap: HBITMAP) -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            // 见 `captureblt_enabled()`：默认不并入 CAPTUREBLT，避免把系统光标
            // 抓进帧里（GDI 路径下会导致光标闪烁，且鼠标移动即产生新帧）。
            let rop = if self.capture_layered {
                SRCCOPY | CAPTUREBLT
            } else {
                SRCCOPY
            };
            let previous = SelectObject(self.dc, bitmap as _);
            if previous.is_null() || previous == HGDI_ERROR {
                return Err("Can't select Windows buffer".into());
            }
            let copied = BitBlt(
                self.dc,
                0,
                0,
                self.width,
                self.height,
                self.screen_dc,
                0,
                0,
                rop,
            );
            // Capture BitBlt's last error before SelectObject can replace it.
            let copy_error = (copied == 0).then(std::io::Error::last_os_error);
            // GetDIBits requires the bitmap to be deselected from its DC.
            let restored = SelectObject(self.dc, previous);
            if let Some(error) = copy_error {
                return Err(format!(
                    "BitBlt failed to copy {}x{} screen: {error}",
                    self.width, self.height
                )
                .into());
            }
            if restored.is_null() || restored == HGDI_ERROR {
                return Err("Can't deselect Windows buffer".into());
            }

            Ok(())
        }
    }

    fn info(&self) -> BITMAPINFO {
        BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as _,
                biWidth: self.width as _,
                biHeight: -self.height,
                biPlanes: 1,
                biBitCount: (8 * PIXEL_WIDTH) as _,
                biCompression: BI_RGB,
                biSizeImage: 0, // optional for BI_RGB
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        }
    }

    pub fn frame(&self, data: &mut Vec<u8>) -> Result<(), Box<dyn std::error::Error>> {
        self.blit(self.bmp)?;
        unsafe {
            let size = (self.width as usize)
                .checked_mul(self.height as usize)
                .and_then(|pixels| pixels.checked_mul(PIXEL_WIDTH as usize))
                .ok_or("Capture buffer is too large")?;
            data.resize(size, 0);

            let mut bmi = self.info();
            // copy bits into Vec
            let res = GetDIBits(
                self.dc,
                self.bmp,
                0,
                self.height as _,
                data.as_mut_ptr() as _,
                &mut bmi as _,
                DIB_RGB_COLORS,
            );
            if res != self.height {
                return Err("GetDIBits did not return the entire frame".into());
            }
            Ok(())
        }
    }
}

impl Drop for CapturerGDI {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.screen_dc);
            DeleteDC(self.dc);
            DeleteObject(self.bmp as _);
        }
    }
}

// The back section is never exposed until BitBlt has succeeded and GDI has
// finished writing it. This leaves the last published frame readable on both
// duplicate captures and errors, without a 32 MiB copy per 4K frame.
struct Dib {
    bitmap: HBITMAP,
    data: *const u8,
    len: usize,
}

impl Dib {
    fn new(source: &CapturerGDI) -> Option<Self> {
        let len = (source.width as usize)
            .checked_mul(source.height as usize)?
            .checked_mul(PIXEL_WIDTH as usize)?;
        if len > isize::MAX as usize {
            return None;
        }
        let mut data = std::ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(
                source.screen_dc,
                &source.info(),
                DIB_RGB_COLORS,
                &mut data,
                std::ptr::null_mut(),
                0,
            )
        };
        if bitmap.is_null() {
            return None;
        }
        let dib = Self {
            bitmap,
            data: data.cast(),
            len,
        };
        (!data.is_null()).then_some(dib)
    }

    // Only called after a full, flushed blit. Top-down 32-bit rows are DWORD-aligned.
    fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.bitmap as _);
        }
    }
}

enum Surface {
    Direct(Dib),
    Compatible(Vec<u8>),
}

impl Surface {
    fn pixels(&self) -> &[u8] {
        match self {
            Self::Direct(dib) => dib.pixels(),
            Self::Compatible(data) => data,
        }
    }
}

pub(super) struct Stream {
    source: CapturerGDI,
    front: Option<Surface>,
    back: Option<Surface>,
}

impl Stream {
    pub(super) fn new(source: CapturerGDI) -> Self {
        Self {
            source,
            front: None,
            back: None,
        }
    }

    pub(super) fn last(&self) -> std::io::Result<&[u8]> {
        self.front
            .as_ref()
            .map(Surface::pixels)
            .ok_or_else(|| std::io::ErrorKind::WouldBlock.into())
    }

    pub(super) fn next(&mut self) -> std::io::Result<&[u8]> {
        // A failed DXGI retry discards its GDI fallback without taking a frame.
        // Allocate only the surface we're actually about to fill.
        let source = &self.source;
        let back = self.back.get_or_insert_with(|| {
            Dib::new(source)
                .map(Surface::Direct)
                .unwrap_or_else(|| Surface::Compatible(Vec::new()))
        });
        if let Surface::Direct(dib) = back {
            // Some display drivers can only blit to a compatible bitmap.
            if source.blit(dib.bitmap).is_err() || unsafe { GdiFlush() } == 0 {
                *back = Surface::Compatible(Vec::new());
            }
        }
        if let Surface::Compatible(data) = back {
            source
                .frame(data)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::Other, err.to_string()))?;
        }
        if self
            .front
            .as_ref()
            .is_some_and(|front| front.pixels() == back.pixels())
        {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        std::mem::swap(&mut self.front, &mut self.back);
        if matches!(self.front, Some(Surface::Compatible(_)))
            && !matches!(self.back, Some(Surface::Compatible(_)))
        {
            self.back = Some(Surface::Compatible(Vec::new()));
        }
        self.last()
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;

    #[test]
    fn offscreen_colors_keep_their_coordinates() {
        use std::ptr::{null, null_mut};
        use winapi::um::wingdi::{CreateBitmap, SetPixelV};

        unsafe {
            let screen_dc = CreateCompatibleDC(null_mut());
            assert!(!screen_dc.is_null());
            let pattern = CreateBitmap(4, 4, 1, 32, null());
            assert!(!pattern.is_null());
            let previous = SelectObject(screen_dc, pattern as _);
            assert!(!previous.is_null() && previous != HGDI_ERROR);
            let capture = CapturerGDI {
                screen_dc,
                dc: CreateCompatibleDC(screen_dc),
                bmp: CreateCompatibleBitmap(screen_dc, 4, 4),
                width: 4,
                height: 4,
                capture_layered: false,
            };
            assert!(!capture.dc.is_null() && !capture.bmp.is_null());

            let mut data = Vec::with_capacity(4 * 4 * 4);
            let buffer = data.as_ptr();
            for blue in [0x25u8, 0xb9] {
                for y in 0..4u8 {
                    for x in 0..4u8 {
                        let color = u32::from_le_bytes([x * 51, y * 63, blue, 0]);
                        assert_ne!(SetPixelV(screen_dc, x.into(), y.into(), color), 0);
                    }
                }
                capture.frame(&mut data).unwrap();
                assert_eq!(data.as_ptr(), buffer);
                assert_eq!(data.len(), 4 * 4 * 4);
                let mut bottom_up = [0u8; 4 * 4 * 4];
                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as _;
                info.bmiHeader.biWidth = 4;
                info.bmiHeader.biHeight = 4;
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                assert_eq!(
                    GetDIBits(
                        capture.dc,
                        capture.bmp,
                        0,
                        4,
                        bottom_up.as_mut_ptr() as _,
                        &mut info,
                        DIB_RGB_COLORS
                    ),
                    4
                );
                for (row, old_row) in data.chunks_exact(16).zip(bottom_up.rchunks_exact(16)) {
                    assert_eq!(row, old_row);
                }
                for (i, pixel) in data.chunks_exact(4).enumerate() {
                    assert_eq!(&pixel[..3], &[blue, (i / 4) as u8 * 63, (i % 4) as u8 * 51]);
                }
            }
            SelectObject(screen_dc, previous);
            assert_ne!(DeleteObject(pattern as _), 0);
        }
    }

    #[test]
    fn stream_preserves_bgra_last_frame_and_reuses_both_surfaces() {
        use std::ptr::{null, null_mut};
        use winapi::um::wingdi::{CreateBitmap, SetPixelV};

        unsafe {
            let screen_dc = CreateCompatibleDC(null_mut());
            let pattern = CreateBitmap(5, 3, 1, 32, null());
            let previous = SelectObject(screen_dc, pattern as _);
            assert!(!previous.is_null() && previous != HGDI_ERROR);
            let source = CapturerGDI {
                screen_dc,
                dc: CreateCompatibleDC(screen_dc),
                bmp: CreateCompatibleBitmap(screen_dc, 5, 3),
                width: 5,
                height: 3,
                capture_layered: false,
            };
            let mut stream = Stream::new(source);
            assert!(stream.back.is_none() && stream.last().is_err());
            let mut reference = Vec::new();
            for direct in [true, false] {
                if !direct {
                    stream.back = Some(Surface::Compatible(Vec::new()));
                }
                let mut first = null();
                for pass in 0..3 {
                    for y in 0..3 {
                        for x in 0..5 {
                            let color =
                                (y * 59) << 16 | (x * 53) << 8 | (pass + i32::from(!direct) * 5);
                            assert_ne!(SetPixelV(screen_dc, x, y, color as _), 0);
                        }
                    }
                    stream.source.frame(&mut reference).unwrap();
                    let pixels = stream.next().unwrap();
                    assert_eq!(pixels, reference);
                    match pass {
                        0 => first = pixels.as_ptr(),
                        1 => assert_ne!(first, pixels.as_ptr()),
                        _ => assert_eq!(first, pixels.as_ptr()),
                    }
                    assert_eq!(matches!(stream.front, Some(Surface::Direct(_))), direct);
                    assert_eq!(
                        stream.next().unwrap_err().kind(),
                        std::io::ErrorKind::WouldBlock
                    );
                    assert_eq!(stream.last().unwrap(), reference);
                }
                stream.source.screen_dc = null_mut();
                assert!(stream.next().is_err());
                assert_eq!(stream.last().unwrap(), reference);
                stream.source.screen_dc = screen_dc;
            }
            SelectObject(screen_dc, previous);
            assert_ne!(DeleteObject(pattern as _), 0);
        }
    }

    #[test]
    fn failed_blit_restores_bitmap_and_preserves_frame() {
        use std::ptr::{null, null_mut};
        use winapi::um::wingdi::{CreateBitmap, GetCurrentObject, OBJ_BITMAP};

        unsafe {
            let capture = CapturerGDI {
                screen_dc: null_mut(),
                dc: CreateCompatibleDC(null_mut()),
                bmp: CreateBitmap(4, 4, 1, 32, null()),
                width: 4,
                height: 4,
                capture_layered: false,
            };
            assert!(!capture.dc.is_null() && !capture.bmp.is_null());
            let bitmap = GetCurrentObject(capture.dc, OBJ_BITMAP);
            let mut frame = vec![0x7f; 64];
            let error = capture.frame(&mut frame).unwrap_err().to_string();
            assert!(
                error.contains("BitBlt") && error.contains("os error"),
                "{}",
                error
            );
            assert_eq!(GetCurrentObject(capture.dc, OBJ_BITMAP), bitmap);
            assert_eq!(frame, [0x7f; 64]);
        }
    }

    #[test]
    fn test() {
        match Displays::new().unwrap().next() {
            Some(d) => {
                let w = d.width();
                let h = d.height();
                let c = CapturerGDI::new(d.name(), w, h).unwrap();
                let mut data = Vec::new();
                c.frame(&mut data).unwrap();
                assert_eq!(data.len(), w as usize * h as usize * 4);
            }
            _ => {
                assert!(false);
            }
        }
    }
}
