//! The nesting rule of a manifest's `parent` (ADR 2026-12-02), in one dependency-free file that
//! `build.rs` (`#[path]`) and the contract test both read: the parent exists, a parent has no
//! parent (depth one) and nothing is its own parent (so no cycle). Pure, no crate types.

/// Checks `(id, parent)` pairs, one per manifest. The first broken rule, in words.
pub fn check(manifests: &[(String, Option<String>)]) -> Result<(), String> {
    let parent_of = |id: &str| {
        manifests
            .iter()
            .find(|(m, _)| m == id)
            .and_then(|(_, p)| p.as_deref())
    };
    for (id, parent) in manifests {
        let Some(parent) = parent else { continue };
        if parent == id {
            return Err(format!("feature {id}: it is its own parent"));
        }
        if !manifests.iter().any(|(m, _)| m == parent) {
            return Err(format!("feature {id}: parent {parent} is not a feature"));
        }
        if let Some(grand) = parent_of(parent) {
            return Err(format!(
                "feature {id}: parent {parent} has a parent ({grand}); nesting is one level deep"
            ));
        }
    }
    Ok(())
}
