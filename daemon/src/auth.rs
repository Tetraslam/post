use crate::model::Provider;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const THUNDERBIRD_CLIENT_ID: &str = "9e5f94bc-e8a4-4e73-b8be-63364c29d753";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToken {
    pub email: String,
    pub provider: Provider,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub scope: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("post")
}

pub fn data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("post")
}

pub fn token_path(account_id: &str) -> PathBuf {
    let safe: String = account_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '@' || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect();
    config_dir().join("tokens").join(format!("{safe}.json"))
}

pub fn save_token(tok: &StoredToken) -> Result<()> {
    let path = token_path(&tok.email.to_ascii_lowercase());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let tmp = path.with_extension("tmp");
    let json = serde_json::to_vec_pretty(tok)?;
    std::fs::write(&tmp, &json)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn load_token(account_id: &str) -> Result<StoredToken> {
    let path = token_path(account_id);
    let data = std::fs::read_to_string(&path)
        .with_context(|| format!("no saved token for {account_id} at {}", path.display()))?;
    Ok(serde_json::from_str(&data)?)
}

/// Return a live access token, automatically refreshing when within 120s of expiry.
pub async fn valid_access_token(http: &reqwest::Client, account_id: &str) -> Result<StoredToken> {
    let mut tok = load_token(account_id)?;
    let now = chrono::Utc::now().timestamp();
    if tok.expires_at > now + 120 && !tok.access_token.is_empty() {
        return Ok(tok);
    }

    match tok.provider {
        Provider::Gmail => {
            let mut form = vec![
                ("client_id", tok.client_id.as_str()),
                ("refresh_token", tok.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ];
            if !tok.client_secret.is_empty() {
                form.push(("client_secret", tok.client_secret.as_str()));
            }
            let r: serde_json::Value = http
                .post("https://oauth2.googleapis.com/token")
                .form(&form)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            tok.access_token = r["access_token"].as_str().context("no access_token")?.to_string();
            let exp = r["expires_in"].as_i64().unwrap_or(3500);
            tok.expires_at = now + exp;
            if let Some(rt) = r["refresh_token"].as_str() {
                tok.refresh_token = rt.to_string();
            }
            save_token(&tok)?;
            Ok(tok)
        }
        Provider::M365Graph | Provider::M365Imap => {
            let cid = if tok.client_id.is_empty() {
                THUNDERBIRD_CLIENT_ID
            } else {
                tok.client_id.as_str()
            };
            let form = [
                ("client_id", cid),
                ("refresh_token", tok.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
                ("scope", tok.scope.as_str()),
            ];
            let r: serde_json::Value = http
                .post("https://login.microsoftonline.com/common/oauth2/v2.0/token")
                .form(&form)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            tok.access_token = r["access_token"].as_str().context("no access_token")?.to_string();
            let exp = r["expires_in"].as_i64().unwrap_or(3500);
            tok.expires_at = now + exp;
            if let Some(rt) = r["refresh_token"].as_str() {
                tok.refresh_token = rt.to_string();
            }
            save_token(&tok)?;
            Ok(tok)
        }
        Provider::Demo => Ok(tok),
    }
}

/// Acquire an IMAP XOAUTH2 access token for real-time IDLE push.
/// For Gmail and M365Imap this is the primary access token; for M365Graph (MIT) we silently
/// exchange the same saved refresh_token for the `outlook.office.com/IMAP.AccessAsUser.All` audience.
pub async fn imap_access_token(http: &reqwest::Client, account_id: &str) -> Result<String> {
    let tok = valid_access_token(http, account_id).await?;
    match tok.provider {
        Provider::Gmail | Provider::M365Imap => Ok(tok.access_token),
        Provider::M365Graph => {
            let cid = if tok.client_id.is_empty() {
                THUNDERBIRD_CLIENT_ID
            } else {
                tok.client_id.as_str()
            };
            let r: serde_json::Value = http
                .post("https://login.microsoftonline.com/common/oauth2/v2.0/token")
                .form(&[
                    ("client_id", cid),
                    ("refresh_token", tok.refresh_token.as_str()),
                    ("grant_type", "refresh_token"),
                    ("scope", "https://outlook.office.com/IMAP.AccessAsUser.All offline_access"),
                ])
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(r["access_token"].as_str().context("no IMAP access_token")?.to_string())
        }
        Provider::Demo => bail!("demo account has no IMAP token"),
    }
}

/// Inspect granted scopes from both the saved `scope` field and (for JWT access tokens) the `scp` claim.
/// Normalized to lowercase strings (both full URLs and short names after the last `/`).
pub fn token_scopes(tok: &StoredToken) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut add = |raw: &str| {
        for part in raw.split_whitespace() {
            let low = part.trim().to_ascii_lowercase();
            if low.is_empty() {
                continue;
            }
            if let Some(short) = low.rsplit('/').next() {
                if !short.is_empty() {
                    out.insert(short.to_string());
                }
            }
            out.insert(low);
        }
    };
    add(&tok.scope);
    if let Some(payload_b64) = tok.access_token.split('.').nth(1) {
        if let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload_b64) {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(scp) = val["scp"].as_str() {
                    add(scp);
                }
            }
        }
    }
    out
}

