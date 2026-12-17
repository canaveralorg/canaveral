//! Keep the native Unix socket paths short and cleanup exact to the permit.
use super::{fs, io, private_file, Fingerprint, Path, PathBuf, Slot};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

fn owned_path(root: &Path, slot: Slot) -> PathBuf {
    let encoded = serialize(slot);
    let digest = Fingerprint::of(&encoded);
    root.join(URL_SAFE_NO_PAD.encode(&digest.bytes()[..16]))
}

fn serialize(slot: Slot) -> Vec<u8> {
    serde_json::to_vec(&slot).expect("fixed session identity")
}

pub(super) fn prepare(root: &Path, slot: Slot) -> io::Result<PathBuf> {
    let path = owned_path(root, slot);
    private_file::private_state_dir(&path)?;
    fs::File::open(root.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    let marker = path.join("permit");
    let expected = serialize(slot);
    match private_file::read_owned_credential(&marker) {
        Ok(data) if data.as_bytes() == expected => {}
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if fs::read_dir(&path)?.next().is_some() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            private_file::write_durable(&marker, &expected, false)?;
        }
        Err(error) => return Err(error),
    }
    Ok(path)
}

pub(super) fn retire(root: &Path, slot: Slot) -> io::Result<()> {
    let path = owned_path(root, slot);
    // The full identity fits on the cleanup path, which holds no sockets.
    let retired = root.join(format!(
        "retired-{}-{}-{}",
        slot.installation, slot.epoch, slot.permit
    ));
    if path.try_exists()? {
        let marker = private_file::read_owned_credential(&path.join("permit"))?;
        if marker.as_bytes() != serialize(slot) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::rename(&path, &retired)?;
        fs::File::open(root)?.sync_all()?;
    }
    match fs::remove_dir_all(&retired) {
        Ok(()) => fs::File::open(root)?.sync_all(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use uuid::Uuid;

    #[test]
    fn installed_scope_socket_paths_fit_and_cleanup_uses_exact_permit() {
        let slot = Slot {
            installation: Uuid::new_v4(),
            epoch: u64::MAX,
            permit: u64::MAX,
        };
        let root = Path::new("/var/lib/canaveral-supervisor/vm");
        let directory = owned_path(root, slot).join(Uuid::new_v4().to_string());
        for socket in ["watch.sock", "agent.sock", "qmp.sock"] {
            assert!(directory.join(socket).as_os_str().len() < 108);
        }
        let temporary = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let root = temporary.path();
        let other = Slot {
            permit: slot.permit - 1,
            ..slot
        };
        let path = prepare(root, slot).unwrap();
        let unaffected = prepare(root, other).unwrap();
        private_file::write_durable(&path.join("permit"), &serialize(other), true).unwrap();
        assert_eq!(
            retire(root, slot).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(path.exists());
        private_file::write_durable(&path.join("permit"), &serialize(slot), true).unwrap();
        retire(root, slot).unwrap();
        retire(root, slot).unwrap();
        assert!(!path.exists());
        assert!(unaffected.exists());
    }
}
