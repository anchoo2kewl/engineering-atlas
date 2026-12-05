use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use url::Url;

use crate::{Shared, model::hash, now};

pub fn random() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("OS entropy");
    URL_SAFE_NO_PAD.encode(bytes)
}

pub struct Auth {
    pub origin: String,
    pub issuer: String,
    client_id: String,
    secret: String,
    directory: String,
    directory_token: String,
    domain: String,
    member_group: String,
    admin_group: String,
    avatar_origin: String,
    client: reqwest::Client,
    logins: Mutex<HashMap<String, Login>>,
    roster: Mutex<Option<(Instant, Vec<Member>)>>,
}

struct Login {
    nonce: String,
    verifier: String,
    expires: u64,
    next: String,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
}

#[derive(Deserialize, Clone)]
pub struct Claims {
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    pub nonce: String,
    pub active: bool,
    pub aud: serde_json::Value,
    pub azp: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Member {
    pub uid: String,
    pub email: String,
    pub name: String,
    pub picture: String,
    pub admin: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Session {
    pub issuer: String,
    pub subject: String,
    pub uid: String,
    pub email: String,
    pub expires: u64,
    pub csrf: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ApiToken {
    pub id: String,
    pub created_at: u64,
    pub session: Session,
}

#[derive(Clone)]
pub struct Viewer {
    pub member: Member,
    pub session: Session,
    pub bearer: bool,
}

#[derive(Deserialize)]
struct DirectoryPage {
    results: Vec<DirectoryRow>,
    pagination: Pagination,
}
#[derive(Deserialize)]
struct Pagination {
    total_pages: usize,
}
#[derive(Deserialize)]
struct DirectoryRow {
    uid: String,
    email: String,
    name: String,
    is_active: bool,
    #[serde(rename = "type")]
    kind: String,
    groups: Vec<String>,
    #[serde(default)]
    attributes: serde_json::Map<String, serde_json::Value>,
}

impl Auth {
    pub fn from_env() -> Result<Option<Arc<Self>>> {
        let Ok(issuer) = std::env::var("ATLAS_OIDC_ISSUER") else {
            return Ok(None);
        };
        let get = |key: &str| std::env::var(key).with_context(|| format!("missing {key}"));
        let origin = get("ATLAS_ORIGIN")?;
        ensure!(
            https(&origin)? && Url::parse(&origin)?.path() == "/" && !origin.ends_with('/'),
            "ATLAS_ORIGIN must be an HTTPS origin without trailing slash"
        );
        ensure!(https(&issuer)?, "issuer must use HTTPS");
        let directory = get("ATLAS_DIRECTORY_URL")?;
        ensure!(https(&directory)?, "directory must use HTTPS");
        Ok(Some(Arc::new(Self {
            origin,
            issuer,
            client_id: get("ATLAS_OIDC_CLIENT_ID")?,
            secret: std::fs::read_to_string(get("ATLAS_OIDC_SECRET_FILE")?)?
                .trim()
                .into(),
            directory,
            directory_token: std::fs::read_to_string(get("ATLAS_DIRECTORY_TOKEN_FILE")?)?
                .trim()
                .into(),
            domain: get("ATLAS_COMPANY_DOMAIN")?.to_lowercase(),
            member_group: get("ATLAS_MEMBER_GROUP")?,
            admin_group: get("ATLAS_ADMIN_GROUP")?,
            avatar_origin: get("ATLAS_AVATAR_ORIGIN")?,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(15))
                .build()?,
            logins: Mutex::new(HashMap::new()),
            roster: Mutex::new(None),
        })))
    }

    async fn discovery(&self) -> Result<Discovery> {
        let d: Discovery = self
            .client
            .get(format!(
                "{}/.well-known/openid-configuration",
                self.issuer.trim_end_matches('/')
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(d.issuer == self.issuer, "issuer mismatch");
        for endpoint in [&d.authorization_endpoint, &d.token_endpoint, &d.jwks_uri] {
            ensure!(https(endpoint)?, "unsafe provider endpoint");
        }
        Ok(d)
    }

    pub async fn members(&self) -> Result<Vec<Member>> {
        let cache = self.roster.lock().await;
        if let Some((at, rows)) = &*cache
            && at.elapsed() < Duration::from_secs(60)
        {
            return Ok(rows.clone());
        }
        bail!("fresh company directory is unavailable")
    }

    pub async fn refresh(&self) -> Result<()> {
        // An expired roster is never used after a failed refresh.
        let page: DirectoryPage = self
            .client
            .get(&self.directory)
            .bearer_auth(&self.directory_token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let rows = self.directory_members(page)?;
        *self.roster.lock().await = Some((Instant::now(), rows));
        Ok(())
    }
    fn directory_members(&self, page: DirectoryPage) -> Result<Vec<Member>> {
        ensure!(
            page.pagination.total_pages == 1,
            "directory pagination requires a complete export"
        );
        let mut rows: Vec<Member> = Vec::new();
        for row in page.results {
            let email = row.email.trim().to_lowercase();
            if !row.is_active
                || !matches!(row.kind.as_str(), "internal" | "external")
                || !company_email(&email, &self.domain)
                || !row.groups.contains(&self.member_group)
            {
                continue;
            }
            ensure!(
                !row.uid.is_empty() && !rows.iter().any(|r| r.email == email || r.uid == row.uid),
                "duplicate directory identity"
            );
            rows.push(Member {
                uid: row.uid,
                email,
                name: row.name,
                picture: avatar(
                    row.attributes
                        .get("avatar")
                        .and_then(|v| v.as_str())
                        .unwrap_or(""),
                    &self.avatar_origin,
                ),
                admin: row.groups.contains(&self.admin_group),
            });
        }
        Ok(rows)
    }
}

fn https(value: &str) -> Result<bool> {
    let u = Url::parse(value)?;
    Ok(u.scheme() == "https"
        && u.host_str().is_some()
        && u.username().is_empty()
        && u.password().is_none()
        && u.fragment().is_none())
}

pub fn avatar(value: &str, origin: &str) -> String {
    let Ok(url) = Url::parse(value) else {
        return String::new();
    };
    let Some(file) = url
        .path()
        .strip_prefix("/avatars/")
        .and_then(|p| p.strip_suffix(".png"))
    else {
        return String::new();
    };
    if url.origin().ascii_serialization() == origin
        && url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && file.len() == 64
        && file.bytes().all(|b| b.is_ascii_hexdigit())
    {
        value.into()
    } else {
        String::new()
    }
}

pub fn company_email(email: &str, domain: &str) -> bool {
    email.split_once('@').is_some_and(|(local, d)| {
        !local.is_empty()
            && d == domain
            && !email.chars().any(|c| c.is_control() || c.is_whitespace())
    })
}

pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|s| s.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.into())
}

fn set_cookie(name: &str, value: &str, seconds: u64) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "__Host-atlas-{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={seconds}"
    ))
    .expect("URL-safe cookie")
}

