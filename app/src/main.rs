//! dsh-app: a thin GPUI chat client for `dsh-rs serve` (piece 10 step 2).
//!
//! One window: a virtualized transcript (markdown with code highlighting,
//! collapsed reasoning rows, tool-call lines), a streaming input box, and a
//! Send/Stop button. The server is a subprocess speaking NDJSON JSON-RPC on
//! stdio (see `client.rs`); events are folded into items by `state.rs`.

// The kit re-exports gpui under its own name; examples alias it so the
// component docs' `use gpui::...` paths keep working.
extern crate gpui_kit as gpui;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::base::ElementExt as _;
use gpui::*;
use gpui_kit::assets::Assets;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Escape as InputEscape, InputEvent, Textarea, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, TitleBar};
use serde_json::Value;

mod client;
mod state;
#[cfg(test)]
mod layout_test;

use client::{next_batch, Client, ClientOpts, ServerMsg};
use state::{
    defer_sentence, AppMsg, ApprovalStatus, ChatState, Changes, DeltaEffect, Item, ItemKind,
    Status,
};

actions!(chat, [Stop]);

/// Context for app-level key bindings (Escape -> Stop when the input is not
/// focused; the input's own "Input" context handles Escape while focused and
/// propagates it here when there is nothing to dismiss).
const CHAT_CONTEXT: &str = "Chat";

const TICK_INTERVAL: Duration = Duration::from_secs(1);

const PROVIDER: &str = "basalt-local";
const MODEL: &str = "qwen4-35b-a3b-nvfp4";
const MAX_TOKENS: u64 = 16384;

struct ChatView {
    state: ChatState,
    /// `None` in layout tests (no server needed); the real app always has one.
    client: Option<Client>,
    /// Session cwd, shown in the footer (folder basename).
    cwd: String,
    scroller: Entity<MessageScrollerState>,
    textarea: Entity<TextareaState>,
    /// Markdown state per assistant-text item, keyed by item index
    /// (items are append-only, so indices stay stable).
    text_states: HashMap<usize, Entity<TextViewState>>,
    /// True between sending a prompt and the server's `idle` status.
    running: bool,
    initialized: bool,
    /// When the current turn started (for the footer's elapsed seconds).
    started: Option<Instant>,
    init_id: i64,
    prompt_id: Option<i64>,
    /// When each approval card was appended, keyed by item index. The
    /// "Allow once" button ignores clicks within 500 ms of this: a click
    /// landing right as the card appears is a misclick (piece 10 step 3).
    approval_shown_at: HashMap<usize, Instant>,
    /// This view's window. The event pump asks the window for attention
    /// (X11 urgency) when an approval card appears while unfocused.
    window_handle: AnyWindowHandle,
    /// Generation counter for the 1 Hz footer tick. The tick task exists
    /// only while a turn runs: it refreshes the elapsed seconds and exits
    /// when the generation moves (stop, or a newer tick superseded it), so
    /// an idle app wakes on nothing but server messages (piece 10 step 3).
    tick_generation: u64,
    /// Bounds captured during paint by the `on_prepaint` probes in `render`
    /// (input row, Send/Stop button, footer). The layout tests read this
    /// after a draw; in normal use it is written but never read.
    bounds_probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
}

