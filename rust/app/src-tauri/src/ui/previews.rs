//! Small pictures of finished pictures and videos: the same that Explorer shows.
//!
//! Windows makes them. It opens the file in a process of its own, so a file that was made to do harm
//! never gets into this one. Here only the finished pixels arrive.

use abdm_core::DownloadId;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    ISharedBitmap, IShellItem, IThumbnailCache, LocalThumbnailCache, SHCreateItemFromParsingName, WTS_EXTRACT, WTSAT_ARGB,
};
use windows::core::{Error, HSTRING, Result};

/// So many pictures are kept. A window never shows as many at once.
const MAX_KEPT: usize = 120;
/// So many files wait at most. Who scrolls through a long list does not want to see all of them.
const MAX_WAITING: usize = 40;
/// How round the corners are, for the size of the picture. The same as of the tile with the icon.
const ROUNDNESS: f32 = 0.28;
/// Windows never makes a preview larger than this.
const MAX_SIDE: i32 = 4096;

/// What a preview is of. A file that was downloaded again is another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Of {
    pub(super) id: DownloadId,
    pub(super) finished: i64,
    /// The width and height of the preview, in physical pixels.
    pub(super) size: u32,
}

struct Kept {
    /// Nothing while it is not there yet, or if there is none.
    picture: Image,
    last_used: u64,
}

/// The previews of one window.
pub(super) struct Previews {
    kept: RefCell<HashMap<Of, Kept>>,
    waiting: RefCell<Vec<(Of, PathBuf)>>,
    is_loading: Cell<bool>,
    uses: Cell<u64>,
    /// A preview has come.
    changed: Box<dyn Fn()>,
}

impl Previews {
    pub(super) fn new(changed: impl Fn() + 'static) -> Rc<Self> {
        Rc::new(Self {
            kept: RefCell::default(),
            waiting: RefCell::default(),
            is_loading: Cell::default(),
            uses: Cell::default(),
            changed: Box::new(changed),
        })
    }

    /// The preview of a file. If it is not there yet, it is on its way, and this is empty.
    pub(super) fn picture(self: &Rc<Self>, of: Of, file: impl FnOnce() -> PathBuf) -> Image {
        let now = self.uses.get() + 1;
        self.uses.set(now);
        let mut kept = self.kept.borrow_mut();
        if let Some(kept) = kept.get_mut(&of) {
            kept.last_used = now;
            return kept.picture.clone();
        }
        if kept.len() >= MAX_KEPT {
            kept.retain(|_, kept| now - kept.last_used < MAX_KEPT as u64 / 2);
        }
        kept.insert(of, Kept { picture: Image::default(), last_used: now });
        let mut waiting = self.waiting.borrow_mut();
        waiting.push((of, file()));
        if waiting.len() > MAX_WAITING {
            // It is asked for again when it comes back into view.
            let (forgotten, _) = waiting.remove(0);
            kept.remove(&forgotten);
        }
        if !self.is_loading.replace(true) {
            super::spawn(Rc::clone(self).load_all());
        }
        Image::default()
    }

    /// Load what waits, one after the other. What was asked for last is most likely still in view.
    async fn load_all(self: Rc<Self>) {
        // The window is gone if nobody else has this any more.
        while Rc::strong_count(&self) > 1 {
            let next = self.waiting.borrow_mut().pop();
            let Some((of, file)) = next else { break };
            match super::blocking(move || load(&file, of.size)).await {
                Ok(pixels) => {
                    if let Some(kept) = self.kept.borrow_mut().get_mut(&of) {
                        kept.picture = Image::from_rgba8_premultiplied(pixels);
                    }
                    (self.changed)();
                }
                // The icon stays. Windows cannot open every kind of file, and the file may be gone.
                Err(e) => tracing::debug!("no preview of download {}: {e}", of.id),
            }
        }
        self.is_loading.set(false);
    }
}

/// Ask Windows for the preview of a file, as a square of `size` pixels.
fn load(file: &Path, size: u32) -> Result<SharedPixelBuffer<Rgba8Pixel>> {
    let _com = Com::start()?;
    let file = std::path::absolute(file)?;
    let mut shared: Option<ISharedBitmap> = None;
    // SAFETY: COM is ready on this thread. The path and `shared` live during the calls. Without
    // `WTS_EXTRACTINPROC`, Windows opens the file in another process.
    let (bitmap, format) = unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file.as_path()), None)?;
        let cache: IThumbnailCache = CoCreateInstance(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER)?;
        // A film is wider than it is high, and the middle of it is shown.
        cache.GetThumbnail(&item, size * 2, WTS_EXTRACT, Some(&raw mut shared), None, None)?;
        let shared = shared.as_ref().ok_or_else(Error::empty)?;
        (shared.GetSharedBitmap()?, shared.GetFormat()?)
    };
    // The bitmap belongs to `shared`, which lives until the end of this function.
    let (width, height, mut pixels) = pixels_of(bitmap)?;
    if format != WTSAT_ARGB {
        for pixel in &mut pixels {
            pixel[3] = u8::MAX;
        }
    }
    Ok(square(width, height, &pixels, size))
}

