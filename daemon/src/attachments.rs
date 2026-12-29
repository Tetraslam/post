//! Real attachment downloader & SHA-256 disk cache across Gmail, Microsoft Graph, and IMAP,
//! plus Poppler (`pdftoppm`/`pdfinfo`) PDF rasterization and Rust `image` decoding for Quick Look.

use crate::auth;
use crate::model::{AttachmentInfo, AttachmentMeta, Provider};
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mail_parser::{MessageParser, MimeHeaders};
use rustls::pki_types::ServerName;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const GMAIL_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0/me";
const IMAP_HOST: &str = "outlook.office365.com";
const IMAP_PORT: u16 = 993;

fn cache_dir() -> PathBuf {
    let dir = auth::data_dir().join("attachments");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn cache_path(msg_id: &str, att_idx: usize, filename: &str) -> PathBuf {
    let mut h = Sha256::new();
    h.update(msg_id.as_bytes());
    h.update(b":");
    h.update(att_idx.to_string().as_bytes());
    h.update(b":");
    h.update(filename.as_bytes());
    let hex = format!("{:x}", h.finalize());
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("bin");
    cache_dir().join(format!("{}.{ext}", &hex[..24]))
}

pub fn classify_kind(filename: &str, mime: &str) -> &'static str {
    let m = mime.to_ascii_lowercase();
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if m.contains("pdf") || ext == "pdf" {
        "pdf"
    } else if m.starts_with("image/") || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp") {
        "image"
    } else if m.contains("calendar") || ext == "ics" {
        "ics"
    } else if m.starts_with("text/")
        || m.contains("json")
        || m.contains("xml")
        || matches!(
            ext.as_str(),
            "txt" | "md" | "csv" | "json" | "log" | "rs" | "py" | "ts" | "js" | "toml" | "yaml" | "yml" | "sh"
        )
    {
        "text"
    } else {
        "other"
    }
}

/// Download (or hit disk cache for) an attachment's raw bytes across Gmail, Graph, or IMAP.
pub async fn fetch_attachment_bytes(
    http: &reqwest::Client,
    provider: Provider,
    account_id: &str,
    msg_id: &str,
    att_idx: usize,
    att: &AttachmentMeta,
) -> Result<(Vec<u8>, PathBuf)> {
    let path = cache_path(msg_id, att_idx, &att.filename);
    if let Ok(existing) = std::fs::read(&path) {
        if !existing.is_empty() {
            return Ok((existing, path));
        }
    }

    let bytes = match provider {
        Provider::Gmail => fetch_gmail_attachment(http, account_id, msg_id, &att.id).await?,
        Provider::M365Graph => fetch_graph_attachment(http, account_id, msg_id, att_idx, &att.id).await?,
        Provider::M365Imap => fetch_imap_attachment(http, account_id, &att.id).await?,
        Provider::Demo => bail!("demo attachments are placeholders"),
    };

    let _ = std::fs::write(&path, &bytes);
    Ok((bytes, path))
}

async fn fetch_gmail_attachment(
    http: &reqwest::Client,
    account_id: &str,
    msg_id: &str,
    att_id: &str,
) -> Result<Vec<u8>> {
    let raw_mid = msg_id.strip_prefix("gm:").unwrap_or(msg_id);
    if att_id.is_empty() {
        bail!("missing Gmail attachmentId");
    }
    let tok = auth::valid_access_token(http, account_id).await?;
    let val: serde_json::Value = http
        .get(format!("{GMAIL_BASE}/messages/{raw_mid}/attachments/{att_id}"))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let data = val["data"].as_str().context("missing attachment data")?;
    decode_b64_url(data)
}

async fn fetch_graph_attachment(
    http: &reqwest::Client,
    account_id: &str,
    msg_id: &str,
    att_idx: usize,
    att_id: &str,
) -> Result<Vec<u8>> {
    let raw_mid = msg_id.strip_prefix("mg:").unwrap_or(msg_id);
    let tok = auth::valid_access_token(http, account_id).await?;
    // If we have a real Graph attachment id (not our legacy placeholder `att:...`), fetch directly
    if !att_id.is_empty() && !att_id.starts_with("att:") {
        let resp = http
            .get(format!("{GRAPH_BASE}/messages/{raw_mid}/attachments/{att_id}"))
            .bearer_auth(&tok.access_token)
            .send()
            .await?;
        if resp.status().is_success() {
            let val: serde_json::Value = resp.json().await?;
            if let Some(b64) = val["contentBytes"].as_str() {
                return B64.decode(b64).context("decoding graph attachment");
            }
        }
    }
    // Fallback: list all attachments on the message and pick `att_idx`
    let val: serde_json::Value = http
        .get(format!("{GRAPH_BASE}/messages/{raw_mid}/attachments"))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let arr = val["value"].as_array().context("missing attachments array")?;
    let item = arr.get(att_idx).or_else(|| arr.first()).context("attachment index out of range")?;
    let b64 = item["contentBytes"].as_str().context("attachment has no contentBytes")?;
    B64.decode(b64).context("decoding graph attachment")
}

