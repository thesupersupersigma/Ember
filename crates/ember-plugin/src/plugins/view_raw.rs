//! view-raw — proof plugin for the message-accessory pipeline.
//!
//! Provides an accessory under every message. When a raw-JSON source is wired
//! (`MessageInfo::raw_json`), it reveals the message's raw `content` and its
//! pretty-printed JSON; until then (v1) it renders a minimal id line that proves
//! per-message native accessory placement.
//!
//! Privacy: content only ever flows into the returned accessory text (which the
//! GPUI layer renders). It is never logged.

use crate::{Accessory, MessageInfo, Plugin, PluginCtx};

pub(crate) struct ViewRaw;

impl Plugin for ViewRaw {
    fn name(&self) -> &str {
        "view-raw"
    }
    fn version(&self) -> &str {
        "1.0.0"
    }
    fn author(&self) -> &str {
        "ember"
    }
    fn register(&self, ctx: &mut PluginCtx) {
        ctx.on_message_accessory(provide);
    }
}

fn provide(info: &MessageInfo) -> Vec<Accessory> {
    match &info.raw_json {
        Some(json) => raw_accessories(json),
        // No message-JSON source in v1: render a minimal placement proof. The
        // id is a snowflake, not message content.
        None => vec![Accessory {
            priority: 0,
            text: format!("view-raw · message {}", info.message_id),
            color: None,
        }],
    }
}

/// Accessory lines for a message's raw JSON: its `content` text, then the
/// pretty-printed JSON. Pure; unit-tested.
fn raw_accessories(json: &str) -> Vec<Accessory> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(content) = value.get("content").and_then(|c| c.as_str()) {
        let shown = if content.is_empty() {
            "(empty)".to_owned()
        } else {
            content.to_owned()
        };
        out.push(Accessory {
            priority: 0,
            text: format!("Raw content: {shown}"),
            color: None,
        });
    }
    if let Ok(pretty) = serde_json::to_string_pretty(&value) {
        out.push(Accessory {
            priority: 1,
            text: pretty,
            color: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"id":"123","content":"hello world","author":{"id":"42"}}"#;

    #[test]
    fn extracts_content_and_pretty_json() {
        let acc = raw_accessories(SAMPLE);
        assert_eq!(acc.len(), 2);
        assert_eq!(acc[0].priority, 0);
        assert_eq!(acc[0].text, "Raw content: hello world");
        // pretty JSON spans multiple lines and preserves key order (serde_json
        // `preserve_order`): id before content before author.
        let pretty = &acc[1].text;
        assert!(pretty.contains('\n'));
        let id_at = pretty.find("\"id\"").unwrap();
        let content_at = pretty.find("\"content\"").unwrap();
        assert!(id_at < content_at);
    }

    #[test]
    fn empty_content_is_labelled() {
        let acc = raw_accessories(r#"{"content":""}"#);
        assert_eq!(acc[0].text, "Raw content: (empty)");
    }

    #[test]
    fn missing_content_still_shows_json() {
        let acc = raw_accessories(r#"{"id":"7"}"#);
        // no content line, but the pretty JSON line is present
        assert_eq!(acc.len(), 1);
        assert!(acc[0].text.contains("\"id\""));
    }

    #[test]
    fn invalid_json_yields_nothing() {
        assert!(raw_accessories("not json").is_empty());
    }

    #[test]
    fn provide_without_json_shows_id_proof() {
        let info = MessageInfo {
            message_id: 987654321,
            raw_json: None,
        };
        let acc = provide(&info);
        assert_eq!(acc.len(), 1);
        assert_eq!(acc[0].text, "view-raw · message 987654321");
    }

    #[test]
    fn provide_with_json_reveals_content() {
        let info = MessageInfo {
            message_id: 1,
            raw_json: Some(SAMPLE.to_owned()),
        };
        let acc = provide(&info);
        assert_eq!(acc[0].text, "Raw content: hello world");
    }
}
