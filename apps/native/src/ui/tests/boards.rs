//! Boards: opening one from its card in the chat, where a page opens, the theme it wears,
//! and Settings.
use super::*;
use serde_json::{Value, json};
use wks_native::{
    browser::{self, Go},
    requests::ShellRequest,
    shell::boards::{Change, Own, Page, Theme},
};

const ID: &str = "0123456789abcdef0123456789abcdef";
const URL: &str = "http://127.0.0.1:4567/0123456789abcdef0123456789abcdef";

fn chat(session: &str) -> View {
    let mut view = state(session);
    let items: Vec<Item> = serde_json::from_value(json!([
        {"kind": "user_message", "text": "Show me"},
        {"kind": "tool_use", "id": "r", "name": "Read", "input": {"file_path": "a"}},
        {"kind": "tool_result", "tool_use_id": "r", "content": "x"},
        {"kind": "tool_use", "id": "p", "name": "mcp__workspacer__publish_board",
            "input": {"title": "Checkout", "kind": "screenshots", "summary": "It fits."}},
        {"kind": "tool_result", "tool_use_id": "p", "content": "published"},
        {"kind": "board", "id": ID, "title": "Checkout", "summary": "It fits.", "revision": 2,
            "link": {"open": "board", "target": ID}},
        {"kind": "tool_use", "id": "r2", "name": "Read", "input": {"file_path": "b"}},
        {"kind": "tool_result", "tool_use_id": "r2", "content": "x"},
        {"kind": "assistant_text", "text": "Here it is."}
    ]))
    .unwrap();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    view
}

struct Shown {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

impl Shown {
    fn new(cx: &mut TestAppContext, view: View) -> Self {
        let (workspace, visual, commands, _updates) = fixture(cx);
        let mut shown = Self {
            workspace,
            visual,
            commands,
            _updates,
        };
        shown.visual.simulate_resize(size(px(1500.), px(1400.)));
        shown.show(view);
        shown
    }

    fn update(&mut self, act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)) {
        let workspace = self.workspace.clone();
        self.visual
            .update(|window, cx| workspace.update(cx, |ws, cx| act(ws, window, cx)));
        self.visual.run_until_parked();
        self.visual.update(|window, _| window.refresh());
        self.visual.run_until_parked();
    }

    fn show(&mut self, view: View) {
        self.update(|ws, window, cx| ws.update_view(Arc::new(view), window, cx));
    }

    fn answer(&mut self, number: u64, request: ShellRequest, reply: Result<Value, &str>) {
        let mut view = (*self
            .workspace
            .read_with(&self.visual, |ws, _| ws.view.clone()))
        .clone();
        view.put_request(wks_native::requests::RequestState {
            number,
            request: request.into(),
            loading: false,
            error: reply.as_ref().err().map(|error| error.to_string()),
            value: Arc::new(reply.unwrap_or_default()),
        });
        self.show(view);
    }

    fn sent(&mut self) -> (Vec<ShellRequest>, Vec<Go>) {
        let (mut asked, mut went) = (Vec::new(), Vec::new());
        for command in effects(&mut self.commands) {
            match command {
                Command::Request(ContextRequest::Shell(request)) => asked.push(request),
                Command::Browser(browser::Command::Navigate { session, go }) => {
                    assert_eq!(session, browser::OWN, "never the agent's own page");
                    went.push(go);
                }
                _ => {}
            }
        }
        (asked, went)
    }

    fn notice(&self) -> String {
        self.workspace
            .read_with(&self.visual, |ws, _| ws.extras.notice.clone())
    }
}

fn opened() -> ShellRequest {
    ShellRequest::OpenBoard {
        page: Page::One(ID.into()),
        theme: Theme(Value::Null),
    }
}

