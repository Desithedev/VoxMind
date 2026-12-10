//! Normalization and validation of structured post-call [`SummaryDocument`] JSON payloads.

use core_types::{ActionItem, KeyPointItem, SpeakerChannel, SummaryDocument};
use serde::Deserialize;

use crate::error::AgentError;

#[derive(Deserialize)]
struct RawSummaryDocument {
    #[serde(default)]
    narrative_overview: String,
    #[serde(default)]
    key_points: Option<Vec<RawKeyPointItem>>,
    #[serde(default)]
    action_items: Option<Vec<RawActionItem>>,
}

#[derive(Deserialize)]
struct RawKeyPointItem {
    #[serde(default)]
    timestamp_ms: serde_json::Value,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct RawActionItem {
    #[serde(default)]
    owner: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    due_date: Option<String>,
    #[serde(default)]
    priority: String,
}

pub(super) fn normalize_summary_value(
    value: serde_json::Value,
) -> Result<SummaryDocument, AgentError> {
    let raw: RawSummaryDocument = serde_json::from_value(value)
        .map_err(|err| AgentError::InvalidJson(format!("summary JSON shape mismatch: {err}")))?;

    let narrative_overview = raw.narrative_overview.trim().to_owned();
    if narrative_overview.is_empty() {
        return Err(AgentError::Summarization(
            "generated summary is missing narrative_overview".to_owned(),
        ));
    }

    let mut key_points = Vec::new();
    for item in raw.key_points.unwrap_or_default() {
        let text = item.text.trim().to_owned();
        if text.is_empty() {
            continue;
        }
        let timestamp_ms = parse_timestamp_ms(&item.timestamp_ms)?;
        key_points.push(KeyPointItem { timestamp_ms, text });
    }
    key_points.sort_by_key(|kp| kp.timestamp_ms);

    let mut action_items = Vec::new();
    for item in raw.action_items.unwrap_or_default() {
        let description = item.description.trim().to_owned();
        if description.is_empty() {
            continue;
        }
        let owner = normalize_owner(&item.owner)?;
        let due_date = item.due_date.and_then(|d| {
            let trimmed = d.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("null")
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("n/a")
            {
                None
            } else {
                Some(trimmed.to_owned())
            }
        });
        let priority = normalize_priority(&item.priority);
        action_items.push(ActionItem {
            owner,
            description,
            due_date,
            priority,
        });
    }

    Ok(SummaryDocument {
        narrative_overview,
        key_points,
        action_items,
    })
}

fn parse_timestamp_ms(val: &serde_json::Value) -> Result<u64, AgentError> {
    match val {
        serde_json::Value::Null => Ok(0),
        serde_json::Value::Number(num) => {
            if let Some(u) = num.as_u64() {
                Ok(u)
            } else if let Some(i) = num.as_i64() {
                Ok(u64::try_from(i.max(0)).unwrap_or(0))
            } else if let Some(f) = num.as_f64() {
                if f.is_finite() && (0.0..=9_007_199_254_740_991.0).contains(&f) {
                    Ok(f.round() as u64)
                } else {
                    Err(AgentError::InvalidJson(
                        "key_point timestamp_ms is out of range".to_owned(),
                    ))
                }
            } else {
                Err(AgentError::InvalidJson(
                    "invalid key_point timestamp_ms".to_owned(),
                ))
            }
        }
        serde_json::Value::String(s) => s.trim().parse::<u64>().map_err(|_| {
            AgentError::InvalidJson("invalid string key_point timestamp_ms".to_owned())
        }),
        _ => Err(AgentError::InvalidJson(
            "key_point timestamp_ms must be an integer".to_owned(),
        )),
    }
}

fn normalize_owner(raw: &str) -> Result<SpeakerChannel, AgentError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "you" | "me" | "user" | "local" | "speaker_you" => Ok(SpeakerChannel::You),
        "them" | "client" | "customer" | "remote" | "partner" | "speaker_them" => {
            Ok(SpeakerChannel::Them)
        }
        other if other == "bạn" || other == "ban" => Ok(SpeakerChannel::You),
        other if other == "họ" || other == "ho" => Ok(SpeakerChannel::Them),
        _ => Err(AgentError::InvalidJson(format!(
            "unrecognized action_item owner `{}`",
            raw.trim()
        ))),
    }
}

fn normalize_priority(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" | "urgent" | "p0" | "p1" | "cao" => "high".to_owned(),
        "low" | "p3" | "thấp" | "thap" => "low".to_owned(),
        _ => "medium".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use core_types::SpeakerChannel;

    use crate::summarizer::parse_summary_json;

    #[test]
    fn parse_summary_json_strips_fences_and_normalizes_variants() {
        let raw = r#"```json
{
  "narrative_overview": "  Summary body. ",
  "key_points": [
    {"timestamp_ms": 20000, "text": "Second"},
    {"timestamp_ms": 5000, "text": "First"}
  ],
  "action_items": [
    {"owner": "You", "description": "Send proposal", "due_date": "", "priority": "HIGH"},
    {"owner": "Client", "description": "Review pricing", "due_date": null, "priority": ""}
  ]
}
```"#;

        let doc = parse_summary_json(raw).expect("parses cleanly");
        assert_eq!(doc.narrative_overview, "Summary body.");
        assert_eq!(doc.key_points.len(), 2);
        assert_eq!(doc.key_points[0].timestamp_ms, 5000);
        assert_eq!(doc.key_points[1].timestamp_ms, 20000);
        assert_eq!(doc.action_items[0].owner, SpeakerChannel::You);
        assert_eq!(doc.action_items[0].due_date, None);
        assert_eq!(doc.action_items[0].priority, "high");
        assert_eq!(doc.action_items[1].owner, SpeakerChannel::Them);
        assert_eq!(doc.action_items[1].priority, "medium");
    }
}
