//! The 2026-12-26 task: the lamp in the SPEED cell — a small light that
//! tells Juan whether the work is alive, from real answers of the engine.
//!
//! While the active session runs, the view asks `session/pulse` every
//! 2 s, one request at a time; the engine answers at once from its reader
//! thread, also while a turn runs. [`lamp_state`] is the pure function
//! that turns the last answer, its age, the model server's state
//! (`title_status`) and the approval wait into one of the four lamp
//! states; [`lamp_tooltip`] is the sentence the lamp's tooltip carries,
//! and the same sentence goes to the desktop when the state becomes Dead.
//!
//! No new animation loop lives here: the beat is two redraws of the
//! window per answer — one when the answer arrives (the glow stronger)
//! and one 600 ms later (the glow back).

use std::time::Duration;

use super::strip::StripTooltip;
use super::title_status::ModelState;
use super::*;

/// One `session/pulse` answer, parsed from the response frame. The engine
/// answers every field from its shared pulse struct — never from an
/// animation of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PulseAnswer {
    /// Whether the session has a turn running.
    pub running: bool,
    /// The phase: "model", "tool", "approval", "compacting" or "idle".
    pub phase: String,
    /// How long the phase has run, in milliseconds.
    pub phase_ms: u64,
    /// For a tool, the call's name and description ("name: description"),
    /// cut to 80 characters by the engine; empty outside the tool phase.
    pub detail: String,
    /// In the model phase, the time since the last piece of the stream —
    /// or since the call began with no piece yet; 0 in every other phase.
    pub quiet_ms: u64,
    /// False when the thread that runs the turns has ended.
    pub worker_alive: bool,
}

impl PulseAnswer {
    /// Parses the response frame's `result`. A frame that lacks the fields
    /// is no answer at all: `None` leaves the last answer in place.
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let running = value.get("running")?.as_bool()?;
        let phase = value.get("phase")?.as_str()?.to_string();
        let phase_ms = value.get("phaseMs")?.as_u64()?;
        let detail = value.get("detail").and_then(Value::as_str).unwrap_or("").to_string();
        let quiet_ms = value.get("quietMs").and_then(Value::as_u64).unwrap_or(0);
        let worker_alive = value.get("workerAlive").and_then(Value::as_bool).unwrap_or(true);
        Some(PulseAnswer {
            running,
            phase,
            phase_ms,
            detail,
            quiet_ms,
            worker_alive,
        })
    }
}

/// The lamp's five states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LampState {
    /// No turn runs.
    Idle,
    /// An approval waits for Juan.
    Waiting,
    /// The work is alive: the rest.
    Alive,
    /// One of the reasons below.
    Dead(DeadReason),
    /// The 2026-12-26 task: no turn runs and the last turn of the session
    /// on screen ended with an error. Red, steady, with the "!", as Dead.
    /// It belongs to the session on screen — changing session shows that
    /// session's own state — and it ends when the next turn starts. The
    /// failed turn already has its notification: no second one goes out.
    Failed,
}

/// Why the lamp is Dead — one case per reason of the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeadReason {
    /// No answer for [`PULSE_STALE`].
    NoAnswer,
    /// The thread that runs the turns has ended.
    WorkerDead,
    /// The engine process died.
    EngineDied,
    /// In the model phase the model server is Off.
    ModelOff,
    /// In the model phase the model server is NotAnswering.
    ModelNotAnswering,
    /// In the model phase `quietMs` is over [`MODEL_SILENT_MS`].
    ModelSilent,
}

/// The 2026-12-26 task: the label's one short word — the cell says what
/// failed without the mouse. "ENGINE" for the engine's three dead reasons,
/// "MODEL" for the model server's three, "ERROR" for Failed; none for the
/// rest. A pure function of the state.
pub(crate) fn lamp_label(state: &LampState) -> Option<&'static str> {
    match state {
        LampState::Dead(
            DeadReason::NoAnswer | DeadReason::WorkerDead | DeadReason::EngineDied,
        ) => Some("ENGINE"),
        LampState::Dead(
            DeadReason::ModelOff | DeadReason::ModelNotAnswering | DeadReason::ModelSilent,
        ) => Some("MODEL"),
        LampState::Failed => Some("ERROR"),
        LampState::Idle | LampState::Waiting | LampState::Alive => None,
    }
}

