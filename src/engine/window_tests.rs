use super::{
    ItemAction, SearchItem, app_search,
    apps::{DesktopApp, parse_desktop},
    windows::{self, Activation, Client},
};
use nucleo_matcher::{
    Config, Matcher,
    pattern::{CaseMatching, Normalization, Pattern},
};
use std::path::Path;

fn app(id: &str, name: &str, class: &str, exec: &str) -> DesktopApp {
    let data = format!("[Desktop Entry]\nName={name}\nExec={exec}\nStartupWMClass={class}");
    parse_desktop(&data, Path::new(id), id).unwrap()
}

fn clients(json: &str) -> Vec<Client> {
    windows::switchable(serde_json::from_str(json).unwrap())
}

fn search(query: &str, apps: &[DesktopApp], clients: &[Client]) -> Vec<SearchItem> {
    let pat = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut rows = app_search::search(
        apps,
        clients,
        query,
        Some(&pat),
        &mut Matcher::new(Config::DEFAULT),
        |_| 180.0,
        0.0,
    );
    rows.sort_by(|a, b| b.score.total_cmp(&a.score));
    rows
}

#[test]
fn parses_clients_and_excludes_self_unmapped_hidden_and_bad_addresses() {
    let json = r#"[
        {"address":"0x12","class":"Code","initialClass":"code","pid":991,
         "title":"Project","initialTitle":"Editor","workspace":{"name":"work","id":3},
         "mapped":true,"hidden":false,"floating":true,"focusHistoryID":0},
        {"address":"0x2","class":"Spotlight-RS"},
        {"address":"0x3","initialClass":"spotlight-rs"},
        {"address":"0x4","mapped":false},
        {"address":"0x5","hidden":true},
        {"address":"0x6","pid":SELF},
        {"address":"0x0"},{"address":"0x2; bad"},{}
    ]"#
    .replace("SELF", &std::process::id().to_string());
    let rows = clients(&json);
    assert_eq!(rows.len(), 1);
    let c = &rows[0];
    assert_eq!(
        (c.class.as_str(), c.initial_class.as_str(), c.pid),
        ("Code", "code", 991)
    );
    assert_eq!((c.label(), c.initial_title.as_str()), ("Project", "Editor"));
    assert_eq!(c.location(), "Workspace work");
    assert!(serde_json::from_str::<Vec<Client>>("not json").is_err());
}

#[test]
fn focus_history_orders_across_workspaces_and_breaks_ties() {
    let rows = clients(
        r#"[
        {"address":"0x4","focusHistoryID":-1},
        {"address":"0x3","focusHistoryID":2,"workspace":{"id":2}},
        {"address":"0x1","focusHistoryID":2,"workspace":{"name":"special:minimized"},"hidden":true},
        {"address":"0x5","focusHistoryID":0,"workspace":{"id":4}},
        {"address":"0x2","focusHistoryID":2},
        {"address":"0x6"}
    ]"#,
    );
    assert_eq!(
        rows.iter().map(|c| c.address.as_str()).collect::<Vec<_>>(),
        ["0x5", "0x2", "0x3", "0x1", "0x4", "0x6"]
    );
    assert_eq!(rows[0].location(), "Workspace 4");
    assert_eq!(rows[3].location(), "Minimized");
}

