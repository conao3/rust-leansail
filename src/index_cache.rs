use std::fs::{self, File};
use std::io::{self, Read};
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

pub fn run(commit: bool) -> io::Result<i32> {
    #[cfg(target_os = "linux")]
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::getppid() == 1 {
            libc::_exit(1);
        }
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
    let root = resolve_cache_root(
        std::env::var_os("LEANSAIL_INDEX_CACHE_DIR"),
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("HOME"),
    )?;
    let directory = root.join(&key);
    fs::create_dir_all(&directory)?;
    let payload = directory.join("snapshot.bin");
    let metadata = directory.join("metadata.json");
    if commit {
        let value = json!({"key":key, "version":1, "toolchain":toolchain, "payload_sha256":hash_file(&payload)?});
        let temporary = directory.join(format!("metadata.{}.json", std::process::id()));
        fs::write(&temporary, serde_json::to_vec(&value)?)?;
        fs::rename(temporary, &metadata)?;
        println!(
            "{}",
            json!({"path":payload, "key":key, "valid":true, "files":files.len()})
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
