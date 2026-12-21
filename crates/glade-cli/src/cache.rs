//! The runtime libraries a `glade` writes out under `~/.idyll/lib`, and
//! keeping them from filling the disk.
//!
//! Each is in a directory named for the sources that made it, `glade_<hash>`
//! (see `aot::embedded`), so every `glade` built from different sources --
//! every edge build, every development build -- writes its own, and none is
//! any use to another. So they are pruned: once a day, the first time a run
//! reaches for the cache, every such directory but this binary's own that has
//! not been used for a week ([`KEEP_FOR`]) is removed. Nothing used within the
//! last hour ([`IN_USE`]) is, since a link may be reading it. Only a directory
//! whose name has that shape is ever touched.
//!
//! Every failure is ignored: a directory that cannot be removed today is tried
//! again tomorrow, and no build ever fails because a cache could not be
//! pruned.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long another `glade`'s cache directory is kept after it was last used.
pub const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How recently used a directory has to be for nothing to remove it.
pub const IN_USE: Duration = Duration::from_secs(60 * 60);

/// How often [`auto`] prunes.
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// The file a `glade` rewrites in a cache directory when it uses it.
const USED: &str = ".used";

/// The file in `lib` whose age says when [`auto`] last pruned.
const PRUNED: &str = ".pruned-glade";

/// Where Idyll keeps what it shares: `IDYLL_HOME`, or `~/.idyll`.
pub fn home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("IDYLL_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(home));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())?;
    Some(PathBuf::from(home).join(".idyll"))
}

/// `~/.idyll/lib`, or under `IDYLL_HOME`.
pub fn lib_dir() -> Option<PathBuf> {
    Some(home()?.join("lib"))
}

/// Note that `dir`, a cache directory, is being used now, so that no prune
/// takes it for stale.
pub fn used(dir: &Path) {
    let _ = std::fs::write(dir.join(USED), b"");
}

/// Prune, if nothing has in the last day.
pub fn auto() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(lib) = lib_dir() {
            prune_if_due(&lib, SystemTime::now());
        }
    });
}

/// [`auto`]'s work, for `lib` and `now`. Answers whether it pruned.
fn prune_if_due(lib: &Path, now: SystemTime) -> bool {
    let stamp = lib.join(PRUNED);
    let recent = std::fs::metadata(&stamp)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| now.duration_since(t).ok())
        .is_some_and(|age| age < EVERY);
    if recent || !lib.is_dir() {
        return false;
    }
    let _ = std::fs::write(&stamp, b"");
    let mine = crate::aot::symbol();
    let Ok(read) = std::fs::read_dir(lib) else {
        return true;
    };
    for entry in read.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name == mine || !is_ours(&name) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let stale = last_used(&dir)
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age >= KEEP_FOR.max(IN_USE));
        if stale {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    true
}

/// `glade_` and sixteen lowercase hex digits.
fn is_ours(name: &str) -> bool {
    name.strip_prefix("glade_")
        .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// When `dir` was last used: the newest of what is in it, or while it is
/// empty, the directory itself.
fn last_used(dir: &Path) -> Option<SystemTime> {
    let newest = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max();
    newest.or_else(|| std::fs::metadata(dir).ok()?.modified().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_runtime_directory_is_ours() {
        assert!(is_ours("glade_0123456789abcdef"));
        assert!(!is_ours("glade_0123"));
        assert!(!is_ours("silo_0123456789abcdef"));
        assert!(!is_ours("std"));
    }
}
