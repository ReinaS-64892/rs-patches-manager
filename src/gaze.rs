//! Writer for the DXVK-DFR gaze bridge ABI v1 in `dxvk_gaze_shm.h`.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::time::Duration;

use memmap2::{MmapMut, MmapOptions};

pub const GAZE_PATH: &str = "/dev/shm/vrchat_dfr_gaze";
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(20);

const WORDS: usize = 16;
const SIZE: u32 = 64;
const MAGIC: u32 = 0x325a_4147; // GAZ2
const VERSION: u32 = 1;
const SEQUENCE: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GazeSample {
    Unavailable,
    /// Normalized coordinates in left/right order. V starts at the top.
    Tracked {
        u: [f32; 2],
        v: [f32; 2],
    },
}

pub type EyePositions = [[f32; 2]; 2];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GazeInput {
    Unset,
    Manual(EyePositions),
    EyeTracking(EyePositions),
}

impl GazeInput {
    pub fn select(manual: Option<EyePositions>, tracked: Option<EyePositions>) -> Self {
        if let Some(eyes) = manual {
            Self::Manual(eyes)
        } else if let Some(eyes) = tracked {
            Self::EyeTracking(eyes)
        } else {
            Self::Unset
        }
    }

    pub fn positions(self) -> Option<EyePositions> {
        match self {
            Self::Unset => None,
            Self::Manual(eyes) | Self::EyeTracking(eyes) => Some(eyes),
        }
    }

    pub fn sample(self) -> GazeSample {
        match self.positions() {
            Some([[ul, vl], [ur, vr]]) => GazeSample::Tracked {
                u: [ul, ur],
                v: [vl, vr],
            },
            None => GazeSample::Unavailable,
        }
    }
}

pub struct GazeWriter {
    mapping: MmapMut,
    // Drop the mapping before releasing the exclusive file lock.
    _locked_file: File,
}

impl GazeWriter {
    pub fn open() -> io::Result<Self> {
        Self::open_path(Path::new(GAZE_PATH))
    }

