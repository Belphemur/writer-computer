//! Tauri-free: the one reading of a `major.minor.patch` version and the one ordering of two of
//! them (the OpenCode minimum, the server image against this app).

use std::cmp::Ordering;

/// `(major, minor, patch, is a pre-release)`; a leading `v` and a `+build` suffix are ignored.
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

/// Whether `found` is an older version than `other`. One that cannot be read is not said to be.
pub fn is_older(found: &str, other: &str) -> bool {
    let (Some((a, a_pre)), Some((b, b_pre))) = (parse(found), parse(other)) else {
        return false;
    };
    // a pre-release comes before its release
    match a.cmp(&b).then(b_pre.cmp(&a_pre)) {
        Ordering::Equal => pre_release_order(found, other) == Ordering::Less,
        order => order == Ordering::Less,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
