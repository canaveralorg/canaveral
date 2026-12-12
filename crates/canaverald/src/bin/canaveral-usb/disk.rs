use serde::Serialize;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Disk {
    pub id: String,
    pub model: String,
    pub serial: String,
    pub bytes: u64,
    #[cfg(target_os = "linux")]
    #[serde(skip)]
    identity: Identity,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Eq, PartialEq)]
struct Identity {
    name: String,
    sequence: u64,
    device: DeviceNumber,
    sysfs: std::path::PathBuf,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeviceNumber(u32, u32);

#[cfg(target_os = "linux")]
pub use linux::{install, inventory};

#[cfg(not(target_os = "linux"))]
pub fn inventory() -> std::io::Result<Vec<Disk>> {
    Err(unsupported())
}

#[cfg(not(target_os = "linux"))]
pub fn install(_: &Disk) -> std::io::Result<()> {
    Err(unsupported())
}

#[cfg(not(target_os = "linux"))]
fn unsupported() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "USB installation requires Linux",
    )
}

#[cfg(any(target_os = "linux", test))]
mod checks {
    use super::DeviceNumber;
    use ring::digest::{Context, SHA256};
    use serde::Deserialize;
    use std::fs::File;
    use std::io::{self, Read, Seek, SeekFrom, Write};

    pub const SECTOR: u64 = 512;
    const BUFFER_SIZE: usize = 64 * 1024;

    // Linux direct I/O requires an aligned buffer, offset and length.
    #[repr(align(4096))]
    pub struct Buffer(pub [u8; BUFFER_SIZE]);

    impl Default for Buffer {
        fn default() -> Self {
            Self([0; BUFFER_SIZE])
        }
    }

    #[derive(Deserialize)]
    pub struct Listing {
        pub blockdevices: Vec<Device>,
    }

    #[derive(Deserialize)]
    pub struct Device {
        pub kname: String,
        #[serde(rename = "type")]
        kind: String,
        tran: Option<String>,
        hotplug: bool,
        pub model: Option<String>,
        pub serial: Option<String>,
        #[serde(rename = "maj:min")]
        pub number: String,
    }

    impl Device {
        pub fn safe_name(&self) -> bool {
            let name = self.kname.as_bytes();
            !name.is_empty()
                && name.len() <= 24
                && name[0].is_ascii_lowercase()
                && name
                    .iter()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        }

        pub fn eligible(&self, subsystem: &str) -> bool {
            let internal = match self.tran.as_deref() {
                Some("ata" | "sata" | "sas" | "spi") => subsystem == "scsi",
                Some("nvme") => subsystem == "nvme",
                Some("virtio") | None => subsystem == "virtio",
                _ => false,
            };
            self.safe_name() && self.kind == "disk" && !self.hotplug && internal
        }
    }

    pub fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    pub fn device_number(value: &str) -> io::Result<DeviceNumber> {
        let (major, minor) = value
            .split_once(':')
            .ok_or_else(|| invalid("invalid device number"))?;
        Ok(DeviceNumber(
            major.parse().map_err(|_| invalid("invalid major number"))?,
            minor.parse().map_err(|_| invalid("invalid minor number"))?,
        ))
    }

    pub fn mounted_devices(mountinfo: &str) -> io::Result<Vec<DeviceNumber>> {
        if mountinfo.is_empty() {
            return Err(invalid("mount information is missing"));
        }
        mountinfo
            .lines()
            .map(|line| {
                let (mount, source) = line
                    .split_once(" - ")
                    .ok_or_else(|| invalid("invalid mount information"))?;
                if source.split_whitespace().count() != 3 {
                    return Err(invalid("invalid mount source"));
                }
                device_number(
                    mount
                        .split_whitespace()
                        .nth(2)
                        .ok_or_else(|| invalid("missing mount device number"))?,
                )
            })
            .collect()
    }

    #[derive(Clone, Copy)]
    pub struct Image {
        pub bytes: u64,
        pub digest: [u8; 32],
    }

    impl Image {
        pub fn parse(size: &str, digest: &str) -> io::Result<Self> {
            let size = size.trim();
            let bytes = size
                .parse::<u64>()
                .ok()
                .filter(|&bytes| {
                    size.bytes().all(|byte| byte.is_ascii_digit())
                        && bytes > 0
                        && bytes % SECTOR == 0
                })
                .ok_or_else(|| invalid("invalid node image size"))?;
            let digest = digest.trim().as_bytes();
            if digest.len() != 64 || !digest.iter().all(u8::is_ascii_hexdigit) {
                return Err(invalid("invalid node image SHA-256"));
            }
            let mut sha256 = [0; 32];
            for (output, pair) in sha256.iter_mut().zip(digest.as_chunks::<2>().0) {
                let hex = |byte: u8| (byte as char).to_digit(16).unwrap_or_default() as u8;
                *output = (hex(pair[0]) << 4) | hex(pair[1]);
            }
            Ok(Self {
                bytes,
                digest: sha256,
            })
        }

