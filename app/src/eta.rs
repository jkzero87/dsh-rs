//! Time-left estimate (STEP 2 of the status strip task).
//!
//! Pure functions over the engine's `taskMinutes` sample — the durations in
//! minutes of every completed turn of 10 minutes or more, oldest first. The
//! window feeds them the sample, the elapsed minutes of the running turn
//! (`el`) and the progress of the step count (`f`, from
//! [`crate::state::step_count`]); nothing here touches the server.
//!
//! The shape of the estimate:
//!
//! - `h` — the median of the sample values greater than `el`, or `el * 1.3`
//!   when the sample holds none: the horizon a turn of this shape usually
//!   reaches.
//! - `total` — a geometric blend of the horizon and the turn's own implied
//!   total: `exp((1 - f) * ln(h) + f * ln(max(el / f, el * 1.03)))`. At
//!   `f = 0` it is `h`; at `f = 1` it is `el * 1.03`.
//! - The range of `total`: `total / k` to `total * k`, `k = 1.5` while
//!   `f < 0.6` and `1.3` from `0.6` on. What is left is the range minus
//!   `el`, its low end never under a minute.
//!
//! Text rules: the ends of the left range round to 1 minute under 10 and to
//! 5 minutes from 10 on; equal ends read "~10m left"; from 60 minutes a
//! value writes as "1h 10m". With no task list yet, the text comes from the
//! 25th and 90th percentiles of the sample ("usually 20–73m", whole
//! minutes). Fewer than 5 sample values, or no task list and a prompt under
//! 500 characters, show nothing.

/// The floor of the sample: fewer values than this and nothing shows.
pub const MIN_SAMPLE: usize = 5;

/// The shortest prompt that earns an estimate with no task list yet.
pub const MIN_PROMPT_CHARS: usize = 500;

/// The median of `values`, or `None` when empty: the middle value of the
/// sorted list; with an even count, the mean of the two middle ones.
pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}

/// The `q`-th percentile (0..=100) of `values`, with linear interpolation
/// between the closest ranks.
pub fn percentile(values: &[f64], q: f64) -> f64 {
    let mut sorted: Vec<f64> = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    match sorted.len() {
        0 => 0.0,
        1 => sorted[0],
        _ => {
            let pos = (q / 100.0).clamp(0.0, 1.0) * (sorted.len() as f64 - 1.0);
            let lo = pos.floor() as usize;
            let hi = pos.ceil() as usize;
            let frac = pos - lo as f64;
            sorted[lo] + (sorted[hi] - sorted[lo]) * frac
        }
    }
}

/// `h`: the median of the sample values greater than `elapsed`, or
/// `elapsed * 1.3` when the sample holds none — the horizon a turn of this
/// shape usually reaches.
pub fn horizon(sample: &[f64], elapsed: f64) -> f64 {
    let ahead: Vec<f64> = sample.iter().copied().filter(|m| *m > elapsed).collect();
    median(&ahead).unwrap_or(elapsed * 1.3)
}

/// The predicted total minutes of the running turn: a geometric blend of
/// the horizon and the turn's implied total (`el / f`, never under
/// `el * 1.03`). `progress` is `f` from [`crate::state::step_count`]; at
/// `f = 0` the answer is `h` — the whole horizon lies ahead and `el / f`
/// is undefined.
pub fn predicted_total(sample: &[f64], elapsed: f64, progress: f64) -> f64 {
    let h = horizon(sample, elapsed);
    if progress <= 0.0 {
        return h;
    }
    let implied = (elapsed / progress).max(elapsed * 1.03);
    ((1.0 - progress) * h.ln() + progress * implied.ln()).exp()
}

/// The range of the predicted total, as minutes left: `total / k` to
/// `total * k` minus `elapsed`, `k = 1.5` while `progress < 0.6` and `1.3`
/// from `0.6` on. The low end never goes under a minute and never passes
/// the high end.
pub fn left_range(total: f64, progress: f64, elapsed: f64) -> (f64, f64) {
    let k = if progress < 0.6 { 1.5 } else { 1.3 };
    let low = (total / k - elapsed).max(1.0);
    let high = (total * k - elapsed).max(low);
    (low, high)
}

