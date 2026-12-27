//! Immutable decoded images shared between the document, layout and script.
//! Lazily filter the source before bilinear sampling when reducing a large
//! photo to a thumbnail. Mutating canvas pixels never changes this pyramid.
//!
//! Static single-frame images use a zero-overhead `Static` representation.
//! Multi-frame animated images (GIF / WebP / APNG) store pre-composited RGBA
//! frames with per-frame lazy thumbnail pyramids and bounded memory limits.
use super::RgbaImage;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

/// Maximum number of frames retained for a single animated image.
pub const MAX_ANIMATION_FRAMES: usize = 2048;

/// Maximum total decoded RGBA bytes across all frames of a single animated image (64 MiB).
pub const MAX_ANIMATION_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Largest width or height accepted for a serialized static image artifact.
/// Matches the widest decoder bound in this crate (WebP and WIC accept up to
/// 16384 per side; PNG/JPEG/GIF/BMP cap at 8192).
pub const MAX_IMAGE_DIMENSION: u32 = 16384;

/// Largest pixel count accepted for a serialized static image artifact.
/// Matches the WebP decoder bound (64 megapixels).
pub const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;

/// A single pre-composited frame of an animated image.
#[derive(Debug, Clone)]
pub struct AnimationFrame {
    pub image: RgbaImage,
    pub delay_ms: u32,
}

#[derive(Debug, Clone)]
pub struct ImageResource {
    inner: ResourceInner,
    tainted: bool,
    has_intrinsic_size: (bool, bool),
}

#[derive(Debug, Clone)]
enum ResourceInner {
    /// Zero-overhead fast path for static single-frame images.
    Static(Arc<Level>),
    /// Multi-frame animated image with independent per-instance frame cursor.
    Animated {
        data: Arc<AnimatedImage>,
        frame: usize,
    },
}

#[derive(Debug)]
struct Level {
    image: RgbaImage,
    opaque: bool,
    smaller: OnceLock<Box<Level>>,
}

#[inline]
fn is_rgba_opaque(data: &[u8]) -> bool {
    const MASK: u64 = 0xFF00_0000_FF00_0000;
    let mut chunks = data.chunks_exact(32);
    for c in &mut chunks {
        let w0 = u64::from_le_bytes(c[0..8].try_into().unwrap());
        let w1 = u64::from_le_bytes(c[8..16].try_into().unwrap());
        let w2 = u64::from_le_bytes(c[16..24].try_into().unwrap());
        let w3 = u64::from_le_bytes(c[24..32].try_into().unwrap());
        if (w0 & w1 & w2 & w3 & MASK) != MASK {
            return false;
        }
    }
    chunks.remainder().chunks_exact(4).all(|px| px[3] == 255)
}

impl Level {
    fn retained_bytes(&self) -> usize {
        let mut total = self.image.data.len();
        if let Some(smaller) = self.smaller.get() {
            total = total.saturating_add(smaller.retained_bytes());
        }
        total
    }

    #[inline]
    fn new(image: RgbaImage) -> Self {
        let opaque = is_rgba_opaque(&image.data);
        Self {
            image,
            opaque,
            smaller: OnceLock::new(),
        }
    }

    #[inline]
    fn for_display_with_opacity(&self, width: f32, height: f32) -> (&RgbaImage, bool) {
        let mut level = self;
        let target_w = width.max(1.) * 1.75;
        let target_h = height.max(1.) * 1.75;
        while level.image.width >= 2
            && level.image.height >= 2
            && level.image.width as f32 >= target_w
            && level.image.height as f32 >= target_h
        {
            let parent_opaque = level.opaque;
            level = level.smaller.get_or_init(|| {
                let (image, opaque) = half_size(&level.image, parent_opaque);
                Box::new(Level {
                    image,
                    opaque,
                    smaller: OnceLock::new(),
                })
            });
        }
        (&level.image, level.opaque)
    }
}

#[derive(Debug)]
struct AnimatedFrameLevel {
    level: Level,
    delay_ms: u32,
}

#[derive(Debug)]
struct AnimatedImage {
    frames: Vec<AnimatedFrameLevel>,
    /// Optional distinct default image (e.g. APNG `IDAT` when no `fcTL` precedes `IDAT`).
    /// When `None`, `frames[0]` is the default image.
    default_image: Option<RgbaImage>,
    /// Total number of plays (`0` = infinite, `1` = play once, `N` = play `N` times).
    loop_count: u32,
    total_bytes: usize,
}

