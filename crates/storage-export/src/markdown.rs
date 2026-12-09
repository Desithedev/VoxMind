//! Obsidian/Notion-compatible Markdown export with Windows filename and traversal sanitization.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use chrono::DateTime;
use core_types::{McpInvocationOrigin, McpInvocationStatus, SpeakerChannel};

use crate::db::MeetingDetail;
use crate::error::StorageError;

const WINDOWS_RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

const MAX_SLUG_CHARS: usize = 80;

/// Sanitizes an arbitrary meeting title or user input into a safe single-segment Windows filename.
///
/// Strips path traversal (`..`), path separators (`/` and `\`), control characters, Windows
/// forbidden filename characters (`<`, `>`, `:`, `"`, `|`, `?`, `*`), trailing dots/spaces,
/// and neutralizes reserved Windows DOS device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`,
/// `LPT1..9`).
#[must_use]
pub fn sanitize_windows_filename(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_sep = false;

    for ch in raw.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '.' | '\u{00B7}'
            )
        {
            if !prev_sep && !cleaned.is_empty() {
                cleaned.push('-');
                prev_sep = true;
            }
            continue;
        }
        if ch.is_whitespace() || ch == '-' || ch == '_' {
            if !prev_sep && !cleaned.is_empty() {
                cleaned.push('-');
                prev_sep = true;
            }
            continue;
        }
        cleaned.push(ch);
        prev_sep = false;
    }

    let trimmed = cleaned.trim_matches(|c: char| c == '-' || c == '_' || c == '.' || c == ' ');
    let mut limited = String::new();
    for ch in trimmed.chars().take(MAX_SLUG_CHARS) {
        limited.push(ch);
    }
    let limited = limited
        .trim_matches(|c: char| c == '-' || c == '_' || c == '.' || c == ' ')
        .to_owned();

    if limited.is_empty() {
        return "meeting".to_owned();
    }

    if is_reserved_windows_device_name(&limited) {
        return format!("meeting-{limited}");
    }

    limited
}

