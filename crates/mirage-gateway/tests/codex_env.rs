//! What puts Codex, or another OpenAI API client, on a connection: Codex's arguments, the
//! variables beside them, how each prints, and the OpenAI upstream a gateway starts with.

use std::collections::HashMap;

use mirage_gateway::clientenv::{CONNECTION_VARIABLE, Codex, Existing, Format, Shell, client_env, codex_env, connection_in_url, openai_base_url, render_codex, toml_string};
use mirage_gateway::home::default_openai_upstream;
use mirage_gateway::upstream::OpenAiUpstream;
use serde_json::{Value, json};

const GW: &str = "http://127.0.0.1:8790";
const PROXY: &str = "http://127.0.0.1:8791";
const URL: &str = "http://127.0.0.1:8790/c/research/openai/v1";

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn codex_is_given_its_base_url_as_arguments_or_a_config_line() {
    let codex = Codex::new(&format!("{GW}/"), "research").unwrap();
    assert_eq!(codex.base_url(), URL);
    assert_eq!(codex.args(), ["-c".to_string(), format!("openai_base_url=\"{URL}\"")]);
    assert_eq!(codex.config_line(), format!("openai_base_url = \"{URL}\""));
    assert_eq!(codex.typed_args(Shell::Posix), format!("-c 'openai_base_url=\"{URL}\"'"));
    assert_eq!(codex.typed_args(Shell::PowerShell), format!("-c 'openai_base_url=\"{URL}\"'"));
    assert!(Codex::new(GW, "a b").is_err() && Codex::new(GW, "mirage").is_err(), "a connection's name, as everywhere");
    // The base URL names its connection, as an Anthropic client's does.
    assert_eq!(connection_in_url(codex.base_url()).as_deref(), Some("research"));
    assert_eq!(connection_in_url(&format!("{URL}/")).as_deref(), Some("research"));
    assert_eq!(openai_base_url(GW, None), format!("{GW}/openai/v1"));
    for none in [format!("{GW}/openai/v1"), format!("{GW}/c/openai/v1"), format!("{GW}/c/x/../research/openai/v1"), format!("{GW}/c/research/openai/v2")] {
        assert_eq!(connection_in_url(&none), None, "{none}");
    }
}

/// A `-c key=value` value is read as TOML, so any text (a system prompt) must come back from a
/// TOML parser as it went in, on one line.
#[test]
fn any_text_is_one_toml_string() {
    let every_control: String = (0..0x20_u8).chain([0x7f]).map(char::from).collect();
    for text in ["", "plain", "say \"hi\"\nthen C:\\path\tand 'quotes'", "é 漢字 🙂 \u{2028} \u{e200}cite\u{e201}", "# not a comment = [1, 2]", "\"\"\"", every_control.as_str()] {
        let value = toml_string(text);
        assert!(!value.chars().any(char::is_control), "{value:?}");
        let parsed: toml::Table = toml::from_str(&format!("key = {value}")).unwrap_or_else(|e| panic!("{value:?}: {e}"));
        assert_eq!(parsed["key"].as_str(), Some(text), "{value:?}");
    }
}

#[test]
fn arguments_that_set_the_base_url_themselves_are_told_apart() {
    let args = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    for sets in [
        args(&["-c", "openai_base_url=\"http://elsewhere/v1\""]),
        args(&["exec", "--config", "openai_base_url=http://elsewhere/v1", "hi"]),
        args(&["--config=openai_base_url=\"x\""]),
        args(&["-copenai_base_url=x"]),
        args(&["-c", " openai_base_url = \"x\""]),
        // A short option's joined value may start with an `=`, which Codex's parser takes off.
        args(&["-c=openai_base_url=x"]),
        args(&["exec", "-c=openai_base_url=\"https://api.openai.com/v1\"", "hi"]),
        args(&["-c= openai_base_url=x"]),
        args(&["-c= openai_base_url = x"]),
        // Short options that share a dash, should Codex ever have one to put before `c`.
        args(&["-xc", "openai_base_url=x"]),
        args(&["-xcopenai_base_url=x"]),
        args(&["-xc=openai_base_url=x"]),
    ] {
        assert!(Codex::set_by(&sets), "{sets:?}");
    }
    for leaves in [
        args(&[]),
        args(&["exec", "-c", "model=\"gpt-6-luna\"", "what is openai_base_url=?"]),
        args(&["-c", "model_providers.x.base_url=\"http://elsewhere\""]),
        args(&["--color", "never", "-C", "/tmp"]),
        args(&["-c"]),
        args(&["-c=model=openai_base_url=x"]),
        // Only the first `=` after the option is the parser's: this one's key is empty, which Codex refuses.
        args(&["-c==openai_base_url=x"]),
        // A key in quotes is another key to Codex, which refuses it.
        args(&["-c", "\"openai_base_url\"=x"]),
        args(&["-c='openai_base_url'=x"]),
        // Options that only look like it.
        args(&["--configure=openai_base_url=x"]),
        args(&["--color=openai_base_url=x"]),
        args(&["-C", "openai_base_url=x"]),
        args(&["-C=openai_base_url=x"]),
        args(&["-", "openai_base_url=x"]),
        args(&["--", "openai_base_url=x"]),
    ] {
        assert!(!Codex::set_by(&leaves), "{leaves:?}");
    }
}