        fn check(&self, digest: Context) -> io::Result<()> {
            if digest.finish().as_ref() != self.digest.as_slice() {
                return Err(invalid("node image SHA-256 mismatch"));
            }
            Ok(())
        }
    }

    pub fn read_chunks(
        reader: &mut impl Read,
        mut bytes: u64,
        mut handle: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut buffer = Buffer::default();
        while bytes > 0 {
            let len = bytes.min(BUFFER_SIZE as u64) as usize;
            reader.read_exact(&mut buffer.0[..len])?;
            handle(&buffer.0[..len])?;
            bytes -= len as u64;
        }
        Ok(())
    }

    pub fn require_zero(reader: &mut impl Read, bytes: u64) -> io::Result<()> {
        read_chunks(reader, bytes, |chunk| {
            if chunk.iter().any(|&byte| byte != 0) {
                return Err(invalid("disk contains existing data"));
            }
            Ok(())
        })
    }

    pub fn stage_image(input: &mut impl Read, stage: &mut File, image: Image) -> io::Result<()> {
        let mut digest = Context::new(&SHA256);
        read_chunks(input, image.bytes, |chunk| {
            digest.update(chunk);
            if chunk.iter().all(|&byte| byte == 0) {
                stage.seek(SeekFrom::Current(chunk.len() as i64))?;
            } else {
                stage.write_all(chunk)?;
            }
            Ok(())
        })?;
        if input.read(&mut [0])? != 0 {
            return Err(invalid("node image exceeds its declared size"));
        }
        image.check(digest)?;
        stage.set_len(image.bytes)?;
        stage.seek(SeekFrom::Start(0))?;
        Ok(())
    }

    pub fn write_image(stage: &mut File, target: &mut File, image: Image) -> io::Result<()> {
        target.seek(SeekFrom::Start(0))?;
        read_chunks(stage, image.bytes, |chunk| target.write_all(chunk))?;
        target.sync_all()?;
        target.seek(SeekFrom::Start(0))?;
        verify_written_image(target, image)
    }

