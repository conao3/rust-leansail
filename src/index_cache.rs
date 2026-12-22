use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

leanfran::lean! {
    pub mod model;
    r#"
    def cacheValid (cachedFiles files : String) (cachedVersion version : UInt64)
        (cachedToolchain toolchain cachedPayload payload : String) : Bool :=
      cachedFiles == files && cachedVersion == version &&
      cachedToolchain == toolchain && cachedPayload == payload

    theorem valid_requires_current_files (cachedFiles files : String)
        (cachedVersion version : UInt64) (cachedToolchain toolchain cachedPayload payload : String)
        (h : cacheValid cachedFiles files cachedVersion version cachedToolchain toolchain cachedPayload payload = true) :
        cachedFiles = files := by
      simp_all [cacheValid, Bool.and_assoc]

    theorem valid_requires_current_version (cachedFiles files : String)
        (cachedVersion version : UInt64) (cachedToolchain toolchain cachedPayload payload : String)
        (h : cacheValid cachedFiles files cachedVersion version cachedToolchain toolchain cachedPayload payload = true) :
        cachedVersion = version := by
      simp_all [cacheValid, Bool.and_assoc]

    theorem valid_requires_current_toolchain (cachedFiles files : String)
        (cachedVersion version : UInt64) (cachedToolchain toolchain cachedPayload payload : String)
        (h : cacheValid cachedFiles files cachedVersion version cachedToolchain toolchain cachedPayload payload = true) :
        cachedToolchain = toolchain := by
      simp_all [cacheValid, Bool.and_assoc]

    theorem valid_requires_current_payload (cachedFiles files : String)
        (cachedVersion version : UInt64) (cachedToolchain toolchain cachedPayload payload : String)
        (h : cacheValid cachedFiles files cachedVersion version cachedToolchain toolchain cachedPayload payload = true) :
        cachedPayload = payload := by
      simp_all [cacheValid, Bool.and_assoc]

    theorem matching_cache_is_valid (files toolchain payload : String) (version : UInt64) :
        cacheValid files files version version toolchain toolchain payload payload = true := by
      simp [cacheValid]
    "#
}

pub struct Options {
    pub commit: bool,
    pub prepare_temp: bool,
    pub payload: Option<PathBuf>,
    pub expected_key: Option<String>,
    pub parent_pid: Option<u32>,
}

fn string<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("index cache field {key} is not a string")))
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let length = file.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        hash.update(&buffer[..length]);
    }
    Ok(hex(&hash.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn create_secure_dir_all(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path)
}

fn is_secure_entry(path: &Path, expect_dir: bool) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        return Ok(false);
    }
    if expect_dir != metadata.is_dir() || (!expect_dir && !metadata.is_file()) {
        return Ok(false);
    }
    let euid = unsafe { libc::geteuid() };
    if metadata.uid() != euid {
        return Ok(false);
    }
    if metadata.mode() & 0o022 != 0 {
        return Ok(false);
    }
    Ok(true)
}

