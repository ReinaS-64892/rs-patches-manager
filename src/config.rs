use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tempfile::NamedTempFile;

use crate::dfr_settings::ManagerSettings;

const DFR_SECTION: &str = "DXVK-DFR";

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct DfrConfig {
    pub management_disabled: bool,
    #[serde(flatten)]
    pub settings: ManagerSettings,
}

pub fn path() -> io::Result<PathBuf> {
    config_path(
        env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        env::home_dir(),
    )
}

fn config_path(xdg: Option<PathBuf>, home: Option<PathBuf>) -> io::Result<PathBuf> {
    xdg.filter(|path| path.is_absolute())
        .or_else(|| home.map(|path| path.join(".config")))
        .map(|base| base.join("rs-patches-manager/config.json"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "設定ディレクトリが見つかりません"))
}

pub fn load_dfr(path: &Path) -> io::Result<Option<DfrConfig>> {
    let mut document = read_document(path)?;
    if let Some(value) = document.remove(DFR_SECTION) {
        let settings: DfrConfig = serde_json::from_value(value)?;
        settings.settings.validate()?;
        Ok(Some(settings))
    } else {
        Ok(None)
    }
}

pub fn save_dfr(path: &Path, config: DfrConfig) -> io::Result<()> {
    config.settings.validate()?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    // Lock the directory across the read and atomic replacement. A lock on the
    // config file itself would be tied to the old inode after rename.
    let directory = File::open(parent)?;
    directory.lock()?;
    let mut document = read_document(path)?;
    let section = document
        .entry(DFR_SECTION)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "DXVK-DFR は JSON オブジェクトである必要があります",
            )
        })?;
    let Value::Object(saved) = serde_json::to_value(config)? else {
        unreachable!("DFR settings serialize as an object")
    };
    section.extend(saved);

    let mut staged = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut staged, &document)?;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    directory.sync_all()
}

fn read_document(path: &Path) -> io::Result<Map<String, Value>> {
    match File::open(path) {
        Ok(file) => Ok(serde_json::from_reader(BufReader::new(file))?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_xdg_and_ignores_relative_overrides() {
        let home = || Some(PathBuf::from("/home/tester"));
        assert_eq!(
            config_path(Some("/tmp/xdg".into()), home()).unwrap(),
            PathBuf::from("/tmp/xdg/rs-patches-manager/config.json")
        );
        for xdg in [None, Some("".into()), Some("relative".into())] {
            assert_eq!(
                config_path(xdg, home()).unwrap(),
                PathBuf::from("/home/tester/.config/rs-patches-manager/config.json")
            );
        }
    }

    #[test]
    fn saves_and_restores_every_setting_and_keeps_other_keys() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("app/config.json");
        assert_eq!(load_dfr(&path)?, None);
        save_dfr(&path, DfrConfig::default())?;
        assert_eq!(load_dfr(&path)?, Some(DfrConfig::default()));
        assert!(!DfrConfig::default().settings.enabled);
        fs::write(
            &path,
            r#"{"DXVK-DFR":{"format":0,"future":9},"quad":{"enabled":true}}"#,
        )?;
        let partial = load_dfr(&path)?.unwrap();
        assert_eq!(partial.settings.format, 0);
        assert_eq!(partial.settings.dot_radius, 8);
        let config = DfrConfig {
            management_disabled: true,
            settings: ManagerSettings {
                enabled: true,
                format: 42,
                flip_y: false,
                full_area: 12.5,
                mid_area: 25.0,
                debug: true,
                dot: true,
                dot_radius: 18,
            },
        };
        save_dfr(&path, config)?;
        assert_eq!(load_dfr(&path)?, Some(config));
        let json = read_document(&path)?;
        assert_eq!(json[DFR_SECTION]["future"], 9);
        assert_eq!(json[DFR_SECTION]["management_disabled"], true);
        assert_eq!(json["quad"]["enabled"], true);
        Ok(())
    }

    #[test]
    fn preserves_unreadable_config() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.json");
        for content in ["{invalid", r#"{"DXVK-DFR":false}"#] {
            fs::write(&path, content)?;
            assert!(load_dfr(&path).is_err());
            assert!(save_dfr(&path, DfrConfig::default()).is_err());
            assert_eq!(fs::read_to_string(&path)?, content);
        }
        Ok(())
    }
}
