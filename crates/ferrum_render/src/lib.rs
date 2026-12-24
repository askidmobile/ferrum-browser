//! Scratch-built 2D SDF vector rasterizer, TrueType font engine, and Canvas 2D context.

pub mod canvas;
pub mod canvas2d;
pub mod fallback_font;
pub mod text;
pub mod ttf;
mod woff;

pub use canvas::{pack_bgra, ClipRect, PaintDisplayList, Painter};
pub use canvas2d::{Canvas2dContext, CompositeOperation, PaintStyle};
pub use text::{FontSystem, GenericFamily};
pub use ttf::{RasterizedGlyph, TrueTypeFont};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_truetype_latin_and_cyrillic_rasterization_and_canvas() {
        let mut fonts = FontSystem::new();
        let w_lat = fonts.measure_text("Ferrum Browser x64", "Segoe UI", 18.0, 700, false, 0.0);
        let w_cyr = fonts.measure_text("Привет, Йё!", "Segoe UI", 18.0, 400, false, 0.0);
        assert!(w_lat > 50.0);
        assert!(w_cyr > 40.0);

        // Verify compound Cyrillic glyph `й` rasterizes non-empty bitmap
        let g_yi = fonts.get_glyph('й', "Segoe UI", 24.0, 400, false);
        assert!(g_yi.width > 0 && g_yi.height > 0);
        assert!(g_yi.bitmap.iter().any(|&a| a > 128));

        let mut painter = Painter::new(200, 100);
        painter.clear([24, 24, 27, 255]);
        painter.fill_rounded_rect(10.0, 10.0, 180.0, 60.0, [12.0; 4], [59, 130, 246, 255]);
        painter.draw_text(
            &mut fonts,
            20.0,
            45.0,
            "Привет Ferrum!",
            "Segoe UI",
            18.0,
            600,
            false,
            0.0,
            [255, 255, 255, 255],
        );

        let mut c2d = Canvas2dContext::new(64, 64);
        c2d.state.fill_style = PaintStyle::Solid([255, 64, 64, 255]);
        c2d.begin_path();
        c2d.arc(32.0, 32.0, 20.0, 0.0, std::f32::consts::TAU, false);
        c2d.fill();
        assert_eq!(c2d.surface.get_pixel(32, 32), [255, 64, 64, 255]);
    }
}
