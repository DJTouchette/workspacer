//! What a session's menu offers: native's right-click menu and the phone's
//! long-press sheet.

/// Do later's choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaterPreset {
    /// An hour from now.
    Hour,
    /// 18:00 today; not offered once it has passed.
    Evening,
    /// 09:00 tomorrow.
    Tomorrow,
    /// 09:00 next Monday: the Monday after today, so on a Sunday it is
    /// tomorrow and on a Monday a week ahead.
    NextWeek,
    /// Until brought back by hand.
    Open,
}

impl LaterPreset {
    /// Every choice, in the order offered.
    pub const ALL: [Self; 5] = [
        Self::Hour,
        Self::Evening,
        Self::Tomorrow,
        Self::NextWeek,
        Self::Open,
    ];

    /// What the choice says by itself.
    pub fn label(self) -> &'static str {
        match self {
            Self::Hour => "In 1 hour",
            Self::Evening => "This evening",
            Self::Tomorrow => "Tomorrow",
            Self::NextWeek => "Next week",
            Self::Open => "Until I bring it back",
        }
    }
}

/// One menu row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// Show its chat.
    Open,
    /// Show its chat next to the one in use.
    Beside,
    /// Move its conversation to a window of its own.
    OwnWindow,
    /// Give it another name.
    Rename,
    /// Interrupt its turn.
    Stop,
    /// Start it again where it stopped.
    Resume,
    /// Start another agent in its folder.
    NewHere,
    /// Go on with its work on a linked machine.
    ContinueThere,
    /// Go on here with the work of a linked machine's session.
    ContinueHere,
    /// List only its project.
    FilterProject,
    /// Copy its folder.
    CopyFolder,
    /// Copy its id.
    CopyId,
    /// Open its folder in this computer's file manager.
    ShowFolder,
    /// Keep its lineage at the top.
    Pin,
    /// Let its lineage go back to its section.
    Unpin,
    /// One place up among the pins.
    MoveUp,
    /// One place down among the pins.
    MoveDown,
    /// Set its lineage aside until a time.
    Later(LaterPreset),
    /// Hide its lineage without ending its agent.
    Done,
    /// End a Later or a Done.
    BringBack,
    /// Hide a finished child.
    Clear,
    /// End its agent and hide it.
    Archive,
    /// Bring it back from the archive.
    Restore,
}

impl Item {
    /// Every row a menu can offer.
    pub const ALL: [Self; 27] = [
        Self::Open,
        Self::Beside,
        Self::OwnWindow,
        Self::Rename,
        Self::Stop,
        Self::Resume,
        Self::NewHere,
        Self::ContinueThere,
        Self::ContinueHere,
        Self::FilterProject,
        Self::CopyFolder,
        Self::CopyId,
        Self::ShowFolder,
        Self::Pin,
        Self::Unpin,
        Self::MoveUp,
        Self::MoveDown,
        Self::Later(LaterPreset::Hour),
        Self::Later(LaterPreset::Evening),
        Self::Later(LaterPreset::Tomorrow),
        Self::Later(LaterPreset::NextWeek),
        Self::Later(LaterPreset::Open),
        Self::Done,
        Self::BringBack,
        Self::Clear,
        Self::Archive,
        Self::Restore,
    ];

    /// What the row says.
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Beside => "Open beside",
            Self::OwnWindow => "Open in its own window",
            Self::Rename => "Rename…",
            Self::Stop => "Stop current turn",
            Self::Resume => "Resume…",
            Self::NewHere => "New session in this folder",
            Self::ContinueThere => "Continue on another machine…",
            Self::ContinueHere => "Continue on this computer…",
            Self::FilterProject => "Show only this project",
            Self::CopyFolder => "Copy folder path",
            Self::CopyId => "Copy session ID",
            Self::ShowFolder => "Show folder",
            Self::Pin => "Pin",
            Self::Unpin => "Unpin",
            Self::MoveUp => "Move up",
            Self::MoveDown => "Move down",
            Self::Later(LaterPreset::Hour) => "Do later · in 1 hour",
            Self::Later(LaterPreset::Evening) => "Do later · this evening",
            Self::Later(LaterPreset::Tomorrow) => "Do later · tomorrow",
            Self::Later(LaterPreset::NextWeek) => "Do later · next week",
            Self::Later(LaterPreset::Open) => "Do later · until I bring it back",
            Self::Done => "Mark done",
            Self::BringBack => "Bring back",
            Self::Clear => "Clear from sidebar",
            Self::Archive => "Archive",
            Self::Restore => "Restore from archive",
        }
    }

    /// Its id on the wire.
    pub fn id(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Beside => "beside",
            Self::OwnWindow => "own-window",
            Self::Rename => "rename",
            Self::Stop => "stop",
            Self::Resume => "resume",
            Self::NewHere => "new-here",
            Self::ContinueThere => "continue-there",
            Self::ContinueHere => "continue-here",
            Self::FilterProject => "filter-project",
            Self::CopyFolder => "copy-folder",
            Self::CopyId => "copy-id",
            Self::ShowFolder => "show-folder",
            Self::Pin => "pin",
            Self::Unpin => "unpin",
            Self::MoveUp => "move-up",
            Self::MoveDown => "move-down",
            Self::Later(LaterPreset::Hour) => "later-hour",
            Self::Later(LaterPreset::Evening) => "later-evening",
            Self::Later(LaterPreset::Tomorrow) => "later-tomorrow",
            Self::Later(LaterPreset::NextWeek) => "later-next-week",
            Self::Later(LaterPreset::Open) => "later-open",
            Self::Done => "done",
            Self::BringBack => "bring-back",
            Self::Clear => "clear",
            Self::Archive => "archive",
            Self::Restore => "restore",
        }
    }

    /// Its lucide icon.
    pub fn icon(self) -> &'static str {
        match self {
            Self::Open => "arrow-right",
            Self::Beside => "panel-right",
            Self::OwnWindow => "external-link",
            Self::Rename => "replace",
            Self::Stop => "circle-x",
            Self::Resume => "redo",
            Self::NewHere => "plus",
            Self::ContinueThere => "arrow-right",
            Self::ContinueHere => "arrow-left",
            Self::FilterProject => "search",
            Self::CopyFolder | Self::CopyId => "copy",
            Self::ShowFolder => "folder-open",
            Self::Pin => "star",
            Self::Unpin => "star-off",
            Self::MoveUp => "chevron-up",
            Self::MoveDown => "chevron-down",
            Self::Later(_) => "calendar",
            Self::Done => "circle-check",
            Self::BringBack => "undo",
            Self::Clear => "eye-off",
            Self::Archive | Self::Restore => "inbox",
        }
    }

    /// It ends something, so it is drawn as a warning.
    pub fn danger(self) -> bool {
        matches!(self, Self::Archive | Self::Stop)
    }

    /// Rows sit in groups, a divider between: everyday actions, triage,
    /// then those that change or end something.
    pub fn group(self) -> u8 {
        match self {
            Self::Clear | Self::Archive | Self::Restore => 2,
            Self::Pin
            | Self::Unpin
            | Self::MoveUp
            | Self::MoveDown
            | Self::Later(_)
            | Self::Done
            | Self::BringBack => 1,
            _ => 0,
        }
    }
}

