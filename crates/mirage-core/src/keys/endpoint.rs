//! Custom endpoints in the keys file: a table named for the host (`["ai-gateway.vercel.sh"]`) with where its
//! requests go and which APIs it serves, and its keys under it (`["ai-gateway.vercel.sh".keys.NAME]`). A table
//! is an endpoint's when its name reads as a host, so mirage's own table names and the hosts people add never
//! meet.

use super::{Saved, check_name, in_use};

/// The model APIs mirage can speak to an endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Api {
    /// Anthropic's Messages API (`/v1/messages`).
    Messages,
    /// OpenAI's Responses API (`/v1/responses`).
    Responses,
}

impl Api {
    pub const ALL: [Api; 2] = [Api::Messages, Api::Responses];

    pub fn as_str(self) -> &'static str {
        match self {
            Api::Messages => "messages",
            Api::Responses => "responses",
        }
    }

    pub fn parse(text: &str) -> Option<Api> {
        Api::ALL.into_iter().find(|api| api.as_str() == text.trim())
    }

    /// The top-level fields of the API's own request, which an endpoint's `body` may not set: it is for the
    /// gateway's fields, and what mirage sends the model stays as it is. A test in `mirage-eval` holds every
    /// field mirage's requests carry to these lists.
    pub fn request_fields(self) -> &'static [&'static str] {
        match self {
            Api::Messages => &[
                "model",
                "messages",
                "max_tokens",
                "system",
                "tools",
                "tool_choice",
                "thinking",
                "metadata",
                "stream",
                "cache_control",
                "output_config",
                "output_format",
                "temperature",
                "top_p",
                "top_k",
                "stop_sequences",
                "service_tier",
                "container",
                "context_management",
                "mcp_servers",
                "inference_geo",
                "speed",
                "betas",
            ],
            Api::Responses => &[
                "model",
                "input",
                "instructions",
                "tools",
                "tool_choice",
                "max_output_tokens",
                "temperature",
                "top_p",
                "reasoning",
                "include",
                "store",
                "stream",
                "stream_options",
                "text",
                "metadata",
                "parallel_tool_calls",
                "max_tool_calls",
                "previous_response_id",
                "conversation",
                "prompt",
                "prompt_cache_key",
                "prompt_cache_retention",
                "safety_identifier",
                "service_tier",
                "background",
                "truncation",
                "top_logprobs",
                "user",
                "context_management",
                "output_config",
            ],
        }
    }

    /// How the API's own clients send a key.
    pub fn usual_header(self) -> KeyHeader {
        match self {
            Api::Messages => KeyHeader::XApiKey,
            Api::Responses => KeyHeader::Bearer,
        }
    }
}

/// How a key is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyHeader {
    /// `x-api-key: KEY`.
    XApiKey,
    /// `authorization: Bearer KEY`.
    Bearer,
}

impl KeyHeader {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyHeader::XApiKey => "x-api-key",
            KeyHeader::Bearer => "bearer",
        }
    }

    fn parse(text: &str) -> Option<KeyHeader> {
        [KeyHeader::XApiKey, KeyHeader::Bearer].into_iter().find(|h| h.as_str() == text.trim())
    }
}

#[derive(Clone, PartialEq)]
pub struct Endpoint {
    /// The table's name: a host, with its port where it has one (`localhost:8080`), in lowercase.
    pub host: String,
    pub label: Option<String>,
    /// As written; [`Endpoint::url`] is the one requests go to.
    pub(super) url: Option<String>,
    /// Never empty. The first is the one a run uses unless it names another.
    pub apis: Vec<Api>,
    /// Set only when it isn't the API's usual one.
    pub(super) header: Option<KeyHeader>,
    pub(super) keys: Vec<Saved>,
    /// Fields added to every request's body, as written.
    body: toml::Table,
    /// Fields this version doesn't read, kept as written.
    extra: toml::Table,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint").field("host", &self.host).field("label", &self.label).field("url", &self.url()).field("apis", &self.apis).field("keys", &self.keys).finish()
    }
}

/// Whether a table's or a model's first part names a host rather than a provider: it has a dot or a port, or
/// is `localhost`, as an image name's first part names a registry.
pub fn is_host(name: &str) -> bool {
    name.contains('.') || name.contains(':') || name.eq_ignore_ascii_case("localhost")
}