impl From<RgbaImage> for ImageResource {
    fn from(image: RgbaImage) -> Self {
        Self {
            inner: ResourceInner::Static(Arc::new(Level::new(image))),
            tainted: false,
            has_intrinsic_size: (true, true),
        }
    }
}

impl Deref for ImageResource {
    type Target = RgbaImage;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match &self.inner {
            ResourceInner::Static(level) => &level.image,
            ResourceInner::Animated { data, frame } => &data.frames[*frame].level.image,
        }
    }
}

impl ImageResource {
    /// Builds an `ImageResource` from one or more composited frames.
    ///
    /// - Single-frame inputs automatically take the zero-overhead `Static` fast path.
    /// - `loop_count` is the total number of plays (`0` = infinite, `1` = play once, etc.).
    /// - Enforces `MAX_ANIMATION_FRAMES` and `MAX_ANIMATION_TOTAL_BYTES` with fallible allocation.
    pub fn from_frames(frames: Vec<AnimationFrame>, loop_count: u32) -> Result<Self, String> {
        Self::from_frames_with_limits(
            frames,
            loop_count,
            MAX_ANIMATION_FRAMES,
            MAX_ANIMATION_TOTAL_BYTES,
        )
    }

    pub(crate) fn from_frames_with_limits(
        frames: Vec<AnimationFrame>,
        loop_count: u32,
        max_frames: usize,
        max_total_bytes: usize,
    ) -> Result<Self, String> {
        Self::from_frames_with_default_and_limits(
            frames,
            None,
            loop_count,
            max_frames,
            max_total_bytes,
        )
    }

    pub(crate) fn from_frames_with_default_and_limits(
        frames: Vec<AnimationFrame>,
        default_image: Option<RgbaImage>,
        loop_count: u32,
        max_frames: usize,
        max_total_bytes: usize,
    ) -> Result<Self, String> {
        if frames.is_empty() {
            return Err(String::from("Animated image contains no frames"));
        }
        if frames.len() == 1 && default_image.is_none() {
            let first = frames.into_iter().next().unwrap();
            return Ok(Self::from(first.image));
        }
        if frames.len() > max_frames {
            return Err(format!(
                "Animated image frame count {} exceeds limit {}",
                frames.len(),
                max_frames
            ));
        }

        let (canvas_w, canvas_h) = (frames[0].image.width, frames[0].image.height);
        let expected_len = (canvas_w as usize)
            .checked_mul(canvas_h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| String::from("Animated image dimensions overflow"))?;
        let mut total_bytes = 0usize;
        if let Some(ref def) = default_image {
            if def.width != canvas_w || def.height != canvas_h || def.data.len() != expected_len {
                return Err(String::from("Animated image default bitmap dimension mismatch"));
            }
            total_bytes = total_bytes
                .checked_add(def.data.len())
                .filter(|&n| n <= max_total_bytes)
                .ok_or_else(|| {
                    format!(
                        "Animated image decoded bytes exceed limit {} bytes",
                        max_total_bytes
                    )
                })?;
        }
        for f in &frames {
            if f.image.width != canvas_w || f.image.height != canvas_h || f.image.data.len() != expected_len {
                return Err(String::from("Animated image frame dimension mismatch"));
            }
            total_bytes = total_bytes
                .checked_add(f.image.data.len())
                .filter(|&n| n <= max_total_bytes)
                .ok_or_else(|| {
                    format!(
                        "Animated image decoded bytes exceed limit {} bytes",
                        max_total_bytes
                    )
                })?;
        }

        let mut levels = Vec::new();
        levels
            .try_reserve_exact(frames.len())
            .map_err(|_| String::from("Animated image frame table allocation failed"))?;
        for f in frames {
            levels.push(AnimatedFrameLevel {
                level: Level::new(f.image),
                delay_ms: f.delay_ms.max(1),
            });
        }

        Ok(Self {
            inner: ResourceInner::Animated {
                data: Arc::new(AnimatedImage {
                    frames: levels,
                    default_image,
                    loop_count,
                    total_bytes,
                }),
                frame: 0,
            },
            tainted: false,
            has_intrinsic_size: (true, true),
        })
    }

    pub fn with_intrinsic_size_flags(mut self, has_width: bool, has_height: bool) -> Self {
        self.has_intrinsic_size = (has_width, has_height);
        self
    }

    #[inline]
    pub fn has_intrinsic_size(&self) -> (bool, bool) {
        self.has_intrinsic_size
    }

