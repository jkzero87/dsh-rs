//! The settings: the settings read and every settings_ setter over the view.
use super::*;

impl ChatView {

    /// Settings task part 3: read the data folder sizes and the engine
    /// file's time on the background executor — never on the UI thread.
    /// When the read answers the view stores it and redraws; until then
    /// the panel shows "…". Only the real app calls it: the layout tests
    /// never start an engine and keep the "…".
    pub(super) fn start_settings_read(&mut self, cx: &mut Context<Self>) {
        if self.settings_storage_pending {
            return;
        }
        self.settings_storage_pending = true;
        let engine_path = self.engine_path.clone();
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let (storage, built) = cx
                .background_executor()
                .spawn(async move {
                    let storage = match settings::real_paths() {
                        Some((data_dir, log_path)) => {
                            settings::storage_info(&data_dir, &log_path)
                        }
                        None => settings::StorageInfo::default(),
                    };
                    let built = engine_path.and_then(|path| {
                        std::fs::metadata(&path)
                            .ok()
                            .and_then(|meta| meta.modified().ok())
                    });
                    (storage, built)
                })
                .await;
            let _ = weak.update(cx, |view, cx| {
                view.settings_storage_pending = false;
                view.settings_storage = Some(storage);
                view.settings_engine_built = built;
                cx.notify();
            });
        })
        .detach();
    }

    /// The effort choice: the new-session effort and the default, and the
    /// empty session on screen when it has no messages.
    pub(super) fn settings_set_effort(&mut self, effort: &str, cx: &mut Context<Self>) {
        self.settings.effort = effort.to_string();
        self.default_effort = effort.to_string();
        if let Some(chat) = self.active_chat_mut() {
            if chat.state.items.is_empty() {
                chat.effort = effort.to_string();
            }
        }
        settings::save(&self.settings);
        cx.notify();
    }

    /// The permission choice: the new-session permission and the empty
    /// session on screen when it has no messages.
    pub(super) fn settings_set_auto_approve(&mut self, auto: bool, cx: &mut Context<Self>) {
        self.settings.auto_approve = auto;
        if let Some(chat) = self.active_chat_mut() {
            if chat.state.items.is_empty() {
                chat.auto_approve = auto;
            }
        }
        settings::save(&self.settings);
        cx.notify();
    }

    /// "Last used": new sessions start in the last folder used again.
    pub(super) fn settings_set_folder_last(&mut self, cx: &mut Context<Self>) {
        self.settings.folder = None;
        settings::save(&self.settings);
        cx.notify();
    }

    /// "Always this one": open the folder picker; the chosen folder becomes
    /// the pinned one and the empty session on screen takes it.
    pub(super) fn settings_pick_folder(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the folder for new sessions".into()),
        };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.first() else {
                return;
            };
            let folder = path.to_string_lossy().into_owned();
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                view.settings.folder = Some(folder.clone());
                if let Some(chat) = view.active_chat_mut() {
                    if chat.state.items.is_empty() {
                        chat.folder = Some(folder.clone());
                        chat.state.set_cwd(folder.clone());
                    }
                }
                settings::save(&view.settings);
                cx.notify();
            });
        })
        .detach();
    }

    /// The text size choice: the kit theme's font size, and the window
    /// refreshes so the whole window redraws at the new size.
    pub(super) fn settings_set_text_size(&mut self, size: u32, cx: &mut Context<Self>) {
        self.settings.text_size = size;
        settings::save(&self.settings);
        Theme::update(cx, |theme| theme.font_size = px(size as f32));
        cx.refresh_windows();
        cx.notify();
    }

    /// The reading width choice: written to the layout exactly as a drag
    /// ends, so the sidebar and file panel widths are kept.
    pub(super) fn settings_set_reading_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.reading_width_pref = Some(width);
        layout::save(&layout::Layout {
            reading_width: self.reading_width_pref,
            sidebar_width: self.sidebar_width_pref,
            file_panel_width: self.file_panel_width_pref,
        });
        cx.notify();
    }

    /// The wallpaper choice: how dark the image behind the window is.
    pub(super) fn settings_set_wallpaper(&mut self, wallpaper: &str, cx: &mut Context<Self>) {
        self.settings.wallpaper = wallpaper.to_string();
        settings::save(&self.settings);
        cx.notify();
    }

    /// A flag row (Settings task part 2): one Agent or Notifications switch,
    /// saved at once.
    pub(super) fn settings_set_flag(&mut self, flag: settings::Flag, value: bool, cx: &mut Context<Self>) {
        match flag {
            settings::Flag::Notebook => self.settings.notebook = value,
            settings::Flag::KeepThinking => self.settings.keep_thinking = value,
            settings::Flag::FoldEdits => self.settings.fold_edits = value,
            settings::Flag::AutoReview => self.settings.auto_review = value,
            settings::Flag::NotifyFinished => self.settings.notify_finished = value,
            settings::Flag::NotifyPermission => self.settings.notify_permission = value,
            settings::Flag::NotifyProblems => self.settings.notify_problems = value,
        }
        settings::save(&self.settings);
        cx.notify();
    }

}