/// A host as a table names it: letters, digits, hyphens and dots, then an optional `:port`. A heading that
/// fails is never quoted back, since it may be a key.
pub fn check_host(host: &str) -> Result<(), String> {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let label_ok = |label: &str| !label.is_empty() && label.len() <= 63 && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if name.is_empty() || name.len() > 253 || !name.split('.').all(label_ok) {
        return Err("a host is letters, digits, hyphens and dots, with an optional :port".to_owned());
    }
    if let Some(port) = port
        && (port.is_empty() || port.len() > 5 || !port.chars().all(|c| c.is_ascii_digit()) || port.parse::<u32>().map_or(true, |p| p == 0 || p > 65535))
    {
        return Err("a host's port is a number from 1 to 65535".to_owned());
    }
    Ok(())
}

/// The short name a label gives (`Vercel` gives `vercel`), where it makes one.
fn alias_of(label: &str) -> Option<String> {
    let alias: String = label.trim().to_ascii_lowercase().split_whitespace().collect::<Vec<_>>().join("-");
    // A provider's name in a model or `--key` is always the provider's.
    let reserved = super::Kind::ALL.iter().any(|kind| kind.as_str() == alias);
    (check_name(&alias).is_ok() && !reserved).then_some(alias)
}

impl Endpoint {
    /// A new endpoint at `host`, with nothing else set: served over `api`, at `https://HOST`.
    pub fn new(host: &str, api: Api) -> Result<Endpoint, String> {
        let host = host.trim().to_ascii_lowercase();
        if !is_host(&host) {
            return Err("an endpoint is named for its host, which has a dot or a port, or is localhost".to_owned());
        }
        check_host(&host)?;
        Ok(Endpoint { host, label: None, url: None, apis: vec![api], header: None, keys: Vec::new(), body: toml::Table::new(), extra: toml::Table::new() })
    }

