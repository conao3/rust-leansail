use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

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

/// Runs `task` for every index below `count` on all CPUs and keeps the order.
fn parallel_map<T: Send>(
    count: usize,
    task: impl Fn(usize) -> io::Result<T> + Sync,
) -> io::Result<Vec<T>> {
    let threads = thread::available_parallelism()
        .map_or(1, |threads| threads.get())
        .min(count);
    let next = AtomicUsize::new(0);
    let work = || {
        let mut results = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= count {
                return Ok(results);
            }
            results.push((index, task(index)?));
        }
    };
    let parts = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        workers
            .into_iter()
            .map(|worker| worker.join().expect("hash worker panicked"))
            .collect::<io::Result<Vec<_>>>()
    })?;
    let mut results: Vec<_> = parts.into_iter().flatten().collect();
    results.sort_unstable_by_key(|(index, _)| *index);
    Ok(results.into_iter().map(|(_, value)| value).collect())
}

const FORMAT_VERSION: u64 = 2;
const PAYLOAD_CHUNK: usize = 8 * 1024 * 1024;

/// Hashes the SHA-256 digests of the payload's chunks, which are computed in parallel.
fn hash_payload(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    let count = usize::try_from(length.div_ceil(PAYLOAD_CHUNK as u64)).map_err(io::Error::other)?;
    let digests = parallel_map(count, |index| {
        let start = index as u64 * PAYLOAD_CHUNK as u64;
        let end = length.min(start + PAYLOAD_CHUNK as u64);
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut offset = start;
        while offset < end {
            let size = buffer.len().min((end - offset) as usize);
            file.read_exact_at(&mut buffer[..size], offset)?;
            hash.update(&buffer[..size]);
            offset += size as u64;
        }
        Ok(hash.finalize())
    })?;
    let mut hash = Sha256::new();
    for digest in digests {
        hash.update(digest);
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
        return Err(insecure_directory(path));
    }
    Ok(())
}

fn insecure_directory(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "index cache directory '{}' must be owned by current user, not a symlink, and mode 0700",
            path.display()
        ),
    )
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

const DEFAULT_GENERATIONS: usize = 3;

fn generation_limit(value: Option<std::ffi::OsString>) -> usize {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return DEFAULT_GENERATIONS;
    };
    match value.to_str().and_then(|value| value.parse().ok()) {
        Some(limit) if limit > 0 => limit,
        _ => {
            eprintln!(
                "leansail: LEANSAIL_INDEX_CACHE_GENERATIONS must be a positive integer, using {DEFAULT_GENERATIONS}"
            );
            DEFAULT_GENERATIONS
        }
    }
}

/// Returns when a generation was saved if it belongs to `working_directory`.
fn generation_time(directory: &Path, working_directory: &Value) -> io::Result<Option<SystemTime>> {
    let metadata = directory.join("metadata.json");
    if !is_secure_entry(directory, true)? || !is_secure_entry(&metadata, false)? {
        return Ok(None);
    }
    let stored: Value = serde_json::from_slice(&fs::read(&metadata)?)?;
    let name = directory.file_name().and_then(|name| name.to_str());
    if stored["key"].as_str() != name || stored["working_directory"] != *working_directory {
        return Ok(None);
    }
    Ok(Some(fs::symlink_metadata(&metadata)?.modified()?))
}

fn remove_generation(directory: &Path) -> io::Result<()> {
    // Without its metadata, a partly removed generation is a cache miss.
    fs::remove_file(directory.join("metadata.json"))?;
    match fs::remove_file(directory.join("snapshot.bin")) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::remove_dir(directory)
}

/// Keeps the generation `key` and the newest others of the same working directory.
fn prune_generations(
    root: &Path,
    key: &str,
    working_directory: &Value,
    limit: usize,
) -> io::Result<()> {
    let mut generations = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let is_key = name.to_str().is_some_and(|name| {
            name != key && name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if is_key && let Ok(Some(time)) = generation_time(&entry.path(), working_directory) {
            generations.push((time, entry.path()));
        }
    }
    generations.sort();
    generations.reverse();
    for (_, directory) in generations.iter().skip(limit - 1) {
        if let Err(error) = remove_generation(directory) {
            eprintln!(
                "leansail: failed to remove index cache generation {}: {error}",
                directory.display()
            );
        }
    }
    Ok(())
}

/// Commits from concurrent sessions take turns so that pruning never sees a partial one.
fn lock_commits(root: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join("commit.lock"))?;
    file.lock()?;
    Ok(file)
}

/// A process in another PID namespace can look dead, so age is checked as well.
const ABANDONED_AFTER: Duration = Duration::from_secs(60 * 60);

/// Returns the session that owns a `snapshot.bin.<owner>.*` file.
fn temporary_owner(name: &str) -> Option<libc::pid_t> {
    let (owner, _) = name.strip_prefix("snapshot.bin.")?.split_once('.')?;
    owner.parse().ok().filter(|owner| *owner > 0)
}

