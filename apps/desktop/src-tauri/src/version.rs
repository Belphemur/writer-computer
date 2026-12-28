//! Tauri-free: the one reading of a `major.minor.patch` version and the one ordering of two of
//! them (the OpenCode minimum, the server image against this app).

use std::cmp::Ordering;
use std::sync::OnceLock;

/// The version this build states everywhere (`writer --version`, `host.info`, logs, telemetry,
/// User-Agent, the image tag): the release workflow's tag ref with any leading `v` stripped
/// (`v0.16.0-rc.1` -> `0.16.0-rc.1`), else the Cargo package version with the commit stamp of a
/// dev build (`0.16.0+<short sha>`), else the plain package version when the build has no git.
pub fn build_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            compose(
                env!("CARGO_PKG_VERSION"),
                option_env!("WRITER_BUILD_VERSION"),
                option_env!("WRITER_BUILD_COMMIT"),
            )
        })
        .as_str()
}

/// The release ref of a build: `WRITER_BUILD_VERSION` when the release workflow set it, trimmed
/// and non-empty. The one dev-vs-release discriminator.
fn release_ref(build_version: Option<&str>) -> Option<&str> {
    build_version.map(str::trim).filter(|v| !v.is_empty())
}

/// Whether this build was made by the release workflow: the one source for a dev/release decision,
/// never inferred from the rendered version string (a no-git dev build and a release have the same
/// `0.16.0` shape).
pub fn is_release_build() -> bool {
    static RELEASE: OnceLock<bool> = OnceLock::new();
    *RELEASE.get_or_init(|| release_ref(option_env!("WRITER_BUILD_VERSION")).is_some())
}

/// [`build_version`] over its three inputs: the release ref wins, then a git commit stamp, then the
/// plain package version.
fn compose(cargo: &str, build_version: Option<&str>, sha: Option<&str>) -> String {
    if let Some(release) = release_ref(build_version) {
        return release.trim_start_matches('v').to_string();
    }
    match sha.map(str::trim).filter(|sha| !sha.is_empty()) {
        Some(sha) => format!("{cargo}+{sha}"),
        None => cargo.to_string(),
    }
}

/// `(major, minor, patch, is a pre-release)`; a leading `v` and a `+build` suffix are dropped
/// here ([`compare`] reads the build suffix on its own).
pub fn parse(v: &str) -> Option<([u64; 3], bool)> {
    let v = v.trim().trim_start_matches('v');
    let v = v.split('+').next()?;
    let (core, pre) = match v.split_once('-') {
        Some((core, _)) => (core, true),
        None => (v, false),
    };
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((
        [it.next()??, it.next()??, it.next().unwrap_or(Some(0))?],
        pre,
    ))
}

/// The order of two pre-release suffixes (`rc.2` before `rc.10`): part by part, numbers as numbers
/// and before words, the shorter one first when it starts the longer.
fn pre_release_order(a: &str, b: &str) -> Ordering {
    let suffix = |v: &str| {
        let v = v.split('+').next().unwrap_or("").to_string();
        v.split_once('-').map(|(_, s)| s.to_string())
    };
    let parts = |s: String| -> Vec<(bool, u64, String)> {
        s.split('.')
            .map(|p| match p.parse::<u64>() {
                Ok(n) => (false, n, String::new()),
                Err(_) => (true, 0, p.to_string()),
            })
            .collect()
    };
    suffix(a).map(parts).cmp(&suffix(b).map(parts))
}

/// The `+build` suffix of a version, without the plus; `None` when it carries none.
fn build_suffix(v: &str) -> Option<&str> {
    v.trim()
        .trim_start_matches('v')
        .split_once('+')
        .map(|(_, build)| build)
        .filter(|build| !build.is_empty())
}