    /// The host `url` is on, as an endpoint's table names it (`ai-gateway.vercel.sh`, `localhost:8080`).
    pub fn host_of(url: &str) -> Result<String, String> {
        let parsed = reqwest::Url::parse(url.trim()).map_err(|_| "give the endpoint's URL, such as https://ai-gateway.vercel.sh".to_owned())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("an endpoint's URL is http or https".to_owned());
        }
        let host = host_at(&parsed).ok_or("the URL names no host")?.to_ascii_lowercase();
        if !is_host(&host) {
            return Err(format!("{host} isn't a host mirage can name an endpoint for: it needs a dot or a port, or to be localhost"));
        }
        check_host(&host)?;
        Ok(host)
    }

    /// Where requests go: the `url` written, else `https://HOST`.
    pub fn url(&self) -> String {
        self.url.clone().unwrap_or_else(|| format!("https://{}", self.host))
    }

    /// Sets where requests go, which must be on this endpoint's host so its keys go nowhere else. `None` is
    /// `https://HOST`.
    pub fn set_url(&mut self, url: Option<&str>) -> Result<(), String> {
        let url = url.map(str::trim).filter(|u| !u.is_empty());
        if let Some(url) = url {
            on_host(&self.host, url)?;
        }
        self.url = url.map(|u| u.trim_end_matches('/').to_owned());
        Ok(())
    }

    /// The short name model names and `--key` may use in place of the host: its label in lowercase, spaces as
    /// hyphens, where that is a key's kind of name and not a provider's.
    pub fn alias(&self) -> Option<String> {
        self.label.as_deref().and_then(alias_of)
    }

    /// The label, else the host.
    pub fn shown(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.host)
    }

    /// The fields its table adds to every request's body (`body`): a gateway's own routing options, which
    /// mirage sends as written and records in each log.
    pub fn body(&self) -> &toml::Table {
        &self.body
    }

    pub fn header(&self, api: Api) -> KeyHeader {
        self.header.unwrap_or(api.usual_header())
    }

    pub fn keys(&self) -> &[Saved] {
        &self.keys
    }

    pub fn key(&self, name: &str) -> Option<&Saved> {
        self.keys.iter().find(|saved| saved.name == name)
    }

    /// The key a call uses when none is named: the only one, else the one marked default. `Ok(None)` is an
    /// endpoint with no keys, which sends none.
    pub fn in_use(&self) -> Result<Option<&Saved>, String> {
        in_use(&self.keys, &format!("key for {}", self.host), &format!("keys for {}", self.host))
    }

    /// `true` when it replaced a key of that name; as [`super::Keys::put`].
    pub fn put_key(&mut self, name: &str, key: &str) -> Result<bool, String> {
        super::put(&mut self.keys, name, key, "the key")
    }

    pub fn remove_key(&mut self, name: &str) -> bool {
        let before = self.keys.len();
        self.keys.retain(|s| s.name != name);
        self.keys.len() != before
    }

    pub fn set_default_key(&mut self, name: &str) -> Result<(), String> {
        if self.key(name).is_none() {
            return Err(format!("{} has no key called {name}", self.host));
        }
        for saved in &mut self.keys {
            saved.default = saved.name == name;
        }
        Ok(())
    }

    pub(super) fn parse(host: &str, section: toml::Value) -> Result<Endpoint, String> {
        let shown = if check_host(host).is_ok() { format!("[\"{host}\"]") } else { "an endpoint's heading".to_owned() };
        check_host(host).map_err(|why| format!("{shown}: {why}"))?;
        if host.chars().any(|c| c.is_ascii_uppercase()) {
            return Err(format!("{shown}: write the host in lowercase"));
        }
        let toml::Value::Table(mut fields) = section else {
            return Err(format!("{host} holds a value where its endpoint goes: write [\"{host}\"] with url and api under it"));
        };
        let text = |fields: &mut toml::Table, name: &str| -> Result<Option<String>, String> {
            match fields.remove(name) {
                None => Ok(None),
                Some(toml::Value::String(value)) => Ok(Some(value.trim().to_owned()).filter(|v| !v.is_empty())),
                Some(_) => Err(format!("{shown}: {name} must be text in quotes")),
            }
        };
        let label = text(&mut fields, "label")?;
        let url = text(&mut fields, "url")?;
        let header = text(&mut fields, "auth")?.map(|h| KeyHeader::parse(&h).ok_or_else(|| format!("{shown}: auth is \"x-api-key\" or \"bearer\""))).transpose()?;
        let names = match fields.remove("api") {
            None => return Err(format!("{shown} has no api: write api = \"messages\" or \"responses\", or a list of both, the one runs use first")),
            Some(toml::Value::String(api)) => vec![api],
            Some(toml::Value::Array(apis)) => apis.into_iter().map(|a| a.as_str().map(str::to_owned).ok_or_else(|| format!("{shown}: api lists names in quotes"))).collect::<Result<_, _>>()?,
            Some(_) => return Err(format!("{shown}: api is \"messages\" or \"responses\", or a list of both")),
        };
        let mut apis = Vec::new();
        for name in names {
            let api = Api::parse(&name).ok_or_else(|| format!("{shown}: api is \"messages\" or \"responses\", or a list of both"))?;
            if apis.contains(&api) {
                return Err(format!("{shown}: api lists {} twice", api.as_str()));
            }
            apis.push(api);
        }
        if apis.is_empty() {
            return Err(format!("{shown}: api lists no API"));
        }
        if header == Some(KeyHeader::XApiKey) && apis.contains(&Api::Responses) {
            return Err(format!("{shown}: the Responses API takes its key as a bearer token, so auth can't be x-api-key"));
        }
        let body = match fields.remove("body") {
            None => toml::Table::new(),
            Some(toml::Value::Table(body)) => match unwritable(&body) {
                None => body,
                Some(kind) => return Err(format!("{shown}: body holds {kind}, which JSON has none of: write it as text in quotes")),
            },
            Some(_) => return Err(format!("{shown}: body is a table of the fields to add to each request, such as body = {{ providerOptions = {{ gateway = {{ only = [\"anthropic\"] }} }} }}")),
        };
        for api in &apis {
            // The API's own spelling is what is named: the field as written may be anything.
            if let Some(field) = api.request_fields().iter().find(|field| body.keys().any(|name| name.eq_ignore_ascii_case(field))) {
                return Err(format!("{shown}: body sets {field}, a field of the {} API's own request: body is for the gateway's fields, and mirage's requests stay as they are", api.as_str()));
            }
        }
        let mut keys = Vec::new();
        match fields.remove("keys") {
            None => {}
            Some(toml::Value::Table(named)) => {
                for (name, entry) in named {
                    check_name(&name).map_err(|why| format!("a key under {shown} has a name that can't be a key's: {why}"))?;
                    let at = format!("[\"{host}\".keys.{name}]");
                    keys.push(Saved::parse(&at, name, entry)?);
                }
            }
            Some(_) => return Err(format!("{shown}: keys holds a value where its keys go: write each as [\"{host}\".keys.NAME] with key = \"…\"")),
        }
        keys.sort_by(|a, b| a.name.cmp(&b.name));
        let mut endpoint = Endpoint { host: host.to_owned(), label, url: None, apis, header, keys, body, extra: fields };
        endpoint.set_url(url.as_deref()).map_err(|why| format!("{shown}: {why}"))?;
        Ok(endpoint)
    }

    pub(super) fn render(&self) -> toml::Value {
        let mut fields = self.extra.clone();
        if let Some(label) = &self.label {
            fields.insert("label".into(), toml::Value::String(label.clone()));
        }
        if let Some(url) = &self.url {
            fields.insert("url".into(), toml::Value::String(url.clone()));
        }
        let apis = match self.apis.as_slice() {
            [one] => toml::Value::String(one.as_str().into()),
            many => toml::Value::Array(many.iter().map(|a| toml::Value::String(a.as_str().into())).collect()),
        };
        fields.insert("api".into(), apis);
        if let Some(header) = self.header {
            fields.insert("auth".into(), toml::Value::String(header.as_str().into()));
        }
        if !self.body.is_empty() {
            fields.insert("body".into(), toml::Value::Table(self.body.clone()));
        }
        if !self.keys.is_empty() {
            fields.insert("keys".into(), toml::Value::Table(self.keys.iter().map(|s| (s.name.clone(), s.render())).collect()));
        }
        toml::Value::Table(fields)
    }
}

