//! Artifacts in the window: the card under the call that published one,
//! opening a page in the user's own browser, and Settings → Artifacts
//! (`docs/architecture/artifacts.md`).
use gpui_component::{Icon, IconName};
use wks_native::{
    browser,
    conversation::artifacts::Published,
    kernel::methods,
    requests::ShellRequest,
    shell::artifacts::{self, Change, Own, Page},
};

use super::*;

#[derive(Default)]
pub(in crate::ui) struct ArtifactsUi {
    /// The newest answers acted on, by request number.
    opened: u64,
    edited: u64,
    /// The theme the hub was last given, once a page was opened: a page on
    /// screen follows the theme when it is reloaded.
    theme: Option<artifacts::Theme>,
}

/// Pages one hub serves share the start of their address.
fn same_place(a: &str, b: &str) -> bool {
    let place = |url: &str| url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
    place(a) == place(b)
}

impl Workspace {
    /// This connection may open artifacts and say how they look.
    pub(in crate::ui) fn artifacts_reachable(&self) -> bool {
        self.view.shell.connected
            && self.view.may_call(methods::ARTIFACTS_OPEN)
            && self.view.may_call(methods::ARTIFACTS_DESIGN)
    }

    pub(in crate::ui) fn open_artifact(&mut self, page: Page, cx: &mut Context<Self>) {
        let theme = artifacts::theme(&self.palette());
        self.artifacts.theme = Some(theme.clone());
        self.request(ShellRequest::OpenArtifact { page, theme }, cx);
    }

    /// The theme changed: the hub hears of it if pages are in use.
    pub(in crate::ui) fn sync_artifact_theme(&mut self, cx: &mut Context<Self>) {
        if self.artifacts.theme.is_none() || !self.artifacts_reachable() {
            return;
        }
        let theme = artifacts::theme(&self.palette());
        if self.artifacts.theme.as_ref() != Some(&theme) {
            self.artifacts.theme = Some(theme.clone());
            self.change_artifacts(Change::Theme(theme), cx);
        }
    }

    pub(in crate::ui) fn change_artifacts(&mut self, change: Change, cx: &mut Context<Self>) {
        self.request(ShellRequest::ArtifactDesign(change), cx);
    }

    /// Show what the hub answered: the page in the browser pane, or the file
    /// to edit in its own app.
    pub(in crate::ui) fn show_asked_artifact(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = &self.view.shell.artifact_open;
        if !slot.is_loading() && slot.number > self.artifacts.opened {
            self.artifacts.opened = slot.number;
            match (slot.ready().map(|page| page.url.clone()), slot.failure()) {
                (Some(url), _) => self.show_artifact(url, window, cx),
                (None, why) => {
                    let why = why.unwrap_or("the hub gave no address");
                    self.extras.notice = format!("The page could not be opened: {why}");
                }
            }
        }
        let slot = &self.view.shell.artifact_design;
        if !slot.is_loading() && slot.number > self.artifacts.edited {
            self.artifacts.edited = slot.number;
            let edit = matches!(
                slot.request,
                Some(ShellRequest::ArtifactDesign(Change::Edit(_)))
            );
            if let Some(path) = slot
                .ready()
                .and_then(|design| design.path.clone())
                .filter(|_| edit)
            {
                let file = std::path::Path::new(&path);
                if file.exists() {
                    cx.open_with_system(file);
                } else {
                    self.extras.notice = format!("The file is on the hub's machine: {path}");
                }
            }
        }
    }

    /// In the user's own browser, beside the conversation: the agent's keeps
    /// the page it is on. One tab serves them all.
    fn show_artifact(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        // No Chromium for the pane: the system's browser shows it too.
        if self.view.browser.available == Some(false) {
            cx.open_url(&url);
            return;
        }
        let on = self
            .view
            .browser
            .browsers
            .get(browser::OWN)
            .and_then(|own| own.tabs.iter().find(|tab| tab.active))
            .map(|tab| tab.url.as_str());
        let go = match on {
            Some(at) if !(at.is_empty() || at == "about:blank" || same_place(at, &url)) => {
                browser::Go::NewTab(Some(url))
            }
            _ => browser::Go::Url(url),
        };
        self.show_own_browser(window, cx);
        self.command(
            Command::Browser(browser::Command::Navigate {
                session: browser::OWN.to_owned(),
                go,
            }),
            cx,
        );
    }