/// Dead after no answer for this long (the task: 6 s).
pub(crate) const PULSE_STALE: Duration = Duration::from_secs(6);
/// The model phase's silence cap, in milliseconds (the task: 120000).
pub(crate) const MODEL_SILENT_MS: u64 = 120_000;
/// The ask interval (the task: every 2 s).
pub(crate) const PULSE_INTERVAL: Duration = Duration::from_secs(2);
/// The glow's beat window (the task: 600 ms after every answer).
pub(crate) const PULSE_GLOW: Duration = Duration::from_millis(600);

/// The pure function of the lamp: the last answer, its age, the model
/// server's state and the approval wait become one of the four states.
///
/// The order settles the clashes: the engine's death beats every answer
/// (there is no answer left to trust); a session that does not run is
/// Idle whatever the last answer said; then the transport — no answer for
/// [`PULSE_STALE`], or the worker thread gone — beats the phase's own
/// reasons, because a lamp that cannot be verified says Dead; then the
/// approval wait; then the model phase's three reasons. `age` is `None`
/// when the view never asked (a turn that just started): the lamp stays
/// Alive until the first silence proves otherwise.
pub(crate) fn lamp_state(
    answer: Option<&PulseAnswer>,
    age: Option<Duration>,
    running: bool,
    model: Option<&ModelState>,
    approval_waits: bool,
    engine_died: bool,
) -> LampState {
    if engine_died {
        return LampState::Dead(DeadReason::EngineDied);
    }
    if !running {
        return LampState::Idle;
    }
    if let Some(age) = age {
        if age > PULSE_STALE {
            return LampState::Dead(DeadReason::NoAnswer);
        }
    }
    if let Some(answer) = answer {
        if !answer.worker_alive {
            return LampState::Dead(DeadReason::WorkerDead);
        }
        if approval_waits {
            return LampState::Waiting;
        }
        if answer.phase == "model" {
            match model {
                Some(ModelState::Off) => return LampState::Dead(DeadReason::ModelOff),
                Some(ModelState::NotAnswering) => {
                    return LampState::Dead(DeadReason::ModelNotAnswering)
                }
                _ => {}
            }
            if answer.quiet_ms > MODEL_SILENT_MS {
                return LampState::Dead(DeadReason::ModelSilent);
            }
        }
    }
    LampState::Alive
}

/// The time in the current phase, the way the dock writes it: "8s" under
/// a minute, "3m" from one minute on — the task's two examples.
pub(crate) fn phase_text(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m", secs / 60)
    }
}

/// The lamp's tooltip sentence, in English like the rest of the dock:
/// "Writing", "Reading the prompt, 4 s" (model phase with no piece yet),
/// "Running bash, 20 s: <description>", "Waiting for your approval",
/// "Compacting", the Dead reasons' sentences, Failed's error sentence, or
/// "No task running".
///
/// The 2026-12-26 task: `failed_error` is the first line of the error that
/// ended the last turn — the transcript's own "error: <message>" line, read
/// by the caller — and feeds [`failed_sentence`]; it is read for Failed
/// alone and `None` for every other state.
pub(crate) fn lamp_tooltip(
    state: &LampState,
    answer: Option<&PulseAnswer>,
    age: Option<Duration>,
    failed_error: Option<&str>,
) -> String {
    match state {
        LampState::Idle => "No task running".to_string(),
        LampState::Waiting => "Waiting for your approval".to_string(),
        LampState::Dead(reason) => dead_sentence(*reason, answer, age),
        LampState::Failed => failed_sentence(failed_error),
        LampState::Alive => match answer {
            Some(answer) => match answer.phase.as_str() {
                "tool" => {
                    // The detail is "name: description" — the name joins
                    // "Running", the description goes after the time, as
                    // the task's sentence reads.
                    let secs = answer.phase_ms / 1000;
                    match answer.detail.split_once(": ") {
                        Some((name, description)) if !description.is_empty() => {
                            format!("Running {name}, {secs} s: {description}")
                        }
                        _ if !answer.detail.is_empty() => {
                            format!("Running {}, {secs} s", answer.detail)
                        }
                        _ => format!("Running, {secs} s"),
                    }
                }
                "model" => {
                    // No piece yet: `quietMs` counts from the call's
                    // start, so it equals `phaseMs`.
                    if answer.quiet_ms >= answer.phase_ms {
                        format!("Reading the prompt, {} s", answer.phase_ms / 1000)
                    } else {
                        "Writing".to_string()
                    }
                }
                "compacting" => "Compacting".to_string(),
                "approval" => "Waiting for your approval".to_string(),
                _ => "Writing".to_string(),
            },
            None => "No task running".to_string(),
        },
    }
}

