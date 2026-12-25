//! The variables `mirage gateway env` gives a client, the CA files, the token and the default
//! upstream. The command itself is the CLI crate's.

use std::collections::HashMap;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mirage_core::os::resolve;
use mirage_core::testing::vars as env;
use mirage_core::urls::urlsplit;
use mirage_gateway::clientenv::{Existing, Format, ca_files, claude_settings, client_env, connection_in_url, connection_url, is_loopback, new_session, render};
use mirage_gateway::home::{default_upstream, load_token, mirage_home, token_path};
use mirage_gateway::proxy::session_from_proxy_auth;
use mirage_gateway::{Gateway, GatewayConfig, StartError};
use mirage_model::names::API_URL;
use serde_json::{Value, json};

const GW: &str = "http://127.0.0.1:8790";
const PROXY: &str = "http://127.0.0.1:8791";

#[test]
fn the_env_names_one_session_to_the_gateway_and_the_proxy() {
    let e = client_env(GW, "my-test.1~a", Some(PROXY), Some("/ca.pem"), None, Existing::default()).unwrap();
    assert_eq!(e["ANTHROPIC_BASE_URL"], format!("{GW}/c/my-test.1~a"));
    assert_eq!(connection_in_url(&e["ANTHROPIC_BASE_URL"]).as_deref(), Some("my-test.1~a"));
    assert!(!e.contains_key("ANTHROPIC_CUSTOM_HEADERS"), "the base URL names the session");
    let proxy = url::Url::parse(&e["HTTPS_PROXY"]).unwrap();
    // Clients decode the URL's username before they send it.
    let user = mirage_core::py::unquote(proxy.username());
    let password = proxy.password().unwrap();
    let auth = format!("Basic {}", B64.encode(format!("{user}:{password}")));
    assert_eq!(session_from_proxy_auth(Some(&auth)).as_deref(), Some("my-test.1~a"));
    assert!(!password.is_empty()); // undici sends credentials only with a password
    assert_eq!(proxy.host_str(), Some("127.0.0.1"));
    assert_eq!(proxy.port(), Some(8791));
    assert!(e["NO_PROXY"].split(',').any(|h| h == "127.0.0.1")); // API calls to the gateway never go through the proxy
    assert_eq!(e["NODE_EXTRA_CA_CERTS"], "/ca.pem");
    assert!(!e.contains_key("SSL_CERT_FILE")); // no bundle given
}

#[test]
fn without_a_proxy_only_the_api_is_set() {
    let e = client_env(GW, "s", None, None, None, Existing::default()).unwrap();
    let mut names: Vec<&str> = e.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, ["ANTHROPIC_BASE_URL"]);
}

#[test]
fn session_names_that_break_a_header_are_refused() {
    for bad in ["", "a b", "a\nX-Other: 1", "tab\there", "a:b", "a%41", "a\\b", "a@b", "a/b", "mirage", "-", ".", ".."] {
        assert!(client_env(GW, bad, Some(PROXY), None, None, Existing::default()).is_err(), "{bad:?}");
    }
    assert!(new_session().starts_with("mirage-"));
    assert!(client_env(GW, &new_session(), Some(PROXY), None, None, Existing::default()).is_ok());
}

#[test]
#[cfg(unix)]
fn the_sh_output_evaluates_to_the_same_values() {
    let existing = Existing { headers: Some("X-Proxy-Key: it's\\$x"), no_proxy: None };
    let e = client_env(GW, "s", Some(PROXY), Some("/ca.pem"), Some("/it's $HOME/b\\undle.pem"), existing).unwrap();
    let script = format!("{}\nprintf \"%s|%s\" \"$ANTHROPIC_CUSTOM_HEADERS\" \"$SSL_CERT_FILE\"", render(&e, Format::Sh, "s"));
    let out = mirage_core::os::command("sh").args(["-c", &script]).output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "X-Proxy-Key: it's\\$x|/it's $HOME/b\\undle.pem");
}

/// No CI runner has fish, so this runs only where asked: `cargo test -p mirage-gateway --test
/// gateway_env -- --ignored` with fish on `PATH`, and fails without it.
#[test]
#[ignore = "needs fish on PATH"]
fn the_fish_output_evaluates_to_the_same_values() {
    let e = client_env(GW, "s", Some(PROXY), Some("/ca.pem"), Some("/it's $HOME/b\\undle.pem"), Existing::default()).unwrap();
    let script = format!("{}\nprintf \"%s\" \"$SSL_CERT_FILE\"", render(&e, Format::Fish, "s"));
    let out = mirage_core::os::command("fish").args(["--no-config", "-c", &script]).output().expect("fish on PATH");
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "/it's $HOME/b\\undle.pem");
}