    pub fn verify_written_image(input: &mut impl Read, image: Image) -> io::Result<()> {
        let mut digest = Context::new(&SHA256);
        read_chunks(input, image.bytes, |chunk| {
            digest.update(chunk);
            Ok(())
        })?;
        image.check(digest)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::checks::{
        device_number, invalid, mounted_devices, require_zero, stage_image, write_image, Device,
        Image, Listing, SECTOR,
    };
    use super::{DeviceNumber, Disk, Identity};
    use rustix::fs::{self, Mode, OFlags};
    use std::fs::{canonicalize, read_dir, read_link, read_to_string, File};
    use std::io::{self, Read, Seek, SeekFrom};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::path::Path;
    use std::process::{self, Command, Stdio};

    const PAYLOAD: &str = "/usr/lib/canaveral-os";
    const SYS_BLOCK: &str = "/sys/class/block";
    const LSBLK: &str = "/usr/bin/lsblk";
    const BLKID: &str = "/usr/sbin/blkid";
    const ZSTD: &str = "/usr/bin/zstd";

    pub fn inventory() -> io::Result<Vec<Disk>> {
        let image = Image::parse(&sidecar("node.size")?, &sidecar("node.sha256")?)?;
        let listing = list_devices()?;
        let mut disks = Vec::new();
        for row in &listing.blockdevices {
            let candidate = (|| {
                let disk = snapshot(&listing, &row.kname)?;
                if disk.bytes < image.bytes {
                    return Err(invalid("disk is too small"));
                }
                let mut fd = open_disk(&disk, OFlags::RDONLY)?;
                check_open_disk(&mut fd, &disk)?;
                probe_blank(&mut fd, disk.bytes)?;
                require_same_disk(&disk, &listing)?;
                Ok::<_, io::Error>(disk)
            })();
            if let Ok(disk) = candidate {
                disks.push(disk);
            }
        }
        disks.sort_by(|first, second| first.id.cmp(&second.id));
        Ok(disks)
    }

    /// Call only after exact confirmation on the installer's physical keyboard.
    pub fn install(disk: &Disk) -> io::Result<()> {
        require_same_disk(disk, &list_devices()?)?;
        let image = Image::parse(&sidecar("node.size")?, &sidecar("node.sha256")?)?;
        if image.bytes > disk.bytes {
            return Err(invalid("node image does not fit the disk"));
        }
        let mut stage = verified_stage(image)?;

        let listing = list_devices()?;
        require_same_disk(disk, &listing)?;
        let mut fd = open_disk(disk, OFlags::RDWR)?;
        check_open_disk(&mut fd, disk)?;
        probe_blank(&mut fd, disk.bytes)?;
        require_same_disk(disk, &listing)?;

        // Signature probes have a finite set of formats. An exhaustive read also
        // protects unrecognised data and prevents writes after a read error.
        fd.seek(SeekFrom::Start(0))?;
        require_zero(&mut fd, disk.bytes)?;
        require_same_disk(disk, &list_devices()?)?;
        check_open_disk(&mut fd, disk)?;
        write_image(&mut stage, &mut fd, image)
    }

    fn command(path: &str) -> Command {
        let mut command = Command::new(path);
        command.env_clear().env("LC_ALL", "C");
        command
    }

    fn list_devices() -> io::Result<Listing> {
        let output = command(LSBLK)
            .args([
                "--json",
                "--list",
                "--nodeps",
                "--output",
                "KNAME,TYPE,TRAN,HOTPLUG,MODEL,SERIAL,MAJ:MIN",
            ])
            .output()?;
        if !output.status.success() || !output.stderr.is_empty() {
            return Err(invalid("lsblk could not identify the disks"));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    fn snapshot(listing: &Listing, name: &str) -> io::Result<Disk> {
        let mut matches = listing.blockdevices.iter().filter(|row| row.kname == name);
        let row = matches
            .next()
            .ok_or_else(|| invalid("disk is no longer present"))?;
        if matches.next().is_some() {
            return Err(invalid("disk name is ambiguous"));
        }
        snapshot_row(row)
    }

    fn snapshot_row(row: &Device) -> io::Result<Disk> {
        // Validate the name before using it as a path component.
        if !row.safe_name() {
            return Err(invalid("invalid kernel disk name"));
        }
        let name = &row.kname;
        let sysfs = canonicalize(Path::new(SYS_BLOCK).join(name))?;
        if !sysfs.starts_with("/sys/devices")
            || sysfs.file_name() != Some(std::ffi::OsStr::new(name))
        {
            return Err(invalid("invalid sysfs disk path"));
        }
        let subsystem = read_link(sysfs.join("device/subsystem"))?;
        let subsystem = subsystem
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("unknown disk subsystem"))?;
        if !row.eligible(subsystem) || external_bus(&sysfs)? {
            return Err(invalid("disk transport is not internal"));
        }
        let device = device_number(read_to_string(sysfs.join("dev"))?.trim())?;
        if device != device_number(&row.number)?
            || canonicalize(Path::new("/sys/dev/block").join(&row.number))? != sysfs
        {
            return Err(invalid("disk device number changed"));
        }
        let sequence = read_number(&sysfs, "diskseq")?;
        if sequence == 0
            || read_number(&sysfs, "ro")? != 0
            || read_number(&sysfs, "removable")? != 0
            || read_number(&sysfs, "queue/logical_block_size")? != SECTOR
            || sysfs.join("partition").try_exists()?
        {
            return Err(invalid(
                "disk is not writable with 512-byte logical sectors",
            ));
        }
        let bytes = read_number(&sysfs, "size")?
            .checked_mul(SECTOR)
            .filter(|&bytes| bytes > 0)
            .ok_or_else(|| invalid("invalid disk capacity"))?;
        if read_dir(sysfs.join("holders"))?
            .next()
            .transpose()?
            .is_some()
        {
            return Err(invalid("disk has holders"));
        }
        for entry in read_dir(&sysfs)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && entry.path().join("partition").try_exists()? {
                return Err(invalid("disk has partitions"));
            }
        }
        if mounted_devices(&read_to_string("/proc/self/mountinfo")?)?.contains(&device) {
            return Err(invalid("disk is mounted"));
        }
        if read_number(&sysfs, "diskseq")? != sequence {
            return Err(invalid("disk changed during inspection"));
        }
        Ok(Disk {
            id: format!("{name}-{sequence}"),
            model: label(row.model.as_deref()),
            serial: label(row.serial.as_deref()),
            bytes,
            identity: Identity {
                name: name.clone(),
                sequence,
                device,
                sysfs,
            },
        })
    }

    fn external_bus(path: &Path) -> io::Result<bool> {
        for parent in path
            .ancestors()
            .take_while(|path| path.starts_with("/sys/devices"))
        {
            let subsystem = match read_link(parent.join("subsystem")) {
                Ok(subsystem) => subsystem,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            match subsystem.file_name().and_then(|name| name.to_str()) {
                Some("usb" | "thunderbolt" | "firewire") => return Ok(true),
                Some("pci") => match read_to_string(parent.join("removable")) {
                    Ok(value) if value.trim() == "removable" => return Ok(true),
                    Ok(value) if matches!(value.trim(), "fixed" | "unknown") => {}
                    Ok(_) => return Err(invalid("ambiguous PCI removability")),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                },
                _ => {}
            }
        }
        Ok(false)
    }

    fn read_number(path: &Path, field: &str) -> io::Result<u64> {
        read_to_string(path.join(field))?
            .trim()
            .parse()
            .map_err(|_| invalid("invalid sysfs disk attribute"))
    }

    fn label(value: Option<&str>) -> String {
        value
            .unwrap_or_default()
            .chars()
            .filter(|char| char.is_ascii_graphic() || *char == ' ')
            .take(128)
            .collect()
    }

    fn require_same_disk(disk: &Disk, listing: &Listing) -> io::Result<()> {
        let current = snapshot(listing, &disk.identity.name)?;
        if *disk != current {
            return Err(invalid("disk identity or capacity changed"));
        }
        Ok(())
    }

    fn open_disk(disk: &Disk, mode: OFlags) -> io::Result<File> {
        let dev = fs::open(
            "/dev",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let fd = fs::openat(
            dev,
            disk.identity.name.as_str(),
            mode | OFlags::EXCL
                | OFlags::NOFOLLOW
                | OFlags::NOCTTY
                | OFlags::DIRECT
                | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(fd.into())
    }

    fn check_open_disk(fd: &mut File, disk: &Disk) -> io::Result<()> {
        // The sysfs disk sequence is checked both before and after the
        // exclusive open. While it matches, this descriptor's block device
        // number ties it to the same kernel disk.
        let meta = fd.metadata()?;
        let device = meta.rdev();
        if !meta.file_type().is_block_device()
            || DeviceNumber(fs::major(device), fs::minor(device)) != disk.identity.device
            || u64::from(fs::ioctl_blksszget(&*fd)?) != SECTOR
            || fd.seek(SeekFrom::End(0))? != disk.bytes
        {
            return Err(invalid("opened device does not match the confirmed disk"));
        }
        Ok(())
    }

    fn probe_blank(fd: &mut File, bytes: u64) -> io::Result<()> {
        let proc_fd = format!("/proc/{}/fd/{}", process::id(), fd.as_raw_fd());
        let output = command(BLKID).args(["-p", "--", &proc_fd]).output()?;
        // blkid -p returns 2 for no recognized signature and 8 for ambiguity.
        if output.status.code() != Some(2) || !output.stdout.is_empty() || !output.stderr.is_empty()
        {
            return Err(invalid("disk has a signature or could not be probed"));
        }

        let edge = bytes.min(64 * 1024);
        fd.seek(SeekFrom::Start(0))?;
        require_zero(fd, edge)?;
        fd.seek(SeekFrom::Start(bytes - edge))?;
        require_zero(fd, edge)
    }

    fn payload_file(name: &str) -> io::Result<File> {
        let fd = fs::open(
            Path::new(PAYLOAD).join(name),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let file = File::from(fd);
        if !file.metadata()?.is_file() {
            return Err(invalid("node image payload is not a regular file"));
        }
        Ok(file)
    }

    fn sidecar(name: &str) -> io::Result<String> {
        let mut text = String::new();
        payload_file(name)?.take(129).read_to_string(&mut text)?;
        if text.len() > 128 {
            return Err(invalid("node image metadata is too large"));
        }
        Ok(text)
    }

    fn verified_stage(image: Image) -> io::Result<File> {
        let mut stage = tempfile::tempfile_in("/var/lib/canaveral-stage")?;
        let mut child = command(ZSTD)
            .args(["--decompress", "--stdout", "--quiet"])
            .stdin(payload_file("node.zst")?)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let result = child
            .stdout
            .take()
            .ok_or_else(|| invalid("node image decompression output is missing"))
            .and_then(|mut output| stage_image(&mut output, &mut stage, image));
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        result?;
        if !status.success() {
            return Err(invalid("node image decompression failed"));
        }
        Ok(stage)
    }
}

#[cfg(test)]
mod tests {
    use super::checks::{
        device_number, mounted_devices, require_zero, stage_image, verify_written_image,
        write_image, Image, Listing,
    };
    use super::DeviceNumber;
    use ring::digest::{digest, SHA256};
    use serde_json::json;
    use std::fs::File;
    use std::io::{Cursor, Read, Seek, SeekFrom, Write};

    #[test]
    fn selects_only_internal_whole_disks_with_safe_kernel_names() {
        let cases = [
            ("sda", "disk", Some("sata"), "scsi", false, true),
            ("nvme0n1", "disk", Some("nvme"), "nvme", false, true),
            ("vda", "disk", None, "virtio", false, true),
            ("sdb", "disk", Some("usb"), "scsi", false, false),
            ("sdc", "disk", Some("sata"), "scsi", true, false),
            ("sdd", "disk", None, "scsi", false, false),
            ("sde", "disk", Some("iscsi"), "scsi", false, false),
            ("sda1", "part", Some("sata"), "scsi", false, false),
            ("sda", "disk", Some("sata"), "usb", false, false),
            ("../sda", "disk", Some("sata"), "scsi", false, false),
            ("-sda", "disk", Some("sata"), "scsi", false, false),
        ];
        for (kname, kind, tran, subsystem, hotplug, expected) in cases {
            let listing: Listing = serde_json::from_value(json!({
                "blockdevices": [{
                    "kname": kname, "type": kind, "tran": tran, "hotplug": hotplug,
                    "model": "Disk model", "serial": null, "maj:min": "8:0",
                }]
            }))
            .unwrap();
            let device = &listing.blockdevices[0];
            assert_eq!(device.eligible(subsystem), expected, "{kname}: {tran:?}");
            assert_eq!(device.model.as_deref(), Some("Disk model"));
            assert_eq!(device.serial, None);
            assert_eq!(device_number(&device.number).unwrap(), DeviceNumber(8, 0));
        }
    }

    #[test]
    fn mountinfo_identifies_the_live_disk_by_device_number() {
        let mountinfo = concat!(
            "32 1 0:27 / / rw - overlay overlay rw\n",
            "33 32 8:16 / /run/live\\040medium ro - iso9660 /dev/sdb ro\n",
        );
        assert_eq!(
            mounted_devices(mountinfo).unwrap(),
            [DeviceNumber(0, 27), DeviceNumber(8, 16)]
        );
        assert!(mounted_devices("33 32 unknown / / rw - ext4 /dev/sda rw").is_err());
        assert!(mounted_devices("").is_err());
    }

    fn image_for(bytes: &[u8]) -> Image {
        let hex: String = digest(&SHA256, bytes)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Image::parse(&bytes.len().to_string(), &hex).unwrap()
    }

    #[test]
    fn blank_check_rejects_nonzero_bytes_and_short_reads() {
        assert!(require_zero(&mut &vec![0; 512][..], 512).is_ok());
        let mut bytes = vec![0; 512];
        bytes[511] = 1;
        assert!(require_zero(&mut bytes.as_slice(), 512).is_err());
        assert!(require_zero(&mut &[0; 511][..], 512).is_err());
    }

    #[test]
    fn stage_rejects_short_oversized_and_corrupt_payloads() {
        let clean = vec![0x31; 512];
        let image = image_for(&clean);
        let mut stage = tempfile::tempfile().unwrap();
        assert!(stage_image(&mut &clean[..511], &mut stage, image).is_err());
        let mut oversized = clean.clone();
        oversized.push(0);
        assert!(stage_image(&mut oversized.as_slice(), &mut stage, image).is_err());
        assert!(stage_image(&mut &[0x32; 512][..], &mut stage, image).is_err());
    }

    #[test]
    fn verifies_exact_written_bytes_and_detects_readback_corruption() {
        let mut bytes = vec![0; 65536 + 512];
        bytes[65536] = 1;
        let image = image_for(&bytes);
        let mut stage = tempfile::tempfile().unwrap();
        stage_image(&mut bytes.as_slice(), &mut stage, image).unwrap();
        let mut target: File = tempfile::tempfile().unwrap();
        target.set_len(image.bytes).unwrap();
        target.seek(SeekFrom::Start(image.bytes)).unwrap();
        target.write_all(b"untouched").unwrap();

        write_image(&mut stage, &mut target, image).unwrap();
        target.seek(SeekFrom::Start(0)).unwrap();
        let mut actual = Vec::new();
        target.read_to_end(&mut actual).unwrap();
        bytes.extend_from_slice(b"untouched");
        assert_eq!(actual, bytes);

        actual[42] = 7;
        assert!(verify_written_image(&mut Cursor::new(actual), image).is_err());
        assert!(verify_written_image(&mut &bytes[..1024], image).is_err());
    }
}
