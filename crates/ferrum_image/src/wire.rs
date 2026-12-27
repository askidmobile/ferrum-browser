//! Wire codec for static `ImageResource` artifacts carried between Ferrum
//! processes through the L2 processed-resource cache (T-030).
//!
//! The format is a plain memcpy layout: raw unpremultiplied RGBA bytes for the
//! base image followed by every materialized mip-pyramid level, largest first.
//! Nothing is re-encoded or colour-converted, so a round-trip reproduces the
//! exact pixels bit for bit.
//!
//! Header (`20` bytes, little-endian):
//! - `magic`: `[u8; 4]` = `b"FRIM"` (bytes 0..4).
//! - `version`: `u8` = [`IMAGE_WIRE_VERSION`] (byte 4).
//! - `flags`: `u8` (byte 5) = bit 0 `has_intrinsic_width`, bit 1
//!   `has_intrinsic_height` (the CSS intrinsic-size flags from
//!   `ImageResource`). Other bits must be 0.
//! - `reserved`: `u16` = 0 (bytes 6..8, must be 0).
//! - `width`: `u32` (bytes 8..12), `height`: `u32` (bytes 12..16) of the base
//!   level: non-zero, within [`MAX_IMAGE_DIMENSION`] / [`MAX_IMAGE_PIXELS`].
//! - `levels`: `u32` (bytes 16..20), number of materialized pyramid levels
//!   (`>= 1`).
//!
//! Then a `4 * levels` byte offset table (starting at byte 20): for each level
//! a little-endian `u32` byte offset from the start of the whole buffer (so
//! the base level has offset 20). Level dimensions are derived from the base
//! size by repeated `div_ceil(2)` halving, so only offsets are stored. The
//! data section holds raw RGBA bytes back to back with no padding, and the
//! last level ends exactly at the buffer end (no trailing bytes are accepted).
//!
//! Validation is strict: wrong magic/version/flag bits, zero or oversized
//! dimensions, an offset table that does not describe the computed level sizes
//! exactly, or any leftover bytes produce [`ImageWireError`]. All arithmetic is
//! checked and no input can cause a panic or unbounded allocation.

use crate::resource::{ImageResource, MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS};
use crate::RgbaImage;

pub const IMAGE_WIRE_MAGIC: [u8; 4] = *b"FRIM";
pub const IMAGE_WIRE_VERSION: u8 = 1;
const HEADER_BYTES: usize = 20;
const OFFSET_BYTES: usize = 4;
const FLAG_HAS_WIDTH: u8 = 1 << 0;
const FLAG_HAS_HEIGHT: u8 = 1 << 1;
const KNOWN_FLAGS: u8 = FLAG_HAS_WIDTH | FLAG_HAS_HEIGHT;

/// Largest serialized static image artifact accepted by the decoder, bytes.
/// Mirrors `resource_cache::MAX_IMAGE_BYTES` (24 MiB) plus the fixed
/// header/offset-table slack, which bounds what the L1/L2 processed-resource
/// caches may retain for one image.
pub const MAX_IMAGE_WIRE_BYTES: usize = 24 * 1024 * 1024 + 1024;

/// Reason an image wire blob was rejected. Decoding never panics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageWireError {
    /// Fewer bytes than the fixed header plus offset table.
    Truncated,
    /// Wrong magic or version, or unknown flag/reserved bits.
    BadHeader,
    /// Base width or height is zero, exceeds [`MAX_IMAGE_DIMENSION`], or the
    /// pixel count exceeds [`MAX_IMAGE_PIXELS`].
    BadDimensions,
    /// Level count is zero or larger than the pyramid of the base size.
    BadLevelCount,
    /// A level offset does not point at the start of that computed level, the
    /// total length does not equal the sum of level sizes, or extra bytes
    /// remain after the last level.
    BadLayout,
    /// Declared or computed size exceeds [`MAX_IMAGE_WIRE_BYTES`].
    TooLarge,
    /// The source image is animated (multi-frame); only static images are
    /// cached in the processed-resource layer.
    Animated,
    /// The source image carries origin taint; taint is per-response state and
    /// must never be baked into a shared artifact.
    Tainted,
    /// Allocation failed or the pyramid dimensions are inconsistent.
    Invalid,
}