/// Every CI runner (macOS, Linux and Windows) has PowerShell 7, so there a missing `pwsh` fails
/// the test; on a machine without it, it is skipped.
#[test]
fn the_powershell_output_evaluates_to_the_same_values() {
    let existing = Existing { headers: Some("X-Proxy-Key: it's\\$x `n"), no_proxy: None };
    let e = client_env(GW, "s", Some(PROXY), Some("/ca.pem"), Some("C:\\it\u{2019}s $HOME\\b'undle.pem"), existing).unwrap();
    let text = render(&e, Format::PowerShell, "s");
    assert!(text.lines().all(|l| l.starts_with("$env:") || l.starts_with('#')), "{text}");
    // UTF-8 out, so the typographic quote survives Windows' OEM console code page.
    let script = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8\n{text}\n[Console]::Write(\"$env:ANTHROPIC_CUSTOM_HEADERS|$env:SSL_CERT_FILE\")");
    let Ok(out) = mirage_core::os::command("pwsh").args(["-NoProfile", "-NonInteractive", "-Command", &script]).output() else {
        assert!(std::env::var_os("CI").is_none(), "pwsh isn't installed, and every CI runner has it");
        eprintln!("skipped: pwsh isn't installed");
        return;
    };
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "X-Proxy-Key: it's\\$x `n|C:\\it\u{2019}s $HOME\\b'undle.pem");
}

