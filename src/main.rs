use std::ffi::OsString;
use std::io;
use std::thread;

use rs_patches_manager::gaze::{GAZE_PATH, GazeSample, GazeWriter, HEARTBEAT_INTERVAL};
use rs_patches_manager::world::{LogSource, WorldMonitor, WorldStatus};

#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "desktop")]
mod gaze_debug;

const USAGE: &str = "使い方: rs-patches-manager [--once] [--log-file PATH | --log-dir PATH]\n\
            rs-patches-manager --gaze-shm | --gaze-debug\n\
    --once      ログ上のワールドを端末に表示して終了\n\
    --log-file  指定したログファイルを読む\n\
    --log-dir   指定したフォルダーの最新ログを読む\n\
    --gaze-shm    無効な視線サンプルを共有メモリに定期送信する\n\
    --gaze-debug  視線座標を手動で指定するウィンドウを開く";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).peekable();
    if let Some(mode) = args.next_if(|arg| arg == "--gaze-shm" || arg == "--gaze-debug") {
        if let Some(arg) = args.next() {
            return Err(invalid(&arg).into());
        }
        if mode == "--gaze-debug" {
            #[cfg(feature = "desktop")]
            return gaze_debug::run(open_gaze_writer()?);
            #[cfg(not(feature = "desktop"))]
            return Err(io::Error::other("--gaze-debug には desktop 機能が必要です").into());
        }
        return run_gaze_writer();
    }
    let mut once = false;
    let mut source = LogSource::Auto;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("--once") => once = true,
            Some("--log-file" | "--log-dir") if matches!(source, LogSource::Auto) => {
                let path = args
                    .next()
                    .filter(|arg| !arg.is_empty())
                    .ok_or_else(|| invalid(&arg))?;
                source = if arg == "--log-file" {
                    LogSource::File(path.into())
                } else {
                    LogSource::Directory(path.into())
                };
            }
            _ => return Err(invalid(&arg).into()),
        }
    }
    if once {
        match WorldMonitor::new(source).poll()? {
            WorldStatus::WaitingForLog => println!("VRChat のログが見つかりません"),
            WorldStatus::OutsideWorld => println!("ログ上で参加中のワールドはありません"),
            WorldStatus::InWorld(world) => {
                if let Some(name) = world.name {
                    println!("{name}");
                }
                println!("{}", world.id);
            }
        }
        return Ok(());
    }
    #[cfg(feature = "desktop")]
    return desktop::run(source);
    #[cfg(not(feature = "desktop"))]
    Err(io::Error::other("GUI なしのビルドでは --once を指定してください").into())
}

fn run_gaze_writer() -> Result<(), Box<dyn std::error::Error>> {
    let mut writer = open_gaze_writer()?;
    println!("{GAZE_PATH} に無効サンプルを送信中 (Ctrl+C で終了)");
    loop {
        thread::sleep(HEARTBEAT_INTERVAL);
        writer.publish(GazeSample::Unavailable);
    }
}

fn open_gaze_writer() -> io::Result<GazeWriter> {
    GazeWriter::open()
        .map_err(|error| io::Error::new(error.kind(), format!("{GAZE_PATH}: {error}")))
}

fn invalid(argument: &OsString) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("引数 {argument:?} を確認してください。\n{USAGE}"),
    )
}
