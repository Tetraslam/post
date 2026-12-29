//! Contacts index helpers, relevance ranking, and scope-gated directory lookups
//! (Microsoft Graph `/me/people` & `/users`, Exchange EWS `ResolveNames`, Google People API).

use crate::auth;
use crate::model::{ContactSuggestion, DirectoryCapability, Provider};
use anyhow::Result;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

pub type EwsTokenCache = Mutex<HashMap<String, (String, i64)>>;

#[derive(Debug, Clone, Default)]
pub struct DirectoryContact {
    pub email: String,
    pub name: String,
    pub job_title: Option<String>,
    pub department: Option<String>,
    pub office_location: Option<String>,
    pub company: Option<String>,
    pub directory_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContactRow {
    pub account_id: String,
    pub email: String,
    pub display_name: String,
    pub sent_count: i64,
    pub recv_count: i64,
    pub last_sent_ts: i64,
    pub last_recv_ts: i64,
    pub source: String,
    pub job_title: Option<String>,
    pub department: Option<String>,
    pub office_location: Option<String>,
    pub company: Option<String>,
}

/// Extract `(lowercase_email, clean_display_name)` from a header value like
/// `"Alice Smith" <alice@example.org>` or `alice@example.org`.
pub fn parse_address_pair(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (name_part, email_part) = if let (Some(a), Some(b)) = (trimmed.find('<'), trimmed.rfind('>')) {
        if b > a {
            (&trimmed[..a], &trimmed[a + 1..b])
        } else {
            ("", trimmed)
        }
    } else {
        ("", trimmed)
    };

    let email = email_part
        .trim()
        .trim_matches(|c| c == '<' || c == '>' || c == '"' || c == '\'' || c == ',')
        .to_ascii_lowercase();
    if !is_valid_email(&email) {
        return None;
    }
    let name = clean_display_name(name_part, &email);
    Some((email, name))
}

pub fn is_valid_email(email: &str) -> bool {
    if email.len() < 5 || email.len() > 254 {
        return false;
    }
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.len() < 3 || !domain.contains('.') || domain.contains('@') {
        return false;
    }
    !domain.starts_with('.') && !domain.ends_with('.')
}

pub fn clean_display_name(raw: &str, email: &str) -> String {
    let s = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '<' || c == '>' || c == ',')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if s.is_empty() || s.eq_ignore_ascii_case(email) {
        String::new()
    } else {
        s
    }
}

pub fn is_better_display_name(existing: &str, candidate: &str, email: &str) -> bool {
    let cand = clean_display_name(candidate, email);
    if cand.is_empty() {
        return false;
    }
    let cur = clean_display_name(existing, email);
    if cur.is_empty() {
        return true;
    }
    // Prefer multi-word human names over single-word handles or local-part strings
    let cur_words = cur.split_whitespace().count();
    let cand_words = cand.split_whitespace().count();
    if cand_words > cur_words && !cand.contains('@') {
        return true;
    }
    if cur.contains('@') && !cand.contains('@') {
        return true;
    }
    // Prefer properly cased names over all-lowercase or all-uppercase strings
    let cur_flat = cur.chars().all(|c| !c.is_alphabetic() || c.is_lowercase())
        || cur.chars().all(|c| !c.is_alphabetic() || c.is_uppercase());
    let cand_mixed = cand.chars().any(char::is_uppercase) && cand.chars().any(char::is_lowercase);
    if cur_flat && cand_mixed && cand_words >= cur_words {
        return true;
    }
    false
}

/// Detect automated / notification / no-reply senders so they don't crowd real people at the top.
pub fn is_automated_sender(email: &str, display_name: &str) -> bool {
    let low = email.to_ascii_lowercase();
    let Some((local, domain)) = low.split_once('@') else {
        return false;
    };

    const EXACT_OR_PREFIX: &[&str] = &[
        "noreply",
        "no-reply",
        "no_reply",
        "donotreply",
        "do-not-reply",
        "do_not_reply",
        "mailer-daemon",
        "postmaster",
        "bounce",
        "bounces",
        "notifications",
        "notification",
        "notify",
        "alerts",
        "alert",
        "newsletter",
        "newsletters",
        "digest",
        "automated",
        "auto-confirm",
        "autoconfirm",
        "receipts",
        "billing",
        "invoices",
        "invoice",
        "marketing",
        "promo",
        "promotions",
        "unsubscribe",
        "calendar-notification",
        "comments-noreply",
        "messages-noreply",
        "drive-shares-dm-noreply",
        "invitations",
        "updates",
        "robot",
        "daemon",
        "system",
        "reply-",
        "replies-",
        "mail-noreply",
    ];
    for pat in EXACT_OR_PREFIX {
        if local == *pat
            || local.starts_with(&format!("{pat}+"))
            || local.starts_with(&format!("{pat}-"))
            || local.starts_with(&format!("{pat}_"))
            || local.starts_with(&format!("{pat}."))
            || (pat.ends_with('-') && local.starts_with(*pat))
        {
            return true;
        }
    }
    if local.contains("noreply") || local.contains("no-reply") || local.contains("donotreply") {
        return true;
    }
    // VERP / tokenized reply addresses (e.g. reply+a1b2c3d4e5f6...)
    if local.len() >= 28 && local.chars().filter(|c| c.is_ascii_digit()).count() >= 8 {
        return true;
    }

    const AUTO_SUBDOMAINS: &[&str] = &[
        "mail.",
        "email.",
        "notify.",
        "notifications.",
        "bounce.",
        "bounces.",
        "em.",
        "e.",
        "mg.",
        "mailer.",
        "sendgrid.",
        "amazonses.",
        "mailchimp.",
        "newsletter.",
        "alerts.",
    ];
    if AUTO_SUBDOMAINS.iter().any(|sub| domain.starts_with(sub)) {
        return true;
    }

    // Newsletter and bulk-mail hosts: the address is a publication, however human the name looks.
    const BULK_DOMAINS: &[&str] = &[
        "substack.com",
        "beehiiv.com",
        "mailchimpapp.com",
        "ghost.io",
        "buttondown.email",
        "convertkit.com",
        "medium.com",
        "luma-mail.com",
        "meetup.com",
        "eventbrite.com",
        "github.com",
        "linkedin.com",
        "facebookmail.com",
        "quora.com",
    ];
    if BULK_DOMAINS.iter().any(|d| domain == *d || domain.ends_with(&format!(".{d}"))) {
        return true;
    }

    let name_low = display_name.to_ascii_lowercase();
    if name_low.contains("no-reply") || name_low.contains("noreply") || name_low.contains("do not reply") {
        return true;
    }

    false
}