#[test]
fn the_output_hints_how_to_load_it_and_claude_codes_settings() {
    let e = client_env(GW, "t1", None, None, None, Existing::default()).unwrap();
    let sh = render(&e, Format::Sh, "t1");
    assert!(sh.contains(&format!("export ANTHROPIC_BASE_URL={GW}/c/t1\n")), "{sh}");
    assert!(sh.lines().all(|l| l.starts_with("export ") || l.starts_with('#')));
    assert!(sh.ends_with(r#"# Claude Code: claude --settings '{"skipWebFetchPreflight": true}'"#));
    let out: Value = serde_json::from_str(&render(&e, Format::Json, "t1")).unwrap();
    assert_eq!(out["session"], "t1");
    assert_eq!(out["claude_settings"], json!({"skipWebFetchPreflight": true}));
    assert_eq!(out["env"]["ANTHROPIC_BASE_URL"], format!("{GW}/c/t1"));
}

#[test]
fn the_env_format_is_one_variable_per_line_and_nothing_else() {
    let e = client_env(GW, "t1", Some("http://127.0.0.1:8791"), Some("/ca/node.pem"), Some("/ca/bundle.pem"), Existing::default()).unwrap();
    let text = render(&e, Format::Env, "t1");
    let lines: Vec<(&str, &str)> = text.lines().map(|l| l.split_once('=').expect("NAME=value")).collect();
    assert_eq!(lines.len(), e.len());
    for (name, value) in &lines {
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "{name}");
        assert_eq!(e[*name], *value);
    }
    assert!(text.contains(&format!("ANTHROPIC_BASE_URL={GW}/c/t1\n")), "{text}");
    assert!(!text.contains("session=") && !text.contains("claude_settings") && !text.contains('#'), "{text}");
}

#[test]
fn the_claude_home_holds_the_settings_and_keeps_the_users_own() {
    let dir = tempfile::tempdir().unwrap();
    let home = mirage_gateway::clientenv::ensure_claude_home(dir.path()).unwrap();
    let read = || serde_json::from_str::<Value>(&std::fs::read_to_string(home.join("settings.json")).unwrap()).unwrap();
    assert_eq!(read(), claude_settings());
    std::fs::write(home.join("settings.json"), r#"{"model": "haiku", "skipWebFetchPreflight": false}"#).unwrap();
    mirage_gateway::clientenv::ensure_claude_home(dir.path()).unwrap();
    assert_eq!(read(), json!({"model": "haiku", "skipWebFetchPreflight": true}));
}

#[test]
fn existing_custom_headers_are_kept_and_an_old_session_dropped() {
    let existing = Existing { headers: Some("X-Proxy-Key: k\n x-mirage-session : old\nX-Mirage-Session: older\n"), no_proxy: None };
    let e = client_env(GW, "new", None, None, None, existing).unwrap();
    assert_eq!(e["ANTHROPIC_CUSTOM_HEADERS"], "X-Proxy-Key: k");
    // A shell whose only custom header was an old session's gets it cleared, not left set.
    let e = client_env(GW, "new", None, None, None, Existing { headers: Some("X-Mirage-Session: old"), no_proxy: None }).unwrap();
    assert_eq!(e["ANTHROPIC_CUSTOM_HEADERS"], "");
}

#[test]
fn a_connection_url_reads_back_as_its_connection() {
    assert_eq!(connection_url("http://127.0.0.1:8790/", "research"), "http://127.0.0.1:8790/c/research");
    assert_eq!(connection_in_url("http://127.0.0.1:8790/c/research").as_deref(), Some("research"));
    assert_eq!(connection_in_url("http://127.0.0.1:8790/c/research/").as_deref(), Some("research"));
    // A client resolves dot segments before it sends: none of these may name the first segment.
    for none in [
        "http://127.0.0.1:8790",
        "http://127.0.0.1:8790/v1",
        "http://127.0.0.1:8790/c/",
        "http://127.0.0.1:8790/c/a%20b",
        "http://127.0.0.1:8790/c/mirage",
        "http://127.0.0.1:8790/c/x/../victim",
        "http://127.0.0.1:8790/c/./victim",
        "http://127.0.0.1:8790/c/x/y",
    ] {
        assert_eq!(connection_in_url(none), None, "{none}");
    }
}

fn pem(name: &str) -> String {
    format!("-----BEGIN CERTIFICATE-----\n{name}\n-----END CERTIFICATE-----")
}

fn write(dir: &Path, name: &str, text: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p.display().to_string()
}

#[test]
fn the_ca_files_keep_what_the_client_already_trusts() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let mirage = write(d, "MIRAGE.pem", &format!("{}\n", pem("MIRAGE")));
    let corp = write(d, "CORP.pem", &format!("{}\n", pem("CORP")));
    let nodex = write(d, "NODEX.pem", &format!("{}\n", pem("NODEX")));
    let roots = format!("{}\n# comment\n{}\n", pem("ROOT1"), pem("ROOT2"));
    let existing = env(&[("SSL_CERT_FILE", &corp), ("REQUESTS_CA_BUNDLE", &corp), ("NODE_EXTRA_CA_CERTS", &nodex), ("CURL_CA_BUNDLE", "/missing.pem")]);
    let out = d.join("out");
    let (bundle, node) = ca_files(Path::new(&mirage), &roots, &out, &existing).unwrap();
    let expected: Vec<String> = ["ROOT1", "ROOT2", "CORP", "NODEX", "MIRAGE"].iter().map(|n| pem(n)).collect();
    assert_eq!(std::fs::read_to_string(&bundle).unwrap(), expected.join("\n") + "\n");
    assert_eq!(std::fs::read_to_string(&node).unwrap(), format!("{}\n{}\n", pem("NODEX"), pem("MIRAGE")));
    assert_eq!(ca_files(Path::new(&mirage), &roots, &out, &existing).unwrap(), (bundle.clone(), node));
    let other = write(d, "OTHER.pem", &format!("{}\n", pem("OTHER")));
    let (other_bundle, _) = ca_files(Path::new(&other), &roots, &out, &existing).unwrap();
    assert_ne!(other_bundle, bundle); // another gateway's CA gets its own file
}

#[test]
fn running_env_again_in_a_set_up_shell_gives_the_same_files() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let roots = format!("{}\n", pem("ROOT"));
    let mirage = write(d, "MIRAGE.pem", &format!("{}\n", pem("MIRAGE")));
    let out = d.join("out");
    let first = ca_files(Path::new(&mirage), &roots, &out, &HashMap::new()).unwrap();
    let e = client_env(GW, "s", Some(PROXY), Some(&first.1.display().to_string()), Some(&first.0.display().to_string()), Existing::default()).unwrap();
    let shell: HashMap<String, String> = e.into_iter().collect();
    let again = ca_files(Path::new(&mirage), &roots, &out, &shell).unwrap();
    assert_eq!(again, first);
}

#[test]
fn the_public_roots_are_mozillas_in_pem() {
    let roots = mirage_gateway::clientenv::public_roots();
    assert!(roots.matches("-----BEGIN CERTIFICATE-----").count() > 100);
    assert!(reqwest::Certificate::from_pem_bundle(roots.as_bytes()).unwrap().len() > 100);
}

