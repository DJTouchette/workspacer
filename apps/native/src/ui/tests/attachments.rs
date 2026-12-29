//! Files attached to a draft: dropped, chosen or pasted, several at once, in a
//! conversation and on the New session form.
use super::*;
use gpui::{FileDropEvent, Modifiers, Point};
use std::path::PathBuf;
use wks_native::requests::{ContextRequest, RequestState, SessionsRequest};
use wks_native::sessions::attachments::{AttachmentSource, MAX_ATTACHMENTS};
use wks_native::sessions::kept_drafts::NEW_SESSION;

struct Drafts {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
    number: u64,
}

fn view(provider: &str) -> View {
    let mut view = state("a");
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.merge(&serde_json::json!({"provider": provider, "transport": "stream"}));
    session.cwd = "/work/project".into();
    view
}

impl Drafts {
    fn new(cx: &mut TestAppContext, provider: &str) -> Self {
        let (workspace, visual, commands, _updates) = fixture(cx);
        let mut drafts = Self {
            workspace,
            visual,
            commands,
            _updates,
            number: 0,
        };
        drafts.visual.simulate_resize(size(px(1200.), px(800.)));
        drafts.show(view(provider));
        drafts
    }

    fn with<T>(
        &mut self,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> T,
    ) -> T {
        let workspace = self.workspace.clone();
        let done = self
            .visual
            .update(|window, cx| workspace.update(cx, |this, cx| act(this, window, cx)));
        self.visual.run_until_parked();
        done
    }

    fn show(&mut self, view: View) {
        self.with(|this, window, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx)
        });
    }

    fn new_session(&mut self) {
        self.with(|this, window, cx| this.show_new_session(window, cx));
    }

    /// Files dragged in from another app and let go over `selector`.
    fn drop_on(&mut self, selector: &'static str, files: &[&str]) {
        let position = self.visual.debug_bounds(selector).unwrap().center();
        self.drag_to(position, files);
        self.visual
            .simulate_event(FileDropEvent::Submit { position });
        self.visual.run_until_parked();
    }

    fn drag_to(&mut self, position: Point<gpui::Pixels>, files: &[&str]) {
        let paths: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        let paths = paths.into();
        self.visual
            .simulate_event(FileDropEvent::Entered { position, paths });
        self.visual
            .simulate_event(FileDropEvent::Pending { position });
        self.visual.run_until_parked();
    }

    /// The hub's answers to every upload asked for, one after the other.
    fn uploads(&mut self, answer: impl Fn(&str) -> Result<u64, String>) -> Vec<String> {
        let mut asked = vec![];
        while let Ok(command) = self.commands.try_effect() {
            let Command::Request(ContextRequest::Sessions(request)) = command else {
                continue;
            };
            let SessionsRequest::Upload { source, .. } = &request else {
                continue;
            };
            let name = match source {
                AttachmentSource::File(path) => path.file_name().unwrap().to_string_lossy().into(),
                AttachmentSource::Image { name, .. } => name.clone(),
                #[cfg(windows)]
                AttachmentSource::WindowsClipboard => unreachable!("no test pastes"),
            };
            let done = answer(&name);
            self.number += 1;
            let mut next = (*self.with(|this, _, _| this.view.clone())).clone();
            next.put_request(RequestState {
                number: self.number,
                loading: false,
                error: done.as_ref().err().cloned(),
                value: Arc::new(match done {
                    Ok(size) => serde_json::json!({
                        "name": name, "path": format!("/up/{name}"), "size": size
                    }),
                    Err(_) => serde_json::Value::Null,
                }),
                request: request.into(),
            });
            self.show(next);
            asked.push(name);
        }
        asked
    }

    fn held(&mut self, session: &str) -> Vec<String> {
        self.with(|this, _, _| {
            let unsent = this.unsent();
            let files = unsent.attachments.get(session);
            let files = files.into_iter().flatten();
            files.map(|(name, _)| name.clone()).collect()
        })
    }

    fn refusals(&mut self, session: &str) -> Vec<String> {
        let refused = self.with(|this, _, _| this.unsent().attach_refusals.get(session).cloned());
        refused.unwrap_or_default()
    }

    fn on_screen(&mut self, selector: &'static str) -> bool {
        self.visual.run_until_parked();
        // Nothing runs after this that could draw again: a view reused from
        // the frame before does not say where its parts are.
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        self.visual.debug_bounds(selector).is_some()
    }

    fn created(&mut self) -> Option<NewSession> {
        std::iter::from_fn(|| self.commands.try_effect().ok()).find_map(|command| match command {
            Command::Create(request) => Some(request),
            _ => None,
        })
    }

    fn launched(&mut self, error: Option<&str>, unsent: Option<String>) {
        self.number += 1;
        let mut next = view("claude");
        next.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
            number: self.number,
            session: error.is_none().then(|| "a".into()),
            error: error.map(str::to_owned),
            unsent_message: unsent,
        });
        self.show(next);
    }
}

