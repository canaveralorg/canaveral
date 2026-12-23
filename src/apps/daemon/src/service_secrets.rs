use std::{
    fmt,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::fs::MetadataExt,
    },
    path::Path,
};

use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305},
    hkdf::{Salt, HKDF_SHA256},
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::private_file;

const KEY_FILE: &str = "service-secrets-wrapping-key";
const KEY_FILE_PREFIX: &[u8] = b"canaveral-service-secrets-key-v1\0";
const KEY_LEN: usize = 32;
const KEY_ID_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const ENVELOPE_VERSION: u8 = 1;
const HEADER_LEN: usize = 1 + KEY_ID_LEN + NONCE_LEN;
const PURPOSE: &[u8] = b"canaveral-service-secrets-custody-v1";

#[derive(Clone, Copy)]
pub(crate) struct SecretContext {
    pub installation_id: Uuid,
    pub project_id: Uuid,
    pub secret_id: Uuid,
    pub value_revision: u64,
}

impl SecretContext {
    fn associated_data(self, header: &[u8]) -> Vec<u8> {
        // UUIDs occupy 16 bytes each and the revision occupies 8 bytes.
        let mut data = Vec::with_capacity(PURPOSE.len() + HEADER_LEN + 56);
        data.extend_from_slice(PURPOSE);
        data.extend_from_slice(header);
        data.extend_from_slice(self.installation_id.as_bytes());
        data.extend_from_slice(self.project_id.as_bytes());
        data.extend_from_slice(self.secret_id.as_bytes());
        data.extend_from_slice(&self.value_revision.to_be_bytes());
        data
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CustodyError {
    KeyUnavailable,
    KeyMismatch,
    InvalidEnvelope,
    SealFailed,
}

pub(crate) struct SecretValue(Zeroizing<Vec<u8>>);

impl SecretValue {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretValue([redacted])")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FileDeliveryError {
    Custody(CustodyError),
    FileUnavailable,
}

pub(crate) struct SecretFile(File);

impl AsFd for SecretFile {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl fmt::Debug for SecretFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretFile([redacted])")
    }
}

pub(crate) struct WrappingKey {
    cipher: LessSafeKey,
    id: [u8; KEY_ID_LEN],
}

impl WrappingKey {
    /// Load the provisioned key from the daemon's private node state directory.
    /// The file contains the purpose marker followed by 32 independent random bytes.
    pub(crate) fn load(state_dir: &Path) -> Result<Self, CustodyError> {
        let unavailable = |_| CustodyError::KeyUnavailable;
        let mut file =
            private_file::open_owned_credential(&state_dir.join(KEY_FILE)).map_err(unavailable)?;
        let mut bytes = Zeroizing::new([0; KEY_FILE_PREFIX.len() + KEY_LEN]);
        let mut trailing = Zeroizing::new([0]);
        file.read_exact(&mut bytes[..]).map_err(unavailable)?;
        if !bytes.starts_with(KEY_FILE_PREFIX)
            || file.read(&mut trailing[..]).map_err(unavailable)? != 0
        {
            return Err(CustodyError::KeyUnavailable);
        }

        let key = Salt::new(HKDF_SHA256, PURPOSE).extract(&bytes[KEY_FILE_PREFIX.len()..]);
        let cipher = key
            .expand(&[b"aead"], &CHACHA20_POLY1305)
            .map(UnboundKey::from)
            .map_err(|_| CustodyError::KeyUnavailable)?;
        let mut id = [0; KEY_ID_LEN];
        key.expand(&[b"key-id"], HKDF_SHA256)
            .and_then(|material| material.fill(&mut id))
            .map_err(|_| CustodyError::KeyUnavailable)?;

        Ok(Self {
            cipher: LessSafeKey::new(cipher),
            id,
        })
    }

    /// V1 is version, key identifier, nonce, ciphertext and authentication tag.
    pub(crate) fn seal(
        &self,
        context: SecretContext,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CustodyError> {
        let mut nonce = [0; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| CustodyError::SealFailed)?;

        let mut envelope =
            Vec::with_capacity(HEADER_LEN + plaintext.len() + self.cipher.algorithm().tag_len());
        envelope.push(ENVELOPE_VERSION);
        envelope.extend_from_slice(&self.id);
        envelope.extend_from_slice(&nonce);
        let aad = context.associated_data(&envelope);

        let mut ciphertext = Zeroizing::new(plaintext.to_vec());
        let tag = self
            .cipher
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut ciphertext,
            )
            .map_err(|_| CustodyError::SealFailed)?;
        envelope.extend_from_slice(&ciphertext);
        envelope.extend_from_slice(tag.as_ref());
        Ok(envelope)
    }

