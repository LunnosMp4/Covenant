//! Motion system: the exact spring/bézier tokens from the Electron app.
//!
//! Source: `src/renderer/src/constants/motion.ts` and audit §5.
//!
//! Framer's `{ type: 'spring', bounce: 0, duration }` is the critically damped
//! case. We map it to the closed form with `ω = 2π / duration`, `k = ω²`,
//! `c = 2ω` and integrate *analytically*, so the result is frame-rate
//! independent and cannot overshoot from rest. The audit allows either the
//! closed form or a semi-implicit integrator substeped at ≤ 4 ms; the closed
//! form is equivalent to the limit of infinitely small substeps.
//!
//! Fidelity notes:
//! * `EASE_OUT` is cubic-bezier(0.22, 1, 0.36, 1), the CSS token shared by
//!   pressables, panel transitions and window enter/exit;
//! * durations are expressed in seconds, like the CSS source.

use core::f32::consts::TAU;

/// Duration/easing tokens from `constants/motion.ts` (audit §5).
pub mod tokens {
    /// `FADE_FAST.duration`.
    pub const FADE_FAST: f32 = 0.14;
    /// `PANEL_TRANSITION.duration`.
    pub const PANEL_TRANSITION: f32 = 0.22;
    /// `PANEL_EXIT_TRANSITION.duration`.
    pub const PANEL_EXIT: f32 = 0.16;
    /// `WINDOW_ENTER`.
    pub const WINDOW_ENTER: f32 = 0.22;
    /// `WINDOW_EXIT`.
    pub const WINDOW_EXIT: f32 = 0.16;
    /// `.pressable` transition.
    pub const PRESS: f32 = 0.14;
    /// `ToggleSwitch` colour/knob transition.
    pub const TOGGLE: f32 = 0.20;
    /// Reasoning chevron rotation.
    pub const CHEVRON: f32 = 0.16;
    /// Progress bar `scaleX`.
    pub const PROGRESS: f32 = 0.30;
    /// Chat message enter.
    pub const MESSAGE_ENTER: f32 = 0.18;
}

/// A critically damped spring definition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringSpec {
    /// Perceptual duration (time to visually settle), in seconds.
    pub duration: f32,
    /// Angular frequency `ω = 2π / duration`.
    pub omega: f32,
    /// Spring constant `k = ω²`.
    pub stiffness: f32,
    /// Damping coefficient `c = 2ω` (critical).
    pub damping: f32,
}

impl SpringSpec {
    /// Critically damped spring tuned to Framer's duration semantics.
    pub const fn from_duration(duration: f32) -> Self {
        let omega = TAU / duration;
        Self {
            duration,
            omega,
            stiffness: omega * omega,
            damping: 2.0 * omega,
        }
    }

    /// `SPRING_UI = { duration: .28 }` → ω ≈ 22.44.
    pub const UI: Self = Self::from_duration(0.28);
    /// `SPRING_SURFACE = { duration: .32 }` → ω ≈ 19.63.
    pub const SURFACE: Self = Self::from_duration(0.32);
    /// `SPRING_POPOVER = { duration: .24 }` → ω ≈ 26.18.
    pub const POPOVER: Self = Self::from_duration(0.24);
}

pub const SPRING_UI: SpringSpec = SpringSpec::UI;
pub const SPRING_SURFACE: SpringSpec = SpringSpec::SURFACE;
pub const SPRING_POPOVER: SpringSpec = SpringSpec::POPOVER;

/// Relative displacement under which a spring is considered settled.
///
/// Framer's duration is perceptual; for a critically damped spring the
/// envelope reaches 2 % at `ωt ≈ 5.83`, i.e. `t ≈ 0.93 · duration`, which is
/// the value the UI promises.
const SETTLE_FRACTION: f32 = 0.02;

/// An animated scalar driven by a critically damped spring.
#[derive(Clone, Debug)]
pub struct Spring {
    spec: SpringSpec,
    value: f32,
    velocity: f32,
    target: f32,
    /// Displacement of the current leg, used to normalise the settle test.
    amplitude: f32,
}

impl Spring {
    /// A spring already resting at `target`.
    pub fn new(target: f32) -> Self {
        Self::with_spec(target, SPRING_UI)
    }

    /// A spring resting at `target` with an explicit token.
    pub fn with_spec(target: f32, spec: SpringSpec) -> Self {
        Self {
            spec,
            value: target,
            velocity: 0.0,
            target,
            amplitude: 1e-4,
        }
    }

    /// Starts at `value` and animates toward `target` (zero initial velocity).
    pub fn from_value(value: f32, target: f32) -> Self {
        let mut spring = Self::new(target);
        spring.value = value;
        spring.amplitude = (value - target).abs().max(1e-4);
        spring
    }

