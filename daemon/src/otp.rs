//! High-precision OTP / verification code detector across all accounts.
//! Handles numeric (4–8 digits) and hyphenated (`123-456`) codes, respects expiry windows,
//! deduplicates repeated requests per service (always surfacing the latest + attempt count),
//! and avoids false positives on receipts, order IDs, years, and phone numbers.

use crate::model::OtpInfo;
use std::collections::HashMap;

pub struct OtpCandidate {
    pub msg_id: String,
    pub thread_id: String,
    pub account_id: String,
    pub account_label: String,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub body_text: String,
    pub ts: i64,
}

const STRONG_SUBJECT_KW: &[&str] = &[
    "verification code",
    "verify your",
    "otp",
    "one-time",
    "one time",
    "sign-in code",
    "sign in code",
    "signin code",
    "login code",
    "log in code",
    "passcode",
    "security code",
    "boarding code",
    "confirmation code",
    "authentication code",
    "access code",
    "2fa",
    "two-factor",
];

const STRONG_BODY_KW: &[&str] = &[
    "verification code",
    "otp code",
    "one-time",
    "one time passcode",
    "sign-in code",
    "sign in code",
    "login code",
    "boarding code",
    "passcode",
    "security code",
    "confirmation code",
    "enter this code",
    "use this code",
    "your code is",
    "code is:",
];

const REJECT_SUBJECT_KW: &[&str] = &[
    "receipt",
    "invoice",
    "order #",
    "order confirmation",
    "trade confirmation",
    "payment",
    "shipped",
    "delivery",
    "new login detected",
    "new sign-in on",
    "security alert",
    "wishlist",
    "newsletter",
    "changelog",
    "quarantine",
];

/// Extract an OTP code (if any) from a single email's subject + plain body.
pub fn extract_otp_code(subject: &str, body: &str) -> Option<(String, Option<i64>, Option<String>)> {
    let sub_low = subject.to_ascii_lowercase();
    if REJECT_SUBJECT_KW.iter().any(|k| sub_low.contains(k)) {
        return None;
    }
    let body_head: String = body.chars().take(1200).collect();
    let body_low = body_head.to_ascii_lowercase();

    // Reject "Thanks for verifying!" post-verification confirmations that have no code
    if (body_low.contains("thanks for verifying") || body_low.contains("has been verified"))
        && !sub_low.contains("code")
    {
        return None;
    }

    let has_subject_signal = STRONG_SUBJECT_KW.iter().any(|k| sub_low.contains(k));
    let has_body_signal = STRONG_BODY_KW.iter().any(|k| body_low.contains(k));
    if !has_subject_signal && !has_body_signal {
        return None;
    }

    let expiry_mins = parse_expiry_minutes(&body_low);
    let verify_url = extract_verify_url(&body_head);

    // 1. Highest priority: clean 4–8 digit code directly in the subject
    if let Some(code) = find_code_in_text(subject, true) {
        return Some((code, expiry_mins, verify_url));
    }

    // 2. Next: code immediately following a keyword phrase in the body
    if let Some(code) = find_code_near_keyword(&body_head) {
        return Some((code, expiry_mins, verify_url));
    }

    // 3. Next: standalone code line in the first 10 non-empty lines of the body
    for line in body_head.lines().map(str::trim).filter(|l| !l.is_empty()).take(10) {
        if let Some(code) = exact_standalone_code(line) {
            return Some((code, expiry_mins, verify_url));
        }
    }

    // 4. Fallback: clean code in first 240 chars of body if subject strongly announced a code
    if has_subject_signal {
        let short: String = body_head.chars().take(240).collect();
        if let Some(code) = find_code_in_text(&short, false) {
            return Some((code, expiry_mins, verify_url));
        }
    }

    None
}