    /// Taint follows the decoded pixels through aliases, thumbnails and
    /// redirects, independently of the attributes on a later DOM element.
    pub fn with_origin_taint(mut self, taint: bool) -> Self {
        self.tainted |= taint;
        self
    }

    pub fn tainted(&self) -> bool {
        self.tainted
    }

    #[inline]
    pub fn is_animated(&self) -> bool {
        match &self.inner {
            ResourceInner::Static(_) => false,
            ResourceInner::Animated { data, .. } => data.frames.len() > 1,
        }
    }

    /// Returns the default static bitmap for canvas image sources (`drawImage` / `createPattern`),
    /// independent of the current animation playback cursor: the distinct default image when one
    /// exists (e.g. APNG `IDAT` outside the animation sequence), otherwise the first frame.
    #[inline]
    pub fn default_image(&self) -> &RgbaImage {
        match &self.inner {
            ResourceInner::Static(level) => &level.image,
            ResourceInner::Animated { data, .. } => data
                .default_image
                .as_ref()
                .unwrap_or(&data.frames[0].level.image),
        }
    }

    #[inline]
    pub fn frame_count(&self) -> usize {
        match &self.inner {
            ResourceInner::Static(_) => 1,
            ResourceInner::Animated { data, .. } => data.frames.len(),
        }
    }

    /// Total number of animation plays (`0` = infinite, `1` = play once, `N` = play `N` times).
    #[inline]
    pub fn loop_count(&self) -> u32 {
        match &self.inner {
            ResourceInner::Static(_) => 0,
            ResourceInner::Animated { data, .. } => data.loop_count,
        }
    }

    #[inline]
    pub fn frame_index(&self) -> usize {
        match &self.inner {
            ResourceInner::Static(_) => 0,
            ResourceInner::Animated { frame, .. } => *frame,
        }
    }

    /// Updates the active frame index. Returns `true` if the displayed frame changed.
    #[inline]
    pub fn set_frame_index(&mut self, index: usize) -> bool {
        match &mut self.inner {
            ResourceInner::Static(_) => false,
            ResourceInner::Animated { data, frame } => {
                let next = index.min(data.frames.len() - 1);
                if *frame != next {
                    *frame = next;
                    true
                } else {
                    false
                }
            }
        }
    }

    #[inline]
    pub fn frame_delay_ms(&self, index: usize) -> Option<u32> {
        match &self.inner {
            ResourceInner::Static(_) => None,
            ResourceInner::Animated { data, .. } => data.frames.get(index).map(|f| f.delay_ms),
        }
    }

    #[inline]
    pub fn current_delay_ms(&self) -> Option<u32> {
        match &self.inner {
            ResourceInner::Static(_) => None,
            ResourceInner::Animated { data, frame } => Some(data.frames[*frame].delay_ms),
        }
    }

    #[inline]
    pub fn frame_image(&self, index: usize) -> Option<&RgbaImage> {
        match &self.inner {
            ResourceInner::Static(level) => (index == 0).then_some(&level.image),
            ResourceInner::Animated { data, .. } => data.frames.get(index).map(|f| &f.level.image),
        }
    }

    /// Total decoded RGBA pixel bytes across all frames (matches `self.data.len()` for static images).
    #[inline]
    pub fn decoded_byte_len(&self) -> usize {
        match &self.inner {
            ResourceInner::Static(level) => level.image.data.len(),
            ResourceInner::Animated { data, .. } => data.total_bytes,
        }
    }

    /// Stable pointer identity of the underlying immutable pixel store so aliases
    /// referencing the same animated resource share one synchronized playback timeline.
    #[inline]
    pub fn identity(&self) -> usize {
        match &self.inner {
            ResourceInner::Static(level) => Arc::as_ptr(level) as usize,
            ResourceInner::Animated { data, .. } => Arc::as_ptr(data) as usize,
        }
    }

    /// Conservative upper bound of decoded pixel bytes when every lazily
    /// buildable mip level (down to `1x1`) is materialized. Cache accounting
    /// charges this ceiling up front so a later thumbnail/display pass can
    /// grow a shared image's pyramid without pushing it past the byte budget.
    pub fn retained_bytes_ceiling(&self) -> usize {
        fn pyramid_bytes(width: u32, height: u32) -> usize {
            let mut total = 0usize;
            let mut w = width.max(1) as usize;
            let mut h = height.max(1) as usize;
            loop {
                total = total.saturating_add(w.saturating_mul(h).saturating_mul(4));
                if w <= 1 || h <= 1 {
                    break;
                }
                w = w.div_ceil(2);
                h = h.div_ceil(2);
            }
            total
        }
        match &self.inner {
            ResourceInner::Static(level) => {
                pyramid_bytes(level.image.width, level.image.height)
            }
            ResourceInner::Animated { data, .. } => {
                let mut total = data.default_image.as_ref().map_or(0, |img| img.data.len());
                for frame in &data.frames {
                    total = total.saturating_add(pyramid_bytes(
                        frame.level.image.width,
                        frame.level.image.height,
                    ));
                }
                total
            }
        }
    }