#[test]
fn matches_ids_names_exec_and_classes() {
    for (id, name, wm, exec, class) in [
        (
            "unrelated.desktop",
            "Unrelated",
            "X-app",
            "wrapper",
            "x-App",
        ),
        (
            "org.mozilla.firefox.desktop",
            "Browser",
            "",
            "wrapper",
            "Firefox",
        ),
        (
            "firefox.desktop",
            "Browser",
            "",
            "wrapper",
            "org.mozilla.firefox",
        ),
        (
            "org.chromium.Chromium.desktop",
            "Browser",
            "",
            "wrapper",
            "chromium-browser",
        ),
        (
            "google-chrome.desktop",
            "Browser",
            "",
            "wrapper",
            "com.google.Chrome",
        ),
        (
            "com.mitchellh.ghostty.desktop",
            "Terminal",
            "",
            "wrapper",
            "Ghostty",
        ),
        (
            "terminal.desktop",
            "Terminal",
            "",
            "env MODE=x \"/usr/bin/foot\" %U",
            "FOOT",
        ),
        ("code.desktop", "Visual Studio Code", "", "wrapper", "Code"),
        (
            "lyra.desktop",
            "Lyra",
            "lyra",
            "\"/opt/lyra-desktop\" %U",
            "Lyra",
        ),
        (
            "other.desktop",
            "Passwords",
            "",
            "wrapper",
            "com.djdeveloperr.Passwords",
        ),
        (
            "other.desktop",
            "Activity Monitor",
            "",
            "wrapper",
            "ActivityMonitor",
        ),
        (
            "other.desktop",
            "Messages",
            "",
            "/bin/enclave-messages",
            "enclave-messages",
        ),
        (
            "dev.djdeveloperr.Cirrus.native.desktop",
            "Browser",
            "",
            "wrapper",
            "cirrus",
        ),
        (
            "other.desktop",
            "Cirrus",
            "",
            "wrapper",
            "dev.djdeveloperr.Cirrus.native",
        ),
    ] {
        let apps = [app(id, name, wm, exec)];
        let windows = clients(&format!(r#"[{{"address":"0x1","class":"{class}"}}]"#));
        assert_eq!(
            windows::group(&apps, &windows).by_app[0].len(),
            1,
            "{id}: {class}"
        );
    }
}

#[test]
fn initial_class_and_explicit_classes_beat_shared_executables() {
    let apps = [
        app("x.desktop", "X", "crx_id", "google-chrome --app-id=id"),
        app(
            "chrome.desktop",
            "Google Chrome",
            "google-chrome",
            "google-chrome",
        ),
        app("chromium.desktop", "Chromium", "chromium", "chromium"),
    ];
    let rows = clients(
        r#"[
        {"address":"0x1","class":"crx_id","initialClass":"Google-chrome"},
        {"address":"0x2","class":"other","initialClass":"google-chrome"},
        {"address":"0x3","class":"chromium"},
        {"address":"0x4","class":"chromium-helper","title":"Google Chrome"},
        {"address":"0x5","class":"Google-chrome","initialClass":"Google-chrome"}
    ]"#,
    );
    let groups = windows::group(&apps, &rows);
    assert_eq!(groups.by_app[0].len(), 1);
    assert_eq!(groups.by_app[0][0].address, "0x1");
    assert_eq!(groups.by_app[1].len(), 2);
    assert_eq!(groups.by_app[2].len(), 1);
    assert_eq!(groups.unmatched[0].address, "0x4");
}

#[test]
fn desktop_action_uses_new_window_and_never_private_window() {
    let text = r#"[Desktop Entry]
Name=Cirrus
Exec=cirrus %U
StartupWMClass=dev.djdeveloperr.Cirrus.native
Actions=new-window;new-private-window;
[Desktop Action new-window]
Name=New Window
Exec="/opt/Browser App/cirrus" --new-window %U
[Desktop Action new-private-window]
Name=New Private Window
Exec=cirrus --private-window"#;
    let app = parse_desktop(text, Path::new("browser.desktop"), "browser.desktop").unwrap();
    assert_eq!(app.name, "Cirrus");
    assert_eq!(app.exec, "cirrus %U");
    assert_eq!(
        app.new_window.unwrap(),
        ["/opt/Browser App/cirrus", "--new-window"]
    );
}

#[test]
fn one_window_has_one_row_and_is_searchable_by_title() {
    let apps = [app("foot.desktop", "Foot", "", "foot")];
    let live = clients(
        r#"[{"address":"0xf","class":"foot","title":"Build logs — Foot","workspace":{"id":5}}]"#,
    );
    let rows = search("foot", &apps, &live);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].hint, "Switch");
    assert!(rows[0].subtitle.contains("Workspace 5"));
    assert!(matches!(
        rows[0].action,
        ItemAction::App { running: true, .. }
    ));
    let title = search("build logs", &apps, &live);
    assert_eq!(title.len(), 1);
    assert!(matches!(title[0].action, ItemAction::Window { .. }));
    assert!(
        matches!(windows::select(&title[0].action, false, &apps, Some(&live)), Activation::Focus(c) if c.address=="0xf")
    );
    assert!(matches!(
        windows::select(&title[0].action, true, &apps, None),
        Activation::Launch(_, true)
    ));
}

