use nvfku::{
    plan::{Action, ActionKind, Check, Missing, RoutePlan, Severity},
    steamconfig,
};
use std::fs;

#[test]
fn route_plan_preserves_nested_contract_and_derives_viability() {
    let mut plan = RoutePlan {
        route: "a1".into(),
        title: "A1".into(),
        game: "游戏".into(),
        game_dir: "/fixture/game".into(),
        launch_options_note: Some("only for terminal".into()),
        launch_options: Some("X %command%".into()),
        ..RoutePlan::default()
    };
    plan.checks.push(Check {
        name: "API".into(),
        severity: Severity::Warning,
        detail: "detected".into(),
        fix: None,
    });
    plan.actions.push(Action {
        kind: ActionKind::LaunchOption,
        destination: "X %command%".into(),
        source: None,
        reason: String::new(),
        optional: false,
    });
    plan.prerequisite = Some(Box::new(RoutePlan {
        route: "reshade".into(),
        ..RoutePlan::default()
    }));
    let wire = serde_json::to_value(&plan).unwrap();
    assert_eq!(wire.as_object().unwrap().len(), 15);
    assert_eq!(wire["game"], "游戏");
    assert_eq!(wire["viable"], true);
    assert_eq!(wire["checks"][0]["severity"], "warning");
    assert_eq!(wire["actions"][0]["kind"], "launch-option");
    assert_eq!(wire["prerequisite"]["route"], "reshade");
    assert!(wire.get("launch_options_note").is_none());
    assert!(plan.render().contains("note: only for terminal"));
    plan.missing.push(Missing {
        what: "component".into(),
        why: "needed".into(),
        how_to_get: "upstream".into(),
        blocking: true,
    });
    assert_eq!(serde_json::to_value(&plan).unwrap()["viable"], false);
    plan.missing[0].blocking = false;
    plan.checks[0].severity = Severity::Blocker;
    assert!(!plan.viable());
}

#[test]
fn steam_preflight_detects_clients_without_matching_command_arguments() {
    let proc = tempfile::tempdir().unwrap();
    for (pid, cmd) in [
        ("11", &b"/steam/ubuntu12_32/steam\0-launch\0"[..]),
        ("10", b"/bin/steam.sh\0"),
        ("12", b"/usr/bin/grep\0/steam/ubuntu12_64/steam\0"),
        ("13", b""),
        ("not-a-pid", b"steam.sh\0"),
    ] {
        let dir = proc.path().join(pid);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("cmdline"), cmd).unwrap();
    }
    assert_eq!(
        steamconfig::running_steam_processes(proc.path()).unwrap(),
        [10, 11]
    );
    assert!(steamconfig::running_steam_processes(&proc.path().join("missing")).is_err());
}

#[test]
fn launch_options_are_scoped_and_ambiguous_accounts_and_keys_refuse() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("userdata/41/config/localconfig.vdf");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let body = r#""UserLocalConfigStore" { "Software" { "Valve" { "Steam" {
        "apps" { "42" { "Cloud" { "LaunchOptions" "irrelevant" } "LaunchOptions" "A {\"quote\"} %command%" } }
    } } } "friends" { "42" { "LaunchOptions" "must not use" } } }"#;
    fs::write(&file, body).unwrap();
    assert_eq!(steamconfig::config_file(root.path()).unwrap(), file);
    let proc = tempfile::tempdir().unwrap();
    let state = steamconfig::inspect(root.path(), proc.path(), "42").unwrap();
    assert!(!state.running());
    assert_eq!(state.config.as_deref(), Some(file.as_path()));
    assert_eq!(state.current.as_deref(), Some("A {\"quote\"} %command%"));
    assert!(state.config_error.is_none());
    assert!(steamconfig::inspect(root.path(), &proc.path().join("missing"), "42").is_err());
    assert_eq!(
        steamconfig::read_launch_options(body, "42")
            .unwrap()
            .as_deref(),
        Some("A {\"quote\"} %command%")
    );
    assert_eq!(steamconfig::read_launch_options(body, "43").unwrap(), None);
    let edited =
        steamconfig::edit_launch_options(body, "42", Some(r#"路径\tool "quoted" %command%"#))
            .unwrap();
    let expected = body.replace(
        r#""A {\"quote\"} %command%""#,
        r#""路径\\tool \"quoted\" %command%""#,
    );
    assert_eq!(edited, expected);
    let removed = steamconfig::edit_launch_options(&edited, "42", None).unwrap();
    assert_eq!(
        steamconfig::read_launch_options(&removed, "42").unwrap(),
        None
    );
    assert!(removed.contains(r#""LaunchOptions" "irrelevant""#));
    assert!(removed.contains(r#""LaunchOptions" "must not use""#));
    assert!(steamconfig::edit_launch_options(body, "43", Some("value")).is_err());
    assert!(steamconfig::edit_launch_options(body, "42", Some("bad\nvalue")).is_err());
    let inserted = steamconfig::edit_launch_options(&removed, "42", Some("new")).unwrap();
    assert_eq!(
        steamconfig::read_launch_options(&inserted, "42")
            .unwrap()
            .as_deref(),
        Some("new")
    );
    assert!(steamconfig::read_launch_options(
        &body.replace(
            "\"Cloud\" { \"LaunchOptions\" \"irrelevant\" }",
            "\"launchoptions\" \"ambiguous\""
        ),
        "42"
    )
    .is_err());
    assert!(steamconfig::read_launch_options(&body[..body.len() - 1], "42").is_err());
    let multiline = "\u{feff}UserLocalConfigStore { Software { Valve { Steam { apps {\r\n\t42\r\n\t{\r\n\t\t// preserve this comment\r\n\t}\r\n} } } } }\r\n";
    let edited = steamconfig::edit_launch_options(multiline, "42", Some(" %command% ")).unwrap();
    assert_eq!(
        edited,
        multiline.replace(
            "\t{\r\n",
            "\t{\r\n\t\t\"LaunchOptions\"\t\t\" %command% \"\r\n"
        )
    );
    let second = root.path().join("userdata/52/config/localconfig.vdf");
    fs::create_dir_all(second.parent().unwrap()).unwrap();
    fs::write(second, body).unwrap();
    assert!(steamconfig::config_file(root.path())
        .unwrap_err()
        .to_string()
        .contains("41, 52"));
}