impl ChatView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        client: Option<Client>,
        cwd: String,
        bounds_probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    ) -> Self {
        let init_id = client.as_ref().map_or(0, Client::init_id);
        let scroller =
            cx.new(|cx| MessageScrollerState::new(0, cx).with_alignment(ListAlignment::Bottom));
        let textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask something…  (Enter sends, Shift+Enter newline)")
                .submit_on_enter(true)
                .auto_grow(1, 8)
        });

        let mut view = Self {
            state: ChatState::new(cwd.clone()),
            client,
            cwd,
            scroller,
            textarea: textarea.clone(),
            text_states: HashMap::new(),
            running: false,
            initialized: false,
            started: None,
            init_id,
            prompt_id: None,
            approval_shown_at: HashMap::new(),
            window_handle: window.window_handle(),
            tick_generation: 0,
            bounds_probe,
        };

        // Input events: Enter sends (submit_on_enter means a plain Enter
        // emits PressEnter without inserting a newline; Shift+Enter inserts
        // one and emits with shift: true), any change re-renders the button.
        cx.subscribe_in(&textarea, window, {
            let textarea = textarea.clone();
            move |this: &mut ChatView, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { shift, .. } if !shift => {
                    let text = textarea.read(cx).value().to_string();
                    this.send(&text, window, cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        })
        .detach();

        // Event pump: the client's threads own the server pipes; this task
        // folds their channel into the state on the main thread. It awaits
        // the next message and then drains everything already queued in one
        // pass, so a burst of deltas costs one redraw per frame instead of
        // one per message, and an idle app wakes on nothing (piece 10
        // step 3). When the view is gone (window closed) the update fails
        // and the task ends. Layout tests build a view without a client, so
        // the pump only exists with one.
        if let Some(client) = &mut view.client {
            let rx = client.events();
            let window_handle = view.window_handle;
            cx.spawn(async move |this, cx: &mut AsyncApp| {
                loop {
                    // One wake-up per batch. The message `recv` returned
                    // is the batch's first element: dropping it loses
                    // every lone message, which is what froze the window
                    // on "connecting…" (initialize response included).
                    let Some(batch) = next_batch(&rx).await else {
                        return; // the channel closed: the client is gone
                    };
                    let mut approval_shown = false;
                    for msg in batch {
                        match this.update(cx, |view, cx| view.on_server_msg(msg, cx)) {
                            Ok(shown) => approval_shown |= shown,
                            Err(_) => return, // the view is gone
                        }
                    }
                    if approval_shown {
                        // A pending approval needs the user even when they
                        // scrolled up or the window is not focused: raise
                        // the window's urgency hint (X11).
                        let _ = cx.update_window(window_handle, |_, window, _| {
                            window.request_attention()
                        });
                    }
                }
            })
            .detach();
        }

        // Start with the keyboard in the input.
        view.textarea.update(cx, |s, cx| s.focus(window, cx));
        view
    }

    /// Start the 1 Hz footer tick for the running turn. The tick refreshes
    /// the footer's elapsed seconds; it exists only while a turn runs, so an
    /// idle app wakes on nothing but server messages (piece 10 step 3). A
    /// superseded tick notices its stale generation at its next wake and
    /// exits, so at most one tick is ever notifying.
    fn ensure_tick(&mut self, cx: &mut Context<Self>) {
        if !self.running {
            return;
        }
        self.tick_generation += 1;
        let generation = self.tick_generation;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                let alive = this.update(cx, |view, cx| {
                    if view.tick_generation != generation {
                        // Stopped, or superseded by a newer tick.
                        return false;
                    }
                    if view.running && view.started.is_some() {
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Retire the footer tick: nothing is running, so nothing needs
    /// refreshing every second. Any in-flight tick exits at its next wake.
    fn stop_tick(&mut self) {
        self.tick_generation += 1;
    }

    fn send(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() || self.running || !self.initialized {
            return;
        }
        self.textarea.update(cx, |s, cx| {
            s.clean(window, cx);
            s.focus(window, cx);
        });
        self.running = true;
        if self.started.is_none() {
            self.started = Some(Instant::now());
        }
        self.ensure_tick(cx);
        if let Some(client) = &self.client {
            self.prompt_id = Some(client.prompt(&text));
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.running {
            if let Some(client) = &self.client {
                client.interrupt();
            }
            // An interrupt makes the server reject a pending approval
            // (the waiter fails closed); cancel the card now so it never
            // waits on an answer that can no longer arrive. The server's
            // `aborted` turn/end confirms it (piece 10 step 3).
            let mut ch = Changes::default();
            self.state.cancel_pending_approvals(&mut ch);
            if !ch.approvals_changed.is_empty() {
                cx.notify();
            }
            // The server ends the turn with an interrupted assistant message
            // and an `idle` status; the UI follows those.
        }
    }

    fn on_stop(&mut self, _action: &Stop, _window: &mut Window, cx: &mut Context<Self>) {
        self.stop(cx);
    }

    /// Escape propagated out of the focused input (nothing to dismiss):
    /// stop the running turn.
    fn on_input_escape(
        &mut self,
        _action: &InputEscape,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop(cx);
    }

    /// Answer the approval card at `index` (piece 10 step 3). "Allow once"
    /// ignores clicks within 500 ms of the card appearing — a click landing
    /// right as the card shows up is a misclick; Deny has no guard. The
    /// state refuses a second answer for the same request, and the client
    /// guards duplicates on the wire. Afterwards the keyboard goes back to
    /// the input, so Enter and Space can never re-trigger a button.
    fn answer_approval(
        &mut self,
        index: usize,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if allow {
            let shown_at = self
                .approval_shown_at
                .get(&index)
                .copied()
                .unwrap_or_else(Instant::now);
            if shown_at.elapsed() < Duration::from_millis(500) {
                return;
            }
        }
        let Some(request_id) = self
            .state
            .items
            .get(index)
            .and_then(|item| item.approval.as_ref())
            .map(|card| card.request_id)
        else {
            return;
        };
        if !self.state.answer_approval(request_id, allow) {
            return; // already answered or cancelled: nothing goes out
        }
        if let Some(client) = &self.client {
            client.answer(request_id, allow);
        }
        // Keep the keyboard in the input: a clicked button must not hold
        // focus, or Enter/Space would fire it again.
        self.textarea.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Fold one server message into the state. Returns whether a new
    /// pending approval card appeared, so the pump can raise the window's
    /// attention hint for it.
    fn on_server_msg(&mut self, msg: ServerMsg, cx: &mut Context<Self>) -> bool {
        match msg {
            ServerMsg::Response { id, result, error } => {
                if id == self.init_id {
                    self.initialized = error.is_none();
                    let ch = match error {
                        Some(e) => self.state.apply(AppMsg::Init(Err(e))),
                        None => {
                            self.state.apply(AppMsg::Init(Ok(result.unwrap_or_default())))
                        }
                    };
                    self.sync(ch, cx);
                } else if Some(id) == self.prompt_id {
                    self.prompt_id = None;
                    match error {
                        Some(e) => {
                            self.running = false;
                            self.started = None;
                            self.stop_tick();
                            let ch = self.state.apply(AppMsg::PromptAck(Err(e)));
                            self.sync(ch, cx);
                        }
                        None => {
                            let ch = self.state.apply(AppMsg::PromptAck(Ok(
                                result.unwrap_or_default(),
                            )));
                            self.sync(ch, cx);
                        }
                    }
                }
                // Other ids (interrupt acks) need no handling.
                false
            }
            ServerMsg::Notification { method, params } => {
                match method.as_str() {
                "session.status" => {
                    let status = params
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    match status.as_str() {
                        "running" => {
                            self.running = true;
                            if self.started.is_none() {
                                self.started = Some(Instant::now());
                            }
                            self.ensure_tick(cx);
                        }
                        "idle" => {
                            self.running = false;
                            self.started = None;
                            self.stop_tick();
                        }
                        _ => {}
                    }
                    let ch = self.state.apply(AppMsg::Status(status));
                    self.sync(ch, cx);
                }
                "session.event" => {
                    if let Some(env) = params.get("event") {
                        let ch = self.state.apply(AppMsg::Event(env.clone()));
                        self.sync(ch, cx);
                    }
                }
                "session.delta" => {
                    let step = params.get("step").and_then(Value::as_u64).unwrap_or(0);
                    let kind = params
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let text = params
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let (ch, effect) = self.state.apply_delta(step, &kind, &text);
                    self.sync_delta(ch, effect, cx);
                }
                _ => {}
                }
                false
            }
            ServerMsg::Request { id, method, params } => {
                // The one server-initiated request of this step: an
                // approval. The card lands at the end of the transcript,
                // where the tool call it guards is about to appear; the
                // answer goes back on the same id (piece 10 step 3).
                if method == "approval/request" {
                    let ch = self.state.apply(AppMsg::ApprovalRequest { id, params });
                    let approval_shown = ch.approval_shown;
                    self.sync(ch, cx);
                    return approval_shown;
                }
                false
            }
            ServerMsg::Died { reason } => {
                if let Some(client) = &self.client {
                    self.state.stderr_tail = client.stderr_tail();
                }
                self.running = false;
                self.started = None;
                self.stop_tick();
                let ch = self.state.apply(AppMsg::Died { reason });
                self.sync(ch, cx);
                false
            }
        }
    }

    /// Fold non-delta changes into the entities.
    /// Send/Stop availability: the single source of truth for render and
    /// the step-3 path test. Disabled while not running unless the
    /// initialize handshake completed without error.
    fn send_enabled(&self) -> bool {
        self.running || (self.initialized && self.state.error.is_none())
    }

    fn sync(&mut self, ch: Changes, cx: &mut Context<Self>) {
        self.sync_appended(ch.appended, cx);
        for idx in ch.finalized {
            if let Some(ts) = self.text_states.get(&idx).cloned() {
                let text = self.state.items[idx].text.clone();
                ts.update(cx, |s, cx| s.set_text(&text, cx));
            }
        }
        for idx in ch.cleared {
            if let Some(ts) = self.text_states.get(&idx).cloned() {
                ts.update(cx, |s, cx| s.set_text("", cx));
            }
        }
        if ch.approval_shown {
            // The new card sits at the end of the list: follow it even when
            // the user had scrolled up to read older messages.
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        }
        // tools_changed / status / error: the notify below redraws them.
        cx.notify();
    }

    /// Fold a delta's changes: append new rows, push streamed text, and
    /// re-measure the rows whose height just grew (the GPUI list does not
    /// re-measure changed heights on its own).
    fn sync_delta(&mut self, ch: Changes, effect: DeltaEffect, cx: &mut Context<Self>) {
        self.sync_appended(ch.appended, cx);
        match effect {
            DeltaEffect::Text {
                index,
                text,
                created,
            } => {
                if !created {
                    // The state was created with the first delta's text
                    // already in it; later deltas push.
                    if let Some(ts) = self.text_states.get(&index).cloned() {
                        let text = text.clone();
                        ts.update(cx, |s, cx| s.push_str(&text, cx));
                    }
                }
                self.remeasure(index, cx);
            }
            DeltaEffect::Reasoning { index } => {
                self.remeasure(index, cx);
            }
            DeltaEffect::Reset { indices } => {
                for idx in indices {
                    if let Some(ts) = self.text_states.get(&idx).cloned() {
                        ts.update(cx, |s, cx| s.set_text("", cx));
                    }
                    self.remeasure(idx, cx);
                }
            }
            DeltaEffect::Ignored => {}
        }
        cx.notify();
    }

    fn sync_appended(&mut self, count: usize, cx: &mut Context<Self>) {
        if count == 0 {
            return;
        }
        // Create markdown states for new assistant-text rows before the
        // list renders them.
        for idx in (self.state.items.len() - count)..self.state.items.len() {
            match self.state.items[idx].kind {
                ItemKind::AssistantText if !self.text_states.contains_key(&idx) => {
                    let text = self.state.items[idx].text.clone();
                    let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                    self.text_states.insert(idx, ts);
                }
                // Start the card's click guard from the moment it appears
                // (piece 10 step 3).
                ItemKind::Approval => {
                    self.approval_shown_at
                        .entry(idx)
                        .or_insert_with(Instant::now);
                }
                _ => {}
            }
        }
        self.scroller.update(cx, |s, cx| s.append(count, cx));
    }

    fn remeasure(&self, index: usize, cx: &mut Context<Self>) {
        self.scroller.update(cx, |s, cx| {
            s.remeasure_items(index..index + 1, cx);
        });
    }

    fn toggle_reasoning(&mut self, index: usize, cx: &mut Context<Self>) {
        self.state.toggle_reasoning(index);
        cx.notify();
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = cx.theme().semantic_tokens();
        let weak = cx.entity().downgrade();
        let probe = self.bounds_probe.clone();

        let folder = folder_name(&self.cwd);

        let conversation_scroller = MessageScroller::new(
            "conversation",
            self.scroller.clone(),
            {
                let weak = weak.clone();
                move |index: usize, _window: &mut Window, cx: &mut App| {
                    // read_with ends the entity borrow before the element
                    // tree escapes; rows clone what they need (Item, the
                    // markdown entity) so nothing borrows across the call.
                    let Some(entity) = weak.upgrade() else {
                        return div().into_any_element();
                    };
                    entity.read_with(cx, |view, cx| {
                        // One place for row spacing: the wrapper carries the
                        // top margin so render_item stays about content.
                        let gap = row_gap(&view.state.items, index);
                        div()
                            .w_full()
                            .mt(gap)
                            .child(view.render_item(index, &weak, cx))
                            .into_any_element()
                    })
                }
            },
        )
        // The registry scroller hardcodes `pb_8` (32 px bottom padding) on
        // every non-last row wrapper (gpui-component message_scroller.rs),
        // which with the 4 px row margin produced the ~36 px gaps between
        // tool/reasoning rows Juan saw. This row-style refinement overrides
        // the wrapper's bottom padding per side; the renderer's 4 px top
        // margin carries the spacing. Guarded by the layout test
        // `tool_and_reasoning_rows_stay_visually_adjacent`.
        .with_row_style(StyleRefinement::default().pb(px(0.)))
        .flex_1();

        // The scroller area takes the space left by the input row and footer;
        // min_h_0 lets it shrink below its content so those two never fall
        // outside the window. When the conversation is empty, a centered hint
        // stands in for the scroller.
        let conversation = if self.state.items.is_empty() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_sm()
                        .text_color(tokens.colors.muted_foreground)
                        .child(format!("Ask something about {folder}")),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(conversation_scroller)
                .into_any_element()
        };

        // The kit title bar (Juan 2026-12-18): the folder name as the label
        // and working minimize/maximize/close on Linux. Closing removes the
        // window, which drops this ChatView and its Client; the client's Drop
        // closes the server's stdin pipe, so the server exits. The wrapper
        // carries the layout probe so the test can assert the bar's bounds.
        let title_bar = div()
            .flex_shrink_0()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("title-bar".into(), bounds);
                }
            })
            .child(
                TitleBar::new().child(
                    div()
                        .text_sm()
                        .text_color(tokens.colors.muted_foreground)
                        .child(folder.clone()),
                ),
            );

        let error_banner = self.state.error.as_ref().map(|err| {
            let mut banner_bg = tokens.colors.destructive;
            banner_bg.a = 0.12;
            let tail: Vec<String> = self
                .state
                .stderr_tail
                .iter()
                .rev()
                .take(5)
                .cloned()
                .rev()
                .collect();
            div().flex().flex_col()
                .mx_4()
                .mb_1()
                .p_3()
                .rounded(px(6.))
                .border_1()
                .border_color(tokens.colors.destructive)
                .bg(banner_bg)
                .child(
                    div()
                        .text_color(tokens.colors.destructive_foreground)
                        .child(format!("Server stopped: {err}")),
                )
                .children(tail.into_iter().map(|line| {
                    div()
                        .text_sm()
                        .text_color(tokens.colors.muted_foreground)
                        .child(line)
                }))
        });

        let send_disabled = !self.send_enabled();
        let send_button = if self.running {
            Button::new("send")
                .label("Stop")
                .danger()
        } else {
            Button::new("send")
                .label("Send")
                .primary()
        };
        let send_button = send_button.on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("send".into(), bounds);
            }
        });

        let input_row = div().flex().flex_row()
            .gap_2()
            .px_4()
            .pt_1()
            .pb_2()
            .items_end()
            .flex_shrink_0()
            .w_full()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("input-row".into(), bounds);
                }
            })
            .child(
                div()
                    .flex_1()
                    .child(Textarea::new(&self.textarea)),
            )
            .child(
                send_button
                    .disabled(send_disabled)
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            let Some(view) = weak.upgrade() else {
                                return;
                            };
                            view.update(cx, |view, cx| {
                                if view.running {
                                    view.stop(cx);
                                } else {
                                    let text = view.textarea.read(cx).value().to_string();
                                    view.send(&text, window, cx);
                                }
                            });
                        }
                    }),
            );

        let status_text = if !self.initialized && self.state.error.is_none() {
            "connecting…".to_string()
        } else if self.state.error.is_some() {
            "server stopped".to_string()
        } else if self.state.waiting_for_approval() {
            "waiting for your approval".to_string()
        } else {
            match self.state.status {
                Status::Compacting => "compacting".to_string(),
                Status::Running => "running".to_string(),
                Status::Idle => "idle".to_string(),
            }
        };
        let elapsed = if self.running {
            self.started
                .map(|t| format!(" ({}s)", t.elapsed().as_secs()))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let footer = div().flex().flex_row()
            .px_4()
            .pb_2()
            .gap_2()
            .flex_shrink_0()
            .text_sm()
            .text_color(tokens.colors.muted_foreground)
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("footer".into(), bounds);
                }
            })
            .child(folder)
            .child("·")
            .child(format!("{status_text}{elapsed}"))
            .child("·")
            .child(MODEL);

        let mut root = div()
            .key_context(CHAT_CONTEXT)
            .on_action(cx.listener(Self::on_stop))
            .on_action(cx.listener(Self::on_input_escape))
            .size_full()
            .bg(tokens.colors.background)
            .text_color(tokens.colors.foreground)
            .flex().flex_col()
            .child(title_bar)
            .child(conversation);
        if let Some(banner) = error_banner {
            root = root.child(banner);
        }
        root.child(input_row).child(footer)
    }
}