    pub(crate) fn open(
        &self,
        context: SecretContext,
        envelope: &[u8],
    ) -> Result<SecretValue, CustodyError> {
        let Some((header, ciphertext)) = envelope.split_first_chunk::<HEADER_LEN>() else {
            return Err(CustodyError::InvalidEnvelope);
        };
        if header[0] != ENVELOPE_VERSION || ciphertext.len() < self.cipher.algorithm().tag_len() {
            return Err(CustodyError::InvalidEnvelope);
        }
        if header[1..1 + KEY_ID_LEN] != self.id {
            return Err(CustodyError::KeyMismatch);
        }
        let nonce = Nonce::try_assume_unique_for_key(&header[1 + KEY_ID_LEN..])
            .map_err(|_| CustodyError::InvalidEnvelope)?;
        let aad = context.associated_data(header);

        let mut bytes = Zeroizing::new(ciphertext.to_vec());
        let length = self
            .cipher
            .open_in_place(nonce, Aad::from(aad), &mut bytes)
            .map_err(|_| CustodyError::InvalidEnvelope)?
            .len();
        bytes[length..].zeroize();
        bytes.truncate(length);
        Ok(SecretValue(bytes))
    }

    /// Prepare a read-only descriptor for an already authorized service start.
    /// The caller supplies the authorized record context and a private host
    /// runtime directory on volatile storage.
    pub(crate) fn materialize_file(
        &self,
        context: SecretContext,
        envelope: &[u8],
        runtime_dir: &Path,
    ) -> Result<SecretFile, FileDeliveryError> {
        let value = self
            .open(context, envelope)
            .map_err(FileDeliveryError::Custody)?;
        let unavailable = |_| FileDeliveryError::FileUnavailable;
        private_file::private_state_dir(runtime_dir).map_err(unavailable)?;
        let temp = tempfile::NamedTempFile::new_in(runtime_dir).map_err(unavailable)?;
        let reader = private_file::open_owned_credential(temp.path()).map_err(unavailable)?;
        let (mut writer, path) = temp.into_parts();
        path.close().map_err(unavailable)?;

        // Verify both descriptors refer to the unlinked inode before writing
        // any secret bytes. Closing the last descriptor releases the file.
        let written = writer.metadata().map_err(unavailable)?;
        let read = reader.metadata().map_err(unavailable)?;
        if written.nlink() != 0 || (written.dev(), written.ino()) != (read.dev(), read.ino()) {
            return Err(FileDeliveryError::FileUnavailable);
        }
        writer.write_all(value.as_bytes()).map_err(unavailable)?;
        Ok(SecretFile(reader))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };

    const CONTEXT: SecretContext = SecretContext {
        installation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        secret_id: Uuid::from_u128(3),
        value_revision: 4,
    };
    const VALUE: &[u8] = b"synthetic service secret\x00\xff";

    fn private_scratch() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    fn write_key(dir: &Path, byte: u8) {
        let contents = [KEY_FILE_PREFIX, &[byte; KEY_LEN]].concat();
        private_file::write_durable(&dir.join(KEY_FILE), &contents, true).unwrap();
    }

    #[test]
    fn sealed_values_round_trip_after_key_reload() {
        let dir = tempfile::tempdir().unwrap();
        write_key(dir.path(), 5);
        let (sealed, second) = {
            let key = WrappingKey::load(dir.path()).unwrap();
            (
                key.seal(CONTEXT, VALUE).unwrap(),
                key.seal(CONTEXT, VALUE).unwrap(),
            )
        };
        assert_eq!(sealed[0], ENVELOPE_VERSION);
        assert_eq!(sealed[1..1 + KEY_ID_LEN], second[1..1 + KEY_ID_LEN]);
        assert_ne!(
            sealed[1 + KEY_ID_LEN..HEADER_LEN],
            second[1 + KEY_ID_LEN..HEADER_LEN]
        );
        assert!(!sealed.windows(VALUE.len()).any(|window| window == VALUE));

        let key = WrappingKey::load(dir.path()).unwrap();
        let value = key.open(CONTEXT, &sealed).unwrap();
        assert_eq!(value.as_bytes(), VALUE);
        assert_eq!(format!("{value:?}"), "SecretValue([redacted])");
        let empty = key.seal(CONTEXT, &[]).unwrap();
        assert!(key.open(CONTEXT, &empty).unwrap().as_bytes().is_empty());
    }