/// One end of the range, rounded: to 1 minute under 10, to 5 minutes from
/// 10 on.
pub fn round_end(minutes: f64) -> f64 {
    if minutes < 10.0 {
        minutes.round()
    } else {
        (minutes / 5.0).round() * 5.0
    }
}

/// One rounded end as text: under 60 minutes "20m", from 60 on "1h 10m" (a
/// whole hour writes "1h").
pub fn end_text(minutes: f64) -> String {
    let minutes = minutes.round() as u64;
    if minutes < 60 {
        format!("{minutes}m")
    } else if minutes.is_multiple_of(60) {
        format!("{}h", minutes / 60)
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    }
}

/// The two ends of the left range as one phrase: "20–40m", "~10m" when
/// they round equal, and "50m–1h 10m" once the high end reaches 60 minutes.
pub fn ends_phrase(low: f64, high: f64) -> String {
    let low = round_end(low);
    let high = round_end(high).max(low);
    if (low - high).abs() < f64::EPSILON {
        format!("~{}", end_text(high))
    } else if high < 60.0 {
        format!("{}–{}m", low as u64, high as u64)
    } else {
        format!("{}–{}", end_text(low), end_text(high))
    }
}

/// The no-task-list text: "usually 20–73m" from the 25th and 90th
/// percentiles of the sample, or `None` when the sample is too small. The
/// percentiles round to whole minutes; the 5-minute rounding belongs to the
/// left range's ends.
pub fn usual_text(sample: &[f64]) -> Option<String> {
    if sample.len() < MIN_SAMPLE {
        return None;
    }
    let low = percentile(sample, 25.0).round() as u64;
    let high = percentile(sample, 90.0).round() as u64;
    let high = high.max(low);
    Some(if low == high {
        format!("usually ~{high}m")
    } else {
        format!("usually {low}–{high}m")
    })
}