impl ChatView {
    fn render_item(
        &self,
        index: usize,
        weak: &WeakEntity<ChatView>,
        cx: &App,
    ) -> impl IntoElement {
        let Some(item) = self.state.items.get(index) else {
            return div();
        };
        let tokens = cx.theme().semantic_tokens();
        match item.kind {
            // User message: a bubble that fits its text up to 620 px and sits
            // right-aligned (Juan 2026-12-18). The outer row is a flex
            // container so `justify_end` right-aligns the shrink-to-fit bubble.
            ItemKind::User => div()
                .w_full()
                .px_4()
                .flex()
                .justify_end()
                .child(
                    div()
                        .max_w(px(620.))
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(tokens.colors.accent)
                        .child(
                            div()
                                .text_sm()
                                .text_color(tokens.colors.accent_foreground)
                                .child(item.text.clone()),
                        ),
                ),
            // Reasoning row: left-aligned with the same left edge, size and
            // muted colour as the tool rows (Juan 2026-12-18); a plain div,
            // not a centred button. Clicking toggles the collapsed preview.
            ItemKind::Reasoning => {
                let preview = first_line_preview(&item.text, 90);
                let marker = if item.open { "▾" } else { "▸" };
                let row = div()
                    .id(format!("reasoning-{index}"))
                    // Layout probe (layout_test): the row's painted bounds,
                    // so the test can measure row heights and the gaps
                    // between consecutive rows. Zero-cost in normal use.
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert(format!("row-{index}"), bounds);
                        }
                    })
                    .w_full()
                    .px_4()
                    .text_sm()
                    .text_color(tokens.colors.muted_foreground)
                    .cursor_pointer()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |v, cx| {
                                    v.toggle_reasoning(index, cx);
                                });
                            }
                        }
                    })
                    .child(format!("{marker} reasoning · {preview}"));
                if item.open {
                    div()
                        .child(row)
                        .child(
                            div()
                                .px_6()
                                .pb_2()
                                .text_sm()
                                .text_color(tokens.colors.muted_foreground)
                                .child(item.text.clone()),
                        )
                } else {
                    div().child(row)
                }
            }
            ItemKind::AssistantText => div()
                .w_full()
                .px_4()
                .child(
                    self.text_states
                        .get(&index)
                        .map(|ts| TextView::new(ts).selectable(true).stream_fade(true).into_any_element())
                        .unwrap_or_else(|| div().into_any_element()),
                ),
            ItemKind::ToolCall => {
                let Some(tool) = &item.tool else {
                    return div();
                };
                let (marker, color) = match tool.status {
                    state::ToolStatus::Running => ("⋯", tokens.colors.muted_foreground),
                    // A ran bash call is never an error in dsh, but a
                    // non-zero exit or a killed command still reads as a
                    // failure: the trailing marker in the result text (the
                    // `result_note`) turns the tick into a cross.
                    state::ToolStatus::Ok if tool.result_note.is_some() => {
                        ("✗", tokens.colors.destructive_foreground)
                    }
                    state::ToolStatus::Ok => ("✓", tokens.colors.muted_foreground),
                    state::ToolStatus::Error => ("✗", tokens.colors.destructive_foreground),
                };
                let mut line = format!("{marker} {}", tool.name);
                if !tool.args.is_empty() {
                    line.push(' ');
                    line.push_str(&tool.args);
                }
                if let Some(note) = &tool.result_note {
                    line.push_str(&format!(" — {note}"));
                }
                div()
                    .w_full()
                    .px_4()
                    .text_sm()
                    // Layout probe (layout_test): see the reasoning row.
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert(format!("row-{index}"), bounds);
                        }
                    })
                    .child(
                        div()
                            .text_color(color)
                            .child(line),
                    )
            }
            ItemKind::Notice => div()
                .w_full()
                .px_4()
                .text_sm()
                .text_color(tokens.colors.muted_foreground)
                .child(item.text.clone()),
            // Approval card (piece 10 step 3): sits where the guarded tool
            // call is about to appear, shows the full command escaped and
            // scrollable (never truncated), the folder, plain access words,
            // the model's own justification and the judge rule that
            // deferred it, plus the two buttons. Once answered or cancelled
            // it collapses to one muted line.
            ItemKind::Approval => {
                let Some(info) = item.approval.clone() else {
                    return div();
                };
                if info.status != ApprovalStatus::Pending {
                    let verdict = match info.status {
                        ApprovalStatus::Allowed => "allowed",
                        ApprovalStatus::Denied => "denied",
                        _ => "cancelled",
                    };
                    return div()
                        .w_full()
                        .px_4()
                        .text_sm()
                        .text_color(tokens.colors.muted_foreground)
                        .child(format!("Approval {verdict} · {}", info.tool));
                }
                let deny_button = Button::new(format!("approval-deny-{index}"))
                    .label("Deny")
                    .secondary()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.answer_approval(index, false, window, cx);
                                });
                            }
                        }
                    });
                let allow_button = Button::new(format!("approval-allow-{index}"))
                    .label("Allow once")
                    .primary()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.answer_approval(index, true, window, cx);
                                });
                            }
                        }
                    });
                div()
                    .w_full()
                    .px_4()
                    .py_1()
                    .child(
                        div()
                            .max_w(px(620.))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_3()
                            .py_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(tokens.colors.border)
                            .bg(tokens.colors.muted)
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("Approval needed · {}", info.tool)),
                            )
                            .child(
                                // The full command, escaped on the way in:
                                // no control character can move the cursor
                                // or hide text, and nothing is truncated —
                                // the block scrolls instead. The outer div
                                // carries the cap and the layout probe; the
                                // Scrollable keeps the caller's maximum size
                                // as its viewport and scrolls the content
                                // inside it (the kit strips the max from the
                                // content so the block can overflow).
                                div()
                                    .max_h(px(240.))
                                    .on_prepaint({
                                        let probe = self.bounds_probe.clone();
                                        move |bounds, _, _| {
                                            probe
                                                .borrow_mut()
                                                .insert("approval-target".into(), bounds);
                                        }
                                    })
                                    .child(
                                        div()
                                            .max_h(px(240.))
                                            .font_family("monospace")
                                            .text_sm()
                                            .overflow_y_scrollbar()
                                            .child(info.target.clone()),
                                    ),
                            )
                            // What will be done, from the call's arguments
                            // (piece 10 step 3): edit's old/new text,
                            // write's content. Already escaped and capped
                            // at eight lines on the way in (state.rs), so
                            // no block scrolls.
                            .children(info.details.iter().map(|detail| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(tokens.colors.muted_foreground)
                                            .child(format!("{}:", detail.label)),
                                    )
                                    .child(
                                        div()
                                            .font_family("monospace")
                                            .text_sm()
                                            .child(detail.text.clone()),
                                    )
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!("Session folder: {}", info.folder)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!("Access: {}", info.access)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .child(format!("The model says: {}", info.justification)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!(
                                        "Why you are asked: {}",
                                        defer_sentence(&info.rule).unwrap_or(&info.rule)
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .pt_1()
                                    .child(deny_button)
                                    .child(allow_button),
                            ),
                    )
            }
        }
    }
}