    /// The card a published artifact has in the chat.
    pub(in crate::ui) fn artifact_card(
        &self,
        key: u64,
        artifact: &Published,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        // A linked machine's pages are served there, not here.
        let here = !self.selected_remote();
        let page = Page::One(artifact.id.clone());
        let slot = &self.view.shell.artifact_open;
        let opening = slot.is_loading()
            && matches!(&slot.request, Some(ShellRequest::OpenArtifact { page: asked, .. }) if *asked == page);
        let ready = here && !opening && self.artifacts_reachable();
        let note = match (here, artifact.version) {
            (false, _) => Some("On its own machine".to_owned()),
            (true, 0 | 1) => None,
            (true, version) => Some(format!("Version {version}")),
        };
        chrome::chat_card(p)
            .debug_selector(move || format!("artifact-card-{key}"))
            .child(
                div()
                    .px_3()
                    .py(px(10.))
                    // Room for the transcript's hover copy button.
                    .pr(px(40.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Icon::new(IconName::LayoutDashboard)
                            .size(px(icon_size::LG))
                            .flex_shrink_0()
                            .text_color(rgb(p.accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(scale::BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                                    .child(artifact.title.clone()),
                            )
                            .when(!artifact.summary.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(scale::META))
                                        .text_color(rgb(p.muted))
                                        .child(artifact.summary.clone()),
                                )
                            })
                            .children(note.map(|note| {
                                div()
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.disabled))
                                    .child(note)
                            })),
                    )
                    .when(here, |d| {
                        d.child(
                            self.button(
                                format!("artifact-open-{key}"),
                                if opening { "Opening…" } else { "Open" },
                                ready,
                            )
                            .flex_shrink_0()
                            .debug_selector(move || format!("artifact-open-{key}"))
                            .when(ready, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_artifact(page.clone(), cx)
                                }))
                            }),
                        )
                    }),
            )
    }

    pub(in crate::ui) fn artifact_page_button(
        &self,
        id: &'static str,
        label: &'static str,
        page: Page,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ready = self.artifacts_reachable();
        self.button(id, label, ready)
            .debug_selector(move || id.into())
            .when(ready, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| this.open_artifact(page.clone(), cx)))
            })
    }

    /// Settings → how artifacts look.
    pub(in crate::ui) fn render_artifact_design(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let slot = &self.view.shell.artifact_design;
        let Some(design) = slot.value.clone() else {
            let (text, tone) = match (slot.failure(), self.artifacts_reachable()) {
                (Some(error), _) => (error.to_owned(), chrome::Tone::Error),
                (None, true) => ("Reading the design…".to_owned(), chrome::Tone::Loading),
                (None, false) => (
                    "This hub does not offer artifacts to this app.".to_owned(),
                    chrome::Tone::Info,
                ),
            };
            return div().child(chrome::notice_line(text, tone, p));
        };
        let writable = self.artifacts_reachable();
        let choice = |id: &'static str,
                      label: &'static str,
                      options: &[(&str, &str)],
                      now: &str,
                      set: fn(String) -> Change,
                      cx: &mut Context<Self>| {
            let options = options
                .iter()
                .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
                .collect();
            let pick =
                move |this: &mut Self, value: String, _: &mut Window, cx: &mut Context<Self>| {
                    this.change_artifacts(set(value), cx)
                };
            let control = self.segmented_enabled(id, options, now.to_owned(), writable, pick, cx);
            self.labelled(label, control)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(choice(
                "artifact-font",
                "Font",
                &artifacts::FONTS,
                &design.font,
                Change::Font,
                cx,
            ))
            .child(choice(
                "artifact-width",
                "Width",
                &artifacts::WIDTHS,
                &design.width,
                Change::Width,
                cx,
            ))
            .child(choice(
                "artifact-spacing",
                "Spacing",
                &artifacts::SPACINGS,
                &design.spacing,
                Change::Spacing,
                cx,
            ))
            .child(div().flex().child(self.artifact_page_button(
                "artifact-sample",
                "See the design",
                Page::Design,
                cx,
            )))
            .children(
                slot.failure()
                    .map(|error| chrome::notice_line(error.to_owned(), chrome::Tone::Error, p)),
            )
    }

    /// Settings → the files of the user's own that artifacts follow.
    pub(in crate::ui) fn render_artifact_files(&self, cx: &mut Context<Self>) -> Div {
        let ready = self.artifacts_reachable();
        let edit = |id: &'static str, label: &'static str, own: Own, cx: &mut Context<Self>| {
            self.button(id, label, ready)
                .debug_selector(move || id.into())
                .when(ready, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.change_artifacts(Change::Edit(own), cx)
                    }))
                })
        };
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(edit("artifact-css", "Edit styles", Own::Css, cx))
            .child(edit("artifact-rules", "Edit rules", Own::Rules, cx))
    }
}
