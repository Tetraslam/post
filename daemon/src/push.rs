//! Zero-polling real-time push watcher via IMAP IDLE (RFC 2177) over TLS + XOAUTH2.
//! Works uniformly for Gmail (`imap.gmail.com:993`), MIT (`outlook.office365.com:993`),
//! and Northeastern (`outlook.office365.com:993`). The millisecond the server sends `* N EXISTS`
//! or `* N EXPUNGE`, we trigger an incremental delta sync and broadcast an SSE wakeup to Rune.

use crate::api::{AppState, sync_one_account};
use crate::auth;
use crate::model::{Account, Provider};
use anyhow::{Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use rustls::pki_types::ServerName;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

fn tls_connector() -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(cfg))
}

/// Spawn one background IMAP IDLE task for every non-demo account currently in SQLite.
pub fn spawn_idle_watchers(st: Arc<AppState>) {
    let accounts = match st.db.lock() {
        Ok(db) => db.list_accounts().unwrap_or_default(),
        Err(_) => return,
    };
    for acct in accounts {
        if acct.provider == Provider::Demo {
            continue;
        }
        let st_c = Arc::clone(&st);
        tokio::spawn(async move {
            idle_loop(st_c, acct).await;
        });
    }
}

async fn idle_loop(st: Arc<AppState>, acct: Account) {
    let mut backoff = Duration::from_secs(5);
    loop {
        match idle_session(Arc::clone(&st), &acct).await {
            Ok(()) => {
                backoff = Duration::from_secs(5);
            }
            Err(e) => {
                tracing::debug!("IDLE watcher for {} disconnected: {e} (retry in {:?})", acct.email, backoff);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(120));
            }
        }
    }
}

async fn idle_session(st: Arc<AppState>, acct: &Account) -> Result<()> {
    let host = match acct.provider {
        Provider::Gmail => "imap.gmail.com",
        Provider::M365Graph | Provider::M365Imap => "outlook.office365.com",
        Provider::Demo => return Ok(()),
    };

    let access_token = auth::imap_access_token(&st.http, &acct.id).await?;
    let tcp = TcpStream::connect((host, 993)).await?;
    let sni = ServerName::try_from(host.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);

    // Greeting
    let mut line = String::new();
    reader.read_line(&mut line).await?;

    let xauth = B64.encode(format!("user={}\x01auth=Bearer {access_token}\x01\x01", acct.email));
    cmd_ok(&mut w, &mut reader, "I1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;
    cmd_ok(&mut w, &mut reader, "I2", "SELECT INBOX").await?;
    tracing::info!("IMAP IDLE push active for {} on {host}", acct.email);

    let mut tag_n: u64 = 10;
    loop {
        let tag = format!("I{tag_n}");
        tag_n += 1;
        w.write_all(format!("{tag} IDLE\r\n").as_bytes()).await?;
        w.flush().await?;

        // Wait for `+ idling` continuation
        let mut cont = String::new();
        let n = tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut cont)).await??;
        if n == 0 || !cont.starts_with('+') {
            bail!("IDLE refused: {}", cont.trim());
        }

        // Wait up to 12 minutes for a push event from the server
        let mut pushed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12 * 60);
        loop {
            let mut ev = String::new();
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, reader.read_line(&mut ev)).await {
                Ok(Ok(0)) => bail!("IDLE stream closed by server"),
                Ok(Ok(_)) => {
                    let up = ev.to_ascii_uppercase();
                    if up.contains(" EXISTS") || up.contains(" EXPUNGE") || up.contains(" FETCH") {
                        pushed = true;
                        break;
                    }
                    if ev.starts_with(&tag) {
                        break;
                    }
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => break, // 12m keepalive refresh
            }
        }

        // Exit IDLE cleanly
        w.write_all(b"DONE\r\n").await?;
        w.flush().await?;
        loop {
            let mut end = String::new();
            let n = tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut end)).await??;
            if n == 0 {
                bail!("EOF after DONE");
            }
            if end.starts_with(&tag) {
                break;
            }
        }

        if pushed {
            tracing::info!("IDLE push event for {} — running delta sync", acct.email);
            sync_one_account(Arc::clone(&st), acct.clone()).await;
        }
    }
}

async fn cmd_ok<W: AsyncWriteExt + Unpin, R: AsyncBufReadExt + Unpin>(
    w: &mut W,
    r: &mut R,
    tag: &str,
    cmd: &str,
) -> Result<()> {
    w.write_all(format!("{tag} {cmd}\r\n").as_bytes()).await?;
    w.flush().await?;
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(20), r.read_line(&mut line)).await??;
        if n == 0 {
            bail!("EOF during {cmd}");
        }
        if line.starts_with(tag) {
            if !line.contains(" OK") {
                bail!("{cmd} failed: {}", line.trim());
            }
            return Ok(());
        }
    }
}
