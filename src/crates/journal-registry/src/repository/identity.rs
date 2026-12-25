//! Which file a path leads to.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::SystemTime;

/// Identity of the file a path leads to: device, inode and, where the
/// platform reports it, creation time (an inode number can be reused after a
/// delete). A path that is replaced or retargeted keeps its name but leads to
/// a file with another identity, so the registry and cached file indexes use
/// it to tell the file they describe from whatever is at the path now.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "allocative", derive(allocative::Allocative))]
pub struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg_attr(feature = "allocative", allocative(skip))]
    created: Option<SystemTime>,
}

impl FileIdentity {
    /// The identity of the file `path` leads to (symlinks followed), or
    /// `None` when it cannot be read or the platform reports nothing that
    /// tells files apart.
    pub fn of(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
                created: metadata.created().ok(),
            })
        }
        #[cfg(not(unix))]
        {
            // Without an inode, only the creation time can tell files apart.
            metadata.created().ok().map(|created| Self {
                created: Some(created),
            })
        }
    }

    /// Whether two optional identities are known to name different files.
    /// An unknown identity on either side matches, as no comparison is
    /// possible.
    pub fn differs(a: Option<&Self>, b: Option<&Self>) -> bool {
        matches!((a, b), (Some(a), Some(b)) if a != b)
    }
}

#[cfg(test)]
mod tests {
    use super::FileIdentity;

    #[test]
    fn replacement_at_the_same_path_has_another_identity() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("system.journal");
        std::fs::write(&path, b"").unwrap();
        let before = FileIdentity::of(&path);
        assert!(before.is_some());
        assert_eq!(FileIdentity::of(&path), before);

        let replacement = dir.path().join("replacement.tmp");
        std::fs::write(&replacement, b"").unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        let after = FileIdentity::of(&path);
        assert!(FileIdentity::differs(before.as_ref(), after.as_ref()));
        assert!(!FileIdentity::differs(before.as_ref(), None));
    }
}