#[gpui::test]
fn dropped_files_are_attached_and_each_failure_is_said(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    app.drop_on(
        "chat-composer",
        &["/t/build.log", "/t/tool.exe", "/t/plan.pdf"],
    );
    assert!(app.on_screen("draft-uploading"));
    // Nothing goes while a file is on its way.
    app.with(|this, window, cx| {
        assert!(this.composer.read(cx).focus_handle(cx).is_focused(window));
        this.composer
            .update(cx, |input, cx| input.set_value("why?", window, cx));
        this.send(&SendMessage, window, cx);
        assert!(this.unsent().sent_drafts.is_empty());
    });
    let asked = app.uploads(|name| match name {
        "tool.exe" => Err("tool.exe can't be attached".into()),
        _ => Ok(2048),
    });
    assert_eq!(asked, ["build.log", "tool.exe", "plan.pdf"]);
    assert_eq!(app.held("a"), ["build.log", "plan.pdf"]);
    assert_eq!(app.refusals("a"), ["tool.exe can't be attached"]);
    assert!(!app.on_screen("draft-uploading"));
    assert!(app.on_screen("draft-attachment-1") && app.on_screen("attach-refused"));
    let text = app.with(|this, _, _| this.attachment_text("a", "why?"));
    assert_eq!(text, "[File: /up/build.log]\n[PDF: /up/plan.pdf]\nwhy?");

    click(&mut app.visual, "attach-refused-close");
    assert!(!app.on_screen("attach-refused"));
    click(&mut app.visual, "remove-attachment-0");
    assert_eq!(app.held("a"), ["plan.pdf"]);
}

#[gpui::test]
fn a_drag_that_leaves_or_a_folderful_attaches_only_what_fits(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    let at = app.visual.debug_bounds("chat-composer").unwrap().center();
    app.drag_to(at, &["/t/a.log"]);
    app.visual.simulate_event(FileDropEvent::Exited);
    app.visual.run_until_parked();
    app.visual.simulate_click(at, Modifiers::none());
    assert!(app.uploads(|_| Ok(1)).is_empty());

    let names: Vec<_> = (0..MAX_ATTACHMENTS + 2)
        .map(|n| format!("/t/{n}.log"))
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    app.drop_on("chat-composer", &names);
    assert_eq!(app.uploads(|_| Ok(1)).len(), MAX_ATTACHMENTS);
    assert!(app.refusals("a")[0].contains("2 were left out"));
    // The composer keeps its place with that many.
    let composer = app.visual.debug_bounds("chat-composer").unwrap();
    assert!(composer.bottom() <= px(800.) && composer.size.height < px(320.));
}

#[gpui::test]
fn a_provider_that_takes_no_pictures_says_so(cx: &mut TestAppContext) {
    for (provider, noted) in [("claude", false), ("opencode", true)] {
        let mut app = Drafts::new(cx, provider);
        app.drop_on("chat-composer", &["/t/shot.png", "/t/build.log"]);
        app.uploads(|_| Ok(1));
        assert_eq!(app.on_screen("attach-note"), noted, "{provider}");
    }
}

#[gpui::test]
fn a_session_on_another_machine_takes_no_files(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    let mut far = view("claude");
    Arc::make_mut(&mut far.sessions.roster)[0].id = "hub:peer/a".into();
    far.sessions.selected = Some("hub:peer/a".into());
    app.show(far);
    app.drop_on("chat-composer", &["/t/build.log"]);
    assert!(app.uploads(|_| Ok(1)).is_empty());
    assert!(app.refusals("hub:peer/a")[0].contains("another one can't read them"));
}

