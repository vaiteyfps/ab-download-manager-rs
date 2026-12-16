//! File-type icons from Windows (the ones Explorer shows), cached per extension. Only the
//! extension is passed to the shell: no file is opened or read.

use slint::Image;
use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    static CACHE: RefCell<HashMap<String, Image>> = RefCell::default();
}

/// Most extensions kept (each icon is a few KB).
const MAX_CACHED: usize = 256;

fn extension(name: &str) -> String {
    let ext = std::path::Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext.len() <= 16 && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        ext.to_ascii_lowercase()
    } else {
        String::new()
    }
}

/// The icon for a file name (by its extension).
pub fn for_name(name: &str) -> Image {
    let ext = extension(name);
    if let Some(i) = CACHE.with(|c| c.borrow().get(&ext).cloned()) {
        return i;
    }
    let img = imp::load(&ext).unwrap_or_default();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= MAX_CACHED {
            c.clear();
        }
        c.insert(ext, img.clone());
    });
    img
}

/// The icon for a video download.
pub fn video() -> Image {
    for_name("video.mp4")
}

/// The UI thread uses COM (the shell, the folder picker); call it there once.
pub fn init_thread() {
    imp::init_com();
}

#[cfg(windows)]
mod imp {
    use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
    use windows_sys::Win32::Graphics::Gdi::{
        DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    pub fn init_com() {
        // SAFETY: initialises COM for this thread; called once, before any COM use.
        unsafe {
            CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as _);
        }
    }

    pub fn load(ext: &str) -> Option<Image> {
        let name: Vec<u16> = format!("file.{}", if ext.is_empty() { "bin" } else { ext }).encode_utf16().chain(Some(0)).collect();
        // SAFETY: `info` is a plain struct the call fills; with SHGFI_USEFILEATTRIBUTES the
        // shell looks only at the name. Every handle it returns is released below.
        unsafe {
            let mut info: SHFILEINFOW = std::mem::zeroed();
            let ok = SHGetFileInfoW(
                name.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
            );
            if ok == 0 || info.hIcon.is_null() {
                return None;
            }
            let img = icon_pixels(info.hIcon);
            DestroyIcon(info.hIcon);
            img
        }
    }

    /// SAFETY: `icon` must be a valid icon handle.
    unsafe fn icon_pixels(icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON) -> Option<Image> {
        let mut ii: ICONINFO = std::mem::zeroed();
        if GetIconInfo(icon, &mut ii) == 0 {
            return None;
        }
        let result = (|| {
            if ii.hbmColor.is_null() {
                return None;
            }
            let mut bm: BITMAP = std::mem::zeroed();
            if GetObjectW(ii.hbmColor, std::mem::size_of::<BITMAP>() as i32, (&mut bm as *mut BITMAP).cast()) == 0 {
                return None;
            }
            let (w, h) = (bm.bmWidth, bm.bmHeight);
            if !(1..=256).contains(&w) || !(1..=256).contains(&h) {
                return None;
            }
            let color = dib(ii.hbmColor, w, h)?;
            let pixels = color.as_chunks::<4>().0;
            let has_alpha = pixels.iter().any(|p| p[3] != 0);
            let mask = if has_alpha { None } else { dib(ii.hbmMask, w, h) };
            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w as u32, h as u32);
            for (i, (dst, src)) in buf.make_mut_slice().iter_mut().zip(pixels).enumerate() {
                let a = match &mask {
                    // Old-style icons: the mask is white where the icon is transparent.
                    Some(m) => {
                        if m.get(i * 4).copied().unwrap_or(0) == 0 {
                            255
                        } else {
                            0
                        }
                    }
                    None => src[3],
                };
                *dst = Rgba8Pixel { r: src[2], g: src[1], b: src[0], a };
            }
            Some(Image::from_rgba8(buf))
        })();
        if !ii.hbmColor.is_null() {
            DeleteObject(ii.hbmColor);
        }
        if !ii.hbmMask.is_null() {
            DeleteObject(ii.hbmMask);
        }
        result
    }

    /// A bitmap's pixels as top-down 32-bit BGRA.
    unsafe fn dib(bmp: windows_sys::Win32::Graphics::Gdi::HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
        if bmp.is_null() {
            return None;
        }
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut out = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(std::ptr::null_mut());
        let lines = GetDIBits(dc, bmp, 0, h as u32, out.as_mut_ptr().cast(), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(std::ptr::null_mut(), dc);
        (lines == h).then_some(out)
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn init_com() {}
    pub fn load(_: &str) -> Option<slint::Image> {
        None
    }
}
