//! Headset battery watch for the background service: when to show the Windows low-battery
//! notification, and how long the charge lasts. Both are plain state fed with battery readings,
//! so the tray and its Win32 calls stay out of them.

use crate::indicators::LOW_BATTERY_THRESHOLD;
use crate::protocol::BatteryInfo;
use std::time::{Duration, Instant};

/// After the notification, it can show again once the headset charges or reaches this level.
pub const REARM_PERCENT: u8 = 20;
/// The time left is measured over at least this much headset-on time since the last charge...
pub const ESTIMATE_MIN_TIME: Duration = Duration::from_secs(30 * 60);
/// ...and at least this big a drop.
pub const ESTIMATE_MIN_DROP: u8 = 3;
/// The service reads the battery at least once a minute while the headset is connected. A longer
/// gap between readings means the headset, the station or the PC was off; at most this much of
/// it counts as time the battery was in use.
const MAX_READING_GAP: Duration = Duration::from_secs(10 * 60);
/// A rise this big without a charging report means the headset was charged while the app could
/// not see it. Smaller rises are reading noise.
const UNSEEN_CHARGE: u8 = 3;

/// Where a battery reading came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// Reported while the headset link was already up: a change notice or a routine read.
    Live,
    /// The first reading after the link came up (app start, wake, reconnect). It shows a level,
    /// not a drop, so it never shows the notification.
    Reconnect,
}

/// Shows the low-battery notification once when the charge drops below 15 % while not charging,
/// and again only after the headset charges or reaches 20 %.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LowBatteryAlert {
    /// `None` until the first reading: without a level to drop from there is no drop.
    armed: Option<bool>,
}

impl LowBatteryAlert {
    /// Returns true when this reading should show the notification. `enabled` is the Settings
    /// switch: a drop while it is off still counts, so turning it on later shows nothing stale.
    pub fn observe(&mut self, battery: BatteryInfo, reading: Reading, enabled: bool) -> bool {
        let low = !battery.charging && battery.percent < LOW_BATTERY_THRESHOLD;
        let rearm = battery.charging || battery.percent >= REARM_PERCENT;
        let was_armed = self.armed == Some(true);
        self.armed = Some(if rearm {
            true
        } else if low {
            false
        } else {
            self.armed.unwrap_or(true)
        });
        low && was_armed && reading == Reading::Live && enabled
    }
}

/// Estimates the time left from how fast the charge dropped since the last charge.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DischargeEstimate {
    /// Charge at the first reading after the last charge.
    start: Option<u8>,
    /// Lowest charge read since then...
    latest: u8,
    /// ...and the headset-on time from `start` until it was first read.
    latest_at: Duration,
    /// Headset-on time since `start`.
    on_time: Duration,
    last_reading: Option<Instant>,
}

impl DischargeEstimate {
    pub fn observe(&mut self, battery: BatteryInfo, now: Instant) {
        if battery.charging {
            *self = Self::default();
            return;
        }
        if let Some(prev) = self.last_reading {
            self.on_time += now.saturating_duration_since(prev).min(MAX_READING_GAP);
        }
        self.last_reading = Some(now);
        match self.start {
            Some(_) if battery.percent >= self.latest.saturating_add(UNSEEN_CHARGE) => {
                self.begin(battery.percent);
            }
            Some(_) if battery.percent < self.latest => {
                self.latest = battery.percent;
                self.latest_at = self.on_time;
            }
            Some(_) => {}
            None => self.begin(battery.percent),
        }
    }

    fn begin(&mut self, percent: u8) {
        self.start = Some(percent);
        self.latest = percent;
        self.latest_at = Duration::ZERO;
        self.on_time = Duration::ZERO;
    }

    /// Time left at the current rate, once the rate is measured over at least 30 minutes and a
    /// 3 % drop. It changes when the charge does, not every minute.
    pub fn remaining(&self) -> Option<Duration> {
        let drop = self.start?.saturating_sub(self.latest);
        if drop < ESTIMATE_MIN_DROP || self.latest_at < ESTIMATE_MIN_TIME {
            return None;
        }
        let per_percent = self.latest_at.as_secs_f64() / f64::from(drop);
        Some(Duration::from_secs_f64(per_percent * f64::from(self.latest)))
    }
}

/// Everything the service tracks about the battery between readings.
#[derive(Debug, Default)]
pub struct BatteryWatch {
    alert: LowBatteryAlert,
    estimate: DischargeEstimate,
}

impl BatteryWatch {
    /// Record one reading. Returns true when it should show the low-battery notification.
    pub fn observe(
        &mut self,
        battery: BatteryInfo,
        reading: Reading,
        notify: bool,
        now: Instant,
    ) -> bool {
        self.estimate.observe(battery, now);
        self.alert.observe(battery, reading, notify)
    }

    pub fn minutes_left(&self) -> Option<u32> {
        self.estimate
            .remaining()
            .map(|left| u32::try_from(left.as_secs() / 60).unwrap_or(u32::MAX))
    }
}