/// The order of two `+build` suffixes: a dev build at an earlier commit is older (lexical),
/// and a release (no suffix) is newer than a dev build of the same core.
fn build_order(a: &str, b: &str) -> Ordering {
    match (build_suffix(a), build_suffix(b)) {
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// The ordering of two versions by core and pre-release, ignoring `+build` metadata: a
/// pre-release comes before its release, then parts compare naturally (`rc.2` before `rc.10`).
/// `None` when either cannot be read.
pub fn compare_without_build(a: &str, b: &str) -> Option<Ordering> {
    let (Some((a_core, a_pre)), Some((b_core, b_pre))) = (parse(a), parse(b)) else {
        return None;
    };
    Some(match a_core.cmp(&b_core).then(b_pre.cmp(&a_pre)) {
        Ordering::Equal => pre_release_order(a, b),
        order => order,
    })
}

/// The one ordering of two versions: [`compare_without_build`], then a `+build` suffix orders dev
/// builds (`+aaa` before `+bbb`) with a release above a dev build of the same core. `None` when
/// either cannot be read.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(match compare_without_build(a, b)? {
        Ordering::Equal => build_order(a, b),
        order => order,
    })
}

/// The ordering of two releases only: pre-release and build suffixes are ignored (a server says
/// its release without the `-rc.1` its image is tagged with). `None` when either cannot be read.
pub fn compare_release(a: &str, b: &str) -> Option<Ordering> {
    let (Some((a_core, _)), Some((b_core, _))) = (parse(a), parse(b)) else {
        return None;
    };
    Some(a_core.cmp(&b_core))
}

/// Whether `found` is an older version than `other`. One that cannot be read is not said to be.
pub fn is_older(found: &str, other: &str) -> bool {
    compare(found, other) == Some(Ordering::Less)
}

/// Whether `found` is of a later release than `other`, whatever pre-release either is: a server
/// says its release without the `-rc.1` its image is tagged with.
pub fn is_later_release(found: &str, other: &str) -> bool {
    compare_release(found, other) == Some(Ordering::Greater)
}

