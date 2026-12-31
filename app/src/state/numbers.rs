//! The status numbers: token rates, compact counts, context use, tooltips and event times.
use super::*;

/// Step 7: output tokens per second, rounded to the nearest whole number.
/// A rate needs a real sample: under 20 tokens or under 200 ms it is `None`,
/// so a short blip never puts a noisy number in the status bar.
pub(super) fn tok_rate(tokens: u64, elapsed: Duration) -> Option<u32> {
    if tokens < 20 {
        return None;
    }
    let ms = elapsed.as_millis() as u64;
    if ms < 200 {
        return None;
    }
    let per_mille = tokens.saturating_mul(1000);
    Some(((per_mille + ms / 2) / ms) as u32)
}

/// The session average rate: total output tokens over total time from first
/// delta to step end, across every finished step that produced a rate —
/// rounded like `tok_rate`. Under the sample floor (20 tokens, 200 ms) it is
/// `None`, so the average never shows before the first real step.
pub(crate) fn avg_rate(tokens: u64, ms: u64) -> Option<u32> {
    if tokens < 20 || ms < 200 {
        return None;
    }
    let per_mille = tokens.saturating_mul(1000);
    Some(((per_mille + ms / 2) / ms) as u32)
}

/// Status strip (STEP 3 of the task): the compact number format — below
/// 1000 the plain number, below a million whole thousands ("12K", "820K"),
/// above it millions rounded to one decimal with a trailing ".0" stripped
/// ("2.5M", "38.5M", "1M"). A missing value is the caller's dash, never
/// this function's: it always has a number to format.
pub fn short_number(n: u64) -> String {
    if n < 1000 {
        format!("{n}")
    } else if n < 1_000_000 {
        format!("{}K", n / 1000)
    } else {
        let tenths = (n + 50_000) / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    }
}

/// Status strip (STEP 3): the CONTEXT cell's use of the context window —
/// the percent (0..=100, rounded by integer division) and whether it reads
/// amber, from 80 % up. `None` when no usage sample has arrived.
pub fn context_percent(context_tokens: Option<u64>, context_window: u64) -> Option<(u64, bool)> {
    let tokens = context_tokens?;
    let percent = tokens
        .saturating_mul(100)
        .checked_div(context_window)
        .unwrap_or(0);
    Some((percent, percent >= 80))
}

/// The 2026-12-24 task: the SPEED cell's third row in two parts — the
/// average and the cache share at the left, joined with " · " and carrying
/// only the parts that exist ("avg 180 · cache 97%"); the session's written
/// tokens at the right, in [`short_number`] ("1.1M written").
pub fn speed_detail(avg: Option<u32>, cache: Option<u8>, written: u64) -> (String, String) {
    let mut left: Vec<String> = Vec::new();
    if let Some(avg) = avg {
        left.push(format!("avg {avg}"));
    }
    if let Some(cache) = cache {
        left.push(format!("cache {cache}%"));
    }
    (left.join(" · "), format!("{} written", short_number(written)))
}

/// The 2026-12-24 task: the CONTEXT cell's muted line, after the label —
/// the tokens over the window and, when the engine's summarize point is
/// known, how many tokens remain until it: "46K of 131K · 61K until it
/// compacts". At or over the summarize point the line ends "· compacts
/// next". Without a usage sample the first figure is the dash.
pub fn context_use(tokens: Option<u64>, window: u64, compact_at: Option<u64>) -> String {
    let used = match tokens {
        Some(tokens) => short_number(tokens),
        None => "—".to_string(),
    };
    let tail = match (tokens, compact_at) {
        (Some(tokens), Some(compact_at)) if tokens >= compact_at => {
            " · compacts next".to_string()
        }
        (Some(tokens), Some(compact_at)) => {
            format!(" · {} until it compacts", short_number(compact_at - tokens))
        }
        _ => String::new(),
    };
    format!("{used} of {}{tail}", short_number(window))
}

/// The 2026-12-24 task: the SPEED cell's tooltip line — the read and the
/// cached total beside it: "1.5M read · 38.5M more came from the cache".
pub fn tokens_tooltip(read: u64, cached: u64) -> String {
    format!(
        "{} read · {} more came from the cache",
        short_number(read),
        short_number(cached)
    )
}

/// Window dock task STEP 4: the event time of an envelope's `time` field,
/// in epoch milliseconds. The wire carries it as a number of milliseconds
/// since the epoch (session_log.rs's `now_ms`); the app's fixtures carry
/// RFC 3339 strings. Both are accepted; anything else is `None`.
pub(super) fn event_time_millis(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => {
            if let Ok(millis) = text.parse::<u64>() {
                return Some(millis);
            }
            iso8601_to_millis(text)
        }
        _ => None,
    }
}

/// Window dock task STEP 4: an RFC 3339 / ISO 8601 timestamp to epoch
/// milliseconds — "YYYY-MM-DDTHH:MM:SS", an optional `.fraction` and an
/// optional zone (`Z`, `+HH:MM`, `-HHMM`, `+HH`). A naive timestamp (no
/// zone) reads as UTC. The app has no date crate, so the conversion is
/// done here (the same way [`crate::clock`] does it in reverse).
fn iso8601_to_millis(text: &str) -> Option<u64> {
    // The date part.
    let mut sections = text.split(['T', 't', ' ']);
    let mut date = sections.next()?.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    if date.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // The time part, split from the zone suffix.
    let rest = sections.next()?;
    if sections.next().is_some() {
        return None;
    }
    let (time, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let mut clock = time.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second = clock.next()?;
    if clock.next().is_some() || hour > 23 || minute > 59 {
        return None;
    }
    let (second, fraction) = match second.split_once('.') {
        Some((second, fraction)) => (second, Some(fraction)),
        None => (second, None),
    };
    let second: i64 = second.parse().ok()?;
    if second > 59 {
        return None;
    }
    // The fraction, scaled to milliseconds (at most three digits count).
    let mut fraction_millis: u64 = 0;
    if let Some(fraction) = fraction {
        let take = fraction.len().min(3);
        let mut value: u64 = 0;
        for byte in fraction.as_bytes()[..take].iter() {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + u64::from(byte - b'0');
        }
        for _ in take..3 {
            value *= 10;
        }
        fraction_millis = value;
    }
    // The zone's offset from UTC.
    let offset_millis: i64 = if zone.is_empty() || zone == "Z" || zone == "z" {
        0
    } else {
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let body = &zone[1..];
        let (oh, om) = match body.split_once(':') {
            Some((hour, minute)) => (hour, minute),
            None if body.len() == 4 => (&body[..2], &body[2..]),
            None if body.len() == 2 => (body, "00"),
            _ => return None,
        };
        let oh: i64 = oh.parse().ok()?;
        let om: i64 = om.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3_600_000 + om * 60_000)
    };
    // Days from the epoch to the civil date (Howard Hinnant's
    // `days_from_civil`), then the whole instant.
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let millis = days * 86_400_000
        + hour * 3_600_000
        + minute * 60_000
        + second * 1_000
        + fraction_millis as i64
        - offset_millis;
    if millis < 0 {
        return None;
    }
    Some(millis as u64)
}
