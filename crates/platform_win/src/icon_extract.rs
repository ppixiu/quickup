//! Windows 文件/可执行程序原生图标提取模块
//!
//! 通过 Win32 `SHGetFileInfoW` + `GetIconInfo` + `GetDIBits` 提取 `.exe`/`.lnk`/`.ico` 等文件的
//! 32 位 BGRA 图标像素数据，并通过 RAII 守卫确保所有 `HICON`/`HBITMAP`/`HDC` 句柄零泄漏。

use std::path::Path;

/// 提取出的文件原生图标像素数据（32 位 BGRA 布局，与 GPUI `RenderImage` 完全一致）
#[derive(Debug, Clone)]
pub struct ExtractedIcon {
    pub width: u32,
    pub height: u32,
    /// 长度为 `width * height * 4` 的 BGRA 字节序列
    pub bgra_pixels: Vec<u8>,
}

/// 判断给定路径是否值得提取 Windows 原生可执行/应用图标
pub fn should_extract_native_icon(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe" | "lnk" | "ico" | "msi" | "appref-ms" | "url" | "cpl" | "scr"
    )
}

/// 从磁盘路径提取 Windows 原生 32 位 BGRA 图标（建议在后台线程调用，避免阻塞 UI 渲染）
#[cfg(windows)]
pub fn extract_file_icon(path: &Path) -> Option<ExtractedIcon> {
    use std::ffi::OsStr;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::core::PCWSTR;

    if !path.exists() {
        return None;
    }

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut shfi = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut shfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };

    if ok == 0 || shfi.hIcon.is_invalid() {
        return None;
    }

    let _icon_guard = IconGuard(shfi.hIcon);
    hicon_to_bgra(shfi.hIcon)
}

#[cfg(not(windows))]
pub fn extract_file_icon(_path: &Path) -> Option<ExtractedIcon> {
    None
}

#[cfg(windows)]
struct IconGuard(windows::Win32::UI::WindowsAndMessaging::HICON);

#[cfg(windows)]
impl Drop for IconGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(self.0);
            }
        }
    }
}

#[cfg(windows)]
struct BitmapGuard(windows::Win32::Graphics::Gdi::HBITMAP);

#[cfg(windows)]
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(self.0.into());
            }
        }
    }
}

#[cfg(windows)]
struct ScreenDcGuard(windows::Win32::Graphics::Gdi::HDC);

#[cfg(windows)]
impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, self.0);
            }
        }
    }
}

/// 将 `HICON` 解码为自顶向下的 32 位 BGRA 像素缓冲（兼容无 Alpha 通道的传统图标掩码）
#[cfg(windows)]
fn hicon_to_bgra(hicon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<ExtractedIcon> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetObjectW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(hicon, &mut info).ok()? };
    let _color_guard = BitmapGuard(info.hbmColor);
    let _mask_guard = BitmapGuard(info.hbmMask);

    if info.hbmColor.is_invalid() {
        return None;
    }

    let mut bmp = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            info.hbmColor.into(),
            size_of::<BITMAP>() as i32,
            Some((&mut bmp as *mut BITMAP).cast::<c_void>()),
        )
    };
    if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 || bmp.bmWidth > 256 || bmp.bmHeight > 256
    {
        return None;
    }

    let width = bmp.bmWidth as u32;
    let height = bmp.bmHeight as u32;
    let byte_len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    let mut pixels = vec![0u8; byte_len];

    let hdc = unsafe { GetDC(None) };
    if hdc.is_invalid() {
        return None;
    }
    let _dc_guard = ScreenDcGuard(hdc);

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // 负高度表示自顶向下扫描，与 GPU 纹理坐标一致
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let lines = unsafe {
        GetDIBits(
            hdc,
            info.hbmColor,
            0,
            height,
            Some(pixels.as_mut_ptr().cast::<c_void>()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return None;
    }

    // 兼容传统 24 位无 Alpha 通道的旧式程序图标：用 `hbmMask` 补回透明度
    let all_zero_alpha = pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 0);
    if all_zero_alpha && !info.hbmMask.is_invalid() {
        let mut mask = vec![0u8; byte_len];
        let mask_lines = unsafe {
            GetDIBits(
                hdc,
                info.hbmMask,
                0,
                height,
                Some(mask.as_mut_ptr().cast::<c_void>()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if mask_lines > 0 {
            for (px, m) in pixels
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(mask.as_chunks::<4>().0.iter())
            {
                if m[0] == 0 {
                    px[3] = 255;
                } else {
                    *px = [0, 0, 0, 0];
                }
            }
        } else {
            for px in pixels.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
    }

    Some(ExtractedIcon {
        width,
        height,
        bgra_pixels: pixels,
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn extract_windows_builtin_exe_icon() {
        let candidates = [
            PathBuf::from(r"C:\Windows\explorer.exe"),
            PathBuf::from(r"C:\Windows\System32\notepad.exe"),
        ];
        let target = candidates
            .iter()
            .find(|p| p.exists())
            .expect("Windows 系统目录应存在 explorer.exe 或 notepad.exe");

        assert!(should_extract_native_icon(target));
        let icon = extract_file_icon(target).expect("应成功提取系统 exe 图标");
        assert!(icon.width >= 16 && icon.height >= 16);
        assert_eq!(icon.bgra_pixels.len(), (icon.width * icon.height * 4) as usize);
        assert!(
            icon.bgra_pixels.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
            "提取出的图标不应全透明"
        );
    }
}