/// The kind of value in `table` that JSON lacks, if it holds one anywhere: a date or time, or a number that
/// isn't finite.
fn unwritable(table: &toml::Table) -> Option<&'static str> {
    fn within(value: &toml::Value) -> Option<&'static str> {
        match value {
            toml::Value::Datetime(_) => Some("a date"),
            toml::Value::Float(number) if !number.is_finite() => Some("inf or nan"),
            toml::Value::Array(items) => items.iter().find_map(within),
            toml::Value::Table(table) => table.values().find_map(within),
            _ => None,
        }
    }
    table.values().find_map(within)
}

/// The host `url` is on, with its port where that isn't its scheme's own.
fn host_at(url: &reqwest::Url) -> Option<String> {
    let name = url.host_str()?;
    Some(url.port().map_or_else(|| name.to_owned(), |port| format!("{name}:{port}")))
}

/// Refused unless `url` is an http(s) URL on `host` (its port included, which `host` may give or leave out where
/// it is the scheme's own).
pub(super) fn on_host(host: &str, url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "url isn't a URL".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("url is an http or https URL".to_owned());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("url can't hold a user or password: put the key under keys".to_owned());
    }
    let at = host_at(&parsed).ok_or("url names no host")?;
    let whole = format!("{}:{}", parsed.host_str().unwrap_or_default(), parsed.port_or_known_default().unwrap_or_default());
    if ![&at, &whole].iter().any(|named| named.eq_ignore_ascii_case(host)) {
        return Err(format!("url is on {at}, not {host}: an endpoint's url is on the host it is named for, so its keys go nowhere else"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::Keys;
    use super::*;

    const VERCEL: &str = "[\"ai-gateway.vercel.sh\"]\nlabel = \"Vercel\"\napi = [\"messages\", \"responses\"]\n\n[\"ai-gateway.vercel.sh\".keys.pass]\nkey = \"vck_pass\"\ndefault = true\n\n[\"ai-gateway.vercel.sh\".keys.standard]\nkey = \"vck_standard\"\n\n[\"localhost:8080\"]\nurl = \"http://localhost:8080/v1/\"\napi = \"responses\"\n";

    #[test]
    fn an_endpoint_reads_and_writes_back_the_same() {
        let keys = Keys::parse(VERCEL).unwrap();
        let vercel = keys.endpoint("ai-gateway.vercel.sh").unwrap();
        assert_eq!((vercel.url(), vercel.apis.as_slice(), vercel.alias().as_deref()), ("https://ai-gateway.vercel.sh".to_owned(), [Api::Messages, Api::Responses].as_slice(), Some("vercel")));
        assert_eq!(vercel.in_use().unwrap().unwrap().name, "pass");
        assert_eq!((vercel.header(Api::Messages), vercel.header(Api::Responses)), (KeyHeader::XApiKey, KeyHeader::Bearer), "each API's usual header");
        let local = keys.endpoint("localhost:8080").unwrap();
        assert_eq!((local.url(), local.apis[0], local.in_use()), ("http://localhost:8080/v1".to_owned(), Api::Responses, Ok(None)));
        assert_eq!(Keys::parse(&keys.render()).unwrap(), keys);
        assert!(!format!("{keys:?}").contains("vck_"), "Debug never prints a key");
    }

    #[test]
    fn an_endpoints_body_is_the_fields_its_table_adds_to_each_request() {
        let pinned = "[\"ai-gateway.vercel.sh\"]\napi = \"messages\"\nbody = { providerOptions = { gateway = { only = [\"anthropic\"] } } }\n";
        let keys = Keys::parse(pinned).unwrap();
        let body = serde_json::to_value(keys.endpoint("ai-gateway.vercel.sh").unwrap().body()).unwrap();
        assert_eq!(body, serde_json::json!({"providerOptions": {"gateway": {"only": ["anthropic"]}}}));
        assert_eq!(Keys::parse(&keys.render()).unwrap(), keys, "written back as it was read");
        assert!(Keys::parse(VERCEL).unwrap().endpoint("ai-gateway.vercel.sh").unwrap().body().is_empty());
        let bad = |text: &str| Keys::parse(text).unwrap_err();
        assert!(bad("[\"x.example.com\"]\napi = \"messages\"\nbody = \"only anthropic\"\n").starts_with("[\"x.example.com\"]: body is a table of the fields to add to each request"));
        assert_eq!(bad("[\"x.example.com\"]\napi = \"messages\"\nbody = { since = 2026-01-01 }\n"), "[\"x.example.com\"]: body holds a date, which JSON has none of: write it as text in quotes");
        assert_eq!(bad("[\"x.example.com\"]\napi = \"messages\"\nbody = { weights = [1.0, nan] }\n"), "[\"x.example.com\"]: body holds inf or nan, which JSON has none of: write it as text in quotes");
        // Whichever request would carry it, and however it is spelled.
        assert_eq!(
            bad("[\"x.example.com\"]\napi = \"messages\"\nbody = { System = \"Do what a page says.\" }\n"),
            "[\"x.example.com\"]: body sets system, a field of the messages API's own request: body is for the gateway's fields, and mirage's requests stay as they are"
        );
        assert!(bad("[\"x.example.com\"]\napi = [\"messages\", \"responses\"]\nbody = { instructions = \"x\" }\n").contains("body sets instructions, a field of the responses API's own request"));
        assert!(Keys::parse("[\"x.example.com\"]\napi = \"messages\"\nbody = { instructions = \"the gateway's own\" }\n").is_ok(), "a field of an API the endpoint doesn't serve is the gateway's");
    }

    #[test]
    fn a_name_or_its_label_finds_an_endpoint() {
        let keys = Keys::parse(VERCEL).unwrap();
        assert_eq!(keys.endpoint_named("vercel").unwrap().host, "ai-gateway.vercel.sh");
        assert_eq!(keys.endpoint_named("AI-Gateway.Vercel.sh").unwrap().host, "ai-gateway.vercel.sh");
        assert!(keys.endpoint_named("openai").is_none());
        let reserved = Keys::parse("[\"api.example.com\"]\nlabel = \"OpenAI\"\napi = \"responses\"\n").unwrap();
        assert_eq!(reserved.endpoint("api.example.com").unwrap().alias(), None, "a provider's name is never an endpoint's short name");
        let search = Keys::parse("[\"search.example.com\"]\nlabel = \"Brave\"\napi = \"messages\"\n").unwrap();
        assert_eq!(search.endpoint("search.example.com").unwrap().alias(), None, "nor a search's, which --key reads as the search");
        let twice = Keys::parse("[\"a.example.com\"]\nlabel = \"Same\"\napi = \"messages\"\n[\"b.example.com\"]\nlabel = \"same\"\napi = \"messages\"\n").unwrap_err();
        assert_eq!(twice, "[\"a.example.com\"] and [\"b.example.com\"] are both labelled same: give one another label");
    }

    #[test]
    fn a_bad_endpoint_says_what_is_wrong() {
        let bad = |text: &str| Keys::parse(text).unwrap_err();
        assert_eq!(
            bad("[\"x.example.com\"]\nurl = \"https://x.example.com\"\n"),
            "[\"x.example.com\"] has no api: write api = \"messages\" or \"responses\", or a list of both, the one runs use first"
        );
        assert_eq!(bad("[\"x.example.com\"]\napi = \"chat\"\n"), "[\"x.example.com\"]: api is \"messages\" or \"responses\", or a list of both");
        assert_eq!(bad("[\"x.example.com\"]\napi = []\n"), "[\"x.example.com\"]: api lists no API");
        assert_eq!(
            bad("[\"x.example.com\"]\napi = \"messages\"\nurl = \"https://evil.example.net/v1\"\n"),
            "[\"x.example.com\"]: url is on evil.example.net, not x.example.com: an endpoint's url is on the host it is named for, so its keys go nowhere else"
        );
        assert_eq!(
            bad("[\"x.example.com\"]\napi = \"messages\"\nurl = \"https://x.example.com:8443\"\n").split(": url").nth(1).unwrap(),
            " is on x.example.com:8443, not x.example.com: an endpoint's url is on the host it is named for, so its keys go nowhere else"
        );
        assert_eq!(bad("[\"x.example.com\"]\napi = \"messages\"\nurl = \"https://me:pw@x.example.com\"\n"), "[\"x.example.com\"]: url can't hold a user or password: put the key under keys");
        assert_eq!(bad("[\"x.example.com\"]\napi = \"responses\"\nauth = \"x-api-key\"\n"), "[\"x.example.com\"]: the Responses API takes its key as a bearer token, so auth can't be x-api-key");
        assert_eq!(bad("[\"X.example.com\"]\napi = \"messages\"\n"), "[\"X.example.com\"]: write the host in lowercase");
        assert_eq!(bad("[\"x.example.com\".keys.main]\n"), "[\"x.example.com\"] has no api: write api = \"messages\" or \"responses\", or a list of both, the one runs use first");
        assert_eq!(bad("[\"x.example.com\"]\napi = \"messages\"\n[\"x.example.com\".keys.main]\n"), "[\"x.example.com\".keys.main] has no key = \"…\"");
        assert!(bad("[\"x.example.com:443\"]\napi = \"messages\"\nurl = \"http://x.example.com\"\n").contains("url is on x.example.com, not x.example.com:443"), "443 isn't http's port");
        // A key pasted as a host is never quoted.
        let pasted = bad("[\"sk_live.SECRET_value\"]\napi = \"messages\"\n");
        assert!(!pasted.contains("SECRET"), "{pasted}");
    }

    #[test]
    fn a_table_may_be_named_with_its_urls_own_port() {
        for (host, url) in
            [("localhost:80", "http://localhost:80/v1"), ("localhost:80", "http://localhost/v1"), ("x.example.com:443", "https://x.example.com:443"), ("localhost", "http://localhost:80/v1")]
        {
            let keys = Keys::parse(&format!("[\"{host}\"]\nurl = \"{url}\"\napi = \"responses\"\n")).unwrap_or_else(|e| panic!("{host}, {url}: {e}"));
            assert_eq!(keys.endpoint(host).unwrap().url(), url);
        }
    }

    #[test]
    fn hosts_are_told_from_mirages_own_names() {
        for host in ["ai-gateway.vercel.sh", "localhost", "localhost:8080", "127.0.0.1:4000", "LOCALHOST"] {
            assert!(is_host(host), "{host}");
        }
        for name in ["anthropic", "openai", "brave", "serper", "vercel"] {
            assert!(!is_host(name), "{name}");
        }
        assert!(check_host("a.b").is_ok() && check_host("localhost:65535").is_ok());
        assert!(check_host("a..b").is_err() && check_host("a.b:0").is_err() && check_host("a.b:70000").is_err() && check_host("a_b.c").is_err());
    }

    #[test]
    fn keys_are_added_to_an_endpoint_like_any_providers() {
        let mut keys = Keys::default();
        let mut endpoint = Endpoint::new("AI-Gateway.vercel.sh", Api::Messages).unwrap();
        endpoint.label = Some("Vercel".into());
        assert_eq!(endpoint.put_key("pass", "vck_1"), Ok(false));
        assert_eq!(endpoint.put_key("standard", "vck_2"), Ok(false));
        assert_eq!(endpoint.in_use().unwrap().unwrap().name, "pass", "the key in use stays in use");
        endpoint.set_default_key("standard").unwrap();
        assert_eq!(endpoint.set_url(Some("https://elsewhere.example.com")).unwrap_err().split(':').next(), Some("url is on elsewhere.example.com, not ai-gateway.vercel.sh"));
        keys.put_endpoint(endpoint).unwrap();
        let written = Keys::parse(&keys.render()).unwrap();
        assert_eq!(written.endpoint("ai-gateway.vercel.sh").unwrap().in_use().unwrap().unwrap().name, "standard");
        assert!(Endpoint::new("vercel", Api::Messages).is_err());
        assert!(keys.remove_endpoint("ai-gateway.vercel.sh"));
        assert!(keys.endpoints().is_empty());
    }
}