#[test]
fn the_variables_for_codex_send_its_shell_through_the_proxy_and_never_the_api() {
    let e = codex_env(GW, "research", Some(PROXY), Some("/ca/node.pem"), Some("/ca/bundle.pem"), Existing { headers: Some("X-Mirage-Session: old"), no_proxy: Some("internal.corp") }).unwrap();
    assert_eq!(e["OPENAI_BASE_URL"], URL);
    assert_eq!(e[CONNECTION_VARIABLE], format!("{GW}/c/research"));
    assert!(!e.contains_key("ANTHROPIC_BASE_URL") && !e.contains_key("ANTHROPIC_CUSTOM_HEADERS"), "an Anthropic client's are its own: {e:?}");
    // The proxy and CA variables are the ones an Anthropic client gets.
    let claude = client_env(GW, "research", Some(PROXY), Some("/ca/node.pem"), Some("/ca/bundle.pem"), Existing { headers: None, no_proxy: Some("internal.corp") }).unwrap();
    for (name, value) in claude.iter().filter(|(name, _)| *name != "ANTHROPIC_BASE_URL") {
        assert_eq!(e.get(name), Some(value), "{name}");
    }
    assert_eq!(e["HTTPS_PROXY"], "http://research:x@127.0.0.1:8791");
    // Codex's calls to the gateway stay off the proxy, or they would loop through it.
    assert_eq!(e["NO_PROXY"], "127.0.0.1,localhost,::1,internal.corp");
    assert_eq!((e["CODEX_CA_CERTIFICATE"].as_str(), e["SSL_CERT_FILE"].as_str()), ("/ca/bundle.pem", "/ca/bundle.pem"));

    let bare = codex_env(GW, "research", None, None, Some("/ca/bundle.pem"), Existing::default()).unwrap();
    assert_eq!(bare.keys().map(String::as_str).collect::<Vec<_>>(), ["OPENAI_BASE_URL", CONNECTION_VARIABLE], "no proxy: nothing to trust");
    assert!(codex_env(GW, "a b", None, None, None, Existing::default()).is_err());
}

#[test]
fn the_codex_output_says_how_to_load_it_and_what_to_give_codex() {
    let e = codex_env(GW, "research", None, None, None, Existing::default()).unwrap();
    let codex = Codex::new(GW, "research").unwrap();
    let sh = render_codex(&e, Format::Sh, "research", &codex);
    assert_eq!(
        sh,
        format!("export OPENAI_BASE_URL={URL}\nexport MIRAGE_CONNECTION={GW}/c/research\n# load with: eval \"$(mirage gateway env --client codex)\"\n# Codex: codex -c 'openai_base_url=\"{URL}\"'")
    );
    let fish = render_codex(&e, Format::Fish, "research", &codex);
    assert!(fish.starts_with(&format!("set -gx OPENAI_BASE_URL '{URL}'\n")) && fish.ends_with(&format!("| source\n# Codex: codex -c 'openai_base_url=\"{URL}\"'")), "{fish}");
    let ps = render_codex(&e, Format::PowerShell, "research", &codex);
    assert!(ps.starts_with(&format!("$env:OPENAI_BASE_URL = '{URL}'\n")) && ps.contains("mirage gateway env --client codex --format powershell | Out-String | Invoke-Expression\n"), "{ps}");
    assert!(ps.ends_with(&format!("# Codex: codex -c 'openai_base_url=\"{URL}\"'")), "{ps}");
    for text in [&sh, &fish, &ps] {
        assert!(!text.contains("claude") && !text.contains("Claude"), "{text}");
    }
    let out: Value = serde_json::from_str(&render_codex(&e, Format::Json, "research", &codex)).unwrap();
    assert_eq!(out["session"], "research");
    assert_eq!(out["env"]["OPENAI_BASE_URL"], URL);
    assert_eq!(out["codex"], json!({"base_url": URL, "args": ["-c", format!("openai_base_url=\"{URL}\"")], "config": format!("openai_base_url = \"{URL}\"")}));
    assert!(out.get("claude_settings").is_none());
    assert_eq!(render_codex(&e, Format::Env, "research", &codex), format!("OPENAI_BASE_URL={URL}\nMIRAGE_CONNECTION={GW}/c/research"));
}

#[test]
#[cfg(unix)]
fn the_typed_arguments_reach_a_program_as_the_arguments() {
    let codex = Codex::new(GW, "research").unwrap();
    let script = format!("printf '%s|' {}", codex.typed_args(Shell::Posix));
    let out = mirage_core::os::command("sh").args(["-c", &script]).output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("{}|", codex.args().join("|")));
}

#[test]
fn the_openai_upstream_follows_the_shell_unless_that_is_this_gateway() {
    assert_eq!(default_openai_upstream(&env(&[]), 8790), None, "OpenAI's own hosts");
    assert_eq!(default_openai_upstream(&env(&[("OPENAI_BASE_URL", " ")]), 8790), None);
    // It is the shell's, never a chosen one: it takes API keys only (`upstream.rs`).
    assert_eq!(default_openai_upstream(&env(&[("OPENAI_BASE_URL", "http://127.0.0.1:8317/v1/")]), 8790), Some(OpenAiUpstream::shell("http://127.0.0.1:8317/v1")));
    assert_eq!(default_openai_upstream(&env(&[("OPENAI_BASE_URL", "https://api.openai.com/v1")]), 8790), Some(OpenAiUpstream::shell("https://api.openai.com/v1")));
    // A shell set up for a Codex client of this gateway would send the gateway's requests back to it.
    for own in ["http://127.0.0.1:8790/c/research/openai/v1", "http://localhost:8790/openai/v1"] {
        assert_eq!(default_openai_upstream(&env(&[("OPENAI_BASE_URL", own)]), 8790), None, "{own}");
    }
    // An Anthropic base URL says nothing of where OpenAI requests go.
    assert_eq!(default_openai_upstream(&env(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:8317")]), 8790), None);
}