    #[test]
    fn materialized_secret_is_anonymous_read_only_and_redacted() {
        let dir = private_scratch();
        write_key(dir.path(), 5);
        let key = WrappingKey::load(dir.path()).unwrap();
        let sealed = key.seal(CONTEXT, VALUE).unwrap();
        let runtime_dir = dir.path().join("runtime");
        let mut file = key
            .materialize_file(CONTEXT, &sealed, &runtime_dir)
            .unwrap();

        assert_eq!(format!("{file:?}"), "SecretFile([redacted])");
        let metadata = file.0.metadata().unwrap();
        assert_eq!(metadata.mode() & 0o7777, 0o600);
        assert_eq!(metadata.nlink(), 0);
        let flags = rustix::fs::fcntl_getfl(file.as_fd()).unwrap();
        assert_eq!(
            flags & rustix::fs::OFlags::ACCMODE,
            rustix::fs::OFlags::RDONLY
        );
        assert!(rustix::io::fcntl_getfd(file.as_fd())
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC));
        let mut actual = Vec::new();
        file.0.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, VALUE);
        assert!(fs::read_dir(&runtime_dir).unwrap().next().is_none());
        drop(file);
        assert!(fs::read_dir(&runtime_dir).unwrap().next().is_none());
    }

    #[test]
    fn file_materialization_refuses_a_mismatched_project_or_nonprivate_directory() {
        let dir = private_scratch();
        write_key(dir.path(), 5);
        let key = WrappingKey::load(dir.path()).unwrap();
        let sealed = key.seal(CONTEXT, VALUE).unwrap();
        let runtime_dir = dir.path().join("runtime");
        let other_project = SecretContext {
            project_id: Uuid::from_u128(6),
            ..CONTEXT
        };
        assert_eq!(
            key.materialize_file(other_project, &sealed, &runtime_dir)
                .unwrap_err(),
            FileDeliveryError::Custody(CustodyError::InvalidEnvelope),
        );
        assert!(!runtime_dir.exists());

        fs::create_dir(&runtime_dir).unwrap();
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            key.materialize_file(CONTEXT, &sealed, &runtime_dir)
                .unwrap_err(),
            FileDeliveryError::FileUnavailable,
        );
        assert!(fs::read_dir(&runtime_dir).unwrap().next().is_none());
    }

    #[test]
    fn exact_record_and_envelope_are_authenticated() {
        let dir = tempfile::tempdir().unwrap();
        write_key(dir.path(), 5);
        let key = WrappingKey::load(dir.path()).unwrap();
        let sealed = key.seal(CONTEXT, VALUE).unwrap();
        for context in [
            SecretContext {
                installation_id: Uuid::from_u128(6),
                ..CONTEXT
            },
            SecretContext {
                project_id: Uuid::from_u128(6),
                ..CONTEXT
            },
            SecretContext {
                secret_id: Uuid::from_u128(6),
                ..CONTEXT
            },
            SecretContext {
                value_revision: 5,
                ..CONTEXT
            },
        ] {
            assert_eq!(
                key.open(context, &sealed).unwrap_err(),
                CustodyError::InvalidEnvelope
            );
        }
        for offset in [0, HEADER_LEN - 1, HEADER_LEN, sealed.len() - 1] {
            let mut changed = sealed.clone();
            changed[offset] ^= 1;
            assert_eq!(
                key.open(CONTEXT, &changed).unwrap_err(),
                CustodyError::InvalidEnvelope
            );
        }
        for length in [HEADER_LEN - 1, HEADER_LEN, sealed.len() - 1] {
            assert_eq!(
                key.open(CONTEXT, &sealed[..length]).unwrap_err(),
                CustodyError::InvalidEnvelope
            );
        }
    }

    #[test]
    fn missing_or_mismatched_key_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        assert!(matches!(
            WrappingKey::load(dir.path()),
            Err(CustodyError::KeyUnavailable)
        ));
        assert!(!path.exists());
        write_key(dir.path(), 5);
        let key = WrappingKey::load(dir.path()).unwrap();
        let mut sealed = key.seal(CONTEXT, VALUE).unwrap();

        write_key(dir.path(), 6);
        let other_key = WrappingKey::load(dir.path()).unwrap();
        assert_eq!(
            other_key.open(CONTEXT, &sealed).unwrap_err(),
            CustodyError::KeyMismatch
        );
        sealed[1..1 + KEY_ID_LEN].copy_from_slice(&other_key.id);
        assert_eq!(
            other_key.open(CONTEXT, &sealed).unwrap_err(),
            CustodyError::InvalidEnvelope
        );
    }

    #[test]
    fn key_file_requires_exact_purpose_length_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        let hostname_file = dir.path().join("hostname-wrapping-key");
        private_file::write_durable(&hostname_file, &[5; KEY_LEN], false).unwrap();
        assert!(matches!(
            WrappingKey::load(dir.path()),
            Err(CustodyError::KeyUnavailable)
        ));

        for bytes in [
            vec![5; KEY_LEN],
            [KEY_FILE_PREFIX, &[5; KEY_LEN - 1]].concat(),
            [KEY_FILE_PREFIX, &[5; KEY_LEN + 1]].concat(),
        ] {
            private_file::write_durable(&path, &bytes, true).unwrap();
            assert!(matches!(
                WrappingKey::load(dir.path()),
                Err(CustodyError::KeyUnavailable)
            ));
        }
        write_key(dir.path(), 5);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            WrappingKey::load(dir.path()),
            Err(CustodyError::KeyUnavailable)
        ));

        write_key(dir.path(), 5);
        let renamed = dir.path().join("key-target");
        fs::rename(&path, &renamed).unwrap();
        symlink(renamed, path).unwrap();
        assert!(matches!(
            WrappingKey::load(dir.path()),
            Err(CustodyError::KeyUnavailable)
        ));
    }
}
