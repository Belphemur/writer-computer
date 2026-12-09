//! The bundled skill sources. The files live under `src-tauri/skills/<name>/`
//! as reviewable Markdown and are compiled into the binary with `include_str!`
//! (no new dependency). Adding a skill or a reference file is one entry here;
//! `tests::bundle_matches_skills_directory` fails when this table and the
//! directory disagree.

/// Bump when any bundled file changes (`tests::bundle_fingerprint_is_current`
/// tells you the new fingerprint). The version orders installs: a vault whose
/// installed version is newer than this binary's is left alone.
pub const BUNDLE_VERSION: u32 = 58;

/// SHA-256 over every bundled file (see `mod.rs::bundle_fingerprint`). It exists
/// only to make a forgotten `BUNDLE_VERSION` bump a failing test.
#[cfg(test)]
pub const BUNDLE_FINGERPRINT: &str =
    "13b11966ce1370316b5c2bc2d4fbfe9d15f4f30c1a707249bf37952b01da011c";

pub struct BundledFile {
    /// Path inside the skill directory, forward slashes.
    pub rel: &'static str,
    pub content: &'static str,
}

pub struct BundledSkill {
    /// Directory name and the `name:` of its `SKILL.md`.
    pub name: &'static str,
    /// The skill teaches vault queries (properties, tags, links): the project block of a chat's
    /// instructions names it, through the backend's `SkillsAdapter::skill_name`, when the bundle
    /// holds it. Declared by the skill's owner, core or feature.
    pub query: bool,
    /// The skill documents the shell route of Writer's tools (`writer …` commands); a backend
    /// with its own MCP route can leave it out (ADR 2026-12-01, addendum 2026-12-08). The owner
    /// of the skill declares it; no skill text is duplicated to say so.
    pub cli_route: bool,
    /// `SKILL.md` first, then references.
    pub files: &'static [BundledFile],
}

/// Every bundled skill: the core table below followed by the ones features contribute
/// (`features::Feature::skills`). The sync, the prompt and the fingerprint read this.
pub fn all() -> impl Iterator<Item = &'static BundledSkill> {
    SKILLS.iter().chain(crate::features::skills())
}

macro_rules! file {
    ($skill:literal, $rel:literal) => {
        BundledFile {
            rel: $rel,
            content: include_str!(concat!("../../skills/", $skill, "/", $rel)),
        }
    };
}

pub static SKILLS: &[BundledSkill] = &[
    BundledSkill {
        name: "writer-cli",
        query: false,
        cli_route: true,
        files: &[
            file!("writer-cli", "SKILL.md"),
            file!("writer-cli", "references/commands.md"),
        ],
    },
    BundledSkill {
        name: "writer-search",
        query: true,
        cli_route: true,
        files: &[file!("writer-search", "SKILL.md")],
    },
];
