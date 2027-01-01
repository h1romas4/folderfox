//! Linux: places that show files the index has elsewhere already: bind mounts
//! and btrfs or snapper snapshots. A child of `index`.

use std::path::{Component, Path, PathBuf};

/// The folder snapper keeps the snapshots of its parent in.
const SNAPSHOTS: &str = ".snapshots";
const TIMESHIFT: &str = "timeshift-btrfs";
/// btrfs subvolumes that hold snapshots, by the last part of their name.
const SNAPSHOT_SUBVOLUMES: &[&str] = &[SNAPSHOTS, "@snapshots", TIMESHIFT];

struct Mount {
    /// `major:minor` of the file system.
    device: String,
    /// The folder of the file system that is mounted (the subvolume on btrfs).
    root: PathBuf,
    point: PathBuf,
    fstype: String,
}

/// Undoes the octal escapes of `mountinfo` (space, tab, newline, backslash).
fn unescape(field: &str) -> String {
    let mut out = field.to_string();
    for (code, c) in [("\\040", " "), ("\\011", "\t"), ("\\012", "\n"), ("\\134", "\\")] {
        out = out.replace(code, c);
    }
    out
}

/// The mounts of a `mountinfo` text; of those on one mount point only the
/// last, which hides the others.
fn parse(text: &str) -> Vec<Mount> {
    let mut out: Vec<Mount> = Vec::new();
    for line in text.lines() {
        // Optional fields of any number end with " - ".
        let Some((before, after)) = line.split_once(" - ") else { continue };
        let mut fields = before.split(' ').skip(2);
        let (Some(device), Some(root), Some(point), Some(fstype)) =
            (fields.next(), fields.next(), fields.next(), after.split(' ').next())
        else {
            continue;
        };
        let point = PathBuf::from(unescape(point));
        out.retain(|m| m.point != point);
        out.push(Mount { device: device.into(), root: unescape(root).into(), point, fstype: fstype.into() });
    }
    out
}

/// A btrfs subvolume of snapshots mounted on its own. The name must end the
/// subvolume path: a system booted from, or rolled back to, one snapshot has
/// it in the middle and stays indexed.
fn is_snapshot_mount(m: &Mount) -> bool {
    m.fstype == "btrfs"
        && m.point != Path::new("/")
        && m.root.file_name().is_some_and(|n| SNAPSHOT_SUBVOLUMES.iter().any(|s| n == *s))
}

fn depth(p: &Path) -> usize {
    p.components().filter(|c| matches!(c, Component::Normal(_))).count()
}

/// Where the folder mounted at `inner` shows inside `outer`, when `outer` has
/// it and no other mount covers it there.
fn seen_in(mounts: &[Mount], outer: &Mount, inner: &Mount) -> Option<PathBuf> {
    if outer.device != inner.device {
        return None;
    }
    let there = outer.point.join(inner.root.strip_prefix(&outer.root).ok()?);
    let covered = mounts.iter().any(|x| depth(&x.point) > depth(&outer.point) && there.starts_with(&x.point));
    (!covered).then_some(there)
}

/// Paths to leave out of the index: snapshot subvolumes, and second views of
/// what is mounted elsewhere (bind mounts). Of two views the one with the
/// shorter mount point stays. `skipped` are the folders left out anyway: what
/// is only in those is not indexed, so it stays where else it shows.
fn pruned_mounts_of(text: &str, skipped: &[PathBuf]) -> Vec<PathBuf> {
    let mounts = parse(text);
    let left_out = |p: &Path, out: &[PathBuf]| skipped.iter().chain(out).any(|s| p.starts_with(s));
    let (snapshots, mut rest): (Vec<&Mount>, Vec<&Mount>) = mounts.iter().partition(|m| is_snapshot_mount(m));
    let mut out: Vec<PathBuf> = snapshots.iter().map(|m| m.point.clone()).collect();
    rest.sort_by_key(|m| (depth(&m.point), depth(&m.root), m.point.clone()));
    let mut kept: Vec<&Mount> = Vec::new();
    for m in rest {
        if kept.iter().any(|k| seen_in(&mounts, k, m).is_some_and(|there| !left_out(&there, &out))) {
            out.push(m.point.clone());
            continue;
        }
        // A wider view than one kept: only that part of it is a second one.
        for k in &kept {
            if !left_out(&k.point, &out)
                && let Some(there) = seen_in(&mounts, m, k)
                && there != m.point
            {
                out.push(there);
            }
        }
        kept.push(m);
    }
    // Snapshot subvolumes also show inside a wider view of their file system.
    for s in snapshots {
        out.extend(kept.iter().filter_map(|k| seen_in(&mounts, k, s)).filter(|there| *there != s.point));
    }
    out
}

pub(super) fn pruned_mounts(skipped: &[PathBuf]) -> Vec<PathBuf> {
    pruned_mounts_of(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default(), skipped)
}

