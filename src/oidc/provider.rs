//! Confidential OpenID Connect client. Discovery is lazy so local sign-in
//! remains available when the provider is down.
use super::state::{FLOW_TTL, Flow, Pending, TICKET_TTL};
use anyhow::{Context, Result, ensure};
use openidconnect::{
    AccessTokenHash, AuthType, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IssuerUrl, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, RedirectUrl, TokenResponse,
    core::{CoreAuthenticationFlow, CoreClient, CoreClientAuthMethod, CoreProviderMetadata},
};
use std::{
    io,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use url::{Host, Url};

type Fetch = Pin<Box<dyn Future<Output = io::Result<HttpResponse>> + Send>>;

pub(super) type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

pub(crate) struct Provider {
    pub issuer: String,
    pub label: String,
    pub(super) origin: String,
    pub(super) flows: Pending<Flow>,
    pub(super) tickets: Pending<String>,
    client_id: ClientId,
    client_secret: ClientSecret,
    redirect_uri: RedirectUrl,
    http: reqwest::Client,
    client: Mutex<Option<(Instant, Arc<Client>)>>,
    requests: Semaphore,
}

fn permitted(url: &Url, allow_local: bool) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.has_host()
        && match url.scheme() {
            "https" => true,
            "http" if allow_local => match url.host() {
                Some(Host::Domain("localhost")) => true,
                Some(Host::Ipv4(ip)) => ip.is_loopback(),
                Some(Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            },
            _ => false,
        }
}

impl Provider {
    pub(crate) fn from_env() -> Result<Option<Self>> {
        Self::configure(|name| {
            let Some(value) = std::env::var_os(name) else {
                return Ok(String::new());
            };
            value
                .into_string()
                .map_err(|_| anyhow::anyhow!("{name} 必须是 UTF-8 文本"))
        })
    }

    fn configure(get: impl Fn(&str) -> Result<String>) -> Result<Option<Self>> {
        let issuer = get("GATEPINE_OIDC_ISSUER")?;
        let client_id = get("GATEPINE_OIDC_CLIENT_ID")?;
        let secret = get("GATEPINE_OIDC_CLIENT_SECRET")?;
        let redirect = get("GATEPINE_OIDC_REDIRECT_URI")?;
        let values = [&issuer, &client_id, &secret, &redirect];
        if values.iter().all(|s| s.is_empty()) {
            return Ok(None);
        }
        ensure!(
            values
                .iter()
                .all(|s| !s.trim().is_empty() && !s.contains(char::is_control)),
            "请完整配置 GATEPINE_OIDC_ISSUER、GATEPINE_OIDC_CLIENT_ID、GATEPINE_OIDC_CLIENT_SECRET 和 GATEPINE_OIDC_REDIRECT_URI"
        );
        let label = get("GATEPINE_OIDC_LABEL")?;
        let label = if label.trim().is_empty() {
            "企业登录".to_owned()
        } else {
            label.trim().to_owned()
        };
        ensure!(
            label.chars().count() <= 64 && !label.contains(char::is_control),
            "GATEPINE_OIDC_LABEL 无效"
        );

        let issuer_url = Url::parse(&issuer).context("GATEPINE_OIDC_ISSUER 无效")?;
        ensure!(
            permitted(&issuer_url, true) && issuer_url.query().is_none() && issuer == issuer.trim(),
            "GATEPINE_OIDC_ISSUER 需要 HTTPS 或本机 HTTP，且不能包含凭据、查询或片段"
        );
        let uri = RedirectUrl::new(redirect.clone()).context("GATEPINE_OIDC_REDIRECT_URI 无效")?;
        let origin = uri.url().origin().ascii_serialization();
        ensure!(
            permitted(uri.url(), true) && redirect == format!("{origin}/admin/v1/oidc/callback"),
            "GATEPINE_OIDC_REDIRECT_URI 需要 HTTPS 或本机 HTTP，路径必须为 /admin/v1/oidc/callback"
        );
        Ok(Some(Self {
            issuer,
            label,
            origin,
            flows: Pending::new(FLOW_TTL),
            tickets: Pending::new(TICKET_TTL),
            client_id: ClientId::new(client_id),
            client_secret: ClientSecret::new(secret),
            redirect_uri: uri,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(8))
                .build()?,
            client: Mutex::default(),
            requests: Semaphore::new(8),
        }))
    }

    #[cfg(test)]
    pub(crate) fn fixture(issuer: &str) -> Self {
        Self::configure(|name| {
            Ok(match name {
                "GATEPINE_OIDC_ISSUER" => issuer,
                "GATEPINE_OIDC_CLIENT_ID" => "gatepine-test",
                "GATEPINE_OIDC_CLIENT_SECRET" => "fixture",
                "GATEPINE_OIDC_REDIRECT_URI" => "https://gateway.example/admin/v1/oidc/callback",
                _ => "",
            }
            .to_owned())
        })
        .unwrap()
        .unwrap()
    }

    fn transport(&self) -> impl Fn(HttpRequest) -> Fetch + use<> {
        let http = self.http.clone();
        let allow_local = self.issuer.starts_with("http://");
        move |req| Box::pin(Self::fetch(http.clone(), allow_local, req))
    }

    // Check each URL before sending, including the JWKS URI embedded in
    // discovery. Bound the size even if Content-Length is missing.
    async fn fetch(
        http: reqwest::Client,
        allow_local: bool,
        request: HttpRequest,
    ) -> io::Result<HttpResponse> {
        const LIMIT: usize = 1024 * 1024;
        let fail = |_| io::Error::other("OIDC request failed");
        let request = reqwest::Request::try_from(request).map_err(fail)?;
        if !permitted(request.url(), allow_local) {
            return Err(io::Error::other("invalid OIDC URL"));
        }
        let mut response = http.execute(request).await.map_err(fail)?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|len| len > LIMIT as u64)
        {
            return Err(io::Error::other("invalid OIDC response"));
        }
        let mut body = Vec::new();
        while let Some(bytes) = response.chunk().await.map_err(fail)? {
            if bytes.len() > LIMIT - body.len() {
                return Err(io::Error::other("oversized OIDC response"));
            }
            body.extend_from_slice(&bytes);
        }
        let mut out = HttpResponse::new(body);
        *out.status_mut() = response.status();
        *out.headers_mut() = std::mem::take(response.headers_mut());
        Ok(out)
    }

    async fn discover(&self) -> Option<Arc<Client>> {
        let mut cache = self.client.lock().await;
        if let Some((until, client)) = cache.as_ref()
            && *until > Instant::now()
        {
            return Some(client.clone());
        }
        let metadata = CoreProviderMetadata::discover_async(
            IssuerUrl::new(self.issuer.clone()).ok()?,
            &self.transport(),
        )
        .await
        .ok()?;
        let allow_local = self.issuer.starts_with("http://");
        if !permitted(metadata.authorization_endpoint().url(), allow_local)
            || !permitted(metadata.token_endpoint()?.url(), allow_local)
        {
            return None;
        }
        let auth_type = match metadata.token_endpoint_auth_methods_supported() {
            None => AuthType::BasicAuth,
            Some(methods) if methods.contains(&CoreClientAuthMethod::ClientSecretBasic) => {
                AuthType::BasicAuth
            }
            Some(methods) if methods.contains(&CoreClientAuthMethod::ClientSecretPost) => {
                AuthType::RequestBody
            }
            _ => return None,
        };
        let client = Arc::new(
            CoreClient::from_provider_metadata(
                metadata,
                self.client_id.clone(),
                Some(self.client_secret.clone()),
            )
            .set_auth_type(auth_type)
            .set_redirect_uri(self.redirect_uri.clone()),
        );
        *cache = Some((Instant::now() + FLOW_TTL, client.clone()));
        Some(client)
    }

    pub(super) async fn start(&self) -> Option<(Url, String)> {
        let _permit = self.requests.try_acquire().ok()?;
        // The discovery lock also covers both remote calls. Bound waiting
        // behind a slow or unavailable provider, including the lock wait.
        let client = tokio::time::timeout(Duration::from_secs(16), self.discover())
            .await
            .ok()??;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge)
            .url();
        let key = self.flows.insert(Flow {
            client,
            state,
            nonce,
            verifier,
        })?;
        Some((url, key))
    }

    pub(super) async fn verify(&self, flow: Flow, code: String) -> Option<String> {
        let _permit = self.requests.try_acquire().ok()?;
        let response = flow
            .client
            .exchange_code(AuthorizationCode::new(code))
            .ok()?
            .set_pkce_verifier(flow.verifier)
            .request_async(&self.transport())
            .await
            .ok()?;
        let token = response.id_token()?;
        let verifier = flow.client.id_token_verifier();
        let claims = token.claims(&verifier, &flow.nonce).ok()?;
        if (claims.audiences().len() > 1 && claims.authorized_party().is_none())
            || claims
                .authorized_party()
                .is_some_and(|id| id != &self.client_id)
            || claims.issue_time() > chrono::Utc::now() + chrono::Duration::seconds(60)
        {
            return None;
        }
        if let Some(expected) = claims.access_token_hash() {
            let hash = AccessTokenHash::from_token(
                response.access_token(),
                token.signing_alg().ok()?,
                token.signing_key(&verifier).ok()?,
            )
            .ok()?;
            if hash != *expected {
                return None;
            }
        }
        let sub = claims.subject().as_str();
        if sub.is_empty()
            || sub.len() > 255
            || sub != sub.trim()
            || !sub.is_ascii()
            || sub.contains(char::is_control)
        {
            return None;
        }
        self.tickets.insert(sub.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_complete_configuration_and_exact_callback() {
        assert!(
            Provider::configure(|_| Ok(String::new()))
                .unwrap()
                .is_none()
        );
        let configured = |redirect: &str| {
            Provider::configure(|name| {
                Ok(match name {
                    "GATEPINE_OIDC_ISSUER" => "https://login.example/realm",
                    "GATEPINE_OIDC_CLIENT_ID" => "site",
                    "GATEPINE_OIDC_CLIENT_SECRET" => "fixture",
                    "GATEPINE_OIDC_REDIRECT_URI" => redirect,
                    _ => "",
                }
                .to_owned())
            })
        };
        for redirect in [
            "",
            "https://host/ui",
            "http://host/admin/v1/oidc/callback",
            "https://foo@host/admin/v1/oidc/callback",
            "https://host/admin/v1/oidc/callback?redirect=abc",
            "https://host/admin/v1/oidc/callback#oidc",
            "https://host/other/../admin/v1/oidc/callback",
        ] {
            assert!(configured(redirect).is_err());
        }
        let config = configured("https://host/admin/v1/oidc/callback")
            .unwrap()
            .unwrap();
        assert_eq!(config.origin, "https://host");
        assert_eq!(config.label, "企业登录");
    }

    #[test]
    fn no_cleartext_discovery_or_token_endpoint_except_local_development() {
        for raw in ["http://localhost:4888", "http://127.0.0.1", "http://[::1]"] {
            let url = Url::parse(raw).unwrap();
            assert!(!permitted(&url, false));
            assert!(permitted(&url, true));
        }
        for raw in [
            "http://localhost.example",
            "http://10.0.0.1",
            "ftp://localhost",
            "https://a:b@host",
        ] {
            assert!(!permitted(&Url::parse(raw).unwrap(), true));
        }
    }
}
