//! Draft attachments: picking, dropping and pasting files, their upload to
//! the hub, and the chips above the composer. The New session form's are kept
//! under [`NEW_SESSION`] in place of a session's id.
use super::*;
use wks_native::kernel::attachment::AttachmentKind;
use wks_native::requests::SessionsRequest;
use wks_native::sessions::attachments::{AttachmentSource, MAX_ATTACHMENTS, provider_note};
use wks_native::sessions::kept_drafts::{KeptFile, NEW_SESSION};

const ONE_MACHINE: &str =
    "Files stay on this hub's machine: a session on another one can't read them.";
/// Most refusals shown at once.
const MAX_REFUSALS: usize = 3;

/// A draft attachment: name, hub path, and its thumbnail (`None` loading,
/// `Some(None)` unavailable or not an image).
pub(in crate::ui) type DraftFile = (String, String, Option<Option<Arc<gpui::Image>>>);

/// Files attached to a draft: name and hub path.
pub(in crate::ui) type DraftAttachments = Vec<(String, String)>;

impl Workspace {
    /// Finished uploads join their session's draft; an acknowledged send
    /// retires the draft and attachments it carried, and a refused one
    /// leaves them for another try.
    pub(in crate::ui) fn sync_attachments(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &next.sessions.upload;
        if state.request.is_some() && !state.loading && state.number > self.extras.upload_receipt {
            self.extras.upload_receipt = state.number;
            // Whose draft it is for may have changed since it was sent.
            let owner = if std::mem::take(&mut self.extras.upload_out) {
                self.extras.uploads.pop_front().map(|(owner, _)| owner)
            } else if let Some(SessionsRequest::Upload { session, .. }) = &state.request {
                Some(session.clone())
            } else {
                None
            };
            let owner = owner.filter(|owner| !owner.is_empty());
            if let (Some(session), Some(error)) = (&owner, &state.error) {
                self.refuse_file(session, error.clone());
                self.unsent_changed(session, None, window, cx);
            } else if let Some(session) = &owner
                && let Some(file) = state.value.as_deref()
                && let Some(name) = &file.name
            {
                let file = KeptFile {
                    name: name.clone(),
                    path: file.path.clone(),
                    size: file.size,
                };
                self.hold_files(session, &[file]);
                self.unsent_changed(session, None, window, cx);
                self.keep_drafts_soon(cx);
            }
        }
        if !self.extras.uploads.is_empty() {
            // After this update: the request changes the view being taken in.
            let this = cx.entity();
            cx.defer(move |cx| this.update(cx, |this, cx| this.next_upload(cx)));
        }
        let fresh = self.receipts.fresh.clone();
        for receipt in &fresh {
            let session = receipt.session.as_str();
            let Some(message) = receipt.action.draft_text() else {
                // Another control's receipt: the draft's own action was never
                // admitted (the controller was held), so nothing is in flight
                // to retire it, unless a send to the session still waits, the
                // controller holds another action again, or the draft's own
                // receipt settled in this same read.
                let in_flight = next.sessions.sending_to(&receipt.session)
                    || next.shell.busy
                    || fresh.iter().any(|other| {
                        other.session == receipt.session && other.action.draft_text().is_some()
                    });
                if !in_flight && self.take_sent(session).is_some() {
                    self.unsent_changed(session, None, window, cx);
                }
                continue;
            };
            // Only the draft's own answer settles it: a question card's
            // reply is a send too, and says nothing about the composer.
            let sent = self.unsent().sent_drafts.get(session).cloned();
            if !self.extras.sent_here.contains(session)
                || sent.is_none_or(|sent| sent.message != message)
            {
                continue;
            }
            if receipt.error.is_none() {
                if let Some(sent) = self.take_sent(session) {
                    self.let_sent_draft_go(session, &sent, window, cx);
                    self.hub_delivered(receipt, sent, cx);
                }
            } else if !self.resume_after_refusal(next, receipt, window, cx) {
                // Refused: it stays in the composer, with its attachments,
                // quotes and references.
                self.take_sent(session);
                self.unsent_changed(session, None, window, cx);
            }
        }
    }

