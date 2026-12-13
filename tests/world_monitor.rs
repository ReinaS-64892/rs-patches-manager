use std::fs::{self, OpenOptions};
use std::io::Write;

use rs_patches_manager::world::{ClientMode, LogSource, World, WorldMonitor, WorldStatus};

const ONE: &str = "wrld_00000000-0000-4000-8000-000000000001";
const TWO: &str = "wrld_00000000-0000-4000-8000-000000000002";

fn event(message: &str) -> String {
    format!("2026.12.11 02:39:30 Debug      -  {message}\r\n")
}

fn join(id: &str) -> String {
    event(&format!("[Behaviour] Joining {id}:42~region(jp)"))
}

fn world(id: &str, name: &str) -> WorldStatus {
    WorldStatus::InWorld(World {
        id: id.into(),
        name: Some(name.into()),
    })
}

#[test]
fn follows_append_only_logs_without_publishing_a_partial_event() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.txt");
    let mut monitor = WorldMonitor::new(LogSource::File(path.clone()));
    assert_eq!(monitor.poll()?, WorldStatus::WaitingForLog);
    assert_eq!(monitor.client_mode(), ClientMode::Unknown);

    let mut log = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(path)?;
    log.write_all(event("VR Disabled").as_bytes())?;
    log.write_all(event("[Behaviour] Entering Room: 最初のワールド").as_bytes())?;
    let joining = join(ONE);
    log.write_all(joining.trim_end().as_bytes())?;
    assert_eq!(monitor.poll()?, WorldStatus::OutsideWorld);
    assert_eq!(monitor.client_mode(), ClientMode::Desktop);
    log.write_all(b"\r\n")?;
    assert_eq!(monitor.poll()?, world(ONE, "最初のワールド"));

    log.write_all(event(&format!("[Behaviour] Destination fetching: {TWO}:2")).as_bytes())?;
    assert_eq!(monitor.poll()?, world(ONE, "最初のワールド"));
    log.write_all(event("[Behaviour] OnLeftRoom").as_bytes())?;
    assert_eq!(monitor.poll()?, WorldStatus::OutsideWorld);
    log.write_all(event("[Behaviour] Entering Room: Next World").as_bytes())?;
    log.write_all(join(TWO).as_bytes())?;
    assert_eq!(monitor.poll()?, world(TWO, "Next World"));
    assert_eq!(monitor.client_mode(), ClientMode::Desktop);
    log.write_all(event("VRCApplication: OnApplicationQuit at 12.34").as_bytes())?;
    assert_eq!(monitor.poll()?, WorldStatus::OutsideWorld);
    assert_eq!(monitor.client_mode(), ClientMode::Unknown);
    Ok(())
}

#[test]
fn switches_to_new_session_and_discards_state_after_replacement() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let old = dir.path().join("output_log_2026-12-11_02-29-21.txt");
    let new = dir.path().join("output_log_2026-12-11_02-39-20.txt");
    fs::write(
        &old,
        event("VR Disabled") + &event("[Behaviour] Entering Room: Old") + &join(ONE),
    )?;
    let mut monitor = WorldMonitor::new(LogSource::Directory(dir.path().into()));
    assert_eq!(monitor.poll()?, world(ONE, "Old"));
    assert_eq!(monitor.client_mode(), ClientMode::Desktop);

    fs::write(&new, event("Initializing VRSDK."))?;
    assert_eq!(monitor.poll()?, WorldStatus::OutsideWorld);
    assert_eq!(monitor.client_mode(), ClientMode::VrInitializing);
    fs::write(&old, event("[Behaviour] Entering Room: Old") + &join(ONE))?;
    assert_eq!(monitor.poll()?, WorldStatus::OutsideWorld);
    let mut log = OpenOptions::new().append(true).open(&new)?;
    log.write_all(event("STEAMVR HMD Model: Test Headset").as_bytes())?;
    log.write_all(event("[Behaviour] Entering Room: New").as_bytes())?;
    log.write_all(join(TWO).as_bytes())?;
    assert_eq!(monitor.poll()?, world(TWO, "New"));
    assert_eq!(monitor.client_mode(), ClientMode::Vr);

    let replacement = dir.path().join("replacement.txt");
    fs::write(&replacement, join(ONE))?;
    fs::rename(replacement, new)?;
    assert_eq!(
        monitor.poll()?,
        WorldStatus::InWorld(World {
            id: ONE.into(),
            name: None
        })
    );
    assert_eq!(monitor.client_mode(), ClientMode::Unknown);
    Ok(())
}
