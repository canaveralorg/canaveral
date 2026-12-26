use rustix::{
    fs::{self, SeekFrom, XattrFlags},
    io::Errno,
};
use std::{fs::File, io, os::unix::fs::FileExt};
use uuid::Uuid;

#[cfg(target_os = "linux")]
const ABSENT_XATTR: Errno = Errno::NODATA;
#[cfg(target_os = "macos")]
const ABSENT_XATTR: Errno = Errno::NOATTR;

const FORMAT_MARKER: &str = "user.canaveral.service-filesystem";
const FORMATTING: &[u8] = b"ext4-v1:formatting";
const FORMATTED: &[u8] = b"ext4-v1:ready";
pub(super) fn prepare_ext4(
    disk: &File,
    uuid: Uuid,
    format: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let mut buffer = [0; 32];
    match fs::fgetxattr(disk, FORMAT_MARKER, &mut buffer[..]) {
        Ok(len) if &buffer[..len] == FORMATTED => return check_ext4(disk, uuid),
        Err(error) if error == ABSENT_XATTR => {}
        Ok(_) => {
            return Err(invalid(
                "service volume filesystem initialization is uncertain",
            ))
        }
        Err(error) => return Err(error.into()),
    }
    // A missing marker on a previously written disk cannot authorize formatting.
    match fs::seek(disk, SeekFrom::Data(0)) {
        Err(Errno::NXIO) => {}
        Ok(_) => return Err(invalid("unmarked volume has data")),
        Err(error) => return Err(error.into()),
    }
    fs::fsetxattr(disk, FORMAT_MARKER, FORMATTING, XattrFlags::CREATE)?;
    disk.sync_all()?;
    format()?;
    check_ext4(disk, uuid)?;
    disk.sync_all()?;
    fs::fsetxattr(disk, FORMAT_MARKER, FORMATTED, XattrFlags::REPLACE)?;
    disk.sync_all()
}

fn check_ext4(disk: &File, uuid: Uuid) -> io::Result<()> {
    // Primary superblock magic and UUID. The kernel checks the full filesystem.
    let mut superblock = [0; 0x78];
    disk.read_exact_at(&mut superblock, 1024)?;
    if superblock[0x38..0x3a] != [0x53, 0xef] || &superblock[0x68..0x78] != uuid.as_bytes() {
        return Err(invalid("service volume filesystem identity changed"));
    }
    // ext2 and ext3 share the magic and UUID fields. Require the ext4
    // extent feature selected at format time, also on an existing copy.
    // s_feature_incompat is little-endian at offset 0x60.
    const EXT4_FEATURE_INCOMPAT_EXTENTS: u8 = 0x40;
    if superblock[0x60] & EXT4_FEATURE_INCOMPAT_EXTENTS == 0 {
        return Err(invalid("service volume filesystem lacks ext4 extents"));
    }
    Ok(())
}

pub(super) fn private_mount(info: &str, id: u64) -> bool {
    info.lines()
        .filter_map(|line| line.split_once(" - "))
        .any(|(mount, _)| {
            let mut fields = mount.split_ascii_whitespace();
            fields.next().and_then(|value| value.parse().ok()) == Some(id)
                && !fields.skip(5).any(|field| {
                    field.starts_with("shared:")
                        || field.starts_with("master:")
                        || field.starts_with("propagate_from:")
                        || field == "unbindable"
                })
        })
}

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_header(disk: &File, uuid: Uuid) -> io::Result<()> {
        disk.write_all_at(&[0x53, 0xef], 1024 + 0x38)?;
        disk.write_all_at(uuid.as_bytes(), 1024 + 0x68)
    }

    #[test]
    fn initialized_filesystem_is_reused_and_never_reformatted() {
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        let uuid = Uuid::from_u128(77);
        prepare_ext4(&disk, uuid, || {
            write_header(&disk, uuid)?;
            // File type and extents, as on a freshly formatted service disk.
            disk.write_all_at(&0x42_u32.to_le_bytes(), 1024 + 0x60)
        })
        .unwrap();
        prepare_ext4(&disk, uuid, || panic!("existing filesystem must be reused")).unwrap();
        assert!(prepare_ext4(&disk, Uuid::from_u128(78), || panic!("wrong copy")).is_err());
    }

    #[test]
    fn matching_ext2_is_neither_accepted_nor_reformatted() {
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        let uuid = Uuid::from_u128(77);
        // mke2fs without an explicit type can write ext2 with the same magic,
        // UUID and directory entry file types, but no extents.
        let result = prepare_ext4(&disk, uuid, || {
            write_header(&disk, uuid)?;
            disk.write_all_at(&0x02_u32.to_le_bytes(), 1024 + 0x60)
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut marker = [0; 32];
        let len = fs::fgetxattr(&disk, FORMAT_MARKER, &mut marker[..]).unwrap();
        assert_eq!(&marker[..len], FORMATTING);

        // A previous writer could have marked this disk ready. Hold its data.
        fs::fsetxattr(&disk, FORMAT_MARKER, FORMATTED, XattrFlags::REPLACE).unwrap();
        let result = prepare_ext4(&disk, uuid, || {
            panic!("existing disk must not be formatted")
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn failed_format_and_unmarked_data_are_held() {
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        let uuid = Uuid::from_u128(77);
        let err = prepare_ext4(&disk, uuid, || Err(Errno::NOSPC.into())).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOSPC));
        assert!(prepare_ext4(&disk, uuid, || panic!("interrupted format")).is_err());
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        write_header(&disk, uuid).unwrap();
        assert!(prepare_ext4(&disk, uuid, || panic!("unmarked disk contains data")).is_err());
    }

    #[test]
    fn a_propagating_or_missing_mount_cannot_host_the_disk() {
        let row = "14 1 0:12 / /srv/state rw";
        assert!(private_mount(&format!("{row} - ext4 /dev/test rw"), 14));
        for option in ["shared:4", "master:5", "propagate_from:6", "unbindable"] {
            assert!(!private_mount(
                &format!("{row} {option} - ext4 /dev/test rw"),
                14
            ));
        }
        assert!(!private_mount(&format!("{row} - ext4 /dev/test rw"), 15));
    }
}