    /// Upload `source` for `session`'s draft, after those already waiting:
    /// the hub is sent one at a time.
    pub(in crate::ui) fn upload(
        &mut self,
        session: String,
        source: AttachmentSource,
        cx: &mut Context<Self>,
    ) {
        self.extras.uploads.push_back((session, source));
        self.next_upload(cx);
    }

    fn next_upload(&mut self, cx: &mut Context<Self>) {
        if self.extras.upload_out || self.view.sessions.upload.is_loading() {
            return;
        }
        while let Some((session, source)) = self.extras.uploads.front().cloned() {
            let request = SessionsRequest::Upload {
                session: session.clone(),
                source,
            };
            match self.controller.command(Command::Request(request.into())) {
                Ok(()) => {
                    self.extras.upload_out = true;
                    break;
                }
                // No answer will come for it.
                Err(error) => {
                    self.extras.uploads.pop_front();
                    self.refuse_file(&session, error.to_string());
                }
            }
        }
        cx.notify();
    }

    /// Files on their way for `from`'s draft go to `to`'s, or to none.
    pub(in crate::ui) fn move_uploads(&mut self, from: &str, to: Option<&str>) {
        let out = usize::from(self.extras.upload_out);
        for (owner, _) in &mut self.extras.uploads {
            if owner == from {
                *owner = to.unwrap_or_default().to_owned();
            }
        }
        // The one already sent stays until it is answered.
        let mut at = 0;
        self.extras.uploads.retain(|(owner, _)| {
            at += 1;
            at <= out || !owner.is_empty()
        });
    }

    /// Attach files the hub already has to `session`'s draft.
    pub(in crate::ui) fn hold_files(&mut self, session: &str, files: &[KeptFile]) {
        let mut unsent = self.unsent_mut();
        for file in files {
            let KeptFile { name, path, size } = file;
            if let Some(size) = size {
                unsent.attachment_sizes.insert(path.clone(), *size);
            }
            unsent.attachment_names.insert(path.clone(), name.clone());
            let held = unsent.attachments.entry(session.to_owned());
            let held = held.or_default();
            if !held.iter().any(|(_, kept)| kept == path) {
                held.push((name.clone(), path.clone()));
            }
        }
    }

    /// The files attached to `session`'s draft, to keep on disk.
    pub(in crate::ui) fn held_files(&self, session: &str) -> Vec<KeptFile> {
        let unsent = self.unsent();
        let held = unsent.attachments.get(session).into_iter().flatten();
        held.map(|(name, path)| KeptFile {
            name: name.clone(),
            path: path.clone(),
            size: unsent.attachment_sizes.get(path).copied(),
        })
        .collect()
    }

    /// Say beside `session`'s attachments why a file is not one of them.
    fn refuse_file(&mut self, session: &str, why: String) {
        let mut unsent = self.unsent_mut();
        let refused = unsent.attach_refusals.entry(session.to_owned());
        refused.or_default().push(why);
    }

    /// Whose draft the composer on screen is.
    pub(in crate::ui) fn attach_key(&self) -> Option<String> {
        if self.new_session {
            return Some(NEW_SESSION.into());
        }
        let selected = self.view.sessions.selected.as_ref()?;
        Some(selected.to_string())
    }