    pub fn spec(&self) -> SpringSpec {
        self.spec
    }

    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn velocity(&self) -> f32 {
        self.velocity
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// Retargets without discontinuity: position and velocity are preserved,
    /// which is what makes interruptible transitions feel physical.
    pub fn set_target(&mut self, target: f32) {
        if (target - self.target).abs() < f32::EPSILON {
            return;
        }
        self.target = target;
        self.amplitude = (self.value - target).abs().max(1e-4);
    }

    /// Jumps to `target`, cancelling the motion (reduced-motion fallback).
    pub fn snap_to(&mut self, target: f32) {
        self.value = target;
        self.velocity = 0.0;
        self.target = target;
        self.amplitude = 1e-4;
    }

    /// Sets the token while keeping the current position/velocity.
    pub fn set_spec(&mut self, spec: SpringSpec) {
        self.spec = spec;
    }

    /// Advances the spring by `dt` seconds.
    ///
    /// Closed-form critically damped response:
    /// `x(t) = target + (x₀ + (v₀ + ωx₀)t)e^{-ωt}`.
    pub fn step(&mut self, dt: f32) {
        if !(dt > 0.0) {
            return;
        }
        // Guard against tab-restore spikes: 250 ms is more than enough for a
        // spring that settles in 280 ms, and keeps exp() bounded.
        let dt = dt.min(0.25);
        let omega = self.spec.omega.max(1e-4);
        let x0 = self.value - self.target;
        let v0 = self.velocity;
        let decay = (-omega * dt).exp();
        let b = v0 + omega * x0;
        self.value = self.target + (x0 + b * dt) * decay;
        self.velocity = (v0 - omega * b * dt) * decay;
    }

    /// True once the spring is visually at rest (within 2 % of the leg).
    pub fn is_settled(&self) -> bool {
        let displacement = (self.value - self.target).abs();
        let velocity_limit = self.amplitude * self.spec.omega * SETTLE_FRACTION;
        if self.amplitude <= 1e-3 {
            return displacement < 1e-4 && self.velocity.abs() < velocity_limit.max(1e-4);
        }
        displacement <= self.amplitude * SETTLE_FRACTION
            && self.velocity.abs() <= velocity_limit
    }
}

/// CSS `cubic-bezier(x1, y1, x2, y2)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicBezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl CubicBezier {
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// `EASE_OUT = [0.22, 1, 0.36, 1]`.
    pub const EASE_OUT: Self = Self::new(0.22, 1.0, 0.36, 1.0);

    /// `ease-in-out`.
    pub const EASE_IN_OUT: Self = Self::new(0.42, 0.0, 0.58, 1.0);

    fn bezier(p1: f32, p2: f32, t: f32) -> f32 {
        // Cubic with endpoints 0 and 1.
        let inv = 1.0 - t;
        3.0 * inv * inv * t * p1 + 3.0 * inv * t * t * p2 + t * t * t
    }

    fn bezier_derivative(p1: f32, p2: f32, t: f32) -> f32 {
        let inv = 1.0 - t;
        3.0 * inv * inv * p1 + 6.0 * inv * t * (p2 - p1) + 3.0 * t * t * (1.0 - p2)
    }

    /// Evaluates `y` for a given `x` in `0..=1`.
    ///
    /// Newton–Raphson with a bisection fallback; endpoints are exact so CSS
    /// `0%`/`100%` states never shimmer.
    pub fn eval(&self, x: f32) -> f32 {
        if x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        let mut t = x;
        for _ in 0..8 {
            let error = Self::bezier(self.x1, self.x2, t) - x;
            if error.abs() < 1e-6 {
                return Self::bezier(self.y1, self.y2, t);
            }
            let derivative = Self::bezier_derivative(self.x1, self.x2, t);
            if derivative.abs() < 1e-6 {
                break;
            }
            t = (t - error / derivative).clamp(0.0, 1.0);
        }
        // Guaranteed convergence when Newton stalls on a flat segment.
        let mut low = 0.0_f32;
        let mut high = 1.0_f32;
        for _ in 0..40 {
            let mid = (low + high) * 0.5;
            let sample = Self::bezier(self.x1, self.x2, mid);
            if (sample - x).abs() < 1e-6 {
                return Self::bezier(self.y1, self.y2, mid);
            }
            if sample < x {
                low = mid;
            } else {
                high = mid;
            }
        }
        Self::bezier(self.y1, self.y2, (low + high) * 0.5)
    }
}

/// The shared `EASE_OUT` curve.
pub const EASE_OUT: CubicBezier = CubicBezier::EASE_OUT;

/// `cubic-bezier(0.22, 1, 0.36, 1)` evaluated at `t`.
pub fn ease_out(t: f32) -> f32 {
    EASE_OUT.eval(t)
}