fn process_is_gone(pid: libc::pid_t) -> bool {
    let result = unsafe { libc::kill(pid, 0) };
    result != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Removes snapshots left by sessions that ended while saving.
fn remove_abandoned_temporaries(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Some(owner) = entry.file_name().to_str().and_then(temporary_owner) else {
            continue;
        };
        // Another session may commit or remove its file at any time.
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let is_old = metadata
            .modified()?
            .elapsed()
            .is_ok_and(|age| age >= ABANDONED_AFTER);
        if metadata.is_file() && is_old && process_is_gone(owner) {
            match fs::remove_file(entry.path()) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Encodes a path without loss. UTF-8 paths stay strings to keep existing keys valid.
fn path_identity(path: &Path) -> Value {
    match path.to_str() {
        Some(path) => json!(path),
        None => json!(path.as_os_str().as_bytes()),
    }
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
    let root = cache_root()?;
    if root.to_str().is_none() {
        // The backend receives paths below the root as JSON strings.
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "index cache directory '{}' must be valid UTF-8",
                root.display()
            ),
        ));
    }
    if options.prepare_temp {
        ensure_secure_dir(&root)?;
        if let Err(error) = remove_abandoned_temporaries(&root) {
            eprintln!("leansail: failed to remove abandoned index snapshots: {error}");
        }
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
    let mut entries = parallel_map(files.len(), |index| {
        let path = files[index]
            .as_str()
            .ok_or_else(|| io::Error::other("index file path is not a string"))?;
        Ok(json!([path, hash_file(Path::new(path))?]))
    })?;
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
        "working_directory": path_identity(&working_directory),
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
        let _lock = lock_commits(&root)?;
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
            let digest = hash_payload(source)?;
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
            hash_payload(&payload)?
        };
        let value = json!({
            "key": key,
            "version": FORMAT_VERSION,
            "toolchain": toolchain,
            "payload_sha256": payload_sha256,
            "working_directory": identity["working_directory"],
        });
        write_secure_atomic(&directory, &metadata, &serde_json::to_vec(&value)?)?;
        let limit = generation_limit(std::env::var_os("LEANSAIL_INDEX_CACHE_GENERATIONS"));
        if let Err(error) = prune_generations(&root, &key, &identity["working_directory"], limit) {
            eprintln!("leansail: failed to prune the index cache: {error}");
        }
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
            ) => match hash_payload(&payload) {
                Ok(payload_hash) => model::cache_valid(
                    cached_files,
                    &key,
                    cached_version,
                    FORMAT_VERSION,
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

fn cache_root() -> io::Result<PathBuf> {
    resolve_cache_root(
        std::env::var_os("LEANSAIL_INDEX_CACHE_DIR"),
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("HOME"),
    )
}

/// Describes the cache directory, or fails when lookups would reject it.
pub fn check_root() -> io::Result<String> {
    let root = cache_root()?;
    if fs::symlink_metadata(&root).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
        return Ok(format!("{} (created on first use)", root.display()));
    }
    if is_secure_entry(&root, true)? {
        Ok(root.display().to_string())
    } else {
        Err(insecure_directory(&root))
    }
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
    fn generation_limit_is_a_positive_integer() {
        for (value, expected) in [
            (None, DEFAULT_GENERATIONS),
            (Some(""), DEFAULT_GENERATIONS),
            (Some("0"), DEFAULT_GENERATIONS),
            (Some("-1"), DEFAULT_GENERATIONS),
            (Some("many"), DEFAULT_GENERATIONS),
            (Some("1"), 1),
            (Some("12"), 12),
        ] {
            assert_eq!(generation_limit(value.map(Into::into)), expected);
        }
    }

    #[test]
    fn parallel_map_keeps_order_and_reports_errors() {
        assert_eq!(
            parallel_map(100, |index| Ok(index * 2)).unwrap(),
            (0..100).map(|index| index * 2).collect::<Vec<_>>()
        );
        assert!(parallel_map(0, |_| Ok(())).unwrap().is_empty());
        let failing = |index| match index {
            70 => Err(io::Error::other("unreadable")),
            _ => Ok(()),
        };
        assert!(parallel_map(100, failing).is_err());
    }

    #[test]
    fn payload_hash_covers_every_chunk() {
        let path = std::env::temp_dir().join(format!("leansail-payload-{}", std::process::id()));
        let mut payload = vec![7u8; 2 * PAYLOAD_CHUNK + 5];
        fs::write(&path, &payload).unwrap();
        let original = hash_payload(&path).unwrap();
        let chunks = Sha256::new()
            .chain_update(Sha256::digest(vec![7u8; PAYLOAD_CHUNK]))
            .chain_update(Sha256::digest(vec![7u8; PAYLOAD_CHUNK]))
            .chain_update(Sha256::digest([7u8; 5]));
        assert_eq!(original, hex(&chunks.finalize()));
        for index in [0, PAYLOAD_CHUNK, 2 * PAYLOAD_CHUNK + 4] {
            payload[index] ^= 1;
            fs::write(&path, &payload).unwrap();
            assert_ne!(original, hash_payload(&path).unwrap(), "{index}");
            payload[index] ^= 1;
        }
        fs::remove_file(&path).unwrap();
    }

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