impl std::fmt::Display for ImageWireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Truncated => "Image wire data is truncated",
            Self::BadHeader => "Invalid image wire header",
            Self::BadDimensions => "Invalid image wire dimensions",
            Self::BadLevelCount => "Invalid image wire level count",
            Self::BadLayout => "Invalid image wire layout",
            Self::TooLarge => "Image wire data exceeds the artifact limit",
            Self::Animated => "Animated images are not serialized",
            Self::Tainted => "Tainted images are not serialized",
            Self::Invalid => "Invalid image wire payload",
        })
    }
}

impl std::error::Error for ImageWireError {}

/// Pyramid dimensions for a base size, largest first, down to the last level
/// whose width or height is `1`. Mirrors the lazy halving in
/// `Level::for_display_with_opacity` / `half_size` (`div_ceil(2)`).
fn pyramid_dimensions(width: u32, height: u32) -> Vec<(u32, u32)> {
    let mut dims = Vec::new();
    let mut w = width;
    let mut h = height;
    loop {
        dims.push((w, h));
        if w <= 1 || h <= 1 {
            break;
        }
        w = w.div_ceil(2);
        h = h.div_ceil(2);
    }
    dims
}

fn level_bytes(width: u32, height: u32) -> Result<usize, ImageWireError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ImageWireError::BadDimensions)
}

/// Shared dimension policy for encoder and decoder: non-zero, within the
/// widest decoder-side limits of this crate ([`MAX_IMAGE_DIMENSION`] per side
/// and [`MAX_IMAGE_PIXELS`] total).
fn dimensions_valid(width: u32, height: u32) -> bool {
    width != 0
        && height != 0
        && width <= MAX_IMAGE_DIMENSION
        && height <= MAX_IMAGE_DIMENSION
        && (width as u64).saturating_mul(height as u64) <= MAX_IMAGE_PIXELS
}

fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at.checked_add(4)?)
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map(u32::from_le_bytes)
}

/// Encodes a static untainted `ImageResource` (base pixels plus every
/// materialized mip level) into the self-describing wire format. Animated or
/// tainted resources return [`ImageWireError::Animated`] /
/// [`ImageWireError::Tainted`], matching the L1 rule that only static
/// untainted images are cached; inconsistent pyramid data, oversized images
/// or allocation failure also return an error.
pub fn encode_image(image: &ImageResource) -> Result<Vec<u8>, ImageWireError> {
    if image.tainted() {
        return Err(ImageWireError::Tainted);
    }
    let levels = image.mip_levels().ok_or(ImageWireError::Animated)?;
    let width = image.width;
    let height = image.height;
    if !dimensions_valid(width, height) {
        return Err(ImageWireError::BadDimensions);
    }
    let dims = pyramid_dimensions(width, height);
    if levels.len() > dims.len() {
        return Err(ImageWireError::BadLayout);
    }
    let table_bytes = levels
        .len()
        .checked_mul(OFFSET_BYTES)
        .ok_or(ImageWireError::TooLarge)?;
    let mut total = HEADER_BYTES
        .checked_add(table_bytes)
        .ok_or(ImageWireError::TooLarge)?;
    let mut offsets = Vec::with_capacity(levels.len());
    for (level, &(w, h)) in levels.iter().zip(dims.iter()) {
        if level.width != w || level.height != h || level.data.len() != level_bytes(w, h)? {
            return Err(ImageWireError::BadLayout);
        }
        offsets.push(u32::try_from(total).map_err(|_| ImageWireError::TooLarge)?);
        total = total
            .checked_add(level.data.len())
            .filter(|&n| n <= MAX_IMAGE_WIRE_BYTES)
            .ok_or(ImageWireError::TooLarge)?;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| ImageWireError::Invalid)?;
    out.extend_from_slice(&IMAGE_WIRE_MAGIC);
    out.push(IMAGE_WIRE_VERSION);
    let (has_w, has_h) = image.has_intrinsic_size();
    let mut flags = 0u8;
    if has_w {
        flags |= FLAG_HAS_WIDTH;
    }
    if has_h {
        flags |= FLAG_HAS_HEIGHT;
    }
    out.push(flags);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&(levels.len() as u32).to_le_bytes());
    for offset in offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for level in levels {
        out.extend_from_slice(&level.data);
    }
    Ok(out)
}

