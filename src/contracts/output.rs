//! Output channel selection shared by configuration and tool rendering.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputChannel {
    Content,
    Structured,
    Both,
}

impl OutputChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            OutputChannel::Content => "content",
            OutputChannel::Structured => "structured",
            OutputChannel::Both => "both",
        }
    }
}

/// parseChannel: trim + lowercase against the closed set; anything else
/// (including the empty string) falls back to content. The Chinese warning
/// mirrors the oracle verbatim for stderr parity.
pub fn parse_channel(raw: Option<&str>) -> OutputChannel {
    parse_channel_with(raw, "PRTS_OUTPUT_CHANNEL", &mut |message| {
        eprintln!("{message}");
    })
}

pub fn parse_channel_with(
    raw: Option<&str>,
    source: &str,
    warn: &mut dyn FnMut(&str),
) -> OutputChannel {
    let Some(raw) = raw else {
        return OutputChannel::Content;
    };
    if raw.is_empty() {
        return OutputChannel::Content;
    }
    let value = raw.trim().to_lowercase();
    match value.as_str() {
        "content" => OutputChannel::Content,
        "structured" => OutputChannel::Structured,
        "both" => OutputChannel::Both,
        _ => {
            warn(&format!(
                "{source}={} 不合法（可选 content/structured/both），回退到 content。",
                serde_json::to_string(raw).unwrap_or_default()
            ));
            OutputChannel::Content
        }
    }
}
