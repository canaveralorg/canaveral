use super::Slot;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use tokio::net::{UnixListener, UnixStream};

pub(super) struct Endpoints {
    source: Endpoint,
    destination: Endpoint,
}

impl Endpoints {
    pub(super) fn bind(directory: &Path) -> io::Result<Self> {
        let directory = private_directory(directory)?;
        Ok(Self {
            source: Endpoint::bind(socket_path(&directory, Slot::Source))?,
            destination: Endpoint::bind(socket_path(&directory, Slot::Destination))?,
        })
    }

    pub(super) async fn accept(&self, slot: Slot) -> io::Result<UnixStream> {
        let endpoint = match slot {
            Slot::Source => &self.source,
            Slot::Destination => &self.destination,
        };
        let (stream, _) = endpoint.listener.accept().await?;
        check_peer(stream)
    }

    pub(super) async fn connect(directory: &Path, slot: Slot) -> io::Result<UnixStream> {
        let directory = private_directory(directory)?;
        let stream = UnixStream::connect(socket_path(&directory, slot)).await?;
        check_peer(stream)
    }
}

fn private_directory(directory: &Path) -> io::Result<PathBuf> {
    if !directory.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "endpoint directory must be absolute",
        ));
    }
    // Strip trailing slashes and dot components so lstat sees a final symlink.
    let directory: PathBuf = directory.components().collect();
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir()
        || metadata.mode() & 0o7777 != 0o700
        || metadata.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "endpoint directory must be owned by the effective user and have mode 0700",
        ));
    }
    Ok(directory)
}

fn socket_path(directory: &Path, slot: Slot) -> PathBuf {
    directory.join(match slot {
        Slot::Source => "source.sock",
        Slot::Destination => "destination.sock",
    })
}

fn check_peer(stream: UnixStream) -> io::Result<UnixStream> {
    if stream.peer_cred()?.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "endpoint peer must have the same effective user ID",
        ));
    }
    Ok(stream)
}

struct Endpoint {
    listener: UnixListener,
    _path: BoundPath,
}

impl Endpoint {
    fn bind(path: PathBuf) -> io::Result<Self> {
        // Bind refuses any existing entry. Arm cleanup before registering with Tokio.
        let listener = std::os::unix::net::UnixListener::bind(&path)?;
        let metadata = fs::symlink_metadata(&path)?;
        let bound_path = BoundPath {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener: UnixListener::from_std(listener)?,
            _path: bound_path,
        })
    }
}

struct BoundPath {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Drop for BoundPath {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.file_type().is_socket()
                && metadata.dev() == self.device
                && metadata.ino() == self.inode
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[tokio::test]
async fn move_endpoints_require_private_distinct_sockets() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let root = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    let directory = root.path().join("endpoints");
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Endpoints::bind(&directory).is_err());
    assert!(Endpoints::bind(Path::new(".")).is_err());

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let alias = root.path().join("alias");
    symlink(&directory, &alias).unwrap();
    assert!(Endpoints::bind(&alias.join(".")).is_err());

    let source_path = directory.join("source.sock");
    let destination_path = directory.join("destination.sock");
    let occupied = std::os::unix::net::UnixListener::bind(&destination_path).unwrap();
    let original_inode = fs::symlink_metadata(&destination_path).unwrap().ino();
    assert!(Endpoints::bind(&directory).is_err());
    assert!(!source_path.exists());
    assert_eq!(
        fs::symlink_metadata(&destination_path).unwrap().ino(),
        original_inode
    );
    drop(occupied);
    fs::remove_file(&destination_path).unwrap();

    let endpoints = Endpoints::bind(&directory).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        assert!(Endpoints::connect(&alias, Slot::Source).await.is_err());
        let mut source = Endpoints::connect(&directory, Slot::Source).await.unwrap();
        let mut destination = Endpoints::connect(&directory, Slot::Destination)
            .await
            .unwrap();
        source.write_all(b"s").await.unwrap();
        destination.write_all(b"d").await.unwrap();
        let mut source_peer = endpoints.accept(Slot::Source).await.unwrap();
        let mut destination_peer = endpoints.accept(Slot::Destination).await.unwrap();
        assert_eq!(source_peer.read_u8().await.unwrap(), b's');
        assert_eq!(destination_peer.read_u8().await.unwrap(), b'd');
    })
    .await
    .unwrap();
    drop(endpoints);
    assert!(!source_path.exists());
    assert!(!destination_path.exists());

    let endpoints = Endpoints::bind(&directory).unwrap();
    let replacement_path = directory.join("replacement.sock");
    let _replacement = std::os::unix::net::UnixListener::bind(&replacement_path).unwrap();
    let replacement_inode = fs::symlink_metadata(&replacement_path).unwrap().ino();
    fs::rename(&replacement_path, &source_path).unwrap();
    drop(endpoints);
    assert_eq!(
        fs::symlink_metadata(&source_path).unwrap().ino(),
        replacement_inode
    );
    assert!(!destination_path.exists());
}
