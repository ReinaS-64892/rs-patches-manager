use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::{NamedTempFile, TempDir};

use crate::world::{ClientMode, World};

pub const IPC_ROOT: &str = "/dev/shm/vrchat_qs";
const REPORT_LIMIT: usize = 16 * 1024;
const IPC_LIMIT: usize = 1024 * 1024;
pub const MAX_SUGGESTIONS: usize = 256;
const DRAW_CONTEXT_LABEL: &str = "# Draw context:";

include!(concat!(env!("OUT_DIR"), "/quad_targets.rs"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawContext {
    SingleCamera,
    SinglePassStereo,
}

impl DrawContext {
    pub fn from_client_mode(mode: ClientMode) -> Option<Self> {
        match mode {
            ClientMode::Desktop => Some(Self::SingleCamera),
            ClientMode::Vr => Some(Self::SinglePassStereo),
            ClientMode::Unknown | ClientMode::VrInitializing => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SingleCamera => "single-camera",
            Self::SinglePassStereo => "single-pass-stereo",
        }
    }

    fn filename_prefix(self) -> &'static str {
        match self {
            Self::SingleCamera => "ctx-sc-",
            Self::SinglePassStereo => "ctx-sps-",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Analysis {
    #[default]
    Primitive,
    Full,
}

impl Analysis {
    fn wire(self) -> u8 {
        match self {
            Self::Primitive => 1,
            Self::Full => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnalysisStatus {
    #[default]
    Waiting,
    Disabled,
    Active(Analysis),
}

impl AnalysisStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Active(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub analysis: Analysis,
    pub distance: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            analysis: Analysis::Primitive,
            distance: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub name: String,
    pub text: String,
    key: String,
    draw_key: String,
    world_id: Option<String>,
    has_manual_size: bool,
}

fn field<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix(prefix))
        .next_back()
        .map(str::trim)
}

fn positive_size<'a>(text: &'a str, label: &str) -> Option<&'a str> {
    field(text, label).filter(|value| {
        value
            .parse::<f64>()
            .is_ok_and(|size| size.is_finite() && size > 0.0)
    })
}

const DETAIL_LABEL: &str = "# Subdivision detail multiplier:";

fn parse_detail_multiplier(input: &str) -> Option<f64> {
    let value = input.trim().parse::<f64>().ok()?;
    (0.01..=100.0).contains(&value).then_some(value)
}

impl Report {
    pub fn parse(name: &str, text: &str) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("QS レポートの形式が不正です ({name})"),
            )
        };
        if text.len() > REPORT_LIMIT
            || !name.ends_with(".conf")
            || name.len() > 240
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
            || text.lines().next().map(str::trim) != Some("# Plane analysis report")
        {
            return Err(invalid());
        }
        let mut key = String::new();
        for label in ["# VS SHA-1:", "# PS SHA-1:", "# Geometry SHA-1:"] {
            let hash = field(text, label).ok_or_else(invalid)?;
            if hash.len() != 40 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(invalid());
            }
            key.push_str(&hash.to_ascii_lowercase());
        }
        let triangles = field(text, "# Planar triangles:")
            .and_then(|v| v.split_once('/'))
            .and_then(|(a, b)| {
                Some((a.trim().parse::<u32>().ok()?, b.trim().parse::<u32>().ok()?))
            });
        let (planar, total) = triangles
            .filter(|&(a, b)| a > 0 && a <= b && b <= 1 << 18)
            .ok_or_else(invalid)?;
        let shape = field(text, "# Shape:").unwrap_or_default();
        if !matches!(shape, "" | "Unity Quad" | "Unity Plane" | "generic plane") {
            return Err(invalid());
        }
        let topology = field(text, "# Input topology tag:")
            .unwrap_or("0")
            .parse::<u8>()
            .ok()
            .filter(|tag| *tag <= 98)
            .ok_or_else(invalid)?;
        // This identity follows DXVK's HiddenPlane comparison.
        let draw_key = format!("{key}:{total}:{}:{topology}", shape == "Unity Quad");
        key.push_str(&format!(":{planar}/{total}:{shape}:{topology}"));
        let world_id = field(text, "# VRChat World URL:").and_then(|url| {
            let id = url
                .strip_prefix("https://vrchat.com/home/world/")?
                .split('/')
                .next()?;
            valid_world(id).then(|| id.to_owned())
        });
        let has_manual_size = positive_size(text, "# Manual world size (m):").is_some();
        Ok(Self {
            name: name.to_owned(),
            text: text.to_owned(),
            key,
            draw_key,
            world_id,
            has_manual_size,
        })
    }

    pub fn with_manual_world_size(&self, world_size: &str) -> io::Result<Self> {
        let world_size = world_size.trim();
        if world_size.is_empty() {
            return Ok(self.clone());
        }

        let size = world_size
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.0)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "手動ワールドサイズには正の数を指定してください",
                )
            })?;
        let mut text: String = self
            .text
            .lines()
            .filter(|line| {
                !line.trim_start().starts_with("# Manual world size (m):")
                    && !line.trim_start().starts_with("# Manual split size (m):")
            })
            .map(|line| format!("{line}\n"))
            .collect();
        text.push_str(&format!("# Manual world size (m): {size}\n"));
        Self::parse(&self.name, &text)
    }

    fn with_subdivision_settings(
        &self,
        world_size: &str,
        force_model_origin: bool,
        detail_multiplier: &str,
    ) -> io::Result<Self> {
        let detail = parse_detail_multiplier(detail_multiplier).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "再分割倍率には 0.01〜100 を指定してください",
            )
        })?;
        let mut text: String = self
            .text
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                !line.starts_with("# Use model origin:")
                    && !line.starts_with("# Manual world size (m):")
                    && !line.starts_with("# Manual split size (m):")
                    && !line.starts_with(DETAIL_LABEL)
            })
            .map(|line| format!("{line}\n"))
            .collect();
        if force_model_origin {
            text.push_str("# Use model origin: true\n");
        }
        if detail != 1.0 {
            text.push_str(&format!("{DETAIL_LABEL} {detail}\n"));
        }
        let base = Self::parse(&self.name, &text)?;
        base.with_manual_world_size(world_size)
    }

    pub fn force_model_origin(&self) -> bool {
        field(&self.text, "# Use model origin:") == Some("true")
    }

    pub fn detail_multiplier(&self) -> f64 {
        field(&self.text, DETAIL_LABEL)
            .and_then(parse_detail_multiplier)
            .unwrap_or(1.0)
    }

    fn overrides_subdivision(&self) -> bool {
        self.has_manual_size || self.force_model_origin() || self.detail_multiplier() != 1.0
    }

    pub fn draw_key(&self) -> &str {
        &self.draw_key
    }

    pub fn draw_context(&self) -> Option<DrawContext> {
        match field(&self.text, DRAW_CONTEXT_LABEL)? {
            "single-camera" => Some(DrawContext::SingleCamera),
            "single-pass-stereo" => Some(DrawContext::SinglePassStereo),
            _ => None,
        }
    }

    pub fn accepts_context(&self, context: Option<DrawContext>) -> bool {
        context.is_none()
            || self
                .draw_context()
                .is_none_or(|saved| Some(saved) == context)
    }

    pub fn applies_to(&self, world: Option<&World>, context: Option<DrawContext>) -> bool {
        self.for_world(world) && (context.is_none() || self.draw_context() == context)
    }

    fn with_draw_context(&self, context: DrawContext) -> io::Result<Self> {
        if self.draw_context() == Some(context) {
            return Ok(self.clone());
        }
        let mut text: String = self
            .text
            .lines()
            .filter(|line| !line.trim_start().starts_with(DRAW_CONTEXT_LABEL))
            .map(|line| format!("{line}\n"))
            .collect();
        text.push_str(&format!("{DRAW_CONTEXT_LABEL} {}\n", context.as_str()));
        Self::parse(&self.name, &text)
    }

    pub fn short_hashes(&self) -> String {
        format!(
            "{}-{}-{}",
            &self.key[..6],
            &self.key[40..46],
            &self.key[80..86]
        )
    }

    pub fn shape(&self) -> &'static str {
        match field(&self.text, "# Shape:") {
            Some("Unity Quad") => "Quad",
            Some("Unity Plane") => "Plane",
            _ => "Generic Plane",
        }
    }

    pub fn measured_size(&self) -> Option<&str> {
        positive_size(&self.text, "# Measured span (m):")
            .or_else(|| positive_size(&self.text, "# Longest primitive side (m):"))
            .or_else(|| positive_size(&self.text, "# Longest source edge (m):"))
    }

    pub fn manual_world_size(&self) -> Option<&str> {
        positive_size(&self.text, "# Manual world size (m):")
    }

    pub fn world_id(&self) -> Option<&str> {
        self.world_id.as_deref()
    }

    pub fn world_name(&self) -> Option<&str> {
        field(&self.text, "# VRChat World Name:")
            .filter(|name| !name.is_empty())
            .or_else(|| self.world_id())
    }

    pub fn for_world(&self, world: Option<&World>) -> bool {
        self.world_id.is_none() || self.matches_world(world)
    }

    pub fn matches_world(&self, world: Option<&World>) -> bool {
        world.is_some_and(|world| self.world_id.as_deref() == Some(world.id.as_str()))
    }

    fn with_world(&self, world: Option<&World>) -> io::Result<Self> {
        let Some(world) = world.filter(|world| valid_world(&world.id)) else {
            return Ok(self.clone());
        };
        let mut text: String = self
            .text
            .lines()
            .filter(|line| {
                !line.starts_with("# VRChat World Name:")
                    && !line.starts_with("# VRChat World URL:")
            })
            .map(|line| format!("{line}\n"))
            .collect();
        if let Some(name) = &world.name {
            let name: String = name.chars().filter(|c| !c.is_control()).collect();
            text.push_str(&format!("\n# VRChat World Name: {name}\n"));
        }
        text.push_str(&format!(
            "# VRChat World URL: https://vrchat.com/home/world/{}/info\n",
            world.id
        ));
        Self::parse(&self.name, &text)
    }
}