/// Merge candidate rows by lowercase email, compute relevance score against `query` and `sending_account_id`,
/// and return top `limit` sorted suggestions.
pub fn rank_suggestions(
    rows: &[ContactRow],
    query: &str,
    sending_account_id: Option<&str>,
    now_ts: i64,
    limit: usize,
) -> Vec<ContactSuggestion> {
    let q_norm = query.trim().to_ascii_lowercase();
    let q_tokens: Vec<&str> = q_norm
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|t| !t.is_empty())
        .collect();
    let send_acct = sending_account_id
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let send_domain = send_acct
        .as_deref()
        .and_then(|a| a.split('@').nth(1))
        .map(String::from);

    struct Merged {
        email: String,
        name: String,
        sent_count: i64,
        recv_count: i64,
        last_sent_ts: i64,
        last_recv_ts: i64,
        same_acct_sent: i64,
        same_acct_recv: i64,
        same_account: bool,
        has_mail: bool,
        has_dir: bool,
        job_title: Option<String>,
        department: Option<String>,
        office_location: Option<String>,
        company: Option<String>,
    }

    let mut by_email: HashMap<String, Merged> = HashMap::new();
    for r in rows {
        let email = r.email.trim().to_ascii_lowercase();
        if email.is_empty() {
            continue;
        }
        let is_same_acct = send_acct.as_deref() == Some(r.account_id.as_str());
        let is_dir_only = r.source == "directory";
        // Directory results are strictly scoped to the sending account.
        if is_dir_only && send_acct.is_some() && !is_same_acct {
            continue;
        }

        let entry = by_email.entry(email.clone()).or_insert_with(|| Merged {
            email: email.clone(),
            name: String::new(),
            sent_count: 0,
            recv_count: 0,
            last_sent_ts: 0,
            last_recv_ts: 0,
            same_acct_sent: 0,
            same_acct_recv: 0,
            same_account: false,
            has_mail: false,
            has_dir: false,
            job_title: None,
            department: None,
            office_location: None,
            company: None,
        });

        if is_better_display_name(&entry.name, &r.display_name, &email) {
            entry.name = clean_display_name(&r.display_name, &email);
        }
        entry.sent_count += r.sent_count;
        entry.recv_count += r.recv_count;
        entry.last_sent_ts = entry.last_sent_ts.max(r.last_sent_ts);
        entry.last_recv_ts = entry.last_recv_ts.max(r.last_recv_ts);
        if is_same_acct {
            entry.same_account = true;
            entry.same_acct_sent += r.sent_count;
            entry.same_acct_recv += r.recv_count;
        }
        if r.source == "mail" || r.source == "both" || r.sent_count > 0 || r.recv_count > 0 {
            entry.has_mail = true;
        }
        if (r.source == "directory" || r.source == "both") && (send_acct.is_none() || is_same_acct) {
            entry.has_dir = true;
            if entry.job_title.is_none() {
                entry.job_title = r.job_title.clone().filter(|s| !s.trim().is_empty());
            }
            if entry.department.is_none() {
                entry.department = r.department.clone().filter(|s| !s.trim().is_empty());
            }
            if entry.office_location.is_none() {
                entry.office_location = r.office_location.clone().filter(|s| !s.trim().is_empty());
            }
            if entry.company.is_none() {
                entry.company = r.company.clone().filter(|s| !s.trim().is_empty());
            }
        }
    }

    let mut scored: Vec<(f64, i64, ContactSuggestion)> = Vec::with_capacity(by_email.len());
    for m in by_email.into_values() {
        let match_score = match_quality_score(
            &m.email,
            &m.name,
            m.department.as_deref(),
            m.job_title.as_deref(),
            &q_norm,
            &q_tokens,
        );
        if !q_norm.is_empty() && match_score <= 0.0 {
            continue;
        }

        let mut score = match_score;

        // 1. Written-to people strongly outrank receive-only senders
        if m.sent_count > 0 {
            let days_sent = ((now_ts - m.last_sent_ts).max(0) as f64) / 86400.0;
            score += 150.0;
            score += 32.0 * (1.0 + m.sent_count as f64).ln();
            score += 85.0 / (1.0 + days_sent / 30.0);
        }

        // 2. Received-from contribution (smaller than written-to)
        if m.recv_count > 0 {
            let days_recv = ((now_ts - m.last_recv_ts).max(0) as f64) / 86400.0;
            score += 12.0 * (1.0 + m.recv_count as f64).ln();
            score += 28.0 / (1.0 + days_recv / 30.0);
        }

        // 3. Directory presence for the sending account
        if m.has_dir {
            score += 48.0;
        }

        // 4. Account & domain affinity
        if m.same_account {
            score += 50.0;
            if m.same_acct_sent > 0 {
                score += 20.0;
            }
        }
        if let Some(dom) = &send_domain {
            if m.email.ends_with(&format!("@{dom}")) {
                score += 18.0;
            }
        }

        // 5. Demote automated / no-reply senders unless the user has actually written to them
        if m.sent_count == 0 && !m.has_dir && is_automated_sender(&m.email, &m.name) {
            score -= 480.0;
        }

        // 6. Someone who has mailed many times and never once been answered is a publication, not a
        //    correspondent, whatever the address looks like.
        if m.sent_count == 0 && !m.has_dir && m.recv_count >= 6 {
            score -= 140.0;
        }

        let last_ts_raw = m.last_sent_ts.max(m.last_recv_ts);
        let last_ts = if last_ts_raw > 0 { Some(last_ts_raw) } else { None };
        let source = match (m.has_mail, m.has_dir) {
            (true, true) => "both",
            (false, true) => "directory",
            _ => "mail",
        }
        .to_string();

        scored.push((
            score,
            last_ts_raw,
            ContactSuggestion {
                email: m.email,
                name: m.name,
                source,
                sent_count: m.sent_count,
                recv_count: m.recv_count,
                last_ts,
                job_title: m.job_title,
                department: m.department,
                office_location: m.office_location,
                company: m.company,
                same_account: m.same_account,
            },
        ));
    }

    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.email.cmp(&b.2.email))
    });
    scored.truncate(limit);
    scored.into_iter().map(|(_, _, c)| c).collect()
}

