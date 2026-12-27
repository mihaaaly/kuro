//! Filesystem mount-point discovery and device-boundary helpers.

use std::collections::HashSet;
use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::fs::lexical_normalize;

/// Upper bound on bytes read from `/proc/self/mountinfo`.
#[cfg(target_os = "linux")]
const MAX_MOUNTINFO_BYTES: u64 = 1024 * 1024;

/// Returns the Unix device ID (`st_dev`) for `path` (following symlinks).
pub fn device_id(path: &Path) -> io::Result<u64> {
    Ok(fs::metadata(path)?.dev())
}

/// Returns the Unix device ID (`st_dev`) of `path` or its nearest existing
/// ancestor directory. Useful for probing a target directory (such as the home
/// trash) that may not have been created yet.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn device_id_or_ancestor(path: &Path) -> io::Result<u64> {
    device_id_or_ancestor_with(path, device_id)
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn device_id_or_ancestor_with<F>(path: &Path, mut dev_of: F) -> io::Result<u64>
where
    F: FnMut(&Path) -> io::Result<u64>,
{
    let mut current = path.to_path_buf();
    loop {
        match dev_of(&current) {
            Ok(dev) => return Ok(dev),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if !current.pop() {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

/// Returns `true` when `source`'s parent directory and `dest_dir` reside on the
/// same filesystem device.
pub fn same_device(source: &Path, dest_dir: &Path) -> io::Result<bool> {
    let dest_meta = fs::metadata(dest_dir)?;
    let parent = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let source_meta = fs::metadata(parent)?;
    Ok(dest_meta.dev() == source_meta.dev())
}

/// Finds the mount top-directory (`$topdir`) for `path` by walking up from
/// `path`'s parent while `st_dev` stays constant.
#[allow(dead_code)]
pub fn topdir(path: &Path) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let start = fs::canonicalize(parent).unwrap_or_else(|_| {
        if parent.is_absolute() {
            lexical_normalize(parent)
        } else {
            std::env::current_dir().map_or_else(
                |_| lexical_normalize(parent),
                |cwd| lexical_normalize(&cwd.join(parent)),
            )
        }
    });
    topdir_with(&start, device_id)
}

/// Testable core of [`topdir`]: walks up from `start` while `dev_of` returns
/// the same device ID.
pub fn topdir_with<F>(start: &Path, mut dev_of: F) -> io::Result<PathBuf>
where
    F: FnMut(&Path) -> io::Result<u64>,
{
    let target_dev = dev_of(start)?;
    let mut current = start.to_path_buf();
    while let Some(parent) = current.parent() {
        if parent == current {
            break;
        }
        match dev_of(parent) {
            Ok(parent_dev) if parent_dev == target_dev => {
                current = parent.to_path_buf();
            }
            Ok(_) | Err(_) => break,
        }
    }
    Ok(current)
}

/// Returns mounted non-pseudo filesystem mount points on Linux by reading
/// `/proc/self/mountinfo` (bounded). Returns an empty list on non-Linux
/// platforms or if `/proc/self/mountinfo` cannot be read.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn list_mount_points() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let Ok(file) = fs::File::open("/proc/self/mountinfo") else {
            return Vec::new();
        };
        let mut buf = String::new();
        if file
            .take(MAX_MOUNTINFO_BYTES)
            .read_to_string(&mut buf)
            .is_err()
        {
            return Vec::new();
        }
        parse_mountinfo(&buf)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Parses Linux `/proc/self/mountinfo` content into unique non-pseudo mount
/// points.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_mountinfo(text: &str) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut mounts = Vec::new();
    for line in text.lines() {
        let mut fields = line.split(' ');
        // Fields 1..=4: mount ID, parent ID, major:minor, root
        let Some(_) = fields.next() else { continue };
        let Some(_) = fields.next() else { continue };
        let Some(_) = fields.next() else { continue };
        let Some(_) = fields.next() else { continue };
        // Field 5: mount point (octal-escaped)
        let Some(raw_mount) = fields.next() else {
            continue;
        };
        // Skip mount options and optional tagged fields until `-` separator.
        let mut sep_found = false;
        for field in fields.by_ref() {
            if field == "-" {
                sep_found = true;
                break;
            }
        }
        if !sep_found {
            continue;
        }
        let Some(fs_type) = fields.next() else {
            continue;
        };
        if is_pseudo_fs(fs_type) {
            continue;
        }
        let mount_point = PathBuf::from(unescape_mountinfo_path(raw_mount));
        if mount_point.is_absolute() && seen.insert(mount_point.clone()) {
            mounts.push(mount_point);
        }
    }
    mounts
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_pseudo_fs(fs_type: &str) -> bool {
    fs_type.starts_with("cgroup")
        || matches!(
            fs_type,
            "proc"
                | "sysfs"
                | "tmpfs"
                | "devtmpfs"
                | "devpts"
                | "overlay"
                | "securityfs"
                | "pstore"
                | "efivarfs"
                | "bpf"
                | "autofs"
                | "mqueue"
                | "hugetlbfs"
                | "debugfs"
                | "tracefs"
                | "fusectl"
                | "configfs"
                | "ramfs"
                | "selinuxfs"
                | "binfmt_misc"
                | "nsfs"
                | "rpc_pipefs"
                | "sockfs"
                | "pipefs"
                | "anon_inodefs"
                | "rootfs"
                | "squashfs"
                | "fuse.portal"
        )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn unescape_mountinfo_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && (b'0'..=b'3').contains(&bytes[i + 1])
            && (b'0'..=b'7').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
        {
            let value =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    #[test]
    fn topdir_walks_up_until_device_changes() {
        let mut devs = HashMap::new();
        devs.insert(PathBuf::from("/"), 1);
        devs.insert(PathBuf::from("/mnt"), 1);
        devs.insert(PathBuf::from("/mnt/usb"), 2);
        devs.insert(PathBuf::from("/mnt/usb/photos"), 2);
        devs.insert(PathBuf::from("/mnt/usb/photos/2026"), 2);

        let result = topdir_with(Path::new("/mnt/usb/photos/2026"), |p| {
            devs.get(p)
                .copied()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing"))
        })
        .unwrap();
        assert_eq!(result, PathBuf::from("/mnt/usb"));
    }

    #[test]
    fn topdir_reaches_root_when_all_same_device() {
        let result = topdir_with(Path::new("/home/user/docs"), |_| Ok(42)).unwrap();
        assert_eq!(result, PathBuf::from("/"));
    }

    #[test]
    fn topdir_stops_on_unreadable_parent() {
        let result = topdir_with(Path::new("/a/b/c"), |p| {
            if p == Path::new("/a") {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
            } else {
                Ok(7)
            }
        })
        .unwrap();
        assert_eq!(result, PathBuf::from("/a/b"));
    }

    #[test]
    fn same_device_reports_true_within_tempdir() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        fs::write(&file, b"x").unwrap();
        assert!(same_device(&file, tmp.path()).unwrap());
    }

    #[test]
    fn parse_mountinfo_filters_pseudo_fs_and_unescapes_paths() {
        let sample = "\
22 1 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:5 - proc proc rw
23 1 0:22 / /sys rw,nosuid,nodev,noexec,relatime shared:6 - sysfs sysfs rw
24 1 0:23 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime shared:7 - cgroup2 cgroup2 rw
25 1 0:24 / /tmp rw,nosuid,nodev shared:8 - tmpfs tmpfs rw
26 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
27 26 8:17 / /media/user/My\\040USB\\134Drive rw,nosuid,nodev shared:12 - vfat /dev/sdb1 rw
28 26 0:45 / /var/lib/docker/overlay2/abc rw - overlay overlay rw
29 26 8:17 / /media/user/My\\040USB\\134Drive rw - vfat /dev/sdb1 rw
";
        let mounts = parse_mountinfo(sample);
        assert_eq!(
            mounts,
            vec![
                PathBuf::from("/"),
                PathBuf::from("/media/user/My USB\\Drive"),
            ]
        );
    }

    #[test]
    fn device_id_or_ancestor_falls_back_to_existing_parent() {
        let result = device_id_or_ancestor_with(Path::new("/home/user/.local/share/Trash"), |p| {
            if p == Path::new("/home/user") {
                Ok(99)
            } else {
                Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
            }
        })
        .unwrap();
        assert_eq!(result, 99);
    }
}
