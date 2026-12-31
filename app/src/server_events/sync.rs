//! ChatView's sync of session state: the whole sync, the delta sync, and the two agent forms.
use super::*;

impl ChatView {

    /// Fold non-delta changes into the session's entities. The scroller and
    /// text states follow the session that is on screen: a background
    /// session's transcript updates its own state but never the visible
    /// list (piece 10 step 4b).
    pub(crate) fn sync(&mut self, session: &str, ch: Changes, cx: &mut Context<Self>) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 {
            if let Some(chat) = self.sessions.get_mut(session) {
                // Create markdown states for new assistant-text rows before
                // the list renders them.
                let start = chat.state.items.len() - ch.appended;
                for idx in start..chat.state.items.len() {
                    match chat.state.items[idx].kind {
                        ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                            // ASK task: the markdown state sees only the text
                            // before an end-of-reply ASK block; item.text
                            // itself never changes.
                            let full = &chat.state.items[idx].text;
                            let text = match ask::split_ask(full) {
                                Some((before, _, _)) => before,
                                None => full.clone(),
                            };
                            let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                            chat.text_states.insert(idx, ts);
                        }
                        // Start the card's click guard from the moment it
                        // appears (piece 10 step 3).
                        ItemKind::Approval => {
                            chat.approval_shown_at
                                .entry(idx)
                                .or_insert_with(Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            if is_active {
                self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
            }
        }
        for idx in ch.finalized {
            if let Some(chat) = self.sessions.get_mut(session) {
                if let Some(ts) = chat.text_states.get(&idx).cloned() {
                    // ASK task: the finalized text loses an end-of-reply ASK
                    // block in the markdown state only (item.text stays).
                    let full = &chat.state.items[idx].text;
                    let text = match ask::split_ask(full) {
                        Some((before, _, _)) => before,
                        None => full.clone(),
                    };
                    ts.update(cx, |s, cx| s.set_text(&text, cx));
                }
            }
        }
        for idx in ch.cleared {
            if let Some(chat) = self.sessions.get_mut(session) {
                if let Some(ts) = chat.text_states.get(&idx).cloned() {
                    ts.update(cx, |s, cx| s.set_text("", cx));
                }
            }
        }
        // Two-agent turns: an agent step changed. Sync its inner
        // markdown states from the pending inner changes, re-measure
        // the step's row, and stay at the end while it grows — only
        // when the person was already at the end.
        if !ch.agent_steps_changed.is_empty() {
            let was_following = is_active
                && self
                    .scroller
                    .read_with(cx, |s, _| s.is_following_tail());
            for step_index in &ch.agent_steps_changed {
                self.sync_agent_pending(session, *step_index, cx);
            }
            if is_active {
                for step_index in &ch.agent_steps_changed {
                    self.scroller.update(cx, |s, cx| {
                        s.remeasure_items(*step_index..*step_index + 1, cx);
                    });
                }
                if was_following {
                    self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
                }
            }
        }
        if is_active && ch.approval_shown {
            // The new card sits at the end of the list: follow it even when
            // the user had scrolled up to read older messages.
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        }
        // Piece 11: a file-changes card landed at the end of the turn;
        // follow the end so the card is on screen. No attention request:
        // the card needs no answer.
        if is_active && ch.changes_shown {
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        }
        // tools_changed / status / error: the notify below redraws them.
        self.refresh_row(session);
        // The 2026-12-26 task: an event can move the needle's target (a
        // step end sets the last finished step's rate, a turn end clears
        // it). Only the session on screen draws the needle.
        if is_active {
            self.refresh_needle(cx);
        }
        cx.notify();
    }

    /// Fold a delta's changes: append new rows, push streamed text, and
    /// re-measure the rows whose height just grew (the GPUI list does not
    /// re-measure changed heights on its own).
    pub(crate) fn sync_delta(
        &mut self,
        session: &str,
        ch: Changes,
        effect: DeltaEffect,
        cx: &mut Context<Self>,
    ) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 {
            if let Some(chat) = self.sessions.get_mut(session) {
                let start = chat.state.items.len() - ch.appended;
                for idx in start..chat.state.items.len() {
                    match chat.state.items[idx].kind {
                        ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                            let text = chat.state.items[idx].text.clone();
                            let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                            chat.text_states.insert(idx, ts);
                        }
                        ItemKind::Approval => {
                            chat.approval_shown_at
                                .entry(idx)
                                .or_insert_with(Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            if is_active {
                self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
            }
        }
        let mut remeasure: Vec<usize> = Vec::new();
        match effect {
            DeltaEffect::Text {
                index,
                text,
                created,
            } => {
                if !created {
                    // The state was created with the first delta's text
                    // already in it; later deltas push.
                    if let Some(chat) = self.sessions.get_mut(session) {
                        if let Some(ts) = chat.text_states.get(&index).cloned() {
                            let text = text.clone();
                            ts.update(cx, |s, cx| s.push_str(&text, cx));
                        }
                    }
                }
                remeasure.push(index);
            }
            DeltaEffect::Reasoning { index } => remeasure.push(index),
            DeltaEffect::Reset { indices } => {
                if let Some(chat) = self.sessions.get_mut(session) {
                    for idx in &indices {
                        if let Some(ts) = chat.text_states.get(idx).cloned() {
                            ts.update(cx, |s, cx| s.set_text("", cx));
                        }
                    }
                }
                remeasure.extend(indices);
            }
            DeltaEffect::Ignored => {}
        }
        // Only the visible transcript needs re-measuring (piece 10 step
        // 4b): a background session's rows grow in their own state.
        if is_active {
            for idx in remeasure {
                self.scroller.update(cx, |s, cx| {
                    s.remeasure_items(idx..idx + 1, cx);
                });
            }
            // The 2026-12-26 task: the delta moves the live rate — the
            // needle's target — so refresh it; the loop starts when a turn
            // starts, when the target changes or with the sweep.
            self.refresh_needle(cx);
        }
        self.refresh_row(session);
        cx.notify();
    }

    /// Sync one agent step's pending inner changes (from a
    /// `pair/event`): create inner markdown states for appended
    /// assistant-text rows, set a finished text once, empty a
    /// cleared one.
    fn sync_agent_pending(&mut self, session: &str, step_index: usize, cx: &mut Context<Self>) {
        let Some(data) = self.sessions.get_mut(session).and_then(|chat| {
            let agent_step = chat.state.agent_step_mut(step_index)?;
            let inner_ch = std::mem::take(&mut agent_step.pending_inner);
            let appended_texts: Vec<(usize, String)> = if inner_ch.appended > 0 {
                let start = agent_step.inner.items.len() - inner_ch.appended;
                (start..agent_step.inner.items.len())
                    .filter(|&idx| agent_step.inner.items[idx].kind == ItemKind::AssistantText)
                    .map(|idx| (idx, agent_step.inner.items[idx].text.clone()))
                    .collect()
            } else {
                Vec::new()
            };
            let finalized: Vec<(usize, String)> = inner_ch
                .finalized
                .iter()
                .filter_map(|&idx| {
                    agent_step
                        .inner
                        .items
                        .get(idx)
                        .map(|item| (idx, item.text.clone()))
                })
                .collect();
            Some((inner_ch, appended_texts, finalized))
        }) else {
            return;
        };
        let (inner_ch, appended_texts, finalized) = data;
        if let Some(chat) = self.sessions.get_mut(session) {
            for (inner, text) in appended_texts {
                if !chat.agent_text_states.contains_key(&(step_index, inner)) {
                    let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                    chat.agent_text_states.insert((step_index, inner), ts);
                }
            }
            for (inner, text) in finalized {
                if let Some(ts) = chat
                    .agent_text_states
                    .get(&(step_index, inner))
                    .cloned()
                {
                    ts.update(cx, |s, cx| s.set_text(&text, cx));
                }
            }
            for inner in inner_ch.cleared {
                if let Some(ts) = chat
                    .agent_text_states
                    .get(&(step_index, inner))
                    .cloned()
                {
                    ts.update(cx, |s, cx| s.set_text("", cx));
                }
            }
        }
    }

    /// Fold one agent delta: update only that step's inner text
    /// state and re-measure only that step's row. Never the full
    /// `sync` for each delta.
    pub(crate) fn sync_agent_delta(
        &mut self,
        session: &str,
        step_index: usize,
        ch: Changes,
        effect: DeltaEffect,
        cx: &mut Context<Self>,
    ) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 && is_active {
            // A plan step was appended to the main list.
            self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
        }
        match effect {
            DeltaEffect::Text {
                index,
                text,
                created,
            } => {
                if created {
                    if let Some(chat) = self.sessions.get_mut(session) {
                        let inner_text = chat
                            .state
                            .agent_step(step_index)
                            .and_then(|step| step.inner.items.get(index))
                            .map(|item| item.text.clone());
                        if let Some(inner_text) = inner_text {
                            if !chat.agent_text_states.contains_key(&(step_index, index)) {
                                let ts = cx.new(|cx| TextViewState::markdown(&inner_text, cx));
                                chat.agent_text_states.insert((step_index, index), ts);
                            }
                        }
                    }
                } else if let Some(chat) = self.sessions.get_mut(session) {
                    if let Some(ts) = chat
                        .agent_text_states
                        .get(&(step_index, index))
                        .cloned()
                    {
                        let text = text.clone();
                        ts.update(cx, |s, cx| s.push_str(&text, cx));
                    }
                }
            }
            DeltaEffect::Reset { indices } => {
                if let Some(chat) = self.sessions.get_mut(session) {
                    for inner in indices {
                        if let Some(ts) = chat
                            .agent_text_states
                            .get(&(step_index, inner))
                            .cloned()
                        {
                            ts.update(cx, |s, cx| s.set_text("", cx));
                        }
                    }
                }
            }
            DeltaEffect::Reasoning { .. } | DeltaEffect::Ignored => {}
        }
        if is_active && !ch.agent_steps_changed.is_empty() {
            let was_following = self
                .scroller
                .read_with(cx, |s, _| s.is_following_tail());
            for step in &ch.agent_steps_changed {
                self.scroller.update(cx, |s, cx| {
                    s.remeasure_items(*step..*step + 1, cx);
                });
            }
            if was_following {
                self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
            }
            self.refresh_needle(cx);
        }
        self.refresh_row(session);
        cx.notify();
    }

}
