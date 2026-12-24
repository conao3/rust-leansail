use std::ffi::OsString;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const NAME: &str = "leansail-backend";

fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn resolve(
    explicit: Option<PathBuf>,
    variable: Option<OsString>,
    executable: Option<&Path>,
    search_path: Option<OsString>,
) -> Option<(PathBuf, &'static str)> {
    if let Some(path) = explicit {
        return Some((path, "--backend"));
    }
    if let Some(path) = variable.filter(|path| !path.is_empty()) {
        return Some((PathBuf::from(path), "LEANSAIL_BACKEND"));
    }
    if let Some(path) = executable
        .and_then(Path::parent)
        .map(|directory| directory.join(NAME))
        .filter(|path| is_executable(path))
    {
        return Some((path, "next to leansail"));
    }
    std::env::split_paths(&search_path?)
        .filter(|directory| !directory.as_os_str().is_empty())
        .map(|directory| directory.join(NAME))
        .find(|path| is_executable(path))
        .map(|path| (path, "PATH"))
}

/// Returns the backend executable and where it was found.
pub fn find(explicit: Option<PathBuf>) -> io::Result<(PathBuf, &'static str)> {
    resolve(
        explicit,
        std::env::var_os("LEANSAIL_BACKEND"),
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("PATH"),
    )
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "native Lean backend not found: pass --backend, set LEANSAIL_BACKEND, or put {NAME} next to leansail or on PATH"
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_is_searched_in_order() {
        let root = std::env::temp_dir().join(format!("leansail-backend-{}", std::process::id()));
        let place = |name: &str, mode: u32| {
            let directory = root.join(name);
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join(NAME);
            std::fs::write(&path, "").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        let sibling = place("bin", 0o755);
        let unusable = place("unusable", 0o644);
        let on_path = place("path", 0o755);
        let executable = sibling.with_file_name("leansail");
        let elsewhere = root.join("elsewhere/leansail");
        let search = || {
            Some(
                std::env::join_paths([unusable.parent().unwrap(), on_path.parent().unwrap()])
                    .unwrap(),
            )
        };
        let found = |explicit: Option<&str>, variable: Option<&str>, executable: &Path, path| {
            resolve(
                explicit.map(PathBuf::from),
                variable.map(OsString::from),
                Some(executable),
                path,
            )
            .map(|(path, _)| path)
        };

        assert_eq!(
            found(Some("/option"), Some("/variable"), &executable, search()),
            Some("/option".into())
        );
        assert_eq!(
            found(None, Some("/variable"), &executable, search()),
            Some("/variable".into())
        );
        assert_eq!(
            found(None, Some(""), &executable, search()),
            Some(sibling.clone())
        );
        assert_eq!(found(None, None, &elsewhere, search()), Some(on_path));
        assert_eq!(found(None, None, &elsewhere, None), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
