//! The local clock and calendar.

const MINUTES_PER_DAY: i64 = 24 * 60;

/// Milliseconds since 1970-01-01 (UTC).
pub fn now_millis() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// A local wall-clock minute, for schedules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalMinute {
    /// Days since 1970-01-01 (local calendar).
    pub day: i64,
    /// 0 = Monday ... 6 = Sunday.
    pub weekday: u8,
    /// Minutes after midnight.
    pub minute: u32,
}

impl LocalMinute {
    /// The minute `minute` (after midnight) of the day `day` (since 1970-01-01).
    pub fn from_day_minute(day: i64, minute: u32) -> Self {
        // 1970-01-01 was a Thursday (= 3 when Monday is 0).
        Self { day, weekday: (day + 3).rem_euclid(7) as u8, minute }
    }

    fn total(self) -> i64 {
        self.day * MINUTES_PER_DAY + i64::from(self.minute)
    }

    /// How many minutes `earlier` lies before this one.
    pub fn minutes_since(self, earlier: Self) -> i64 {
        self.total() - earlier.total()
    }

    /// The minute that lies `minutes` before this one.
    #[must_use]
    pub fn minus_minutes(self, minutes: i64) -> Self {
        let total = self.total() - minutes;
        Self::from_day_minute(total.div_euclid(MINUTES_PER_DAY), total.rem_euclid(MINUTES_PER_DAY) as u32)
    }
}

/// A moment on the local calendar and clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    /// For example 2026.
    pub year: i64,
    /// 1 = January ... 12 = December.
    pub month: u32,
    /// Day of the month, from 1.
    pub day: u32,
    /// 0 to 23.
    pub hour: u32,
    /// 0 to 59.
    pub minute: u32,
}

/// Days since 1970-01-01 for a date (proleptic Gregorian calendar).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_from_march = (i64::from(month) + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The current local time, to the minute.
pub fn local_now() -> LocalMinute {
    let now = imp::local_now();
    LocalMinute::from_day_minute(days_from_civil(now.year, now.month, now.day), now.hour * 60 + now.minute)
}

/// The local date and time of a moment given in milliseconds since 1970-01-01 (UTC), with
/// the summer or winter time that was in force then.
pub fn local_date_time(millis: i64) -> LocalDateTime {
    imp::local_date_time(millis).unwrap_or_else(|| utc_date_time(millis))
}

fn utc_date_time(millis: i64) -> LocalDateTime {
    let minutes = millis.div_euclid(60_000);
    let (year, month, day) = civil_from_days(minutes.div_euclid(MINUTES_PER_DAY));
    let minute = minutes.rem_euclid(MINUTES_PER_DAY) as u32;
    LocalDateTime { year, month, day, hour: minute / 60, minute: minute % 60 }
}

/// The date that lies `days` after 1970-01-01 (the inverse of [`days_from_civil`]).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_from_march + 2) / 5 + 1) as u32;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 } as u32;
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(windows)]
mod imp {
    use super::LocalDateTime;
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

    const EMPTY: SYSTEMTIME =
        SYSTEMTIME { wYear: 0, wMonth: 0, wDayOfWeek: 0, wDay: 0, wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0 };
    /// From 1601-01-01, where Windows starts counting, to 1970-01-01.
    const EPOCH_DIFFERENCE_MILLIS: i64 = 11_644_473_600_000;

    fn convert(t: &SYSTEMTIME) -> LocalDateTime {
        LocalDateTime {
            year: i64::from(t.wYear),
            month: u32::from(t.wMonth),
            day: u32::from(t.wDay),
            hour: u32::from(t.wHour),
            minute: u32::from(t.wMinute),
        }
    }

    pub(super) fn local_now() -> LocalDateTime {
        let mut now = EMPTY;
        // SAFETY: the call only fills the struct it is given.
        unsafe { GetLocalTime(&raw mut now) };
        convert(&now)
    }

    pub(super) fn local_date_time(millis: i64) -> Option<LocalDateTime> {
        // Windows counts in steps of 100 nanoseconds.
        let ticks = u64::try_from(millis.checked_add(EPOCH_DIFFERENCE_MILLIS)?).ok()?.checked_mul(10_000)?;
        let file_time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let (mut utc, mut local) = (EMPTY, EMPTY);
        // SAFETY: plain conversions between structs that live here; no time zone given means
        // the PC's own.
        let ok = unsafe {
            FileTimeToSystemTime(&raw const file_time, &raw mut utc) != 0
                && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &raw const utc, &raw mut local) != 0
        };
        ok.then(|| convert(&local))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::LocalDateTime;

    // Without a time-zone database, UTC is used.
    pub(super) fn local_now() -> LocalDateTime {
        super::utc_date_time(super::now_millis())
    }

    pub(super) fn local_date_time(_: i64) -> Option<LocalDateTime> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_math() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for (y, m, d) in [(1970, 1, 1), (2000, 2, 29), (2026, 12, 16), (1999, 12, 31), (1969, 7, 20)] {
            assert_eq!(civil_from_days(days_from_civil(y, m, d)), (y, m, d));
        }
        let monday = days_from_civil(2026, 12, 14);
        assert_eq!(LocalMinute::from_day_minute(monday, 0).weekday, 0);
        let sunday_night = LocalMinute::from_day_minute(days_from_civil(2026, 12, 13), 23 * 60 + 59);
        assert_eq!(sunday_night.weekday, 6);
        let next = sunday_night.minus_minutes(-1);
        assert_eq!((next.weekday, next.minute), (0, 0));
        assert_eq!(next.minutes_since(sunday_night), 1);
    }

    #[test]
    fn local_time_is_the_clock_on_the_wall() {
        let now = local_now();
        assert!(now.minute < 1440 && now.weekday < 7);
        // The same moment, asked for in the two ways there are.
        let same = local_date_time(now_millis());
        let same = LocalMinute::from_day_minute(days_from_civil(same.year, same.month, same.day), same.hour * 60 + same.minute);
        assert!((0..=1).contains(&same.minutes_since(now)), "{same:?} is not {now:?}");
        assert_eq!(utc_date_time(0), LocalDateTime { year: 1970, month: 1, day: 1, hour: 0, minute: 0 });
    }
}