/// Row spacing, defined once (Juan 2026-12-18): 4 px between consecutive
/// tool/reasoning rows; 12 px around text blocks (assistant markdown) and
/// user messages. Returns the top margin for the item at `index`; the first
/// row sits flush against the top of the scroller.
fn row_gap(items: &[Item], index: usize) -> Pixels {
    let is_block = |kind: ItemKind| matches!(kind, ItemKind::AssistantText | ItemKind::User);
    if index == 0 || index >= items.len() {
        return px(0.);
    }
    if is_block(items[index - 1].kind) || is_block(items[index].kind) {
        px(12.)
    } else {
        px(4.)
    }
}

/// The session folder's basename, used as the window title and the title-bar
/// label. Falls back to "." for an empty or root-like path.
fn folder_name(cwd: &str) -> String {
    std::path::Path::new(cwd)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".into())
}

/// First non-empty line of `text`, truncated for the collapsed row.
fn first_line_preview(text: &str, max_chars: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out: String = line.trim().chars().take(max_chars).collect();
    if line.trim().chars().count() > max_chars {
        out.push('…');
    }
    out
}

struct Args {
    cwd: String,
    server: Option<String>,
    effort: String,
}

fn parse_args() -> Args {
    let mut cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into());
    let mut server = None;
    let mut effort = "low".to_string();
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--cwd" => {
                if let Some(v) = argv.next() {
                    cwd = resolve_cwd(&v);
                }
            }
            "--server" => {
                if let Some(v) = argv.next() {
                    server = Some(v);
                }
            }
            "--effort" => {
                if let Some(v) = argv.next() {
                    effort = v;
                }
            }
            other => eprintln!("dsh-app: ignoring unknown argument {other}"),
        }
    }
    Args {
        cwd,
        server,
        effort,
    }
}

