use serde_json::Value;

/// Collects local hardware telemetry. The caller runs this synchronous read on a blocking task.
pub(crate) fn snapshot() -> Value {
    #[cfg(target_os = "linux")]
    {
        linux::snapshot(std::path::Path::new("/proc"), std::path::Path::new("/sys"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Value::Null
    }
}

#[cfg(any(target_os = "linux", test))]
mod linux {
    use serde_json::{json, Value};
    use std::{
        fs::{self, File},
        io::Read,
        path::{Path, PathBuf},
    };

    const ATTRIBUTE_BYTES: u64 = 256;
    const CPUINFO_BYTES: u64 = 2 * 1024 * 1024;
    const DIRECTORY_ENTRIES: usize = 128;

    pub(super) fn snapshot(proc: &Path, sys: &Path) -> Value {
        let cpuinfo = read(&proc.join("cpuinfo"), CPUINFO_BYTES).unwrap_or_default();
        let meminfo = read(&proc.join("meminfo"), 16 * 1024).unwrap_or_default();
        let logical_cpus = read(&sys.join("devices/system/cpu/online"), 16 * 1024)
            .as_deref()
            .and_then(online_cpu_count)
            .unwrap_or_else(|| colon_fields(&cpuinfo, "processor").count() as u64);

        json!({
            "cpuModel": colon_fields(&cpuinfo, "model name")
                .chain(colon_fields(&cpuinfo, "Processor"))
                .find_map(clean_text),
            "logicalCpus": logical_cpus,
            "uptimeSeconds": attribute(&proc.join("uptime")).as_deref().and_then(uptime_seconds),
            "loadAverage": attribute(&proc.join("loadavg")).as_deref().and_then(load_average),
            "memoryTotalBytes": memory_bytes(&meminfo, "MemTotal"),
            "memoryAvailableBytes": memory_bytes(&meminfo, "MemAvailable"),
            "disks": disks(&sys.join("block")),
            "interfaces": interfaces(&sys.join("class/net")),
            "temperatures": temperatures(sys),
        })
    }

    fn read(path: &Path, limit: u64) -> Option<String> {
        let mut text = String::new();
        File::open(path)
            .ok()?
            .take(limit + 1)
            .read_to_string(&mut text)
            .ok()?;
        (text.len() as u64 <= limit).then_some(text)
    }

    fn clean_text(text: &str) -> Option<&str> {
        let text = text.trim();
        (!text.is_empty()
            && text.len() as u64 <= ATTRIBUTE_BYTES
            && !text.chars().any(char::is_control))
        .then_some(text)
    }

    fn attribute(path: &Path) -> Option<String> {
        clean_text(&read(path, ATTRIBUTE_BYTES)?).map(str::to_owned)
    }

    fn colon_fields<'a>(cpuinfo: &'a str, field: &'a str) -> impl Iterator<Item = &'a str> {
        cpuinfo.lines().filter_map(move |line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == field).then_some(value.trim())
        })
    }

    fn online_cpu_count(list: &str) -> Option<u64> {
        let mut count = 0u64;
        let mut previous_end = None;
        for range in list.trim().split(',') {
            let (start, end) = match range.split_once('-') {
                Some((start, end)) => (start.parse::<u64>().ok()?, end.parse::<u64>().ok()?),
                None => {
                    let cpu = range.parse::<u64>().ok()?;
                    (cpu, cpu)
                }
            };
            // Linux emits ordered, non-overlapping ranges.
            if previous_end.is_some_and(|previous| start <= previous) {
                return None;
            }
            count = count.checked_add(end.checked_sub(start)?.checked_add(1)?)?;
            previous_end = Some(end);
        }
        Some(count)
    }

    fn uptime_seconds(text: &str) -> Option<u64> {
        let seconds = text.split_whitespace().next()?;
        let whole = match seconds.split_once('.') {
            Some((whole, fraction))
                if !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                whole
            }
            Some(_) => return None,
            None => seconds,
        };
        whole.parse().ok()
    }

    fn load_average(text: &str) -> Option<[f64; 3]> {
        let mut fields = text.split_whitespace();
        let mut average = [0.0; 3];
        for value in &mut average {
            let number: f64 = fields.next()?.parse().ok()?;
            if !number.is_finite() || number < 0.0 {
                return None;
            }
            *value = number;
        }
        Some(average)
    }

    fn memory_bytes(meminfo: &str, field: &str) -> Option<u64> {
        let mut value = colon_fields(meminfo, field).next()?.split_whitespace();
        let kib = value.next()?.parse::<u64>().ok()?;
        if value.next()? != "kB" || value.next().is_some() {
            return None;
        }
        kib.checked_mul(1024)
    }

    fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut entries: Vec<_> = entries
            .take(DIRECTORY_ENTRIES)
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name().into_string().ok()?;
                (clean_text(&name)? == name).then(|| (name, entry.path()))
            })
            .collect();
        entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        entries
    }

    fn disks(dir: &Path) -> Vec<Value> {
        entries(dir)
            .into_iter()
            .map(|(name, path)| {
                let size_bytes = attribute(&path.join("size"))
                    .and_then(|value| value.parse::<u64>().ok())
                    // The sysfs size attribute counts 512-byte sectors.
                    .and_then(|sectors| sectors.checked_mul(512));
                json!({
                    "name": name,
                    "model": attribute(&path.join("device/model")),
                    "sizeBytes": size_bytes,
                })
            })
            .collect()
    }

    fn interfaces(dir: &Path) -> Vec<Value> {
        entries(dir)
            .into_iter()
            .map(|(name, path)| {
                let mac = attribute(&path.join("address")).filter(|address| {
                    address.len() == 17
                        && address.split(':').all(|octet| {
                            octet.len() == 2 && octet.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                });
                let state = attribute(&path.join("operstate"));
                let state = state
                    .as_deref()
                    .filter(|s| {
                        matches!(
                            *s,
                            "up" | "down" | "testing" | "dormant" | "lowerlayerdown" | "notpresent"
                        )
                    })
                    .unwrap_or("unknown");
                json!({"name": name, "mac": mac, "state": state})
            })
            .collect()
    }

    fn temperatures(sys: &Path) -> Vec<Value> {
        let zones = entries(&sys.join("class/thermal"))
            .into_iter()
            .filter(|(name, _)| has_index(name, "thermal_zone"))
            .filter_map(|(name, path)| {
                let value = attribute(&path.join("temp"))?.parse::<i64>().ok()?;
                let name = attribute(&path.join("type")).unwrap_or(name);
                Some(json!({"name": name, "milliCelsius": value}))
            });
        let chips = entries(&sys.join("class/hwmon"))
            .into_iter()
            .filter(|(name, _)| has_index(name, "hwmon"))
            .flat_map(|(chip, path)| {
                let chip = attribute(&path.join("name")).unwrap_or(chip);
                entries(&path).into_iter().filter_map(move |(name, path)| {
                    let sensor = name.strip_suffix("_input")?;
                    if !has_index(sensor, "temp") {
                        return None;
                    }
                    let value = attribute(&path)?.parse::<i64>().ok()?;
                    let label = attribute(&path.with_file_name(format!("{sensor}_label")));
                    let name = format!("{chip}: {}", label.as_deref().unwrap_or(sensor));
                    Some(json!({"name": name, "milliCelsius": value}))
                })
            });

        zones.chain(chips).take(DIRECTORY_ENTRIES).collect()
    }

    fn has_index(name: &str, prefix: &str) -> bool {
        name.strip_prefix(prefix).is_some_and(|index| {
            !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::Path};

    fn write(root: &Path, name: &str, contents: &str) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn reads_linux_hardware_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (name, contents) in [
            (
                "proc/cpuinfo",
                "processor : 0\nmodel name : Test CPU\nSerial : private\n",
            ),
            ("proc/uptime", "123.99 456.00\n"),
            ("proc/loadavg", "0.12 1.25 2.50 1/43 255\n"),
            ("proc/meminfo", "MemTotal: 1024 kB\nMemAvailable: 512 kB\n"),
            ("sys/devices/system/cpu/online", "0-2,4,8-9\n"),
            ("sys/block/sda/device/model", " Test Disk \n"),
            ("sys/block/sda/device/serial", "private\n"),
            ("sys/block/sda/size", "2048\n"),
            ("sys/block/sda/sda1/size", "1024\n"),
            ("sys/class/net/lo/operstate", "unknown\n"),
            ("sys/class/net/eth0/address", "02:00:00:00:00:01\n"),
            ("sys/class/net/eth0/operstate", "up\n"),
            ("sys/class/thermal/thermal_zone0/type", "cpu-thermal\n"),
            ("sys/class/thermal/thermal_zone0/temp", "42500\n"),
            ("sys/class/hwmon/hwmon0/name", "coretemp\n"),
            ("sys/class/hwmon/hwmon0/temp1_input", "-1500\n"),
            ("sys/class/hwmon/hwmon0/temp1_label", "Core 0\n"),
            ("sys/class/hwmon/hwmon0/fan1_input", "1000\n"),
        ] {
            write(root, name, contents);
        }

        assert_eq!(
            linux::snapshot(&root.join("proc"), &root.join("sys")),
            json!({
                "cpuModel": "Test CPU",
                "logicalCpus": 6,
                "uptimeSeconds": 123,
                "loadAverage": [0.12, 1.25, 2.5],
                "memoryTotalBytes": 1048576,
                "memoryAvailableBytes": 524288,
                "disks": [{"name": "sda", "model": "Test Disk", "sizeBytes": 1048576}],
                "interfaces": [
                    {"name":"eth0","mac":"02:00:00:00:00:01","state":"up"},
                    {"name":"lo","mac":null,"state":"unknown"},
                ],
                "temperatures": [
                    {"name":"cpu-thermal","milliCelsius":42500},
                    {"name":"coretemp: Core 0","milliCelsius":-1500},
                ],
            })
        );
    }

    #[test]
    fn tolerates_missing_and_malformed_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (name, contents) in [
            (
                "proc/cpuinfo",
                "processor : 0\nprocessor : 2\nProcessor : Test ARM\n",
            ),
            ("proc/uptime", "123.bad 0.00\n"),
            ("proc/loadavg", "NaN 1.0 2.0\n"),
            (
                "proc/meminfo",
                "MemTotal: 18446744073709551615 kB\nMemAvailable: 5 MB\n",
            ),
            ("sys/devices/system/cpu/online", "0-2,2-3\n"),
            ("sys/block/sda/size", "18446744073709551615\n"),
            ("sys/class/net/eth0/address", "invalid\n"),
            ("sys/class/net/eth0/operstate", "invalid\n"),
            ("sys/class/thermal/thermal_zone0/temp", "invalid\n"),
            ("sys/class/thermal/thermal_zone1/temp", "12000\n"),
        ] {
            write(root, name, contents);
        }

        assert_eq!(
            linux::snapshot(&root.join("proc"), &root.join("sys")),
            json!({
                "cpuModel": "Test ARM",
                "logicalCpus": 2,
                "uptimeSeconds": null,
                "loadAverage": null,
                "memoryTotalBytes": null,
                "memoryAvailableBytes": null,
                "disks": [{"name":"sda","model":null,"sizeBytes":null}],
                "interfaces": [{"name":"eth0","mac":null,"state":"unknown"}],
                "temperatures": [{"name":"thermal_zone1","milliCelsius":12000}],
            })
        );
    }

    #[test]
    fn bounds_attribute_reads_and_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "proc/uptime", &format!("100.00 {}", " ".repeat(256)));
        for index in 0..129 {
            write(root, &format!("sys/block/disk{index}/size"), "1\n");
        }

        let snapshot = linux::snapshot(&root.join("proc"), &root.join("sys"));
        assert!(snapshot["uptimeSeconds"].is_null());
        assert_eq!(snapshot["logicalCpus"], 0);
        assert_eq!(snapshot["disks"].as_array().unwrap().len(), 128);
        assert_eq!(snapshot["interfaces"], json!([]));
        assert_eq!(snapshot["temperatures"], json!([]));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn hardware_is_absent_on_other_platforms() {
        assert_eq!(snapshot(), Value::Null);
    }
}
