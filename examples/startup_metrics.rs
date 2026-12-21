//! Headless, isolated desktop startup measurements. No page content or URL
//! is printed. The visual milestones are pixel heuristics, not the Web FCP API.
use ferrum_browser::{app::BrowserApp, tab::initialize_desktop};
use ferrum_net::Url;
use ferrum_platform::{Modifiers, PlatformWindow, WindowConfig, WindowEvent};
use std::{
    process::ExitCode,
    time::{Duration, Instant},
};

const USAGE: &str = "startup_metrics URL [--runs N] [--duration-ms N] [--width W] [--height H] [--dark] [--text-rect X,Y,W,H] [--marker-rect X,Y,W,H] [--scroll-after-ms N] [--expect-title TEXT]";

#[derive(Clone, Copy)]
struct Region {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Region {
    fn parse(s: &str) -> Option<Self> {
        let mut parts = s.split(',');
        let mut next = || parts.next()?.parse::<u16>().ok().map(usize::from);
        let (x, y, w, h) = (next()?, next()?, next()?, next()?);
        (w > 0 && h > 0 && parts.next().is_none()).then_some(Self { x, y, w, h })
    }

    fn inside(self, viewport: Self) -> Option<Self> {
        (self.x + self.w <= viewport.w && self.y + self.h <= viewport.h).then_some(Self {
            x: self.x + viewport.x,
            y: self.y + viewport.y,
            ..self
        })
    }
}

struct Options {
    url: Url,
    width: u32,
    height: u32,
    runs: u32,
    duration: Duration,
    dark: bool,
    text: Option<Region>,
    marker: Option<Region>,
    scroll_after: Option<Duration>,
    expected_title: Option<String>,
}

impl Options {
    fn parse() -> Option<Self> {
        let mut args = std::env::args().skip(1);
        let url = Url::parse_web(&args.next()?, None).ok()?;
        if !matches!(url.scheme.as_str(), "http" | "https" | "data") || url.includes_credentials() {
            return None;
        }
        let mut o = Self {
            url,
            width: 1528,
            height: 962,
            runs: 1,
            duration: Duration::from_secs(14),
            dark: false,
            text: None,
            marker: None,
            scroll_after: None,
            expected_title: None,
        };
        while let Some(key) = args.next() {
            if key == "--dark" {
                o.dark = true;
                continue;
            }
            let value = args.next()?;
            match key.as_str() {
                "--runs" => o.runs = value.parse().ok()?,
                "--expect-title" if !value.is_empty() => {
                    o.expected_title = Some(value.to_lowercase())
                }
                "--duration-ms" => o.duration = Duration::from_millis(value.parse().ok()?),
                "--scroll-after-ms" => {
                    o.scroll_after = Some(Duration::from_millis(value.parse().ok()?))
                }
                "--width" => o.width = value.parse().ok()?,
                "--height" => o.height = value.parse().ok()?,
                "--text-rect" => o.text = Some(Region::parse(&value)?),
                "--marker-rect" => o.marker = Some(Region::parse(&value)?),
                _ => return None,
            }
        }
        ((1..=50).contains(&o.runs)
            && o.scroll_after.is_none_or(|at| at < o.duration)
            && (640..=4096).contains(&o.width)
            && (400..=2400).contains(&o.height)
            && (100..=120_000).contains(&o.duration.as_millis()))
        .then_some(o)
    }
}

#[derive(Clone, Copy, Default)]
struct Sample {
    elapsed_us: u64,
    stages: [u64; 4],
}

impl Sample {
    fn json(self) -> String {
        let [js, style, layout, paint] = self.stages;
        format!(
            r#"{{"elapsed_us":{},"js_us":{js},"style_us":{style},"layout_us":{layout},"paint_us":{paint}}}"#,
            self.elapsed_us
        )
    }
}

fn nullable(s: Option<Sample>) -> String {
    s.map(Sample::json).unwrap_or_else(|| "null".into())
}

#[derive(Default)]
struct Report {
    content: Option<Sample>,
    text: Option<Sample>,
    marker: Option<Sample>,
    scrollable: Option<Sample>,
    ready: Option<Sample>,
    last: Sample,
    generation: Option<(u64, u32)>,
    previous: [u64; 4],
    sequence: Option<u32>,
    intervals: Vec<u64>,
    samples: u32,
    wheel: Wheel,
}

// Use observed changes of position, independently of the document's slow
// telemetry sequence. Only one impulse can be outstanding at a time.
#[derive(Default)]
struct Wheel {
    up: bool,
    due: u64,
    sent: u32,
    pending: Option<(u64, f32, bool)>,
    waits: Vec<u64>,
}

impl Wheel {
    fn pump(&mut self, app: &mut BrowserApp, win: &mut PlatformWindow, at: u64, shown: bool) {
        let tab = app.cur_tab();
        let (y, limit) = (tab.scroll_y, tab.max_scroll_y());
        if let Some((sent, from, up)) = self.pending {
            if shown && if up { y < from } else { y > from } {
                self.waits.push(at - sent);
                self.pending = None;
                self.due = at + 250_000;
            } else if at - sent >= 2_000_000 {
                self.pending = None;
                self.up = !up;
            } else {
                return;
            }
        }
        if at < self.due || limit < 1. {
            return;
        }
        if y >= limit - 0.5 {
            self.up = true;
        }
        if y <= 0.5 {
            self.up = false;
        }
        let vp = app.chrome_layout.webpage_viewport;
        self.pending = Some((at, y, self.up));
        self.sent += 1;
        app.handle_event(
            WindowEvent::MouseWheel {
                delta_x: 0.,
                delta_y: if self.up { 1. } else { -1. },
                x: vp.x + 0.42 * vp.width,
                y: vp.y + 0.72 * vp.height,
                modifiers: Modifiers::default(),
            },
            win,
        );
    }
    fn json(&mut self) -> String {
        self.waits.sort_unstable();
        format!(
            r#"{{"sent":{},"moved":{},"unanswered":{},"p50_us":{},"p95_us":{},"max_us":{}}}"#,
            self.sent,
            self.waits.len(),
            self.sent as usize - self.waits.len(),
            percentile(&self.waits, 50),
            percentile(&self.waits, 95),
            percentile(&self.waits, 100)
        )
    }
}

fn percentile(sorted: &[u64], percent: usize) -> String {
    if sorted.is_empty() {
        return "null".into();
    }
    sorted[(sorted.len() * percent).div_ceil(100) - 1].to_string()
}

impl Report {
    // Called once for each presentation. A compositor-only frame may
    // change pixels without advancing any document telemetry counter.
    fn presented(
        &mut self,
        pixels: &[u32],
        stride: usize,
        vp: Region,
        text: Region,
        marker: Option<Region>,
        elapsed_us: u64,
    ) {
        let sample = Sample {
            elapsed_us,
            ..self.last
        };
        if self.content.is_none() && has_content(pixels, stride, vp) {
            self.content = Some(sample);
        }
        if self.text.is_none() && text_candidate(pixels, stride, text) {
            self.text = Some(sample);
        }
        if let Some(r) = marker
            && self.marker.is_none()
            && has_content(pixels, stride, r)
        {
            self.marker = Some(sample);
        }
    }