/// `smoothstep(0, 1, t)` with clamping.
pub fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Linear interpolation, clamped on `t` only (values may extrapolate).
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f32 = 1.0 / 240.0;

    fn simulate(spring: &mut Spring, seconds: f32) -> f32 {
        let mut elapsed = 0.0;
        while elapsed < seconds {
            spring.step(FRAME);
            elapsed += FRAME;
            if spring.is_settled() {
                return elapsed;
            }
        }
        elapsed
    }

    #[test]
    fn tokens_match_the_audit() {
        assert!((SPRING_UI.omega - 22.44).abs() < 0.01);
        assert!((SPRING_UI.stiffness - 503.5).abs() < 1.0);
        assert!((SPRING_UI.damping - 44.88).abs() < 0.1);
        assert!((SPRING_SURFACE.omega - 19.63).abs() < 0.01);
        assert!((SPRING_POPOVER.omega - 26.18).abs() < 0.01);
        assert!((SPRING_UI.duration - 0.28).abs() < 1e-6);
    }

    #[test]
    fn spring_never_overshoots_from_rest() {
        for spec in [SPRING_UI, SPRING_SURFACE, SPRING_POPOVER] {
            let mut spring = Spring::from_value(0.0, 1.0);
            spring.set_spec(spec);
            let mut previous = 0.0;
            for _ in 0..480 {
                spring.step(FRAME);
                assert!(
                    spring.value() <= 1.0 + 1e-4,
                    "overshoot {} for {:?}",
                    spring.value(),
                    spec
                );
                assert!(spring.value() >= previous - 1e-5);
                previous = spring.value();
            }
            assert!((spring.value() - 1.0).abs() < 1e-3);
        }
    }

    #[test]
    fn spring_settles_within_the_token_duration() {
        for spec in [SPRING_UI, SPRING_SURFACE, SPRING_POPOVER] {
            let mut spring = Spring::from_value(0.0, 1.0);
            spring.set_spec(spec);
            let settle = simulate(&mut spring, 1.0);
            assert!(
                settle <= spec.duration * 1.02,
                "{:?} settled at {settle} > {}",
                spec,
                spec.duration * 1.02
            );
        }
    }

    #[test]
    fn negative_direction_behaves_symmetrically() {
        let mut up = Spring::from_value(0.0, 1.0);
        let mut down = Spring::from_value(0.0, -1.0);
        for _ in 0..240 {
            up.step(FRAME);
            down.step(FRAME);
            assert!((up.value() + down.value()).abs() < 1e-4);
        }
    }

    #[test]
    fn retarget_keeps_position_and_velocity() {
        let mut spring = Spring::from_value(0.0, 1.0);
        for _ in 0..10 {
            spring.step(FRAME);
        }
        let value = spring.value();
        let velocity = spring.velocity();
        spring.set_target(-1.0);
        assert_eq!(spring.value(), value);
        assert_eq!(spring.velocity(), velocity);
        assert_eq!(spring.target(), -1.0);
        // First step continues smoothly rather than jumping.
        spring.step(1e-4);
        assert!((spring.value() - value).abs() < 0.01);
    }

    #[test]
    fn snap_and_large_dt_are_stable() {
        let mut spring = Spring::from_value(0.0, 1.0);
        spring.step(0.25);
        assert!(spring.value().is_finite() && spring.velocity().is_finite());
        spring.step(f32::NAN);
        spring.step(-0.1);
        spring.snap_to(0.5);
        assert_eq!(spring.value(), 0.5);
        assert_eq!(spring.velocity(), 0.0);
        assert!(spring.is_settled());
    }

    #[test]
    fn bezier_endpoints_and_monotonicity() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(-3.0), 0.0);
        assert_eq!(ease_out(4.0), 1.0);

        let mut previous = 0.0;
        for step in 0..=200 {
            let x = step as f32 / 200.0;
            let y = ease_out(x);
            assert!(
                y >= previous - 1e-4,
                "ease_out not monotonic at {x}: {y} < {previous}"
            );
            previous = y;
        }
        // Fast-out shape used by every transition in the app: half the time
        // already covers ~96 % of the distance.
        assert!(ease_out(0.25) > 0.7);
        assert!(
            (0.93..=0.99).contains(&ease_out(0.5)),
            "ease_out(0.5) = {}",
            ease_out(0.5)
        );
    }

    #[test]
    fn utility_easings() {
        assert_eq!(smoothstep(0.0), 0.0);
        assert_eq!(smoothstep(0.5), 0.5);
        assert_eq!(smoothstep(1.0), 1.0);
        assert_eq!(smoothstep(-1.0), 0.0);
        assert_eq!(smoothstep(2.0), 1.0);
        assert_eq!(lerp(10.0, 20.0, 0.25), 12.5);
        assert_eq!(lerp(10.0, 20.0, -1.0), 10.0);
        assert_eq!(lerp(10.0, 20.0, 2.0), 20.0);
    }
}
