use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const SUPPORTED_LEAN: &str = "4.35.0";

pub struct Project {
    pub file: PathBuf,
    pub toolchain: String,
}

impl Project {
    /// Finds the nearest `lean-toolchain`, searching upward like elan.
    pub fn find(directory: &Path) -> Option<Self> {
        let file = directory
            .ancestors()
            .map(|directory| directory.join("lean-toolchain"))
            .find(|path| path.is_file())?;
        let mut contents = Vec::new();
        File::open(&file)
            .ok()?
            .take(1024)
            .read_to_end(&mut contents)
            .ok()?;
        let toolchain = String::from_utf8_lossy(&contents).trim().to_owned();
        Some(Self { file, toolchain })
    }

    /// Custom toolchain names do not tell their Lean version, so they are not a mismatch.
    pub fn is_unsupported(&self) -> bool {
        let tag = self.toolchain.rsplit(':').next().unwrap_or_default();
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let names_version =
            version.starts_with(|c: char| c.is_ascii_digit()) || tag.starts_with("nightly");
        names_version && version != SUPPORTED_LEAN
    }

    pub fn warning(&self) -> String {
        format!(
            "{} selects Lean toolchain '{}', but leansail supports Lean {SUPPORTED_LEAN} only.",
            self.file.display(),
            self.toolchain
        )
    }
}

fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    if !path.starts_with('/') {
        return None;
    }
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push((high * 16 + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
}

pub fn project_warning(initialize: &Value) -> Option<String> {
    let root = file_uri_path(initialize["params"]["rootUri"].as_str()?)?;
    let project = Project::find(&root)?;
    project.is_unsupported().then(|| project.warning())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn supported_version_matches_the_generated_code() {
        let manifest: Value =
            serde_json::from_str(include_str!("../leanfran.manifest.json")).unwrap();
        assert!(
            manifest["languages"]["rust"]["compiler"]
                .as_str()
                .unwrap()
                .ends_with(&format!("/{SUPPORTED_LEAN}"))
        );
    }

    #[test]
    fn only_a_different_version_is_unsupported() {
        for (toolchain, unsupported) in [
            ("leanprover/lean4:v4.35.0", false),
            ("leanprover/lean4:4.35.0", false),
            ("v4.35.0", false),
            ("my-local-build", false),
            ("leanprover/lean4:stable", false),
            ("", false),
            ("leanprover/lean4:v4.34.0", true),
            ("leanprover/lean4:v4.35.0-rc1", true),
            ("leanprover/lean4:nightly-2026-12-01", true),
        ] {
            let project = Project {
                file: PathBuf::from("lean-toolchain"),
                toolchain: toolchain.to_owned(),
            };
            assert_eq!(project.is_unsupported(), unsupported, "{toolchain}");
        }
    }

    #[test]
    fn root_uri_is_decoded_and_searched_upward() {
        assert_eq!(
            file_uri_path("file://localhost/a%20b/%E5%80%A4"),
            Some(PathBuf::from("/a b/\u{5024}"))
        );
        for invalid in [
            "/a",
            "untitled:a",
            "file://host/a",
            "file:///a%2",
            "file:///%zz",
        ] {
            assert_eq!(file_uri_path(invalid), None, "{invalid}");
        }

        let root = std::env::temp_dir().join(format!("leansail toolchain {}", std::process::id()));
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.join("lean-toolchain"), "leanprover/lean4:v4.34.0\n").unwrap();
        let uri = format!("file://{}", nested.display()).replace(' ', "%20");
        let warning = project_warning(&json!({"params":{"rootUri":uri}})).unwrap();
        assert!(warning.contains("leanprover/lean4:v4.34.0"), "{warning}");
        std::fs::write(nested.join("lean-toolchain"), "leanprover/lean4:v4.35.0\n").unwrap();
        assert_eq!(project_warning(&json!({"params":{"rootUri":uri}})), None);
        assert_eq!(project_warning(&json!({"params":{"rootUri":null}})), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
