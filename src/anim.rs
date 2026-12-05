//! Hyprland-style animation primitives.
//!
//! A curve is a cubic bezier through (0,0), (x1,y1), (x2,y2), (1,1), exactly as
//! Hyprland's `bezier = NAME, x1, y1, x2, y2`. A property is an [`Anim`]: it
//! always retargets from the value currently on screen, so interrupting a
//! motion continues it instead of snapping.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl Bezier {
    pub const LINEAR: Bezier = Bezier { x1: 0.0, y1: 0.0, x2: 1.0, y2: 1.0 };

    fn coord(t: f32, a: f32, b: f32) -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    }

    fn slope(t: f32, a: f32, b: f32) -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
    }

    /// Eased progress for linear time `x` in 0..1 (Newton, then bisection).
    pub fn ease(&self, x: f32) -> f32 {
        if x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        let mut t = x;
        for _ in 0..8 {
            let err = Self::coord(t, self.x1, self.x2) - x;
            if err.abs() < 1e-5 {
                return Self::coord(t, self.y1, self.y2);
            }
            let d = Self::slope(t, self.x1, self.x2);
            if d.abs() < 1e-6 {
                break;
            }
            t = (t - err / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        t = x;
        for _ in 0..30 {
            let v = Self::coord(t, self.x1, self.x2);
            if (v - x).abs() < 1e-5 {
                break;
            }
            if v < x {
                lo = t;
            } else {
                hi = t;
            }
            t = (lo + hi) * 0.5;
        }
        Self::coord(t, self.y1, self.y2)
    }
}

/// One `animation = NAME, ON, SPEED, CURVE[, STYLE]` line, resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub enabled: bool,
    /// Hyprland speed: duration in deciseconds (1 = 100 ms).
    pub speed: f32,
    pub curve: Bezier,
    pub style: String,
}

impl Spec {
    pub fn new(speed: f32, curve: Bezier, style: &str) -> Spec {
        Spec { enabled: true, speed, curve, style: style.to_string() }
    }

    pub fn duration(&self) -> Duration {
        if !self.enabled {
            return Duration::ZERO;
        }
        Duration::from_secs_f32((self.speed * 0.1).max(0.0))
    }

    /// `popin 80%` → Some(0.8).
    pub fn popin_scale(&self) -> Option<f32> {
        let mut parts = self.style.split_whitespace();
        if parts.next()? != "popin" {
            return None;
        }
        let pct = parts.next().and_then(|p| p.trim_end_matches('%').parse::<f32>().ok()).unwrap_or(80.0);
        Some((pct / 100.0).clamp(0.0, 1.0))
    }

    pub fn style_word(&self) -> &str {
        self.style.split_whitespace().next().unwrap_or("")
    }
}

/// An animated scalar that retargets from its on-screen value.
#[derive(Clone, Copy, Debug)]
pub struct Anim {
    from: f32,
    to: f32,
    start: Instant,
    dur: Duration,
    curve: Bezier,
}

impl Anim {
    pub fn fixed(value: f32) -> Anim {
        Anim { from: value, to: value, start: Instant::now(), dur: Duration::ZERO, curve: Bezier::LINEAR }
    }

    pub fn value(&self, now: Instant) -> f32 {
        if self.dur.is_zero() {
            return self.to;
        }
        let x = now.saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32();
        if x >= 1.0 {
            return self.to;
        }
        self.from + (self.to - self.from) * self.curve.ease(x)
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn active(&self, now: Instant) -> bool {
        !self.dur.is_zero() && now < self.start + self.dur
    }

    /// Animate to `to` with `spec`, starting from what is on screen now.
    pub fn set(&mut self, to: f32, spec: &Spec, now: Instant) {
        if (to - self.to).abs() < 1e-4 && self.active(now) {
            return;
        }
        let from = self.value(now);
        let dur = spec.duration();
        *self = Anim { from, to, start: now, dur, curve: spec.curve };
    }

    /// Animate from an explicit start value (window open / close).
    pub fn animate_from(&mut self, from: f32, to: f32, spec: &Spec, now: Instant) {
        *self = Anim { from, to, start: now, dur: spec.duration(), curve: spec.curve };
    }

    pub fn snap(&mut self, value: f32) {
        *self = Anim::fixed(value);
    }
}

/// Four animated scalars: the visual rectangle of a window.
#[derive(Clone, Copy, Debug)]
pub struct AnimRect {
    pub x: Anim,
    pub y: Anim,
    pub w: Anim,
    pub h: Anim,
}

impl AnimRect {
    pub fn fixed(x: f32, y: f32, w: f32, h: f32) -> AnimRect {
        AnimRect { x: Anim::fixed(x), y: Anim::fixed(y), w: Anim::fixed(w), h: Anim::fixed(h) }
    }

    pub fn set(&mut self, rect: (f32, f32, f32, f32), spec: &Spec, now: Instant) {
        self.x.set(rect.0, spec, now);
        self.y.set(rect.1, spec, now);
        self.w.set(rect.2, spec, now);
        self.h.set(rect.3, spec, now);
    }

    pub fn snap(&mut self, rect: (f32, f32, f32, f32)) {
        *self = AnimRect::fixed(rect.0, rect.1, rect.2, rect.3);
    }

    pub fn value(&self, now: Instant) -> (f32, f32, f32, f32) {
        (self.x.value(now), self.y.value(now), self.w.value(now), self.h.value(now))
    }

    pub fn active(&self, now: Instant) -> bool {
        self.x.active(now) || self.y.active(now) || self.w.active(now) || self.h.active(now)
    }
}

/// Mix two ARGB colours channel by channel.
pub fn mix_argb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| {
        let x = ((a >> shift) & 0xff) as f32;
        let y = ((b >> shift) & 0xff) as f32;
        ((x + (y - x) * t).round() as u32) << shift
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_bezier_is_identity() {
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((Bezier::LINEAR.ease(x) - x).abs() < 1e-3);
        }
    }

    #[test]
    fn overshoot_curve_passes_one() {
        let b = Bezier { x1: 0.05, y1: 0.9, x2: 0.1, y2: 1.05 };
        let peak = (1..100).map(|i| b.ease(i as f32 / 100.0)).fold(0.0f32, f32::max);
        assert!(peak > 1.0, "myBezier should overshoot, peak {peak}");
        assert_eq!(b.ease(1.0), 1.0);
    }

    #[test]
    fn retarget_starts_from_current_value() {
        let spec = Spec::new(10.0, Bezier::LINEAR, "");
        let t0 = Instant::now();
        let mut a = Anim::fixed(0.0);
        a.set(100.0, &spec, t0);
        let mid = t0 + Duration::from_millis(500);
        let v = a.value(mid);
        a.set(0.0, &spec, mid);
        assert!((a.value(mid) - v).abs() < 0.01);
    }

    #[test]
    fn popin_parses_percentage() {
        assert_eq!(Spec::new(1.0, Bezier::LINEAR, "popin 80%").popin_scale(), Some(0.8));
        assert_eq!(Spec::new(1.0, Bezier::LINEAR, "slide").popin_scale(), None);
    }
}