/// Whether `dir` is a folder of snapshots, by what is in it: the name alone
/// proves nothing. snapper keeps `<number>/info.xml` next to
/// `<number>/snapshot`, Timeshift `snapshots/<date>/info.json`.
pub(super) fn is_snapshot_dir(dir: &Path) -> bool {
    let entries = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten();
    match dir.file_name().and_then(|n| n.to_str()) {
        Some(SNAPSHOTS) => entries(dir).any(|e| {
            let name = e.file_name();
            name.to_str().is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                && e.path().join("info.xml").is_file()
                && e.path().join("snapshot").is_dir()
        }),
        Some(TIMESHIFT) => entries(&dir.join("snapshots")).any(|e| e.path().join("info.json").is_file()),
        _ => false,
    }
}

/// Whether `path` is a folder of snapshots, or inside one. Touches the disk
/// only for paths with such a name in them.
pub(super) fn in_snapshots(path: &Path) -> bool {
    path.ancestors().any(is_snapshot_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pruned(lines: &[&str], skipped: &[&str]) -> Vec<String> {
        let skipped: Vec<PathBuf> = skipped.iter().map(PathBuf::from).collect();
        let mut out: Vec<String> = pruned_mounts_of(&lines.join("\n"), &skipped)
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }

    #[test]
    fn bind_mounts_are_indexed_once() {
        let table = [
            "22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw",
            "40 22 8:3 / /home rw shared:2 - ext4 /dev/sda3 rw",
            // A folder of `/` and one of `/home` bound elsewhere.
            "41 22 8:2 /srv/data /mnt/data rw shared:1 - ext4 /dev/sda2 rw",
            "42 22 8:3 /u/My\\040Files /mnt/My\\040Files rw - ext4 /dev/sda3 rw",
            // The whole disk a second time.
            "43 22 8:3 / /mnt/home2 rw - ext4 /dev/sda3 rw",
        ];
        assert_eq!(pruned(&table, &[]), ["/mnt/My Files", "/mnt/data", "/mnt/home2"]);
        // The original is left out: the second path is the only one indexed.
        assert_eq!(pruned(&table, &["/srv"]), ["/mnt/My Files", "/mnt/home2"]);
    }

    #[test]
    fn a_covered_or_self_bound_folder_stays() {
        let table = [
            "22 1 8:2 / / rw - ext4 /dev/sda2 rw",
            // Bound onto itself (services do this), and a folder of the root
            // disk that another disk covers.
            "41 22 8:2 /var/lib/x /var/lib/x rw - ext4 /dev/sda2 rw",
            "42 22 8:2 /data/old /mnt/old rw - ext4 /dev/sda2 rw",
            "43 22 8:9 / /data rw - ext4 /dev/sdb1 rw",
        ];
        assert_eq!(pruned(&table, &[]), [""; 0]);
    }

    #[test]
    fn btrfs_subvolumes_stay_and_snapshot_ones_do_not() {
        // Booted from a snapshot, as openSUSE does.
        let table = [
            "22 1 0:25 /@/.snapshots/1/snapshot / rw - btrfs /dev/sda2 rw,subvol=/@/.snapshots/1/snapshot",
            "30 22 0:25 /@/home /home rw - btrfs /dev/sda2 rw",
            "31 22 0:25 /@/.snapshots /.snapshots rw - btrfs /dev/sda2 rw",
            "32 22 0:25 /@snapshots /home/snaps rw - btrfs /dev/sda2 rw",
            "33 22 0:25 /@snapshots/restored /srv rw - btrfs /dev/sda2 rw",
            // The same name on another file system says nothing.
            "34 22 8:1 /.snapshots /mnt/usb rw - ext4 /dev/sdc1 rw",
        ];
        assert_eq!(pruned(&table, &[]), ["/.snapshots", "/home/snaps"]);
        // The top of the file system also mounted: of it only what shows
        // nowhere else is indexed.
        let table = [
            "22 1 0:25 /@ / rw - btrfs /dev/sda2 rw",
            "30 22 0:25 /@home /home rw - btrfs /dev/sda2 rw",
            "31 22 0:25 / /mnt/top rw - btrfs /dev/sda2 rw",
            "32 22 0:25 /@snapshots /.snapshots rw - btrfs /dev/sda2 rw",
        ];
        assert_eq!(pruned(&table, &[]), ["/.snapshots", "/mnt/top/@", "/mnt/top/@home", "/mnt/top/@snapshots"]);
    }

    #[test]
    fn snapshots_are_known_by_their_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(SNAPSHOTS);
        // A folder of the user's with that name.
        std::fs::create_dir_all(dir.join("2024/snapshot")).unwrap();
        std::fs::create_dir_all(dir.join("notes")).unwrap();
        assert!(!in_snapshots(&dir) && !in_snapshots(&dir.join("notes")));
        std::fs::create_dir_all(dir.join("7/snapshot/etc")).unwrap();
        std::fs::write(dir.join("7/info.xml"), b"<snapshot/>").unwrap();
        assert!(in_snapshots(&dir) && in_snapshots(&dir.join("7/snapshot/etc")));
        assert!(!in_snapshots(tmp.path()));
        let shift = tmp.path().join(TIMESHIFT);
        std::fs::create_dir_all(shift.join("snapshots/2026-12-31_00-00-01/@")).unwrap();
        assert!(!in_snapshots(&shift));
        std::fs::write(shift.join("snapshots/2026-12-31_00-00-01/info.json"), b"{}").unwrap();
        assert!(in_snapshots(&shift.join("snapshots")));
    }
}