fn valid_world(id: &str) -> bool {
    id.strip_prefix("wrld_").is_some_and(|uuid| {
        uuid.len() == 36
            && uuid.bytes().enumerate().all(|(i, c)| match i {
                8 | 13 | 18 | 23 => c == b'-',
                _ => c.is_ascii_hexdigit(),
            })
    })
}

fn atomic_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().expect("QS paths have a parent");
    let mut staged = NamedTempFile::new_in(dir)?;
    staged.write_all(data)?;
    staged.persist(path).map_err(|err| err.error)?;
    Ok(())
}

fn read_reports(
    dir: &Path,
    limit: usize,
    by_arrival: bool,
    include: impl Fn(&Report) -> bool,
) -> io::Result<Vec<Report>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.ends_with(".conf") {
            continue;
        }
        let arrival = if by_arrival {
            let metadata = entry.metadata()?;
            Some((metadata.modified()?, metadata.ino()))
        } else {
            None
        };
        files.push((arrival, name, entry.path()));
    }
    files.sort_unstable();

    let mut reports = Vec::new();
    for (_, name, path) in files {
        let mut text = Vec::new();
        File::open(path)?
            .take((REPORT_LIMIT + 1) as u64)
            .read_to_end(&mut text)?;
        if let Ok(text) = std::str::from_utf8(&text)
            && let Ok(report) = Report::parse(&name, text)
            && include(&report)
        {
            reports.push(report);
            if reports.len() >= limit {
                break;
            }
        }
    }
    Ok(reports)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ApprovalSource {
    Bundled,
    User,
}

