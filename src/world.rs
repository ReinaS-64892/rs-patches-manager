use std::env;
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use vrchat_output_log::{
    InstanceState, InstanceTransition, LogEvent, LogLine, chrono::NaiveDateTime, recognize,
};

const PROTON_LOG_DIR: &str =
    "steamapps/compatdata/438100/pfx/drive_c/users/steamuser/AppData/LocalLow/VRChat/VRChat";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct World {
    pub id: String,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorldStatus {
    WaitingForLog,
    OutsideWorld,
    InWorld(World),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClientMode {
    #[default]
    Unknown,
    Desktop,
    VrInitializing,
    Vr,
}

pub enum LogSource {
    Auto,
    Directory(PathBuf),
    File(PathBuf),
}

pub struct WorldMonitor {
    source: LogSource,
    steam_dirs: Vec<PathBuf>,
    active: Option<LogTail>,
}

impl WorldMonitor {
    pub fn new(source: LogSource) -> Self {
        let steam_dirs = match source {
            LogSource::Auto => steam_log_dirs(),
            _ => Vec::new(),
        };
        Self {
            source,
            steam_dirs,
            active: None,
        }
    }

    pub fn poll(&mut self) -> io::Result<WorldStatus> {
        let latest = match &self.source {
            LogSource::Auto => latest_log(&self.steam_dirs),
            LogSource::Directory(dir) => latest_log(std::slice::from_ref(dir)),
            LogSource::File(path) => Ok(Some(path.clone())),
        }?;
        let Some(path) = latest else {
            self.active = None;
            return Ok(WorldStatus::WaitingForLog);
        };
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.active = None;
                return Ok(WorldStatus::WaitingForLog);
            }
            Err(err) => return Err(err),
        };
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ログは通常のファイルを指定してください",
            ));
        }
        if self
            .active
            .as_ref()
            .is_none_or(|tail| !tail.matches(&path, &metadata))
        {
            self.active = Some(LogTail::open(path)?);
        }
        let tail = self.active.as_mut().expect("log tail was initialized");
        tail.read_new_lines()?;
        Ok(match &tail.state.world {
            Some(world) => WorldStatus::InWorld(world.clone()),
            None => WorldStatus::OutsideWorld,
        })
    }

    pub fn client_mode(&self) -> ClientMode {
        self.active
            .as_ref()
            .map_or(ClientMode::Unknown, |tail| tail.state.client_mode)
    }
}

fn steam_log_dirs() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(steam) = steamlocate::locate() {
        roots.push(steam.path().to_owned());
    }
    if let Some(home) = env::home_dir() {
        roots.extend([
            home.join(".local/share/Steam"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ]);
    }
    if let Some(data) = env::var_os("XDG_DATA_HOME") {
        roots.push(PathBuf::from(data).join("Steam"));
    }
    let mut dirs = Vec::new();
    for root in roots {
        if let Ok(steam) = steamlocate::SteamDir::from_dir(&root)
            && let Ok(libraries) = steam.library_paths()
        {
            dirs.extend(
                libraries
                    .into_iter()
                    .map(|library| library.join(PROTON_LOG_DIR)),
            );
        }
        dirs.push(root.join(PROTON_LOG_DIR));
    }
    dirs.sort_unstable();
    dirs.dedup();
    dirs
}

fn latest_log(dirs: &[PathBuf]) -> io::Result<Option<PathBuf>> {
    let mut newest = None;
    let mut error = None;
    for dir in dirs {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                error = Some(err);
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    error = Some(err);
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(timestamp) = name.to_str().and_then(log_timestamp) else {
                continue;
            };
            let path = entry.path();
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let candidate = (timestamp, metadata.modified().ok(), path);
            if newest.as_ref().is_none_or(|current| candidate > *current) {
                newest = Some(candidate);
            }
        }
    }
    match (newest, error) {
        (Some((_, _, path)), _) => Ok(Some(path)),
        (None, Some(err)) => Err(err),
        (None, None) => Ok(None),
    }
}

fn log_timestamp(name: &str) -> Option<NaiveDateTime> {
    let date = name.strip_prefix("output_log_")?.strip_suffix(".txt")?;
    NaiveDateTime::parse_from_str(date, "%Y-%m-%d_%H-%M-%S").ok()
}

struct LogTail {
    path: PathBuf,
    identity: (u64, u64),
    reader: BufReader<File>,
    offset: u64,
    line: Vec<u8>,
    state: LogWorld,
}

impl LogTail {
    fn open(path: PathBuf) -> io::Result<Self> {
        let file = File::open(&path)?;
        let metadata = file.metadata()?;
        Ok(Self {
            path,
            identity: (metadata.dev(), metadata.ino()),
            reader: BufReader::new(file),
            offset: 0,
            line: Vec::new(),
            state: LogWorld::default(),
        })
    }

    fn matches(&self, path: &Path, metadata: &Metadata) -> bool {
        self.path == path
            && self.identity == (metadata.dev(), metadata.ino())
            && metadata.len() >= self.offset
    }

    fn read_new_lines(&mut self) -> io::Result<()> {
        loop {
            let original_len = self.line.len();
            let read = self.reader.read_until(b'\n', &mut self.line);
            self.offset += (self.line.len() - original_len) as u64;
            if read? == 0 || !self.line.ends_with(b"\n") {
                return Ok(());
            }
            let line = String::from_utf8_lossy(&self.line);
            self.state.observe(
                line.trim_end_matches(['\r', '\n'])
                    .trim_start_matches('\u{feff}'),
            );
            self.line.clear();
        }
    }
}

#[derive(Default)]
struct LogWorld {
    instance: InstanceState,
    world: Option<World>,
    client_mode: ClientMode,
}

impl LogWorld {
    fn observe(&mut self, line: &str) {
        let Some(event) = LogLine::parse(line).and_then(|line| recognize(&line)) else {
            return;
        };
        match event {
            LogEvent::DesktopMode => self.client_mode = ClientMode::Desktop,
            LogEvent::VrInitialized {
                headset_model: Some(_),
                ..
            } => self.client_mode = ClientMode::Vr,
            LogEvent::VrInitialized { .. } if self.client_mode != ClientMode::Vr => {
                self.client_mode = ClientMode::VrInitializing;
            }
            LogEvent::ApplicationQuit => {
                *self = Self::default();
                return;
            }
            LogEvent::InstanceJoinFailed { .. } | LogEvent::InstanceJoinBlocked => {
                self.instance = InstanceState::default();
                self.world = None;
                return;
            }
            _ => {}
        }
        match self.instance.observe(&event) {
            Some(InstanceTransition::Joined {
                location,
                world_name,
                ..
            }) => {
                self.world = world_id(&location).map(|id| World {
                    id: id.into(),
                    name: world_name,
                });
                self.instance.world_name = None;
            }
            Some(InstanceTransition::Left { .. }) => self.world = None,
            _ => {}
        }
    }
}

fn world_id(location: &str) -> Option<&str> {
    let (id, instance) = location.split_once(':')?;
    let uuid = id.strip_prefix("wrld_")?;
    if instance.is_empty() || uuid.len() != 36 {
        return None;
    }
    let valid = uuid.bytes().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    });
    valid.then_some(id)
}
