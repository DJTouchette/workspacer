use super::*;

const NOW: i64 = 1_800_000_000_000;

fn age(id: &str, days: i64) -> Age {
    Age {
        session_id: id.into(),
        first_at: NOW - 400 * DAY_MS,
        last_at: NOW - days * DAY_MS,
        saved_at: NOW - 400 * DAY_MS,
        restored_at: None,
        untrimmed: true,
    }
}

fn keep(days: u32) -> Policy {
    Policy {
        keep_days: Some(days),
        ..Policy::default()
    }
}

/// What the user agreed to `days` ago.
fn agreed(policy: Policy, days: i64) -> Settings {
    Settings {
        passed: Passed::all_of(&policy, NOW - days * DAY_MS),
        agreed: policy,
        trims_from: 0,
        backed_up_at: 0,
    }
}

fn names(due: &[Due]) -> Vec<&str> {
    due.iter().map(|due| due.session.as_str()).collect()
}

fn plan_of(ages: &[Age], settings: &Settings, steady: bool) -> Plan {
    let history = HashMap::new();
    let facts = Facts {
        ages,
        history: &history,
        now: NOW,
    };
    plan(&facts, &settings.agreed, settings, steady, |_| false)
}

#[test]
fn nothing_expires_until_the_user_sets_a_number() {
    let ages: Vec<Age> = (0..50).map(|n| age(&format!("s{n}"), 50 * n)).collect();
    let plan = plan_of(&ages, &agreed(Policy::default(), 0), true);
    assert!(plan.expire.is_empty());
    assert_eq!(plan.trim.len(), 48, "their tool output goes after 90 days");
    let forever = Policy {
        tool_output_days: None,
        ..Policy::default()
    };
    assert_eq!(plan_of(&ages, &agreed(forever, 0), true), Plan::default());
}

#[test]
fn the_last_activity_counts_and_times_that_are_not_known_keep_a_chat() {
    let mut ages = vec![age("old", 31), age("young", 29)];
    let odd = [
        ("no time", 0, None),
        ("ahead", NOW + DAY_MS, None),
        ("back from a backup", NOW - 99 * DAY_MS, Some(NOW - DAY_MS)),
        ("back ahead", NOW - 99 * DAY_MS, Some(NOW + DAY_MS)),
    ];
    ages.extend(odd.map(|(id, last_at, restored_at)| Age {
        last_at,
        restored_at,
        ..age(id, 0)
    }));
    ages.push(Age {
        first_at: 0,
        ..age("begun never", 99)
    });
    ages.extend([age("in History", 99), age("unknown in History", 99)]);
    let history = HashMap::from([
        ("in History".to_owned(), NOW - DAY_MS),
        ("unknown in History".to_owned(), 0),
    ]);
    let facts = Facts {
        ages: &ages,
        history: &history,
        now: NOW,
    };
    assert_eq!(names(&due(&facts, &keep(30)).0), ["old"]);
}

#[test]
fn what_the_user_was_told_goes_at_once_and_the_rest_when_the_clock_is_steady() {
    let mut ages = vec![age("told", 40), age("since", 31)];
    ages.extend((0..10).map(|n| age(&format!("young {n}"), 1)));
    let settings = agreed(keep(30), 5);
    assert_eq!(names(&plan_of(&ages, &settings, false).expire), ["told"]);
    let steady = plan_of(&ages, &settings, true);
    assert_eq!(names(&steady.expire), ["told", "since"]);
    assert_eq!(steady.held, Held::default());
}

#[test]
fn a_clock_that_jumped_deletes_nothing() {
    // It was right when the user agreed, and is a year ahead since.
    let settings = agreed(keep(30), 365);
    let ages: Vec<Age> = (0..100)
        .map(|n| age(&format!("s{n}"), 365 + n % 20))
        .collect();
    for steady in [false, true] {
        let plan = plan_of(&ages, &settings, steady);
        assert!(plan.expire.is_empty() && plan.trim.is_empty());
        assert_eq!(plan.held.chats, 100);
    }
    // Nor does it take the only chats there are, few as they may be.
    let plan = plan_of(&ages[..2], &settings, true);
    assert_eq!((plan.expire.len(), plan.held.chats), (0, 2));
}

#[test]
fn of_a_chat_that_was_imported_since_nobody_was_told() {
    let imported = |n| Age {
        saved_at: NOW - DAY_MS,
        ..age(&format!("imported {n}"), 300)
    };
    let mut ages = vec![age("told", 99)];
    ages.extend((0..40).map(imported));
    ages.extend((0..10).map(|n| age(&format!("young {n}"), 1)));
    let plan = plan_of(&ages, &agreed(keep(30), 2), true);
    assert_eq!(names(&plan.expire), ["told"]);
    assert_eq!(plan.held.chats, 40);
    // All earlier chats are imported after the update that brings this.
    let mut settings = Settings::first(&ages, NOW - 2 * DAY_MS);
    settings.trims_from = NOW;
    assert_eq!(plan_of(&ages, &settings, true).trim.len(), 41);
}