#[test]
fn app_selects_mru_and_specific_title_selects_its_own_window() {
    let apps = [app("cirrus.desktop", "Cirrus", "", "cirrus")];
    let live = clients(
        r#"[
        {"address":"0x1","class":"Cirrus","title":"Docs — Cirrus","focusHistoryID":5},
        {"address":"0x2","class":"Cirrus","title":"News — Cirrus","focusHistoryID":1}
    ]"#,
    );
    let rows = search("cirrus", &apps, &live);
    assert_eq!(rows.len(), 3);
    assert!(matches!(
        rows[0].action,
        ItemAction::App { running: true, .. }
    ));
    assert!(
        matches!(windows::select(&rows[0].action, false, &apps, Some(&live)), Activation::Focus(c) if c.address == "0x2")
    );
    assert!(matches!(
        windows::select(&rows[0].action, true, &apps, Some(&live)),
        Activation::Launch(_, true)
    ));
    assert!(matches!(
        windows::select(&rows[0].action, false, &apps, None),
        Activation::Unavailable
    ));
    assert_eq!(rows[1].title, "News — Cirrus");
    let docs = search("docs", &apps, &live);
    assert_eq!(docs.len(), 1);
    assert!(
        matches!(windows::select(&docs[0].action, false, &apps, Some(&live)), Activation::Focus(c) if c.address == "0x1")
    );
    assert!(matches!(
        windows::select(&docs[0].action, false, &apps, Some(&[])),
        Activation::Unavailable
    ));
}

#[test]
fn fast_enter_rechecks_and_non_hyprland_launches_normally() {
    let apps = [app("lyra.desktop", "Lyra", "", "lyra")];
    let rows = search("lyra", &apps, &[]);
    let action = &rows[0].action;
    let live = clients(r#"[{"address":"0x1","class":"lyra"}]"#);
    assert!(matches!(
        windows::select(action, false, &apps, None),
        Activation::Launch(_, false)
    ));
    assert!(matches!(
        windows::select(action, false, &apps, Some(&[])),
        Activation::Launch(_, false)
    ));
    assert!(matches!(
        windows::select(action, false, &apps, Some(&live)),
        Activation::Focus(_)
    ));
}

#[test]
fn unmatched_window_supports_title_search_and_rejects_reused_address() {
    let live = clients(r#"[{"address":"0xa","pid":42,"initialTitle":"Résumé"}]"#);
    let rows = search("résumé", &[], &live);
    assert_eq!(rows.len(), 1);
    let replaced = clients(r#"[{"address":"0xa","pid":45}]"#);
    assert!(matches!(
        windows::select(&rows[0].action, false, &[], Some(&replaced)),
        Activation::Unavailable
    ));
}

#[test]
fn bare_app_wins_over_provider_but_a_space_opens_provider() {
    let apps = [app("cirrus.desktop", "Cirrus", "", "cirrus")];
    assert!(app_search::bare_app("CIRRUS", &apps));
    for query in ["cirrus ", "cirrus tabs", "c", ""] {
        assert!(!app_search::bare_app(query, &apps));
    }
}

#[test]
fn running_prefix_beats_incidental_title_and_identical_titles_are_distinct() {
    let apps = [app("foot.desktop", "Foot", "", "foot")];
    let live = clients(
        r#"[
        {"address":"0x1","class":"foot","title":"shell"},
        {"address":"0x2","class":"foot","title":"shell"},
        {"address":"0x3","class":"other","title":"Football"}
    ]"#,
    );
    let rows = search("foo", &apps, &live);
    assert_eq!(rows[0].title, "Foot");
    let shells = search("shell", &apps, &live);
    assert_eq!(shells.len(), 2);
    assert_ne!(shells[0].id, shells[1].id);
    assert_ne!(shells[0].subtitle, shells[1].subtitle);
    assert!(matches!(
        windows::select(&rows[0].action, false, &apps, Some(&[])),
        Activation::Unavailable
    ));
}