#[derive(Deserialize)]
pub struct LoginRequest {
    next: Option<String>,
}

pub fn safe_next(value: &str) -> String {
    if value.len() <= 2048
        && (value == "/workspace" || value.starts_with("/workspace?"))
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
    {
        value.into()
    } else {
        "/workspace".into()
    }
}

pub async fn login(State(state): State<Shared>, Query(q): Query<LoginRequest>) -> Response {
    let Some(auth) = &state.auth else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Company sign-in is not configured",
        )
            .into_response();
    };
    let result: Result<Response> = async {
        let discovery = auth.discovery().await?;
        let state_id = random();
        let nonce = random();
        let verifier = random();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = Url::parse(&discovery.authorization_endpoint)?;
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", &auth.client_id),
            ("redirect_uri", &format!("{}/auth/callback", auth.origin)),
            ("scope", "openid email profile groups"),
            ("state", &state_id),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        let mut pending = auth.logins.lock().await;
        pending.retain(|_, p| p.expires > now());
        if pending.len() >= 1000 {
            let oldest = pending
                .iter()
                .min_by_key(|(_, p)| p.expires)
                .map(|(id, _)| id.clone());
            if let Some(id) = oldest {
                pending.remove(&id);
            }
        }
        pending.insert(
            hash(state_id.as_bytes()),
            Login {
                nonce,
                verifier,
                expires: now() + 600,
                next: safe_next(q.next.as_deref().unwrap_or("/workspace")),
            },
        );
        let mut response = Redirect::to(url.as_str()).into_response();
        response
            .headers_mut()
            .insert(header::SET_COOKIE, set_cookie("login", &state_id, 600));
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|e| {
        eprintln!("sign-in unavailable: {e:#}");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Sign-in is temporarily unavailable",
        )
            .into_response()
    })
}