fn ensure_secure_dir(path: &Path) -> io::Result<()> {
    create_secure_dir_all(path)?;
    if !is_secure_entry(path, true)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "index cache directory '{}' must be owned by current user, not a symlink, and mode 0700",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn write_secure_atomic(directory: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = directory.join(format!("metadata.{}.json", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    if let Err(error) = file
        .write_all(bytes)
        .and_then(|()| fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)))
        .and_then(|()| fs::rename(&temporary, target))
    {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn check_parent_guard(expected_parent_pid: Option<u32>) -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if let Some(expected) = expected_parent_pid {
        let actual = unsafe { libc::getppid() };
        if actual < 0 || actual as u32 != expected {
            return Ok(false);
        }
    }
    Ok(true)
}

struct TempCleanup<'a>(Option<&'a Path>);

impl Drop for TempCleanup<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn run(options: Options) -> io::Result<i32> {
    let mut cleanup = TempCleanup(options.payload.as_deref());
    if !check_parent_guard(options.parent_pid)? {
        return Ok(1);
    }
    let root = resolve_cache_root(
        std::env::var_os("LEANSAIL_INDEX_CACHE_DIR"),
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("HOME"),
    )?;
    if options.prepare_temp {
        ensure_secure_dir(&root)?;
        let owner_pid = options.parent_pid.unwrap_or_else(std::process::id);
        let temporary = root.join(format!("snapshot.bin.{owner_pid}.{}", std::process::id()));
        println!("{}", json!({"temporary": temporary, "root": root}));
        return Ok(0);
    }

    let input: Value = serde_json::from_reader(io::stdin())?;
    let toolchain = string(&input, "toolchain")?;
    let files = input["files"]
        .as_array()
        .ok_or_else(|| io::Error::other("index cache requires a file list"))?;
    let mut entries = files
        .iter()
        .map(|path| {
            let path = path
                .as_str()
                .ok_or_else(|| io::Error::other("index file path is not a string"))?;
            Ok(json!([path, hash_file(Path::new(path))?]))
        })
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry[0].as_str().unwrap().to_owned());
    let working_directory = std::env::current_dir()?;
    let manifest = working_directory
        .ancestors()
        .map(|directory| directory.join("lake-manifest.json"))
        .find(|path| path.is_file())
        .map(|path| hash_file(&path))
        .transpose()?;
    let identity = json!({
        "toolchain": toolchain,
        "backend": hash_file(Path::new(string(&input, "backend")?))?,
        "host": hash_file(&std::env::current_exe()?)?,
        "source_path": input["source_path"],
        "search_path": input["search_path"],
        "working_directory": working_directory,
        "manifest": manifest,
        "schema": 1,
    });
    let key = hex(&Sha256::digest(serde_json::to_vec(&json!([
        identity, entries
    ]))?));
    let directory = root.join(&key);
    let payload = directory.join("snapshot.bin");
    let metadata = directory.join("metadata.json");

    if options.commit {
        if options
            .expected_key
            .as_deref()
            .is_some_and(|expected| expected != key)
        {
            println!(
                "{}",
                json!({"path":payload, "key":key, "valid":false, "files":files.len()})
            );
            return Ok(0);
        }
        ensure_secure_dir(&root)?;
        ensure_secure_dir(&directory)?;
        let payload_sha256 = if let Some(source) = options.payload.as_deref() {
            let meta = fs::symlink_metadata(source)?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "index cache payload source must be a regular non-symlink file",
                ));
            }
            if meta.uid() != unsafe { libc::geteuid() } {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "index cache payload source is not owned by current user",
                ));
            }
            fs::set_permissions(source, fs::Permissions::from_mode(0o600))?;
            let digest = hash_file(source)?;
            fs::rename(source, &payload)?;
            cleanup.0 = None;
            digest
        } else {
            fs::set_permissions(&payload, fs::Permissions::from_mode(0o600))?;
            if !is_secure_entry(&payload, false)? {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "index cache snapshot payload failed ownership or permission check",
                ));
            }
            hash_file(&payload)?
        };
        let value = json!({
            "key": key,
            "version": 1,
            "toolchain": toolchain,
            "payload_sha256": payload_sha256,
        });
        write_secure_atomic(&directory, &metadata, &serde_json::to_vec(&value)?)?;
        println!(
            "{}",
            json!({"path":payload, "key":key, "valid":true, "files":files.len()})
        );
        return Ok(0);
    }

    // Lookup mode never creates directories on disk and rejects insecure entries.
    if !is_secure_entry(&root, true)?
        || !is_secure_entry(&directory, true)?
        || !is_secure_entry(&metadata, false)?
        || !is_secure_entry(&payload, false)?
    {
        println!(
            "{}",
            json!({"path":payload, "key":key, "valid":false, "files":files.len()})
        );
        return Ok(0);
    }

    let stored = match fs::read(&metadata) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes).ok(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let valid = if let Some(stored) = &stored {
        match (
            stored["key"].as_str(),
            stored["version"].as_u64(),
            stored["toolchain"].as_str(),
            stored["payload_sha256"].as_str(),
        ) {
            (
                Some(cached_files),
                Some(cached_version),
                Some(cached_toolchain),
                Some(cached_payload),
            ) => match hash_file(&payload) {
                Ok(payload_hash) => model::cache_valid(
                    cached_files,
                    &key,
                    cached_version,
                    1,
                    cached_toolchain,
                    toolchain,
                    cached_payload,
                    &payload_hash,
                ),
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(error),
            },
            _ => false,
        }
    } else {
        false
    };
    println!(
        "{}",
        json!({"path":payload, "key":key, "valid":valid, "files":files.len()})
    );
    Ok(0)
}

fn non_empty_path(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|entry| !entry.is_empty()).map(PathBuf::from)
}

fn resolve_cache_root(
    explicit: Option<std::ffi::OsString>,
    xdg_cache_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> io::Result<PathBuf> {
    if let Some(root) = non_empty_path(explicit) {
        return Ok(root);
    }
    if let Some(xdg) = non_empty_path(xdg_cache_home).filter(|path| path.is_absolute()) {
        return Ok(xdg.join("leansail/index"));
    }
    let home = non_empty_path(home).ok_or_else(|| io::Error::other("HOME is required"))?;
    Ok(home.join(".cache/leansail/index"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_root_follows_xdg_base_directory_rules() {
        assert_eq!(
            resolve_cache_root(
                Some("/custom/cache".into()),
                Some("/xdg".into()),
                Some("/home/user".into()),
            )
            .unwrap(),
            PathBuf::from("/custom/cache")
        );
        assert_eq!(
            resolve_cache_root(
                Some("".into()),
                Some("/xdg".into()),
                Some("/home/user".into()),
            )
            .unwrap(),
            PathBuf::from("/xdg/leansail/index")
        );
        assert_eq!(
            resolve_cache_root(None, Some("".into()), Some("/home/user".into())).unwrap(),
            PathBuf::from("/home/user/.cache/leansail/index")
        );
        assert_eq!(
            resolve_cache_root(None, Some("relative/xdg".into()), Some("/home/user".into()),)
                .unwrap(),
            PathBuf::from("/home/user/.cache/leansail/index")
        );
        assert!(resolve_cache_root(None, Some("".into()), Some("".into())).is_err());
    }
}