    fn observe(&mut self, tab: &ferrum_browser::tab::Tab, elapsed_us: u64) {
        let (js, style, layout, paint, _, _, seq, epoch) = tab.latest_stage_timings();
        let stamp = (tab.nav_generation, epoch);
        if self.generation != Some(stamp) {
            self.generation = Some(stamp);
            self.previous = [0; 4];
            self.sequence = None;
        }
        if self.sequence == Some(seq) {
            return;
        }
        if self.sequence.replace(seq).is_some() {
            self.intervals
                .push(elapsed_us.saturating_sub(self.last.elapsed_us));
        }
        self.samples += 1;
        let current = [js, style, layout, paint];
        for (i, v) in current.iter().enumerate() {
            self.last.stages[i] += v.saturating_sub(self.previous[i]);
        }
        self.previous = current;
        self.last.elapsed_us = elapsed_us;
    }

    fn print(&mut self, run: u32, vp: Region, elapsed_us: u64) {
        self.intervals.sort_unstable();
        let long = &self.intervals[self.intervals.partition_point(|v| *v <= 50_000)..];
        let mut total = self.last;
        total.elapsed_us = elapsed_us;
        println!(
            concat!(
                r#"{{"run":{},"viewport":[{},{}],"content":{},"text_candidate":{},"marker":{},"scrollable":{},"ready":{},"total":{},"#,
                r#""wheel":{},"telemetry":{{"samples":{},"intervals":{},"p50_us":{},"p95_us":{},"p99_us":{},"max_us":{},"#,
                r#""over_50ms":{},"long_p50_us":{},"long_p95_us":{},"long_p99_us":{},"tail_us":{}}}}}"#
            ),
            run,
            vp.w,
            vp.h,
            nullable(self.content),
            nullable(self.text),
            nullable(self.marker),
            nullable(self.scrollable),
            nullable(self.ready),
            total.json(),
            self.wheel.json(),
            self.samples,
            self.intervals.len(),
            percentile(&self.intervals, 50),
            percentile(&self.intervals, 95),
            percentile(&self.intervals, 99),
            percentile(&self.intervals, 100),
            long.len(),
            percentile(long, 50),
            percentile(long, 95),
            percentile(long, 99),
            elapsed_us.saturating_sub(self.last.elapsed_us)
        );
    }
}

fn contrast(a: u32, b: u32) -> u32 {
    (a & 255)
        .abs_diff(b & 255)
        .max(((a >> 8) & 255).abs_diff((b >> 8) & 255))
        .max(((a >> 16) & 255).abs_diff((b >> 16) & 255))
}

fn has_content(pixels: &[u32], stride: usize, r: Region) -> bool {
    let base = pixels[r.y * stride + r.x];
    let mut left = (r.w * r.h / 8).clamp(1, 24);
    for y in r.y..r.y + r.h {
        let at = y * stride + r.x;
        for &p in &pixels[at..at + r.w] {
            if contrast(base, p) >= 32 {
                left -= 1;
                if left == 0 {
                    return true;
                }
            }
        }
    }
    false
}

// Several consecutive rows with a group of narrow contrasting strokes.
// This can also match a detailed picture. A text-only ROI reduces ambiguity.
fn text_candidate(pixels: &[u32], stride: usize, r: Region) -> bool {
    let mut rows = 0;
    for y in r.y..r.y + r.h {
        let at = y * stride + r.x;
        let row = &pixels[at..at + r.w];
        let mut prev = row[0];
        let mut last = 0;
        let mut strokes = 0;
        let mut start = 0;
        for (x, &pixel) in row.iter().enumerate().skip(1) {
            if contrast(pixel, prev) >= 48 {
                if x - start > 180 {
                    start = x;
                    strokes = 0;
                }
                if last > 0 && x - last <= 9 {
                    strokes += 1;
                    if strokes >= 8 {
                        break;
                    }
                }
                last = x;
            }
            prev = pixel;
        }
        if strokes >= 8 {
            rows += 1;
        } else {
            rows = 0;
        }
        if rows >= 3 {
            return true;
        }
    }
    false
}

fn navigate(app: &mut BrowserApp, url: Url) {
    app.tabs[app.active_tab].navigate(url, true, &mut app.storage);
}

fn pump(app: &mut BrowserApp, win: &mut PlatformWindow) -> bool {
    app.tick(win);
    if !app.needs_redraw {
        return false;
    }
    app.render_and_present(win);
    true
}

fn measure(
    app: &mut BrowserApp,
    win: &mut PlatformWindow,
    o: &Options,
    run: u32,
) -> Result<(), &'static str> {
    if run > 1 {
        navigate(app, Url::parse("about:blank").unwrap());
    }
    let prepare = Instant::now();
    loop {
        pump(app, win);
        let elapsed = prepare.elapsed();
        let tab = app.cur_tab();
        if elapsed >= Duration::from_millis(300)
            && !tab.is_loading()
            && tab.url.scheme == "about"
            && tab.nav_generation > 0
        {
            break;
        }
        if elapsed > Duration::from_secs(10) {
            return Err("blank navigation timed out");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let vp = app.chrome_layout.webpage_viewport;
    let vp = Region {
        x: vp.x as usize,
        y: vp.y as usize,
        w: vp.width as usize,
        h: vp.height as usize,
    };
    let roi = |r: Option<Region>| {
        r.map_or(Some(vp), |r| r.inside(vp))
            .ok_or("region outside viewport")
    };
    let text = roi(o.text)?;
    let marker = o.marker.map(|r| roi(Some(r))).transpose()?;
    let baseline = app.cur_tab().nav_generation;
    let mut report = Report::default();
    let mut document_shown = false;
    let start = Instant::now();
    navigate(app, o.url.clone());
    while start.elapsed() < o.duration {
        let shown = pump(app, win);
        let elapsed = start.elapsed().as_micros() as u64;
        let tab = app.cur_tab();
        if app.tabs.len() != 1 {
            return Err("page opened another tab");
        }
        if tab.nav_generation != baseline {
            report.observe(tab, elapsed);
            let mut sample = report.last;
            sample.elapsed_us = elapsed;
            if shown {
                report.presented(
                    &app.painter.pixels,
                    app.painter.width as usize,
                    vp,
                    text,
                    marker,
                    elapsed,
                );
                document_shown |= report.previous[3] > 0 || report.content.is_some();
            }
            if shown && document_shown {
                if tab.max_scroll_y() > 0. {
                    report.scrollable.get_or_insert(sample);
                }
                if !tab.is_loading() {
                    report.ready.get_or_insert(sample);
                }
            }
        }
        if report.content.is_some() && o.scroll_after.is_some_and(|at| start.elapsed() >= at) {
            report.wheel.pump(app, win, elapsed, shown);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if let Some(expected) = &o.expected_title
        && !app.cur_tab().title.to_lowercase().contains(expected)
    {
        return Err("unexpected page title; sample rejected");
    }
    if !document_shown {
        return Err("no document frame presented");
    }
    report.print(run, vp, start.elapsed().as_micros() as u64);
    Ok(())
}

fn main() -> ExitCode {
    initialize_desktop();
    let Some(options) = Options::parse() else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let (width, height) = (options.width, options.height);
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width,
        height,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(width, height, Some("about:blank"));
    if app.storage.settings.dark_mode != options.dark {
        app.toggle_theme(&mut win);
    }
    app.render_and_present(&mut win);
    let outcome = (1..=options.runs).try_for_each(|run| measure(&mut app, &mut win, &options, run));
    app.shutdown();
    if let Err(reason) = outcome {
        eprintln!("{reason}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_are_relative_to_web_content_and_must_fit() {
        let vp = Region {
            x: 10,
            y: 40,
            w: 200,
            h: 80,
        };
        let r = Region::parse("20,10,180,70").unwrap().inside(vp).unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (30, 50, 180, 70));
        assert!(Region::parse("20,10,181,70").unwrap().inside(vp).is_none());
        for bad in ["1,2,3", "0,0,0,10", "-1,0,1,1", "0,1,2,3,4"] {
            assert!(Region::parse(bad).is_none());
        }
    }

    #[test]
    fn compositor_pixels_advance_without_a_document_paint() {
        let vp = Region {
            x: 0,
            y: 0,
            w: 80,
            h: 8,
        };
        let marker = Region { x: 40, w: 40, ..vp };
        let mut report = Report::default();
        let mut pixels = vec![0xffffff; 80 * 8];
        report.presented(&pixels, 80, vp, vp, Some(marker), 10);
        assert!(report.content.is_none() && report.marker.is_none());
        for y in 0..8 {
            pixels[y * 80 + 1..y * 80 + 9].fill(0);
        }
        report.presented(&pixels, 80, vp, vp, Some(marker), 20);
        assert!(report.marker.is_none() && report.text.is_none());
        for y in 0..8 {
            for x in (42..78).step_by(3) {
                pixels[y * 80 + x] = 0;
            }
        }
        report.presented(&pixels, 80, vp, vp, Some(marker), 30);
        assert_eq!(report.content.unwrap().elapsed_us, 20);
        assert_eq!(report.text.unwrap().elapsed_us, 30);
        assert_eq!(report.marker.unwrap().elapsed_us, 30);
        assert_eq!(report.marker.unwrap().stages, [0; 4]);
    }

    #[test]
    fn distinguish_blank_content_and_candidate_text() {
        let r = Region {
            x: 4,
            y: 2,
            w: 120,
            h: 6,
        };
        for (bg, fg) in [(0xffffff, 0), (0, 0xffffff)] {
            let mut pixels = vec![bg; 128 * 10];
            assert!(!has_content(&pixels, 128, r));
            for y in 2..8 {
                pixels[y * 128 + 45..y * 128 + 89].fill(fg);
            }
            assert!(has_content(&pixels, 128, r));
            assert!(!text_candidate(&pixels, 128, r));
            for y in 3..6 {
                for x in (10..42).step_by(3) {
                    pixels[y * 128 + x] = fg;
                }
            }
            assert!(text_candidate(&pixels, 128, r));
        }
    }

    #[test]
    fn unconfirmed_scroll_commands_are_not_reported_as_fast_frames() {
        let mut wheel = Wheel {
            sent: 4,
            waits: vec![40_000, 15_000],
            ..Wheel::default()
        };
        let report = wheel.json();
        assert!(report.contains(r#""unanswered":2"#));
        assert!(report.contains(r#""p95_us":40000"#));
        assert!(Wheel::default().json().contains(r#""p50_us":null"#));
    }

    #[test]
    fn percentile_uses_nearest_rank_and_preserves_missing_samples() {
        assert_eq!(percentile(&[], 95), "null");
        let sorted: Vec<u64> = (1..=20).collect();
        assert_eq!(percentile(&sorted, 95), "19");
        assert_eq!(percentile(&sorted, 99), "20");
        assert_eq!(nullable(None), "null");
    }
}
