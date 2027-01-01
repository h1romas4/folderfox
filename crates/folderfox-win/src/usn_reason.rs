//! Meaning of USN journal reason bits and journal error codes. Plain numbers,
//! so that the rules are tested on every system.

/// Whether a record changes the names listed in its parent folder.
pub fn names_changed(reason: u32) -> bool {
    // FILE_CREATE, FILE_DELETE, RENAME_OLD/NEW_NAME, HARD_LINK_CHANGE, REPARSE_POINT_CHANGE.
    reason & (0x100 | 0x200 | 0x1000 | 0x2000 | 0x1_0000 | 0x10_0000) != 0
}

/// Whether a record is a folder that appeared under its name: created or
/// renamed into place. It may stand where another folder of that name was.
pub fn folder_moved_in(reason: u32, attributes: u32) -> bool {
    // FILE_ATTRIBUTE_DIRECTORY; FILE_CREATE, RENAME_NEW_NAME.
    attributes & 0x10 != 0 && reason & (0x100 | 0x2000) != 0
}

/// Whether `FSCTL_ENUM_USN_DATA` failed only because there is nothing left.
pub fn enumeration_ended(win32: u32) -> bool {
    win32 == 38 // ERROR_HANDLE_EOF
}

/// Errors of a journal query that mean the volume has no journal.
pub const NO_JOURNAL: [u32; 4] = [
    1,    // ERROR_INVALID_FUNCTION (FAT, exFAT)
    50,   // ERROR_NOT_SUPPORTED
    1178, // ERROR_JOURNAL_DELETE_IN_PROGRESS
    1179, // ERROR_JOURNAL_NOT_ACTIVE
];

#[cfg(test)]
mod tests {
    use super::*;

    const DATA_EXTEND: u32 = 0x2;
    const CLOSE: u32 = 0x8000_0000;
    const DIR: u32 = 0x10;

    #[test]
    fn writes_do_not_change_names() {
        assert!(!names_changed(DATA_EXTEND | CLOSE));
        for name in [0x100, 0x200, 0x1000, 0x2000, 0x1_0000, 0x10_0000] {
            assert!(names_changed(name | DATA_EXTEND), "{name:#x}");
        }
    }

    #[test]
    fn created_and_renamed_folders_are_moved_in() {
        assert!(folder_moved_in(0x2000 | CLOSE, DIR));
        assert!(folder_moved_in(0x100, DIR));
        assert!(!folder_moved_in(0x1000, DIR), "the old name");
        assert!(!folder_moved_in(0x2000, 0x20), "a file");
    }

    #[test]
    fn only_end_of_file_ends_the_enumeration() {
        assert!(enumeration_ended(38));
        assert!(!enumeration_ended(5));
        assert!(!enumeration_ended(1117));
    }
}
