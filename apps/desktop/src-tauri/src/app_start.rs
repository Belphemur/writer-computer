//! This app start's id: the process id and the start time in nanoseconds (all of it), so no two starts share one (and two
//! processes running at once never do). Folders made for one start only are named for it so the
//! next start sweeps every earlier start's: a chat's temp folders (`pysandbox::chat_tmp`, ADR
//! 2026-12-17) and the user-skill links (`managed_skills::user_dir`). Neutral: it names nothing of
//! either.

/// The id of this app start, the same for its whole life.
pub fn id() -> &'static str {
    static APP_START: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    APP_START.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{:x}-{:x}", std::process::id(), nanos)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_id_is_stable_a_plain_name_and_keeps_its_two_parts_apart() {
        assert_eq!(super::id(), super::id());
        let (pid, time) = super::id().split_once('-').expect("a separator");
        assert_eq!(pid, format!("{:x}", std::process::id()));
        assert!(!time.is_empty() && time.chars().all(|c| c.is_ascii_hexdigit()));
        // the whole time, not its low 32 bits (they repeat every 4.29 s): a pid reused soon after
        // must not give the same id
        assert!(time.len() > 8, "{time}");
    }
}
