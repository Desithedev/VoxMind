//! Path containment, Windows reserved-name checks, and SHA-256 verification for model artifacts.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::SttError;

use super::ModelManifestEntry;

/// Validates that every required file for `entry` exists under `<models_dir>/<entry.id>/`,
/// is non-empty, stays strictly inside `models_dir` without path traversal, and optionally checks
/// SHA-256 digests when `verify_checksum` is `true` and a digest is pinned.
///
/// # Errors
///
/// Returns:
/// - [`SttError::InvalidModelPath`] if `entry.id`, any `relative_path`, or a symlink resolves outside `models_dir`
/// - [`SttError::ModelFileMissing`] if any required file does not exist or cannot be opened
/// - [`SttError::ModelFileEmpty`] if any required file has length 0 bytes
/// - [`SttError::ModelChecksumMismatch`] if `verify_checksum` is `true`, a file specifies an
///   expected SHA-256 digest, and the on-disk file digest differs
pub fn validate_model_dir(
    entry: &ModelManifestEntry,
    models_dir: &Path,
    verify_checksum: bool,
) -> Result<PathBuf, SttError> {
    validate_manifest_id(&entry.id)?;
    for file in &entry.files {
        validate_relative_model_path(&file.relative_path)?;
    }

    let model_dir = models_dir.join(&entry.id);
    let canon_models_dir = std::fs::canonicalize(models_dir).ok();
    if let (Some(base_canon), Ok(dir_canon)) =
        (&canon_models_dir, std::fs::canonicalize(&model_dir))
    {
        if !dir_canon.starts_with(base_canon) {
            return Err(SttError::InvalidModelPath {
                path: model_dir,
                reason: "model directory resolves outside models root".to_string(),
            });
        }
    }

    for file in &entry.files {
        let path = model_dir.join(&file.relative_path);
        if !path.is_file() {
            return Err(SttError::ModelFileMissing { path });
        }

        if let Some(base_canon) = &canon_models_dir {
            let file_canon = std::fs::canonicalize(&path)
                .map_err(|_| SttError::ModelFileMissing { path: path.clone() })?;
            if !file_canon.starts_with(base_canon) {
                return Err(SttError::InvalidModelPath {
                    path,
                    reason: "model file resolves outside models root".to_string(),
                });
            }
        }

        let metadata = std::fs::metadata(&path)
            .map_err(|_| SttError::ModelFileMissing { path: path.clone() })?;
        if metadata.len() == 0 {
            return Err(SttError::ModelFileEmpty { path });
        }

        if verify_checksum {
            if let Some(expected) = &file.sha256 {
                let actual = compute_file_sha256(&path)?;
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(SttError::ModelChecksumMismatch {
                        path,
                        expected: expected.clone(),
                        actual,
                    });
                }
            }
        }
    }

    Ok(model_dir)
}

pub(crate) fn validate_manifest_id(id: &str) -> Result<(), SttError> {
    if id.is_empty() {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(id),
            reason: "model id must not be empty".to_string(),
        });
    }
    if id.contains('\0') || id.contains(':') || id.contains('/') || id.contains('\\') {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(id),
            reason: "model id contains forbidden path or separator characters".to_string(),
        });
    }
    let path = Path::new(id);
    if path.is_absolute() {
        return Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model id must be a single relative directory name".to_string(),
        });
    }
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {
            if is_windows_reserved_name(id) {
                return Err(SttError::InvalidModelPath {
                    path: path.to_path_buf(),
                    reason: "model id uses a reserved Windows device name".to_string(),
                });
            }
            Ok(())
        }
        _ => Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model id must be a single normal path component".to_string(),
        }),
    }
}

pub(crate) fn validate_relative_model_path(relative_path: &str) -> Result<(), SttError> {
    if relative_path.is_empty() {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(relative_path),
            reason: "model file relative_path must not be empty".to_string(),
        });
    }
    if relative_path.contains('\0') || relative_path.contains(':') {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(relative_path),
            reason: "model file relative_path contains forbidden characters".to_string(),
        });
    }
    let path = Path::new(relative_path);
    if path.is_absolute() {
        return Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model file relative_path must be relative".to_string(),
        });
    }
    let mut count = 0usize;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if let Some(s) = part.to_str() {
                    if is_windows_reserved_name(s) {
                        return Err(SttError::InvalidModelPath {
                            path: path.to_path_buf(),
                            reason: "model file relative_path uses a reserved Windows device name"
                                .to_string(),
                        });
                    }
                }
            }
            _ => {
                return Err(SttError::InvalidModelPath {
                    path: path.to_path_buf(),
                    reason: "model file relative_path contains non-normal path component"
                        .to_string(),
                });
            }
        }
        count += 1;
    }
    if count == 0 {
        return Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model file relative_path has no components".to_string(),
        });
    }
    Ok(())
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .trim_end_matches([' ', '.'])
        .split('.')
        .next()
        .unwrap_or("");
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(crate) fn compute_file_sha256(path: &Path) -> Result<String, SttError> {
    let file = File::open(path).map_err(|_| SttError::ModelFileMissing {
        path: path.to_path_buf(),
    })?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    io::copy(&mut reader, &mut hasher).map_err(|err| {
        SttError::EngineInitFailed(format!("failed to hash {}: {err}", path.display()))
    })?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}