/// Rounded time left for display: "45 min", "12 h" or "5 days".
pub fn format_time_left(minutes: u32) -> String {
    let rounded = (minutes.saturating_add(2) / 5 * 5).max(5);
    if rounded < 60 {
        return format!("{rounded} min");
    }
    let hours = minutes.saturating_add(30) / 60;
    if hours < 48 {
        format!("{hours} h")
    } else {
        format!("{} days", minutes.saturating_add(12 * 60) / (24 * 60))
    }
}

/// Text of the Windows notification shown when the battery runs low.
pub fn low_battery_message(percent: u8, minutes_left: Option<u32>) -> String {
    match minutes_left {
        Some(m) => format!(
            "{percent}% left, about {}. Charge the headset soon.",
            format_time_left(m)
        ),
        None => format!("{percent}% left. Charge the headset soon."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_battery(percent: u8) -> BatteryInfo {
        BatteryInfo {
            charging: false,
            percent,
        }
    }

    fn charging(percent: u8) -> BatteryInfo {
        BatteryInfo {
            charging: true,
            percent,
        }
    }

    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn the_notification_shows_once_below_15_percent_while_not_charging() {
        let mut alert = LowBatteryAlert::default();
        assert!(!alert.observe(on_battery(30), Reading::Reconnect, true));
        let shown: Vec<u8> = (10..=20)
            .rev()
            .filter(|&p| alert.observe(on_battery(p), Reading::Live, true))
            .collect();
        assert_eq!(shown, [14], "once, at the first reading below 15%");
        // Repeating the same low reading shows nothing more.
        assert!(!alert.observe(on_battery(10), Reading::Live, true));

        // Below 15 % while charging is not a warning.
        let mut alert = LowBatteryAlert::default();
        alert.observe(on_battery(16), Reading::Reconnect, true);
        assert!(!alert.observe(charging(14), Reading::Live, true));
        assert!(!alert.observe(charging(12), Reading::Live, true));
    }

    #[test]
    fn the_notification_rearms_after_charging_or_reaching_20_percent() {
        let mut alert = LowBatteryAlert::default();
        alert.observe(on_battery(16), Reading::Reconnect, true);
        assert!(alert.observe(on_battery(14), Reading::Live, true));
        // Back between 15 and 19 % is not enough to warn again.
        assert!(!alert.observe(on_battery(17), Reading::Live, true));
        assert!(!alert.observe(on_battery(13), Reading::Live, true));

        // Charging re-arms it, even while still low.
        assert!(!alert.observe(charging(13), Reading::Live, true));
        assert!(alert.observe(on_battery(12), Reading::Live, true));

        // So does reaching 20 %.
        assert!(!alert.observe(on_battery(20), Reading::Live, true));
        assert!(alert.observe(on_battery(14), Reading::Live, true));
    }

    #[test]
    fn a_reconnect_reading_is_never_a_fresh_drop() {
        // The app starts, or the headset wakes, already below 15 %.
        let mut alert = LowBatteryAlert::default();
        assert!(!alert.observe(on_battery(12), Reading::Reconnect, true));
        assert!(!alert.observe(on_battery(11), Reading::Live, true));

        // Already shown, then the headset sleeps and comes back still low: no replay.
        let mut alert = LowBatteryAlert::default();
        alert.observe(on_battery(30), Reading::Reconnect, true);
        assert!(alert.observe(on_battery(14), Reading::Live, true));
        assert!(!alert.observe(on_battery(14), Reading::Reconnect, true));
        assert!(!alert.observe(on_battery(13), Reading::Live, true));

        // It dropped below 15 % while the headset was away: that is not a drop the app saw.
        let mut alert = LowBatteryAlert::default();
        alert.observe(on_battery(30), Reading::Reconnect, true);
        assert!(!alert.observe(on_battery(13), Reading::Reconnect, true));
        assert!(!alert.observe(on_battery(12), Reading::Live, true));

        // Without any earlier reading, a live one has nothing to drop from.
        let mut alert = LowBatteryAlert::default();
        assert!(!alert.observe(on_battery(12), Reading::Live, true));
        assert!(!alert.observe(on_battery(11), Reading::Live, true));
    }

    #[test]
    fn the_notification_switch_is_respected_and_a_drop_while_off_is_not_shown_later() {
        let mut alert = LowBatteryAlert::default();
        alert.observe(on_battery(16), Reading::Reconnect, false);
        assert!(!alert.observe(on_battery(14), Reading::Live, false));
        // Turned on again while still low: nothing stale appears.
        assert!(!alert.observe(on_battery(13), Reading::Live, true));
        // The next real drop shows it.
        alert.observe(charging(40), Reading::Live, true);
        alert.observe(on_battery(40), Reading::Live, true);
        assert!(alert.observe(on_battery(14), Reading::Live, true));
    }

    /// Feed a steady discharge to `est`: one reading a minute for `minutes`, dropping 1 % every
    /// `minutes_per_percent` minutes from `from`. Returns the time after the last reading.
    fn discharge(
        est: &mut DischargeEstimate,
        start: Instant,
        from: u8,
        minutes: u32,
        minutes_per_percent: u32,
    ) -> Instant {
        let mut now = start;
        for m in 0..=minutes {
            now = start + MIN * m;
            let percent = from - (m / minutes_per_percent) as u8;
            est.observe(on_battery(percent), now);
        }
        now
    }

    #[test]
    fn no_estimate_before_30_minutes_and_a_3_percent_drop() {
        let t0 = Instant::now();
        // Fast drain: 3 % in 15 minutes is a big enough drop, but too short to measure.
        let mut est = DischargeEstimate::default();
        discharge(&mut est, t0, 90, 15, 5);
        assert_eq!(est.remaining(), None);
        let mut est = DischargeEstimate::default();
        discharge(&mut est, t0, 90, 29, 5);
        assert_eq!(est.remaining(), None, "5 % in 29 minutes is still under 30 minutes");

        // Slow drain: 2 hours but only 2 %.
        let mut est = DischargeEstimate::default();
        discharge(&mut est, t0, 90, 120, 60);
        assert_eq!(est.remaining(), None);

        // 3 % over 30 minutes is enough.
        let mut est = DischargeEstimate::default();
        discharge(&mut est, t0, 90, 30, 10);
        assert!(est.remaining().is_some());
    }

    #[test]
    fn a_steady_discharge_gives_sane_hours_and_ignores_time_the_headset_was_off() {
        let t0 = Instant::now();
        // 1 % every 6 minutes (10 %/h): at 80 % there are about 8 hours left.
        let mut est = DischargeEstimate::default();
        let now = discharge(&mut est, t0, 100, 120, 6);
        let hours = est.remaining().unwrap().as_secs_f64() / 3600.0;
        assert!((7.5..=8.5).contains(&hours), "{hours} h");

        // The headset is off overnight: those hours do not slow the measured rate.
        let morning = now + Duration::from_secs(10 * 3600);
        est.observe(on_battery(80), morning);
        discharge(&mut est, morning, 80, 60, 6);
        let hours = est.remaining().unwrap().as_secs_f64() / 3600.0;
        assert!((6.5..=7.5).contains(&hours), "{hours} h at 70 %");

        // A long-lasting battery (1 % every 3 hours) gives days, read every minute.
        let mut est = DischargeEstimate::default();
        discharge(&mut est, t0, 100, 9 * 60, 180);
        let hours = est.remaining().unwrap().as_secs_f64() / 3600.0;
        assert!((280.0..=300.0).contains(&hours), "{hours} h");
    }

    #[test]
    fn the_estimate_restarts_after_charging() {
        let t0 = Instant::now();
        let mut est = DischargeEstimate::default();
        let now = discharge(&mut est, t0, 60, 60, 6);
        assert!(est.remaining().is_some());

        // Plugged in: no estimate while charging, and the old rate is forgotten.
        est.observe(charging(55), now + MIN);
        assert_eq!(est.remaining(), None);
        let unplugged = now + MIN * 30;
        discharge(&mut est, unplugged, 90, 20, 6);
        assert_eq!(est.remaining(), None, "needs 30 minutes and 3 % again");
        discharge(&mut est, unplugged + MIN * 21, 86, 30, 6);
        assert!(est.remaining().is_some());

        // Charged while the app could not see it: the next reading starts over too.
        let later = unplugged + Duration::from_secs(5 * 3600);
        est.observe(on_battery(100), later);
        assert_eq!(est.remaining(), None);
        // A one-point rise is reading noise and keeps the estimate.
        let mut est = DischargeEstimate::default();
        let now = discharge(&mut est, t0, 60, 60, 6);
        let before = est.remaining();
        est.observe(on_battery(51), now + MIN);
        assert_eq!(est.remaining(), before);
    }

    #[test]
    fn time_left_reads_in_minutes_hours_or_days() {
        assert_eq!(format_time_left(0), "5 min");
        assert_eq!(format_time_left(43), "45 min");
        assert_eq!(format_time_left(90), "2 h");
        assert_eq!(format_time_left(12 * 60 + 10), "12 h");
        assert_eq!(format_time_left(47 * 60), "47 h");
        assert_eq!(format_time_left(290 * 60), "12 days");
        assert_eq!(
            low_battery_message(14, Some(150)),
            "14% left, about 3 h. Charge the headset soon."
        );
        assert_eq!(low_battery_message(9, None), "9% left. Charge the headset soon.");

        let mut watch = BatteryWatch::default();
        let t0 = Instant::now();
        for m in 0..=60u32 {
            let percent = 70 - (m / 6) as u8;
            watch.observe(on_battery(percent), Reading::Live, true, t0 + MIN * m);
        }
        // 60 % left at 10 %/h.
        assert_eq!(watch.minutes_left(), Some(360));
    }
}
