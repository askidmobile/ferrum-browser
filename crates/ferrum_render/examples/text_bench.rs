//! Local rendering benchmark. No network, app profile or installed browser.
use ferrum_render::{FontSystem, Painter};
use std::{hint::black_box, time::Instant};

const STRINGS: [&str; 8] = [
    "Город",
    "Добавить в корзину",
    "Типографика",
    "Распродажа 30%",
    "AVATAR",
    "To find the office",
    "WebAssembly",
    "11:42 — 10 490 ₽",
];
fn measure(name: &str, mut draw: impl FnMut() -> f32) {
    let mut times = Vec::new();
    let mut check = 0.;
    for i in 0..18 {
        let start = Instant::now();
        check = black_box(draw());
        if i >= 3 {
            times.push(start.elapsed().as_secs_f64() * 1000.);
        }
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{name} median {:.3} ms, p90 {:.3} ms, checksum {check:.1}",
        times[7], times[13]
    );
}
fn main() {
    let mut fonts = FontSystem::new();
    let text = |i: usize| STRINGS[i % STRINGS.len()];
    measure("10000 widths", || {
        let mut sum = 0.;
        for i in 0..10000 {
            sum += fonts.measure_text(black_box(text(i)), "Arial, sans-serif", 16., 400, false, 0.);
        }
        sum
    });
    // The working set of unique lines exceeds the bounded width cache.
    let unique = (0..10000)
        .map(|i| format!("{} {i:05}", text(i)))
        .collect::<Vec<_>>();
    measure("10000 unique widths", || {
        let mut sum = 0.;
        for s in &unique {
            sum += fonts.measure_text(black_box(s), "Arial, sans-serif", 16., 400, false, 0.);
        }
        sum
    });
    let mut canvas = Painter::new(1280, 720);
    measure("240 lines", || {
        canvas.clear([255; 4]);
        let mut sum = 0.;
        for i in 0..240 {
            sum += canvas.draw_text(
                &mut fonts,
                (i % 6) as f32 * 210.,
                (i / 6) as f32 * 18. + 14.,
                text(i),
                "Arial, sans-serif",
                16.,
                400,
                false,
                0.,
                [0, 0, 0, 255],
            );
        }
        black_box(&canvas.pixels);
        sum
    });
}
