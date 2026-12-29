//! Settings → Providers: adding, changing, testing and removing ACP agents.
use super::*;
use crate::ui::shell::settings::SettingsSection;
use serde_json::{Value, json};
use wks_native::requests::ShellRequest;
use wks_native::shell::acp_agents::{AcpChange, parse_env};
use wks_native::shell::hub_settings::{HubChange, hub_settings};

struct Opened {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    _updates: Box<dyn std::any::Any>,
}

impl Opened {
    fn new(cx: &mut TestAppContext) -> Self {
        let (workspace, mut visual, commands, updates) = fixture(cx);
        visual.simulate_resize(size(px(1400.), px(2400.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(state("a")), window, cx);
                this.enter_settings_section(SettingsSection::Providers, cx);
                this.show_screen(Screen::Settings, window, cx);
            })
        });
        visual.run_until_parked();
        Self {
            workspace,
            visual,
            commands,
            _updates: Box::new(updates),
        }
    }

    fn refresh(&mut self) {
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        self.visual.run_until_parked();
    }

    fn answer(&mut self, request: ShellRequest, number: u64, reply: Value) {
        let request = ContextRequest::Shell(request);
        request_state(&self.workspace, &mut self.visual, request, number, reply);
        self.refresh();
    }

    fn hub(&mut self, saved: bool, number: u64, agents: Value) {
        let config = json!({"acp": {"agents": agents}});
        if saved {
            self.visual.update(|window, cx| {
                self.workspace.update(cx, |this, cx| {
                    let mut view = (*this.view).clone();
                    view.shell.acp_saves += 1;
                    this.update_view(Arc::new(view), window, cx);
                })
            });
        }
        let request = ShellRequest::HubSettings { set: None };
        self.answer(request, number, hub_settings(&config));
    }

    fn tap(&mut self, selector: &'static str) {
        click(&mut self.visual, selector);
        self.refresh();
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.visual.debug_bounds(selector).is_some()
    }

    fn typed(&mut self, field: fn(&shell::acp_agents::AcpForm) -> &Entity<InputState>, text: &str) {
        let text = text.to_owned();
        self.visual.update(|window, cx| {
            let form = self.workspace.read(cx).extras.acp.form.as_ref().unwrap();
            let field = field(form).clone();
            field.update(cx, |input, cx| input.set_value(text, window, cx));
        });
        self.refresh();
    }

    fn sent(&mut self) -> Option<ShellRequest> {
        effects(&mut self.commands)
            .into_iter()
            .find_map(|command| match command {
                Command::Request(ContextRequest::Shell(
                    request @ (ShellRequest::HubSettings { set: Some(_) }
                    | ShellRequest::TestAcpAgent { .. }),
                )) => Some(request),
                _ => None,
            })
    }

    fn saved(&mut self) -> Option<HubChange> {
        match self.sent() {
            Some(ShellRequest::HubSettings { set }) => set,
            _ => None,
        }
    }

    fn status(&self) -> Option<String> {
        self.workspace.read_with(&self.visual, |this, _| {
            let agent = this.hub_value().unwrap().acp_agents[0].clone();
            this.acp_agent_status(&agent).map(|(text, _)| text)
        })
    }
}

#[gpui::test]
fn an_agent_is_added_tested_changed_and_removed(cx: &mut TestAppContext) {
    let mut page = Opened::new(cx);
    page.hub(false, 15, json!([]));
    page.tap("acp-agent-add");
    assert!(page.shown("acp-form") && !page.shown("acp-agent-add"));
    effects(&mut page.commands);
    // Nothing is sent until the form can be saved, and it says why.
    page.tap("acp-form-save");
    assert_eq!(page.saved(), None);
    page.typed(|form| &form.name, "Gemini CLI");
    page.typed(|form| &form.command, "./gemini");
    page.tap("acp-form-save");
    assert_eq!(page.saved(), None);
    let error = page.workspace.read_with(&page.visual, |this, _| {
        this.extras.acp.form.as_ref().unwrap().error.clone()
    });
    assert!(error.contains("absolute path"), "{error}");
    page.typed(|form| &form.command, "gemini");
    page.typed(|form| &form.args, "--acp\n--model two words\n");
    page.typed(|form| &form.env, "KEY=s3cret");
    page.tap("acp-form-save");
    let change = page.saved().expect("a save");
    assert_eq!(
        change.acp,
        Some(AcpChange::Save {
            id: String::new(),
            name: "Gemini CLI".into(),
            command: "gemini".into(),
            args: Some(vec!["--acp".into(), "--model two words".into()]),
            set: parse_env("KEY=s3cret").unwrap(),
            unset: vec![],
        })
    );

    // Saved: the form is gone, and with it the value, though the window only
    // sees the read that the hub's announcement of the save started.
    let row = json!([{"id": "gemini-cli", "name": "Gemini CLI", "command": "gemini",
        "args": ["--acp"], "env": {"KEY": "s3cret", "OLD": "x"}}]);
    page.hub(true, 16, row.clone());
    assert!(!page.shown("acp-form") && page.shown("acp-agent-row-0"));

    effects(&mut page.commands);
    page.tap("acp-agent-test-0");
    let test = page.sent().expect("a test");
    assert!(matches!(&test, ShellRequest::TestAcpAgent { id } if id == "gemini-cli"));
    let models = json!([{"id": "pro", "label": "Pro"}, {"id": "flash", "label": "Flash"}]);
    page.answer(test.clone(), 17, models);
    assert_eq!(
        page.status().unwrap(),
        "Gemini CLI answers. It offers 2 models, Pro to Flash."
    );
    page.answer(test, 18, json!([{"id": "default", "label": "Default"}]));
    assert_eq!(page.status().unwrap(), "Gemini CLI answers.");

    // An edit shows which variables are set, never to what.
    page.tap("acp-agent-edit-0");
    let shown = page.workspace.read_with(&page.visual, |this, cx| {
        let form = this.extras.acp.form.as_ref().unwrap();
        (form.id.clone(), form.env.read(cx).value().to_string())
    });
    assert_eq!(shown, ("gemini-cli".into(), String::new()));
    page.tap("acp-form-unset-1");
    effects(&mut page.commands);
    page.tap("acp-form-save");
    let change = page.saved().expect("a save");
    assert!(
        matches!(&change.acp, Some(AcpChange::Save { id, set, unset, args: None, .. })
            if id == "gemini-cli" && set.is_empty() && *unset == ["OLD"])
    );
    // What was tested was the agent before the change.
    page.hub(true, 19, row);
    assert_eq!(page.status(), None);

    // Not while a form is open: the save would close it, typed values and all.
    page.tap("acp-agent-add");
    page.tap("acp-agent-remove-0");
    page.tap("acp-agent-remove-0");
    assert_eq!(page.saved(), None);
    page.tap("acp-form-cancel");
    // Remove asks once more.
    effects(&mut page.commands);
    page.tap("acp-agent-remove-0");
    assert_eq!(page.saved(), None);
    page.tap("acp-agent-remove-0");
    let change = page.saved().expect("a removal");
    let id = "gemini-cli".into();
    assert_eq!(change.acp, Some(AcpChange::Remove { id }));
}
