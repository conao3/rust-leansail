use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::toolchain::{Project, SUPPORTED_LEAN};
use crate::{backend, index_cache};

fn check_backend(explicit: Option<PathBuf>) -> Result<String, String> {
    let (path, source) = backend::find(explicit).map_err(|error| error.to_string())?;
    let shown = format!("{} ({source})", path.display());
    let output = Command::new(&path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{shown}: {error}"))?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() {
        return Err(format!("{shown}: --version failed with {}", output.status));
    }
    if !version.contains(&format!("(Lean {SUPPORTED_LEAN})")) {
        return Err(format!(
            "{shown}: expected a backend for Lean {SUPPORTED_LEAN}, got '{version}'"
        ));
    }
    Ok(shown)
}

fn check_project() -> Result<String, String> {
    let directory = std::env::current_dir().map_err(|error| error.to_string())?;
    match Project::find(&directory) {
        Some(project) if project.is_unsupported() => Err(project.warning()),
        Some(project) => Ok(format!(
            "{} ({})",
            project.toolchain,
            project.file.display()
        )),
        None => Ok("no lean-toolchain file found".to_owned()),
    }
}

/// Reports the setup of the current directory. Returns 1 when a check fails.
pub fn run(explicit_backend: Option<PathBuf>) -> io::Result<i32> {
    println!(
        "leansail {} for Lean {SUPPORTED_LEAN}",
        env!("CARGO_PKG_VERSION")
    );
    let checks = [
        ("backend", check_backend(explicit_backend)),
        ("project toolchain", check_project()),
        (
            "index cache",
            index_cache::check_root().map_err(|error| error.to_string()),
        ),
    ];
    let mut code = 0;
    for (name, result) in checks {
        match result {
            Ok(detail) => println!("[ok] {name}: {detail}"),
            Err(detail) => {
                println!("[error] {name}: {detail}");
                code = 1;
            }
        }
    }
    Ok(code)
}
