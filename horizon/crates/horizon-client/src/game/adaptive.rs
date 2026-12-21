//! Keeps the frame rate near a target by trading world resolution for frame time.
//!
//! Why a phone drops from 60 to 30: with VSync (Fifo) a frame that takes even a little longer than
//! the display's interval waits for the next one, so the rate falls in steps (60, 30, 20) instead
//! of gradually. When the GPU is the one running late, drawing fewer pixels is what brings the
//! frame back under the interval; when the CPU is, resolution cannot help, so the controller
//! leaves the scale alone and reports the cause. Enabled by the launcher with
//! `POJARUSH_ADAPTIVE_FPS` (the target, in frames per second).

/// Frames judged together before the scale may change.
const WINDOW: u32 = 60;
/// A frame is late once it takes this many times the target interval.
const LATE: f32 = 1.25;
/// Late frames (percent of a window) that count as sustained: a chunk burst is ignored.
const SUSTAINED_PERCENT: u32 = 12;
/// The scale moves in these steps, never below [`MIN_FACTOR`] of the player's own.
const STEP: f32 = 0.05;
const MIN_FACTOR: f32 = 0.5;
/// Frames longer than this are loading or a stall, not rendering cost: not counted.
const IGNORE_MS: f32 = 250.0;

/// What a finished window decided.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Verdict {
    pub factor: f32,
    pub changed: bool,
    pub late_gpu: u32,
    pub late_cpu: u32,
    pub avg_cpu_ms: f32,
    pub avg_gpu_ms: f32,
}

pub(super) struct AdaptiveScale {
    /// Target interval in milliseconds; 0 when off.
    target_ms: f32,
    factor: f32,
    frames: u32,
    late_gpu: u32,
    late_cpu: u32,
    cpu_sum: f32,
    gpu_sum: f32,
    gpu_n: u32,
    /// Calm windows seen, and how many are needed before the scale goes back up.
    calm: u32,
    calm_needed: u32,
    /// Set after a rise: a late window right after it means the rise was too much.
    just_raised: bool,
}

impl Default for AdaptiveScale {
    fn default() -> Self {
        let fps = std::env::var("POJARUSH_ADAPTIVE_FPS")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|f| f.is_finite() && *f >= 20.0 && *f <= 240.0);
        Self::new(fps)
    }
}

