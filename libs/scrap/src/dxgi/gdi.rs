use std::mem::size_of;
use winapi::{
    shared::windef::{HBITMAP, HDC},
    um::wingdi::{
        BitBlt,
        CreateCompatibleBitmap,
        CreateCompatibleDC,
        CreateDCW,
        DeleteDC,
        DeleteObject,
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
        /* or Enumerate monitors with EnumDisplayMonitors,
        https://stackoverflow.com/questions/34987695/how-can-i-get-an-hmonitor-handle-from-a-display-device-name
            #[no_mangle]
            pub extern "C" fn callback(m: HMONITOR, dc: HDC, rect: LPRECT, lp: LPARAM) -> BOOL {}
        */
        /*
        shared::windef::HMONITOR,
        winuser::{GetMonitorInfoW, GetSystemMetrics, MONITORINFOEXW},
        let mut mi: MONITORINFOEXW = std::mem::MaybeUninit::uninit().assume_init();
        mi.cbSize = size_of::<MONITORINFOEXW>() as _;
        if GetMonitorInfoW(m, &mut mi as *mut MONITORINFOEXW as _) == 0 {
            return Err(format!("Failed to get monitor information of: {:?}", m).into());
        }
        */
        unsafe {
            if name.is_empty() {
                return Err("Empty display name".into());
            }
            if width <= 0 || height <= 0 {
                return Err("Invalid capture dimensions".into());
            }
            let screen_dc = CreateDCW(&name[0], 0 as _, 0 as _, 0 as _);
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

    pub fn frame(&self, data: &mut Vec<u8>) -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            // 见 `captureblt_enabled()`：默认不并入 CAPTUREBLT，避免把系统光标
            // 抓进帧里（GDI 路径下会导致光标闪烁，且鼠标移动即产生新帧）。
            let rop = if self.capture_layered {
                SRCCOPY | CAPTUREBLT
            } else {
                SRCCOPY
            };
            let previous = SelectObject(self.dc, self.bmp as _);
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
                    "BitBlt failed to copy {}x{} screen: {error}", self.width, self.height
                ).into());
            }
            if restored.is_null() || restored == HGDI_ERROR {
                return Err("Can't deselect Windows buffer".into());
            }

            let size = (self.width as usize)
                .checked_mul(self.height as usize)
                .and_then(|pixels| pixels.checked_mul(PIXEL_WIDTH as usize))
                .ok_or("Capture buffer is too large")?;
            data.resize(size, 0);

            let mut bmi = BITMAPINFO {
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
            };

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
                assert_eq!(GetDIBits(capture.dc, capture.bmp, 0, 4,
                    bottom_up.as_mut_ptr() as _, &mut info, DIB_RGB_COLORS), 4);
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
            assert!(error.contains("BitBlt") && error.contains("os error"), "{}", error);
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
