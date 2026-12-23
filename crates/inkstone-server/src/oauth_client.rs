use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::Url;
use serde::{Deserialize, Serialize};

const MAX_DOCUMENT_BYTES: usize = 32 * 1024;
const MAX_CACHED: usize = 256;
const CACHE_TTL: Duration = Duration::from_secs(600);
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientDocument {
    pub client_id: String,
    #[serde(default)]
    pub client_name: Option<String>,
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ClientCache(Arc<Mutex<HashMap<String, (Instant, ClientDocument)>>>);

impl ClientCache {
    fn get(&self, client_id: &str) -> Option<ClientDocument> {
        let cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(client_id)
            .filter(|(stored, _)| stored.elapsed() < CACHE_TTL)
            .map(|(_, document)| document.clone())
    }

    pub fn insert(&self, document: ClientDocument) {
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert(document.client_id.clone(), (Instant::now(), document));
    }

    pub async fn fetch(&self, client_id: &str) -> Result<ClientDocument, String> {
        if let Some(document) = self.get(client_id) {
            return Ok(document);
        }
        let document = tokio::time::timeout(TIMEOUT, download(client_id))
            .await
            .map_err(|_| "Client metadata request timed out".to_string())??;
        self.insert(document.clone());
        Ok(document)
    }
}

async fn download(client_id: &str) -> Result<ClientDocument, String> {
    let url = Url::parse(client_id).map_err(|_| "client_id must be an HTTPS URL")?;
    if url.scheme() != "https"
        || url.as_str() != client_id
        || url.path() == "/"
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || client_id.len() > 2048
    {
        return Err("client_id must be a canonical HTTPS URL with a path".into());
    }
    let host = url.host_str().ok_or("client_id has no host")?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((bare, port))
        .await
        .map_err(|_| "client_id host does not resolve")?
        .collect();
    if addresses.is_empty() || !addresses.iter().all(|a| is_public(a.ip())) {
        return Err("client_id host is not a public address".into());
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| "Could not fetch client metadata")?;
    let mut response = client
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|_| "Could not fetch client metadata")?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("Client metadata URL did not answer 200".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read client metadata")?
    {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_DOCUMENT_BYTES {
            return Err("Client metadata is too large".into());
        }
    }
    let document: ClientDocument =
        serde_json::from_slice(&body).map_err(|_| "Client metadata is not valid")?;
    validate(client_id, document)
}

fn validate(client_id: &str, document: ClientDocument) -> Result<ClientDocument, String> {
    if document.client_id != client_id {
        return Err("Client metadata client_id does not match its URL".into());
    }
    let public = document
        .token_endpoint_auth_method
        .as_deref()
        .is_none_or(|method| method == "none")
        || document
            .token_endpoint_auth_methods_supported
            .iter()
            .any(|method| method == "none");
    if !public {
        return Err("Only public clients are supported".into());
    }
    Ok(document)
}

pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_public_v4(v4),
            None => is_public_v6(ip),
        },
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19)))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    (a & 0xe000) == 0x2000 && a != 0x2002 && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
}

fn loopback_without_port(uri: &str) -> Option<Url> {
    let mut url = Url::parse(uri).ok()?;
    let loopback = url.scheme() == "http"
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !loopback {
        return None;
    }
    url.set_port(None).ok()?;
    Some(url)
}

pub fn redirect_allowed(document: &ClientDocument, redirect: &str) -> bool {
    let Ok(url) = Url::parse(redirect) else {
        return false;
    };
    let loopback = loopback_without_port(redirect);
    if url.fragment().is_some() || (url.scheme() != "https" && loopback.is_none()) {
        return false;
    }
    document.redirect_uris.iter().any(|registered| {
        registered == redirect
            || (loopback.is_some() && loopback_without_port(registered) == loopback)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(redirects: &[&str]) -> ClientDocument {
        ClientDocument {
            client_id: "https://client.example/id.json".into(),
            client_name: None,
            redirect_uris: redirects.iter().map(|r| r.to_string()).collect(),
            token_endpoint_auth_method: None,
            token_endpoint_auth_methods_supported: Vec::new(),
        }
    }

    #[test]
    fn only_public_addresses_are_fetchable() {
        for blocked in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "2001:db8::1",
        ] {
            assert!(!is_public(blocked.parse().unwrap()), "{blocked}");
        }
        for allowed in ["1.1.1.1", "160.79.104.10", "2606:4700:4700::1111"] {
            assert!(is_public(allowed.parse().unwrap()), "{allowed}");
        }
    }

    #[tokio::test]
    async fn unsafe_client_ids_are_never_fetched() {
        for client_id in [
            "http://client.example/id.json",
            "https://client.example/",
            "https://client.example/a/../id.json",
            "https://user@client.example/id.json",
            "https://client.example/id.json#x",
            "https://127.0.0.1/id.json",
            "https://[::1]/id.json",
            "https://localhost/id.json",
            "https://169.254.169.254/latest/meta-data",
            "https://2130706433/id.json",
        ] {
            assert!(
                ClientCache::default().fetch(client_id).await.is_err(),
                "{client_id}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "needs the network"]
    async fn real_client_documents_are_accepted() {
        for (client_id, redirect) in [
            (
                "https://claude.ai/oauth/mcp-oauth-client-metadata",
                "https://claude.ai/api/mcp/auth_callback",
            ),
            (
                "https://claude.ai/oauth/claude-code-client-metadata",
                "http://localhost:4321/callback",
            ),
            (
                "https://chatgpt.com/oauth/client.json",
                "https://chatgpt.com/connector_platform_oauth_redirect",
            ),
        ] {
            let document = ClientCache::default().fetch(client_id).await;
            let document = document.unwrap_or_else(|error| panic!("{client_id}: {error}"));
            assert!(redirect_allowed(&document, redirect), "{document:?}");
        }
    }

    #[test]
    fn redirects_match_exactly_except_loopback_ports() {
        let client = document(&[
            "https://claude.ai/api/mcp/auth_callback",
            "http://localhost/callback",
            "http://127.0.0.1/callback",
        ]);
        for ok in [
            "https://claude.ai/api/mcp/auth_callback",
            "http://localhost:53121/callback",
            "http://127.0.0.1:8/callback",
        ] {
            assert!(redirect_allowed(&client, ok), "{ok}");
        }
        for bad in [
            "https://claude.ai:444/api/mcp/auth_callback",
            "https://claude.ai/api/mcp/auth_callback/",
            "https://claude.ai/api/mcp/auth_callback?x=1",
            "http://localhost:1/other",
            "http://localhost.evil.example/callback",
            "http://[::1]/callback",
        ] {
            assert!(!redirect_allowed(&client, bad), "{bad}");
        }
    }

    #[test]
    fn documents_must_name_themselves_and_be_public_clients() {
        let id = "https://client.example/id.json";
        assert!(validate(id, document(&[])).is_ok());
        assert!(validate("https://other.example/id.json", document(&[])).is_err());
        let mut secret = document(&[]);
        secret.token_endpoint_auth_method = Some("private_key_jwt".into());
        assert!(validate(id, secret.clone()).is_err());
        secret.token_endpoint_auth_methods_supported = vec!["none".into()];
        assert!(validate(id, secret).is_ok());
    }
}