#[gpui::test]
fn the_new_session_form_sends_its_files(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    app.new_session();
    app.drop_on("launch-task", &["/t/build.log"]);
    app.with(|this, window, cx| {
        this.create(window, cx);
        assert!(!this.spawn_pending, "its file is still on its way");
    });
    app.uploads(|_| Ok(1));
    assert_eq!(app.held(NEW_SESSION), ["build.log"]);
    assert!(app.on_screen("draft-attachment-0"));
    // A file is a first message, words or none.
    app.with(|this, window, cx| this.create(window, cx));
    let message = "[File: /up/build.log]\n";
    assert_eq!(app.created().unwrap().message, message);
    assert!(app.on_screen("pending-message") && !app.on_screen("draft-attachment-0"));

    // Refused, the form still has it.
    app.launched(Some("no such command"), None);
    assert!(app.on_screen("draft-attachment-0"));

    // Started, but its message was not taken: it is the session's draft.
    app.with(|this, window, cx| {
        this.prompt
            .update(cx, |input, cx| input.set_value("why?", window, cx));
        this.create(window, cx);
    });
    app.launched(None, Some(format!("{message}why?")));
    assert!(app.held(NEW_SESSION).is_empty());
    assert_eq!(app.held("a"), ["build.log"]);
    app.with(|this, _, cx| assert_eq!(this.composer.read(cx).value().as_ref(), "why?"));
}

#[gpui::test]
fn a_started_session_took_the_forms_files(cx: &mut TestAppContext) {
    use wks_native::sessions::resumes::Fate;
    for fate in [Fate::Read, Fate::Unread] {
        let mut app = Drafts::new(cx, "claude");
        app.new_session();
        app.drop_on("launch-task", &["/t/build.log"]);
        app.uploads(|_| Ok(1));
        app.with(|this, window, cx| this.create(window, cx));
        app.launched(None, None);
        assert!(app.held(NEW_SESSION).is_empty() && app.held("a").is_empty());
        let number = app.number;
        let view = app.with(|this, _, _| this.view.clone());
        app.show(resumed_messages::settled(&view, number, "a", fate));
        let back = usize::from(fate == Fate::Unread);
        assert_eq!(app.held("a").len(), back, "{fate:?}");
    }
}

#[gpui::test]
fn another_launch_leaves_the_form_as_it_was(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    app.new_session();
    app.drop_on("launch-task", &["/t/build.log"]);
    app.uploads(|_| Ok(1));
    app.with(|this, window, cx| {
        this.prompt
            .update(cx, |input, cx| input.set_value("why?", window, cx));
        this.resuming = Some("a".into());
    });
    app.launched(None, None);
    assert_eq!(app.held(NEW_SESSION), ["build.log"]);
    app.with(|this, _, cx| assert_eq!(this.prompt.read(cx).value().as_ref(), "why?"));
}

/// A switch to another provider while files are on their way.
#[gpui::test]
fn files_on_their_way_follow_the_draft(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    app.drop_on("chat-composer", &["/t/a.log", "/t/b.log"]);
    let mut next = view("claude");
    next.launch.handoff_receipt = Some(wks_native::launch::handoff::HandoffReceipt {
        number: 1,
        source: "a".into(),
        successor: Some("c".into()),
        provider: "codex".into(),
        brief: None,
        error: None,
        switched: true,
    });
    app.show(next);
    assert_eq!(app.uploads(|_| Ok(1)), ["a.log", "b.log"]);
    assert!(app.held("a").is_empty());
    assert_eq!(app.held("c"), ["a.log", "b.log"]);
}

#[gpui::test]
fn files_for_a_form_that_was_left_go_nowhere(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    app.new_session();
    app.drop_on("launch-task", &["/t/a.log", "/t/b.log"]);
    // As leaving a resume form does.
    app.with(|this, _, _| {
        assert!(this.uploading());
        this.move_uploads(NEW_SESSION, None);
        assert!(!this.uploading(), "nothing this form waits for");
    });
    app.drop_on("launch-task", &["/t/c.log"]);
    assert_eq!(app.uploads(|_| Ok(1)), ["a.log", "c.log"]);
    assert_eq!(app.held(NEW_SESSION), ["c.log"]);
}

/// The client can be too busy to take a request; no answer comes then.
#[gpui::test]
fn an_upload_that_was_never_sent_holds_nothing_up(cx: &mut TestAppContext) {
    let mut app = Drafts::new(cx, "claude");
    app.with(|this, _, _| while this.controller.command(Command::Refresh).is_ok() {});
    app.drop_on("chat-composer", &["/t/a.log", "/t/b.log"]);
    assert_eq!(app.refusals("a").len(), 2);
    assert!(!app.on_screen("draft-uploading"));
    while app.commands.try_recv().is_ok() {}
    app.drop_on("chat-composer", &["/t/c.log"]);
    app.uploads(|_| Ok(1));
    assert_eq!(app.held("a"), ["c.log"]);
}
