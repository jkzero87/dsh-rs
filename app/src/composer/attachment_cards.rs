//! The composer's attachment cards, file chip and pasted-image save.
use super::*;

/// Images: the local date-time stamp of a pasted image's file name,
/// `<YYYYMMDD>-<HHMMSS>` at the machine's UTC offset — the same conversion
/// the sidebar clock does, with [`civil_from_days`] and
/// [`local_utc_offset_secs`].
fn local_stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local = now + local_utc_offset_secs();
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    let hour = local.div_euclid(3_600).rem_euclid(24);
    let minute = local.div_euclid(60).rem_euclid(60);
    let second = local.rem_euclid(60);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Images: save pasted image bytes as `<local date>-<local time>-<n>.<ext>`
/// in [`crate::images::images_dir`] — `~/.local/share/dsh-rs/images` in a
/// real build (the folder 0700, the file 0600), one temporary folder per
/// test process in a test build — never overwriting a file: `create_new`
/// fails on a name already on disk and the loop moves to the next `n`.
/// Returns the file name on success.
pub(crate) fn save_pasted_image(bytes: &[u8], ext: &str) -> Result<String, String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = crate::images::images_dir().ok_or("no home folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let stamp = local_stamp();
    for n in 1u64.. {
        let name = format!("{stamp}-{n}.{ext}");
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(&name))
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        };
        file.write_all(bytes).map_err(|e| e.to_string())?;
        // The open mode above is masked by umask; set 0600 for sure.
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        return Ok(name);
    }
    Err("no free image name".to_string())
}

/// Attachments task (Juan 2026-12-25): one attachment card of the composer
/// — the look of [`attachment_thumb`] with a ✕ that removes only that one.
pub(super) fn attachment_card(
    index: usize,
    attachment: &attachments::Attachment,
    weak: WeakEntity<ChatView>,
) -> AnyElement {
    let mut card = div()
        .relative()
        .child(attachment_thumb(attachment, px(64.), px(120.)));
    card = card.child(
        div()
            .absolute()
            .top(px(-4.))
            .right(px(-4.))
            .child(
                Button::new(format!("attachment-remove-{index}"))
                    .label("✕")
                    .ghost()
                    .xsmall()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak.upgrade() {
                            view.update(cx, |view, cx| view.remove_attachment(index, cx));
                        }
                    }),
            ),
    );
    card.into_any_element()
}

/// Attachments task: the look the transcript, the queue card and the
/// composer's cards share — an image is a thumbnail of `h` px, a file a
/// chip with its name and the full path in the tooltip.
pub(super) fn attachment_thumb(attachment: &attachments::Attachment, h: Pixels, max_w: Pixels) -> AnyElement {
    match attachment {
        attachments::Attachment::Image(path) => {
            img(path.as_path()).h(h).max_w(max_w).rounded(px(6.)).into_any_element()
        }
        attachments::Attachment::File(path) => file_chip(path),
    }
}

/// Attachments task: the file chip — the name inside, the full path in the
/// tooltip. The transcript's user bubbles and the queue card share it.
pub(crate) fn file_chip(path: &std::path::Path) -> AnyElement {
    let full = path.to_string_lossy().to_string();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or(full.clone());
    div()
        .id(format!("attachment-file-{full}"))
        .tooltip(move |_: &mut Window, cx: &mut App| {
            let text = full.clone();
            cx.new(|_| PathTooltip { text }).into()
        })
        .flex()
        .flex_row()
        .items_center()
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(theme::nn_card())
        .border_1()
        .border_color(theme::nn_line())
        .max_w(px(160.))
        .child(
            div()
                .text_sm()
                .text_color(theme::nn_ink())
                .child(name),
        )
        .into_any_element()
}

/// Attachments task: the file chip's tooltip — the full path, one line.
/// Tooltips nobody can read (window task): the text carries the window's
/// normal light ink explicitly, as [`super::super::strip::StripTooltip`]
/// does — the background alone left it black on the dark card.
pub(super) struct PathTooltip {
    pub(super) text: String,
}

impl Render for PathTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(420.))
            .px_3()
            .py_2()
            .bg(theme::nn_card_solid())
            .border_1()
            .border_color(theme::nn_line())
            .rounded(px(6.))
            .text_sm()
            .font_family(theme::DOSSIS_FAMILY)
            .text_color(theme::nn_ink())
            .child(self.text.clone())
    }
}
