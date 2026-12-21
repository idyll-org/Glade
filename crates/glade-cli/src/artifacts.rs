//! **Where a build puts what it makes**: under `target/` beside the program,
//! one directory per profile, as an Idyll package's build does.
//!
//! ```text
//!   <dir>/target/cut/<name>.<key>.image     the image a run keeps (`cut.rs`)
//!   <dir>/target/release/native/            executables and libraries
//! ```
//!
//! Nothing in it is a source of truth: every file can be made again from the
//! program.

use std::path::{Path, PathBuf};

/// The directory's name, under a program's directory.
pub const TARGET: &str = "target";

/// Which of a build's profiles a directory of `target` is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    #[allow(dead_code)]
    Debug,
    Release,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Debug => "debug",
            Profile::Release => "release",
        }
    }
}

/// `<root>/target/<profile>`.
pub fn profile_dir(root: &Path, profile: Profile) -> PathBuf {
    root.join(TARGET).join(profile.name())
}

/// Where native object code and binaries go.
pub fn native_dir(root: &Path, profile: Profile) -> PathBuf {
    profile_dir(root, profile).join("native")
}

/// Write `text` to `path`, making the directories on the way.
pub fn write_text(path: &Path, text: &str) -> Result<(), String> {
    write(path, text.as_bytes())
}

/// Write `bytes` to `path`, making the directories on the way.
pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write(path, bytes)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("could not write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_under_the_target_directory() {
        assert_eq!(
            native_dir(Path::new("/p"), Profile::Release),
            Path::new("/p/target/release/native")
        );
    }
}
