//! Model names as the CLI, the app and Inspect logs write them: whose a model is ([`Provider`]), its API id
//! ([`resolve`]), and where Anthropic's requests go by default. A name whose first part is a host
//! (`ai-gateway.vercel.sh/zai/glm-5.3`) is a custom endpoint's model ([`endpoint`]).

pub const API_URL: &str = "https://api.anthropic.com";

/// Whose API a model is called through.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Provider {
    #[default]
    Anthropic,
    OpenAi,
    /// A custom endpoint in the keys file, at this host in lowercase.
    Endpoint(String),
}

impl Provider {
    /// The providers with an API of their own; an endpoint is any host.
    pub const ALL: [Provider; 2] = [Provider::Anthropic, Provider::OpenAi];

    /// The prefix Inspect names the provider's models with: `anthropic`, `openai`. An endpoint's models are
    /// named by their host.
    pub fn as_str(&self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::Endpoint(_) => "endpoint",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::OpenAi => "OpenAI",
            Provider::Endpoint(_) => "a custom endpoint",
        }
    }

    pub fn no_credentials(&self) -> &'static str {
        match self {
            Provider::Anthropic => "no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN",
            Provider::OpenAi => "no OpenAI credentials: set OPENAI_API_KEY",
            Provider::Endpoint(_) => "no custom endpoints: add one to the keys file",
        }
    }

    pub fn host(&self) -> Option<&str> {
        match self {
            Provider::Endpoint(host) => Some(host),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host")]
pub struct UnknownProvider(pub String);

/// Whether a name's first part is a host rather than a provider: it has a dot or a port, or is `localhost`, as
/// an image name's first part names a registry. `mirage_core::keys::endpoint::is_host` is the same rule for the
/// keys file's tables.
pub fn is_host(first: &str) -> bool {
    first.contains('.') || first.contains(':') || first.eq_ignore_ascii_case("localhost")
}

/// The host and API id of an endpoint's model (`ai-gateway.vercel.sh/zai/glm-5.3` gives
/// `("ai-gateway.vercel.sh", "zai/glm-5.3")`), the host in lowercase. `None` for any other name, and for a host
/// with no model after it.
pub fn endpoint(name: &str) -> Option<(String, &str)> {
    let (first, id) = name.trim().split_once('/')?;
    let id = id.trim();
    (is_host(first) && !id.is_empty()).then(|| (first.to_ascii_lowercase(), id))
}

/// Whether a name written without a provider is OpenAI's: `gpt-…`, `chatgpt-…`, `codex-…`, `o` and a digit
/// (`o3`, `o4-mini`), or a fine-tune of one (`ft:gpt-4.1-mini:org::id`), in any case (`GPT-5`). Every other
/// bare name is Claude's.
fn is_openai(bare: &str) -> bool {
    let name = bare.to_ascii_lowercase();
    let name = name.strip_prefix("ft:").unwrap_or(&name);
    let o_series = name.strip_prefix('o').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    o_series || ["gpt-", "chatgpt-", "codex-"].iter().any(|prefix| name.starts_with(prefix))
}

/// Whose model `name` is, and its API id. A name with a provider keeps both (`openai/gpt-6-luna`,
/// `anthropic/claude-haiku-5-5`); a bare name is OpenAI's when it reads as one of theirs (`gpt-6-luna`, `o3`),
/// and otherwise Claude's, with `claude-` put in front where it is left off (`haiku-5-5` gives
/// `claude-haiku-5-5`). Any other provider is one mirage has no client for, and so is a provider with no
/// model after it (`openai/`), which no API could be asked for. A provider and the `claude-` a name starts
/// with are read in any case (`OpenAI/gpt-5`, `Claude-Haiku-5-5`); the id is kept as written.
pub fn resolve(name: &str) -> Result<(Provider, String), UnknownProvider> {
    let name = name.trim();
    if let Some((host, id)) = endpoint(name) {
        return Ok((Provider::Endpoint(host), id.to_owned()));
    }
    let provider = name.split_once('/').map(|(provider, id)| (provider.to_ascii_lowercase(), id.trim()));
    match provider.as_ref().map(|(provider, id)| (provider.as_str(), *id)) {
        Some(("anthropic", id)) if !id.is_empty() => Ok((Provider::Anthropic, id.to_owned())),
        Some(("openai", id)) if !id.is_empty() => Ok((Provider::OpenAi, id.to_owned())),
        Some(_) => Err(UnknownProvider(name.to_owned())),
        None if is_openai(name) => Ok((Provider::OpenAi, name.to_owned())),
        None if name.get(..7).is_some_and(|start| start.eq_ignore_ascii_case("claude-")) => Ok((Provider::Anthropic, name.to_owned())),
        None => Ok((Provider::Anthropic, format!("claude-{name}"))),
    }
}

/// The Inspect model name: `opus-5-5`, `claude-opus-5-5` and `anthropic/claude-opus-5-5` all give
/// `anthropic/claude-opus-5-5`, and `gpt-6-luna` and `OpenAI/gpt-6-luna` give `openai/gpt-6-luna`. A name
/// [`resolve`] can't read is kept as it is.
pub fn inspect_name(name: &str) -> String {
    match resolve(name) {
        Ok((Provider::Endpoint(host), id)) => format!("{host}/{id}"),
        Ok((provider, id)) => format!("{}/{id}", provider.as_str()),
        Err(UnknownProvider(name)) => name,
    }
}

/// The name a person writes for `name`, as the CLI and the app show it: `anthropic/claude-opus-5-5` gives
/// `opus-5-5`, and `openai/gpt-6-luna` gives `gpt-6-luna`. A name is shortened only when [`inspect_name`] reads
/// the short one back as the same model, so `anthropic/x` (`x` alone is `anthropic/claude-x`) and
/// `openai/llama-3` (`llama-3` alone is Claude's) stay whole.
pub fn short(name: &str) -> &str {
    let shorter = name.strip_prefix("anthropic/claude-").or_else(|| name.strip_prefix("openai/"));
    shorter.filter(|s| inspect_name(s) == name).unwrap_or(name)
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

/// Whether Inspect treats an OpenAI model as one with reasoning options (its `has_reasoning_options`): the
/// o-series, GPT-5 and later except the `-chat` models, and anything named `codex`. These are the models it
/// asks for encrypted reasoning and a reasoning summary. A name Inspect can't place (a codename before a
/// release, `chat-latest`) it takes for the current frontier model, so that has them too (its
/// `is_latest_model`); a name that says it generates no text (`text-embedding-3`) doesn't.
pub fn has_reasoning_options(api_id: &str) -> bool {
    const NOT_GENERATIVE: [&str; 7] = ["embedding", "whisper", "dall-e", "tts", "moderation", "image-1", "sora"];
    let name = api_id.to_lowercase();
    let o_and_digit = |s: &str| s.strip_prefix('o').is_some_and(|rest| rest.starts_with(|d: char| d.is_ascii_digit()));
    // `o3`, or a name without `gpt` that holds one (`azure-o3-mini`).
    let o_series = o_and_digit(&name) || (!name.contains("gpt") && name.char_indices().any(|(at, _)| o_and_digit(&name[at..])));
    let gpt_5 = gpt_major(&name).is_some_and(|major| major >= 5);
    let placed = gpt_5 || o_series || ["gpt", "codex", "deep-research"].iter().any(|token| name.contains(token));
    let latest = !placed && !NOT_GENERATIVE.iter().any(|token| name.contains(token));
    o_series || ((gpt_5 || latest) && !name.contains("-chat")) || name.contains("codex")
}

/// The major version in a name's `gpt-N` (Inspect's `openai_gpt_version`): one digit, so Azure's `gpt-35-turbo`
/// isn't version 35.
fn gpt_major(name: &str) -> Option<u32> {
    name.match_indices("gpt-").find_map(|(at, token)| {
        let mut rest = name[at + token.len()..].chars();
        let major = rest.next()?.to_digit(10)?;
        (!rest.next().is_some_and(|c| c.is_ascii_digit())).then_some(major)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_read_back_as_the_model() {
        for (name, shown) in [
            ("anthropic/claude-opus-5-5", "opus-5-5"),
            ("opus-5-5", "opus-5-5"),
            ("claude-opus-5-5", "claude-opus-5-5"),
            ("anthropic/x", "anthropic/x"),
            ("openai/gpt-6-luna", "gpt-6-luna"),
            ("openai/o3", "o3"),
            ("gpt-6-luna", "gpt-6-luna"),
            // Short, these would read back as another provider's model.
            ("openai/llama-3", "openai/llama-3"),
            ("anthropic/claude-gpt-5", "anthropic/claude-gpt-5"),
            ("anthropic/claude-claude-x", "anthropic/claude-claude-x"),
            ("google/gemini-3", "google/gemini-3"),
        ] {
            assert_eq!(short(name), shown);
            assert_eq!(inspect_name(short(name)), inspect_name(name), "{name}");
        }
    }

    #[test]
    fn inspect_name_puts_the_provider_in_front_of_a_bare_name() {
        assert_eq!(inspect_name("opus-5-5"), "anthropic/claude-opus-5-5");
        assert_eq!(inspect_name("claude-haiku-5-5"), "anthropic/claude-haiku-5-5");
        assert_eq!(inspect_name(" sonnet-5-5 "), "anthropic/claude-sonnet-5-5");
        assert_eq!(inspect_name("gpt-5"), "openai/gpt-5");
        assert_eq!(inspect_name("openai/gpt-x"), "openai/gpt-x");
        for (name, written) in [("OpenAI/gpt-5", "openai/gpt-5"), ("openai/ gpt-5", "openai/gpt-5"), ("Anthropic/claude-haiku-5-5", "anthropic/claude-haiku-5-5")] {
            assert_eq!(inspect_name(name), written, "one model has one name, however its provider is spelled");
        }
        assert_eq!(inspect_name("google/gemini-3"), "google/gemini-3", "a provider mirage can't call is still a name");
    }

    #[test]
    fn a_name_gives_its_provider_and_api_id() {
        let anthropic = |id: &str| Ok((Provider::Anthropic, id.to_owned()));
        let openai = |id: &str| Ok((Provider::OpenAi, id.to_owned()));
        assert_eq!(resolve("haiku-5-5"), anthropic("claude-haiku-5-5"));
        assert_eq!(resolve("claude-haiku-5-5"), anthropic("claude-haiku-5-5"));
        assert_eq!(resolve("anthropic/claude-sonnet-5-5"), anthropic("claude-sonnet-5-5"));
        assert_eq!(resolve("anthropic/mythos-1"), anthropic("mythos-1"), "a name with a provider keeps its id");
        assert_eq!(resolve(&inspect_name("opus-5-5")), anthropic("claude-opus-5-5"));
        for bare in ["gpt-6-luna", "gpt-5.5-pro", "chatgpt-4o-latest", "codex-mini-latest", "o3", "o4-mini"] {
            assert_eq!(resolve(bare), openai(bare), "{bare}");
            assert_eq!(resolve(&format!("openai/{bare}")), openai(bare));
        }
        assert_eq!(resolve("openai/llama-3"), openai("llama-3"), "the prefix decides, whatever the id");
        for bare in ["ft:gpt-4.1-mini:acme::abc123", "GPT-5", "O3"] {
            assert_eq!(resolve(bare), openai(bare), "{bare}");
        }
        assert_eq!(resolve("openai/ gpt-5"), openai("gpt-5"), "space around an id isn't part of it");
        assert_eq!(resolve("OpenAI/gpt-5"), openai("gpt-5"));
        assert_eq!(resolve("Anthropic/claude-haiku-5-5"), anthropic("claude-haiku-5-5"));
        assert_eq!(resolve("Claude-Haiku-5-5"), anthropic("Claude-Haiku-5-5"));
        for empty in ["openai/", "anthropic/", "openai/  "] {
            assert_eq!(resolve(empty).unwrap_err().0, empty.trim(), "{empty}");
        }
        for bare in ["opus-5-5", "omni", "o", "gpt", "codex"] {
            assert_eq!(resolve(bare).unwrap().0, Provider::Anthropic, "{bare}");
        }
        let unknown = resolve("google/gemini-3").unwrap_err();
        assert_eq!(unknown.to_string(), "google/gemini-3: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host");
    }

    #[test]
    fn a_name_on_a_host_is_an_endpoints_model() {
        type Read<'a> = (Result<(Provider, String), UnknownProvider>, Option<(String, &'a str)>, String);
        fn on(name: &str) -> Read<'_> {
            (resolve(name), endpoint(name), inspect_name(name))
        }
        assert_eq!(
            on("AI-Gateway.vercel.sh/zai/glm-5.3"),
            (
                Ok((Provider::Endpoint("ai-gateway.vercel.sh".to_owned()), "zai/glm-5.3".to_owned())),
                Some(("ai-gateway.vercel.sh".to_owned(), "zai/glm-5.3")),
                "ai-gateway.vercel.sh/zai/glm-5.3".to_owned()
            )
        );
        assert_eq!(on("localhost:8080/qwen3").1, Some(("localhost:8080".to_owned(), "qwen3")));
        assert_eq!(on("localhost/qwen3").1, Some(("localhost".to_owned(), "qwen3")));
        assert_eq!(short("ai-gateway.vercel.sh/anthropic/claude-x"), "ai-gateway.vercel.sh/anthropic/claude-x", "shown whole");
        assert!(resolve("ai-gateway.vercel.sh/").is_err(), "a host with no model");
        // Bare names with dots and an OpenAI fine-tune's colons have no host before a slash.
        for name in ["claude-haiku-4.5", "gpt-5.5-pro", "ft:gpt-4.1-mini:acme::abc123", "openai/gpt-5.5", "anthropic/claude-4.5"] {
            assert_eq!(endpoint(name), None, "{name}");
            assert_eq!(resolve(name).unwrap().0.host(), None, "{name}");
        }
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

    // What inspect_ai's OpenAIAPI.has_reasoning_options says for each name.
    #[test]
    fn reasoning_options_match_inspects_rule() {
        for (name, reasons) in [
            ("gpt-6-luna", true),
            ("gpt-6.3-astra", true),
            ("gpt-5", true),
            ("gpt-5.5-pro", true),
            ("gpt-5.3-codex", true),
            ("gpt-5-chat-latest", false),
            ("gpt-4o", false),
            ("gpt-4.1-mini", false),
            ("gpt-35-turbo", false),
            ("o3", true),
            ("o4-mini", true),
            ("codex-mini-latest", true),
            // A name it can't place is the current frontier model's.
            ("llama-3", true),
            ("chat-latest", true),
            ("my-deployment", true),
            ("computer-use-preview", true),
            ("text-embedding-3-large", false),
            ("whisper-1", false),
            ("o3-deep-research", true),
            ("deep-research-preview", false),
        ] {
            assert_eq!(has_reasoning_options(name), reasons, "{name}");
        }
    }
}
