//! What the plugin needs to know about the host, which may be mounted under a prefix when the Agent
//! runs in a container.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Names of users or groups by their id.
pub(crate) type Names = Arc<BTreeMap<u32, String>>;

/// The directory where the root of the host is mounted, or `None` when it is the root of this
/// system.
pub(crate) fn prefix_from_environment() -> Result<Option<PathBuf>> {
    let Some(prefix) = std::env::var_os("NETDATA_HOST_PREFIX").filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let prefix = PathBuf::from(prefix);
    verify_prefix(&prefix)
        .with_context(|| format!("invalid host prefix '{}'", prefix.display()))?;
    Ok(Some(prefix))
}

fn verify_prefix(prefix: &Path) -> Result<()> {
    if prefix.as_os_str().as_encoded_bytes().contains(&b'%') {
        bail!("it contains '%'");
    }
    if !std::fs::metadata(prefix)?.is_dir() {
        bail!("it is not a directory");
    }
    #[cfg(target_os = "linux")]
    {
        use nix::sys::statfs::{PROC_SUPER_MAGIC, SYSFS_MAGIC, statfs};
        for (name, magic) in [("proc", PROC_SUPER_MAGIC), ("sys", SYSFS_MAGIC)] {
            let path = prefix.join(name);
            let filesystem =
                statfs(&path).with_context(|| format!("cannot check '{}'", path.display()))?;
            if filesystem.filesystem_type() != magic {
                bail!("'{}' is not the {name} filesystem", path.display());
            }
        }
    }
    Ok(())
}

/// Reads the names in `etc/passwd` or `etc/group` of the host.
pub(crate) fn read_names(prefix: Option<&Path>, file: &str) -> Names {
    let Some(prefix) = prefix else {
        // The system is asked for each name.
        return Names::default();
    };
    let content = std::fs::read(prefix.join(file)).unwrap_or_default();
    Arc::new(parse_names(&String::from_utf8_lossy(&content)))
}

fn parse_names(content: &str) -> BTreeMap<u32, String> {
    let mut names = BTreeMap::new();
    for line in content.lines() {
        let mut fields = line.split(':');
        if let (Some(name), Some(_), Some(id)) = (fields.next(), fields.next(), fields.next())
            && !name.is_empty()
            && let Ok(id) = id.parse()
        {
            names.entry(id).or_insert_with(|| name.to_string());
        }
    }
    names
}

/// The name of an address, from the name services of this system.
#[cfg(unix)]
pub(crate) fn hostname_of(address: std::net::IpAddr) -> Option<String> {
    use nix::sys::socket::{SockaddrLike, SockaddrStorage};

    let address = SockaddrStorage::from(std::net::SocketAddr::new(address, 0));
    let mut name = [0 as libc::c_char; libc::NI_MAXHOST as usize];
    // SAFETY: both buffers are valid for the lengths given, for the time of the call.
    let result = unsafe {
        libc::getnameinfo(
            address.as_ptr(),
            address.len(),
            name.as_mut_ptr(),
            name.len() as libc::socklen_t,
            std::ptr::null_mut(),
            0,
            libc::NI_NAMEREQD,
        )
    };
    if result != 0 {
        return None;
    }
    // SAFETY: getnameinfo() ends the name with a zero byte when it succeeds.
    let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
    Some(name.to_string_lossy().into_owned())
}

#[cfg(not(unix))]
pub(crate) fn hostname_of(_address: std::net::IpAddr) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_read_from_the_files_of_the_host() {
        let host = tempfile::tempdir().unwrap();
        std::fs::create_dir(host.path().join("etc")).unwrap();
        std::fs::write(
            host.path().join("etc/passwd"),
            "root:x:0:0:root:/root:/bin/sh\n#comment\nbad:x:y:\nalias:x:0:0::\nuser:x:1000:1000::\n",
        )
        .unwrap();
        let names = read_names(Some(host.path()), "etc/passwd");
        assert_eq!(names.get(&0).unwrap(), "root");
        assert_eq!(names.get(&1000).unwrap(), "user");
        assert_eq!(names.len(), 2);
        assert!(read_names(Some(host.path()), "etc/group").is_empty());
        assert!(read_names(None, "etc/passwd").is_empty());
    }

    #[test]
    fn a_prefix_must_be_the_root_of_a_host() {
        let directory = tempfile::tempdir().unwrap();
        assert!(verify_prefix(directory.path()).is_err());
        assert!(verify_prefix(Path::new("/nonexistent")).is_err());
        #[cfg(target_os = "linux")]
        verify_prefix(Path::new("/")).unwrap();
    }
}