/// The pixels of a bitmap from its top left corner: blue, green, red and opacity.
fn pixels_of(bitmap: HBITMAP) -> Result<(usize, usize, Vec<[u8; 4]>)> {
    let mut about = BITMAP::default();
    // SAFETY: `about` is as large as it says.
    let known = unsafe { GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&raw mut about).cast())) };
    let sides = 1..=MAX_SIDE;
    if known == 0 || !sides.contains(&about.bmWidth) || !sides.contains(&about.bmHeight) {
        return Err(Error::empty());
    }
    let (width, height) = (about.bmWidth as usize, about.bmHeight as usize);
    let mut pixels = vec![[0; 4]; width * height];
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: about.bmWidth,
            // Below 0: from the top.
            biHeight: -about.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: with 32 bits for a pixel, `height` rows of `width` pixels fill `pixels` exactly.
    let rows = unsafe {
        let screen = GetDC(None);
        let rows = GetDIBits(screen, bitmap, 0, about.bmHeight as u32, Some(pixels.as_mut_ptr().cast()), &raw mut info, DIB_RGB_COLORS);
        ReleaseDC(None, screen);
        rows
    };
    if rows == about.bmHeight { Ok((width, height, pixels)) } else { Err(Error::empty()) }
}

/// The middle of a picture as a square of `size` pixels with round corners. The colours are multiplied
/// with the opacity, before and after.
fn square(width: usize, height: usize, pixels: &[[u8; 4]], size: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    let edge = width.min(height) as f32;
    let (left, top) = ((width as f32 - edge) / 2.0, (height as f32 - edge) / 2.0);
    let step = edge / size as f32;
    let mut picture = SharedPixelBuffer::new(size, size);
    for (index, pixel) in picture.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((index as u32 % size) as f32, (index as u32 / size) as f32);
        // The average of all pixels that come together in this one.
        let range = |from: f32, max: usize| {
            let start = (from as usize).min(max - 1);
            start..((from + step).ceil() as usize).clamp(start + 1, max)
        };
        let (columns, rows) = (range(left + x * step, width), range(top + y * step, height));
        let mut sum = [0_u32; 4];
        let mut count = 0;
        for row in rows {
            for from in pixels.get(row * width + columns.start..row * width + columns.end).unwrap_or_default() {
                for (sum, channel) in sum.iter_mut().zip(from) {
                    *sum += u32::from(*channel);
                }
                count += 1;
            }
        }
        let inside = inside(x + 0.5, y + 0.5, size as f32);
        let [blue, green, red, opacity] = sum.map(|sum| (sum as f32 / count.max(1) as f32 * inside).round() as u8);
        *pixel = Rgba8Pixel::new(red.min(opacity), green.min(opacity), blue.min(opacity), opacity);
    }
    picture
}

/// How much of the pixel around this point is inside of a square with round corners, from 0 to 1.
fn inside(x: f32, y: f32, size: f32) -> f32 {
    let radius = size * ROUNDNESS;
    let beyond = |at: f32| (radius - at).max(at - (size - radius)).max(0.0);
    (radius - beyond(x).hypot(beyond(y)) + 0.5).clamp(0.0, 1.0)
}

/// COM is ready on this thread as long as this lives.
struct Com;

impl Com {
    fn start() -> Result<Self> {
        // SAFETY: it is ended again in `drop`, but only if it was started here.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map(|()| Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: this value only exists if COM was started.
        unsafe { CoUninitialize() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_picture_shows_its_middle() {
        // Red, then blue in the middle, then red.
        let (red, blue) = ([0, 0, 255, 255], [255, 0, 0, 255]);
        let pixels: Vec<[u8; 4]> = (0..40 * 20).map(|index| if (10..30).contains(&(index % 40)) { blue } else { red }).collect();
        let picture = square(40, 20, &pixels, 10);
        let at = |x: usize, y: usize| picture.as_slice()[y * 10 + x];
        assert_eq!(at(5, 5), Rgba8Pixel::new(0, 0, 255, 255));
        assert_eq!((at(0, 5), at(9, 5)), (at(5, 5), at(5, 5)));
        assert!(at(0, 0).a < 40, "the corners are round");
        assert!(picture.as_slice().iter().all(|pixel| pixel.b <= pixel.a), "no colour is stronger than its opacity");
    }

    #[test]
    fn small_pictures_grow() {
        let picture = square(1, 3, &[[0; 4], [9, 8, 7, 255], [0; 4]], 8);
        assert_eq!(picture.as_slice()[4 * 8 + 4], Rgba8Pixel::new(7, 8, 9, 255));
    }

    #[test]
    fn windows_makes_a_preview() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("green ü.bmp");
        // The simplest picture there is: 64 by 64 pixels in one colour.
        let mut bytes = b"BM".to_vec();
        for number in [54 + 64 * 64 * 4_u32, 0, 54, 40, 64, 64, 1 | 32 << 16, 0, 64 * 64 * 4, 0, 0, 0, 0] {
            bytes.extend(number.to_le_bytes());
        }
        bytes.extend([10, 200, 30, 255].repeat(64 * 64));
        std::fs::write(&file, bytes).unwrap();
        let picture = load(&file, 38).unwrap();
        let middle = picture.as_slice()[19 * 38 + 19];
        assert!(middle.a == 255 && middle.g.abs_diff(200) < 6 && middle.b < 20 && middle.r < 40, "{middle:?}");
        assert!(load(&folder.path().join("missing.png"), 38).is_err());
        std::fs::write(folder.path().join("broken.png"), b"not a picture").unwrap();
        assert!(load(&folder.path().join("broken.png"), 38).is_err());
    }
}