    /// Total retained decoded pixels including lazily-built mip levels
    /// (when `prewarm_mip_pyramid` populated them), for cache accounting.
    pub fn retained_bytes(&self) -> usize {
        match &self.inner {
            ResourceInner::Static(level) => level.retained_bytes(),
            ResourceInner::Animated { data, .. } => {
                let mut total = data
                    .default_image
                    .as_ref()
                    .map_or(0, |img| img.data.len());
                for frame in &data.frames {
                    total = total.saturating_add(frame.level.retained_bytes());
                }
                total
            }
        }
    }

    #[inline]
    pub fn is_opaque(&self) -> bool {
        match &self.inner {
            ResourceInner::Static(level) => level.opaque,
            ResourceInner::Animated { data, frame } => data.frames[*frame].level.opaque,
        }
    }

    #[inline]
    pub fn for_display_with_opacity(&self, width: f32, height: f32) -> (&RgbaImage, bool) {
        match &self.inner {
            ResourceInner::Static(level) => level.for_display_with_opacity(width, height),
            ResourceInner::Animated { data, frame } => {
                data.frames[*frame].level.for_display_with_opacity(width, height)
            }
        }
    }

    pub fn for_display(&self, width: f32, height: f32) -> &RgbaImage {
        self.for_display_with_opacity(width, height).0
    }

    /// Eagerly populates the 2x2 mipmap pyramid down to thumbnail resolution (`32x32`)
    /// on a background decode worker so scrolling an image into view never stalls the
    /// paint thread building cold mip levels.
    pub fn prewarm_mip_pyramid(&self) {
        match &self.inner {
            ResourceInner::Static(level) => {
                let _ = level.for_display_with_opacity(32.0, 32.0);
            }
            ResourceInner::Animated { data, .. } => {
                for f in data.frames.iter().take(4) {
                    let _ = f.level.for_display_with_opacity(32.0, 32.0);
                }
            }
        }
    }

    /// Materialized mip-pyramid levels of a static image, largest first.
    /// Returns `None` for animated images, which hold a per-tab playback
    /// cursor and are never serialized (mirroring the L1 cache rules).
    pub(crate) fn mip_levels(&self) -> Option<Vec<&RgbaImage>> {
        match &self.inner {
            ResourceInner::Static(level) => {
                let mut levels = Vec::new();
                let mut current: &Level = level;
                loop {
                    levels.push(&current.image);
                    match current.smaller.get() {
                        Some(next) => current = &**next,
                        None => break,
                    }
                }
                Some(levels)
            }
            ResourceInner::Animated { .. } => None,
        }
    }

    /// Rebuilds an untainted static image from a complete mip-pyramid list
    /// (largest first). Every smaller level must have the `div_ceil(2)`
    /// dimensions of its parent and every level must carry `width * height * 4`
    /// bytes; pixel data is taken as-is (the key-level representation digest
    /// guards content integrity). Missing smaller levels are rebuilt lazily
    /// exactly like a freshly decoded image.
    pub(crate) fn from_mip_levels(
        levels: Vec<RgbaImage>,
        intrinsic: (bool, bool),
    ) -> Result<Self, String> {
        if levels.is_empty() {
            return Err(String::from("Image pyramid is empty"));
        }
        for (i, level) in levels.iter().enumerate() {
            let expected = (level.width as usize)
                .checked_mul(level.height as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| String::from("Image pyramid dimensions overflow"))?;
            if level.data.len() != expected {
                return Err(String::from("Image pyramid level length mismatch"));
            }
            if i > 0 {
                let parent = &levels[i - 1];
                if parent.width < 2
                    || parent.height < 2
                    || level.width != parent.width.div_ceil(2)
                    || level.height != parent.height.div_ceil(2)
                {
                    return Err(String::from("Image pyramid level dimensions do not match"));
                }
            }
        }
        let mut built: Option<Level> = None;
        for image in levels.into_iter().rev() {
            built = Some(match built {
                None => Level::new(image),
                Some(smaller) => {
                    let cell = OnceLock::new();
                    let _ = cell.set(Box::new(smaller));
                    Level {
                        opaque: is_rgba_opaque(&image.data),
                        image,
                        smaller: cell,
                    }
                }
            });
        }
        let Some(root) = built else {
            return Err(String::from("Image pyramid is empty"));
        };
        Ok(Self {
            inner: ResourceInner::Static(Arc::new(root)),
            tainted: false,
            has_intrinsic_size: intrinsic,
        })
    }
}