pub struct Targets {
    bundled: Vec<Report>,
    user: Vec<Report>,
    directory: PathBuf,
}

impl Targets {
    pub fn load(config: &Path) -> io::Result<Self> {
        let directory = config.with_file_name("quad-subdivision-verified-target");
        let bundled = BUNDLED_TARGETS
            .iter()
            .map(|(name, text)| Report::parse(name, text))
            .collect::<io::Result<_>>()?;
        let user = read_reports(&directory, usize::MAX, false, |_| true)?;
        Ok(Self {
            bundled,
            user,
            directory,
        })
    }

    pub fn approve(
        &mut self,
        report: &Report,
        world: Option<&World>,
        context: Option<DrawContext>,
    ) -> io::Result<()> {
        let mut report = report.with_world(world)?;
        if let Some(context) = context {
            report = report.with_draw_context(context)?;
        }
        if let Some(context) = report.draw_context() {
            report.name = format!("{}{}", context.filename_prefix(), report.name);
        }
        if let Some(id) = &report.world_id {
            report.name = format!("{id}-{}", report.name);
        }
        let report = Report::parse(&report.name, &report.text)?;
        fs::create_dir_all(&self.directory)?;
        atomic_file(&self.directory.join(&report.name), report.text.as_bytes())?;
        self.user.retain(|item| item.name != report.name);
        self.user.push(report);
        Ok(())
    }