/// Absolute-ize a --cwd argument against the current directory.
fn resolve_cwd(value: &str) -> String {
    let path = std::path::Path::new(value);
    if path.is_absolute() {
        value.to_string()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .into_owned()
    }
}

/// Where to find the server binary: explicit path, else walk up from the
/// executable's directory for target/release/dsh-rs, then target/debug/dsh-rs
/// (the app lives in app/, the server in the repo root's target/), else PATH.
fn resolve_server(explicit: Option<String>) -> String {
    if let Some(p) = explicit {
        return p;
    }
    let mut dir: std::path::PathBuf = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    loop {
        for sub in ["release", "debug"] {
            let candidate = dir.join("target").join(sub).join("dsh-rs");
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
        if !dir.pop() {
            break;
        }
    }
    "dsh-rs".to_string()
}

fn main() {
    let args = parse_args();
    let server_path = resolve_server(args.server);
    let opts = ClientOpts {
        cwd: args.cwd.clone(),
        provider: PROVIDER.to_string(),
        model: MODEL.to_string(),
        reasoning_effort: args.effort.clone(),
        max_tokens: MAX_TOKENS,
    };
    let client = match Client::spawn(&server_path, &opts) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("dsh-app: cannot start {server_path}: {e}");
            std::process::exit(1);
        }
    };

    let folder = folder_name(&args.cwd);
    gpui_kit::application()
        .with_assets(Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            cx.bind_keys([KeyBinding::new("escape", Stop, Some(CHAT_CONTEXT))]);
            // The kit TitleBar draws min/max/close itself; client-side
            // decorations are what make those controls appear on Linux
            // (Juan 2026-12-18). The window title is the folder name.
            let mut options = TitleBar::window_options();
            options.window_bounds =
                Some(WindowBounds::centered(None, size(px(960.), px(700.)), cx));
            options.window_decorations = Some(WindowDecorations::Client);
            options.titlebar = Some(TitlebarOptions {
                title: Some(folder.into()),
                ..TitleBar::title_bar_options()
            });
            gpui_kit::open_window(
                options,
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        ChatView::new(
                            window,
                            cx,
                            Some(client),
                            args.cwd.clone(),
                            Rc::new(RefCell::new(HashMap::new())),
                        )
                    })
                },
            )
            .detach_and_log_err(cx);
        });
}
