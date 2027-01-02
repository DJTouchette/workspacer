//! Tab through the sidebar.
use super::*;

#[gpui::test]
fn tab_goes_through_rows_out_of_view_and_back(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("s0");
    view.sessions.roster = Arc::new(
        (0..30)
            .map(|ix| Session {
                id: format!("s{ix}").into(),
                label: format!("Chat {ix}"),
                mode: Some("input".into()),
                ..Default::default()
            })
            .collect(),
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view), window, cx);
        })
    });
    // Rows cut off by more and by less at the end of the list.
    let heights = [700., 715., 730., 745., 760.];
    for (collapsed, height) in [false, true]
        .into_iter()
        .flat_map(|c| heights.map(|height| (c, height)))
    {
        visual.simulate_resize(size(px(1000.), px(height)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.sidebar_collapsed = collapsed;
                window.focus(&this.focus);
                cx.notify();
            })
        });
        visual.run_until_parked();
        let mut reach = |key: &str, want: usize| {
            for _ in 0..200 {
                press(&mut visual, key);
                visual.run_until_parked();
                let at = workspace.read_with(&visual, |this, _| this.row_focus.row());
                if at == Some(want) {
                    return true;
                }
            }
            false
        };
        // A heading comes first in the docked list.
        let last = if collapsed { 29 } else { 30 };
        assert!(reach("tab", last), "{collapsed}: down to the last");
        assert!(
            reach("shift-tab", last - 29),
            "{collapsed}: up to the first"
        );
    }
}