/// The sentence of a Dead lamp — the desktop notification carries the
/// same one.
fn dead_sentence(
    reason: DeadReason,
    answer: Option<&PulseAnswer>,
    age: Option<Duration>,
) -> String {
    match reason {
        DeadReason::NoAnswer => {
            let secs = age.map_or(0, |age| age.as_secs());
            format!("No answer from the engine for {secs} s")
        }
        DeadReason::WorkerDead => "The engine's worker thread has ended".to_string(),
        DeadReason::EngineDied => "The engine died".to_string(),
        DeadReason::ModelOff | DeadReason::ModelNotAnswering => {
            "The model server is not answering".to_string()
        }
        DeadReason::ModelSilent => {
            let secs = answer.map_or(0, |answer| answer.quiet_ms / 1000);
            format!("The model has been silent for {secs} s")
        }
    }
}

/// The 2026-12-26 task: Failed's sentence — the task's words plus the
/// first line of the error that ended the last turn. The error's text
/// comes from the transcript's own line: turn/end pushed "error: <message>"
/// as a muted notice (state.rs), and the caller reads that line, takes its
/// first line and passes it in. Without a line the sentence stands alone.
fn failed_sentence(error_first_line: Option<&str>) -> String {
    match error_first_line {
        Some(line) if !line.is_empty() => {
            format!("The task ended with an error: {line}")
        }
        _ => "The task ended with an error".to_string(),
    }
}

/// The lamp's glow, a pure function of the state and the beat: Idle the
/// dark disc, no glow at all; Alive [`composer::GLOW_BASE`], or
/// [`composer::GLOW_BEAT`] while the beat runs; Waiting, Dead and Failed
/// [`composer::GLOW_BASE`], steady. (The 2026-12-26 repair: the first
/// version kept the flag inverted, so Alive, Waiting and Dead drew with
/// glow 0 and only Idle glowed.)
pub(crate) fn lamp_glow(state: &LampState, beating: bool) -> f32 {
    match state {
        LampState::Idle => 0.0,
        LampState::Alive => {
            if beating {
                composer::GLOW_BEAT
            } else {
                composer::GLOW_BASE
            }
        }
        LampState::Waiting | LampState::Dead(_) | LampState::Failed => composer::GLOW_BASE,
    }
}