/// Renders a complete [`MeetingDetail`] as Obsidian/Notion-ready Markdown containing YAML
/// frontmatter, the three-part summary, MCP intelligence records, metrics, and full transcript.
#[must_use]
pub fn render_meeting_markdown(detail: &MeetingDetail) -> String {
    let m = &detail.meeting;
    let date_iso = format_iso_utc(m.started_at);
    let duration_str = format_mm_ss(m.duration_ms);
    let stt_engine = detail
        .transcript
        .first()
        .map(|s| s.engine.as_str())
        .unwrap_or(match m.stt_mode {
            core_types::SttMode::Local => "local",
            core_types::SttMode::CloudWs => "cloud_ws",
        });

    let (you_pct, them_pct) = match &m.metrics {
        Some(metrics) if metrics.you_talk_ms + metrics.them_talk_ms > 0 => {
            let you = (f64::from(metrics.you_ratio) * 100.0).clamp(0.0, 100.0);
            let them = (100.0 - you).clamp(0.0, 100.0);
            (you, them)
        }
        _ => (0.0, 0.0),
    };

    let mut out = String::with_capacity(2048);

    // YAML Frontmatter
    out.push_str("---\n");
    let _ = writeln!(out, "id: \"{}\"", escape_yaml_string(&m.id));
    let _ = writeln!(out, "title: \"{}\"", escape_yaml_string(&m.title));
    let _ = writeln!(out, "date: \"{date_iso}\"");
    let _ = writeln!(out, "duration: \"{duration_str}\"");
    let _ = writeln!(out, "stt_engine: \"{}\"", escape_yaml_string(stt_engine));
    let _ = writeln!(out, "talk_ratio_you: {you_pct:.1}%");
    let _ = writeln!(out, "talk_ratio_them: {them_pct:.1}%");
    out.push_str("tags: [\"call-agent\", \"meeting\"]\n");
    out.push_str("---\n\n");

    let _ = writeln!(out, "# {}\n", sanitize_single_line(&m.title));

    if !m.pre_call_brief.trim().is_empty() {
        out.push_str("## Mục tiêu trước cuộc họp\n\n");
        let _ = writeln!(out, "{}\n", m.pre_call_brief.trim());
    }

    // Part 1: Narrative Overview
    out.push_str("## 1. Tổng quan tường thuật\n\n");
    match &detail.summary {
        Some(summary) if !summary.narrative_overview.trim().is_empty() => {
            let _ = writeln!(out, "{}\n", summary.narrative_overview.trim());
        }
        _ => {
            out.push_str("_Chưa có tóm tắt sau cuộc gọi._\n\n");
        }
    }

    // Part 2: Key Points
    out.push_str("## 2. Các điểm chính\n\n");
    match &detail.summary {
        Some(summary) if !summary.key_points.is_empty() => {
            for point in &summary.key_points {
                let ts = format_mm_ss(point.timestamp_ms);
                let _ = writeln!(out, "- **[{ts}]** {}", sanitize_single_line(&point.text));
            }
            out.push('\n');
        }
        _ => {
            out.push_str("_Chưa có điểm chính được ghi nhận._\n\n");
        }
    }

    // Part 3: Action Items
    out.push_str("## 3. Các mục hành động\n\n");
    match &detail.summary {
        Some(summary) if !summary.action_items.is_empty() => {
            for item in &summary.action_items {
                let owner_label = speaker_label(item.owner);
                let due = item.due_date.as_deref().unwrap_or("Chưa xác định");
                let _ = writeln!(
                    out,
                    "- [ ] [{owner_label}] {} (Hạn: {due}, Ưu tiên: {})",
                    sanitize_single_line(&item.description),
                    sanitize_single_line(&item.priority)
                );
            }
            out.push('\n');
        }
        _ => {
            out.push_str("_Chưa có mục hành động._\n\n");
        }
    }

    // Live Coaching & MCP Intelligence
    out.push_str("## Thông tin tình báo & Tra cứu MCP trong cuộc họp\n\n");
    if detail.mcp_invocations.is_empty() && detail.live_insights.is_empty() {
        out.push_str("_Không có tra cứu MCP hoặc thẻ gợi ý nào trong phiên này._\n\n");
    } else {
        if !detail.mcp_invocations.is_empty() {
            out.push_str("### Tra cứu MCP\n\n");
            for inv in &detail.mcp_invocations {
                let origin = match inv.origin {
                    McpInvocationOrigin::AutoLive => "auto_live",
                    McpInvocationOrigin::AskAi => "ask_ai",
                    McpInvocationOrigin::PreCall => "pre_call",
                };
                let status = match inv.status {
                    McpInvocationStatus::Proposed => "proposed",
                    McpInvocationStatus::AutoRunning => "auto_running",
                    McpInvocationStatus::ApprovedRunning => "approved_running",
                    McpInvocationStatus::Completed => "completed",
                    McpInvocationStatus::Rejected => "rejected",
                    McpInvocationStatus::Failed => "failed",
                };
                let summary_text = inv
                    .result_summary
                    .as_deref()
                    .map(sanitize_single_line)
                    .unwrap_or_else(|| "Không có tóm tắt".to_owned());
                let _ = writeln!(
                    out,
                    "- `{}/{}` ({origin}, {status}): {summary_text}",
                    sanitize_single_line(&inv.server_id),
                    sanitize_single_line(&inv.tool_name),
                );
            }
            out.push('\n');
        }
        if !detail.live_insights.is_empty() {
            out.push_str("### Thẻ Live Coaching & Hỏi AI\n\n");
            for card in &detail.live_insights {
                let ts = format_mm_ss(card.created_at_ms);
                let _ = writeln!(
                    out,
                    "- **[{ts}] {}**: {}",
                    sanitize_single_line(&card.title),
                    sanitize_single_line(&card.content)
                );
            }
            out.push('\n');
        }
    }

    if let Some(metrics) = &m.metrics {
        out.push_str("## Số liệu giao tiếp\n\n");
        let _ = writeln!(
            out,
            "- Thời lượng nói Bạn: {} ({you_pct:.1}%), tốc độ {} WPM",
            format_mm_ss(metrics.you_talk_ms),
            metrics.you_wpm
        );
        let _ = writeln!(
            out,
            "- Thời lượng nói Họ: {} ({them_pct:.1}%), tốc độ {} WPM",
            format_mm_ss(metrics.them_talk_ms),
            metrics.them_wpm
        );
        let _ = writeln!(
            out,
            "- Số lần nói chồng / ngắt lời: {}\n",
            metrics.overlap_count
        );
    }

    // Full Transcript
    out.push_str("## Bản ghi đầy đủ\n\n");
    if detail.transcript.is_empty() {
        out.push_str("_Chưa có nội dung phiên âm._\n");
    } else {
        for seg in &detail.transcript {
            let ts = format_mm_ss(seg.start_ms);
            let speaker = speaker_label(seg.channel);
            let _ = writeln!(
                out,
                "[{ts}] **{speaker}**: {}",
                sanitize_single_line(&seg.text)
            );
        }
    }

    out.replace('\u{00B7}', "-")
}

