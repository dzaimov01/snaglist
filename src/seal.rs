//! Makes changes to the checks visible. A seal records a hash of every check
//! file; a later run compares the files on disk with it.
//!
//! A seal cannot hide the checks or stop anyone from editing them. It makes
//! an edit impossible to miss, as long as the fingerprint is kept somewhere
//! the editor cannot reach.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// The file a seal is stored in, next to the project by default.
pub const LOCK_NAME: &str = "snaglist.lock";

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// As seen from the lock file's folder, with `..` if it lies outside.
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Seal {
    /// Sorted by path.
    pub entries: Vec<Entry>,
}

/// Every `.snag` file named by `paths`: a file is taken as it is, a folder
/// is searched all the way down. Sorted, without repeats.
pub fn collect(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for path in paths {
        let full = path
            .canonicalize()
            .map_err(|_| format!("{} does not exist", path.display()))?;
        if full.is_dir() {
            walk(&full, &mut found)?;
        } else {
            found.push(full);
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

fn walk(folder: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(folder)
        .map_err(|problem| format!("could not read {}: {problem}", folder.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|problem| format!("could not read {}: {problem}", folder.display()))?;
        let path = entry.path();
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        // `file_type` does not follow links, so a link back up cannot loop.
        let kind = entry
            .file_type()
            .map_err(|problem| format!("could not read {}: {problem}", path.display()))?;
        if kind.is_dir() && !hidden {
            walk(&path, found)?;
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "snag")
        {
            found.push(path);
        }
    }
    Ok(())
}

/// The path of a file as seen from `folder`, written with `/`. A file outside
/// the folder is reached with `..`, never by its full path, so that a seal
/// reads the same wherever the folders are kept.
pub fn relative_to(path: &Path, folder: &Path) -> String {
    let full = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let folder = folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf());
    let file_parts: Vec<_> = full.components().collect();
    let folder_parts: Vec<_> = folder.components().collect();
    let shared = file_parts
        .iter()
        .zip(&folder_parts)
        .take_while(|(a, b)| a == b)
        .count();

    let mut parts = vec!["..".to_string(); folder_parts.len() - shared];
    parts.extend(
        file_parts[shared..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

/// The path of a file from `folder` when it is inside it, or `None`.
pub fn inside(path: &Path, folder: &Path) -> Option<String> {
    let relative = relative_to(path, folder);
    (!relative.starts_with("..")).then_some(relative)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Seal {
    /// Hashes the files as they are on disk now.
    pub fn of(files: &[PathBuf], lock_folder: &Path) -> Result<Seal, String> {
        let mut entries = Vec::new();
        for file in files {
            let bytes = std::fs::read(file)
                .map_err(|problem| format!("could not read {}: {problem}", file.display()))?;
            entries.push(Entry {
                path: relative_to(file, lock_folder),
                sha256: hex(&Sha256::digest(&bytes)),
            });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        entries.dedup();
        Ok(Seal { entries })
    }

    /// One value that changes when any sealed file, or the list of them,
    /// changes.
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        for entry in &self.entries {
            hasher.update(format!("{}  {}\n", entry.sha256, entry.path).as_bytes());
        }
        hex(&hasher.finalize())
    }

    pub fn to_json(&self) -> String {
        let files: Vec<serde_json::Value> = self
            .entries
            .iter()
            .map(|entry| serde_json::json!({ "path": entry.path, "sha256": entry.sha256 }))
            .collect();
        let document = serde_json::json!({
            "snaglist": 1,
            "fingerprint": self.fingerprint(),
            "files": files,
        });
        let mut text =
            serde_json::to_string_pretty(&document).expect("a seal is always valid JSON");
        text.push('\n');
        text
    }

    pub fn from_json(text: &str) -> Result<Seal, String> {
        let not_a_seal = || "this is not a seal written by \"snaglist seal\"".to_string();
        let document: serde_json::Value = serde_json::from_str(text).map_err(|_| not_a_seal())?;
        let files = document
            .get("files")
            .and_then(|files| files.as_array())
            .ok_or_else(not_a_seal)?;
        let mut entries = Vec::new();
        for file in files {
            let path = file
                .get("path")
                .and_then(|path| path.as_str())
                .ok_or_else(not_a_seal)?;
            let sha256 = file
                .get("sha256")
                .and_then(|hash| hash.as_str())
                .ok_or_else(not_a_seal)?;
            entries.push(Entry {
                path: path.to_string(),
                sha256: sha256.to_string(),
            });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        // The stored fingerprint is not trusted; it is always worked out again.
        Ok(Seal { entries })
    }

    /// What differs between this seal and the files about to be run.
    /// Empty means nothing changed.
    ///
    /// Running only some of the sealed files is fine. A sealed file that no
    /// longer exists is not: deleting a check is one way to silence it.
    pub fn problems(&self, current: &Seal, lock_folder: &Path) -> Vec<String> {
        let mut problems = Vec::new();
        for entry in &current.entries {
            match self.entries.iter().find(|sealed| sealed.path == entry.path) {
                None => problems.push(format!("{} is not covered by the seal", entry.path)),
                Some(sealed) if sealed.sha256 != entry.sha256 => {
                    problems.push(format!("{} changed after it was sealed", entry.path));
                }
                Some(_) => {}
            }
        }
        for sealed in &self.entries {
            let still_listed = current
                .entries
                .iter()
                .any(|entry| entry.path == sealed.path);
            if !still_listed && !lock_folder.join(&sealed.path).exists() {
                problems.push(format!("{} was sealed but is now missing", sealed.path));
            }
        }
        problems
    }
}