#[derive(Deserialize)]
pub struct Callback {
    code: String,
    state: String,
}

pub async fn callback(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let result: Result<Response> = async {
        let auth = state.auth.as_ref().context("SSO unavailable")?;
        ensure!(
            cookie(&headers, "__Host-atlas-login").as_deref() == Some(&q.state),
            "login cookie mismatch"
        );
        let pending = auth
            .logins
            .lock()
            .await
            .remove(&hash(q.state.as_bytes()))
            .context("unknown login state")?;
        ensure!(pending.expires > now(), "login expired");
        let d = auth.discovery().await?;
        #[derive(Deserialize)]
        struct Tokens {
            id_token: String,
        }
        let token: Tokens = auth
            .client
            .post(&d.token_endpoint)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", &q.code),
                ("client_id", &auth.client_id),
                ("client_secret", &auth.secret),
                ("redirect_uri", &format!("{}/auth/callback", auth.origin)),
                ("code_verifier", &pending.verifier),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let keys: JwkSet = auth
            .client
            .get(&d.jwks_uri)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let header = decode_header(&token.id_token)?;
        ensure!(
            header.alg == Algorithm::RS256,
            "unsupported signing algorithm"
        );
        let key = keys
            .find(header.kid.as_deref().context("missing signing key id")?)
            .context("unknown signing key")?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&auth.issuer]);
        validation.set_audience(&[&auth.client_id]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub", "iat"]);
        validation.validate_nbf = true;
        validation.leeway = 15;
        let claims =
            decode::<Claims>(&token.id_token, &DecodingKey::from_jwk(key)?, &validation)?.claims;
        ensure!(
            claims.active
                && claims.email_verified
                && claims.nonce == pending.nonce
                && !claims.sub.is_empty(),
            "identity verification failed"
        );
        if claims.aud.as_array().is_some_and(|a| a.len() > 1) || claims.azp.is_some() {
            ensure!(
                claims.azp.as_deref() == Some(&auth.client_id),
                "authorized party mismatch"
            );
        }
        let email = claims.email.to_lowercase();
        ensure!(
            company_email(&email, &auth.domain),
            "company account required"
        );
        let member = auth
            .members()
            .await?
            .into_iter()
            .find(|m| m.email == email)
            .context("membership required")?;
        let binding_key = format!("binding:{}:{}", auth.issuer, claims.sub);
        let binding = (member.uid.clone(), member.email.clone());
        if let Some(existing) = state.store.get::<(String, String)>(&binding_key)? {
            ensure!(existing.0 == binding.0, "identity binding changed");
        }
        state.store.put(&binding_key, &binding)?;
        let session = Session {
            issuer: auth.issuer.clone(),
            subject: claims.sub,
            uid: member.uid,
            email,
            expires: now() + 43200,
            csrf: random(),
        };
        let raw = random();
        state
            .store
            .put(&format!("session:{}", hash(raw.as_bytes())), &session)?;
        let mut response = Redirect::to(&pending.next).into_response();
        response
            .headers_mut()
            .append(header::SET_COOKIE, set_cookie("session", &raw, 43200));
        response
            .headers_mut()
            .append(header::SET_COOKIE, set_cookie("login", "", 0));
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|_| {
        (
            StatusCode::FORBIDDEN,
            "Sign-in refused. Use an active company member account.",
        )
            .into_response()
    })
}