#[test]
fn the_clock_is_steady_once_it_ran_evenly_for_a_while() {
    let keeper = Keeper::default();
    let begun = Instant::now();
    let at = |minutes: u64| begun + Duration::from_secs(60 * minutes);
    let wall = |minutes: i64| NOW + 60_000 * minutes;
    for n in 0..15 {
        assert!(!keeper.tick_at(at(n), wall(n as i64)), "minute {n}");
    }
    assert!(keeper.tick_at(at(15), wall(15)));
    assert!(!keeper.tick_at(at(16), wall(16) + 30 * DAY_MS), "it jumped");
    assert!(!keeper.tick_at(at(30), wall(30) + 30 * DAY_MS));
    assert!(keeper.tick_at(at(31), wall(31) + 30 * DAY_MS));
    assert!(!keeper.tick_at(at(32), wall(32)), "and back");
}

#[test]
fn an_edited_file_makes_it_longer_but_never_shorter() {
    let (month, year) = (keep(30), keep(365));
    assert_eq!(in_force(&month, &year), year);
    assert_eq!(in_force(&year, &month), year);
    assert_eq!(in_force(&Policy::default(), &month), Policy::default());
    assert_eq!(in_force(&month, &Policy::default()), Policy::default());
    let saved = Policy {
        backup_to: Some("/backups".into()),
        ..month.clone()
    };
    assert_eq!(in_force(&month, &saved), saved, "a backup is not left out");

    let mut settings = agreed(month.clone(), 0);
    settings.lengthen(&year, &month, NOW);
    assert_eq!(settings.agreed, year);
    assert_eq!(settings.passed.chats, NOW - 365 * DAY_MS);
    // Shorter again in the file: still what it was.
    assert_eq!(in_force(&month, &settings.agreed), year);
    // What the user agreed to meanwhile stays.
    let mut settings = agreed(keep(7), 0);
    settings.lengthen(&year, &month, NOW);
    assert_eq!(settings.agreed, keep(7));
}

#[test]
fn the_first_tool_output_goes_a_week_after_the_update() {
    let ages = [age("old", 200), age("young", 1)];
    let mut settings = Settings::first(&ages, NOW);
    assert_eq!(settings.trims_from, NOW + 7 * DAY_MS);
    assert!(plan_of(&ages, &settings, true).trim.is_empty());
    settings.trims_from = NOW;
    assert_eq!(names(&plan_of(&ages, &settings, true).trim), ["old"]);

    // The first start comes with a clock that is ahead.
    let ages: Vec<Age> = (0..9).map(|n| age(&format!("s{n}"), 300 + n)).collect();
    let mut settings = Settings::first(&ages, NOW);
    settings.trims_from = NOW;
    assert_eq!(plan_of(&ages, &settings, true).held.tool_outputs, 9);
}

#[test]
fn only_what_gets_shorter_is_agreed_to_go() {
    let ages = [age("old", 200), age("young", 1)];
    let first = Settings::first(&ages, NOW);
    let mut settings = first.clone();
    let folder = Policy {
        backup_to: Some("/backups".into()),
        ..Policy::default()
    };
    settings.agree(folder.clone(), Held::default(), NOW);
    assert_eq!(
        (settings.trims_from, settings.passed),
        (first.trims_from, first.passed)
    );
    settings.agree(keep(30), Held::default(), NOW);
    assert_eq!(settings.passed.chats, NOW - 30 * DAY_MS);
    assert_eq!(
        settings.trims_from, first.trims_from,
        "that is another choice"
    );
    settings.agree(keep(60), Held::default(), NOW);
    assert_eq!(settings.passed.chats, NOW - 60 * DAY_MS);
    let week = Policy {
        tool_output_days: Some(7),
        ..folder
    };
    settings.agree(week, Held::default(), NOW);
    assert_eq!(settings.trims_from, NOW);
    // What was held, the same period says nothing about.
    let mut settings = agreed(keep(30), 300);
    settings.agree(keep(30), Held::default(), NOW);
    assert_eq!(settings.passed.chats, NOW - 330 * DAY_MS);
    let held = Held {
        chats: 3,
        tool_outputs: 0,
    };
    settings.agree(keep(30), held, NOW);
    assert_eq!(settings.passed.chats, NOW - 30 * DAY_MS);
}

#[test]
fn who_is_wanted_stays() {
    let ages = [age("a", 99), age("b", 99), age("c", 1)];
    let (history, settings) = (HashMap::new(), agreed(keep(30), 0));
    let facts = Facts {
        ages: &ages,
        history: &history,
        now: NOW,
    };
    let plan = plan(&facts, &settings.agreed, &settings, true, |id| id == "a");
    assert_eq!(names(&plan.expire), ["b"]);
    // All that nobody wants, and nobody was told: that may be the clock.
    let sudden = |wanted: &'static str| {
        let settings = agreed(keep(30), 300);
        super::plan(&facts, &settings.agreed, &settings, true, |id| id == wanted)
    };
    assert_eq!(sudden("c").held.chats, 2);
    assert_eq!(sudden("a").held.chats, 0);
}

#[test]
fn periods_and_folders_are_checked() {
    for policy in [
        keep(0),
        keep(MOST_DAYS + 1),
        Policy {
            backup_to: Some("backups".into()),
            ..Policy::default()
        },
    ] {
        assert!(policy.check().is_err(), "{policy:?}");
    }
    assert!(keep(1).check().is_ok() && keep(MOST_DAYS).check().is_ok());
    assert!(cutoff(Some(MOST_DAYS), NOW) < 0 || cutoff(Some(MOST_DAYS), NOW) == 0);
}
