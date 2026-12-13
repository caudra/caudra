use std::fmt::Write as _;
use std::path::Path;

use caudra_config::providers::ProvidersConfig;
use caudra_providers::endpoint_usage::endpoint_usage_provider;
use caudra_providers::format_tokens;
use caudra_storage::StateDir;
use caudra_storage::usage_merge::{UsageMerge, UsageMerged, undo_usage_merge};
use color_eyre::Result;
use color_eyre::eyre::{Context, bail};

use super::mobile::confirm;
use crate::cli::UsageAction;

const TABLE_WIDTH: usize = 26;
const COUNT_WIDTH: usize = 8;
const COST_WIDTH: usize = 12;
const PLANNED: &str = "Would move";
const MOVED: &str = "Moved";
const PUT_BACK: &str = "Put back";
const NOT_MERGED: &str = "Nothing was merged.";
const NOT_UNDONE: &str = "Nothing was put back.";
const NO_ACCOUNT_NOTE: &str = "only usage with no account recorded";

pub fn run(action: UsageAction) -> Result<()> {
    let state_dir = StateDir::resolve().context("resolve state directory")?;
    match action {
        UsageAction::Merge {
            from,
            into,
            model,
            before,
            dry_run,
            yes,
            json,
        } => merge(
            &state_dir,
            UsageMerge::new(from, into, model)?.recorded_before(before)?,
            dry_run,
            yes,
            json,
        ),
        UsageAction::Undo { backup, yes, force } => undo(&state_dir, &backup, yes, force),
    }
}

fn merge(
    state_dir: &StateDir,
    merge: UsageMerge,
    dry_run: bool,
    yes: bool,
    json: bool,
) -> Result<()> {
    let providers = ProvidersConfig::load();
    let merge = merge.with_endpoints_counted_under(state_dir, &|class, name| {
        endpoint_usage_provider(&providers, class, name)
    })?;
    if dry_run {
        return print(&merge.plan(state_dir)?, PLANNED, json);
    }
    if !yes {
        let plan = merge.plan(state_dir)?;
        eprint!("{}", render(&plan, PLANNED));
        if !confirm(false, &format!("Move {} rows?", plan.rows()))? {
            bail!(NOT_MERGED);
        }
    }
    print(&merge.run(state_dir)?, MOVED, json)
}

fn undo(state_dir: &StateDir, backup: &Path, yes: bool, force: bool) -> Result<()> {
    let question = format!("Put back the rows backed up in {}?", backup.display());
    if !confirm(yes, &question)? {
        bail!(NOT_UNDONE);
    }
    print(
        &undo_usage_merge(state_dir, backup, force)?,
        PUT_BACK,
        false,
    )
}

fn print(merged: &UsageMerged, verb: &str, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(merged)?);
    } else {
        print!("{}", render(merged, verb));
    }
    Ok(())
}

fn render(merged: &UsageMerged, verb: &str) -> String {
    let mut out = String::new();
    let notes: Vec<String> = merged
        .no_account
        .then(|| NO_ACCOUNT_NOTE.to_owned())
        .into_iter()
        .chain(
            merged
                .model
                .as_deref()
                .map(|model| format!("models matching {model}")),
        )
        .chain(
            merged
                .before
                .as_ref()
                .map(|before| format!("recorded before {before}")),
        )
        .collect();
    let scope = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join(", "))
    };
    let _ = writeln!(
        out,
        "{verb} from {} to {}{scope}:",
        merged.from, merged.into
    );
    let _ = writeln!(
        out,
        "{:TABLE_WIDTH$} {:>COUNT_WIDTH$} {:>COUNT_WIDTH$} {:>COST_WIDTH$} {:>COUNT_WIDTH$}",
        "Table", "Rows", "Tokens", "Cost", "Turns"
    );
    for table in &merged.tables {
        let _ = writeln!(
            out,
            "{:TABLE_WIDTH$} {:>COUNT_WIDTH$} {:>COUNT_WIDTH$} {:>COST_WIDTH$} {:>COUNT_WIDTH$}",
            table.table,
            table.rows,
            format_tokens(table.tokens),
            format!("${:.4}", table.cost),
            table.turns
        );
    }
    if let Some(backup) = &merged.backup {
        let name = backup.file_name().unwrap_or(backup.as_os_str());
        let _ = writeln!(
            out,
            "\nBackup: {}\nUndo with: caudra usage undo {}",
            backup.display(),
            Path::new(name).display()
        );
    }
    out
}
