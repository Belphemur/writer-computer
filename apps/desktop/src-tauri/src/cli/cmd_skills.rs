//! `skills:sync`: install or update the Writer-managed agent skills of the
//! vault, and `skills:bundle`: where the session bundle is (`SPECs/managed-vault-skills-spec.md`).

use super::args::Args;
use super::registry::CommandSpec;
use super::{CliError, Ctx};
use crate::managed_skills::{self, Action, Mode};

pub fn skills_sync(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    // The vault install is opt-in (ADR 2026-12-01): Writer's chats get the skills from the bundle.
    // Same wording as a feature that is off (`cli::feature_off`).
    let on = ctx
        .env
        .data_dir()
        .is_ok_and(|dir| managed_skills::install_on(&dir));
    if !on {
        return Err(CliError::fail(format!(
            "skills:sync: installing Writer's skills in the vault is turned off ({}); {}",
            managed_skills::SETTING_KEY,
            ctx.env.host.turn_on("it", "Agent")
        )));
    }
    let mode = if args.flag("check") {
        Mode::Check
    } else {
        Mode::Apply
    };
    // A feature that is off keeps its skills as they are (`features::held_skills`).
    let held = match ctx.env.data_dir() {
        Ok(dir) => crate::features::held_skills(|m| crate::features::cli_enabled(&dir, &m.id)),
        Err(_) => Vec::new(),
    };
    let report = managed_skills::sync_except(ctx.root()?, mode, &held).map_err(CliError::fail)?;
    let mut out = String::new();
    let mut errors = Vec::new();
    for o in &report.outcomes {
        out.push_str(&format!("{}\t{}", o.dir, o.action.as_str()));
        if !o.detail.is_empty() {
            out.push_str(&format!("\t{}", o.detail));
        }
        out.push('\n');
        match o.action {
            Action::Error => errors.push(format!("{}: {}", o.dir, o.detail)),
            a if a.is_problem() => ctx.warn(format!("{}: {}", o.dir, o.detail)),
            _ => {}
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(CliError::fail(errors.join("; ")))
    }
}

/// `skills:bundle`: where Writer keeps the skill bundle every agent chat is handed (ADR
/// 2026-12-01), and its stamp. Reads only: the app writes the bundle (it alone knows which
/// features are live), so a CLI that wrote it too could disagree with it.
pub fn skills_bundle(ctx: &Ctx, _: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let dir = ctx.env.data_dir()?;
    let (Some(bundle), Some(stamp)) = (
        managed_skills::Bundle::open(&dir),
        managed_skills::read_bundle_stamp(&dir),
    ) else {
        return Err(CliError::fail(
            "there is no skill bundle yet: open Writer once, it writes the bundle at startup",
        ));
    };
    Ok(format!(
        "{}\nversion\t{}\nfingerprint\t{}\nskills\t{}\n",
        bundle.path().display(),
        stamp.version,
        stamp.fingerprint,
        stamp.skills.join(" ")
    ))
}
