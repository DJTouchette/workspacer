//! Draft attachments: picking and pasting files, their upload to the hub,
//! and the chips and thumbnails above the composer.
use super::*;
use wks_native::requests::SessionsRequest;
use wks_native::sessions::attachments::AttachmentSource;

/// A draft attachment: name, hub path, and its thumbnail (`None` loading,
/// `Some(None)` unavailable or not an image).
pub(in crate::ui) type DraftFile = (String, String, Option<Option<Arc<gpui::Image>>>);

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
            if let Some(error) = &state.error {
                self.extras.notice = format!("Attachment failed: {error}");
            } else if let Some(SessionsRequest::Upload { session, .. }) = &state.request
                && let Some(file) = state.value.as_deref()
                && let Some(name) = &file.name
            {
                if let Some(size) = file.size {
                    self.extras.attachment_sizes.insert(file.path.clone(), size);
                }
                self.extras
                    .attachments
                    .entry(session.clone())
                    .or_default()
                    .push((name.clone(), file.path.clone()));
            }
        }
        let fresh = self.receipts.fresh.clone();
        for receipt in &fresh {
            if receipt.action.draft_text().is_none() {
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
                if !in_flight {
                    self.forget_sent_draft(receipt.session.as_str());
                }
                continue;
            }
            if receipt.error.is_none() {
                let sent_draft = self.extras.sent_drafts.remove(receipt.session.as_str());
                if let Some(sent) = sent_draft.clone() {
                    if self.view.sessions.selected.as_ref() == Some(&receipt.session) {
                        if self.composer.read(cx).value().as_ref() == sent {
                            self.composer
                                .update(cx, |i, cx| i.set_value("", window, cx));
                        }
                    } else if self.drafts.get(receipt.session.as_str()) == Some(&sent) {
                        self.drafts.remove(receipt.session.as_str());
                    }
                }
                if let Some(sent) = self
                    .extras
                    .sent_attachments
                    .remove(receipt.session.as_str())
                    && let Some(draft) = self.extras.attachments.get_mut(receipt.session.as_str())
                {
                    draft.retain(|item| !sent.contains(item));
                }
                if let Some(sent) = self.extras.sent_quotes.remove(receipt.session.as_str())
                    && let Some(draft) = self.extras.quotes.get_mut(receipt.session.as_str())
                {
                    draft.retain(|quote| !sent.contains(quote));
                }
                if let Some(sent) = self.refs.sent.remove(receipt.session.as_str()) {
                    if let Some(picked) = self.refs.picked.get_mut(receipt.session.as_str()) {
                        picked.retain(|item| !sent.iter().any(|s| s.id() == item.id()));
                    }
                    // What the message was about stays on the session.
                    let draft = sent_draft.as_deref().unwrap_or_default();
                    for choice in sent.iter().filter(|c| {
                        wks_native::workspace::references::draft_contains_ref(draft, &c.insert)
                    }) {
                        self.attach_reference(
                            receipt.session.as_str(),
                            crate::ui::sessions::session_refs::attach_choice(choice),
                            cx,
                        );
                    }
                }
            } else {
                self.resume_after_refusal(next, receipt, window, cx);
                self.forget_sent_draft(receipt.session.as_str());
            }
        }
    }

    /// The draft a session sent was refused or never went: it stays in the
    /// composer, with its attachments, quotes and references.
    fn forget_sent_draft(&mut self, session: &str) {
        self.extras.sent_attachments.remove(session);
        self.extras.sent_quotes.remove(session);
        self.extras.sent_drafts.remove(session);
        self.refs.sent.remove(session);
    }

    pub(in crate::ui) fn pick_attachment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.view.sessions.selected.clone() else {
            return;
        };
        if self.uploading() {
            return;
        }
        let pick = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Attach image or PDF (up to 8 MiB)".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = pick.await;
            let _ = this.update_in(cx, |this, _, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        this.request(
                            SessionsRequest::Upload {
                                session: session.to_string(),
                                source: AttachmentSource::File(path.clone()),
                            },
                            cx,
                        );
                    }
                }
                Ok(Ok(None)) => {}
                _ => {
                    this.extras.notice = "Could not open the attachment picker.".into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.view.sessions.selected.clone() else {
            return false;
        };
        if self.uploading() {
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
                                self.extras.notice =
                                    "Paste a PNG, JPEG, GIF, or WebP screenshot.".into();
                                cx.notify();
                                return true;
                            }
                        }
                    );
                    if image.bytes().len() > wks_native::sessions::attachments::MAX_ATTACHMENT_BYTES
                    {
                        self.extras.notice =
                            "Screenshot exceeds 8 MiB. Save a smaller image and attach it.".into();
                        cx.notify();
                        return true;
                    }
                    self.request(
                        SessionsRequest::Upload {
                            session: session.to_string(),
                            source: AttachmentSource::Image {
                                name,
                                bytes: Arc::new(image.bytes().to_vec()),
                            },
                        },
                        cx,
                    );
                    return true;
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            self.request(
                SessionsRequest::Upload {
                    session: session.to_string(),
                    source: AttachmentSource::WindowsClipboard,
                },
                cx,
            );
            true
        }
        #[cfg(not(target_os = "windows"))]
        false
    }

    /// Draft attachments above the composer: images as thumbnails (read back
    /// from the hub, so they show the uploaded file), PDFs and images whose
    /// preview is loading or unavailable as named chips. Each keeps Remove;
    /// a thumbnail opens the image in the viewer.
    pub(in crate::ui) fn render_draft_attachments(
        &self,
        files: Vec<DraftFile>,
        cwd: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let busy = self.composer_held();
        let remove = |this: &Self, ix: usize, cx: &mut Context<Self>| {
            this.icon_button(
                "remove-attachment",
                "Remove attachment",
                IconName::Close,
                !busy,
            )
            .size(px(24.))
            .when(!busy, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(id) = &this.view.sessions.selected
                        && let Some(files) = this.extras.attachments.get_mut(id.as_str())
                        && ix < files.len()
                    {
                        files.remove(ix);
                    }
                    cx.notify();
                }))
            })
        };
        let uploading = self.uploading()
            && matches!(&self.view.sessions.upload.request, Some(SessionsRequest::Upload { session, .. })
                    if self.view.is_selected(session));
        div()
            .flex()
            .flex_wrap()
            .items_end()
            .gap_2()
            .children(
                files
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (name, path, preview))| {
                        match preview {
                            Some(Some(image)) => {
                                let link =
                                    wks_native::conversation::links::tool_file(cwd, &path, None);
                                let owner = self.view.sessions.selected.clone().unwrap_or_default();
                                div()
                                    .id(("attachment", ix))
                                    .debug_selector(move || format!("draft-thumbnail-{ix}"))
                                    .relative()
                                    .rounded_md()
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .bg(rgb(p.base))
                                    .child(
                                        div()
                                            .id(("attachment-preview", ix))
                                            .cursor_pointer()
                                            .tooltip({
                                                let name = SharedString::from(name.clone());
                                                move |window, cx| {
                                                    gpui_component::tooltip::Tooltip::new(
                                                        name.clone(),
                                                    )
                                                    .build(window, cx)
                                                }
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_link(owner.as_str(), link.clone(), cx)
                                            }))
                                            .child(
                                                // A fixed tile: the decode is async, and
                                                // the row must not jump when it lands.
                                                gpui::img(image)
                                                    .w(px(96.))
                                                    .h(px(72.))
                                                    .object_fit(gpui::ObjectFit::Cover),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .top(px(2.))
                                            .right(px(2.))
                                            .rounded_full()
                                            .bg(rgb(p.surface))
                                            .child(remove(self, ix, cx)),
                                    )
                            }
                            preview => div()
                                .id(("attachment", ix))
                                .debug_selector(move || format!("draft-attachment-{ix}"))
                                .pl_2()
                                .pr_1()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(p.selected))
                                .max_w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(match preview {
                                    None => brand_spinner(12., p).into_any_element(),
                                    Some(_) => Icon::new(IconName::File)
                                        .size(px(icon_size::LG))
                                        .text_color(rgb(p.accent))
                                        .into_any_element(),
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(scale::META))
                                        .child(name),
                                )
                                .child(remove(self, ix, cx)),
                        }
                    }),
            )
            .when(uploading, |d| {
                d.child(
                    div()
                        .debug_selector(|| "draft-uploading".into())
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(p.selected))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.muted))
                        .child(brand_spinner(12., p))
                        .child("Attaching…"),
                )
            })
    }

    pub(in crate::ui) fn uploading(&self) -> bool {
        self.view.sessions.upload.is_loading()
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
        self.extras
            .attachments
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|(name, path)| {
                let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase());
                let size = *self.extras.attachment_sizes.get(path)?;
                (matches!(
                    ext.as_deref(),
                    Some("png" | "jpg" | "jpeg" | "gif" | "webp")
                ) && size <= wks_native::sessions::attachments::MAX_IMAGE_BYTES)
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

    /// The text a send carries: the draft's quotes
    /// ([`wks_native::conversation::quotes::prefix`]), a line per attachment, then the draft. A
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
        let mut result = self
            .extras
            .quotes
            .get(id)
            .map(|quotes| wks_native::conversation::quotes::prefix(quotes))
            .unwrap_or_default();
        for (name, path) in self.extras.attachments.get(id).into_iter().flatten() {
            if images.contains(path) {
                result.push_str(&format!("[Image attached: {name}]\n"));
                continue;
            }
            let kind = if name.to_lowercase().ends_with(".pdf") {
                "PDF"
            } else {
                "Image"
            };
            result.push_str(&format!("[{kind}: {path}]\n"));
        }
        result.push_str(text);
        result
    }
}
