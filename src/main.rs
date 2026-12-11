use std::ffi::OsString;
use std::io;

use rs_patches_manager::world::{LogSource, WorldMonitor, WorldStatus};

#[cfg(feature = "desktop")]
mod desktop;

const USAGE: &str = "使い方: rs-patches-manager [--once] [--log-file PATH | --log-dir PATH]\n\
    --once      ログ上のワールドを端末に表示して終了\n\
    --log-file  指定したログファイルを読む\n\
    --log-dir   指定したフォルダーの最新ログを読む";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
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

fn invalid(argument: &OsString) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("引数 {argument:?} を確認してください。\n{USAGE}"),
    )
}