/// One whole message from the Office 365 IMAP server, as stored: `folder` is `in` or `sent`.
pub async fn fetch_imap_raw(http: &reqwest::Client, account_id: &str, folder: &str, uid: &str) -> Result<Vec<u8>> {
    let folder = if folder == "sent" { "\"Sent Items\"" } else { "INBOX" };
    let tok = auth::valid_access_token(http, account_id).await?;
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT)).await?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = TlsConnector::from(Arc::new(cfg)).connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);

    let mut line = String::new();
    reader.read_line(&mut line).await?;

    let xauth = B64.encode(format!("user={}\x01auth=Bearer {}\x01\x01", tok.email, tok.access_token));
    imap_simple(&mut w, &mut reader, "A1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;
    imap_simple(&mut w, &mut reader, "A2", &format!("SELECT {folder}")).await?;

    w.write_all(format!("A3 UID FETCH {uid} (BODY.PEEK[])\r\n").as_bytes()).await?;
    w.flush().await?;

    let mut raw_msg: Option<Vec<u8>> = None;
    loop {
        let mut hdr = String::new();
        let n = reader.read_line(&mut hdr).await?;
        if n == 0 || hdr.starts_with("A3 ") {
            break;
        }
        let trimmed = hdr.trim_end();
        if trimmed.ends_with('}') {
            if let Some(open) = trimmed.rfind('{') {
                if let Ok(sz) = trimmed[open + 1..trimmed.len() - 1].parse::<usize>() {
                    let mut buf = vec![0u8; sz];
                    reader.read_exact(&mut buf).await?;
                    let mut tail = String::new();
                    let _ = reader.read_line(&mut tail).await;
                    raw_msg = Some(buf);
                }
            }
        }
    }
    let _ = imap_simple(&mut w, &mut reader, "A9", "LOGOUT").await;

    raw_msg.context("IMAP UID FETCH returned no message body")
}

async fn fetch_imap_attachment(http: &reqwest::Client, account_id: &str, att_id: &str) -> Result<Vec<u8>> {
    // Format: `imap:{in|sent}:{uid}:{idx}`
    let parts: Vec<&str> = att_id.split(':').collect();
    if parts.len() < 4 || parts[0] != "imap" {
        bail!("invalid IMAP attachment id: {att_id}");
    }
    let target_idx: usize = parts[3].parse().unwrap_or(0);
    let raw = fetch_imap_raw(http, account_id, parts[1], parts[2]).await?;
    let parsed = MessageParser::default().parse(&raw).context("parsing MIME message")?;
    let mut named_idx = 0usize;
    for att in parsed.attachments() {
        if att.attachment_name().is_some() {
            if named_idx == target_idx {
                return Ok(att.contents().to_vec());
            }
            named_idx += 1;
        }
    }
    bail!("attachment #{target_idx} not found in IMAP message")
}

async fn imap_simple<W: AsyncWriteExt + Unpin, R: AsyncBufReadExt + Unpin>(
    w: &mut W,
    r: &mut R,
    tag: &str,
    cmd: &str,
) -> Result<()> {
    w.write_all(format!("{tag} {cmd}\r\n").as_bytes()).await?;
    w.flush().await?;
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).await?;
        if n == 0 {
            bail!("IMAP closed during {cmd}");
        }
        if line.starts_with(tag) {
            if !line.contains(" OK") {
                bail!("IMAP {cmd} failed: {}", line.trim());
            }
            return Ok(());
        }
    }
}

fn decode_b64_url(s: &str) -> Result<Vec<u8>> {
    let clean = s.replace('-', "+").replace('_', "/");
    let padded = match clean.len() % 4 {
        2 => format!("{clean}=="),
        3 => format!("{clean}="),
        _ => clean,
    };
    B64.decode(padded).context("decoding base64url")
}