/// Where the session's lineage stands in the hub's triage document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriageFacts {
    /// The hub keeps no triage, or this session cannot use it here.
    #[default]
    Off,
    /// Shown in the Status view: only bringing a lineage back is offered.
    Status {
        /// Later or Done.
        set_aside: bool,
    },
    /// Shown in the Triage view.
    Triage {
        /// Among the pins.
        pinned: bool,
        /// First among the pins (no Move up).
        first: bool,
        /// Last among the pins (no Move down).
        last: bool,
        /// Set aside until a time.
        later: bool,
        /// Marked done.
        done: bool,
        /// Which Do later choices are offered now, in
        /// [`LaterPreset::ALL`]'s order (a time past or skipped is not).
        presets: [bool; 5],
    },
}

/// What the menu can do for a session, given where things stand.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    /// The hub can be reached.
    pub connected: bool,
    /// The fixture: nothing is sent.
    pub demo: bool,
    /// On a linked machine: its folder and archive are not this computer's.
    pub remote: bool,
    /// A linked machine's Lookout: read here, never controlled.
    pub read_only: bool,
    /// Mid-turn.
    pub working: bool,
    /// Over.
    pub stopped: bool,
    /// Its provider can resume it.
    pub resumable: bool,
    /// This window is pinned to one session by `--session`.
    pub pinned: bool,
    /// Hidden by the shared archive.
    pub archived: bool,
    /// A finished nested child, which the sidebar clears rather than archives.
    pub finished_child: bool,
    /// The client shows several chats at once, and this one is not among them.
    pub beside: bool,
    /// The client can give this chat a window, and it has none.
    pub own_window: bool,
    /// Its folder exists on this computer.
    pub folder_here: bool,
    /// Its row names a folder.
    pub has_folder: bool,
    /// The client can move it to a linked machine.
    pub continue_there: bool,
    /// The client can move it here, to the computer it is connected to.
    pub continue_here: bool,
    /// Where its lineage stands.
    pub triage: TriageFacts,
}

/// The rows offered, in order.
pub fn items(f: Facts) -> Vec<Item> {
    let live = f.connected && !f.demo;
    let mut rows = vec![Item::Open];
    if f.beside {
        rows.push(Item::Beside);
    }
    if f.own_window {
        rows.push(Item::OwnWindow);
    }
    let live = live && !f.read_only;
    if live {
        rows.push(Item::Rename);
    }
    if live && f.working {
        rows.push(Item::Stop);
    }
    if live && f.stopped && f.resumable && !f.remote && !f.pinned {
        rows.push(Item::Resume);
    }
    if f.has_folder {
        if live && !f.remote && !f.pinned {
            rows.push(Item::NewHere);
        }
        if live && f.continue_there {
            rows.push(Item::ContinueThere);
        }
        if live && f.continue_here {
            rows.push(Item::ContinueHere);
        }
        rows.push(Item::FilterProject);
        rows.push(Item::CopyFolder);
    }
    rows.push(Item::CopyId);
    if f.folder_here && !f.remote {
        rows.push(Item::ShowFolder);
    }
    match f.triage {
        TriageFacts::Off => {}
        TriageFacts::Status { set_aside } => {
            if set_aside {
                rows.push(Item::BringBack);
            }
        }
        TriageFacts::Triage {
            pinned,
            first,
            last,
            later,
            done,
            presets,
        } => {
            if pinned {
                rows.push(Item::Unpin);
                if !first {
                    rows.push(Item::MoveUp);
                }
                if !last {
                    rows.push(Item::MoveDown);
                }
            } else {
                rows.push(Item::Pin);
            }
            if later || done {
                rows.push(Item::BringBack);
            }
            if !later {
                rows.extend(
                    LaterPreset::ALL
                        .into_iter()
                        .zip(presets)
                        .filter(|(_, offered)| *offered)
                        .map(|(preset, _)| Item::Later(preset)),
                );
            }
            if !done {
                rows.push(Item::Done);
            }
        }
    }
    if f.finished_child {
        rows.push(Item::Clear);
    } else if live && !f.remote {
        rows.push(if f.archived {
            Item::Restore
        } else {
            Item::Archive
        });
    }
    rows
}