/// Detect active OTPs from recent messages (sorted newest-first).
/// Groups repeated requests by normalized service name so only the newest code per service
/// is surfaced, accompanied by `attempt_count`.
pub fn detect_active_otps(candidates: &[OtpCandidate], now_ts: i64) -> Vec<OtpInfo> {
    let mut by_service: HashMap<String, OtpInfo> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for c in candidates {
        let Some((code, expiry_mins, verify_url)) = extract_otp_code(&c.subject, &c.body_text) else {
            continue;
        };
        let ttl_secs = expiry_mins.unwrap_or(15).clamp(5, 30) * 60;
        let expires_at = c.ts + ttl_secs;
        // Include codes within their expiry window (or up to 15 min old)
        if now_ts > expires_at + 120 {
            continue;
        }
        let service = clean_service_name(&c.from_name, &c.from_email, &c.subject);
        let key = service.to_ascii_lowercase();
        if let Some(existing) = by_service.get_mut(&key) {
            existing.attempt_count += 1;
            if c.ts > existing.ts {
                existing.code = code;
                existing.thread_id = c.thread_id.clone();
                existing.msg_id = c.msg_id.clone();
                existing.ts = c.ts;
                existing.expires_at = expires_at;
                existing.verify_url = verify_url;
            }
        } else {
            order.push(key.clone());
            by_service.insert(
                key,
                OtpInfo {
                    code,
                    service,
                    account_id: c.account_id.clone(),
                    account_label: c.account_label.clone(),
                    thread_id: c.thread_id.clone(),
                    msg_id: c.msg_id.clone(),
                    ts: c.ts,
                    expires_at,
                    attempt_count: 1,
                    verify_url,
                },
            );
        }
    }

    let mut out: Vec<OtpInfo> = order
        .into_iter()
        .filter_map(|k| by_service.remove(&k))
        .collect();
    out.sort_by(|a, b| b.ts.cmp(&a.ts));
    out
}

fn clean_service_name(from_name: &str, from_email: &str, subject: &str) -> String {
    let name = from_name.trim().trim_matches('"');
    if !name.is_empty() && !name.contains('@') && name.len() <= 28 {
        return name.to_string();
    }
    let sub_low = subject.to_ascii_lowercase();
    for known in ["OpenRouter", "Luma", "GitHub", "Google", "Stripe", "Linear", "Vercel", "Discord", "Steam"] {
        if sub_low.contains(&known.to_ascii_lowercase()) {
            return known.to_string();
        }
    }
    let dom = from_email
        .split('@')
        .nth(1)
        .unwrap_or("Account")
        .split('.')
        .next()
        .unwrap_or("Account");
    let mut chars = dom.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => "Account".into(),
    }
}

fn parse_expiry_minutes(body_low: &str) -> Option<i64> {
    for pat in ["expires in ", "valid for ", "expire in "] {
        if let Some(pos) = body_low.find(pat) {
            let rest = &body_low[pos + pat.len()..];
            let num_str: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = num_str.parse::<i64>() {
                let after = rest[num_str.len()..].trim_start();
                if after.starts_with("min") {
                    return Some(n.clamp(2, 60));
                }
                if after.starts_with("hour") || after.starts_with("hr") {
                    return Some((n * 60).clamp(15, 60));
                }
            }
        }
    }
    None
}

fn extract_verify_url(body: &str) -> Option<String> {
    for tok in body.split_whitespace() {
        let clean = tok.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '"' | '\'' | '.' | ','));
        if clean.starts_with("https://") {
            let low = clean.to_ascii_lowercase();
            if low.contains("verify") || low.contains("confirm") || low.contains("magic") || low.contains("signin") || low.contains("onefactor") {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn is_plausible_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| matches!(c, '.' | ',' | ':' | ';' | '!' | '?' | '(' | ')' | '[' | ']' | '"' | '\''));
    if trimmed.is_empty() {
        return None;
    }
    // Reject order numbers (#1234), dollar amounts ($149), phone prefixes (+1)
    if trimmed.starts_with('#') || trimmed.starts_with('$') || trimmed.starts_with('+') {
        return None;
    }
    // Allow 4–8 pure digits, or `NNN-NNN` / `NNNN-NNNN`
    if (4..=8).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        // Reject common calendar years
        if trimmed.len() == 4 {
            if let Ok(yr) = trimmed.parse::<u32>() {
                if (1990..=2035).contains(&yr) {
                    return None;
                }
            }
        }
        return Some(trimmed.to_string());
    }
    if let Some((a, b)) = trimmed.split_once('-') {
        if a.len() == 3 && b.len() == 3 && a.bytes().all(|x| x.is_ascii_digit()) && b.bytes().all(|x| x.is_ascii_digit()) {
            return Some(format!("{a}{b}"));
        }
    }
    None
}