impl AdaptiveScale {
    pub(super) fn new(target_fps: Option<f32>) -> Self {
        Self {
            target_ms: target_fps.map_or(0.0, |f| 1000.0 / f),
            factor: 1.0,
            frames: 0,
            late_gpu: 0,
            late_cpu: 0,
            cpu_sum: 0.0,
            gpu_sum: 0.0,
            gpu_n: 0,
            calm: 0,
            calm_needed: 3,
            just_raised: false,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.target_ms > 0.0
    }

    /// The share of the player's resolution to draw (1.0: all of it).
    pub(super) fn factor(&self) -> f32 {
        self.factor
    }

    /// Back to full resolution, e.g. when the scale stops being ours to change.
    pub(super) fn reset(&mut self) -> bool {
        let changed = self.factor != 1.0;
        self.factor = 1.0;
        self.frames = 0;
        self.late_gpu = 0;
        self.late_cpu = 0;
        self.cpu_sum = 0.0;
        self.gpu_sum = 0.0;
        self.gpu_n = 0;
        self.calm = 0;
        self.just_raised = false;
        changed
    }

    /// One drawn frame: its whole time, the render thread's own work, and the GPU's time when known.
    /// Returns a verdict once per window.
    pub(super) fn record(&mut self, frame_ms: f32, cpu_ms: f32, gpu_ms: Option<f32>) -> Option<Verdict> {
        if !self.enabled() || !frame_ms.is_finite() || frame_ms > IGNORE_MS {
            return None;
        }
        self.frames += 1;
        self.cpu_sum += cpu_ms;
        if let Some(g) = gpu_ms {
            self.gpu_sum += g;
            self.gpu_n += 1;
        }
        if frame_ms > self.target_ms * LATE {
            // The CPU is the late one when its own work nearly fills the interval, else the wait
            // was for the GPU (or the display).
            let cpu_bound = cpu_ms > self.target_ms * 0.85 && gpu_ms.is_none_or(|g| g < cpu_ms);
            if cpu_bound {
                self.late_cpu += 1;
            } else {
                self.late_gpu += 1;
            }
        }
        if self.frames < WINDOW {
            return None;
        }
        let late = self.late_gpu + self.late_cpu;
        let sustained_gpu = self.late_gpu * 100 >= SUSTAINED_PERCENT * WINDOW;
        let before = self.factor;
        if sustained_gpu {
            self.calm = 0;
            if self.just_raised {
                // The last rise did not hold: wait longer before trying again.
                self.calm_needed = (self.calm_needed * 2).min(24);
            }
            self.factor = (self.factor - STEP).max(MIN_FACTOR);
            self.just_raised = false;
        } else if late == 0 && self.factor < 1.0 {
            self.calm += 1;
            if self.calm >= self.calm_needed {
                self.factor = (self.factor + STEP).min(1.0);
                self.calm = 0;
                self.just_raised = true;
            }
        } else {
            self.just_raised = false;
        }
        let verdict = Verdict {
            factor: self.factor,
            changed: (self.factor - before).abs() > f32::EPSILON,
            late_gpu: self.late_gpu,
            late_cpu: self.late_cpu,
            avg_cpu_ms: self.cpu_sum / self.frames as f32,
            avg_gpu_ms: if self.gpu_n > 0 { self.gpu_sum / self.gpu_n as f32 } else { 0.0 },
        };
        self.frames = 0;
        self.late_gpu = 0;
        self.late_cpu = 0;
        self.cpu_sum = 0.0;
        self.gpu_sum = 0.0;
        self.gpu_n = 0;
        Some(verdict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(a: &mut AdaptiveScale, frame: f32, cpu: f32, gpu: Option<f32>) -> Verdict {
        let mut last = None;
        for _ in 0..WINDOW {
            last = a.record(frame, cpu, gpu).or(last);
        }
        last.expect("a window finishes")
    }

    #[test]
    fn off_without_a_target() {
        let mut a = AdaptiveScale::new(None);
        assert!(!a.enabled());
        assert!(a.record(50.0, 5.0, Some(40.0)).is_none());
        assert_eq!(a.factor(), 1.0);
    }

    #[test]
    fn gpu_bound_drops_lower_the_scale() {
        let mut a = AdaptiveScale::new(Some(60.0));
        // 33 ms frames, the CPU done in 6 ms: the GPU is late.
        let v = window(&mut a, 33.3, 6.0, Some(30.0));
        assert!(v.changed);
        assert!((v.factor - 0.95).abs() < 1e-4);
        assert_eq!(v.late_cpu, 0);
    }

    #[test]
    fn cpu_bound_drops_leave_the_scale_alone() {
        let mut a = AdaptiveScale::new(Some(60.0));
        let v = window(&mut a, 33.3, 30.0, Some(8.0));
        assert!(!v.changed);
        assert_eq!(a.factor(), 1.0);
        assert!(v.late_cpu > 0 && v.late_gpu == 0);
    }

    #[test]
    fn a_few_late_frames_are_ignored() {
        let mut a = AdaptiveScale::new(Some(60.0));
        for i in 0..WINDOW {
            let late = i < 3; // a chunk burst
            a.record(if late { 40.0 } else { 16.6 }, 5.0, Some(9.0));
        }
        assert_eq!(a.factor(), 1.0);
    }

    #[test]
    fn never_below_the_floor_and_recovers_when_calm() {
        let mut a = AdaptiveScale::new(Some(60.0));
        for _ in 0..30 {
            window(&mut a, 33.3, 6.0, Some(30.0));
        }
        assert!((a.factor() - MIN_FACTOR).abs() < 1e-4);
        let mut rose = false;
        for _ in 0..40 {
            let v = window(&mut a, 16.6, 5.0, Some(9.0));
            rose |= v.changed;
        }
        assert!(rose);
        assert!(a.factor() > MIN_FACTOR);
    }

    #[test]
    fn a_rise_that_does_not_hold_waits_longer() {
        let mut a = AdaptiveScale::new(Some(60.0));
        window(&mut a, 33.3, 6.0, Some(30.0)); // 0.95
        for _ in 0..3 {
            window(&mut a, 16.6, 5.0, Some(9.0));
        }
        assert_eq!(a.factor(), 1.0); // raised after three calm windows
        window(&mut a, 33.3, 6.0, Some(30.0)); // late again right away
        assert!((a.factor() - 0.95).abs() < 1e-4);
        for _ in 0..3 {
            window(&mut a, 16.6, 5.0, Some(9.0));
        }
        assert!(a.factor() < 1.0); // three calm windows no longer enough
    }

    #[test]
    fn loading_stalls_are_not_counted() {
        let mut a = AdaptiveScale::new(Some(60.0));
        for _ in 0..200 {
            assert!(a.record(900.0, 5.0, None).is_none());
        }
        assert_eq!(a.factor(), 1.0);
    }
}
