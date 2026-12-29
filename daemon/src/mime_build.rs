//! RFC 2822 / MIME message builder supporting plain text, rich HTML (`multipart/alternative`),
//! Cc/Bcc headers, and file attachments (`multipart/mixed`) across Gmail, Graph, and SMTP.

use crate::model::{SendAttachment, SendRequest};
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use std::path::Path;

const MAX_TOTAL_ATTACHMENTS: usize = 25 * 1024 * 1024;

/// Wrap a rich HTML body fragment (such as from Rune's `TextEdit::to_html()`) in clean,
/// email-client-compatible typographic styling.
pub fn wrap_outgoing_html(inner_html: &str) -> String {
    let trimmed = inner_html.trim();
    if trimmed.to_ascii_lowercase().contains("<html") {
        return trimmed.to_string();
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>\
        body{{margin:0;padding:18px 20px;font-family:-apple-system,BlinkMacSystemFont,'Inter','Segoe UI',Helvetica,Arial,sans-serif;font-size:15px;line-height:1.62;color:#17181c;background:#ffffff;}}\
        p{{margin:0 0 11px 0;}}\
        p:last-child{{margin-bottom:0;}}\
        a{{color:#1d5bd6;text-decoration:underline;}}\
        blockquote{{margin:10px 0;padding:4px 0 4px 14px;border-left:2.5px solid #cbd0db;color:#555a66;}}\
        code{{font-family:'CommitMono',ui-monospace,SFMono-Regular,Menlo,monospace;font-size:0.9em;background:#f2f3f6;padding:1px 5px;border-radius:4px;}}\
        pre{{margin:10px 0;padding:10px 12px;background:#f4f5f8;border-radius:6px;overflow-x:auto;}}\
        pre code{{background:transparent;padding:0;}}\
        ul,ol{{margin:6px 0 10px 0;padding-left:22px;}}\
        li{{margin:3px 0;}}\
        </style></head><body>{trimmed}</body></html>"
    )
}

pub fn guess_mime(filename: &str, explicit: &str) -> String {
    if !explicit.trim().is_empty() {
        return explicit.trim().to_string();
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "json" => "application/json",
        "html" | "htm" => "text/html; charset=utf-8",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "tar" => "application/x-tar",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
    .to_string()
}

pub fn load_attachment_bytes(atts: &[SendAttachment]) -> Result<Vec<(String, String, Vec<u8>)>> {
    let mut total = 0usize;
    let mut loaded = Vec::with_capacity(atts.len());
    for a in atts {
        let data = std::fs::read(&a.path)
            .with_context(|| format!("reading attachment {}", a.path))?;
        total += data.len();
        if total > MAX_TOTAL_ATTACHMENTS {
            bail!("attachments exceed 25 MB limit");
        }
        let filename = if a.filename.trim().is_empty() {
            Path::new(&a.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment")
                .to_string()
        } else {
            a.filename.clone()
        };
        let mime = guess_mime(&filename, &a.mime_type);
        loaded.push((filename, mime, data));
    }
    Ok(loaded)
}

fn encode_header_value(val: &str) -> String {
    if val.is_ascii() {
        val.replace(['\r', '\n'], " ")
    } else {
        format!("=?UTF-8?B?{}?=", B64.encode(val.as_bytes()))
    }
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '"' | '\\' | '\r' | '\n' => '_',
            _ => c,
        })
        .collect()
}

fn wrap_b64_76(bytes: &[u8]) -> String {
    let enc = B64.encode(bytes);
    let mut out = String::with_capacity(enc.len() + (enc.len() / 76) * 2 + 2);
    for chunk in enc.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

/// One recipient as a header may carry it. A name with a comma, brackets or the like must be
/// quoted: unquoted, "Wise, Heather (she/her) <h@example.org>" reads as two recipients, the
/// first being nobody called "Wise", and the server refuses the whole message.
pub fn header_address(raw: &str) -> String {
    let raw = raw.trim();
    let (Some(a), Some(b)) = (raw.rfind('<'), raw.rfind('>')) else { return raw.to_string() };
    if b < a {
        return raw.to_string();
    }
    let addr = raw[a + 1..b].trim();
    let name = raw[..a].trim().trim_matches('"').trim();
    if name.is_empty() {
        return addr.to_string();
    }
    if !name.is_ascii() {
        return format!("{} <{addr}>", encode_header_value(name));
    }
    let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || " !#$%&'*+-/=?^_`{|}~".contains(c));
    if plain {
        format!("{name} <{addr}>")
    } else {
        format!("\"{}\" <{addr}>", name.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn address_list(list: &[String]) -> String {
    list.iter().map(|r| header_address(r)).collect::<Vec<_>>().join(", ")
}

/// Build a standards-compliant RFC 2822 + MIME message.
/// Pass `include_bcc_header = false` for SMTP DATA (recipients go via `RCPT TO` only)
/// and `true` for Gmail `messages/send` raw upload.
pub fn build_rfc2822(from: &str, req: &SendRequest, include_bcc_header: bool) -> Result<Vec<u8>> {
    let loaded_atts = load_attachment_bytes(&req.attachments)?;
    let has_html = req.body_html.as_deref().is_some_and(|h| !h.trim().is_empty());
    let has_ics = req.ics_reply.as_deref().is_some_and(|c| !c.trim().is_empty());
    let has_atts = !loaded_atts.is_empty();

    let mut out = String::with_capacity(1024 + req.body_text.len() * 2);
    out.push_str(&format!("From: {from}\r\n"));
    out.push_str(&format!("To: {}\r\n", address_list(&req.to)));
    if !req.cc.is_empty() {
        out.push_str(&format!("Cc: {}\r\n", address_list(&req.cc)));
    }
    if include_bcc_header && !req.bcc.is_empty() {
        out.push_str(&format!("Bcc: {}\r\n", address_list(&req.bcc)));
    }
    out.push_str(&format!("Subject: {}\r\n", encode_header_value(&req.subject)));
    out.push_str(&format!("Date: {}\r\n", chrono::Utc::now().to_rfc2822()));
    if let Some(irt) = &req.in_reply_to {
        if !irt.is_empty() {
            out.push_str(&format!("In-Reply-To: {irt}\r\nReferences: {irt}\r\n"));
        }
    }
    out.push_str("MIME-Version: 1.0\r\n");

    let nonce: u64 = rand::random();
    let alt_boundary = format!("post_alt_{nonce:016x}");
    let mix_boundary = format!("post_mix_{nonce:016x}");

    let write_body_parts = |buf: &mut String| {
        if has_html || has_ics {
            buf.push_str(&format!(
                "Content-Type: multipart/alternative; boundary=\"{alt_boundary}\"\r\n\r\n"
            ));
            buf.push_str(&format!("--{alt_boundary}\r\n"));
            buf.push_str("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
            buf.push_str(&wrap_b64_76(req.body_text.as_bytes()));
            if has_html {
                let html = wrap_outgoing_html(req.body_html.as_deref().unwrap_or(""));
                buf.push_str(&format!("--{alt_boundary}\r\n"));
                buf.push_str("Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
                buf.push_str(&wrap_b64_76(html.as_bytes()));
            }
            if let Some(ics) = req.ics_reply.as_deref().filter(|c| !c.trim().is_empty()) {
                buf.push_str(&format!("--{alt_boundary}\r\n"));
                buf.push_str("Content-Type: text/calendar; charset=utf-8; method=REPLY\r\nContent-Transfer-Encoding: base64\r\n\r\n");
                buf.push_str(&wrap_b64_76(ics.as_bytes()));
            }
            buf.push_str(&format!("--{alt_boundary}--\r\n"));
        } else {
            buf.push_str("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
            buf.push_str(&wrap_b64_76(req.body_text.as_bytes()));
        }
    };

    if has_atts {
        out.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=\"{mix_boundary}\"\r\n\r\n"
        ));
        out.push_str(&format!("--{mix_boundary}\r\n"));
        write_body_parts(&mut out);
        for (filename, mime, bytes) in loaded_atts {
            let safe_name = sanitize_filename(&filename);
            out.push_str(&format!("--{mix_boundary}\r\n"));
            out.push_str(&format!(
                "Content-Type: {mime}; name=\"{safe_name}\"\r\n\
                 Content-Disposition: attachment; filename=\"{safe_name}\"\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\n"
            ));
            out.push_str(&wrap_b64_76(&bytes));
        }
        out.push_str(&format!("--{mix_boundary}--\r\n"));
    } else {
        write_body_parts(&mut out);
    }

    Ok(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_multipart_mixed_with_html_and_attachment() {
        let tmp = std::env::temp_dir().join("post-test-att.txt");
        std::fs::write(&tmp, b"hello attachment").unwrap();

        let req = SendRequest {
            account_id: "a1".into(),
            to: vec!["alice@example.com".into()],
            cc: vec!["bob@example.com".into()],
            bcc: vec!["secret@example.com".into()],
            subject: "Quarterly report".into(),
            body_text: "See attached.".into(),
            body_html: Some("<p>See <b>attached</b>.</p>".into()),
            attachments: vec![SendAttachment {
                path: tmp.to_string_lossy().into(),
                filename: "report.txt".into(),
                mime_type: String::new(),
            }],
            reply_to_thread_id: None,
            in_reply_to: None,
            immediate: true,
            send_at: None,
            ics_reply: None,
        };

        let gmail_raw = String::from_utf8(build_rfc2822("me@example.com", &req, true).unwrap()).unwrap();
        assert!(gmail_raw.contains("Bcc: secret@example.com"));
        assert!(gmail_raw.contains("multipart/mixed"));
        assert!(gmail_raw.contains("multipart/alternative"));
        assert!(gmail_raw.contains("filename=\"report.txt\""));

        let smtp_raw = String::from_utf8(build_rfc2822("me@example.com", &req, false).unwrap()).unwrap();
        assert!(!smtp_raw.contains("Bcc:"));
        assert!(smtp_raw.contains("Cc: bob@example.com"));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn a_name_with_a_comma_is_one_recipient() {
        assert_eq!(header_address("Wise, Heather (she/her) <heather@example.org>"), "\"Wise, Heather (she/her)\" <heather@example.org>");
        assert_eq!(header_address("Ada Lovelace <ada@example.org>"), "Ada Lovelace <ada@example.org>");
        assert_eq!(header_address("\"Already, Quoted\" <q@example.org>"), "\"Already, Quoted\" <q@example.org>");
        assert_eq!(header_address("ada@example.org"), "ada@example.org");
        assert_eq!(header_address("<ada@example.org>"), "ada@example.org");
        assert!(header_address("Zoë <z@example.org>").starts_with("=?"));
    }
}