/// Whether both are of one release, whatever pre-release either is. One that cannot be read is not.
pub fn is_same_release(a: &str, b: &str) -> bool {
    compare_release(a, b) == Some(Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dev_build_stamps_its_commit_and_a_release_keeps_its_tag_ref() {
        assert_eq!(compose("0.16.0", None, Some("abc1234")), "0.16.0+abc1234");
        assert_eq!(
            compose("0.16.0", Some(" v0.16.0-rc.1 "), Some("abc1234")),
            "0.16.0-rc.1"
        );
        assert_eq!(
            compose("0.16.0", Some("v0.16.0"), Some("abc1234")),
            "0.16.0"
        );
        assert_eq!(compose("0.16.0", Some("  "), None), "0.16.0");
        assert_eq!(compose("0.16.0", Some(""), Some(" ")), "0.16.0");
    }

    #[test]
    fn release_build_is_decided_by_writer_build_version_not_the_rendered_string() {
        for (input, release) in [
            (Some("v0.16.0-rc.1"), true),
            (Some("v0.16.0"), true),
            (Some("  v0.16.0  "), true),
            (Some(""), false),
            (Some("  "), false),
            (None, false),
        ] {
            assert_eq!(release_ref(input).is_some(), release, "{input:?}");
        }
        assert_eq!(
            is_release_build(),
            release_ref(option_env!("WRITER_BUILD_VERSION")).is_some()
        );
    }

    #[test]
    fn the_built_version_is_the_composed_value_and_is_read_once() {
        let version = build_version();
        assert_eq!(
            version,
            compose(
                env!("CARGO_PKG_VERSION"),
                option_env!("WRITER_BUILD_VERSION"),
                option_env!("WRITER_BUILD_COMMIT"),
            )
        );
        assert_eq!(build_version(), version, "one value for the whole run");
    }

    #[test]
    fn older_is_by_number_with_pre_releases_first() {
        for (old, new) in [
            ("0.16.0", "0.17.0"),
            ("v0.9.0", "0.10.0"),
            ("0.17.0-rc.1", "0.17.0"),
            ("0.17.0-rc.2", "v0.17.0-rc.10"),
            ("0.17.0-beta.3", "0.17.0-rc.1"),
            ("0.17.0", "0.17.1-rc.1"),
        ] {
            assert!(is_older(old, new), "{old} < {new}");
            assert!(!is_older(new, old), "{new} > {old}");
        }
        for same in ["0.16.0", "0.16.0-rc.1"] {
            assert!(!is_older(same, &format!("v{same}+build.1")), "{same}");
        }
        assert!(!is_older("latest", "0.16.0") && !is_older("0.16.0", "dev"));
    }

    #[test]
    fn a_later_release_is_told_without_its_pre_release() {
        assert!(is_later_release("0.18.0", "0.17.0-rc.2"));
        assert!(is_later_release("0.18.0-rc.1", "0.17.9"));
        for same in ["0.17.0", "v0.17.0-rc.3", "0.16.9", "latest"] {
            assert!(!is_later_release(same, "0.17.0-rc.2"), "{same}");
        }
    }

    #[test]
    fn a_release_is_the_same_whatever_its_pre_release() {
        assert!(is_same_release("0.17.0", "v0.17.0-rc.2"));
        for (a, b) in [("0.17.1", "0.17.0"), ("0.16.0", "0.17.0"), ("dev", "dev")] {
            assert!(!is_same_release(a, b), "{a} {b}");
        }
    }

    /// The one shared table of orderings: pre-release, build metadata and plain releases. The
    /// callers (agent version probes, project instructions, OpenCode's minimum) all compare
    /// through these functions; `compare_without_build` is the semantic-version precedence.
    #[test]
    fn the_one_ordering_covers_pre_release_and_build_tags() {
        for (a, b, full, release) in [
            ("1.0.0", "1.0.1", Ordering::Less, Ordering::Less),
            ("1.10.0", "1.9.0", Ordering::Greater, Ordering::Greater),
            ("2.0.0-rc.1", "2.0.0", Ordering::Less, Ordering::Equal),
            ("2.0.0-rc.2", "2.0.0-rc.10", Ordering::Less, Ordering::Equal),
            (
                "2.0.0-beta.1",
                "2.0.0-rc.1",
                Ordering::Less,
                Ordering::Equal,
            ),
            (
                "2.0.0+build.1",
                "2.0.0+build.2",
                Ordering::Less,
                Ordering::Equal,
            ),
            ("0.16.0+aaa", "0.16.0+bbb", Ordering::Less, Ordering::Equal),
            ("0.16.0", "0.16.0+bbb", Ordering::Greater, Ordering::Equal),
            ("0.16.0+bbb", "0.16.1", Ordering::Less, Ordering::Less),
            ("v2.0.0", "2.0.0-rc.1", Ordering::Greater, Ordering::Equal),
            ("2.0.0-rc.1", "2.0.1-rc.1", Ordering::Less, Ordering::Less),
        ] {
            assert_eq!(compare(a, b), Some(full), "{a} vs {b}");
            assert_eq!(compare_release(a, b), Some(release), "{a} vs {b}");
            assert_eq!(is_older(a, b), full == Ordering::Less, "{a} vs {b}");
            assert_eq!(is_later_release(a, b), release == Ordering::Greater);
            assert_eq!(is_same_release(a, b), release == Ordering::Equal);
            assert_eq!(compare(b, a), Some(full.reverse()), "{b} vs {a}");
        }
        assert_eq!(compare("dev", "1.0.0"), None);
        assert_eq!(compare_release("dev", "1.0.0"), None);
    }

    #[test]
    fn a_build_suffix_orders_dev_commits_and_sorts_below_a_release() {
        assert_eq!(compare("0.16.0+aaa", "0.16.0+bbb"), Some(Ordering::Less));
        assert_eq!(compare("0.16.0+bbb", "0.16.0+aaa"), Some(Ordering::Greater));
        assert_eq!(compare("0.16.0", "0.16.0+bbb"), Some(Ordering::Greater));
        assert_eq!(compare("0.16.0+bbb", "0.16.0"), Some(Ordering::Less));
        assert_eq!(compare("0.16.0+bbb", "0.16.1"), Some(Ordering::Less));
        assert_eq!(compare("0.16.0+bbb", "v0.16.0+bbb"), Some(Ordering::Equal));
        // semantic-version precedence ignores build metadata (OpenCode's minimum accepts it)
        assert_eq!(
            compare_without_build("0.16.0+aaa", "0.16.0+bbb"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_without_build("2.6.4+build.7", "2.6.4"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_without_build("2.6.4-beta.1", "2.6.4"),
            Some(Ordering::Less)
        );
        // a release is never said to be older than a dev build of the same core
        assert!(!is_older("0.16.0", "0.16.0+bbb"));
        assert!(is_older("0.16.0+aaa", "0.16.0+bbb"));
    }
}