/// Inspect a cached attachment file and return its Quick Look metadata (page count for PDFs,
/// UTF-8 snippet for text files).
pub fn inspect_attachment(att: &AttachmentMeta, bytes: &[u8], local_path: &Path) -> AttachmentInfo {
    let kind = classify_kind(&att.filename, &att.mime_type);
    let page_count = match kind {
        "pdf" => pdf_page_count(local_path).unwrap_or(1),
        "image" => 1,
        _ => 1,
    };
    let text_preview = if matches!(kind, "text" | "ics") {
        let s = String::from_utf8_lossy(&bytes[..bytes.len().min(64 * 1024)]).into_owned();
        Some(s)
    } else {
        None
    };

    AttachmentInfo {
        filename: att.filename.clone(),
        mime_type: att.mime_type.clone(),
        size_bytes: bytes.len(),
        kind: kind.to_string(),
        page_count,
        text_preview,
        local_path: local_path.to_string_lossy().into_owned(),
    }
}

pub fn pdf_page_count(path: &Path) -> Option<u32> {
    let out = Command::new("pdfinfo").arg(path).output().ok()?;
    let txt = String::from_utf8_lossy(&out.stdout);
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("Pages:") {
            if let Ok(n) = rest.trim().parse::<u32>() {
                return Some(n.max(1));
            }
        }
    }
    None
}

/// Render one page of a PDF (via `pdftoppm`) or decode an image attachment directly into RGBA8.
/// A binary PPM (`P6`, 8 bits a channel) as RGBA.
fn ppm_to_rgba(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut pos = 0;
    let mut field = |data: &[u8]| -> Result<String> {
        loop {
            while pos < data.len() && data[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < data.len() && data[pos] == b'#' {
                while pos < data.len() && data[pos] != b'\n' {
                    pos += 1;
                }
                continue;
            }
            break;
        }
        let start = pos;
        while pos < data.len() && !data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        Ok(String::from_utf8_lossy(&data[start..pos]).into_owned())
    };
    if field(data)? != "P6" {
        bail!("not a P6 image");
    }
    let w: u32 = field(data)?.parse().context("width")?;
    let h: u32 = field(data)?.parse().context("height")?;
    let max: u32 = field(data)?.parse().context("depth")?;
    if max != 255 {
        bail!("unsupported depth {max}");
    }
    let body = data.get(pos + 1..).context("no pixels")?;
    let n = (w as usize) * (h as usize);
    if body.len() < n * 3 {
        bail!("short image");
    }
    let mut rgba = Vec::with_capacity(n * 4);
    for px in body[..n * 3].chunks_exact(3) {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    Ok((w, h, rgba))
}

pub fn render_attachment_page(
    att: &AttachmentMeta,
    bytes: &[u8],
    local_path: &Path,
    page: u32,
    scale: f32,
) -> Result<(u32, u32, Vec<u8>)> {
    let kind = classify_kind(&att.filename, &att.mime_type);
    let img = match kind {
        "pdf" => {
            let dpi = (110.0 * scale.clamp(0.8, 2.5)).round() as u32;
            let p_str = page.max(1).to_string();
            // Raw PPM, not PNG: the page comes back about ten times sooner, and nothing here
            // needs it compressed.
            let out = Command::new("pdftoppm")
                .args(["-r", &dpi.to_string(), "-f", &p_str, "-l", &p_str, "-singlefile"])
                .arg(local_path)
                .output()
                .context("running pdftoppm")?;
            if !out.status.success() || out.stdout.is_empty() {
                bail!("pdftoppm failed on page {page}");
            }
            return ppm_to_rgba(&out.stdout).context("reading the rendered page");
        }
        "image" => image::load_from_memory(bytes).context("decoding image attachment")?,
        _ => bail!("attachment kind {kind} is not rasterizable"),
    };

    // Cap dimensions safely for GPU texture upload
    let img = if img.width() > 2600 || img.height() > 2600 {
        img.resize(2600, 2600, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw()))
}

#[cfg(test)]
mod ppm_tests {
    use super::ppm_to_rgba;

    #[test]
    fn reads_a_small_ppm() {
        let mut data = b"P6\n# made by a test\n2 1\n255\n".to_vec();
        data.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(ppm_to_rgba(&data).unwrap(), (2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]));
        assert!(ppm_to_rgba(b"P5\n1 1\n255\nx").is_err());
    }
}
