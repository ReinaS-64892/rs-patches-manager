//! DXVK-DFR settings IPC. Coordinates continue to use the separate GAZ2 mapping.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

use memmap2::MmapOptions;

const MAGIC: u32 = 0x3143_4644;
const SIZE: u32 = 128;
const WORDS: usize = 32;
const FIELDS: [&str; 23] = [
    "enabled",
    "r1",
    "r2",
    "full-area",
    "mid-area",
    "coarse",
    "min-size",
    "debug",
    "dot",
    "dot-radius",
    "samples",
    "format",
    "width",
    "height",
    "fake",
    "flip-y",
    "swap-eyes",
    "gain-y",
    "fixed-y",
    "flipx-l",
    "flipx-r",
    "flipy-l",
    "flipy-r",
];

pub fn path() -> PathBuf {
    std::env::var_os("RS_PATCHES_DFR_CONTROL_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/dev/shm/vrchat_dfr_settings".into())
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct ManagerSettings {
    pub enabled: bool,
    pub format: u32,
    pub flip_y: bool,
    pub full_area: f32,
    pub mid_area: f32,
    pub debug: bool,
    pub dot: bool,
    pub dot_radius: u32,
}

impl Default for ManagerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            format: 97,
            flip_y: true,
            full_area: 10.0,
            mid_area: 15.0,
            debug: false,
            dot: false,
            dot_radius: 8,
        }
    }
}

impl ManagerSettings {
    pub(crate) fn validate(self) -> io::Result<()> {
        if ![self.full_area, self.mid_area]
            .into_iter()
            .all(|value| (0.0..=100.0).contains(&value))
            || self.format > i32::MAX as u32
            || !(1..=1024).contains(&self.dot_radius)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "DFR 設定値が範囲外です",
            ));
        }
        if self.full_area > self.mid_area {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "高解像度の範囲は、中解像度までの範囲以下にしてください",
            ));
        }
        Ok(())
    }

    pub fn publish(self, path: &Path) -> io::Result<()> {
        self.validate()?;
        let values = [
            format!("enabled={}", u8::from(self.enabled)),
            format!("format={}", self.format),
            format!("flip-y={}", u8::from(self.flip_y)),
            format!("full-area={}", self.full_area),
            format!("mid-area={}", self.mid_area),
            format!("debug={}", u8::from(self.debug)),
            format!("dot={}", u8::from(self.dot)),
            format!("dot-radius={}", self.dot_radius),
        ];
        write(path, &values.each_ref().map(String::as_str))
    }
}

#[derive(Default)]
struct Settings {
    mask: u32,
    values: [u32; FIELDS.len()],
}

enum Edit {
    Clear,
    Field(usize, Option<u32>),
}

pub fn write(path: &Path, assignments: &[&str]) -> io::Result<()> {
    let edits = parse(assignments)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    check_file(&file)?;
    file.try_lock().map_err(io::Error::from)?;
    match file.metadata()?.len() {
        0 => file.set_len(u64::from(SIZE))?,
        len if len == u64::from(SIZE) => {}
        _ => return Err(incompatible()),
    }
    // SAFETY: The file is an owned regular file of exactly SIZE bytes. Cooperating
    // writers hold the exclusive file lock and never truncate or replace it.
    let mut map = unsafe { MmapOptions::new().len(SIZE as usize).map_mut(&file)? };
    // SAFETY: The mapping is page-aligned. All accesses to the mapping use atomic words.
    let words = unsafe { &*map.as_mut_ptr().cast::<[AtomicU32; WORDS]>() };
    let header = [0, 1, 2].map(|i| u32::from_le(words[i].load(SeqCst)));
    if !matches!(
        header,
        [0, 0, 0] | [MAGIC, 0, 0] | [MAGIC, 1, 0] | [MAGIC, 1, SIZE]
    ) {
        return Err(incompatible());
    }
    let sequence = u32::from_le(words[3].load(SeqCst));
    let mut settings = if sequence != 0 && sequence.is_multiple_of(2) && header == [MAGIC, 1, SIZE]
    {
        let mask = u32::from_le(words[4].load(SeqCst));
        if mask >> FIELDS.len() != 0 {
            return Err(incompatible());
        }
        Settings {
            mask,
            values: std::array::from_fn(|index| u32::from_le(words[5 + index].load(SeqCst))),
        }
    } else {
        Settings::default()
    };
    for edit in edits {
        match edit {
            Edit::Clear => settings = Settings::default(),
            Edit::Field(index, Some(value)) => {
                settings.mask |= 1 << index;
                settings.values[index] = value;
            }
            Edit::Field(index, None) => {
                settings.mask &= !(1 << index);
                settings.values[index] = 0;
            }
        }
    }
    let odd = sequence.wrapping_add(1) | 1;
    words[3].store(odd.to_le(), SeqCst);
    for (index, value) in [(0, MAGIC), (1, 1), (2, SIZE), (4, settings.mask)] {
        words[index].store(value.to_le(), SeqCst);
    }
    for (word, value) in words[5..]
        .iter()
        .zip(settings.values.into_iter().chain([0; 4]))
    {
        word.store(value.to_le(), SeqCst);
    }
    let even = odd.wrapping_add(1).max(2);
    words[3].store(even.to_le(), SeqCst);
    Ok(())
}

fn check_file(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    let owner = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.uid() != owner
        || metadata.nlink() != 1
        || metadata.mode() & 0o022 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "DFR IPC には現在のユーザーが所有する通常ファイルを指定してください",
        ));
    }
    Ok(())
}

