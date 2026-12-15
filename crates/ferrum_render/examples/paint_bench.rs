//! Reproducible CPU microbenchmarks. Run with
//! cargo run --release -p ferrum_render --example paint_bench
use ferrum_render::Painter;
use std::hint::black_box;
use std::time::Instant;
const W: u32 = 1280;
const H: u32 = 720;
fn measure(name: &str, p: &mut Painter, mut draw: impl FnMut(&mut Painter)) {
    const COUNT: usize = 15;
    let mut elapsed = [0u128; COUNT];
    for pass in 0..COUNT + 3 {
        p.clear([21, 55, 173, 255]);
        let start = Instant::now();
        for _ in 0..3 {
            draw(black_box(p));
            black_box(&p.pixels);
        }
        let ns = start.elapsed().as_nanos();
        if pass >= 3 {
            elapsed[pass - 3] = ns / 3;
        }
    }
    elapsed.sort_unstable();
    let hash = p.pixels.iter().fold(14695981039346656037u64, |h, v| {
        (h ^ u64::from(*v)).wrapping_mul(1099511628211)
    });
    println!(
        "{name:20} median {:>8.3} ms p90 {:>8.3} ms pixels {hash:016x}",
        elapsed[COUNT / 2] as f64 / 1e6,
        elapsed[COUNT * 9 / 10] as f64 / 1e6
    );
}
fn main() {
    println!("Backend {}",ferrum_platform::pixels::backend());
    let w = W as f32;
    let h = H as f32;
    println!("{W}x{H}, 3 warm-ups and 15 timed samples of 3 frames");
    let mut p = Painter::new(W, H);
    let mut state = 1234u32;
    let image = (0..W * H * 4)
        .map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        })
        .collect::<Vec<_>>();
    let mut opaque = image.clone();
    for px in opaque.chunks_exact_mut(4) {
        px[3] = 255;
    }
    measure("opaque fill", &mut p, |p| {
        p.fill_rect(0., 0., w, h, [32, 123, 220, 255])
    });
    measure("alpha overlay", &mut p, |p| {
        p.fill_rect(0., 0., w, h, [31, 99, 221, 115])
    });
    measure("rounded cards", &mut p, |p| {
        for j in 0..3 {
            for i in 0..5 {
                p.fill_rounded_rect(
                    5.3 + i as f32 * 256.,
                    4.7 + j as f32 * 240.,
                    245.,
                    229.,
                    [15., 17., 12., 11.],
                    [86, 173, 244, 180],
                );
            }
        }
    });
    measure("opaque RGBA", &mut p, |p| {
        p.draw_rgba_buffer(0., 0., w, h, [0.; 4], &opaque, W, H, 1.)
    });
    measure("alpha RGBA", &mut p, |p| {
        p.draw_rgba_buffer(0., 0., w, h, [0.; 4], &image, W, H, 1.)
    });
    measure("scaled RGBA", &mut p, |p| {
        p.draw_rgba_buffer(-5.5, 2.5, w + 17., h + 22., [12.; 4], &image, W, H, 0.84)
    });
}