fn match_quality_score(
    email: &str,
    name: &str,
    department: Option<&str>,
    job_title: Option<&str>,
    q_norm: &str,
    q_tokens: &[&str],
) -> f64 {
    if q_norm.is_empty() {
        return 10.0;
    }
    let name_low = name.to_ascii_lowercase();
    let local = email.split('@').next().unwrap_or(email);
    let dept_low = department.unwrap_or("").to_ascii_lowercase();
    let title_low = job_title.unwrap_or("").to_ascii_lowercase();

    if email == q_norm {
        return 220.0;
    }

    let name_words: Vec<&str> = name_low
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let email_words: Vec<&str> = email
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();

    // Every query token must match somewhere in email, name, department, or title
    let mut all_prefix = true;
    for tok in q_tokens {
        let in_name_prefix = name_words.iter().any(|w| w.starts_with(tok));
        let in_email_prefix = email_words.iter().any(|w| w.starts_with(tok)) || email.starts_with(tok);
        let in_any = in_name_prefix
            || in_email_prefix
            || email.contains(tok)
            || name_low.contains(tok)
            || dept_low.contains(tok)
            || title_low.contains(tok);
        if !in_any {
            return 0.0;
        }
        if !in_name_prefix && !in_email_prefix {
            all_prefix = false;
        }
    }

    if local.starts_with(q_norm) {
        return 125.0;
    }
    if name_low.starts_with(q_norm) {
        return 120.0;
    }
    if name_words.iter().any(|w| w.starts_with(q_norm)) {
        return 95.0;
    }
    if all_prefix {
        return 85.0;
    }
    if email.contains(q_norm) || name_low.contains(q_norm) {
        return 45.0;
    }
    // Matched via department/job_title or multi-token substring
    25.0
}

// ───────────────────────────────────────────────────────────── Directory capabilities & remote lookups

pub fn directory_capability(account_id: &str, provider: Provider) -> DirectoryCapability {
    let mut active = Vec::new();
    let mut missing = Vec::new();

    match provider {
        Provider::M365Graph => {
            if let Ok(tok) = auth::load_token(account_id) {
                let scopes = auth::token_scopes(&tok);
                if scopes.contains("people.read") {
                    active.push("graph:/me/people".into());
                } else {
                    missing.push("https://graph.microsoft.com/People.Read".into());
                }
                if scopes.contains("user.readbasic.all")
                    || scopes.contains("user.read.all")
                    || scopes.contains("directory.read.all")
                {
                    active.push("graph:/users".into());
                } else {
                    missing.push("https://graph.microsoft.com/User.ReadBasic.All".into());
                }
                if scopes.contains("ews.accessasuser.all") {
                    active.push("ews:ResolveNames".into());
                }
            } else {
                missing.push("token unavailable".into());
            }
        }
        Provider::Gmail => {
            if let Ok(tok) = auth::load_token(account_id) {
                let scopes = auth::token_scopes(&tok);
                if scopes.contains("contacts.readonly") || scopes.contains("contacts") {
                    active.push("google:people:searchContacts".into());
                } else {
                    missing.push("https://www.googleapis.com/auth/contacts.readonly".into());
                }
                if scopes.contains("contacts.other.readonly") {
                    active.push("google:otherContacts:search".into());
                } else {
                    missing.push("https://www.googleapis.com/auth/contacts.other.readonly".into());
                }
                if scopes.contains("directory.readonly") {
                    active.push("google:people:searchDirectoryPeople".into());
                } else {
                    missing.push("https://www.googleapis.com/auth/directory.readonly".into());
                }
            } else {
                missing.push("token unavailable".into());
            }
        }
        Provider::M365Imap => {
            // No Microsoft Graph here. Exchange's own directory lookup needs no Graph approval; whether
            // this organisation allows it is only known by trying, and a refusal is remembered for a while.
            if auth::load_token(account_id).is_ok() {
                active.push("ews:ResolveNames".into());
            } else {
                missing.push("token unavailable".into());
            }
        }
        Provider::Demo => {}
    }

    DirectoryCapability {
        account_id: account_id.to_string(),
        provider,
        remote_enabled: !active.is_empty(),
        active_backends: active,
        missing_scopes: missing,
    }
}

