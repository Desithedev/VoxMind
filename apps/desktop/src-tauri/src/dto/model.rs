//! Local STT model catalog and installation status IPC DTOs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use specta::Type;
use stt_engine::{ModelInstallReport, ModelLicense, ModelManifestEntry};

/// License classification for a local STT model entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ModelLicenseDto {
    /// Commercial-safe MIT license.
    Mit,
    /// Creative Commons Attribution-NonCommercial-NoDerivatives 4.0.
    CcByNcNd40,
    /// Moonshine Community License (non-commercial / under $1M revenue).
    MoonshineCommunityLicense,
}

impl From<ModelLicense> for ModelLicenseDto {
    fn from(license: ModelLicense) -> Self {
        match license {
            ModelLicense::Mit => Self::Mit,
            ModelLicense::CcByNcNd40 => Self::CcByNcNd40,
            ModelLicense::MoonshineCommunityLicense => Self::MoonshineCommunityLicense,
        }
    }
}

/// Local STT model manifest item with current on-disk installation status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ModelStatusDto {
    /// Stable model identifier (`<models_dir>/<id>/`).
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// License classification.
    pub license: ModelLicenseDto,
    /// Whether this model belongs to the opt-in non-commercial tab.
    pub is_non_commercial: bool,
    /// Role and language coverage summary.
    pub description: String,
    /// Approximate download size on disk in bytes.
    pub approx_size_bytes: u64,
    /// Upstream Hugging Face / GitHub repository slug.
    pub source_repo: String,
    /// Whether all required files exist locally and pass validation.
    pub installed: bool,
    /// List of missing or invalid file paths if not yet installed.
    pub missing_files: Vec<String>,
    /// Total on-disk size in bytes of present required files.
    pub installed_bytes: u64,
    /// Whether SHA-256 checksums have been verified for all required files.
    pub verified_sha256: bool,
    /// Lowercase hexadecimal SHA-256 digests keyed by relative file path.
    pub file_hashes: BTreeMap<String, String>,
}

impl ModelStatusDto {
    /// Builds a [`ModelStatusDto`] from a manifest entry and [`ModelInstallReport`].
    #[must_use]
    pub fn from_manifest_and_report(entry: ModelManifestEntry, report: ModelInstallReport) -> Self {
        Self {
            id: entry.id,
            display_name: entry.display_name,
            license: entry.license.into(),
            is_non_commercial: entry.is_opt_in_non_commercial,
            description: entry.description,
            approx_size_bytes: entry.approx_size_bytes,
            source_repo: entry.source_repo,
            installed: report.installed,
            missing_files: report.missing_files,
            installed_bytes: report.installed_bytes,
            verified_sha256: report.verified_sha256,
            file_hashes: report.file_hashes,
        }
    }
}
