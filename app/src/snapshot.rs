// Checks of the UI without a screen (a locked PC, CI): with
// KANMURI_SNAPSHOT=<file.png> the app draws into memory instead of
// windows, lets the animations run out, and writes what a window shows to a
// PNG over a desktop-like background. Nothing here runs otherwise.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::PlatformError;

/// Pixels per logical pixel in the PNG: sharp enough to judge (1.5), or\r
/// KANMURI_SNAPSHOT_SCALE (1 for pixel-for-pixel checks against a screenshot).
pub fn scale() -> f32 {
    std::env::var("KANMURI_SNAPSHOT_SCALE").ok().and_then(|v| v.parse().ok()).filter(|s: &f32| *s >= 0.5 && *s <= 4.0).unwrap_or(1.5)
}

struct SnapPlatform;

thread_local! {
    static PLATFORM: RefCell<Option<Rc<Shared>>> = const { RefCell::new(None) };
}

/// The windows made and the clock, where the app can reach them.
struct Shared {
    windows: RefCell<Vec<Rc<MinimalSoftwareWindow>>>,
    now: Cell<Duration>,
}

impl Platform for SnapPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        // The frame bench draws only what changed, as the live window does.
        let w = MinimalSoftwareWindow::new(if bench_requested().is_some() { RepaintBufferType::ReusedBuffer } else { RepaintBufferType::NewBuffer });
        w.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale() });
        PLATFORM.with(|p| {
            if let Some(p) = p.borrow().as_ref() {
                p.windows.borrow_mut().push(w.clone());
            }
        });
        Ok(w)
    }

    fn duration_since_start(&self) -> Duration {
        PLATFORM.with(|p| p.borrow().as_ref().map(|p| p.now.get())).unwrap_or_default()
    }
}

/// The output file, when a snapshot was asked for.
pub fn requested() -> Option<String> {
    std::env::var("KANMURI_SNAPSHOT").ok().filter(|s| !s.is_empty())
}

/// Puts Slint on the in-memory platform. Call before any window is made.
pub fn install() -> Result<(), PlatformError> {
    PLATFORM.with(|p| *p.borrow_mut() = Some(Rc::new(Shared { windows: RefCell::new(Vec::new()), now: Cell::new(Duration::ZERO) })));
    slint::platform::set_platform(Box::new(SnapPlatform))
        .map_err(|_| PlatformError::Other("a platform is already set".into()))
}

/// Lets `ms` of time pass: timers fire, animations move.
pub fn advance(ms: u64) {
    let step = 16;
    let mut left = ms;
    while left > 0 {
        let d = left.min(step);
        PLATFORM.with(|p| {
            if let Some(p) = p.borrow().as_ref() {
                p.now.set(p.now.get() + Duration::from_millis(d));
            }
        });
        slint::platform::update_timers_and_animations();
        left -= d;
    }
}

/// Draws window `index` (0 = the first made: the island) at `size` logical
/// pixels and writes it to `path`.
pub fn write(index: usize, size: (f32, f32), path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let window = PLATFORM
        .with(|p| p.borrow().as_ref().and_then(|p| p.windows.borrow().get(index).cloned()))
        .ok_or("no such window")?;
    let (w, h) = ((size.0 * scale()).round() as u32, (size.1 * scale()).round() as u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    advance(50);
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buf, w as usize);
    });
    // Over a desktop-ish backdrop (a gradient, or KANMURI_DEMO_BACKDROP's
    // picture), so transparency, glow and Liquid Glass show.
    let backdrop = crate::glass::demo_backdrop(w, h);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for (i, px) in buf.iter().enumerate() {
        let back = [backdrop[i * 4] as u32, backdrop[i * 4 + 1] as u32, backdrop[i * 4 + 2] as u32];
        let a = px.alpha as u32;
        let c = [px.red as u32, px.green as u32, px.blue as u32];
        for k in 0..3 {
            rgb.push((c[k] + back[k] * (255 - a) / 255).min(255) as u8);
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&rgb)?;
    Ok(())
}

/// KANMURI_FRAMEBENCH=<report.txt>: instead of a picture, steps the island
/// through its animations one 60 Hz frame at a time and times how long each
/// frame takes to draw (partial rendering, as live), to find the frames a slow
/// or busy PC would drop.
pub fn bench_requested() -> Option<String> {
    std::env::var("KANMURI_FRAMEBENCH").ok().filter(|s| !s.is_empty())
}

thread_local! {
    static BENCH_BUF: RefCell<Vec<PremultipliedRgbaColor>> = const { RefCell::new(Vec::new()) };
}

/// Runs `ms` of frames on window 0 at `size` and returns each frame's draw
/// time in microseconds (0 when nothing changed and nothing was drawn).
pub fn bench(size: (f32, f32), ms: u64) -> Vec<u64> {
    let Some(window) = PLATFORM.with(|p| p.borrow().as_ref().and_then(|p| p.windows.borrow().first().cloned())) else { return Vec::new() };
    let (w, h) = ((size.0 * scale()).round() as u32, (size.1 * scale()).round() as u32);
    if window.size() != slint::PhysicalSize::new(w, h) {
        window.set_size(slint::PhysicalSize::new(w, h));
    }
    BENCH_BUF.with(|b| {
        let mut buf = b.borrow_mut();
        buf.resize((w * h) as usize, PremultipliedRgbaColor::default());
        let mut out = Vec::new();
        let frame = 1000.0 / 60.0;
        let mut t = 0.0;
        while t < ms as f64 {
            let before = PLATFORM.with(|p| p.borrow().as_ref().map(|p| p.now.get())).unwrap_or_default();
            PLATFORM.with(|p| {
                if let Some(p) = p.borrow().as_ref() {
                    p.now.set(Duration::from_secs_f64((t + frame) / 1000.0).max(before));
                }
            });
            slint::platform::update_timers_and_animations();
            // As a live event loop does: a running animation asks for the next frame.
            if window.has_active_animations() {
                window.request_redraw();
            }
            let start = std::time::Instant::now();
            let drew = window.draw_if_needed(|renderer| {
                renderer.render(&mut buf, w as usize);
            });
            out.push(if drew { start.elapsed().as_micros().max(1) as u64 } else { 0 });
            t += frame;
        }
        out
    })
}

/// One line of the report: frames drawn, median, 95th percentile, worst,
/// and how many would miss 60 Hz (16.7 ms) on this PC, and on a PC 3x slower.
pub fn bench_line(label: &str, us: &[u64]) -> String {
    let mut drawn: Vec<u64> = us.iter().copied().filter(|v| *v > 0).collect();
    drawn.sort_unstable();
    if drawn.is_empty() {
        return format!("{label:<34} no frames drawn");
    }
    let pct = |p: f64| drawn[((drawn.len() as f64 - 1.0) * p).round() as usize] as f64 / 1000.0;
    let miss = |k: f64| drawn.iter().filter(|v| **v as f64 * k > 16_667.0).count();
    format!(
        "{label:<34} frames {:>3}/{:<3} median {:>5.1} ms  p95 {:>5.1} ms  worst {:>5.1} ms  over 16.7 ms: {} here, {} at 3x slower",
        drawn.len(),
        us.len(),
        pct(0.5),
        pct(0.95),
        pct(1.0),
        miss(1.0),
        miss(3.0)
    )
}