fn incompatible() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "DFR IPC の ABI が一致しません")
}

fn parse(assignments: &[&str]) -> io::Result<Vec<Edit>> {
    if assignments.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "key=value または reset を指定してください",
        ));
    }
    let mut edits = Vec::new();
    for &argument in assignments {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("DFR 設定値が無効です: {argument}"),
            )
        };
        if argument == "reset" {
            edits.push(Edit::Clear);
            continue;
        }
        let (key, value) = argument.split_once('=').ok_or_else(invalid)?;
        if key == "size" {
            let (width, height) = match value {
                "default" => (None, None),
                "auto" => (Some(0), Some(0)),
                _ => {
                    let (w, h) = value.split_once('x').ok_or_else(invalid)?;
                    let dimension =
                        |s: &str| s.parse::<u32>().ok().filter(|v| (1..=32768).contains(v));
                    (
                        Some(dimension(w).ok_or_else(invalid)?),
                        Some(dimension(h).ok_or_else(invalid)?),
                    )
                }
            };
            edits.extend([Edit::Field(12, width), Edit::Field(13, height)]);
            continue;
        }
        let index = FIELDS
            .iter()
            .position(|&field| field == key)
            .filter(|i| !matches!(i, 12 | 13))
            .ok_or_else(invalid)?;
        let parsed = if value == "default" {
            None
        } else {
            Some(parse_value(key, value).ok_or_else(invalid)?)
        };
        edits.push(Edit::Field(index, parsed));
    }
    Ok(edits)
}

fn parse_value(key: &str, value: &str) -> Option<u32> {
    let number = |max| value.parse::<u32>().ok().filter(|&v| v <= max);
    let real = |min, max| {
        value
            .parse::<f32>()
            .ok()
            .filter(|&v| v >= min && v <= max)
            .map(f32::to_bits)
    };
    let on_off = || match value {
        "on" | "1" => Some(1),
        "off" | "0" => Some(0),
        _ => None,
    };
    match key {
        "enabled" | "debug" | "dot" | "flip-y" | "swap-eyes" => on_off(),
        "r1" | "r2" => real(0.0, 10.0),
        "full-area" | "mid-area" if value == "radius" || value == "-1" => {
            Some((-1.0_f32).to_bits())
        }
        "full-area" | "mid-area" => real(0.0, 100.0),
        "coarse" if value == "auto" => Some(u32::MAX),
        "coarse" => number(10).filter(|rate| rate & 3 <= 2),
        "min-size" => number(32768),
        "dot-radius" => number(1024).filter(|&v| v != 0),
        "samples" => number(64).filter(|&v| v == 0 || v.is_power_of_two()),
        "format" => number(i32::MAX as u32),
        "fake" => ["off", "x", "y", "circle", "fixed", "grid"]
            .iter()
            .position(|&mode| mode == value)
            .map(|i| i as u32),
        "gain-y" => real(0.0, 16.0),
        "fixed-y" => real(0.0, 1.0),
        "flipx-l" | "flipx-r" | "flipy-l" | "flipy-r" if value == "auto" => Some(u32::MAX),
        "flipx-l" | "flipx-r" | "flipy-l" | "flipy-r" => on_off(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_startup_overrides_rendering_settings_without_resetting_other_keys() -> io::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("settings");
        write(
            &path,
            &[
                "enabled=on",
                "format=44",
                "fake=grid",
                "full-area=80",
                "debug=on",
                "dot=on",
            ],
        )?;
        ManagerSettings::default().publish(&path)?;
        let bytes = std::fs::read(path)?;
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..][..4].try_into().unwrap());
        let expected = [
            (0, 0),
            (3, 10.0_f32.to_bits()),
            (4, 15.0_f32.to_bits()),
            (7, 0),
            (8, 0),
            (9, 8),
            (11, 97),
            (14, 5),
            (15, 1),
        ];
        for (bit, value) in expected {
            assert_ne!(word(4) & (1 << bit), 0);
            assert_eq!(word(5 + bit), value, "IPC field {bit}");
        }
        Ok(())
    }

    #[test]
    fn updates_individual_overrides_and_preserves_the_last_good_packet() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("settings");
        write(
            &path,
            &[
                "enabled=on",
                "full-area=45",
                "mid-area=65",
                "size=2000x1000",
            ],
        )?;
        let packet = |index: usize| -> io::Result<u32> {
            let bytes = std::fs::read(&path)?;
            assert_eq!(bytes.len(), 128);
            Ok(u32::from_le_bytes(
                bytes[index * 4..][..4].try_into().unwrap(),
            ))
        };
        assert_eq!(packet(0)?, 0x3143_4644);
        assert_eq!(packet(3)?, 2);
        assert_eq!(packet(4)?, 1 | (1 << 3) | (1 << 4) | (1 << 12) | (1 << 13));
        assert_eq!(f32::from_bits(packet(8)?), 45.0);
        assert_eq!(packet(17)?, 2000);
        assert_eq!(packet(18)?, 1000);
        assert!(write(&path, &["enabled=off", "mid-area=NaN"]).is_err());
        assert_eq!(packet(3)?, 2);
        assert_eq!(packet(5)?, 1);
        write(&path, &["enabled=off", "full-area=default"])?;
        assert_eq!(packet(3)?, 4);
        assert_eq!(packet(5)?, 0);
        assert_eq!(f32::from_bits(packet(9)?), 65.0);
        assert_eq!(packet(4)? & (1 << 3), 0);
        write(&path, &["reset"])?;
        assert_eq!(packet(4)?, 0);
        Ok(())
    }
}