/// Exports `detail` as `YYYY-MM-DD_HH-mm_<sanitized_slug>.md` strictly inside `output_dir`.
///
/// # Errors
///
/// Returns:
/// - [`StorageError::InvalidPath`] if `output_dir` is empty or the resolved target file
///   would escape `output_dir`
/// - [`StorageError::Io`] if directory creation, canonicalization, or writing fails
pub fn export_meeting_markdown(
    detail: &MeetingDetail,
    output_dir: &Path,
) -> Result<PathBuf, StorageError> {
    let timestamp_prefix = format_filename_timestamp(detail.meeting.started_at);
    let slug = sanitize_windows_filename(&detail.meeting.title);
    let filename = format!("{timestamp_prefix}_{slug}.md");
    export_meeting_markdown_to_file(detail, output_dir, &filename)
}

/// Exports `detail` to an explicit single-component `filename` strictly inside `output_dir`.
///
/// Rejects path traversal (`..`), path separators (`/` or `\`), Windows drive prefixes,
/// forbidden characters, and reserved Windows device names (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1..9`, `LPT1..9`).
///
/// # Errors
///
/// Returns:
/// - [`StorageError::InvalidPath`] if `output_dir` or `filename` fails safety validation or
///   points outside `output_dir`
/// - [`StorageError::Io`] if filesystem operations fail
pub fn export_meeting_markdown_to_file(
    detail: &MeetingDetail,
    output_dir: &Path,
    filename: &str,
) -> Result<PathBuf, StorageError> {
    if output_dir.as_os_str().is_empty() {
        return Err(StorageError::InvalidPath(
            "export directory must not be empty".to_owned(),
        ));
    }
    validate_safe_single_filename(filename)?;

    std::fs::create_dir_all(output_dir)?;
    let canonical_dir = std::fs::canonicalize(output_dir)?;

    let target = canonical_dir.join(filename);
    if target.parent() != Some(canonical_dir.as_path()) || !target.starts_with(&canonical_dir) {
        return Err(StorageError::InvalidPath(format!(
            "resolved export path `{}` escapes export directory",
            target.display()
        )));
    }

    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(StorageError::InvalidPath(format!(
                "refusing to write through symlink `{}`",
                target.display()
            )));
        }
    }

    let markdown = render_meeting_markdown(detail);
    std::fs::write(&target, markdown.as_bytes())?;
    Ok(target)
}

fn validate_safe_single_filename(filename: &str) -> Result<(), StorageError> {
    let trimmed = filename.trim();
    if trimmed.is_empty() || trimmed != filename {
        return Err(StorageError::InvalidPath(
            "export filename must be non-empty without surrounding whitespace".to_owned(),
        ));
    }
    if filename.contains('\0')
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || filename.ends_with('.')
        || filename.ends_with(' ')
    {
        return Err(StorageError::InvalidPath(format!(
            "unsafe export filename `{filename}`"
        )));
    }
    for ch in filename.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\u{00B7}'
            )
        {
            return Err(StorageError::InvalidPath(format!(
                "forbidden character in export filename `{filename}`"
            )));
        }
    }

    let mut components = Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => {
            return Err(StorageError::InvalidPath(format!(
                "export filename must be a single normal path component: `{filename}`"
            )));
        }
    }

    if is_reserved_windows_device_name(filename) {
        return Err(StorageError::InvalidPath(format!(
            "reserved Windows device name `{filename}`"
        )));
    }
    Ok(())
}

fn is_reserved_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    WINDOWS_RESERVED_DEVICE_NAMES.contains(&upper.as_str())
}

fn speaker_label(channel: SpeakerChannel) -> &'static str {
    match channel {
        SpeakerChannel::You => "Bạn",
        SpeakerChannel::Them => "Họ",
    }
}

fn format_mm_ss(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

fn format_iso_utc(epoch_ms: i64) -> String {
    DateTime::from_timestamp_millis(epoch_ms)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
}

fn format_filename_timestamp(epoch_ms: i64) -> String {
    DateTime::from_timestamp_millis(epoch_ms)
        .map(|dt| dt.format("%Y-%m-%d_%H-%M").to_string())
        .unwrap_or_else(|| "1970-01-01_00-00".to_owned())
}

fn escape_yaml_string(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], " ")
        .replace('\u{00B7}', "-")
}

fn sanitize_single_line(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
        .replace('\u{00B7}', "-")
        .trim()
        .to_owned()
}
