//! Soft light in the accent colours, behind the content of the windows.
//!
//! A gradient would show steps there, because only a few shades lie between its two ends. So the
//! light is painted once, pixel by pixel, with a little noise that hides them.

use slint::{Color, Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;

/// What the light of the small windows was painted for: the surface, both accents, dark or light, and the scale.
type Surroundings = (Color, Color, Color, bool, f32);

thread_local! {
    /// The small windows share their light.
    static SMALL: RefCell<Option<(Surroundings, Image)>> = const { RefCell::new(None) };
}

/// The colours of the main window.
pub(super) struct Colours {
    pub(super) window: Color,
    /// Of the panel about what is going on.
    pub(super) surface: Color,
    pub(super) accent: Color,
    pub(super) accent_2: Color,
    pub(super) dark: bool,
}

/// The pictures of the light in the main window.
pub(super) struct Lights {
    /// In the top left corner of the window.
    pub(super) above: Image,
    /// In its bottom right corner.
    pub(super) below: Image,
}

impl Lights {
    /// Paint them for a screen with `scale` physical pixels for each logical one.
    pub(super) fn new(colours: &Colours, scale: f32, background: bool) -> Self {
        let Colours { window, accent, accent_2, dark, .. } = *colours;
        let light = |colour, x, y, reach, strength| Light { x, y, reach, colour, strength: if dark { strength } else { strength * 0.42 } };
        let above = [light(accent, 60.0, -40.0, 500.0, 0.34), light(accent_2, 520.0, -120.0, 300.0, 0.16)];
        let below = [light(accent_2, 630.0, 420.0, 420.0, 0.2), light(accent, 320.0, 480.0, 320.0, 0.2)];
        Self {
            above: if background { paint((820.0, 460.0), scale, &above, Some(window)) } else { Image::default() },
            // In a small window it reaches over the first one, so the rest of it is clear.
            below: if background { paint((630.0, 380.0), scale, &below, None) } else { Image::default() },
        }
    }

    /// Only the active speed graph needs this texture.
    pub(super) fn panel(colours: &Colours, scale: f32) -> Image {
        let Colours { surface, accent, accent_2, dark, .. } = *colours;
        let k = if dark { 1.0 } else { 0.42 };
        let panel = [
            Light { colour: accent, x: 0.0, y: 30.0, reach: 440.0, strength: 0.44 * k },
            Light { colour: accent_2, x: 250.0, y: 260.0, reach: 210.0, strength: 0.2 * k },
        ];
        paint((470.0, 198.0), scale, &panel, Some(surface))
    }

    /// Of a small window around a download: it falls in from above. It is only painted once for all of them.
    pub(super) fn small(window: Color, accent: Color, accent_2: Color, dark: bool, scale: f32) -> Image {
        let surroundings = (window, accent, accent_2, dark, scale);
        let painted = SMALL.with_borrow(|last| last.as_ref().filter(|last| last.0 == surroundings).map(|last| last.1.clone()));
        painted.unwrap_or_else(|| {
            let strength = if dark { 1.0 } else { 0.55 };
            let lights = [
                Light { colour: accent, x: 40.0, y: -70.0, reach: 300.0, strength: 0.34 * strength },
                Light { colour: accent_2, x: 330.0, y: -150.0, reach: 290.0, strength: 0.34 * strength },
            ];
            let light = paint((620.0, 230.0), scale, &lights, Some(window));
            SMALL.set(Some((surroundings, light.clone())));
            light
        })
    }

    /// No small window is open any more, so nobody needs their light.
    pub(super) fn forget_small() {
        SMALL.set(None);
    }
}

/// One light. Lengths are in logical pixels.
#[derive(Debug, Clone, Copy)]
struct Light {
    x: f32,
    y: f32,
    /// It fades to nothing over this distance.
    reach: f32,
    colour: Color,
    /// From 0 to 1, in the middle.
    strength: f32,
}

/// Paint `lights` in a picture of this size (in logical pixels, `scale` physical ones each), on a
/// surface or on nothing.
fn paint((width, height): (f32, f32), scale: f32, lights: &[Light], surface: Option<Color>) -> Image {
    let (width, height) = ((width * scale).ceil() as u32, (height * scale).ceil() as u32);
    let pixels = (0..width * height).map(|index| {
        let (x, y) = ((index % width) as f32, (index / width) as f32);
        let mut colour = surface.map_or_default(channels);
        for light in lights {
            let (right, down) = ((x / scale - light.x) / light.reach, (y / scale - light.y) / light.reach);
            // Falls off smoothly, and reaches 0 without an edge.
            let strength = light.strength * (1.0 - (right * right + down * down).min(1.0)).powi(2);
            for (channel, towards) in colour.iter_mut().zip(channels(light.colour)) {
                *channel += (towards - *channel) * strength;
            }
        }
        let noise = noise(x, y);
        colour.map(|channel| (channel + noise) as u8)
    });
    if surface.is_some() {
        Image::from_rgb8(fill(width, height, pixels.map(|[red, green, blue, _]| Rgb8Pixel::new(red, green, blue))))
    } else {
        // The light has mixed with nothing, so the colours are multiplied with the opacity already.
        Image::from_rgba8_premultiplied(fill(
            width,
            height,
            pixels.map(|[red, green, blue, alpha]| Rgba8Pixel::new(red, green, blue, alpha)),
        ))
    }
}

fn fill<P: Clone + Default>(width: u32, height: u32, pixels: impl Iterator<Item = P>) -> SharedPixelBuffer<P> {
    let mut picture = SharedPixelBuffer::new(width, height);
    for (place, pixel) in picture.make_mut_slice().iter_mut().zip(pixels) {
        *place = pixel;
    }
    picture
}

/// Red, green, blue and opacity.
fn channels(colour: Color) -> [f32; 4] {
    [colour.red(), colour.green(), colour.blue(), u8::MAX].map(f32::from)
}

/// Evenly spread values from 0 to 1 that differ from each pixel to the next ("interleaved
/// gradient noise").
fn noise(x: f32, y: f32) -> f32 {
    (52.982_918 * (0.067_110_56 * x + 0.005_837_15 * y).fract()).fract()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_windows_share_their_light() {
        let (dark, violet, cyan) = (Color::from_rgb_u8(20, 20, 28), Color::from_rgb_u8(139, 92, 246), Color::from_rgb_u8(34, 211, 238));
        let pixels = |light: &Image| light.to_rgb8().unwrap().as_slice().as_ptr();
        // All of them stay, so that no two can be at the same place.
        let first = Lights::small(dark, violet, cyan, true, 1.0);
        let same = Lights::small(dark, violet, cyan, true, 1.0);
        let larger = Lights::small(dark, violet, cyan, true, 1.5);
        Lights::forget_small();
        let new = Lights::small(dark, violet, cyan, true, 1.5);
        assert_eq!(pixels(&first), pixels(&same));
        assert_ne!(pixels(&first), pixels(&larger));
        assert_ne!(pixels(&larger), pixels(&new));
    }

    #[test]
    fn light_fades_into_the_surface() {
        let (dark, violet) = (Color::from_rgb_u8(11, 12, 18), Color::from_rgb_u8(139, 92, 246));
        let light = Light { x: 0.0, y: 0.0, reach: 40.0, colour: violet, strength: 0.5 };
        let picture = paint((50.0, 50.0), 1.5, &[light], Some(dark)).to_rgb8().unwrap();
        assert_eq!((picture.width(), picture.height()), (75, 75));
        let (first, last) = (picture.as_slice()[0], *picture.as_slice().last().unwrap());
        assert!((74..=76).contains(&first.r) && first.b > 130, "{first:?}");
        assert_eq!(last, Rgb8Pixel { r: 11, g: 12, b: 18 });

        let clear = paint((50.0, 50.0), 1.0, &[light], None).to_rgba8_premultiplied().unwrap();
        let (first, last) = (clear.as_slice()[0], *clear.as_slice().last().unwrap());
        assert!((127..=128).contains(&first.a) && (69..=70).contains(&first.r), "{first:?}");
        assert_eq!(last, Rgba8Pixel::new(0, 0, 0, 0));
        assert!(clear.as_slice().iter().all(|pixel| pixel.b <= pixel.a), "no colour is stronger than its opacity");
    }
}
