//! What both self-tests need to time frames.

use std::time::{Duration, Instant};

use gpui::profiler::FrameEvent;

/// When a frame was drawn and presented.
pub struct Frame {
    pub draw: (Instant, Instant),
    pub present: (Instant, Instant),
}

/// The frame that was being drawn at `at`.
pub fn frame_at(events: &[FrameEvent], at: Instant) -> Option<Frame> {
    let draw = events.iter().find_map(|event| match event {
        FrameEvent::Draw(d) if d.draw_start <= at && at <= d.draw_end => {
            Some((d.draw_start, d.draw_end))
        }
        _ => None,
    })?;
    let present = events.iter().find_map(|event| match event {
        FrameEvent::Present(p) if p.present_start >= draw.1 => {
            Some((p.present_start, p.present_end))
        }
        _ => None,
    })?;
    Some(Frame { draw, present })
}

/// Rounds to two decimal places.
pub fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

pub fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// The value that `part` of the values are at or below.
pub fn percentile(sorted: &[f64], part: f64) -> Option<f64> {
    let i = (sorted.len() as f64 * part).ceil() as usize;
    sorted.get(i.saturating_sub(1)).copied()
}
