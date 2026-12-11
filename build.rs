use std::{env, fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    let directory = "assets/quad-subdivision/verified-target";
    println!("cargo:rerun-if-changed={directory}");
    let mut reports = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "conf") {
            reports.push((
                entry.file_name().into_string().expect("UTF-8 report name"),
                fs::read_to_string(path)?,
            ));
        }
    }
    reports.sort();
    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR")).join("quad_targets.rs");
    fs::write(
        output,
        format!("const BUNDLED_TARGETS: &[(&str, &str)] = &{reports:?};"),
    )
}