    pub fn return_to_suggestions(
        &mut self,
        name: &str,
        world: Option<&World>,
        context: Option<DrawContext>,
        ipc: &Ipc,
    ) -> io::Result<Report> {
        let index = self
            .user
            .iter()
            .position(|report| {
                report.name == name && report.for_world(world) && report.accepts_context(context)
            })
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "承認済み対象が見つかりません")
            })?;
        let approved = &self.user[index];
        let name = approved
            .world_id()
            .and_then(|id| approved.name.strip_prefix(id))
            .and_then(|rest| rest.strip_prefix('-'))
            .unwrap_or(&approved.name);
        let name = approved
            .draw_context()
            .and_then(|context| name.strip_prefix(context.filename_prefix()))
            .unwrap_or(name);
        let candidate = Report::parse(name, &approved.text)?;
        ipc.write_suggestion(&candidate)?;
        let path = self.directory.join(&approved.name);
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.user.remove(index);
        Ok(candidate)
    }

    pub fn has_approval(
        &self,
        report: &Report,
        world: Option<&World>,
        context: Option<DrawContext>,
    ) -> bool {
        self.bundled.iter().chain(&self.user).any(|approved| {
            approved.applies_to(world, context) && approved.draw_key() == report.draw_key()
        })
    }

    pub fn update_user_subdivision(
        &mut self,
        name: &str,
        world_size: &str,
        force_model_origin: bool,
        detail_multiplier: &str,
    ) -> io::Result<()> {
        let report = self
            .user
            .iter_mut()
            .find(|report| report.name == name)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "承認済み対象が見つかりません")
            })?;
        let next =
            report.with_subdivision_settings(world_size, force_model_origin, detail_multiplier)?;
        atomic_file(&self.directory.join(&next.name), next.text.as_bytes())?;
        *report = next;
        Ok(())
    }

    pub fn active(&self, world: Option<&World>, context: Option<DrawContext>) -> Vec<&Report> {
        let bundled = self.bundled.iter().filter(|r| r.applies_to(world, context));
        let user: Vec<_> = self
            .user
            .iter()
            .filter(|r| r.applies_to(world, context))
            .collect();
        let mut active: Vec<_> = bundled
            .filter(|report| {
                !user.iter().any(|candidate| {
                    candidate.key == report.key && candidate.overrides_subdivision()
                })
            })
            .collect();
        for report in user {
            if report.overrides_subdivision()
                || !active.iter().any(|candidate| candidate.key == report.key)
            {
                active.push(report);
            }
        }
        active
    }

    pub fn approved(&self) -> impl Iterator<Item = (ApprovalSource, &Report)> {
        self.bundled
            .iter()
            .map(|report| (ApprovalSource::Bundled, report))
            .chain(
                self.user
                    .iter()
                    .map(|report| (ApprovalSource::User, report)),
            )
    }
}

pub struct Ipc {
    root: PathBuf,
    _lock: File,
    session: Option<TempDir>,
    sent_profiles: Vec<u8>,
}

impl Ipc {
    pub fn open(root: &Path) -> io::Result<Self> {
        match fs::DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => (),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(err),
        }
        let meta = fs::symlink_metadata(root)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "QS IPC ディレクトリの権限が不正です",
            ));
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(root.join("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        match fs::remove_file(root.join("control")) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        // With the writer lock held, old sessions can only belong to a stopped Manager.
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry.file_name().to_string_lossy().starts_with("session-")
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(Self {
            root: root.to_owned(),
            _lock: lock,
            session: None,
            sent_profiles: Vec::new(),
        })
    }

    pub fn reset_session(&mut self) {
        self.session = None;
        self.sent_profiles.clear();
    }

    pub fn publish(
        &mut self,
        settings: Settings,
        targets: &[&Report],
        hidden: &[Report],
        analysis_status: AnalysisStatus,
    ) -> io::Result<()> {
        if self.session.is_none() {
            let session = tempfile::Builder::new()
                .prefix("session-")
                .tempdir_in(&self.root)?;
            fs::create_dir(session.path().join("suggestion"))?;
            self.session = Some(session);
        }
        let session = self.session.as_ref().unwrap().path();
        let hidden = if analysis_status.is_active() {
            hidden
        } else {
            &[]
        };
        let targets = targets.iter().copied().filter(|target| {
            !hidden
                .iter()
                .any(|entry| entry.draw_key() == target.draw_key())
        });
        let mut profiles = Vec::new();
        let mut has_targets = false;
        for (role, report) in targets
            .map(|r| (b'V', r))
            .chain(hidden.iter().map(|r| (b'H', r)))
        {
            has_targets |= role == b'V';
            profiles.push(role);
            profiles.extend_from_slice(report.text.as_bytes());
            profiles.push(0x1e);
        }
        if profiles.len() > IPC_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "QS IPC の対象数が上限を超えました",
            ));
        }
        let profile_path = session.join("profiles");
        if profiles != self.sent_profiles || !profile_path.exists() {
            atomic_file(&profile_path, &profiles)?;
            self.sent_profiles = profiles;
        }
        let control = format!(
            "RSQS2 {} {} {}\n",
            settings.analysis.wire(),
            u8::from(settings.enabled && settings.distance && has_targets),
            session.file_name().unwrap().to_string_lossy()
        );
        atomic_file(&self.root.join("control"), control.as_bytes())
    }

    pub fn analysis_status(&self) -> AnalysisStatus {
        let Some(session) = &self.session else {
            return AnalysisStatus::Waiting;
        };
        let path = session.path().join("analysis-status");
        let Ok(file) = File::open(path) else {
            return AnalysisStatus::Waiting;
        };
        if !file
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age <= Duration::from_secs(3))
        {
            return AnalysisStatus::Waiting;
        }

        let mut status = String::new();
        if file.take(16).read_to_string(&mut status).is_err() {
            return AnalysisStatus::Waiting;
        }
        match status.trim_end() {
            "RSQS2 0" => AnalysisStatus::Disabled,
            "RSQS2 1" => AnalysisStatus::Active(Analysis::Primitive),
            "RSQS2 2" => AnalysisStatus::Active(Analysis::Full),
            _ => AnalysisStatus::Waiting,
        }
    }

    fn write_suggestion(&self, report: &Report) -> io::Result<()> {
        let session = self.session.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "解析セッションがありません")
        })?;
        let path = session.path().join("suggestion").join(&report.name);
        atomic_file(&path, report.text.as_bytes())
    }

    pub fn suggestions(&self, include: impl Fn(&Report) -> bool) -> io::Result<Vec<Report>> {
        self.session.as_ref().map_or(Ok(Vec::new()), |session| {
            read_reports(
                &session.path().join("suggestion"),
                MAX_SUGGESTIONS,
                true,
                include,
            )
        })
    }
}