async fn viewer(state: &Shared, headers: &HeaderMap) -> Result<Viewer> {
    let auth = state.auth.as_ref().context("SSO unavailable")?;
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let raw = bearer
        .map(String::from)
        .or_else(|| cookie(headers, "__Host-atlas-session"))
        .context("sign-in required")?;
    let prefix = if bearer.is_some() { "token" } else { "session" };
    let key = format!("{prefix}:{}", hash(raw.as_bytes()));
    let session: Session = if bearer.is_some() {
        state
            .store
            .get::<ApiToken>(&key)?
            .context("invalid token")?
            .session
    } else {
        state.store.get(&key)?.context("invalid session")?
    };
    ensure!(
        session.expires > now() && session.issuer == auth.issuer,
        "session expired"
    );
    let member = auth
        .members()
        .await?
        .into_iter()
        .find(|m| m.email == session.email && m.uid == session.uid)
        .context("membership removed")?;
    Ok(Viewer {
        member,
        session,
        bearer: bearer.is_some(),
    })
}

pub async fn require(State(state): State<Shared>, mut request: Request, next: Next) -> Response {
    match viewer(&state, request.headers()).await {
        Ok(v) => {
            if let Some(expected) = request
                .headers()
                .get("x-atlas-revision")
                .and_then(|h| h.to_str().ok())
            {
                let active = state
                    .dataset
                    .read()
                    .ok()
                    .and_then(|d| d.as_ref().map(|d| d.revision.clone()));
                if active.as_deref() != Some(expected) {
                    return (
                        StatusCode::CONFLICT,
                        "The active baseline changed. Reload the workspace before continuing.",
                    )
                        .into_response();
                }
            }
            let read_only_mcp =
                request.method() == axum::http::Method::POST && request.uri().path() == "/api/mcp";
            if read_only_mcp
                && request.headers().get(header::ORIGIN).is_some_and(|o| {
                    o.to_str().ok() != state.auth.as_ref().map(|a| a.origin.as_str())
                })
            {
                return (StatusCode::FORBIDDEN, "Invalid origin").into_response();
            }
            if request.method() != axum::http::Method::GET && !(read_only_mcp && v.bearer) {
                let origin = request
                    .headers()
                    .get(header::ORIGIN)
                    .and_then(|h| h.to_str().ok());
                let csrf = request
                    .headers()
                    .get("x-atlas-csrf")
                    .and_then(|h| h.to_str().ok());
                if v.bearer
                    || origin != state.auth.as_ref().map(|a| a.origin.as_str())
                    || csrf != Some(&v.session.csrf)
                {
                    return (
                        StatusCode::FORBIDDEN,
                        "Same-origin session and CSRF token required",
                    )
                        .into_response();
                }
            }
            request.extensions_mut().insert(v);
            next.run(request).await
        }
        Err(_) if request.uri().path() == "/workspace" => {
            let target = safe_next(
                request
                    .uri()
                    .path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/workspace"),
            );
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("next", &target)
                .finish();
            Redirect::to(&format!("/auth/login?{query}")).into_response()
        }
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            "Active company membership is required",
        )
            .into_response(),
    }
}

pub async fn logout(
    State(state): State<Shared>,
    axum::Extension(v): axum::Extension<Viewer>,
    headers: HeaderMap,
) -> Response {
    if let Some(raw) = cookie(&headers, "__Host-atlas-session") {
        let mut expired = v.session;
        expired.expires = 0;
        if state
            .store
            .put(&format!("session:{}", hash(raw.as_bytes())), &expired)
            .is_err()
        {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut()
        .insert(header::SET_COOKIE, set_cookie("session", "", 0));
    r
}

pub fn admin(v: &Viewer) -> Result<()> {
    if !v.member.admin {
        bail!("administrator access required")
    }
    Ok(())
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
