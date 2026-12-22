//! STEP 2 of the status strip task: an ignored replay over the real session
//! root (`~/.local/share/dsh-rs/sessions`, read only). It takes the engine's
//! `taskMinutes` sample — every completed turn of 10 minutes or more, oldest
//! first, newest 60 — and predicts each turn only from the earlier ones, at
//! every 1/40 of its duration (`el = duration * k/40`, `f = k/40`, k = 1..40).
//! It prints how often the real total lands inside the predicted range,
//! split at `f < 0.6` and `f >= 0.6`.
//!
//! The formulas mirror `app/src/eta.rs` — the app is a separate workspace
//! and the replay reads the real root, so it lives here. The constants are
//! the window's: do not tune them here.

use std::path::PathBuf;

use dsh_agent::session_store::list_sessions;

/// The window's `horizon`, mirrored from `app/src/eta.rs`.
fn horizon(sample: &[f64], el: f64) -> f64 {
    let ahead: Vec<f64> = sample.iter().copied().filter(|m| *m > el).collect();
    if ahead.is_empty() {
        return el * 1.3;
    }
    let mut sorted = ahead;
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

/// The window's `predicted_total`, mirrored from `app/src/eta.rs`.
fn predicted_total(sample: &[f64], el: f64, f: f64) -> f64 {
    let h = horizon(sample, el);
    if f <= 0.0 {
        return h;
    }
    let implied = (el / f).max(el * 1.03);
    ((1.0 - f) * h.ln() + f * implied.ln()).exp()
}

#[test]
#[ignore]
fn replay_real_completed_turns() {
    let Ok(home) = std::env::var("HOME") else {
        eprintln!("no HOME: the real sessions root is skipped");
        return;
    };
    let root = PathBuf::from(home).join(".local/share/dsh-rs/sessions");
    if !root.is_dir() {
        eprintln!("no real sessions root at {}: skipped", root.display());
        return;
    }
    let sample = list_sessions(&root, None).task_minutes;
    println!("sample: {} turns of 10 minutes or more", sample.len());
    if sample.is_empty() {
        return;
    }
    println!(
        "durations: {:?}",
        sample
            .iter()
            .map(|m| (m * 10.0).round() / 10.0)
            .collect::<Vec<f64>>()
    );

    let mut hits_low = 0usize;
    let mut tried_low = 0usize;
    let mut hits_high = 0usize;
    let mut tried_high = 0usize;
    let mut predicted = 0usize;
    let mut skipped = 0usize;

    for i in 0..sample.len() {
        let dur = sample[i];
        // Predict only from the earlier turns — what the window held when
        // this turn started.
        let earlier = &sample[..i];
        if earlier.len() < 5 {
            skipped += 1;
            continue;
        }
        predicted += 1;
        for k in 1..=40usize {
            let el = dur * (k as f64 / 40.0);
            let f = k as f64 / 40.0;
            let total = predicted_total(earlier, el, f);
            let range_k = if f < 0.6 { 1.5 } else { 1.3 };
            // The real total inside the range of the total.
            let inside = total / range_k <= dur && dur <= total * range_k;
            if f < 0.6 {
                tried_low += 1;
                hits_low += usize::from(inside);
            } else {
                tried_high += 1;
                hits_high += usize::from(inside);
            }
        }
    }

    let pct = |hits: usize, tried: usize| {
        if tried == 0 {
            "no samples".to_string()
        } else {
            format!("{:.1}% ({hits}/{tried})", 100.0 * hits as f64 / tried as f64)
        }
    };
    println!(
        "predicted {predicted} of {} turns ({skipped} skipped for fewer than 5 earlier values)",
        sample.len()
    );
    println!("f < 0.6:  real total inside the range {}", pct(hits_low, tried_low));
    println!(
        "f >= 0.6: real total inside the range {}",
        pct(hits_high, tried_high)
    );
}