/// The lamp itself: the model control's lit LED (the same body, the same
/// glow — [`composer::led`] — with the colour as an argument), 15 px.
/// Alive wears the app's fuchsia and beats with [`lamp_glow`] (the beat
/// window doubles the glow's alphas for 600 ms after every answer);
/// Waiting the sidebar's amber, steady; Dead and Failed the gauge's needle
/// red, steady, with a white "!" inside so it is not only a colour; Idle
/// the same disc, dark, no glow and no bright centre — the light off. The
/// tooltip is the sentence of [`lamp_tooltip`], when the caller has one.
pub(crate) fn lamp_element(state: &LampState, beating: bool, tooltip: Option<String>) -> AnyElement {
    let colour = match state {
        LampState::Idle => Hsla::from(rgb(0x2A3439)),
        LampState::Alive => theme::nn_magenta(),
        LampState::Waiting => theme::nn_amber(),
        // The 2026-12-26 repair: the gauge's needle red — `nn_diff_del_fg`
        // is a salmon too close to the fuchsia to tell apart at 15 px.
        // The 2026-12-26 task: Failed wears the same red, steady.
        LampState::Dead(_) | LampState::Failed => theme::gauge_needle(),
    };
    let body: AnyElement = if matches!(state, LampState::Idle) {
        // The dark disc: [`composer::led`]'s body at the dock's dark —
        // the two inset rims — with no glow shadows and no bright centre:
        // Idle is the light off.
        let dark = Hsla {
            h: colour.h,
            s: colour.s,
            l: 0.10,
            a: 1.0,
        };
        div()
            .w(px(15.))
            .h(px(15.))
            .rounded_full()
            .flex_shrink_0()
            .bg(Hsla {
                h: colour.h,
                s: colour.s,
                l: 0.50,
                a: colour.a,
            })
            .shadow(vec![
                BoxShadow::new(px(0.), px(0.), dark)
                    .blur_radius(px(2.5))
                    .spread_radius(px(2.))
                    .inset(),
                BoxShadow::new(px(0.), px(-2.), dark)
                    .blur_radius(px(2.))
                    .inset(),
            ])
            .into_any_element()
    } else {
        composer::led(colour, lamp_glow(state, beating), false).into_any_element()
    };
    let mut lamp = div().w(px(15.)).h(px(15.)).flex_shrink_0().child(body);
    if matches!(state, LampState::Dead(_) | LampState::Failed) {
        // The white "!" inside, so Dead and Failed are not only a colour.
        lamp = lamp.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(10.))
                        .line_height(px(15.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(Hsla::from(rgb(0xFFFFFF)))
                        .child("!"),
                ),
        );
    }
    // The tooltip lives on the Stateful (the dock's cells do the same):
    // the lamp appears once per frame — wide dock or narrow dock — so the
    // one id never collides.
    if let Some(text) = tooltip {
        lamp.id("strip-speed-lamp")
            .tooltip(move |_: &mut Window, cx: &mut App| {
                let text = text.clone();
                cx.new(|_| StripTooltip { text }).into()
            })
            .into_any_element()
    } else {
        lamp.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports, no glob: pulse.rs's `use super::*;` pulls gpui,
    // whose `test` macro would shadow the built-in `#[test]` (the note at
    // the top of layout_test.rs and in gauge.rs's test module).
    use super::title_status::ModelState;
    use super::{
        lamp_glow, lamp_label, lamp_state, composer, DeadReason, LampState, PulseAnswer, PULSE_STALE,
    };
    use std::time::Duration;

    fn answer(phase: &str, phase_ms: u64, detail: &str, quiet_ms: u64) -> PulseAnswer {
        PulseAnswer {
            running: true,
            phase: phase.to_string(),
            phase_ms,
            detail: detail.to_string(),
            quiet_ms,
            worker_alive: true,
        }
    }

    /// The 2026-12-26 task: [`lamp_label`] is the pure function of the
    /// state — "ENGINE" for NoAnswer, WorkerDead and EngineDied, "MODEL"
    /// for ModelOff, ModelNotAnswering and ModelSilent, "ERROR" for
    /// Failed, none for the rest.
    #[test]
    fn lamp_label_maps_every_state_and_reason() {
        assert_eq!(lamp_label(&LampState::Idle), None);
        assert_eq!(lamp_label(&LampState::Waiting), None);
        assert_eq!(lamp_label(&LampState::Alive), None);
        assert_eq!(lamp_label(&LampState::Failed), Some("ERROR"));
        assert_eq!(
            lamp_label(&LampState::Dead(DeadReason::NoAnswer)),
            Some("ENGINE")
        );
        assert_eq!(
            lamp_label(&LampState::Dead(DeadReason::WorkerDead)),
            Some("ENGINE")
        );
        assert_eq!(
            lamp_label(&LampState::Dead(DeadReason::EngineDied)),
            Some("ENGINE")
        );
        assert_eq!(
            lamp_label(&LampState::Dead(DeadReason::ModelOff)),
            Some("MODEL")
        );
        assert_eq!(
            lamp_label(&LampState::Dead(DeadReason::ModelNotAnswering)),
            Some("MODEL")
        );
        assert_eq!(
            lamp_label(&LampState::Dead(DeadReason::ModelSilent)),
            Some("MODEL")
        );
    }

    /// The 2026-12-26 repair: [`lamp_glow`] is the pure function of the
    /// state and the beat — Idle no glow at all, Alive the base or the
    /// beat, Waiting and Dead the base, steady.
    #[test]
    fn lamp_glow_maps_the_four_states() {
        assert_eq!(lamp_glow(&LampState::Idle, true), 0.0);
        assert_eq!(lamp_glow(&LampState::Idle, false), 0.0);
        assert_eq!(lamp_glow(&LampState::Alive, false), composer::GLOW_BASE);
        assert_eq!(lamp_glow(&LampState::Alive, true), composer::GLOW_BEAT);
        assert_eq!(lamp_glow(&LampState::Waiting, false), composer::GLOW_BASE);
        assert_eq!(lamp_glow(&LampState::Waiting, true), composer::GLOW_BASE);
        assert_eq!(
            lamp_glow(&LampState::Dead(DeadReason::NoAnswer), false),
            composer::GLOW_BASE
        );
        assert_eq!(
            lamp_glow(&LampState::Dead(DeadReason::WorkerDead), true),
            composer::GLOW_BASE
        );
    }

    #[test]
    fn idle_when_no_turn_runs() {
        let a = answer("tool", 8000, "bash: sleep", 0);
        assert_eq!(lamp_state(Some(&a), Some(Duration::from_secs(1)), false, None, false, false), LampState::Idle);
        // No answer at all and no turn: also Idle.
        assert_eq!(lamp_state(None, None, false, None, false, false), LampState::Idle);
    }

    #[test]
    fn waiting_when_an_approval_waits() {
        let a = answer("approval", 3000, "", 0);
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, None, true, false),
            LampState::Waiting
        );
    }

    #[test]
    fn alive_is_the_rest() {
        let a = answer("model", 4000, "", 1500);
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, None, false, false),
            LampState::Alive
        );
        // No answer yet and a turn running: Alive until the first silence.
        assert_eq!(lamp_state(None, None, true, None, false, false), LampState::Alive);
    }

    #[test]
    fn dead_when_no_answer_for_six_seconds() {
        let a = answer("model", 4000, "", 1500);
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(7)), true, None, false, false),
            LampState::Dead(DeadReason::NoAnswer)
        );
        // Exactly 6 s is still alive; the task says "over".
        assert_eq!(
            lamp_state(Some(&a), Some(PULSE_STALE), true, None, false, false),
            LampState::Alive
        );
    }

    #[test]
    fn dead_when_the_worker_thread_ended() {
        let mut a = answer("model", 4000, "", 1500);
        a.worker_alive = false;
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, None, false, false),
            LampState::Dead(DeadReason::WorkerDead)
        );
    }

    #[test]
    fn dead_when_the_engine_died() {
        let a = answer("model", 4000, "", 1500);
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, None, false, true),
            LampState::Dead(DeadReason::EngineDied)
        );
    }

    #[test]
    fn dead_when_the_model_server_is_off_or_not_answering() {
        let a = answer("model", 4000, "", 1500);
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, Some(&ModelState::Off), false, false),
            LampState::Dead(DeadReason::ModelOff)
        );
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, Some(&ModelState::NotAnswering), false, false),
            LampState::Dead(DeadReason::ModelNotAnswering)
        );
        // Up (or unknown) keeps the lamp Alive.
        let up = ModelState::Up {
            model: "m".to_string(),
            engine: "e".to_string(),
            model_file: None,
            cards: None,
            context: None,
        };
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, Some(&up), false, false),
            LampState::Alive
        );
    }

    #[test]
    fn dead_when_the_model_has_been_silent() {
        let a = answer("model", 130_000, "", 130_000);
        assert_eq!(
            lamp_state(Some(&a), Some(Duration::from_secs(1)), true, None, false, false),
            LampState::Dead(DeadReason::ModelSilent)
        );
        // Exactly 120000 is still alive; the task says "over".
        let b = answer("model", 120_000, "", 120_000);
        assert_eq!(
            lamp_state(Some(&b), Some(Duration::from_secs(1)), true, None, false, false),
            LampState::Alive
        );
        // The quiet cap is the model phase's: a tool call is never silent.
        let c = answer("tool", 200_000, "bash: sleep", 0);
        assert_eq!(
            lamp_state(Some(&c), Some(Duration::from_secs(1)), true, None, false, false),
            LampState::Alive
        );
    }

}