/// The whole estimate: the text of the TIME cell, or `None` when the rule
/// says show nothing. `has_task_list` is the STEP 1 step count's existence;
/// `prompt_chars` the running turn's prompt length, which decides the
/// no-task-list estimate.
pub fn estimate_text(
    sample: &[f64],
    elapsed: f64,
    progress: f64,
    has_task_list: bool,
    prompt_chars: usize,
) -> Option<String> {
    if sample.len() < MIN_SAMPLE {
        return None;
    }
    if !has_task_list {
        if prompt_chars < MIN_PROMPT_CHARS {
            return None;
        }
        return usual_text(sample);
    }
    let total = predicted_total(sample, elapsed, progress);
    let (low, high) = left_range(total, progress, elapsed);
    Some(format!("{} left", ends_phrase(low, high)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} vs {b}");
    }

    #[test]
    fn median_odd_and_even() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[5.0]), Some(5.0));
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), Some(2.5));
    }

    #[test]
    fn horizon_is_the_median_above_elapsed_or_1_3_of_it() {
        // The values above 15 are 20 and 30 — their median is 25.
        assert_eq!(horizon(&[10.0, 20.0, 30.0], 15.0), 25.0);
        // None above 35: the fallback is 35 * 1.3.
        assert_eq!(horizon(&[10.0, 20.0, 30.0], 35.0), 45.5);
        // Strictly greater: a value equal to `elapsed` does not count.
        assert_eq!(horizon(&[20.0], 20.0), 26.0);
    }

    #[test]
    fn predicted_total_blends_horizon_and_implied() {
        let sample = [10.0, 20.0, 30.0, 70.0, 75.0];
        // el=20, f=0.5: h = median(30, 70, 75) = 70; implied = max(40,
        // 20.6) = 40; total = sqrt(70 * 40).
        approx(
            predicted_total(&sample, 20.0, 0.5),
            (70.0f64 * 40.0).sqrt(),
        );
        // f = 0 is the whole horizon.
        approx(
            predicted_total(&[10.0, 20.0, 30.0], 10.0, 0.0),
            horizon(&[10.0, 20.0, 30.0], 10.0),
        );
        // f = 1 is the implied total: max(el, el * 1.03).
        approx(predicted_total(&[10.0, 20.0, 30.0], 60.0, 1.0), 61.8);
    }

    #[test]
    fn left_range_uses_1_5_below_0_6_and_1_3_from() {
        // total=40, f=0.5, el=20: 40/1.5 - 20 to 40*1.5 - 20.
        let (low, high) = left_range(40.0, 0.5, 20.0);
        approx(low, 40.0 / 1.5 - 20.0);
        approx(high, 60.0 - 20.0);
        // total=100, f=0.6, el=10: k turns to 1.3.
        let (low, high) = left_range(100.0, 0.6, 10.0);
        approx(low, 100.0 / 1.3 - 10.0);
        approx(high, 130.0 - 10.0);
        // The low end never goes under a minute, and never passes the high.
        let (low, high) = left_range(10.0, 0.5, 20.0);
        approx(low, 1.0);
        approx(high, 1.0);
    }

    #[test]
    fn round_end_is_1_minute_under_10_and_5_from() {
        assert_eq!(round_end(4.4), 4.0);
        assert_eq!(round_end(9.6), 10.0);
        assert_eq!(round_end(10.0), 10.0);
        assert_eq!(round_end(12.0), 10.0);
        assert_eq!(round_end(13.0), 15.0);
        assert_eq!(round_end(57.0), 55.0);
    }

    #[test]
    fn end_text_writes_hours_from_60() {
        assert_eq!(end_text(20.0), "20m");
        assert_eq!(end_text(60.0), "1h");
        assert_eq!(end_text(70.0), "1h 10m");
        assert_eq!(end_text(125.0), "2h 5m");
    }

    #[test]
    fn ends_phrase_formats_the_two_ends() {
        assert_eq!(ends_phrase(20.0, 40.0), "20–40m");
        assert_eq!(ends_phrase(10.4, 9.6), "~10m");
        assert_eq!(ends_phrase(50.0, 70.0), "50m–1h 10m");
        assert_eq!(ends_phrase(65.0, 80.0), "1h 5m–1h 20m");
        assert_eq!(ends_phrase(70.0, 70.0), "~1h 10m");
    }

    #[test]
    fn equal_ends_read_tilde() {
        // total=1, f=0.5, el=0.5: both ends land on one minute.
        let (low, high) = left_range(1.0, 0.5, 0.5);
        assert_eq!(ends_phrase(low, high), "~1m");
    }

    #[test]
    fn usual_text_from_the_percentiles() {
        // p25 = 20 (rank 1); p90 = 70 + 0.6 * (75 - 70) = 73.
        let sample = [10.0, 20.0, 30.0, 70.0, 75.0];
        assert_eq!(usual_text(&sample).as_deref(), Some("usually 20–73m"));
        // Fewer than 5 values: nothing.
        assert_eq!(usual_text(&[10.0, 20.0, 30.0]), None);
    }

    #[test]
    fn estimate_text_follows_every_rule() {
        let sample = [10.0, 20.0, 30.0, 70.0, 75.0];
        // With a task list. el=10, f=0.5: h = median(20, 30, 70, 75) = 50;
        // implied = max(20, 10.3) = 20; total = sqrt(1000) ≈ 31.62; k=1.5
        // → 11.08–37.43 left → "10–35m left".
        assert_eq!(
            estimate_text(&sample, 10.0, 0.5, true, 100).as_deref(),
            Some("10–35m left")
        );
        // f >= 0.6 takes k = 1.3. el=30, f=0.6: h = median(70, 75) = 72.5;
        // implied = max(50, 30.9) = 50; total ≈ 58.0; → 14.62–45.41 left
        // → "15–45m left".
        assert_eq!(
            estimate_text(&sample, 30.0, 0.6, true, 100).as_deref(),
            Some("15–45m left")
        );
        // Fewer than 5 values: nothing, even with a task list.
        assert_eq!(estimate_text(&[10.0, 20.0, 30.0], 10.0, 0.5, true, 100), None);
        // No task list: the prompt must carry 500 characters or more.
        assert_eq!(estimate_text(&sample, 10.0, 0.5, false, 499), None);
        assert_eq!(
            estimate_text(&sample, 10.0, 0.5, false, 500).as_deref(),
            Some("usually 20–73m")
        );
        // el = 0: the implied total is 0, the range collapses onto the
        // one-minute floor.
        assert_eq!(
            estimate_text(&sample, 0.0, 0.5, true, 100).as_deref(),
            Some("~1m left")
        );
    }
}