//! Motion helpers: springs, the animated EQ curve, and the Windows reduced-motion preference.

use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
};

/// Delay between neighboring bands when a whole new curve arrives, so it rolls in left to right.
const WAVE_STAGGER: f64 = 0.022;
const PULSE_SECS: f64 = 0.75;

/// Damped spring with a small overshoot.
#[derive(Clone, Copy, Default)]
pub struct Spring {
    pub value: f32,
    velocity: f32,
}

impl Spring {
    pub fn at(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
        }
    }

    /// Advance towards `target`; returns true while still moving. `eps` is the rest distance.
    pub fn step(&mut self, target: f32, dt: f32, eps: f32) -> bool {
        const STIFFNESS: f32 = 210.0;
        const DAMPING: f32 = 23.0;
        let mut left = dt;
        while left > 0.0 {
            let h = left.min(1.0 / 120.0);
            let accel = (target - self.value) * STIFFNESS - self.velocity * DAMPING;
            self.velocity += accel * h;
            self.value += self.velocity * h;
            left -= h;
        }
        if (target - self.value).abs() < eps && self.velocity.abs() < eps * 20.0 {
            *self = Self::at(target);
            return false;
        }
        true
    }
}

/// Displayed state of the EQ curve. Starts flat so the curve rises when the window opens.
#[derive(Default)]
pub struct CurveMotion {
    bands: [Spring; 10],
    targets: [f32; 10],
    pub enabled: Spring,
    now: f64,
    wave_at: Option<f64>,
    pulse_at: Option<f64>,
    wave_requested: bool,
    reduced: bool,
}

impl CurveMotion {
    pub fn new(reduced: bool) -> Self {
        Self {
            wave_requested: true,
            reduced,
            ..Default::default()
        }
    }

    pub fn gains(&self) -> [f32; 10] {
        self.bands.map(|b| b.value)
    }

    pub fn start_wave(&mut self) {
        self.wave_requested = !self.reduced;
    }

    pub fn start_pulse(&mut self) {
        if !self.reduced {
            self.pulse_at = Some(self.now);
        }
    }

    /// Progress of the confirmation spark, if one is running.
    pub fn pulse(&self) -> Option<f32> {
        self.pulse_at
            .map(|at| ((self.now - at) / PULSE_SECS) as f32)
    }

    /// Keep a band glued to the pointer while it is dragged.
    pub fn snap(&mut self, band: usize, gain: f32) {
        self.bands[band] = Spring::at(gain);
        self.targets[band] = gain;
    }

    pub fn tick(&mut self, gains: &[f32; 10], enabled: bool, now: f64, dt: f32) -> bool {
        self.now = now;
        if std::mem::take(&mut self.wave_requested) {
            self.wave_at = Some(now);
        }
        let enabled = if enabled { 1.0 } else { 0.0 };
        if self.reduced {
            self.bands = gains.map(Spring::at);
            self.enabled = Spring::at(enabled);
            return false;
        }
        let mut moving = self.enabled.step(enabled, dt, 0.002);
        for (i, gain) in gains.iter().enumerate() {
            let waiting = self
                .wave_at
                .is_some_and(|at| now - at < i as f64 * WAVE_STAGGER);
            if waiting {
                moving = true;
            } else {
                self.targets[i] = *gain;
            }
            moving |= self.bands[i].step(self.targets[i], dt, 0.01);
        }
        if self
            .wave_at
            .is_some_and(|at| now - at > 10.0 * WAVE_STAGGER)
        {
            self.wave_at = None;
        }
        if self.pulse_at.is_some_and(|at| now - at > PULSE_SECS) {
            self.pulse_at = None;
        }
        moving || self.pulse_at.is_some()
    }
}

/// True when the user turned off "Animation effects" in Windows accessibility settings.
pub fn reduced_motion() -> bool {
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0)
    };
    ok != 0 && enabled == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_settles_exactly_on_target() {
        let mut s = Spring::at(0.0);
        let frames = (0..240)
            .take_while(|_| s.step(8.0, 1.0 / 60.0, 0.01))
            .count();
        assert!(frames < 90, "took {frames} frames");
        assert_eq!(s.value, 8.0);
    }

    #[test]
    fn reduced_motion_shows_the_final_curve_immediately() {
        let gains = [3.0; 10];
        let mut c = CurveMotion::new(true);
        assert!(!c.tick(&gains, true, 0.0, 0.016));
        assert_eq!(c.gains(), gains);
    }
}
