use std::mem::MaybeUninit;
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The short month names for the row's clock label (sidebar task step 2).
const MONTHS_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Format a worked duration for the row's info line (sidebar task step 2):
/// "45m" under an hour, "1h 25m" above, "2h" when exact. `None` under a
/// minute — the row leaves the part out.
pub(crate) fn worked_label(ms: u64) -> Option<String> {
    let total_min = ms / 60_000;
    if total_min == 0 {
        return None;
    }
    let h = total_min / 60;
    let m = total_min % 60;
    Some(match (h, m) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    })
}

/// The TIME cell's idle label (dock-polish task STEP 1): whole seconds under
/// a minute — "8s" — the [`worked_label`] shapes from a minute on. The caller
/// asks only for sessions that have a finished turn, so a session with one
/// never shows a dash.
pub(crate) fn idle_worked_label(ms: u64) -> String {
    let total_secs = ms / 1000;
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    worked_label(ms).unwrap_or_default()
}

/// The elapsed time of a running turn (sidebar task step 2, dock cells task
/// STEP 2): a turn under one minute counts in seconds — "25s" — the
/// [`idle_worked_label`] shapes from a minute on. `None` when no start is
/// known.
pub(crate) fn elapsed_label(started: Option<Instant>) -> Option<String> {
    let started = started?;
    Some(idle_worked_label(
        started.elapsed().as_millis() as u64,
    ))
}

/// Days since the Unix epoch to a civil date (Howard Hinnant's
/// `civil_from_days`), for the row's "18 Dec" clock label. Returns
/// (year, month 1..=12, day 1..=31). The app has no date crate (design task
/// step 4), so the conversion is done here.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    // The era starts in March, so January and February belong to the next
    // calendar year.
    (y + i64::from(m <= 2), m as u32, d as u32)
}

/// The clock time at a row's right edge (sidebar task step 2): `HH:MM` for
/// today and yesterday, `18 Dec` for older days. `today` is today's local
/// day number and `tz_offset` the local UTC offset in seconds, both as in
/// [`local_day_number`].
pub(crate) fn clock_label(updated_ms: u64, tz_offset: i64, today: i64) -> String {
    let local_secs = (updated_ms as i64) / 1000 + tz_offset;
    let day = local_secs.div_euclid(86_400);
    if day < today - 1 {
        let (_year, month, mday) = civil_from_days(day);
        format!("{mday} {}", MONTHS_ABBR[(month - 1) as usize])
    } else {
        let hour = local_secs.div_euclid(3_600).rem_euclid(24);
        let minute = local_secs.div_euclid(60).rem_euclid(60);
        format!("{hour:02}:{minute:02}")
    }
}

/// The local UTC offset in seconds, read once from `localtime_r` (design task
/// step 4). A failed call falls back to 0 (UTC), which only shifts the group
/// boundaries by a few hours.
pub(crate) fn local_utc_offset_secs() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(read_utc_offset_secs)
}

/// glibc's `struct tm` as laid out on x86_64 (design task step 4). Only
/// `tm_gmtoff` is read; the earlier fields keep their order so the offset
/// lands at the right place (after `tm_isdst`, 8-byte aligned).
#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const i8,
}

extern "C" {
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
}

/// Read the local UTC offset from `localtime_r` (design task step 4). Returns
/// 0 if the call fails or yields an implausible offset.
fn read_utc_offset_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut tm = MaybeUninit::<Tm>::uninit();
    // Safety: `localtime_r` writes through `result` and returns it; the
    // pointer is valid for the call and `tm` outlives it. `secs` is a valid
    // `time_t` (i64 on x86_64 Linux).
    let ptr = unsafe { localtime_r(&secs, tm.as_mut_ptr()) };
    if ptr.is_null() {
        return 0;
    }
    // Safety: `ptr` is non-null and points to the initialised `tm`.
    let offset = unsafe { (*ptr).tm_gmtoff };
    // A real zone offset is within ±14 h; anything else means the struct did
    // not line up, so fall back to UTC.
    if offset.abs() <= 14 * 3600 {
        offset
    } else {
        0
    }
}

/// The local day number for an instant (design task step 4): whole days since
/// the epoch at the given UTC offset. Used to bucket sessions into groups.
pub(crate) fn local_day_number(epoch_ms: u64, offset_secs: i64) -> i64 {
    ((epoch_ms as i64) / 1000 + offset_secs).div_euclid(86_400)
}
