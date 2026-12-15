//! Immutable decoded images shared between the document, layout and script.
//! Lazily filter the source before bilinear sampling when reducing a large
//! photo to a thumbnail. Mutating canvas pixels never changes this pyramid.
use super::RgbaImage;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone)]
pub struct ImageResource(Arc<Level>, bool);

#[derive(Debug)]
struct Level {
    image: RgbaImage,
    smaller: OnceLock<Box<Level>>,
}

impl From<RgbaImage> for ImageResource {
    fn from(image: RgbaImage) -> Self {
        Self(
            Arc::new(Level {
                image,
                smaller: OnceLock::new(),
            }),
            false,
        )
    }
}

impl Deref for ImageResource {
    type Target = RgbaImage;

    fn deref(&self) -> &Self::Target {
        &self.0.image
    }
}

impl ImageResource {
    /// Taint follows the decoded pixels through aliases, thumbnails and
    /// redirects, independently of the attributes on a later DOM element.
    pub fn with_origin_taint(mut self, taint: bool) -> Self {
        self.1 |= taint;
        self
    }
    pub fn tainted(&self) -> bool {
        self.1
    }
    pub fn for_display(&self, width: f32, height: f32) -> &RgbaImage {
        let mut level = self.0.as_ref();
        while level.image.width >= 2
            && level.image.height >= 2
            && level.image.width as f32 >= width.max(1.) * 1.75
            && level.image.height as f32 >= height.max(1.) * 1.75
        {
            level = level.smaller.get_or_init(|| {
                Box::new(Level {
                    image: half_size(&level.image),
                    smaller: OnceLock::new(),
                })
            });
        }
        &level.image
    }
}

fn half_size(src: &RgbaImage) -> RgbaImage {
    let mut dst = RgbaImage::new(src.width.div_ceil(2), src.height.div_ceil(2));
    let stride = src.width as usize * 4;
    for (y, row) in dst
        .data
        .chunks_exact_mut(dst.width as usize * 4)
        .enumerate()
    {
        let top = y * 2 * stride;
        let bot = (top + stride).min(src.data.len() - stride);
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let left = x * 8;
            let right = (left + 4).min(stride - 4);
            let a = &src.data[top + left..][..4];
            let b = &src.data[top + right..][..4];
            let c = &src.data[bot + left..][..4];
            let d = &src.data[bot + right..][..4];
            let alpha = a[3] as u32 + b[3] as u32 + c[3] as u32 + d[3] as u32;
            px[3] = ((alpha + 2) / 4) as u8;
            if alpha == 1020 {
                for k in 0..3 {
                    px[k] = ((a[k] as u16 + b[k] as u16 + c[k] as u16 + d[k] as u16 + 2) / 4) as u8;
                }
            } else if alpha != 0 {
                for k in 0..3 {
                    let sum = [a, b, c, d]
                        .iter()
                        .map(|p| p[k] as u32 * p[3] as u32)
                        .sum::<u32>();
                    px[k] = ((sum + alpha / 2) / alpha) as u8;
                }
            }
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_thumbnails_share_pixels_and_ignore_transparent_rgb() {
        let mut src = RgbaImage::new(5, 5);
        for px in src.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 255, 0, 0]);
        }
        src.set_pixel(0, 0, [255, 0, 0, 255]);
        src.set_pixel(4, 4, [0, 0, 255, 255]);
        let a = ImageResource::from(src);
        let b = a.clone();
        let small = a.for_display(2.5, 2.5);
        assert_eq!((small.width, small.height), (3, 3));
        assert_eq!(small.get_pixel(0, 0), [255, 0, 0, 64]);
        assert_eq!(small.get_pixel(2, 2), [0, 0, 255, 255]);
        assert!(std::ptr::eq(small, b.for_display(2., 2.)));
        assert!(std::ptr::eq(&*a, b.for_display(5., 5.)));
    }
}