impl Drop for Ipc {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.root.join("control"));
        self.session = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_the_model_origin_override_and_prefers_it_to_a_bundled_report() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config.json");
        let mut targets = Targets::load(&config)?;
        let bundled = targets
            .bundled
            .iter()
            .find(|report| report.world_id().is_some() && report.measured_size().is_some())
            .unwrap()
            .clone();
        let world = World {
            id: bundled.world_id().unwrap().into(),
            name: None,
        };
        targets.approve(&bundled, Some(&world), None)?;

        let user_name = targets.user[0].name.clone();
        targets.update_user_subdivision(&user_name, "", true, "1")?;
        let mut targets = Targets::load(&config)?;
        let active = targets.active(Some(&world), None);
        let active = active
            .iter()
            .find(|report| report.key == bundled.key)
            .unwrap();
        assert_eq!(active.name, user_name);
        assert!(active.force_model_origin());
        assert_eq!(active.manual_world_size(), None);

        targets.update_user_subdivision(&user_name, "1100", true, "1")?;
        assert_eq!(targets.user[0].manual_world_size(), Some("1100"));
        targets.update_user_subdivision(&user_name, "", false, "1")?;
        assert!(!targets.user[0].force_model_origin());
        assert_eq!(targets.user[0].manual_world_size(), None);
        Ok(())
    }

    #[test]
    fn ignores_legacy_split_sizes_and_removes_them_when_editing() -> io::Result<()> {
        let text = format!("{}\n# Manual split size (m): 25\n", BUNDLED_TARGETS[0].1);
        let report = Report::parse("legacy-split.conf", &text)?;
        assert!(!report.has_manual_size);
        let edited = report.with_manual_world_size("1500")?;
        assert_eq!(edited.manual_world_size(), Some("1500"));
        assert!(!edited.text.contains("Manual split size"));
        Ok(())
    }

    #[test]
    fn loads_existing_reports_and_prefers_manually_edited_user_targets() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config.json");
        let mut targets = Targets::load(&config)?;
        assert_eq!(targets.bundled.len(), BUNDLED_TARGETS.len());
        assert!(targets.active(None, None).is_empty());
        let original = targets.bundled[0].clone();
        let world = World {
            id: original.world_id.clone().unwrap(),
            name: Some("テストワールド".into()),
        };
        let edited = original.with_manual_world_size("10000")?;
        assert!(original.with_manual_world_size("NaN").is_err());
        targets.approve(&edited, Some(&world), None)?;

        let targets = Targets::load(&config)?;
        let matches: Vec<_> = targets
            .active(Some(&world), None)
            .into_iter()
            .filter(|report| report.key == original.key)
            .collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].manual_world_size(), Some("10000"));
        assert_eq!(
            field(&matches[0].text, "# VRChat World Name:"),
            Some("テストワールド")
        );
        assert!(
            matches[0]
                .text
                .contains(&format!("https://vrchat.com/home/world/{}/info", world.id))
        );
        assert!(!config.exists());
        Ok(())
    }

    #[test]
    fn separates_transient_reports_from_approvals_and_disables_unmatched_worlds() -> io::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("ipc");
        let mut ipc = Ipc::open(&root)?;
        assert!(Ipc::open(&root).is_err());
        let targets = Targets::load(&tmp.path().join("config.json"))?;
        let report = &targets.bundled[0];
        ipc.publish(
            Settings::default(),
            &[],
            std::slice::from_ref(report),
            AnalysisStatus::Waiting,
        )?;
        assert!(fs::read_to_string(root.join("control"))?.starts_with("RSQS2 1 0 "));
        let path = ipc.session.as_ref().unwrap().path();
        assert!(fs::read(path.join("profiles"))?.is_empty());
        fs::write(path.join("suggestion").join(&report.name), &report.text)?;
        assert_eq!(ipc.suggestions(|_| true)?, [report.clone()]);
        assert!(!targets.directory.exists());

        let settings = Settings {
            distance: false,
            ..Settings::default()
        };
        ipc.publish(
            settings,
            &[&targets.bundled[1]],
            std::slice::from_ref(report),
            AnalysisStatus::Active(Analysis::Primitive),
        )?;
        assert!(fs::read_to_string(root.join("control"))?.starts_with("RSQS2 1 0 "));
        let profiles = fs::read(ipc.session.as_ref().unwrap().path().join("profiles"))?;
        let mut records = profiles.split(|byte| *byte == 0x1e);
        assert_eq!(records.next().unwrap().first(), Some(&b'V'));
        assert_eq!(records.next().unwrap().first(), Some(&b'H'));
        ipc.reset_session();
        assert!(ipc.suggestions(|_| true)?.is_empty());
        drop(ipc);
        assert!(!root.join("control").exists());
        Ok(())
    }

    #[test]
    fn edits_the_saved_approval_without_changing_its_identity() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config.json");
        let mut targets = Targets::load(&config)?;
        let report = targets
            .bundled
            .iter()
            .find(|report| report.measured_size().is_none())
            .unwrap()
            .clone();
        let world = World {
            id: "wrld_29917391-8f96-4fd3-b65b-cf4d2f125160".into(),
            name: Some("凍空の夜想曲".into()),
        };

        assert_eq!(
            report
                .short_hashes()
                .split('-')
                .map(str::len)
                .collect::<Vec<_>>(),
            [6, 6, 6]
        );
        targets.approve(&report, Some(&world), None)?;

        let name = targets.user[0].name.clone();
        assert!(
            targets
                .update_user_subdivision(&name, "-10", false, "1")
                .is_err()
        );
        assert_eq!(
            targets.user[0].manual_world_size(),
            report.manual_world_size()
        );
        targets.update_user_subdivision(&name, "1200", false, "5")?;
        assert!(
            targets
                .update_user_subdivision(&name, "", true, "0")
                .is_err()
        );

        let reloaded = Targets::load(&config)?;
        assert_eq!(reloaded.user.len(), 1);
        assert_eq!(reloaded.user[0].name, name);
        assert_eq!(reloaded.user[0].world_name(), world.name.as_deref());
        assert_eq!(reloaded.user[0].manual_world_size(), Some("1200"));
        assert_eq!(reloaded.user[0].detail_multiplier(), 5.0);
        assert_eq!(reloaded.user[0].measured_size(), None);
        Ok(())
    }

    #[test]
    fn returns_a_saved_approval_to_candidates_without_losing_manual_sizes() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config.json");
        let mut targets = Targets::load(&config)?;
        let template = &targets.bundled[0].text;
        let report = Report::parse(
            "returned-quad.conf",
            &template.replace(field(template, "# VS SHA-1:").unwrap(), &"e".repeat(40)),
        )?
        .with_manual_world_size("1200")?;
        let world = World {
            id: "wrld_11111111-1111-1111-1111-111111111111".into(),
            name: Some("Test world".into()),
        };

        targets.approve(&report, Some(&world), None)?;
        let saved_name = targets.user[0].name.clone();
        let saved_path = targets.directory.join(&saved_name);
        let mut ipc = Ipc::open(&tmp.path().join("ipc"))?;
        assert!(
            targets
                .return_to_suggestions(&saved_name, Some(&world), None, &ipc)
                .is_err()
        );
        assert!(saved_path.is_file());

        ipc.publish(
            Settings::default(),
            &[],
            &[],
            AnalysisStatus::Active(Analysis::Full),
        )?;
        assert!(
            targets
                .return_to_suggestions(&saved_name, None, None, &ipc)
                .is_err()
        );
        let restored = targets.return_to_suggestions(&saved_name, Some(&world), None, &ipc)?;
        assert!(targets.user.is_empty());
        assert!(!saved_path.exists());
        assert_eq!(restored.name, report.name);
        assert_eq!(restored.manual_world_size(), Some("1200"));
        assert_eq!(
            ipc.suggestions(|candidate| !targets.has_approval(candidate, Some(&world), None))?,
            [restored.clone()]
        );

        targets.approve(&restored, Some(&world), None)?;
        assert_eq!(targets.user[0].name, saved_name);
        assert_eq!(targets.user[0].manual_world_size(), Some("1200"));
        Ok(())
    }

    #[test]
    fn saves_and_publishes_approvals_for_the_current_draw_context() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config.json");
        let mut targets = Targets::load(&config)?;
        let bundled = targets.bundled[0].clone();
        let world = World {
            id: bundled.world_id().unwrap().into(),
            name: None,
        };
        let text = bundled
            .text
            .lines()
            .filter(|line| !line.starts_with(DRAW_CONTEXT_LABEL))
            .collect::<Vec<_>>()
            .join("\n")
            .replace(
                field(&bundled.text, "# VS SHA-1:").unwrap(),
                &"a".repeat(40),
            );
        let candidate = Report::parse("same-draw.conf", &text)?;
        let desktop = DrawContext::from_client_mode(ClientMode::Desktop);
        let vr = DrawContext::from_client_mode(ClientMode::Vr);
        assert_eq!(
            DrawContext::from_client_mode(ClientMode::VrInitializing),
            None
        );
        assert!(targets.has_approval(&bundled, Some(&world), desktop));
        assert!(!targets.has_approval(&bundled, Some(&world), vr));

        targets.approve(&candidate, Some(&world), None)?;
        assert!(!targets.has_approval(&candidate, Some(&world), desktop));
        assert!(!targets.has_approval(&candidate, Some(&world), vr));
        targets.approve(&candidate, Some(&world), desktop)?;
        targets.approve(&candidate, Some(&world), vr)?;

        let mut targets = Targets::load(&config)?;
        assert_eq!(targets.user.len(), 3);
        for context in [None, desktop, vr] {
            assert!(
                targets
                    .user
                    .iter()
                    .any(|report| report.draw_context() == context)
            );
        }
        let mut ipc = Ipc::open(&tmp.path().join("ipc"))?;
        for context in [desktop, vr] {
            let active = targets.active(Some(&world), context);
            assert!(active.iter().all(|report| report.draw_context() == context));
            assert_eq!(
                active
                    .iter()
                    .filter(|report| report.draw_key() == candidate.draw_key())
                    .count(),
                1
            );
            ipc.publish(Settings::default(), &active, &[], AnalysisStatus::Waiting)?;
            let session = ipc.session.as_ref().unwrap().path();
            let packet = fs::read_to_string(session.join("profiles"))?;
            for record in packet.split_terminator('\x1e') {
                assert_eq!(
                    field(record, DRAW_CONTEXT_LABEL),
                    context.map(DrawContext::as_str)
                );
            }
        }

        let vr_name = targets
            .user
            .iter()
            .find(|report| report.draw_context() == vr)
            .unwrap()
            .name
            .clone();
        assert!(
            targets
                .return_to_suggestions(&vr_name, Some(&world), desktop, &ipc)
                .is_err()
        );
        let restored = targets.return_to_suggestions(&vr_name, Some(&world), vr, &ipc)?;
        assert_eq!(restored.name, candidate.name);
        assert_eq!(restored.draw_context(), vr);
        assert!(targets.has_approval(&candidate, Some(&world), desktop));
        assert!(!targets.has_approval(&candidate, Some(&world), vr));
        Ok(())
    }

    #[test]
    fn recognizes_bundled_and_user_approvals_by_draw_in_their_world() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut targets = Targets::load(&tmp.path().join("config.json"))?;
        let bundled = targets
            .bundled
            .iter()
            .find(|report| report.world_id.is_some())
            .unwrap()
            .clone();
        let world = World {
            id: bundled.world_id.clone().unwrap(),
            name: None,
        };
        let candidate = Report::parse("renamed-bundled.conf", &bundled.text)?;
        assert!(targets.has_approval(&candidate, Some(&world), None));

        let user = Report::parse(
            "user.conf",
            &bundled.text.replace(
                field(&bundled.text, "# VS SHA-1:").unwrap(),
                &"f".repeat(40),
            ),
        )?;
        assert!(!targets.has_approval(&user, Some(&world), None));
        targets.approve(&user, Some(&world), None)?;
        let renamed = Report::parse("renamed-user.conf", &user.text)?;
        assert!(targets.has_approval(&renamed, Some(&world), None));
        assert!(!targets.has_approval(&renamed, None, None));
        Ok(())
    }

    #[test]
    fn orders_suggestions_from_the_same_poll_by_file_arrival() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut ipc = Ipc::open(&tmp.path().join("ipc"))?;
        ipc.publish(Settings::default(), &[], &[], AnalysisStatus::Waiting)?;
        let directory = ipc.session.as_ref().unwrap().path().join("suggestion");
        let targets = Targets::load(&tmp.path().join("config.json"))?;
        let now = std::time::SystemTime::now();

        for (name, age) in [("z-first.conf", 2), ("a-second.conf", 1)] {
            let path = directory.join(name);
            fs::write(&path, &targets.bundled[0].text)?;
            File::options()
                .write(true)
                .open(path)?
                .set_times(fs::FileTimes::new().set_modified(now - Duration::from_secs(age)))?;
        }

        let reports = ipc.suggestions(|_| true)?;
        assert_eq!(
            reports.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["z-first.conf", "a-second.conf"]
        );
        Ok(())
    }

    #[test]
    fn reads_only_fresh_analysis_status_for_the_current_session() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut ipc = Ipc::open(&tmp.path().join("ipc"))?;
        ipc.publish(Settings::default(), &[], &[], AnalysisStatus::Waiting)?;
        let status = ipc.session.as_ref().unwrap().path().join("analysis-status");

        assert_eq!(ipc.analysis_status(), AnalysisStatus::Waiting);
        for (packet, expected) in [
            ("RSQS1 1\n", AnalysisStatus::Waiting),
            ("RSQS2 0\n", AnalysisStatus::Disabled),
            ("RSQS2 1\n", AnalysisStatus::Active(Analysis::Primitive)),
            ("RSQS2 2\n", AnalysisStatus::Active(Analysis::Full)),
        ] {
            fs::write(&status, packet)?;
            assert_eq!(ipc.analysis_status(), expected);
        }
        OpenOptions::new().write(true).open(status)?.set_times(
            fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(4)),
        )?;
        assert_eq!(ipc.analysis_status(), AnalysisStatus::Waiting);
        ipc.reset_session();
        assert_eq!(ipc.analysis_status(), AnalysisStatus::Waiting);
        Ok(())
    }

    #[test]
    fn temporarily_hides_an_approved_frozen_nocturne_target() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config.json");
        let mut targets = Targets::load(&config)?;
        let world = World {
            id: "wrld_29917391-8f96-4fd3-b65b-cf4d2f125160".into(),
            name: Some("凍空の夜想曲".into()),
        };
        let bundled_active = targets.active(Some(&world), None);
        let bundled = bundled_active[0].clone();
        let active_before = bundled_active.len();
        let approved_before = targets.approved().count();
        targets.approve(&bundled, Some(&world), None)?;
        let name = targets.user[0].name.clone();
        targets.update_user_subdivision(&name, "", false, "5")?;
        assert_eq!(targets.approved().count(), approved_before + 1);
        let active = targets.active(Some(&world), None);
        assert_eq!(active.len(), active_before);
        assert!(
            active
                .iter()
                .any(|report| report.draw_key() == bundled.draw_key())
        );

        let mut ipc = Ipc::open(&tmp.path().join("ipc"))?;
        let settings = Settings {
            analysis: Analysis::Full,
            ..Settings::default()
        };
        ipc.publish(
            settings,
            &active,
            std::slice::from_ref(&bundled),
            AnalysisStatus::Active(Analysis::Full),
        )?;
        let path = ipc.session.as_ref().unwrap().path().join("profiles");
        let roles = |packet: &[u8]| {
            packet
                .split(|byte| *byte == 0x1e)
                .filter_map(|record| record.first().copied())
                .collect::<Vec<_>>()
        };
        let visible_count = active
            .iter()
            .filter(|report| report.draw_key() != bundled.draw_key())
            .count();
        let mut hidden_roles = vec![b'V'; visible_count];
        hidden_roles.push(b'H');
        assert_eq!(roles(&fs::read(&path)?), hidden_roles);
        ipc.publish(
            settings,
            &active,
            &[],
            AnalysisStatus::Active(Analysis::Full),
        )?;
        let packet = fs::read_to_string(&path)?;
        assert_eq!(roles(packet.as_bytes()), vec![b'V'; active_before]);
        assert_eq!(
            packet.matches("# Subdivision detail multiplier: 5").count(),
            1
        );
        assert!(
            packet
                .split('\x1e')
                .any(|record| record.contains(&targets.user[0].text))
        );
        targets.update_user_subdivision(&name, "", false, "1")?;
        assert_eq!(targets.user[0].detail_multiplier(), 1.0);
        assert!(!targets.user[0].text.contains(DETAIL_LABEL));
        assert_eq!(Targets::load(&config)?.user.len(), 1);
        Ok(())
    }
}