fn half_size(src: &RgbaImage, src_opaque: bool) -> (RgbaImage, bool) {
    let dst_w = src.width.div_ceil(2);
    let dst_h = src.height.div_ceil(2);
    let mut dst = RgbaImage::new(dst_w, dst_h);
    let stride = src.width as usize * 4;
    if stride == 0 || src.data.len() < stride {
        return (dst, src_opaque);
    }
    let full_pairs = (src.width as usize) / 2;
    if src_opaque {
        for (y, row) in dst.data.chunks_exact_mut(dst_w as usize * 4).enumerate() {
            let top_row = &src.data[y * 2 * stride..][..stride];
            let bot_off = (y * 2 * stride + stride).min(src.data.len() - stride);
            let bot_row = &src.data[bot_off..][..stride];
            let (interior, tail) = row.split_at_mut(full_pairs * 4);
            for (x, px) in interior.chunks_exact_mut(4).enumerate() {
                let s = x * 8;
                let t = &top_row[s..s + 8];
                let b = &bot_row[s..s + 8];
                px[0] = ((t[0] as u16 + t[4] as u16 + b[0] as u16 + b[4] as u16 + 2) >> 2) as u8;
                px[1] = ((t[1] as u16 + t[5] as u16 + b[1] as u16 + b[5] as u16 + 2) >> 2) as u8;
                px[2] = ((t[2] as u16 + t[6] as u16 + b[2] as u16 + b[6] as u16 + 2) >> 2) as u8;
                px[3] = 255;
            }
            if !tail.is_empty() {
                let left = full_pairs * 8;
                let right = (left + 4).min(stride - 4);
                let a = &top_row[left..left + 4];
                let b = &top_row[right..right + 4];
                let c = &bot_row[left..left + 4];
                let d = &bot_row[right..right + 4];
                tail[0] = ((a[0] as u16 + b[0] as u16 + c[0] as u16 + d[0] as u16 + 2) >> 2) as u8;
                tail[1] = ((a[1] as u16 + b[1] as u16 + c[1] as u16 + d[1] as u16 + 2) >> 2) as u8;
                tail[2] = ((a[2] as u16 + b[2] as u16 + c[2] as u16 + d[2] as u16 + 2) >> 2) as u8;
                tail[3] = 255;
            }
        }
        return (dst, true);
    }

    let mut all_opaque = true;
    for (y, row) in dst
        .data
        .chunks_exact_mut(dst_w as usize * 4)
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
            let out_a = ((alpha + 2) / 4) as u8;
            px[3] = out_a;
            all_opaque &= out_a == 255;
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
    (dst, all_opaque)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_mip_levels_validates_dimensions_and_lengths() {
        let base = RgbaImage::new(4, 4);
        let half = RgbaImage::new(2, 2);
        let quarter = RgbaImage::new(1, 1);
        // Empty list and mismatched dimensions are rejected.
        assert!(ImageResource::from_mip_levels(Vec::new(), (true, true)).is_err());
        assert!(ImageResource::from_mip_levels(vec![base.clone()], (true, true)).is_ok());
        assert!(
            ImageResource::from_mip_levels(
                vec![base.clone(), RgbaImage::new(3, 2)],
                (true, true)
            )
            .is_err(),
            "a smaller level must be div_ceil(2) of its parent"
        );
        // A 1x1 parent cannot have a smaller level.
        assert!(
            ImageResource::from_mip_levels(vec![quarter.clone(), quarter], (true, true)).is_err()
        );
        // Level data lengths must match the declared dimensions.
        let mut broken = base.clone();
        broken.data.pop();
        assert!(ImageResource::from_mip_levels(vec![broken], (true, true)).is_err());
        // A complete pyramid restores pixels, flags and lazy mip agreement.
        let ok = ImageResource::from_mip_levels(vec![base, half, RgbaImage::new(1, 1)], (false, true))
            .unwrap();
        assert_eq!(ok.has_intrinsic_size(), (false, true));
        assert_eq!((ok.width, ok.height), (4, 4));
        // `for_display` targets `width * 1.75`: for 2x2 the threshold is 3.5, so
        // 4x4 descends once and stops at 2x2; for 1x1 the threshold is 1.75, so
        // it descends through 2x2 to 1x1 (2 >= 1.75 still qualifies). A fresh
        // 4x4 decode with the same flags makes the identical choices.
        let fresh = ImageResource::from(RgbaImage::new(4, 4)).with_intrinsic_size_flags(false, true);
        let restored_2 = ok.for_display(2., 2.);
        let fresh_2 = fresh.for_display(2., 2.);
        assert_eq!((restored_2.width, restored_2.height), (2, 2));
        assert_eq!(
            (restored_2.width, restored_2.height),
            (fresh_2.width, fresh_2.height)
        );
        let restored_1 = ok.for_display(1., 1.);
        let fresh_1 = fresh.for_display(1., 1.);
        assert_eq!((restored_1.width, restored_1.height), (1, 1));
        assert_eq!(
            (restored_1.width, restored_1.height),
            (fresh_1.width, fresh_1.height)
        );
    }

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

    #[test]
    fn animated_resource_single_frame_uses_static_fast_path_and_multi_frame_switches_pixels() {
        let mut f0 = RgbaImage::new(2, 2);
        f0.set_pixel(0, 0, [255, 0, 0, 255]);
        let single = ImageResource::from_frames(
            vec![AnimationFrame {
                image: f0.clone(),
                delay_ms: 100,
            }],
            0,
        )
        .unwrap();
        assert!(!single.is_animated());
        assert_eq!(single.frame_count(), 1);
        assert_eq!(single.decoded_byte_len(), 16);

        let mut f1 = RgbaImage::new(2, 2);
        f1.set_pixel(0, 0, [0, 255, 0, 255]);
        let mut anim = ImageResource::from_frames(
            vec![
                AnimationFrame {
                    image: f0,
                    delay_ms: 80,
                },
                AnimationFrame {
                    image: f1,
                    delay_ms: 120,
                },
            ],
            2,
        )
        .unwrap();
        assert!(anim.is_animated());
        assert_eq!(anim.frame_count(), 2);
        assert_eq!(anim.loop_count(), 2);
        assert_eq!(anim.decoded_byte_len(), 32);
        assert_eq!(anim.get_pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(anim.current_delay_ms(), Some(80));
        assert!(anim.set_frame_index(1));
        assert!(!anim.set_frame_index(1));
        assert_eq!(anim.get_pixel(0, 0), [0, 255, 0, 255]);
        assert_eq!(anim.for_display(2.0, 2.0).get_pixel(0, 0), [0, 255, 0, 255]);
        assert_eq!(anim.current_delay_ms(), Some(120));
    }

    #[test]
    fn retained_bytes_ceiling_covers_lazy_mip_growth() {
        let big = ImageResource::from(RgbaImage::new(1024, 256));
        assert_eq!(big.decoded_byte_len(), 1024 * 256 * 4);
        let ceiling = big.retained_bytes_ceiling();
        assert!(ceiling > big.retained_bytes());
        // Building the smallest thumbnail grows retained bytes but stays
        // within the ceiling charged at cache insertion time.
        let _ = big.for_display(1.0, 1.0);
        assert!(big.retained_bytes() > big.decoded_byte_len());
        assert!(big.retained_bytes() <= ceiling);
        // The geometric sum of 2x2 levels is below 4/3 of the base level.
        assert!(ceiling <= big.decoded_byte_len() * 4 / 3 + 1024);
        // Tiny images converge to 1x1 without dividing by zero.
        let tiny = ImageResource::from(RgbaImage::new(1, 1));
        assert_eq!(tiny.retained_bytes_ceiling(), 4);
    }

    #[test]
    fn animated_resource_enforces_frame_and_byte_limits() {
        let f = || AnimationFrame {
            image: RgbaImage::new(4, 4), // 64 bytes
            delay_ms: 50,
        };
        assert!(ImageResource::from_frames_with_limits(vec![f(), f(), f()], 0, 2, 1024).is_err());
        assert!(ImageResource::from_frames_with_limits(vec![f(), f(), f()], 0, 10, 128).is_err());
        assert!(ImageResource::from_frames_with_limits(vec![f(), f()], 0, 2, 128).is_ok());
    }
}
