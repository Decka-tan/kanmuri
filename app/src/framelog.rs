// KANMURI_FRAMELOG=<report.txt>: measures the live island's frames. The
// island opens, goes through its tabs and closes by itself a few times while
// every frame Windows asks it to draw is timed: the gap since the frame before
// (what the eye sees as smooth or not) and how long the frame kept the UI
// thread. Then it writes the report and quits. Nothing here runs otherwise.

use std::cell::RefCell;
use std::time::Instant;

thread_local! {
    static LOG: RefCell<Option<Log>> = const { RefCell::new(None) };
}

struct Log {
    phase: String,
    /// The frame being drawn: when Windows asked for it.
    drawing: Option<Instant>,
    last: Option<Instant>,
    /// (phase, gap since the frame before in ms, draw time in ms)
    frames: Vec<(String, f64, f64)>,
    /// Other work on the UI thread, by name: (phase, name) -> (calls, total ms, worst ms)
    work: Vec<(String, String, u32, f64, f64)>,
}

pub fn requested() -> Option<String> {
    std::env::var("KANMURI_FRAMELOG").ok().filter(|s| !s.is_empty())
}

pub fn start() {
    LOG.with(|l| *l.borrow_mut() = Some(Log { phase: "start".into(), drawing: None, last: None, frames: Vec::new(), work: Vec::new() }));
}

pub fn phase(name: &str) {
    LOG.with(|l| {
        if let Some(l) = l.borrow_mut().as_mut() {
            l.phase = name.to_string();
            l.last = None;
        }
    });
}

/// Windows asked the island to draw a frame (called before Slint draws it).
pub fn frame_begins() {
    LOG.with(|l| {
        if let Some(l) = l.borrow_mut().as_mut() {
            l.drawing = Some(Instant::now());
        }
    });
}

/// The event loop went idle again: the frame begun before is drawn.
pub fn idle() {
    LOG.with(|l| {
        if let Some(l) = l.borrow_mut().as_mut() {
            if let Some(t0) = l.drawing.take() {
                let gap = l.last.map_or(0.0, |p| t0.duration_since(p).as_secs_f64() * 1000.0);
                let cost = t0.elapsed().as_secs_f64() * 1000.0;
                let phase = l.phase.clone();
                l.frames.push((phase, gap, cost));
                l.last = Some(t0);
            }
        }
    });
}

pub fn active() -> bool {
    LOG.with(|l| l.borrow().is_some())
}

/// Per phase: frames, median and worst gap between frames, gaps over 25 ms
/// (a frame visibly skipped at 60 Hz), median and worst draw time.
pub fn report(path: &str, header: &str) {
    let frames = LOG.with(|l| l.borrow().as_ref().map(|l| l.frames.clone())).unwrap_or_default();
    let mut phases: Vec<String> = Vec::new();
    for f in &frames {
        if !phases.contains(&f.0) {
            phases.push(f.0.clone());
        }
    }
    let mut out = vec![header.to_string()];
    let pct = |v: &mut Vec<f64>, p: f64| {
        v.sort_by(|a, b| a.total_cmp(b));
        if v.is_empty() { 0.0 } else { v[((v.len() as f64 - 1.0) * p).round() as usize] }
    };
    for p in phases {
        let mut gaps: Vec<f64> = frames.iter().filter(|f| f.0 == p && f.1 > 0.0).map(|f| f.1).collect();
        let mut cost: Vec<f64> = frames.iter().filter(|f| f.0 == p).map(|f| f.2).collect();
        let skipped = gaps.iter().filter(|g| **g > 25.0).count();
        out.push(format!(
            "{p:<26} frames {:>4}  gap median {:>5.1} ms  p95 {:>5.1}  worst {:>6.1}  gaps>25ms {:>3}  draw median {:>4.1} ms  worst {:>5.1}",
            cost.len(),
            pct(&mut gaps.clone(), 0.5),
            pct(&mut gaps.clone(), 0.95),
            pct(&mut gaps, 1.0),
            skipped,
            pct(&mut cost.clone(), 0.5),
            pct(&mut cost, 1.0),
        ));
    }
    out.push(String::new());
    out.push("UI-thread work besides drawing:".into());
    let work = LOG.with(|l| l.borrow().as_ref().map(|l| l.work.clone())).unwrap_or_default();
    for w in work {
        out.push(format!("{:<26} {:<16} calls {:>4}  total {:>7.1} ms  worst {:>6.1} ms", w.0, w.1, w.2, w.3, w.4));
    }
    let _ = std::fs::write(path, out.join("\n") + "\n");
}

/// Times `f` as UI-thread work named `name` (while the frame log runs).
pub fn time<R>(name: &str, f: impl FnOnce() -> R) -> R {
    if !active() {
        return f();
    }
    let t = Instant::now();
    let r = f();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    LOG.with(|l| {
        if let Some(l) = l.borrow_mut().as_mut() {
            let phase = l.phase.clone();
            match l.work.iter_mut().find(|w| w.0 == phase && w.1 == name) {
                Some(w) => {
                    w.2 += 1;
                    w.3 += ms;
                    w.4 = w.4.max(ms);
                }
                None => l.work.push((phase, name.to_string(), 1, ms, ms)),
            }
        }
    });
    r
}