#[test]
fn a_relative_mirage_home_gives_absolute_paths() {
    let home = mirage_home(&env(&[("MIRAGE_HOME", "rel")]));
    assert!(home.is_absolute());
    assert_eq!(home, resolve(&std::env::current_dir().unwrap()).join("rel"));
    assert_eq!(mirage_home(&env(&[("HOME", "/h")])), resolve(Path::new("/h/.mirage")));
}

#[test]
fn only_loopback_hosts_are_loopback() {
    for (host, loopback) in [(Some("127.0.0.1"), true), (Some("127.0.0.2"), true), (Some("localhost."), true), (Some("::1"), true), (Some("gw.lan"), false), (Some("10.0.0.2"), false), (None, false)] {
        assert_eq!(is_loopback(host), loopback, "{host:?}");
    }
}

#[test]
fn existing_proxy_exclusions_are_kept_in_both_spellings() {
    let existing = Existing { headers: None, no_proxy: Some("internal.corp, localhost") };
    let e = client_env("http://gw.lan:8790", "s", Some(PROXY), None, None, existing).unwrap();
    assert_eq!(e["NO_PROXY"], "gw.lan,127.0.0.1,localhost,::1,internal.corp");
    assert_eq!(e["no_proxy"], e["NO_PROXY"]);
    assert_eq!(e["https_proxy"], e["HTTPS_PROXY"]);
    assert_eq!(e["http_proxy"], e["HTTP_PROXY"]);
    let proxy = urlsplit(&e["HTTPS_PROXY"], "").unwrap();
    assert_eq!(proxy.netloc, "s:x@127.0.0.1:8791");
}

#[test]
fn serve_upstream_follows_the_shell() {
    assert_eq!(default_upstream(&env(&[]), 8790), API_URL);
    // The shell's credentials are for its base URL; a proxy token sent to the API is a 401.
    assert_eq!(default_upstream(&env(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:8317/")]), 8790), "http://127.0.0.1:8317");
    // A shell already pointed at the gateway would loop.
    assert_eq!(default_upstream(&env(&[("ANTHROPIC_BASE_URL", "http://localhost:8790")]), 8790), API_URL);
}

#[test]
fn the_token_file_is_made_once_and_private() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let none = env(&[]);
    assert_eq!(load_token(home, &none, false).unwrap(), None);
    let token = load_token(home, &none, true).unwrap().unwrap();
    assert!(token.len() >= 32);
    assert_eq!(load_token(home, &none, false).unwrap().as_deref(), Some(token.as_str()));
    assert_eq!(load_token(home, &none, true).unwrap().as_deref(), Some(token.as_str()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(token_path(home)).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(load_token(home, &env(&[("MIRAGE_TOKEN", "from-env")]), false).unwrap().as_deref(), Some("from-env"));
}

#[test]
fn an_empty_token_is_never_used() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    std::fs::write(token_path(home), "").unwrap();
    assert_eq!(load_token(home, &env(&[]), false).unwrap(), None);
    let token = load_token(home, &env(&[]), true).unwrap().unwrap();
    assert_eq!(load_token(home, &env(&[]), false).unwrap(), Some(token)); // the empty file was repaired, not left behind
    assert!(matches!(Gateway::new(&GatewayConfig::new("", home, home)), Err(StartError::NoToken)));
}

#[test]
fn a_blank_token_variable_is_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(load_token(tmp.path(), &env(&[("MIRAGE_TOKEN", "  ")]), false).unwrap(), None);
}

#[test]
fn a_token_file_that_cant_be_read_is_an_error_not_a_missing_token() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(mirage_gateway::home::token_path(tmp.path()), b"\xff\xfe").unwrap(); // read by no one, whoever runs the test
    for create in [false, true] {
        assert_eq!(load_token(tmp.path(), &env(&[]), create).unwrap_err().kind(), std::io::ErrorKind::InvalidData, "create: {create}");
    }
}

#[test]
fn mirages_own_ca_is_never_left_out_of_a_clients_files() {
    let tmp = tempfile::tempdir().unwrap();
    let (gone, empty, out) = (tmp.path().join("gone.pem"), tmp.path().join("empty.pem"), tmp.path().join("out"));
    std::fs::write(&empty, "no certificate here").unwrap();
    for (ca, kind) in [(&gone, std::io::ErrorKind::NotFound), (&empty, std::io::ErrorKind::InvalidData)] {
        let refused = ca_files(ca, "", &out, &HashMap::new()).unwrap_err();
        assert_eq!(refused.kind(), kind);
        assert!(refused.to_string().contains(&ca.display().to_string()), "{refused}");
    }
    assert!(!out.exists(), "and no file is written without it");
}
