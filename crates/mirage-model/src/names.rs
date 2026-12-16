//! Model names as the CLI, the app and Inspect logs write them, and where requests go by default.

pub const API_URL: &str = "https://api.anthropic.com";

/// The Inspect model name: `opus-5-5`, `claude-opus-5-5` and `anthropic/claude-opus-5-5` all give
/// `anthropic/claude-opus-5-5`. A name with a provider (`openai/gpt-x`) is kept as it is.
pub fn inspect_name(name: &str) -> String {
    let name = name.trim();
    if name.contains('/') {
        return name.to_owned();
    }
    if name.starts_with("claude-") { format!("anthropic/{name}") } else { format!("anthropic/claude-{name}") }
}

/// The API model id for any of the forms `inspect_name` takes (`haiku-5-5` gives `claude-haiku-5-5`),
/// or None for another provider's model.
pub fn api_id(name: &str) -> Option<String> {
    inspect_name(name).strip_prefix("anthropic/").map(str::to_owned)
}

/// The name a person writes for `name`, as the CLI and the app show it: `anthropic/claude-opus-5-5`
/// gives `opus-5-5`. Any other form is kept as it is, `anthropic/x` included (`x` alone would read
/// back as `anthropic/claude-x`), so [`inspect_name`] of the short name is the model again.
pub fn short(name: &str) -> &str {
    name.strip_prefix("anthropic/claude-").unwrap_or(name)
}

/// Whether Inspect opts a model into thinking-block binding (`thinking-binding-controls-2026-08-01`, adaptive
/// thinking with `drop_block`), following its capability table: Claude 5.5 Opus, Sonnet and Haiku, Fable and
/// Mythos from 5.1, any later release, and any `claude-` name it can't place.
pub fn binds_thinking(api_id: &str) -> bool {
    let name = api_id.to_lowercase().replace('.', "-");
    let Some(at) = name.find("claude-") else { return false };
    let rest = &name[at + "claude-".len()..];
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
        // claude-3-5-sonnet and the like.
        return rest.starts_with(|c: char| c.is_ascii_digit()) && !rest.starts_with('3') && !rest.starts_with('4');
    }
    let mut parts = rest.split('-');
    let line = parts.next().unwrap_or("");
    let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else { return true };
    // A minor is one or two digits; a longer number is a date.
    let minor = parts.next().filter(|p| p.len() <= 2).and_then(|p| p.parse::<u32>().ok());
    match major {
        0..=3 => false,
        4 => !matches!(minor, None | Some(0 | 1 | 5 | 6 | 7 | 8)),
        5 => match line {
            "opus" | "sonnet" | "haiku" => minor.unwrap_or(0) >= 5,
            "fable" | "mythos" => minor.unwrap_or(0) >= 1,
            _ => true,
        },
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_read_back_as_the_model() {
        for (name, shown) in
            [("anthropic/claude-opus-5-5", "opus-5-5"), ("opus-5-5", "opus-5-5"), ("claude-opus-5-5", "claude-opus-5-5"), ("anthropic/x", "anthropic/x"), ("openai/gpt-x", "openai/gpt-x")]
        {
            assert_eq!(short(name), shown);
            assert_eq!(inspect_name(short(name)), inspect_name(name), "{name}");
        }
    }

    #[test]
    fn model_names() {
        assert_eq!(inspect_name("opus-5-5"), "anthropic/claude-opus-5-5");
        assert_eq!(inspect_name("claude-haiku-5-5"), "anthropic/claude-haiku-5-5");
        assert_eq!(inspect_name("openai/gpt-x"), "openai/gpt-x");
        assert_eq!(inspect_name(" sonnet-5-5 "), "anthropic/claude-sonnet-5-5");
    }

    #[test]
    fn api_ids() {
        assert_eq!(api_id("haiku-5-5").as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(api_id("claude-haiku-5-5").as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(api_id("anthropic/claude-sonnet-5-5").as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(api_id("openai/gpt-x"), None);
        assert_eq!(api_id(&inspect_name("opus-5-5")).as_deref(), Some("claude-opus-5-5"));
    }

    // The expectations are what inspect_ai 0.3.297's named_claude_capabilities(...).binding says.
    #[test]
    fn thinking_binding_matches_inspects_table() {
        for (name, binds) in [
            ("claude-haiku-5-5", true),
            ("claude-sonnet-5-5", true),
            ("claude-opus-5-5", true),
            ("claude-sonnet-5-5-20261101", true),
            ("claude-haiku-5-6", true),
            ("claude-opus-5", false),
            ("claude-opus-5-1", false),
            ("claude-sonnet-5", false),
            ("claude-haiku-5", false),
            ("claude-fable-5", false),
            ("claude-fable-5-1", true),
            ("claude-mythos-5-2", true),
            ("claude-foo-5", true),
            ("claude-opus-4-8", false),
            ("claude-sonnet-4-5", false),
            ("claude-opus-4-20250514", false),
            ("claude-opus-4-9", true),
            ("claude-opus-6", true),
            ("claude-weird", true),
            ("claude-3-5-sonnet", false),
            ("gpt-x", false),
        ] {
            assert_eq!(binds_thinking(name), binds, "{name}");
        }
    }
}