/// Search the sending account's remote directory using only scopes already granted to its token.
/// Never initiates re-consent or OAuth. Never touches Microsoft Graph for `M365Imap`.
pub async fn search_directory(
    http: &reqwest::Client,
    ews_cache: &EwsTokenCache,
    account_id: &str,
    provider: Provider,
    query: &str,
) -> Result<Vec<DirectoryContact>> {
    let q = query.trim();
    if q.len() < 2 {
        return Ok(Vec::new());
    }
    match provider {
        Provider::M365Graph => search_m365_directory(http, ews_cache, account_id, q).await,
        Provider::Gmail => search_google_people(http, account_id, q).await,
        Provider::M365Imap => search_ews_resolve_names(http, ews_cache, account_id, q).await,
        Provider::Demo => Ok(Vec::new()),
    }
}

/// Lazily fetch directory metadata (title, department, office) for a single address.
pub async fn lookup_directory_profile(
    http: &reqwest::Client,
    ews_cache: &EwsTokenCache,
    account_id: &str,
    provider: Provider,
    email: &str,
) -> Result<Option<DirectoryContact>> {
    let target = email.trim().to_ascii_lowercase();
    if !is_valid_email(&target) {
        return Ok(None);
    }
    match provider {
        Provider::M365Graph => {
            let tok = auth::valid_access_token(http, account_id).await?;
            let scopes = auth::token_scopes(&tok);
            if scopes.contains("user.readbasic.all")
                || scopes.contains("user.read.all")
                || scopes.contains("directory.read.all")
            {
                let url = format!(
                    "https://graph.microsoft.com/v1.0/users/{}?$select=id,displayName,mail,userPrincipalName,jobTitle,department,officeLocation,companyName",
                    urlencoding::encode(&target)
                );
                if let Ok(resp) = http.get(&url).bearer_auth(&tok.access_token).send().await {
                    if resp.status().is_success() {
                        if let Ok(val) = resp.json::<Value>().await {
                            if let Some(c) = parse_graph_user(&val) {
                                return Ok(Some(c));
                            }
                        }
                    }
                }
            }
            if scopes.contains("ews.accessasuser.all") {
                if let Ok(list) = search_ews_resolve_names(http, ews_cache, account_id, &target).await {
                    if let Some(hit) = list.into_iter().find(|c| c.email == target) {
                        return Ok(Some(hit));
                    }
                }
            }
            Ok(None)
        }
        Provider::Gmail => {
            let hits = search_google_people(http, account_id, &target).await?;
            Ok(hits.into_iter().find(|c| c.email == target))
        }
        Provider::M365Imap => {
            let list = search_ews_resolve_names(http, ews_cache, account_id, &target).await?;
            Ok(list.into_iter().find(|c| c.email == target))
        }
        Provider::Demo => Ok(None),
    }
}

