//! Which file a program path leads to, so a program that was updated or replaced is seen to be
//! another one (the route memory, `agent/binary.rs`).

use std::path::Path;

/// The file a path leads to (links followed): its size, modification time, device and inode, never
/// its path. Another file, or the same one rewritten, is not equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProgramFile {
    pub size: u64,
    /// Unix seconds and the nanoseconds after them.
    pub mtime: (u64, u32),
    pub dev: u64,
    pub ino: u64,
}

impl ProgramFile {
    pub fn of(program: &Path) -> Option<Self> {
        let meta = std::fs::metadata(program).ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let (dev, ino) = (0, 0);
        Some(Self {
            size: meta.len(),
            mtime: (mtime.as_secs(), mtime.subsec_nanos()),
            dev,
            ino,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_rewritten_program_and_the_target_of_a_link_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, link) = (dir.path().join("tool"), dir.path().join("link"));
        crate::test_script::write_program(&tool, "#!/bin/sh\n");
        std::os::unix::fs::symlink(&tool, &link).unwrap();
        let first = ProgramFile::of(&tool).unwrap();
        assert_eq!(ProgramFile::of(&link), Some(first));
        crate::test_script::write_program(&tool, "#!/bin/sh\nexit 1\n");
        assert_ne!(ProgramFile::of(&tool), Some(first));
        assert_eq!(ProgramFile::of(&dir.path().join("gone")), None);
    }
}