fn exact_standalone_code(line: &str) -> Option<String> {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() > 10 {
        return None;
    }
    is_plausible_code(&compact)
}

fn find_code_in_text(text: &str, in_subject: bool) -> Option<String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        // Skip tokens right after "in" ("expires in 10 minutes") or "#" or "order"
        if i > 0 {
            let prev = tokens[i - 1].to_ascii_lowercase();
            if matches!(prev.as_str(), "order" | "invoice" | "receipt" | "ticket" | "port" | "call" | "at" | "+1") {
                continue;
            }
        }
        if let Some(code) = is_plausible_code(tok) {
            if in_subject || code.len() >= 5 {
                return Some(code);
            }
        }
    }
    None
}

fn find_code_near_keyword(body: &str) -> Option<String> {
    let low = body.to_ascii_lowercase();
    for kw in [
        "code is ",
        "code: ",
        "code:\n",
        "code is:",
        "otp is ",
        "otp: ",
        "passcode is ",
        "passcode: ",
        "pin is ",
        "pin: ",
    ] {
        if let Some(pos) = low.find(kw) {
            let after = &body[pos + kw.len()..];
            for tok in after.split_whitespace().take(4) {
                if let Some(code) = is_plausible_code(tok) {
                    return Some(code);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_real_inbox_otps_and_deduplicates_repeats() {
        let now = 1_795_675_000;
        let candidates = vec![
            OtpCandidate {
                msg_id: "m1".into(),
                thread_id: "t1".into(),
                account_id: "personal".into(),
                account_label: "Personal".into(),
                from_name: "OpenRouter".into(),
                from_email: "notifications@openrouter.ai".into(),
                subject: "772190 is your verification code".into(),
                body_text: "772190 is your OTP code for OpenRouter.".into(),
                ts: now - 60,
            },
            OtpCandidate {
                msg_id: "m0".into(),
                thread_id: "t0".into(),
                account_id: "personal".into(),
                account_label: "Personal".into(),
                from_name: "OpenRouter".into(),
                from_email: "notifications@openrouter.ai".into(),
                subject: "260241 is your verification code".into(),
                body_text: "260241 is your OTP code for OpenRouter.".into(),
                ts: now - 300,
            },
            OtpCandidate {
                msg_id: "m2".into(),
                thread_id: "t2".into(),
                account_id: "mit".into(),
                account_label: "MIT".into(),
                from_name: "Boat Hackathon".into(),
                from_email: "travis@codemkrs.com".into(),
                subject: "Your BoatBuilder boarding code".into(),
                body_text: "Your boarding code is 287143. It expires in 10 minutes.".into(),
                ts: now - 120,
            },
            // Must NOT match receipts or login alerts
            OtpCandidate {
                msg_id: "m3".into(),
                thread_id: "t3".into(),
                account_id: "personal".into(),
                account_label: "Personal".into(),
                from_name: "OpenRouter, Inc".into(),
                from_email: "invoice+statements@openrouter.ai".into(),
                subject: "Your receipt from OpenRouter, Inc #2189-9234".into(),
                body_text: "Receipt #2189-9234 for $26.49 paid on November 26, 2026.".into(),
                ts: now - 30,
            },
        ];

        let active = detect_active_otps(&candidates, now);
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].service, "OpenRouter");
        assert_eq!(active[0].code, "772190");
        assert_eq!(active[0].attempt_count, 2);
        assert_eq!(active[1].service, "Boat Hackathon");
        assert_eq!(active[1].code, "287143");
        assert_eq!(active[1].expires_at, (now - 120) + 600);
    }

    #[test]
    fn extracts_standalone_line_and_hyphenated_codes() {
        assert_eq!(
            extract_otp_code("492605 is your Luma sign-in code", "492605\nis your Luma sign-in code.").unwrap().0,
            "492605"
        );
        assert_eq!(
            extract_otp_code("Your sign-in code", "Use this verification code:\n\n842-193\n\nExpires in 5 minutes.").unwrap().0,
            "842193"
        );
        assert!(extract_otp_code("New login detected (Location: United States)", "We detected a new login in 2026.").is_none());
    }
}