/// Decodes a wire blob back into an untainted static `ImageResource`. Every
/// structural property is validated; any mismatch is an error, never a panic.
pub fn decode_image(bytes: &[u8]) -> Result<ImageResource, ImageWireError> {
    if bytes.len() < HEADER_BYTES {
        return Err(ImageWireError::Truncated);
    }
    if bytes[0..4] != IMAGE_WIRE_MAGIC || bytes[4] != IMAGE_WIRE_VERSION {
        return Err(ImageWireError::BadHeader);
    }
    let flags = bytes[5];
    if flags & !KNOWN_FLAGS != 0 || u16::from_le_bytes([bytes[6], bytes[7]]) != 0 {
        return Err(ImageWireError::BadHeader);
    }
    let width = read_u32(bytes, 8).ok_or(ImageWireError::Truncated)?;
    let height = read_u32(bytes, 12).ok_or(ImageWireError::Truncated)?;
    if !dimensions_valid(width, height) {
        return Err(ImageWireError::BadDimensions);
    }
    let level_count = read_u32(bytes, 16).ok_or(ImageWireError::Truncated)? as usize;
    if level_count == 0 {
        return Err(ImageWireError::BadLevelCount);
    }
    let dims = pyramid_dimensions(width, height);
    if level_count > dims.len() {
        return Err(ImageWireError::BadLevelCount);
    }
    let table_bytes = level_count
        .checked_mul(OFFSET_BYTES)
        .ok_or(ImageWireError::BadLayout)?;
    let data_start = HEADER_BYTES
        .checked_add(table_bytes)
        .ok_or(ImageWireError::BadLayout)?;
    if bytes.len() < data_start {
        return Err(ImageWireError::Truncated);
    }
    if bytes.len() > MAX_IMAGE_WIRE_BYTES {
        return Err(ImageWireError::TooLarge);
    }
    // The level layout is fully derived from the base dimensions: each level
    // starts where the previous one ended, with no padding, and the last level
    // ends exactly at the buffer end.
    let mut expected_offsets = Vec::with_capacity(level_count);
    let mut cursor = data_start;
    for &(w, h) in &dims[..level_count] {
        expected_offsets.push(cursor);
        let len = level_bytes(w, h)?;
        cursor = cursor
            .checked_add(len)
            .ok_or(ImageWireError::TooLarge)?;
    }
    if cursor > MAX_IMAGE_WIRE_BYTES {
        return Err(ImageWireError::TooLarge);
    }
    if cursor != bytes.len() {
        return Err(ImageWireError::BadLayout);
    }
    for (i, &expected) in expected_offsets.iter().enumerate() {
        let declared = read_u32(bytes, HEADER_BYTES + i * OFFSET_BYTES)
            .ok_or(ImageWireError::Truncated)? as usize;
        if declared != expected {
            return Err(ImageWireError::BadLayout);
        }
    }
    let mut levels = Vec::new();
    levels
        .try_reserve_exact(level_count)
        .map_err(|_| ImageWireError::Invalid)?;
    for (i, &(w, h)) in dims[..level_count].iter().enumerate() {
        let start = expected_offsets[i];
        let len = level_bytes(w, h)?;
        let slice = bytes
            .get(start..start.checked_add(len).ok_or(ImageWireError::BadLayout)?)
            .ok_or(ImageWireError::Truncated)?;
        let mut data = Vec::new();
        data.try_reserve_exact(len)
            .map_err(|_| ImageWireError::Invalid)?;
        data.extend_from_slice(slice);
        levels.push(RgbaImage {
            width: w,
            height: h,
            data,
        });
    }
    let has_w = flags & FLAG_HAS_WIDTH != 0;
    let has_h = flags & FLAG_HAS_HEIGHT != 0;
    ImageResource::from_mip_levels(levels, (has_w, has_h)).map_err(|_| ImageWireError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png() -> Vec<u8> {
        // 4x4 RGBA PNG produced by the crate's own encoder, then decoded back
        // through the format detection path so the test starts from real pixels.
        let mut img = RgbaImage::new(4, 4);
        img.set_pixel(0, 0, [255, 0, 0, 255]);
        img.set_pixel(3, 3, [0, 128, 255, 200]);
        img.set_pixel(1, 2, [10, 20, 30, 40]);
        img.encode_png()
    }

    #[test]
    fn png_image_roundtrip_preserves_pixels_levels_and_flags() {
        let png = sample_png();
        // Decode through the public resource path used by the browser, so the
        // test covers the real PNG decoder output rather than manual pixels.
        let resource =
            crate::decode_image_resource(&png).expect("PNG should decode to a resource");
        let decoded = crate::decode_image(&png).expect("PNG should decode");
        assert_eq!(&resource.data[..], &decoded.data[..]);
        let source = resource.with_intrinsic_size_flags(true, false);
        // Materialize the 2x2 level (target 2 px * 1.75 = 3.5 descends from 4x4
        // to 2x2 and stops there).
        let small_source = source.for_display(2., 2.).clone();
        assert_eq!((small_source.width, small_source.height), (2, 2));
        let encoded = encode_image(&source).expect("static image should encode");
        let restored = decode_image(&encoded).expect("encoded image should decode");
        assert_eq!((restored.width, restored.height), (decoded.width, decoded.height));
        assert_eq!(restored.has_intrinsic_size(), (true, false));
        assert!(!restored.tainted());
        assert!(!restored.is_animated());
        assert_eq!(&restored.data[..], &decoded.data[..]);
        // The pre-materialized pyramid level survives byte-identically.
        let restored_small = restored.for_display(2., 2.).clone();
        assert_eq!(
            (restored_small.width, restored_small.height),
            (small_source.width, small_source.height)
        );
        assert_eq!(restored_small.data, small_source.data);

        // Smallest images encode at least the base level and still round-trip.
        let tiny = ImageResource::from(RgbaImage::new(1, 1));
        let encoded_tiny = encode_image(&tiny).expect("1x1 should encode");
        let restored_tiny = decode_image(&encoded_tiny).unwrap();
        assert_eq!((restored_tiny.width, restored_tiny.height), (1, 1));
        assert_eq!(restored_tiny.data, vec![0; 4]);

        // A non-square image with an odd side exercises div_ceil halving.
        let mut odd = RgbaImage::new(5, 3);
        for (i, px) in odd.data.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[(i % 251) as u8, 11, 22, 255]);
        }
        let odd_res = ImageResource::from(odd);
        // Materialize the first smaller levels (5x3 -> 3x2 -> 2x1).
        let odd_small = odd_res.for_display(1., 1.).clone();
        assert_eq!((odd_small.width, odd_small.height), (2, 1));
        let odd_round = decode_image(&encode_image(&odd_res).unwrap()).unwrap();
        assert_eq!((odd_round.width, odd_round.height), (5, 3));
        assert_eq!(odd_round.data, odd_res.data);
        // Materialized and lazily built smaller levels match the original halving.
        for (w, h) in [(2., 2.), (5., 5.), (1., 1.)] {
            assert_eq!(
                odd_round.for_display(w, h).data,
                odd_res.for_display(w, h).data
            );
        }
    }

    #[test]
    fn animated_images_are_not_serialized() {
        let frames = vec![
            crate::AnimationFrame {
                image: RgbaImage::new(2, 2),
                delay_ms: 10,
            },
            crate::AnimationFrame {
                image: RgbaImage::new(2, 2),
                delay_ms: 10,
            },
        ];
        let animated = ImageResource::from_frames(frames, 0).unwrap();
        assert_eq!(encode_image(&animated), Err(ImageWireError::Animated));
        // Tainted images are per-response state and are never serialized.
        let tainted = ImageResource::from(RgbaImage::new(2, 2)).with_origin_taint(true);
        assert_eq!(encode_image(&tainted), Err(ImageWireError::Tainted));
    }

    #[test]
    fn malformed_wire_data_is_rejected_without_panics() {
        let source = ImageResource::from(RgbaImage::new(2, 2));
        let valid = encode_image(&source).unwrap();
        assert!(decode_image(&valid).is_ok());

        // Empty and short buffers.
        assert_eq!(decode_image(&[]).err(), Some(ImageWireError::Truncated));
        for len in 0..valid.len() {
            assert!(decode_image(&valid[..len]).is_err(), "prefix {len} must fail");
        }
        // Wrong magic and version.
        let mut bad = valid.clone();
        bad[0] ^= 0xFF;
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadHeader));
        let mut bad = valid.clone();
        bad[4] = 2;
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadHeader));
        // Unknown flag / reserved bits.
        let mut bad = valid.clone();
        bad[5] |= 0x80;
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadHeader));
        let mut bad = valid.clone();
        bad[6] = 1;
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadHeader));
        // Wrong declared width/height (data no longer matches layout).
        let mut bad = valid.clone();
        bad[8..12].copy_from_slice(&3u32.to_le_bytes());
        assert!(matches!(
            decode_image(&bad),
            Err(ImageWireError::BadLayout) | Err(ImageWireError::BadDimensions)
        ));
        // Trailing byte.
        let mut longer = valid.clone();
        longer.push(0);
        assert_eq!(decode_image(&longer).err(), Some(ImageWireError::BadLayout));
        // Oversized dimensions and zero dimensions.
        let mut bad = valid.clone();
        bad[8..12].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadDimensions));
        let mut bad = valid.clone();
        bad[8..12].copy_from_slice(&(MAX_IMAGE_DIMENSION + 1).to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadDimensions));
        let mut bad = valid.clone();
        bad[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        bad[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadDimensions));
        // Zero level count and a level count that overruns the pyramid.
        let mut bad = valid.clone();
        bad[16..20].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadLevelCount));
        let mut bad = valid.clone();
        bad[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_image(&bad).is_err());
        // A level offset that does not match the computed layout.
        let mut bad = valid.clone();
        bad[20..24].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadLayout));
        // Every truncated or single-byte-mutated form must never panic.
        for i in 0..valid.len() {
            let mut mutated = valid.clone();
            mutated[i] ^= 0x55;
            let _ = decode_image(&mutated);
        }
    }

    #[test]
    fn decoder_rejects_mismatched_pyramid_level_lengths() {
        // Materialize all three levels (4x4, 2x2, 1x1), then declare only two:
        // the payload now carries one extra level, which must be rejected as a
        // layout mismatch rather than silently truncated.
        let mut img = RgbaImage::new(4, 4);
        for (i, px) in img.data.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[i as u8, 0, 0, 255]);
        }
        let res = ImageResource::from(img);
        let _ = res.for_display(1., 1.);
        let valid = encode_image(&res).unwrap();
        let mut bad = valid.clone();
        bad[16..20].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadLayout));
        // Conversely, claiming four levels for a 4x4 base overruns the pyramid.
        let mut bad = valid.clone();
        bad[16..20].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadLevelCount));
        // Claiming one level with the three-level payload leaves trailing bytes.
        let mut bad = valid.clone();
        bad[16..20].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(decode_image(&bad).err(), Some(ImageWireError::BadLayout));
    }
}
