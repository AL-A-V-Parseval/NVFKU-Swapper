//! Shared route-plan wire types. Plans describe proposed changes; they do not apply them.
use serde::{ser::SerializeStruct, Serialize, Serializer};
use std::{fmt::Write, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Ok,
    Warning,
    Blocker,
}

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub severity: Severity,
    pub detail: String,
    pub fix: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionKind {
    Copy,
    Write,
    Delete,
    Mkdir,
    Note,
    LaunchOption,
    Fetch,
}

#[derive(Debug, Serialize)]
pub struct Action {
    pub kind: ActionKind,
    pub destination: String,
    pub source: Option<String>,
    pub reason: String,
    pub optional: bool,
}

#[derive(Debug, Serialize)]
pub struct Missing {
    pub what: String,
    pub why: String,
    pub how_to_get: String,
    pub blocking: bool,
}

#[derive(Debug, Default)]
pub struct RoutePlan {
    pub route: String,
    pub title: String,
    pub game: String,
    pub game_dir: PathBuf,
    pub summary: String,
    pub detail: String,
    pub checks: Vec<Check>,
    pub actions: Vec<Action>,
    pub missing: Vec<Missing>,
    pub launch_options: Option<String>,
    pub launch_options_note: Option<String>,
    pub steam_running: bool,
    pub prerequisite: Option<Box<RoutePlan>>,
    pub manual_steps: Vec<String>,
    pub read_only: bool,
}

impl RoutePlan {
    pub fn viable(&self) -> bool {
        !self.missing.iter().any(|item| item.blocking)
            && !self
                .checks
                .iter()
                .any(|check| check.severity == Severity::Blocker)
    }

    pub fn render(&self) -> String {
        let verdict = if self.viable() { "READY" } else { "BLOCKED" };
        let read_only = if self.read_only { " (read-only)" } else { "" };
        let mut out = format!(
            "=== {} [{}] - {verdict}{read_only}\n    game: {}\n    dir:  {}\n    {}\n  checks:",
            self.title,
            self.route,
            self.game,
            self.game_dir.display(),
            self.summary
        );
        for check in &self.checks {
            let mark = match check.severity {
                Severity::Ok => "ok  ",
                Severity::Warning => "warn",
                Severity::Blocker => "FAIL",
            };
            write!(out, "\n    [{mark}] {}: {}", check.name, check.detail).unwrap();
            if let Some(fix) = check
                .fix
                .as_deref()
                .filter(|fix| !fix.is_empty() && check.severity != Severity::Ok)
            {
                write!(out, "\n           fix: {fix}").unwrap();
            }
        }
        if !self.actions.is_empty() {
            out.push_str("\n  actions:");
        }
        for action in &self.actions {
            let verb = match action.kind {
                ActionKind::Copy => "copy",
                ActionKind::Write => "write",
                ActionKind::Delete => "delete",
                ActionKind::Mkdir => "mkdir",
                ActionKind::Note => "note",
                ActionKind::LaunchOption => "launch",
                ActionKind::Fetch => "fetch",
            };
            write!(out, "\n    {verb:<6} ").unwrap();
            if let Some(source) = action.source.as_deref().filter(|source| {
                !source.is_empty()
                    && !matches!(
                        action.kind,
                        ActionKind::LaunchOption | ActionKind::Note | ActionKind::Fetch
                    )
            }) {
                write!(out, " <- {source} -> ").unwrap();
            }
            out.push_str(&action.destination);
            if action.optional {
                out.push_str(" (optional)");
            }
            if !action.reason.is_empty() {
                write!(out, "   # {}", action.reason).unwrap();
            }
        }
        if !self.missing.is_empty() {
            out.push_str("\n  missing files (must be supplied by you):");
        }
        for item in &self.missing {
            let flag = if item.blocking {
                "required"
            } else {
                "optional"
            };
            write!(
                out,
                "\n    - {} ({flag})\n        why: {}\n        get: {}",
                item.what, item.why, item.how_to_get
            )
            .unwrap();
        }
        if let Some(options) = self.launch_options.as_deref().filter(|v| !v.is_empty()) {
            write!(out, "\n  steam launch options:\n    {options}").unwrap();
            if let Some(note) = self
                .launch_options_note
                .as_deref()
                .filter(|v| !v.is_empty())
            {
                write!(out, "\n    note: {note}").unwrap();
            }
        }
        if !self.manual_steps.is_empty() {
            out.push_str("\n  manual steps:");
        }
        for step in &self.manual_steps {
            write!(out, "\n    - {step}").unwrap();
        }
        out
    }
}

impl Serialize for RoutePlan {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut wire = serializer.serialize_struct("RoutePlan", 15)?;
        wire.serialize_field("route", &self.route)?;
        wire.serialize_field("title", &self.title)?;
        wire.serialize_field("game", &self.game)?;
        wire.serialize_field("game_dir", &self.game_dir)?;
        wire.serialize_field("summary", &self.summary)?;
        wire.serialize_field("detail", &self.detail)?;
        wire.serialize_field("viable", &self.viable())?;
        wire.serialize_field("read_only", &self.read_only)?;
        wire.serialize_field("checks", &self.checks)?;
        wire.serialize_field("actions", &self.actions)?;
        wire.serialize_field("missing", &self.missing)?;
        wire.serialize_field("launch_options", &self.launch_options)?;
        wire.serialize_field("steam_running", &self.steam_running)?;
        wire.serialize_field("prerequisite", &self.prerequisite)?;
        wire.serialize_field("manual_steps", &self.manual_steps)?;
        wire.end()
    }
}

#[derive(Debug, Default, Serialize)]
pub struct InstallResult {
    pub route: String,
    pub game: String,
    pub game_dir: PathBuf,
    pub journal_id: Option<String>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    pub verified: Vec<String>,
    pub manual_steps: Vec<String>,
    pub launch_options: Option<String>,
}
