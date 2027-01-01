//! What the sidebar keeps in view when there is little room, or a filter on.
use super::*;

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        // Earlier frames' bounds stay until cleared.
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
}

fn search(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, query: &'static str) {
    visual.update(|window, cx| {
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.search
                .update(cx, |input, cx| input.set_value(query, window, cx));
            cx.notify();
        })
    });
    visual.run_until_parked();
}

/// A search left on shows, docked and in the rail, and one click clears it.
#[gpui::test]
fn a_search_is_cleared_where_it_shows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, state("a"));
    let left = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, cx| {
            (
                this.search.read(cx).value().to_string(),
                this.visible_sessions(cx).len(),
            )
        })
    };
    assert!(visual.debug_bounds("clear-search").is_none());
    search(&workspace, &mut visual, "beta");
    assert_eq!(left(&visual).1, 1);
    click(&mut visual, "clear-search");
    assert_eq!(left(&visual), (String::new(), 2));

    search(&workspace, &mut visual, "beta");
    assert!(visual.debug_bounds("rail-search-on").is_none());
    click(&mut visual, "sidebar-toggle");
    assert!(visual.debug_bounds("rail-search-on").is_some());
    click(&mut visual, "sidebar-search");
    click(&mut visual, "clear-search");
    assert_eq!(left(&visual), (String::new(), 2));

    // Cleared in a flyout, it does not come back as that closes.
    search(&workspace, &mut visual, "beta");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_peek(shell::portrait::Peek::Pinned, cx);
            this.clear_search(window, cx);
            this.close_peek(window, cx);
        })
    });
    assert_eq!(left(&visual).0, "");
}