#[gpui::test]
fn a_published_page_has_a_card_that_opens_it_in_your_own_browser(cx: &mut TestAppContext) {
    for simplified in [false, true] {
        let mut shown = Shown::new(cx, state("a"));
        shown.update(|ws, _, _| ws.settings.simplified_chat = simplified);
        shown.show(chat("a"));
        shown.sent();
        click(&mut shown.visual, "made-open");
        assert!(
            shown
                .visual
                .debug_bounds("made-note-Board · Version 2")
                .is_some()
        );
        let (asked, went) = shown.sent();
        let [ShellRequest::OpenBoard { page, theme }] = &asked[..] else {
            panic!("{asked:?}");
        };
        assert_eq!(*page, Page::One(ID.into()));
        let accent = shown
            .workspace
            .read_with(&shown.visual, |ws, _| ws.palette().hex("accent").unwrap());
        assert_eq!(theme.0["colors"]["accent"], accent);
        assert!(went.is_empty(), "the hub says where it is first");

        shown.answer(5, opened(), Ok(json!({"url": URL})));
        let (_, went) = shown.sent();
        assert!(
            matches!(&went[..], [Go::Url(url)] if url == URL),
            "{went:?}"
        );
        assert!(
            shown
                .workspace
                .read_with(&shown.visual, |ws, _| ws.browser.open)
        );
        // The same answer, seen again, opens nothing.
        shown.answer(5, opened(), Ok(json!({"url": URL})));
        assert!(shown.sent().1.is_empty());
    }
}

#[gpui::test]
fn a_page_you_had_open_keeps_its_tab(cx: &mut TestAppContext) {
    let mut shown = Shown::new(cx, chat("a"));
    let mut number = 5;
    for (at, new_tab) in [
        ("https://docs.rs/gpui", true),
        ("http://127.0.0.1:4567/another", false),
        ("about:blank", false),
    ] {
        let mut view = chat("a");
        view.browser.available = Some(true);
        view.browser.browsers.insert(
            browser::OWN.into(),
            Arc::new(browser::Browser {
                session: browser::OWN.into(),
                open: true,
                tabs: vec![browser::Tab {
                    id: "t1".into(),
                    url: at.into(),
                    title: String::new(),
                    active: true,
                    loading: false,
                }],
                ..Default::default()
            }),
        );
        shown.show(view);
        shown.sent();
        number += 1;
        shown.answer(number, opened(), Ok(json!({"url": URL})));
        let (_, went) = shown.sent();
        let fits = match &went[..] {
            [Go::NewTab(Some(url))] => new_tab && url == URL,
            [Go::Url(url)] => !new_tab && url == URL,
            _ => false,
        };
        assert!(fits, "from {at}: {went:?}");
    }
}

#[gpui::test]
fn a_page_that_is_gone_says_so(cx: &mut TestAppContext) {
    let mut shown = Shown::new(cx, chat("a"));
    shown.sent();
    shown.answer(5, opened(), Err("that board was deleted"));
    assert!(shown.sent().1.is_empty());
    let notice = shown
        .workspace
        .read_with(&shown.visual, |ws, _| ws.extras.notice.clone());
    assert!(notice.contains("that board was deleted"), "{notice}");

    // One the hub has never heard of: nothing is left to open.
    click(&mut shown.visual, "made-open");
    assert_eq!(shown.sent().0.len(), 1);
    let unknown = format!("There is no board {ID:?}.");
    shown.answer(6, opened(), Err(&unknown));
    assert!(
        shown
            .visual
            .debug_bounds("made-note-Board · No longer there")
            .is_some()
    );
    // Where the button was.
    click(&mut shown.visual, "made-open");
    assert!(shown.sent().0.is_empty());
}

#[gpui::test]
fn a_connection_that_may_not_open_pages_offers_none(cx: &mut TestAppContext) {
    let mut view = chat("a");
    view.shell.methods = Some(Arc::new(vec!["sessions.list".into()]));
    let mut shown = Shown::new(cx, view);
    shown.sent();
    click(&mut shown.visual, "made-open");
    assert!(shown.sent().0.is_empty());
}