async fn search_m365_directory(
    http: &reqwest::Client,
    ews_cache: &EwsTokenCache,
    account_id: &str,
    query: &str,
) -> Result<Vec<DirectoryContact>> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let scopes = auth::token_scopes(&tok);
    let mut out: Vec<DirectoryContact> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let clean_q = query.replace('"', " ");
    let mut used_graph_users = false;

    if scopes.contains("people.read") {
        let url = format!(
            "https://graph.microsoft.com/v1.0/me/people?$search=\"{}\"&$top=15",
            urlencoding::encode(&clean_q)
        );
        if let Ok(resp) = http.get(&url).bearer_auth(&tok.access_token).send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(arr) = val["value"].as_array() {
                        for item in arr {
                            if let Some(c) = parse_graph_person(item) {
                                if seen.insert(c.email.clone()) {
                                    out.push(c);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if scopes.contains("user.readbasic.all")
        || scopes.contains("user.read.all")
        || scopes.contains("directory.read.all")
    {
        used_graph_users = true;
        let search_expr = format!("\"displayName:{clean_q}\" OR \"mail:{clean_q}\"");
        let url = format!(
            "https://graph.microsoft.com/v1.0/users?$search={}&$top=15&$select=id,displayName,mail,userPrincipalName,jobTitle,department,officeLocation,companyName",
            urlencoding::encode(&search_expr)
        );
        if let Ok(resp) = http
            .get(&url)
            .bearer_auth(&tok.access_token)
            .header("ConsistencyLevel", "eventual")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(arr) = val["value"].as_array() {
                        for item in arr {
                            if let Some(c) = parse_graph_user(item) {
                                if seen.insert(c.email.clone()) {
                                    out.push(c);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Exchange Web Services GAL / Contacts lookup works with the already-granted EWS.AccessAsUser.All scope!
    if !used_graph_users && scopes.contains("ews.accessasuser.all") {
        if let Ok(list) = search_ews_resolve_names(http, ews_cache, account_id, query).await {
            for c in list {
                if seen.insert(c.email.clone()) {
                    out.push(c);
                }
            }
        }
    }

    Ok(out)
}

fn parse_graph_person(item: &Value) -> Option<DirectoryContact> {
    let email = item["scoredEmailAddresses"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|a| a["address"].as_str())
        .or_else(|| item["userPrincipalName"].as_str())?
        .trim()
        .to_ascii_lowercase();
    if !is_valid_email(&email) {
        return None;
    }
    let name = clean_display_name(item["displayName"].as_str().unwrap_or(""), &email);
    Some(DirectoryContact {
        email,
        name,
        job_title: opt_non_empty(item["jobTitle"].as_str()),
        department: opt_non_empty(item["department"].as_str()),
        office_location: opt_non_empty(item["officeLocation"].as_str()),
        company: opt_non_empty(item["companyName"].as_str()),
        directory_id: opt_non_empty(item["id"].as_str()),
    })
}

fn parse_graph_user(item: &Value) -> Option<DirectoryContact> {
    let email = item["mail"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| item["userPrincipalName"].as_str())?
        .trim()
        .to_ascii_lowercase();
    if !is_valid_email(&email) {
        return None;
    }
    let name = clean_display_name(item["displayName"].as_str().unwrap_or(""), &email);
    Some(DirectoryContact {
        email,
        name,
        job_title: opt_non_empty(item["jobTitle"].as_str()),
        department: opt_non_empty(item["department"].as_str()),
        office_location: opt_non_empty(item["officeLocation"].as_str()),
        company: opt_non_empty(item["companyName"].as_str()),
        directory_id: opt_non_empty(item["id"].as_str()),
    })
}

/// A person's directory photo as 96 by 96 RGBA, or None when the directory has none (or this
/// account has no directory). Kept on disk either way, so each person is asked about once.
pub async fn contact_photo(
    http: &reqwest::Client,
    ews_cache: &EwsTokenCache,
    account_id: &str,
    provider: Provider,
    email: &str,
) -> Result<Option<Vec<u8>>> {
    use sha2::{Digest, Sha256};
    const SIDE: u32 = 96;
    let email = email.trim().to_ascii_lowercase();
    if !is_valid_email(&email) || provider == Provider::Demo {
        return Ok(None);
    }
    let mut h = Sha256::new();
    h.update(account_id.as_bytes());
    h.update([0]);
    h.update(email.as_bytes());
    let name: String = h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect();
    let dir = auth::data_dir().join("photos");
    std::fs::create_dir_all(&dir)?;
    let (have, none) = (dir.join(format!("{name}.rgba")), dir.join(format!("{name}.none")));
    if let Ok(bytes) = std::fs::read(&have) {
        if bytes.len() == (SIDE * SIDE * 4) as usize {
            return Ok(Some(bytes));
        }
    }
    if let Ok(meta) = std::fs::metadata(&none) {
        let fresh = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age.as_secs() < 14 * 86400);
        if fresh {
            return Ok(None);
        }
    }
    let raw = if provider == Provider::Gmail {
        match google_photo_bytes(http, account_id, &email).await? {
            Some(raw) => raw,
            None => {
                let _ = std::fs::write(&none, b"");
                return Ok(None);
            }
        }
    } else {
        let token = get_cached_ews_token(http, ews_cache, account_id).await?;
        let url = format!(
            "https://outlook.office365.com/EWS/Exchange.asmx/s/GetUserPhoto?email={}&size=HR120x120",
            urlencoding::encode(&email)
        );
        let resp = http.get(&url).bearer_auth(&token).timeout(std::time::Duration::from_secs(8)).send().await?;
        if !resp.status().is_success() {
            tracing::debug!("no directory photo: {}", resp.status());
            // only "this person has none" is worth remembering; a refusal or an outage is not
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                let _ = std::fs::write(&none, b"");
            }
            return Ok(None);
        }
        resp.bytes().await?.to_vec()
    };
    let Ok(img) = image::load_from_memory(&raw) else {
        let _ = std::fs::write(&none, b"");
        return Ok(None);
    };
    let rgba = img.resize_to_fill(SIDE, SIDE, image::imageops::FilterType::Triangle).to_rgba8().into_raw();
    let _ = std::fs::write(&have, &rgba);
    Ok(Some(rgba))
}

/// A person's own picture from Google: your contacts first, then people you have corresponded
/// with, then your organisation's directory. Google's generated letter-on-a-colour pictures
/// are not pictures of anyone and are skipped.
async fn google_photo_bytes(http: &reqwest::Client, account_id: &str, email: &str) -> Result<Option<Vec<u8>>> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let scopes = auth::token_scopes(&tok);
    let q = urlencoding::encode(email);
    let mut tries: Vec<(String, &str, bool)> = Vec::new();
    if scopes.contains("contacts.readonly") || scopes.contains("contacts") {
        tries.push((format!("https://people.googleapis.com/v1/people:searchContacts?query={q}&readMask=emailAddresses,photos&pageSize=5"), "results", true));
    }
    if scopes.contains("contacts.other.readonly") {
        tries.push((format!("https://people.googleapis.com/v1/otherContacts:search?query={q}&readMask=emailAddresses,photos&pageSize=5"), "results", true));
    }
    if scopes.contains("directory.readonly") {
        tries.push((
            format!("https://people.googleapis.com/v1/people:searchDirectoryPeople?query={q}&readMask=emailAddresses,photos&sources=DIRECTORY_SOURCE_TYPE_DOMAIN_PROFILE&pageSize=5"),
            "people",
            false,
        ));
    }
    for (url, list, nested) in tries {
        let Ok(resp) = http.get(&url).bearer_auth(&tok.access_token).timeout(std::time::Duration::from_secs(8)).send().await else { continue };
        if !resp.status().is_success() {
            tracing::debug!("google people photo lookup: {}", resp.status());
            continue;
        }
        let Ok(val) = resp.json::<Value>().await else { continue };
        for item in val[list].as_array().map(Vec::as_slice).unwrap_or_default() {
            let person = if nested { &item["person"] } else { item };
            if let Some(photo) = google_photo_url(person, email) {
                // ask for the size we draw, not the thumbnail default
                let sized = if photo.contains('=') { photo } else { format!("{photo}=s192") };
                if let Ok(r) = http.get(&sized).timeout(std::time::Duration::from_secs(8)).send().await {
                    if r.status().is_success() {
                        return Ok(Some(r.bytes().await?.to_vec()));
                    }
                }
            }
        }
    }
    Ok(None)
}

/// The picture a person chose, if this is the person with that address and they chose one.
fn google_photo_url(person: &Value, email: &str) -> Option<String> {
    let theirs = person["emailAddresses"].as_array()?.iter().any(|e| e["value"].as_str().is_some_and(|v| v.eq_ignore_ascii_case(email)));
    if !theirs {
        return None;
    }
    person["photos"]
        .as_array()?
        .iter()
        .find(|p| !p["default"].as_bool().unwrap_or(false))
        .and_then(|p| p["url"].as_str())
        .map(String::from)
}

async fn get_cached_ews_token(
    http: &reqwest::Client,
    ews_cache: &EwsTokenCache,
    account_id: &str,
) -> Result<String> {
    let now = chrono::Utc::now().timestamp();
    if let Ok(guard) = ews_cache.lock() {
        if let Some((tok, exp)) = guard.get(account_id) {
            if *exp > now + 120 && !tok.is_empty() {
                return Ok(tok.clone());
            }
            // an empty token is a remembered refusal: don't ask again on every keystroke
            if tok.is_empty() && *exp > now {
                anyhow::bail!("directory lookup was refused for this account recently");
            }
        }
    }
    match auth::ews_access_token(http, account_id).await {
        Ok((tok, exp)) => {
            if let Ok(mut guard) = ews_cache.lock() {
                guard.insert(account_id.to_string(), (tok.clone(), exp));
            }
            Ok(tok)
        }
        Err(e) => {
            if let Ok(mut guard) = ews_cache.lock() {
                guard.insert(account_id.to_string(), (String::new(), now + 900));
            }
            Err(e)
        }
    }
}

async fn search_ews_resolve_names(
    http: &reqwest::Client,
    ews_cache: &EwsTokenCache,
    account_id: &str,
    query: &str,
) -> Result<Vec<DirectoryContact>> {
    let token = get_cached_ews_token(http, ews_cache, account_id).await?;
    let soap = build_ews_resolve_names_soap(query);
    let resp = http
        .post("https://outlook.office365.com/EWS/Exchange.asmx")
        .bearer_auth(&token)
        .header("Content-Type", "text/xml; charset=utf-8")
        .timeout(std::time::Duration::from_secs(8))
        .body(soap)
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let xml = resp.text().await?;
    Ok(parse_ews_resolve_names_xml(&xml))
}

fn build_ews_resolve_names_soap(query: &str) -> String {
    let escaped = xml_escape(query.trim());
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<soap:Envelope xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"
               xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"
               xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types"
               xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/">
  <soap:Header>
    <t:RequestServerVersion Version="Exchange2013_SP1" />
  </soap:Header>
  <soap:Body>
    <m:ResolveNames ReturnFullContactData="true" SearchScope="ContactsActiveDirectory">
      <m:UnresolvedEntry>{escaped}</m:UnresolvedEntry>
    </m:ResolveNames>
  </soap:Body>
</soap:Envelope>"#
    )
}

/// Parse `<t:Resolution>` elements from an Exchange EWS `ResolveNames` SOAP response.
pub fn parse_ews_resolve_names_xml(xml: &str) -> Vec<DirectoryContact> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = xml;
    while let Some((block, after)) = next_xml_block(rest, "Resolution") {
        rest = after;
        let mailbox = first_xml_block(block, "Mailbox").unwrap_or("");
        let contact = first_xml_block(block, "Contact").unwrap_or("");

        let raw_email = first_xml_text(mailbox, "EmailAddress")
            .or_else(|| first_xml_text(contact, "Entry"))
            .unwrap_or_default();
        let email = raw_email
            .trim()
            .strip_prefix("SMTP:")
            .or_else(|| raw_email.trim().strip_prefix("smtp:"))
            .unwrap_or(raw_email.trim())
            .to_ascii_lowercase();
        if !is_valid_email(&email) || !seen.insert(email.clone()) {
            continue;
        }

        let raw_name = first_xml_text(contact, "DisplayName")
            .or_else(|| first_xml_text(mailbox, "Name"))
            .unwrap_or_default();
        let name = clean_display_name(&raw_name, &email);

        out.push(DirectoryContact {
            email,
            name,
            job_title: first_xml_text(contact, "JobTitle").and_then(|s| opt_non_empty(Some(&s))),
            department: first_xml_text(contact, "Department").and_then(|s| opt_non_empty(Some(&s))),
            office_location: first_xml_text(contact, "OfficeLocation").and_then(|s| opt_non_empty(Some(&s))),
            company: first_xml_text(contact, "CompanyName").and_then(|s| opt_non_empty(Some(&s))),
            directory_id: None,
        });
    }
    out
}

async fn search_google_people(
    http: &reqwest::Client,
    account_id: &str,
    query: &str,
) -> Result<Vec<DirectoryContact>> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let scopes = auth::token_scopes(&tok);
    let can_contacts = scopes.contains("contacts.readonly") || scopes.contains("contacts");
    let can_other = scopes.contains("contacts.other.readonly");
    let can_dir = scopes.contains("directory.readonly");
    if !can_contacts && !can_other && !can_dir {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let enc_q = urlencoding::encode(query);

    if can_contacts {
        let url = format!(
            "https://people.googleapis.com/v1/people:searchContacts?query={enc_q}&readMask=names,emailAddresses,organizations,locations&pageSize=15"
        );
        if let Ok(resp) = http.get(&url).bearer_auth(&tok.access_token).send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(arr) = val["results"].as_array() {
                        for item in arr {
                            if let Some(c) = parse_google_person(&item["person"]) {
                                if seen.insert(c.email.clone()) {
                                    out.push(c);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if can_other {
        let url = format!(
            "https://people.googleapis.com/v1/otherContacts:search?query={enc_q}&readMask=names,emailAddresses&pageSize=15"
        );
        if let Ok(resp) = http.get(&url).bearer_auth(&tok.access_token).send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(arr) = val["results"].as_array() {
                        for item in arr {
                            if let Some(c) = parse_google_person(&item["person"]) {
                                if seen.insert(c.email.clone()) {
                                    out.push(c);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if can_dir {
        let url = format!(
            "https://people.googleapis.com/v1/people:searchDirectoryPeople?query={enc_q}&readMask=names,emailAddresses,organizations,locations&sources=DIRECTORY_SOURCE_TYPE_DOMAIN_PROFILE&pageSize=15"
        );
        if let Ok(resp) = http.get(&url).bearer_auth(&tok.access_token).send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(arr) = val["people"].as_array() {
                        for person in arr {
                            if let Some(c) = parse_google_person(person) {
                                if seen.insert(c.email.clone()) {
                                    out.push(c);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(out)
}

fn parse_google_person(person: &Value) -> Option<DirectoryContact> {
    let email = person["emailAddresses"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|e| e["value"].as_str())?
        .trim()
        .to_ascii_lowercase();
    if !is_valid_email(&email) {
        return None;
    }
    let name = person["names"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|n| n["displayName"].as_str())
        .map(|s| clean_display_name(s, &email))
        .unwrap_or_default();
    let org = person["organizations"].as_array().and_then(|arr| arr.first());
    let loc = person["locations"].as_array().and_then(|arr| arr.first());
    Some(DirectoryContact {
        email,
        name,
        job_title: org.and_then(|o| opt_non_empty(o["title"].as_str())),
        department: org.and_then(|o| opt_non_empty(o["department"].as_str())),
        office_location: loc.and_then(|l| opt_non_empty(l["value"].as_str())),
        company: org.and_then(|o| opt_non_empty(o["name"].as_str())),
        directory_id: opt_non_empty(person["resourceName"].as_str()),
    })
}

fn opt_non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
}

/// Find the next `<[ns:]tag ...>inner</[ns:]tag>` block in `xml`.
fn next_xml_block<'a>(xml: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let mut search_from = 0usize;
    while search_from < xml.len() {
        let rel = xml[search_from..].find('<')?;
        let open_start = search_from + rel;
        let open_end = open_start + xml[open_start..].find('>')?;
        let head = &xml[open_start + 1..open_end];
        if !head.starts_with('/') && !head.ends_with('/') && !head.starts_with('?') {
            let full_name = head.split_whitespace().next().unwrap_or("");
            let local = full_name.rsplit(':').next().unwrap_or(full_name);
            if local == tag {
                let close_pat = format!("</{full_name}>");
                let after_open = open_end + 1;
                if let Some(close_rel) = xml[after_open..].find(&close_pat) {
                    let inner = &xml[after_open..after_open + close_rel];
                    let rest = &xml[after_open + close_rel + close_pat.len()..];
                    return Some((inner, rest));
                }
                return None;
            }
        }
        search_from = open_end + 1;
    }
    None
}

fn first_xml_block<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    next_xml_block(xml, tag).map(|(inner, _)| inner)
}

fn first_xml_text(xml: &str, tag: &str) -> Option<String> {
    let inner = first_xml_block(xml, tag)?;
    let trimmed = inner.trim();
    if trimmed.is_empty() || trimmed.contains('<') {
        return None;
    }
    Some(xml_unescape(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_row(
        acct: &str,
        email: &str,
        name: &str,
        sent: i64,
        recv: i64,
        last_sent: i64,
        last_recv: i64,
        source: &str,
    ) -> ContactRow {
        ContactRow {
            account_id: acct.into(),
            email: email.into(),
            display_name: name.into(),
            sent_count: sent,
            recv_count: recv,
            last_sent_ts: last_sent,
            last_recv_ts: last_recv,
            source: source.into(),
            job_title: None,
            department: None,
            office_location: None,
            company: None,
        }
    }

    #[test]
    fn parses_address_pairs_cleanly() {
        assert_eq!(
            parse_address_pair("\"Alice Rivera\" <Alice.Rivera@example.org>"),
            Some(("alice.rivera@example.org".into(), "Alice Rivera".into()))
        );
        assert_eq!(
            parse_address_pair("bob@example.edu"),
            Some(("bob@example.edu".into(), String::new()))
        );
        assert_eq!(parse_address_pair("not-an-email"), None);
    }

    #[test]
    fn ranks_written_to_above_receive_only_and_demotes_noreply() {
        let now = 1_760_000_000;
        let rows = vec![
            // High-volume automated notification sender (never written to)
            mk_row("me@example.edu", "noreply-alerts@service.example", "Alerts Bot", 0, 200, 0, now - 60, "mail"),
            // Mailed us many times, never once answered
            mk_row("me@example.edu", "alex.inbound@example.edu", "Alex Inbound", 0, 30, 0, now - 120, "mail"),
            // Human we wrote to recently
            mk_row("me@example.edu", "alex.friend@example.edu", "Alex Friend", 3, 2, now - 3600, now - 7200, "mail"),
            // Directory colleague never emailed before
            mk_row("me@example.edu", "alex.prof@example.edu", "Alex Professor", 0, 0, 0, 0, "directory"),
        ];

        let ranked = rank_suggestions(&rows, "alex", Some("me@example.edu"), now, 10);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].email, "alex.friend@example.edu");
        // thirty messages and never an answer: a colleague in the directory is the likelier recipient
        assert_eq!(ranked[1].email, "alex.prof@example.edu");
        assert_eq!(ranked[2].email, "alex.inbound@example.edu");

        // When querying empty/broad prefix, automated sender is ranked below humans
        let broad = rank_suggestions(&rows, "al", Some("me@example.edu"), now, 10);
        assert_eq!(broad.last().unwrap().email, "noreply-alerts@service.example");
    }

    #[test]
    fn written_to_overrides_automated_demotion() {
        let now = 1_760_000_000;
        let rows = vec![
            mk_row("me@example.org", "support@vendor.example", "Vendor Support", 4, 5, now - 500, now - 400, "mail"),
            mk_row("me@example.org", "support@other.example", "Other Support", 0, 50, 0, now - 100, "mail"),
        ];
        let ranked = rank_suggestions(&rows, "support", Some("me@example.org"), now, 5);
        assert_eq!(ranked[0].email, "support@vendor.example");
    }

    #[test]
    fn directory_results_respect_sending_account() {
        let now = 1_760_000_000;
        let rows = vec![
            mk_row("me@uni.example", "jordan@uni.example", "Jordan Uni", 0, 0, 0, 0, "directory"),
            mk_row("me@work.example", "jordan@work.example", "Jordan Work", 0, 0, 0, 0, "directory"),
        ];
        let uni = rank_suggestions(&rows, "jordan", Some("me@uni.example"), now, 5);
        assert_eq!(uni.len(), 1);
        assert_eq!(uni[0].email, "jordan@uni.example");
    }

    #[test]
    fn parses_ews_resolve_names_soap_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
          <s:Body>
            <m:ResolveNamesResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"
                                    xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">
              <m:ResponseMessages>
                <m:ResolveNamesResponseMessage ResponseClass="Success">
                  <m:ResolutionSet TotalItemsInView="2">
                    <t:Resolution>
                      <t:Mailbox>
                        <t:Name>Morgan Lee</t:Name>
                        <t:EmailAddress>mlee@campus.example</t:EmailAddress>
                      </t:Mailbox>
                      <t:Contact>
                        <t:DisplayName>Morgan Lee</t:DisplayName>
                        <t:CompanyName>Example Institute</t:CompanyName>
                        <t:Department>Computer Science &amp; AI</t:Department>
                        <t:JobTitle>Associate Professor</t:JobTitle>
                        <t:OfficeLocation>Building 32-410</t:OfficeLocation>
                      </t:Contact>
                    </t:Resolution>
                    <t:Resolution>
                      <t:Mailbox>
                        <t:Name>Sam Pat</t:Name>
                        <t:EmailAddress>SMTP:spat@campus.example</t:EmailAddress>
                      </t:Mailbox>
                      <t:Contact>
                        <t:DisplayName>Sam Pat</t:DisplayName>
                      </t:Contact>
                    </t:Resolution>
                  </m:ResolutionSet>
                </m:ResolveNamesResponseMessage>
              </m:ResponseMessages>
            </m:ResolveNamesResponse>
          </s:Body>
        </s:Envelope>"#;

        let parsed = parse_ews_resolve_names_xml(xml);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].email, "mlee@campus.example");
        assert_eq!(parsed[0].name, "Morgan Lee");
        assert_eq!(parsed[0].department.as_deref(), Some("Computer Science & AI"));
        assert_eq!(parsed[0].job_title.as_deref(), Some("Associate Professor"));
        assert_eq!(parsed[0].office_location.as_deref(), Some("Building 32-410"));
        assert_eq!(parsed[1].email, "spat@campus.example");
        assert_eq!(parsed[1].job_title, None);
    }

    #[test]
    fn a_newsletter_host_is_automated_whatever_its_name() {
        assert!(is_automated_sender("somepub@substack.com", "Ada Example and Bo Sample from Somepub"));
        assert!(is_automated_sender("news@mail.beehiiv.com", "Ada Example"));
        assert!(!is_automated_sender("ada@example.org", "Ada Example"));
    }

    #[test]
    fn a_person_written_to_once_outranks_a_sender_never_answered() {
        let row = |email: &str, name: &str, sent: i64, recv: i64| ContactRow {
            account_id: "me@example.org".into(),
            email: email.into(),
            display_name: name.into(),
            sent_count: sent,
            recv_count: recv,
            last_sent_ts: if sent > 0 { 1_700_000_000 } else { 0 },
            last_recv_ts: 1_790_000_000,
            source: "mail".into(),
            job_title: None,
            department: None,
            office_location: None,
            company: None,
        };
        let rows = vec![row("dave@dailyideas.example", "Daily Ideas", 0, 56), row("david.real@example.org", "David Real", 1, 2)];
        let out = rank_suggestions(&rows, "dav", Some("me@example.org"), 1_796_000_000, 8);
        assert_eq!(out[0].email, "david.real@example.org");
    }
}

#[cfg(test)]
mod photo_tests {
    use super::google_photo_url;
    use serde_json::json;

    #[test]
    fn only_a_chosen_picture_of_the_right_person_counts() {
        let ada = json!({ "emailAddresses": [{ "value": "Ada@Example.org" }], "photos": [{ "url": "https://example.org/ada.jpg" }] });
        assert_eq!(google_photo_url(&ada, "ada@example.org").as_deref(), Some("https://example.org/ada.jpg"));
        assert_eq!(google_photo_url(&ada, "grace@example.org"), None);
        let letter = json!({ "emailAddresses": [{ "value": "ada@example.org" }], "photos": [{ "url": "https://example.org/a.png", "default": true }] });
        assert_eq!(google_photo_url(&letter, "ada@example.org"), None);
    }
}