    fn open_path(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        // SAFETY: geteuid has no arguments and cannot fail.
        let owner = unsafe { libc::geteuid() };
        if !metadata.is_file()
            || metadata.uid() != owner
            || metadata.nlink() != 1
            || metadata.mode() & 0o022 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "共有メモリには、現在のユーザーが所有し、他のユーザーが書き込めない通常ファイルが必要です",
            ));
        }
        // On Linux File::try_lock uses the same nonblocking flock as the existing bridge.
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                "視線データの書き込み元が既に動作しています",
            ),
            std::fs::TryLockError::Error(error) => error,
        })?;
        match file.metadata()?.len() {
            0 => file.set_len(u64::from(SIZE))?,
            len if len == u64::from(SIZE) => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "共有メモリのサイズが視線 ABI と一致しません",
                ));
            }
        }
        // SAFETY: The file is at least SIZE bytes. Cooperating writers hold the file lock
        // for the mapping's lifetime and never truncate or replace the file.
        let mut mapping = unsafe { MmapOptions::new().len(SIZE as usize).map_mut(&file)? };
        let words = atomic_words(&mut mapping);
        let header = [0, 1, 2].map(|index| u32::from_le(words[index].load(SeqCst)));
        // A killed writer may have initialized only a prefix of the header.
        if !matches!(
            header,
            [0, 0, 0] | [MAGIC, 0, 0] | [MAGIC, VERSION, 0] | [MAGIC, VERSION, SIZE]
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "共有メモリのヘッダーが視線 ABI と一致しません",
            ));
        }
        let mut writer = Self {
            mapping,
            _locked_file: file,
        };
        writer.publish(GazeSample::Unavailable);
        Ok(writer)
    }

    pub fn publish(&mut self, sample: GazeSample) {
        let (valid, u, v) = match sample {
            GazeSample::Tracked { u, v }
                if u.into_iter()
                    .chain(v)
                    .all(|value| (0.0..=1.0).contains(&value)) =>
            {
                (1, u, v)
            }
            _ => (0, [0.5; 2], [0.5; 2]),
        };
        let words = atomic_words(&mut self.mapping);
        let odd = u32::from_le(words[SEQUENCE].load(SeqCst)).wrapping_add(1) | 1;
        words[SEQUENCE].store(odd.to_le(), SeqCst);
        let data = [
            MAGIC,
            VERSION,
            SIZE,
            odd,
            valid,
            u[0].to_bits(),
            u[1].to_bits(),
            v[0].to_bits(),
            v[1].to_bits(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        for (index, (word, value)) in words.iter().zip(data).enumerate() {
            if index != SEQUENCE {
                word.store(value.to_le(), SeqCst);
            }
        }
        words[SEQUENCE].store(odd.wrapping_add(1).to_le(), SeqCst);
    }
}

impl Drop for GazeWriter {
    fn drop(&mut self) {
        // Leave the inode in place so existing DXVK mappings can see a restarted writer.
        self.publish(GazeSample::Unavailable);
    }
}

fn atomic_words(mapping: &mut MmapMut) -> &[AtomicU32; WORDS] {
    // SAFETY: The base mapping starts at a page boundary and contains all sixteen u32
    // words. Once mapped, this writer accesses them only as atomics, per the ABI.
    unsafe { &*mapping.as_mut_ptr().cast::<[AtomicU32; WORDS]>() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn selects_manual_input_then_tracking_then_unavailable() {
        let manual = [[0.1, 0.2], [0.3, 0.4]];
        let tracked = [[0.4, 0.5], [0.6, 0.7]];
        assert_eq!(
            GazeInput::select(Some(manual), Some(tracked)).sample(),
            GazeSample::Tracked {
                u: [0.1, 0.3],
                v: [0.2, 0.4]
            }
        );
        assert_eq!(
            GazeInput::select(None, Some(tracked)),
            GazeInput::EyeTracking(tracked)
        );
        assert_eq!(
            GazeInput::select(None, None).sample(),
            GazeSample::Unavailable
        );
    }

    fn packet(path: &Path) -> io::Result<[u32; 16]> {
        let bytes: [u8; 64] = fs::read(path)?.try_into().expect("ABI v1 packet size");
        Ok(std::array::from_fn(|index| {
            u32::from_le_bytes(bytes[index * 4..][..4].try_into().unwrap())
        }))
    }

    #[test]
    fn publishes_abi_v1_samples_and_invalidates_the_last_sample_on_drop() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("gaze");
        let mut writer = GazeWriter::open_path(&path)?;
        assert_eq!(&packet(&path)?[..5], &[0x325a_4147, 1, 64, 2, 0]);

        writer.publish(GazeSample::Tracked {
            u: [0.15, 0.85],
            v: [0.25, 0.75],
        });
        let words = packet(&path)?;
        assert_eq!(&words[..5], &[0x325a_4147, 1, 64, 4, 1]);
        assert_eq!(
            &words[5..9],
            &[0.15_f32, 0.85, 0.25, 0.75].map(f32::to_bits)
        );
        assert_eq!(&words[9..], &[0; 7]);

        writer.publish(GazeSample::Tracked {
            u: [0.5, f32::NAN],
            v: [0.5; 2],
        });
        assert_eq!(
            &packet(&path)?[3..9],
            &[6, 0, 0x3f00_0000, 0x3f00_0000, 0x3f00_0000, 0x3f00_0000]
        );
        drop(writer);
        assert_eq!(&packet(&path)?[3..5], &[8, 0]);
        Ok(())
    }

    #[test]
    fn locks_out_other_writers_and_reuses_the_inode_and_sequence() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("gaze");
        let mut writer = GazeWriter::open_path(&path)?;
        let inode = fs::metadata(&path)?.ino();
        let words = atomic_words(&mut writer.mapping);
        words[3].store(u32::MAX.to_le(), SeqCst);
        writer.publish(GazeSample::Unavailable);
        assert_eq!(packet(&path)?[3], 2);

        let contender = GazeWriter::open_path(&path)
            .err()
            .expect("one writer at a time");
        assert_eq!(contender.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(packet(&path)?[3], 2);
        drop(writer);
        let _replacement = GazeWriter::open_path(&path)?;
        assert_eq!(fs::metadata(&path)?.ino(), inode);
        assert_eq!(packet(&path)?[3], 6);
        Ok(())
    }

    #[test]
    fn leaves_an_incompatible_file_untouched() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("gaze");
        let unrelated = [42; 64];
        fs::write(&path, unrelated)?;
        let error = GazeWriter::open_path(&path).err().expect("foreign header");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(path)?, unrelated);
        Ok(())
    }
}