/// Silently exchange an M365Graph account's saved refresh token for an Exchange Web Services
/// (`EWS.AccessAsUser.All`) access token. Does not modify the saved Graph token file on disk.
pub async fn ews_access_token(http: &reqwest::Client, account_id: &str) -> Result<(String, i64)> {
    let tok = load_token(account_id)?;
    // Both Microsoft account kinds sign in with the same client, which Exchange accepts for its own
    // web services. That is separate from Microsoft Graph, which an IMAP-only account is not approved for.
    if !matches!(tok.provider, Provider::M365Graph | Provider::M365Imap) {
        bail!("EWS token exchange is only for Microsoft 365 accounts");
    }
    let cid = if tok.client_id.is_empty() {
        THUNDERBIRD_CLIENT_ID
    } else {
        tok.client_id.as_str()
    };
    let now = chrono::Utc::now().timestamp();
    let r: serde_json::Value = http
        .post("https://login.microsoftonline.com/common/oauth2/v2.0/token")
        .form(&[
            ("client_id", cid),
            ("refresh_token", tok.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
            ("scope", "https://outlook.office.com/EWS.AccessAsUser.All offline_access"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let access_token = r["access_token"]
        .as_str()
        .context("no EWS access_token")?
        .to_string();
    let exp = r["expires_in"].as_i64().unwrap_or(3500);
    Ok((access_token, now + exp))
}

/// Load Google Desktop OAuth client credentials from `~/.config/post/google-client.json`.
pub fn load_google_client() -> Result<(String, String)> {
    let path = config_dir().join("google-client.json");
    if path.exists() {
        if let Ok(pair) = parse_google_client(&path) {
            return Ok(pair);
        }
    }
    bail!(
        "no Google OAuth client file found at ~/.config/post/google-client.json (see docs/setup.md)"
    )
}

fn parse_google_client(path: &Path) -> Result<(String, String)> {
    let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let node = raw.get("installed").or_else(|| raw.get("web")).unwrap_or(&raw);
    let cid = node["client_id"].as_str().context("missing client_id")?.to_string();
    let csec = node["client_secret"].as_str().unwrap_or("").to_string();
    Ok((cid, csec))
}

/// Interactive loopback PKCE OAuth2 login for any personal or Workspace SSO Gmail account.
/// Where a sign-in stands, for whoever is showing it (the terminal, or the app's Settings).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SigninProgress {
    /// `idle`, `browser` (a page to open), `code` (a code to type on a page), `done`, `failed`.
    pub stage: String,
    pub provider: String,
    /// The page to open.
    pub url: Option<String>,
    /// The code to type there (Microsoft's device sign-in).
    pub code: Option<String>,
    /// Who signed in, or what went wrong.
    pub detail: String,
    pub started_at: i64,
}

pub async fn auth_gmail(http: &reqwest::Client, report: &(dyn Fn(SigninProgress) + Send + Sync)) -> Result<StoredToken> {
    let (client_id, client_secret) = load_google_client()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");

    let mut verifier_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    // mail, plus read-only contacts and the organisation's directory, which recipient search uses
    let scope = "https://mail.google.com/ https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/contacts.readonly https://www.googleapis.com/auth/contacts.other.readonly https://www.googleapis.com/auth/directory.readonly";
    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&code_challenge={}&code_challenge_method=S256",
        urlencoding::encode(&client_id),
        urlencoding::encode(&redirect),
        urlencoding::encode(scope),
        urlencoding::encode(&challenge),
    );

    report(SigninProgress { stage: "browser".into(), url: Some(auth_url.clone()), ..Default::default() });

    // nobody waits forever for a browser tab that was closed
    let (mut stream, _) = tokio::time::timeout(std::time::Duration::from_secs(600), listener.accept())
        .await
        .context("no answer from the browser within ten minutes")??;
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).await?;
    let req_line = String::from_utf8_lossy(&buf[..n]);
    let first = req_line.lines().next().unwrap_or("");
    let path_and_q = first.split_whitespace().nth(1).unwrap_or("");
    let parsed = url::Url::parse(&format!("http://127.0.0.1{path_and_q}"))?;
    let code = parsed
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.to_string())
        .context("OAuth callback had no ?code= parameter")?;

    let html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
        <html><body style='font-family:sans-serif;padding:40px;background:#f5f5f3;color:#17181c'>\
        <h2>Signed in to post.</h2><p>You can close this tab.</p></body></html>";
    let _ = stream.write_all(html.as_bytes()).await;

    let mut form = vec![
        ("code", code.as_str()),
        ("client_id", client_id.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier.as_str()),
    ];
    if !client_secret.is_empty() {
        form.push(("client_secret", client_secret.as_str()));
    }
    let tok_resp: serde_json::Value = http
        .post("https://oauth2.googleapis.com/token")
        .form(&form)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let access_token = tok_resp["access_token"].as_str().context("no access_token")?.to_string();
    let refresh_token = tok_resp["refresh_token"].as_str().unwrap_or("").to_string();
    let expires_in = tok_resp["expires_in"].as_i64().unwrap_or(3500);

    let info: serde_json::Value = http
        .get("https://www.googleapis.com/oauth2/v2/userinfo")
        .bearer_auth(&access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let email = info["email"].as_str().context("missing email in userinfo")?.to_string();

    let stored = StoredToken {
        email,
        provider: Provider::Gmail,
        access_token,
        refresh_token,
        expires_at: chrono::Utc::now().timestamp() + expires_in,
        scope: scope.to_string(),
        client_id,
        client_secret,
    };
    save_token(&stored)?;
    Ok(stored)
}

/// Interactive Microsoft 365 device-code flow using Thunderbird's pre-approved client ID.
/// `provider` is `M365Graph` (MIT) or `M365Imap` (Northeastern).
pub async fn auth_m365(http: &reqwest::Client, provider: Provider, report: &(dyn Fn(SigninProgress) + Send + Sync)) -> Result<StoredToken> {
    let scope = match provider {
        Provider::M365Graph => {
            "https://graph.microsoft.com/User.Read https://graph.microsoft.com/Mail.ReadWrite https://graph.microsoft.com/Mail.Send https://graph.microsoft.com/MailboxFolder.ReadWrite offline_access openid profile email"
        }
        Provider::M365Imap => {
            "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access openid profile email"
        }
        _ => bail!("auth_m365 requires M365Graph or M365Imap"),
    };

    let dc: serde_json::Value = http
        .post("https://login.microsoftonline.com/common/oauth2/v2.0/devicecode")
        .form(&[("client_id", THUNDERBIRD_CLIENT_ID), ("scope", scope)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let msg = dc["message"].as_str().context("missing device code message")?;
    let device_code = dc["device_code"].as_str().context("missing device_code")?;
    let interval = dc["interval"].as_u64().unwrap_or(5).max(2);
    report(SigninProgress {
        stage: "code".into(),
        url: Some(dc["verification_uri"].as_str().unwrap_or("https://microsoft.com/devicelogin").to_string()),
        code: dc["user_code"].as_str().map(String::from),
        detail: msg.to_string(),
        ..Default::default()
    });
    let give_up = std::time::Instant::now() + std::time::Duration::from_secs(dc["expires_in"].as_u64().unwrap_or(900));

    loop {
        if std::time::Instant::now() > give_up {
            bail!("the code expired before it was used");
        }
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
        let resp = http
            .post("https://login.microsoftonline.com/common/oauth2/v2.0/token")
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", THUNDERBIRD_CLIENT_ID),
                ("device_code", device_code),
            ])
            .send()
            .await?;
        let val: serde_json::Value = resp.json().await?;
        if let Some(err) = val["error"].as_str() {
            if err == "authorization_pending" || err == "slow_down" {
                continue;
            }
            bail!("Microsoft auth failed: {err} — {}", val["error_description"].as_str().unwrap_or(""));
        }

        let access_token = val["access_token"].as_str().context("missing access_token")?.to_string();
        let refresh_token = val["refresh_token"].as_str().unwrap_or("").to_string();
        let expires_in = val["expires_in"].as_i64().unwrap_or(3500);
        let granted = val["scope"].as_str().unwrap_or(scope).to_string();

        // Decode email from id_token JWT payload (no extra network call needed even for IMAP-only scope)
        let email = extract_jwt_email(val["id_token"].as_str().unwrap_or(""))
            .or_else(|| extract_jwt_email(&access_token))
            .context("could not read preferred_username/email from Microsoft token")?;

        let stored = StoredToken {
            email,
            provider,
            access_token,
            refresh_token,
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            scope: granted,
            client_id: THUNDERBIRD_CLIENT_ID.to_string(),
            client_secret: String::new(),
        };
        save_token(&stored)?;
        return Ok(stored);
    }
}

fn extract_jwt_email(jwt: &str) -> Option<String> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    for key in ["preferred_username", "upn", "email", "unique_name"] {
        if let Some(s) = val[key].as_str() {
            if s.contains('@') {
                return Some(s.to_ascii_lowercase());
            }
        }
    }
    None
}