#[gpui::test]
fn pages_follow_the_theme_once_one_was_opened(cx: &mut TestAppContext) {
    let mut shown = Shown::new(cx, chat("a"));
    shown.sent();
    shown.update(|ws, window, cx| ws.set_appearance(Appearance::Nord, window, cx));
    assert!(shown.sent().0.is_empty(), "no page is in use yet");
    shown.update(|ws, _, cx| ws.open_board(Page::All, cx));
    shown.update(|ws, window, cx| ws.set_appearance(Appearance::Nord, window, cx));
    assert_eq!(shown.sent().0.len(), 1, "the same theme is not sent again");
    shown.update(|ws, window, cx| ws.set_appearance(Appearance::Light, window, cx));
    let (asked, _) = shown.sent();
    let [ShellRequest::BoardDesign(Change::Theme(theme))] = &asked[..] else {
        panic!("{asked:?}");
    };
    assert_eq!(theme.0["dark"], false);

    // Changed while the hub was away: it hears of it when it is back.
    let mut away = chat("a");
    away.shell.connected = false;
    shown.show(away);
    shown.update(|ws, window, cx| ws.set_appearance(Appearance::Nord, window, cx));
    assert!(shown.sent().0.is_empty());
    shown.show(chat("a"));
    let (asked, _) = shown.sent();
    let themes = asked
        .iter()
        .filter(|r| matches!(r, ShellRequest::BoardDesign(Change::Theme(_))));
    assert_eq!(themes.count(), 1, "{asked:?}");
}

#[gpui::test]
fn settings_change_the_design_and_open_your_own_files(cx: &mut TestAppContext) {
    let mut shown = Shown::new(cx, chat("a"));
    shown.update(|ws, window, cx| {
        ws.demo = false;
        ws.show_screen(Screen::Settings, window, cx);
        ws.settings_section = settings::SettingsSection::Integrations;
    });
    let (asked, _) = shown.sent();
    assert!(
        asked
            .iter()
            .any(|r| matches!(r, ShellRequest::BoardDesign(Change::None))),
        "{asked:?}"
    );
    shown.visual.simulate_resize(size(px(1200.), px(4000.)));
    let design =
        json!({"font": "sans", "width": "normal", "spacing": "comfortable", "keepFor": "month"});
    shown.answer(5, ShellRequest::BoardDesign(Change::None), Ok(design));
    shown.sent();
    for (selector, wanted) in [
        ("board-font-1", Change::Font("serif".into())),
        ("board-width-2", Change::Width("wide".into())),
        ("board-spacing-1", Change::Spacing("compact".into())),
        ("board-keep-2", Change::KeepFor("quarter".into())),
        ("board-css", Change::Edit(Own::Css)),
        ("board-rules", Change::Edit(Own::Rules)),
    ] {
        click(&mut shown.visual, selector);
        let (asked, _) = shown.sent();
        assert!(
            matches!(&asked[..], [ShellRequest::BoardDesign(change)] if *change == wanted),
            "{selector}: {asked:?}"
        );
    }
    for (selector, wanted) in [("board-sample", Page::Design), ("boards-all", Page::All)] {
        click(&mut shown.visual, selector);
        let (asked, _) = shown.sent();
        assert!(
            matches!(&asked[..], [ShellRequest::OpenBoard { page, .. }] if *page == wanted),
            "{selector}: {asked:?}"
        );
    }
    // A file on another machine is named, not opened, even where one of the
    // same name is here.
    let path = std::env::current_exe().unwrap().display().to_string();
    let edit = ShellRequest::BoardDesign(Change::Edit(Own::Css));
    shown.answer(6, edit, Ok(json!({"path": path, "here": false})));
    assert!(shown.notice().contains(&path));

    // A change that fails says so, and the design is read again.
    let font = ShellRequest::BoardDesign(Change::Font("serif".into()));
    shown.answer(7, font, Err("disk full"));
    assert!(shown.notice().contains("disk full"));
    assert!(shown.visual.debug_bounds("settings-notice").is_some());
    let (asked, _) = shown.sent();
    assert!(
        matches!(&asked[..], [ShellRequest::BoardDesign(Change::None)]),
        "{asked:?}"
    );
}

#[gpui::test]
fn without_a_chromium_only_this_machines_pages_open_elsewhere(cx: &mut TestAppContext) {
    for here in [false, true] {
        let mut shown = Shown::new(cx, chat("a"));
        shown.sent();
        let reply = json!({"url": URL, "chromium": false, "here": here});
        shown.answer(5, opened(), Ok(reply));
        assert!(shown.sent().1.is_empty());
        assert_eq!(shown.visual.opened_url().is_some(), here);
        assert_eq!(shown.notice().contains("needs Chromium"), !here);
    }
}