    /// Why the composer on screen takes no files now; "" when that shows.
    fn no_files_now(&self) -> Option<&'static str> {
        use wks_native::topology::hosts::HostChoice;
        if !self.view.shell.connected {
            return Some("Files can be attached once the hub is connected.");
        }
        if self.new_session {
            let host = self.queued_launch();
            let elsewhere = matches!(host, Some(HostChoice::Peer(_) | HostChoice::Best));
            return match self.launch_busy() {
                true => Some(""),
                false => elsewhere.then_some(ONE_MACHINE),
            };
        }
        if self.selected_remote() {
            return Some(ONE_MACHINE);
        }
        let session = self.selected_session();
        let closed = session.is_none_or(|s| s.read_only_here())
            || self.view.launching_selected()
            || self.view.sessions.child.is_some();
        closed.then_some("")
    }

    /// Whether the composer on screen takes files now.
    pub(in crate::ui) fn can_attach(&self) -> bool {
        self.no_files_now().is_none()
    }

    /// Attach `sources` to the draft on screen: chosen, dropped or pasted.
    pub(in crate::ui) fn attach(&mut self, sources: Vec<AttachmentSource>, cx: &mut Context<Self>) {
        let Some(session) = self.attach_key().filter(|_| !sources.is_empty()) else {
            return;
        };
        cx.notify();
        let waiting = self.extras.uploads.iter();
        let waiting = waiting.filter(|(other, _)| *other == session).count();
        if waiting == 0 {
            self.unsent_mut().attach_refusals.remove(&session);
        }
        if let Some(why) = self.no_files_now() {
            if !why.is_empty() {
                self.refuse_file(&session, why.into());
            }
            return;
        }
        let held = self.unsent().attachments.get(&session).map_or(0, Vec::len);
        let room = MAX_ATTACHMENTS.saturating_sub(held + waiting);
        let over = sources.len().saturating_sub(room);
        if over > 0 {
            let left = if over == 1 { "was" } else { "were" };
            self.refuse_file(
                &session,
                format!("A message can have {MAX_ATTACHMENTS} files: {over} {left} left out."),
            );
        }
        for source in sources.into_iter().take(room) {
            self.upload(session.clone(), source, cx);
        }
    }

    /// Files dropped on the conversation or the New session form.
    pub(in crate::ui) fn drop_files(
        &mut self,
        dropped: &gpui::ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files = dropped.paths().iter().cloned();
        self.attach(files.map(AttachmentSource::File).collect(), cx);
        // Typing goes on where the files went.
        if self.can_attach() {
            let input = if self.new_session {
                &self.prompt
            } else {
                &self.composer
            };
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Takes files dropped on the page, and says so while they are dragged
    /// across it. The page's last child, above all of it: a layer that floats
    /// there, like the composer, keeps the pointer from what is behind it.
    /// This one keeps nothing from what it covers.
    pub(in crate::ui) fn render_file_drop(&self, cx: &mut Context<Self>) -> Div {
        const DROP: &str = "file-drop";
        let p = self.palette();
        let shown = div()
            // GPUI restyles only an element with a hitbox, which a group has.
            .group("file-drop-notice")
            .size_full()
            .p_2()
            .invisible()
            .group_drag_over::<gpui::ExternalPaths>(DROP, |style| style.visible())
            .child(
                div()
                    .size_full()
                    .rounded(px(p.composer_radius))
                    .border_2()
                    .border_color(rgb(p.accent))
                    .bg(chrome::tonal(p, alpha::HOVER))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded(px(p.control_radius))
                            .bg(rgb(p.surface))
                            .text_size(px(scale::BODY))
                            .text_color(rgb(p.text))
                            .child(match self.no_files_now() {
                                None => "Drop to attach",
                                Some("") => "No files can be attached here",
                                Some(why) => why,
                            }),
                    ),
            );
        div()
            .group(DROP)
            .absolute()
            .inset_0()
            .on_drop(cx.listener(Self::drop_files))
            .child(shown)
    }

    pub(in crate::ui) fn pick_attachment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.attach_key().filter(|_| self.can_attach()) else {
            return;
        };
        let pick = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach images, PDFs or text files".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = pick.await;
            let _ = this.update_in(cx, |this, _, cx| match result {
                // Another draft may be on screen by now.
                Ok(Ok(Some(paths))) if this.attach_key().as_ref() == Some(&session) => {
                    this.attach(paths.into_iter().map(AttachmentSource::File).collect(), cx);
                }
                Ok(Ok(_)) => {}
                _ => {
                    this.refuse_file(&session, "The file picker could not be opened.".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_attach() {
            return false;
        }
        if let Some(clipboard) = cx.read_from_clipboard() {
            if clipboard.text().is_some() {
                return false;
            }
            for entry in clipboard.entries() {
                if let gpui::ClipboardEntry::Image(image) = entry {
                    let name = format!(
                        "Screenshot.{}",
                        match image.format() {
                            gpui::ImageFormat::Png => "png",
                            gpui::ImageFormat::Jpeg => "jpg",
                            gpui::ImageFormat::Webp => "webp",
                            gpui::ImageFormat::Gif => "gif",
                            gpui::ImageFormat::Tiff => "tiff",
                            gpui::ImageFormat::Bmp => "bmp",
                            _ => {
                                let session = self.attach_key().unwrap_or_default();
                                let why = "Paste a PNG, JPEG, GIF or WebP picture.";
                                self.refuse_file(&session, why.into());
                                cx.notify();
                                return true;
                            }
                        }
                    );
                    let source = AttachmentSource::Image {
                        name,
                        bytes: Arc::new(image.bytes().to_vec()),
                    };
                    self.attach(vec![source], cx);
                    return true;
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            self.attach(vec![AttachmentSource::WindowsClipboard], cx);
            true
        }
        #[cfg(not(target_os = "windows"))]
        false
    }

    /// The attachments of the draft on screen, with thumbnails for images.
    /// Loading and failure fall back to an icon.
    pub(in crate::ui) fn draft_files(&mut self, cx: &mut Context<Self>) -> Vec<DraftFile> {
        let held = self.attach_key();
        let held = held.and_then(|key| self.unsent().attachments.get(&key).cloned());
        let held = held.unwrap_or_default().into_iter();
        held.map(|(name, path)| {
            let preview = match AttachmentKind::of(&name) {
                AttachmentKind::Image => self.attachment_preview(&path, cx),
                _ => Some(None),
            };
            (name, path, preview)
        })
        .collect()
    }

    /// The draft's attachments above the composer, `height` at most: each its
    /// picture or an icon, its name and size, and Remove. An image of a
    /// session opens in the viewer. Under them, what could not be attached and
    /// what the provider makes of them.
    pub(in crate::ui) fn render_draft_attachments(
        &self,
        files: Vec<DraftFile>,
        height: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let uploading = self.uploading();
        let key = self.attach_key()?;
        let unsent = self.unsent();
        let refused = unsent.attach_refusals.get(&key);
        let refused = refused.map_or(&[][..], Vec::as_slice);
        if files.is_empty() && !uploading && refused.is_empty() {
            return None;
        }
        let names = files.iter().map(|(name, ..)| name.as_str());
        let note = match self.selected_session().filter(|_| !self.new_session) {
            Some(session) => provider_note(&session.provider, session.provider_name(), names),
            None => provider_note(&self.provider, &self.harness_name(), names),
        };
        let chips = files.into_iter().enumerate();
        let chips = chips.map(|(ix, file)| self.draft_chip(ix, file, cx).into_any_element());
        let chips: Vec<_> = chips.collect();
        let caption = || div().px_1().text_size(px(scale::CAPTION));
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .when(uploading || !chips.is_empty(), |d| {
                    d.child(
                        div()
                            .id("composer-attachments-scroll")
                            .debug_selector(|| "composer-attachments-scroll".into())
                            .max_h(height)
                            .overflow_y_scroll()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(chips)
                            .when(uploading, |d| d.child(self.uploading_chip(&key))),
                    )
                })
                .when(!refused.is_empty(), |d| {
                    let mut lines = refused.iter().take(MAX_REFUSALS).cloned();
                    let more = refused.len().saturating_sub(MAX_REFUSALS);
                    let more = (more > 0).then(|| format!("{more} more could not be attached."));
                    let lines: Vec<_> = lines.by_ref().chain(more).collect();
                    d.child(
                        caption()
                            .debug_selector(|| "attach-refused".into())
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .text_color(rgb(p.warning))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .children(lines.into_iter().map(|line| div().child(line))),
                            )
                            .child(
                                self.icon_button(
                                    "attach-refused-close",
                                    "Dismiss",
                                    IconName::Close,
                                    true,
                                )
                                .debug_selector(|| "attach-refused-close".into())
                                .size(px(24.))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.unsent_mut().attach_refusals.remove(&key);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                })
                .when_some(note, |d, note| {
                    d.child(
                        caption()
                            .debug_selector(|| "attach-note".into())
                            .text_color(rgb(p.muted))
                            .child(note),
                    )
                }),
        )
    }

    fn draft_chip(&self, ix: usize, file: DraftFile, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = self.palette();
        let (name, path, preview) = file;
        let busy = if self.new_session {
            self.launch_busy()
        } else {
            self.composer_held()
        };
        let size = self.unsent().attachment_sizes.get(&path).copied();
        let size = size.map(wks_native::conversation::links::size);
        let tip = SharedString::from(name.clone());
        let tile = px(28.);
        let shown = matches!(preview, Some(Some(_)));
        let picture = match preview {
            // A fixed tile: the decode is async, and the row must not jump
            // when it lands.
            Some(Some(image)) => div()
                .size(tile)
                .flex_shrink_0()
                .rounded(px(radius::BADGE))
                .overflow_hidden()
                .child(
                    gpui::img(image)
                        .size(tile)
                        .object_fit(gpui::ObjectFit::Cover),
                )
                .into_any_element(),
            preview => div()
                .size(tile)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(match preview {
                    None => brand_spinner(12., p).into_any_element(),
                    Some(_) => Icon::new(IconName::File)
                        .size(px(icon_size::LG))
                        .text_color(rgb(p.accent))
                        .into_any_element(),
                })
                .into_any_element(),
        };
        let opens = self.view.sessions.selected.clone();
        let opens = opens.filter(|_| shown && !self.new_session);
        div()
            .id(("attachment", ix))
            .debug_selector(move || {
                let kind = if shown { "thumbnail" } else { "attachment" };
                format!("draft-{kind}-{ix}")
            })
            .max_w(px(260.))
            .min_w_0()
            .p(px(3.))
            .rounded(px(p.control_radius))
            .bg(rgb(p.selected))
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id(("attachment-open", ix))
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(scale::META))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .child(picture)
                    .child(div().min_w_0().truncate().child(name))
                    .children(size.map(|size| {
                        div()
                            .flex_shrink_0()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(size)
                    }))
                    .when_some(opens, |d, owner| {
                        let link = wks_native::conversation::links::tool_file("", &path, None);
                        d.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_link(owner.as_str(), link.clone(), cx)
                            }))
                    }),
            )
            .child(
                self.icon_button(
                    SharedString::from(format!("remove-attachment-{ix}")),
                    "Remove attachment",
                    IconName::Close,
                    !busy,
                )
                .debug_selector(move || format!("remove-attachment-{ix}"))
                .size(px(24.))
                .when(!busy, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        let files = this.attach_key();
                        let mut unsent = this.unsent_mut();
                        let files = files.and_then(|key| unsent.attachments.get_mut(&key));
                        if let Some(files) = files {
                            files.retain(|(_, held)| *held != path);
                        }
                        drop(unsent);
                        this.keep_drafts_soon(cx);
                        cx.notify();
                    }))
                }),
            )
    }

    /// The files on their way to the hub.
    fn uploading_chip(&self, session: &str) -> Div {
        let p = self.palette();
        let waiting = self.extras.uploads.iter();
        let waiting = waiting.filter(|(other, _)| other == session).count();
        div()
            .debug_selector(|| "draft-uploading".into())
            .px_2()
            .py_1()
            .rounded(px(p.control_radius))
            .bg(rgb(p.selected))
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(scale::META))
            .text_color(rgb(p.muted))
            .child(brand_spinner(12., p))
            .child(if waiting > 1 {
                format!("Attaching {waiting} files…")
            } else {
                "Attaching…".into()
            })
    }

    /// Something for the draft on screen is on its way to the hub.
    pub(in crate::ui) fn uploading(&self) -> bool {
        let Some(key) = self.attach_key() else {
            return false;
        };
        let mut waiting = self.extras.uploads.iter();
        waiting.any(|(session, _)| *session == key)
    }

    /// What the New session form sends: its files, by path, and its text.
    pub(in crate::ui) fn launch_message(&self, cx: &App) -> String {
        self.attachment_text_with(NEW_SESSION, self.prompt.read(cx).value().as_ref(), &[])
    }

    /// [`Self::launch_message`] taken apart: `message` without the files it
    /// starts with, and those files.
    pub(in crate::ui) fn launch_files(&self, message: &str) -> (String, Vec<KeptFile>) {
        let unsent = self.unsent();
        let (mut rest, mut files) = (message, vec![]);
        loop {
            let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
            let path = line
                .strip_suffix(']')
                .and_then(|line| line.split_once(": "));
            let Some((path, name)) =
                path.and_then(|(_, path)| unsent.attachment_names.get_key_value(path))
            else {
                break;
            };
            files.push(KeptFile {
                name: name.clone(),
                path: path.clone(),
                size: unsent.attachment_sizes.get(path).copied(),
            });
            rest = after;
        }
        (rest.to_owned(), files)
    }

    /// The draft's attachments the hub hands the provider as real images:
    /// images (by extension) of a session that takes them, small enough for
    /// the provider's per-image limit, at most [`MAX_IMAGES`] of them and
    /// [`MAX_IMAGES_TOTAL`] together. Every
    /// other attachment travels as a path marker in [`Self::attachment_text`].
    ///
    /// [`MAX_IMAGES`]: wks_native::sessions::attachments::MAX_IMAGES
    /// [`MAX_IMAGES_TOTAL`]: wks_native::sessions::attachments::MAX_IMAGES_TOTAL
    pub(in crate::ui) fn attachment_images(&self, id: &str) -> Vec<String> {
        let takes = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|s| s.takes_images());
        if !takes {
            return Vec::new();
        }
        self.unsent()
            .attachments
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|(name, path)| {
                let size = *self.unsent().attachment_sizes.get(path)?;
                (AttachmentKind::of(name) == AttachmentKind::Image
                    && size <= wks_native::sessions::attachments::MAX_IMAGE_BYTES)
                    .then_some((path, size))
            })
            .scan(0u64, |total, (path, size)| {
                *total += size;
                Some((
                    path,
                    *total <= wks_native::sessions::attachments::MAX_IMAGES_TOTAL,
                ))
            })
            .filter(|(_, fits)| *fits)
            .take(wks_native::sessions::attachments::MAX_IMAGES)
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// The text a send carries: the draft's review comments
    /// ([`wks_native::workspace::line_comments::message`]), its quotes
    /// ([`wks_native::conversation::quotes::prefix`]), a line per attachment, then the draft
    /// and a line for each session it names ([`Self::with_session_notes`]). A
    /// real image ([`Self::attachment_images`]) is only named, so the
    /// transcript shows it was attached; anything else is a path marker the
    /// agent reads the file by.
    pub(in crate::ui) fn attachment_text(&self, id: &str, text: &str) -> String {
        self.attachment_text_with(id, text, &self.attachment_images(id))
    }

    /// [`Self::attachment_text`] naming `images` as the real images; with
    /// none, every attachment is a path marker.
    pub(in crate::ui) fn attachment_text_with(
        &self,
        id: &str,
        text: &str,
        images: &[String],
    ) -> String {
        let mut result =
            wks_native::workspace::line_comments::message::write(&self.draft_comments(id));
        if let Some(quotes) = self.unsent().quotes.get(id) {
            result.push_str(&wks_native::conversation::quotes::prefix(quotes));
        }
        for (name, path) in self.unsent().attachments.get(id).into_iter().flatten() {
            if images.contains(path) {
                result.push_str(&format!("[Image attached: {name}]\n"));
                continue;
            }
            let kind = AttachmentKind::of(name).marker();
            result.push_str(&format!("[{kind}: {path}]\n"));
        }
        result.push_str(&self.with_session_notes(id, text));
        result
    }
}
