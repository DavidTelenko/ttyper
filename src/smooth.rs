use std::time::Instant;

/// Frame-rate-independent exponential-decay scroller for tape mode.
#[derive(Debug, Clone)]
pub struct SmoothScroller {
    pub current_col: f64,
    pub target_col: f64,
    last_tick: Instant,
    speed: f64,
}

impl SmoothScroller {
    pub fn new(speed: f64) -> Self {
        let clamped_speed = if speed.is_finite() && speed > 0.0 {
            speed
        } else {
            20.0
        };
        Self {
            current_col: 0.0,
            target_col: 0.0,
            last_tick: Instant::now(),
            speed: clamped_speed,
        }
    }

    /// Set a new target column to animate toward without jumping immediately.
    pub fn set_target(&mut self, target: f64, now: Instant) {
        if !self.is_animating() {
            self.last_tick = now;
        }
        self.target_col = target;
    }

    /// Immediately jump both current and target positions to `col`.
    pub fn snap_to(&mut self, col: f64, now: Instant) {
        self.current_col = col;
        self.target_col = col;
        self.last_tick = now;
    }

    /// Whether `current_col` has not yet reached `target_col`.
    pub fn is_animating(&self) -> bool {
        self.current_col != self.target_col
    }

    /// Advance `current_col` toward `target_col` using exponential decay.
    ///
    /// Snaps to `target_col` once the remaining distance is less than `snap_threshold`.
    /// Returns `true` if `current_col` changed.
    pub fn tick(&mut self, now: Instant, snap_threshold: f64) -> bool {
        let dt = now
            .saturating_duration_since(self.last_tick)
            .as_secs_f64()
            .min(0.1);
        self.last_tick = now;

        if !self.is_animating() {
            return false;
        }

        let diff = self.target_col - self.current_col;
        if diff.abs() <= snap_threshold {
            self.current_col = self.target_col;
            return true;
        }

        let alpha = 1.0 - (-self.speed * dt).exp();
        self.current_col += diff * alpha;

        if (self.target_col - self.current_col).abs() <= snap_threshold {
            self.current_col = self.target_col;
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn converges_smoothly_and_snaps() {
        let start = Instant::now();
        let mut scroller = SmoothScroller::new(20.0);
        scroller.snap_to(0.0, start);
        scroller.set_target(10.0, start);
        assert!(scroller.is_animating());

        let t1 = start + Duration::from_millis(16);
        assert!(scroller.tick(t1, 0.05));
        assert!(scroller.current_col > 0.0 && scroller.current_col < 10.0);

        let mut t = t1;
        for _ in 0..60 {
            t += Duration::from_millis(16);
            scroller.tick(t, 0.05);
        }
        assert_eq!(scroller.current_col, 10.0);
        assert!(!scroller.is_animating());
    }

    #[test]
    fn frame_rate_independent_decay() {
        let start = Instant::now();

        // Single 32ms step
        let mut s1 = SmoothScroller::new(20.0);
        s1.snap_to(0.0, start);
        s1.set_target(10.0, start);
        s1.tick(start + Duration::from_millis(32), 0.001);

        // Four 8ms steps
        let mut s2 = SmoothScroller::new(20.0);
        s2.snap_to(0.0, start);
        s2.set_target(10.0, start);
        for i in 1..=4 {
            s2.tick(start + Duration::from_millis(8 * i), 0.001);
        }

        assert!((s1.current_col - s2.current_col).abs() < 1e-6);
    }

    #[test]
    fn snap_to_cancels_animation() {
        let start = Instant::now();
        let mut scroller = SmoothScroller::new(20.0);
        scroller.set_target(25.0, start);
        assert!(scroller.is_animating());

        scroller.snap_to(0.0, start + Duration::from_millis(10));
        assert_eq!(scroller.current_col, 0.0);
        assert_eq!(scroller.target_col, 0.0);
        assert!(!scroller.is_animating());
    }
}
