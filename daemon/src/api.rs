use crate::db::MailDb;
use crate::model::*;
use crate::render::{HtmlRenderer, hit_link};
use crate::{sync_gmail, sync_graph, sync_imap};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

pub struct AppState {
    pub db: Mutex<MailDb>,
    pub http: reqwest::Client,
    pub renderer: HtmlRenderer,
    pub events_tx: broadcast::Sender<String>,
    pub ews_tokens: crate::contacts::EwsTokenCache,
    /// The sign-in under way, if any, as Settings shows it.
    pub signin: Mutex<crate::auth::SigninProgress>,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/events", get(sse_events))
        .route("/api/status", get(get_status))
        .route("/api/contacts/suggest", get(suggest_contacts))
        .route("/api/contacts/profile", get(get_contact_profile))
        .route("/api/contacts/photo", get(get_contact_photo))
        .route("/api/contacts/hidden", get(list_hidden_contacts).post(set_hidden_contact))
        .route("/api/contacts/capabilities", get(list_directory_capabilities))
        .route("/api/threads", get(list_threads))
        .route("/api/threads/{id}", get(get_thread))
        .route("/api/threads/{id}/archive", post(archive_thread))
        .route("/api/threads/{id}/unarchive", post(unarchive_thread))
        .route("/api/threads/{id}/read", post(mark_read))
        .route("/api/threads/{id}/unread", post(mark_unread))
        .route("/api/threads/{id}/snooze", post(snooze_thread))
        .route("/api/threads/{id}/unsubscribe", post(unsubscribe_thread))
        .route("/api/accounts/signin", get(signin_status).post(signin_start))
        .route("/api/signature/suggest", get(suggest_signature))
        .route("/api/notify/preview", get(notify_preview))
        .route("/api/notify/test", post(notify_test))
        .route("/api/folders/refresh", post(crate::folders::refresh))
        .route("/api/folders/restore", post(crate::folders::restore))
        .route("/api/nsfw/sender", post(crate::nsfw::set_sender))
        .route("/api/triage", post(crate::triage::triage))
        .route("/api/triage/all_read", post(crate::triage::all_read))
        .route("/api/senders/rules", get(list_sender_rules))
        .route("/api/senders/rule", post(set_sender_rule))
        .route("/api/messages/{id}/plate", get(render_plate))
        .route("/api/messages/{id}/layout", get(get_plate_layout))
        .route("/api/messages/{id}/hit", post(hit_plate))
        .route("/api/messages/{id}/attachments/{idx}/info", get(get_attachment_info))
        .route("/api/messages/{id}/attachments/{idx}/page", get(get_attachment_page))
        .route("/api/messages/{id}/attachments/{idx}/raw", get(get_attachment_raw))
        .route("/api/messages/{id}/source", get(get_message_source))
        .route("/api/messages/{id}/forward", get(get_forward_prep))
        .route("/api/messages/{id}/rsvp", post(rsvp_message))
        .route("/api/drafts", get(list_drafts).post(save_draft))
        .route("/api/drafts/{id}", delete(delete_draft))
        .route("/api/asset", get(get_asset))
        .route("/api/render_preview", post(render_preview))
        .route("/api/send", post(enqueue_send))
        .route("/api/outbox/{id}/cancel", post(cancel_outbox))
        .route("/api/outbox/{id}/retry", post(retry_outbox))
        .route("/api/sync", post(trigger_sync))
        .route("/api/backfill", post(trigger_backfill))
        .layer(middleware::from_fn(reject_cross_origin))
        .with_state(state)
}

fn is_local_origin(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

async fn reject_cross_origin(req: Request, next: Next) -> Response {
    if let Some(val) = req.headers().get(axum::http::header::ORIGIN) {
        let allowed = val.to_str().is_ok_and(is_local_origin);
        if !allowed {
            return (StatusCode::FORBIDDEN, "cross-origin requests are not allowed").into_response();
        }
    }
    next.run(req).await
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "ok": true }))
}

async fn sse_events(State(st): State<Arc<AppState>>) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
    let mut rx = st.events_tx.subscribe();
    let stream = async_stream::stream! {
        while let Ok(msg) = rx.recv().await {
            yield Ok(SseEvent::default().event("sync").data(msg));
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct StatusQuery {
    account: Option<String>,
}

async fn get_status(State(st): State<Arc<AppState>>, Query(q): Query<StatusQuery>) -> Result<Json<StatusResponse>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.status(q.account.as_deref()).map(Json).map_err(err500)
}

#[derive(Deserialize)]
struct ContactSuggestQuery {
    account: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    remote: Option<bool>,
}

async fn suggest_contacts(
    State(st): State<Arc<AppState>>,
    Query(q): Query<ContactSuggestQuery>,
) -> Result<Json<ContactSuggestResponse>, (StatusCode, String)> {
    let query = q.q.unwrap_or_default();
    let trimmed = query.trim().to_string();
    let limit = q.limit.unwrap_or(8).clamp(1, 25);
    let want_remote = q.remote.unwrap_or(false);

    let acct = {
        let db = st.db.lock().map_err(err500)?;
        db.account_provider(q.account.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .map_err(err500)?
    };
    let acct_id = acct.as_ref().map(|a| a.0.clone()).unwrap_or_default();
    let cap = acct
        .as_ref()
        .map(|a| crate::contacts::directory_capability(&a.0, a.1));
    let remote_available = cap.as_ref().is_some_and(|c| c.remote_enabled);
    let mut remote_used = false;

    if want_remote && remote_available && trimmed.chars().count() >= 2 {
        if let Some(a) = &acct {
            remote_used = true;
            if let Ok(found) = crate::contacts::search_directory(
                &st.http,
                &st.ews_tokens,
                &a.0,
                a.1,
                &trimmed,
            )
            .await
            {
                if !found.is_empty() {
                    if let Ok(mut db) = st.db.lock() {
                        let _ = db.upsert_directory_contacts(&a.0, &found);
                    }
                }
            }
        }
    }

    let items = {
        let db = st.db.lock().map_err(err500)?;
        db.search_contacts(
            if acct_id.is_empty() { None } else { Some(acct_id.as_str()) },
            &trimmed,
            limit,
        )
        .map_err(err500)?
    };
    Ok(Json(ContactSuggestResponse {
        query: trimmed,
        account_id: acct_id,
        items,
        remote_available,
        remote_used,
    }))
}

#[derive(Deserialize)]
struct ContactProfileQuery {
    account: Option<String>,
    email: String,
    #[serde(default)]
    remote: Option<bool>,
}

async fn get_contact_profile(
    State(st): State<Arc<AppState>>,
    Query(q): Query<ContactProfileQuery>,
) -> Result<Json<ContactProfile>, (StatusCode, String)> {
    let email = q.email.trim().to_ascii_lowercase();
    let acct = {
        let db = st.db.lock().map_err(err500)?;
        db.account_provider(q.account.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .map_err(err500)?
    };
    let acct_id = acct.as_ref().map(|a| a.0.clone());

    let mut profile = {
        let db = st.db.lock().map_err(err500)?;
        db.get_contact_profile(acct_id.as_deref(), &email).map_err(err500)?
    };

    // Lazily enrich missing directory metadata (title, department, office) once from the sending account's directory
    let want_enrich = q.remote.unwrap_or(true)
        && profile.job_title.is_none()
        && profile.department.is_none()
        && profile.office_location.is_none();
    if want_enrich {
        if let Some(a) = &acct {
            let cap = crate::contacts::directory_capability(&a.0, a.1);
            if cap.remote_enabled {
                if let Ok(Some(dir)) = crate::contacts::lookup_directory_profile(
                    &st.http,
                    &st.ews_tokens,
                    &a.0,
                    a.1,
                    &email,
                )
                .await
                {
                    if let Ok(mut db) = st.db.lock() {
                        let _ = db.upsert_directory_contacts(&a.0, &[dir]);
                        if let Ok(updated) = db.get_contact_profile(acct_id.as_deref(), &email) {
                            profile = updated;
                        }
                    }
                }
            }
        }
    }

    Ok(Json(profile))
}

#[derive(Deserialize)]
struct ContactPhotoQuery {
    account: Option<String>,
    email: String,
}

/// 96 by 96 RGBA bytes, or 404 when there is no photo.
async fn get_contact_photo(
    State(st): State<Arc<AppState>>,
    Query(q): Query<ContactPhotoQuery>,
) -> Result<Vec<u8>, (StatusCode, String)> {
    let acct = {
        let db = st.db.lock().map_err(err500)?;
        db.account_provider(q.account.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .map_err(err500)?
    };
    let Some((id, provider)) = acct else {
        return Err((StatusCode::NOT_FOUND, "no account".into()));
    };
    match crate::contacts::contact_photo(&st.http, &st.ews_tokens, &id, provider, &q.email).await {
        Ok(Some(rgba)) => Ok(rgba),
        Ok(None) => Err((StatusCode::NOT_FOUND, "no photo".into())),
        Err(e) => Err((StatusCode::BAD_GATEWAY, e.to_string())),
    }
}

async fn list_directory_capabilities(
    State(st): State<Arc<AppState>>,
) -> Result<Json<Vec<DirectoryCapability>>, (StatusCode, String)> {
    let accounts = {
        let db = st.db.lock().map_err(err500)?;
        db.list_accounts().map_err(err500)?
    };
    let caps = accounts
        .iter()
        .map(|a| crate::contacts::directory_capability(&a.id, a.provider))
        .collect();
    Ok(Json(caps))
}

#[derive(Deserialize)]
struct ThreadsQuery {
    account: Option<String>,
    mailbox: Option<String>,
    split: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    #[serde(default)]
    remote: Option<bool>,
}

async fn list_threads(
    State(st): State<Arc<AppState>>,
    Query(q): Query<ThreadsQuery>,
) -> Result<Json<Vec<ThreadSummary>>, (StatusCode, String)> {
    let mailbox = q.mailbox.as_deref().unwrap_or("inbox");
    let limit = q.limit.unwrap_or(500);
    let offset = q.offset.unwrap_or(0);
    let mut results = {
        let db = st.db.lock().map_err(err500)?;
        db.list_threads_page(
            q.account.as_deref(),
            mailbox,
            q.split.as_deref(),
            q.q.as_deref(),
            limit,
            offset,
        )
        .map_err(err500)?
    };

    // Live remote search fallback: if the user searched for something and local FTS5 has few hits
    // (e.g., an older email from years ago not backfilled yet), search Gmail & Graph live and ingest!
    if let Some(q_str) = q.q.as_deref().map(str::trim).filter(|s| s.len() >= 3) {
        let want_remote = q.remote.unwrap_or(true) && offset == 0 && results.len() < 12;
        if want_remote {
            let accounts = st
                .db
                .lock()
                .ok()
                .and_then(|db| db.list_accounts().ok())
                .unwrap_or_default();
            let mut ingested = false;
            for acct in accounts {
                if let Some(scope) = q.account.as_deref().filter(|s| !s.is_empty() && *s != "all") {
                    if acct.id != scope {
                        continue;
                    }
                }
                let res = match acct.provider {
                    Provider::Gmail => sync_gmail::search_remote(&st.http, &acct.id, q_str, 12).await,
                    Provider::M365Graph => sync_graph::search_remote(&st.http, &acct.id, q_str, 12).await,
                    _ => Ok(vec![]),
                };
                if let Ok(msgs) = res {
                    if !msgs.is_empty() {
                        if let Ok(mut db) = st.db.lock() {
                            let _ = db.upsert_messages(&acct.email, &msgs);
                            ingested = true;
                        }
                    }
                }
            }
            if ingested {
                if let Ok(db) = st.db.lock() {
                    if let Ok(refreshed) = db.list_threads_page(
                        q.account.as_deref(),
                        mailbox,
                        q.split.as_deref(),
                        Some(q_str),
                        limit,
                        offset,
                    ) {
                        results = refreshed;
                    }
                }
            }
        }
    }

    Ok(Json(results))
}

pub async fn get_thread(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ThreadDetail>, (StatusCode, String)> {
    // Instant on-demand full-body hydration for metadata-indexed historical threads
    let needs_hydration = st
        .db
        .lock()
        .ok()
        .and_then(|db| db.thread_needs_hydration(&id).ok().flatten());
    if let Some((aid, prov, mids)) = needs_hydration {
        let acct_email = st
            .db
            .lock()
            .ok()
            .and_then(|db| db.get_account(&aid).ok().flatten())
            .map(|a| a.email);
        if let Some(email) = acct_email {
            let hydrated = match prov {
                Provider::Gmail => sync_gmail::fetch_thread_full(&st.http, &aid, &id).await.ok(),
                Provider::M365Imap => sync_imap::hydrate_messages(&st.http, &aid, &mids).await.ok(),
                _ => None,
            };
            if let Some(msgs) = hydrated {
                if !msgs.is_empty() {
                    if let Ok(mut db) = st.db.lock() {
                        let _ = db.upsert_messages(&email, &msgs);
                    }
                }
            }
        }
    }

    let mut detail = {
        let db = st.db.lock().map_err(err500)?;
        match db.get_thread(&id).map_err(err500)? {
            Some(detail) => detail,
            None => return Err((StatusCode::NOT_FOUND, format!("thread not found: {id}"))),
        }
    };

    // Lazily fetch & parse `.ics` attachments for any message that doesn't have `calendar_event` yet
    for m in &mut detail.messages {
        if m.calendar_event.is_some() {
            continue;
        }
        let ics_idx = m.attachments.iter().position(|a| {
            a.mime_type.to_ascii_lowercase().contains("calendar")
                || a.filename.to_ascii_lowercase().ends_with(".ics")
        });
        if let Some(idx) = ics_idx {
            let ctx = st
                .db
                .lock()
                .ok()
                .and_then(|db| db.get_message_attachment_context(&m.id).ok().flatten());
            if let Some((aid, prov, acct_email, atts, _, saved_rsvp)) = ctx {
                if let Some(att) = atts.get(idx) {
                    if let Ok((bytes, _)) =
                        crate::attachments::fetch_attachment_bytes(&st.http, prov, &aid, &m.id, idx, att).await
                    {
                        let raw = String::from_utf8_lossy(&bytes).into_owned();
                        if let Ok(db) = st.db.lock() {
                            let _ = db.save_message_ics(&m.id, &raw);
                        }
                        m.calendar_event = crate::ics::parse_ics(&raw, &acct_email, saved_rsvp.as_deref());
                    }
                }
            }
        }
    }

    // Pre-warm Blitz plate cache in background for the newest HTML message so reader/peek is instant
    if let Some(last) = detail.messages.last() {
        if last.has_html {
            let st_c = Arc::clone(&st);
            let mid = last.id.clone();
            tokio::spawn(async move {
                let html = {
                    let Ok(db) = st_c.db.lock() else { return };
                    match db.get_message_html(&mid) {
                        Ok(Some((h, _))) if !h.is_empty() => h,
                        _ => return,
                    }
                };
                let rt = tokio::runtime::Handle::current();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = st_c.renderer.render_cached(&mid, &html, 640, 1.5, Some((&st_c.http, rt)));
                })
                .await;
            });
        }
    }
    Ok(Json(detail))
}

async fn archive_thread(State(st): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let info = {
        let db = st.db.lock().map_err(err500)?;
        db.set_thread_archived(&id, true).map_err(err500)?;
        db.thread_provider_info(&id).map_err(err500)?
    };
    if let Some((aid, prov, _email, mids)) = info {
        let http = st.http.clone();
        let tid = id.clone();
        tokio::spawn(async move {
            let _ = match prov {
                Provider::Gmail => sync_gmail::modify_thread(&http, &aid, &tid, &[], &["INBOX"]).await,
                Provider::M365Graph => sync_graph::archive_messages(&http, &aid, &mids).await,
                Provider::M365Imap => sync_imap::archive_uids(&http, &aid, &mids).await,
                Provider::Demo => Ok(()),
            };
        });
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn unarchive_thread(State(st): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let info = {
        let db = st.db.lock().map_err(err500)?;
        db.set_thread_archived(&id, false).map_err(err500)?;
        db.thread_provider_info(&id).map_err(err500)?
    };
    if let Some((aid, Provider::Gmail, _, _)) = info {
        let http = st.http.clone();
        let tid = id.clone();
        tokio::spawn(async move {
            let _ = sync_gmail::modify_thread(&http, &aid, &tid, &["INBOX"], &[]).await;
        });
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn mark_read(State(st): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    set_read_impl(st, id, true).await
}

async fn mark_unread(State(st): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    set_read_impl(st, id, false).await
}

async fn set_read_impl(st: Arc<AppState>, id: String, read: bool) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let info = {
        let db = st.db.lock().map_err(err500)?;
        db.set_thread_unread(&id, !read).map_err(err500)?;
        db.thread_provider_info(&id).map_err(err500)?
    };
    if let Some((aid, prov, _, mids)) = info {
        let http = st.http.clone();
        let tid = id.clone();
        tokio::spawn(async move {
            let _ = match prov {
                Provider::Gmail => {
                    if read {
                        sync_gmail::modify_thread(&http, &aid, &tid, &[], &["UNREAD"]).await
                    } else {
                        sync_gmail::modify_thread(&http, &aid, &tid, &["UNREAD"], &[]).await
                    }
                }
                Provider::M365Graph => sync_graph::mark_messages_read(&http, &aid, &mids, read).await,
                Provider::M365Imap => sync_imap::mark_uids_seen(&http, &aid, &mids, read).await,
                Provider::Demo => Ok(()),
            };
        });
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SnoozeBody {
    until_ts: Option<i64>,
    hours: Option<i64>,
}

async fn snooze_thread(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<SnoozeBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let until = body
        .until_ts
        .or_else(|| body.hours.map(|h| chrono::Utc::now().timestamp() + h * 3600))
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 4 * 3600);
    let db = st.db.lock().map_err(err500)?;
    db.snooze_thread(&id, Some(until)).map_err(err500)?;
    Ok(Json(serde_json::json!({ "ok": true, "snoozed_until": until })))
}

#[derive(Deserialize)]
struct PlateQuery {
    width: Option<u32>,
    scale: Option<f64>,
}

/// Render an email's HTML body via Blitz into raw RGBA8 bytes with geometry + outer background headers.
async fn render_plate(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<PlateQuery>,
) -> Result<(HeaderMap, Vec<u8>), (StatusCode, String)> {
    let html = {
        let db = st.db.lock().map_err(err500)?;
        match db.get_message_html(&id).map_err(err500)? {
            Some((h, _plain)) if !h.is_empty() => h,
            Some((_, plain)) => format!(
                "<!doctype html><html><body style='margin:0;padding:24px;font-family:serif;font-size:16px;line-height:1.6;background:#fefefc;color:#17181c;white-space:pre-wrap'>{}</body></html>",
                plain.replace('&', "&amp;").replace('<', "&lt;")
            ),
            None => return Err((StatusCode::NOT_FOUND, format!("message not found: {id}"))),
        }
    };

    let width = q.width.unwrap_or(680).clamp(300, 1200);
    let scale = q.scale.unwrap_or(1.5).clamp(1.0, 2.5);
    let st_clone = Arc::clone(&st);
    let id_clone = id.clone();
    let rt = tokio::runtime::Handle::current();
    let plate = tokio::task::spawn_blocking(move || {
        st_clone
            .renderer
            .render_cached(&id_clone, &html, width, scale, Some((&st_clone.http, rt)))
    })
    .await
    .map_err(err500)?;

    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/octet-stream"));
    headers.insert("x-plate-width-px", HeaderValue::from_str(&plate.width_px.to_string()).unwrap());
    headers.insert("x-plate-height-px", HeaderValue::from_str(&plate.height_px.to_string()).unwrap());
    headers.insert("x-plate-logical-w", HeaderValue::from_str(&format!("{:.1}", plate.logical_w)).unwrap());
    headers.insert("x-plate-logical-h", HeaderValue::from_str(&format!("{:.1}", plate.logical_h)).unwrap());
    headers.insert("x-plate-bg", HeaderValue::from_str(&plate.bg_hex).unwrap());
    Ok((headers, plate.rgba))
}

async fn get_plate_layout(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<PlateQuery>,
) -> Result<Json<PlateLayout>, (StatusCode, String)> {
    let width = q.width.unwrap_or(680).clamp(300, 1200);
    let scale = q.scale.unwrap_or(1.5).clamp(1.0, 2.5);
    if let Some(layout) = st.renderer.get_cached_layout(&id, width, scale) {
        return Ok(Json(layout));
    }
    let html = {
        let db = st.db.lock().map_err(err500)?;
        match db.get_message_html(&id).map_err(err500)? {
            Some((h, _)) if !h.is_empty() => h,
            Some((_, plain)) => format!(
                "<!doctype html><html><body style='margin:0;padding:24px;font-family:serif;font-size:16px;line-height:1.6;background:#fefefc;color:#17181c;white-space:pre-wrap'>{}</body></html>",
                plain.replace('&', "&amp;").replace('<', "&lt;")
            ),
            None => return Err((StatusCode::NOT_FOUND, format!("message not found: {id}"))),
        }
    };
    let st_clone = Arc::clone(&st);
    let id_clone = id.clone();
    let rt = tokio::runtime::Handle::current();
    let plate = tokio::task::spawn_blocking(move || {
        st_clone
            .renderer
            .render_cached(&id_clone, &html, width, scale, Some((&st_clone.http, rt)))
    })
    .await
    .map_err(err500)?;
    Ok(Json(plate.layout))
}

#[derive(Deserialize)]
struct AssetQuery {
    url: String,
}

async fn get_asset(
    State(st): State<Arc<AppState>>,
    Query(q): Query<AssetQuery>,
) -> Result<(HeaderMap, Vec<u8>), (StatusCode, String)> {
    let (bytes, mime) = st
        .renderer
        .fetch_asset(&q.url, &st.http)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let mut headers = HeaderMap::new();
    headers.insert(
        "content-type",
        HeaderValue::from_str(&mime).unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    Ok((headers, bytes))
}

#[derive(Deserialize)]
struct PreviewReq {
    html: String,
    width: Option<u32>,
    scale: Option<f64>,
}

async fn render_preview(
    State(st): State<Arc<AppState>>,
    Json(req): Json<PreviewReq>,
) -> Result<(HeaderMap, Vec<u8>), (StatusCode, String)> {
    let width = req.width.unwrap_or(620).clamp(400, 900);
    let scale = req.scale.unwrap_or(1.5).clamp(1.0, 2.0);
    let st_clone = Arc::clone(&st);
    let html = req.html;
    let plate = tokio::task::spawn_blocking(move || st_clone.renderer.render_preview(&html, width, scale))
        .await
        .map_err(err500)?;

    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/octet-stream"));
    headers.insert("x-plate-width-px", HeaderValue::from_str(&plate.width_px.to_string()).unwrap());
    headers.insert("x-plate-height-px", HeaderValue::from_str(&plate.height_px.to_string()).unwrap());
    headers.insert("x-plate-logical-w", HeaderValue::from_str(&format!("{:.1}", plate.logical_w)).unwrap());
    headers.insert("x-plate-logical-h", HeaderValue::from_str(&format!("{:.1}", plate.logical_h)).unwrap());
    headers.insert("x-plate-bg", HeaderValue::from_str(&plate.bg_hex).unwrap());
    Ok((headers, plate.rgba))
}

#[derive(Deserialize)]
struct HitReq {
    x: f32,
    y: f32,
    width: Option<u32>,
    scale: Option<f64>,
}

#[derive(Serialize)]
struct HitResp {
    href: Option<String>,
}

async fn hit_plate(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<HitReq>,
) -> Result<Json<HitResp>, (StatusCode, String)> {
    let html = {
        let db = st.db.lock().map_err(err500)?;
        match db.get_message_html(&id).map_err(err500)? {
            Some((h, _)) if !h.is_empty() => h,
            _ => return Ok(Json(HitResp { href: None })),
        }
    };
    let w = req.width.unwrap_or(680);
    let s = req.scale.unwrap_or(2.0);
    let href = tokio::task::spawn_blocking(move || hit_link(&html, w, s, req.x, req.y))
        .await
        .map_err(err500)?;
    Ok(Json(HitResp { href }))
}

async fn enqueue_send(
    State(st): State<Arc<AppState>>,
    Json(req): Json<SendRequest>,
) -> Result<Json<OutboxItem>, (StatusCode, String)> {
    let now = chrono::Utc::now().timestamp();
    let send_after = if let Some(ts) = req.send_at {
        ts.max(now)
    } else if req.immediate {
        now
    } else {
        now + 5
    };
    let id = format!("ob-{}-{}", now, rand::random::<u32>());
    let item = {
        let db = st.db.lock().map_err(err500)?;
        db.enqueue_outbox(&id, &req, send_after).map_err(err500)?
    };
    if send_after <= now {
        dispatch_due_outbox(Arc::clone(&st)).await;
    }
    Ok(Json(item))
}

// ───────────────────────────────────────────────────────────── Unsubscribe & Sender Rules

fn parse_list_unsubscribe_entries(raw: &str) -> (Option<String>, Option<String>) {
    let mut http_url: Option<String> = None;
    let mut mailto_url: Option<String> = None;
    for chunk in raw.split(',') {
        let trimmed = chunk.trim().trim_start_matches('<').trim_end_matches('>').trim();
        if (trimmed.starts_with("https://") || trimmed.starts_with("http://")) && http_url.is_none() {
            http_url = Some(trimmed.to_string());
        } else if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("mailto:") && mailto_url.is_none() {
            mailto_url = Some(trimmed.to_string());
        }
    }
    (http_url, mailto_url)
}

async fn unsubscribe_thread(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let info = {
        let db = st.db.lock().map_err(err500)?;
        db.get_thread_unsubscribe_info(&id).map_err(err500)?
    };
    let Some((msg_id, account_id, provider, mut lu_header, mut one_click, sender_email)) = info else {
        return Err((StatusCode::NOT_FOUND, "thread not found".into()));
    };

    // On-demand header fetch for already-synced Gmail / Graph messages
    if lu_header.is_none() {
        let fetched = match provider {
            Provider::Gmail => sync_gmail::fetch_unsubscribe_headers(&st.http, &account_id, &msg_id).await.ok(),
            Provider::M365Graph => sync_graph::fetch_unsubscribe_headers(&st.http, &account_id, &msg_id).await.ok(),
            _ => None,
        };
        if let Some((hdr, post_flag)) = fetched {
            lu_header = hdr;
            one_click = post_flag;
            if let Ok(db) = st.db.lock() {
                let _ = db.update_message_unsubscribe_headers(&msg_id, lu_header.as_deref(), one_click);
            }
        }
    }

    let Some(hdr) = lu_header else {
        return Ok(Json(serde_json::json!({
            "ok": false,
            "mode": "none",
            "sender_email": sender_email,
            "message": "No List-Unsubscribe header on this message (press Shift+X to mute sender)"
        })));
    };

    let (http_url, mailto_url) = parse_list_unsubscribe_entries(&hdr);

    // 1. RFC 8058 One-Click POST
    if one_click {
        if let Some(url) = &http_url {
            let res = tokio::time::timeout(
                std::time::Duration::from_secs(8),
                st.http
                    .post(url)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body("List-Unsubscribe=One-Click")
                    .send(),
            )
            .await;
            if let Ok(Ok(resp)) = res {
                if resp.status().is_success() || resp.status().is_redirection() {
                    let _ = archive_thread(State(Arc::clone(&st)), Path(id)).await;
                    return Ok(Json(serde_json::json!({
                        "ok": true,
                        "mode": "one_click",
                        "message": format!("Unsubscribed from {sender_email} (RFC 8058 one-click)")
                    })));
                }
            }
        }
    }

    // 2. Mailto unsubscribe via the account's own mail provider
    if let Some(mailto) = &mailto_url {
        let rest = &mailto[7..];
        let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut subject = "Unsubscribe".to_string();
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k.eq_ignore_ascii_case("subject") {
                    subject = urlencoding::decode(v).unwrap_or_else(|_| v.into()).into_owned();
                }
            }
        }
        let req = SendRequest {
            account_id: account_id.clone(),
            to: vec![addr.to_string()],
            cc: vec![],
            bcc: vec![],
            subject,
            body_text: "Unsubscribe".into(),
            body_html: None,
            attachments: vec![],
            reply_to_thread_id: None,
            in_reply_to: None,
            immediate: true,
            send_at: None,
            ics_reply: None,
        };
        let send_res = match provider {
            Provider::Gmail => sync_gmail::send_message(&st.http, &account_id, &req).await,
            Provider::M365Graph => sync_graph::send_message(&st.http, &account_id, &req).await,
            Provider::M365Imap => sync_imap::send_message(&st.http, &account_id, &req).await,
            Provider::Demo => Ok(()),
        };
        if send_res.is_ok() {
            let _ = archive_thread(State(Arc::clone(&st)), Path(id)).await;
            return Ok(Json(serde_json::json!({
                "ok": true,
                "mode": "mailto",
                "message": format!("Sent unsubscribe request to {addr}")
            })));
        }
    }

    // 3. Fallback: return web unsubscribe URL for the client to open
    if let Some(url) = http_url {
        let _ = archive_thread(State(Arc::clone(&st)), Path(id)).await;
        return Ok(Json(serde_json::json!({
            "ok": true,
            "mode": "browser",
            "url": url,
            "message": format!("Opened unsubscribe link for {sender_email}")
        })));
    }

    Ok(Json(serde_json::json!({
        "ok": false,
        "mode": "none",
        "message": "Could not parse List-Unsubscribe target"
    })))
}

async fn list_sender_rules(State(st): State<Arc<AppState>>) -> Result<Json<Vec<SenderRule>>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.list_sender_rules().map(Json).map_err(err500)
}

#[derive(Deserialize)]
struct SenderRuleReq {
    sender_email: String,
    action: String,
}

async fn set_sender_rule(
    State(st): State<Arc<AppState>>,
    Json(req): Json<SenderRuleReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let affected = {
        let db = st.db.lock().map_err(err500)?;
        db.set_sender_rule(&req.sender_email, &req.action).map_err(err500)?
    };
    let _ = st.events_tx.send(format!("rule:{}", req.sender_email));
    Ok(Json(serde_json::json!({
        "ok": true,
        "affected": affected,
        "sender_email": req.sender_email,
        "action": req.action,
    })))
}

// ───────────────────────────────────────────────────────────── Attachments Quick Look

async fn resolve_attachment(
    st: &Arc<AppState>,
    msg_id: &str,
    idx: usize,
) -> Result<(AttachmentMeta, Vec<u8>, std::path::PathBuf), (StatusCode, String)> {
    let ctx = {
        let db = st.db.lock().map_err(err500)?;
        db.get_message_attachment_context(msg_id).map_err(err500)?
    };
    let Some((aid, prov, _, atts, _, _)) = ctx else {
        return Err((StatusCode::NOT_FOUND, "message not found".into()));
    };
    let Some(att) = atts.get(idx).cloned() else {
        return Err((StatusCode::NOT_FOUND, "attachment not found".into()));
    };
    let (bytes, path) = crate::attachments::fetch_attachment_bytes(&st.http, prov, &aid, msg_id, idx, &att)
        .await
        .map_err(err500)?;
    Ok((att, bytes, path))
}

async fn get_attachment_info(
    State(st): State<Arc<AppState>>,
    Path((msg_id, idx)): Path<(String, usize)>,
) -> Result<Json<AttachmentInfo>, (StatusCode, String)> {
    let (att, bytes, path) = resolve_attachment(&st, &msg_id, idx).await?;
    let info = tokio::task::spawn_blocking(move || crate::attachments::inspect_attachment(&att, &bytes, &path))
        .await
        .map_err(err500)?;
    Ok(Json(info))
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<u32>,
    scale: Option<f32>,
    /// Longest side in pixels; larger pictures are scaled down to it (thumbnails in the letter).
    max: Option<u32>,
}

async fn get_attachment_page(
    State(st): State<Arc<AppState>>,
    Path((msg_id, idx)): Path<(String, usize)>,
    Query(q): Query<PageQuery>,
) -> Result<(HeaderMap, Vec<u8>), (StatusCode, String)> {
    let (att, bytes, path) = resolve_attachment(&st, &msg_id, idx).await?;
    let page = q.page.unwrap_or(1).max(1);
    let scale = q.scale.unwrap_or(1.5).clamp(0.8, 2.5);
    let (w, h, rgba) = tokio::task::spawn_blocking(move || {
        crate::attachments::render_attachment_page(&att, &bytes, &path, page, scale)
    })
    .await
    .map_err(err500)?
    .map_err(err500)?;
    let (w, h, rgba) = match q.max.filter(|m| w.max(h) > *m && *m >= 64) {
        Some(m) => tokio::task::spawn_blocking(move || {
            let img = image::RgbaImage::from_raw(w, h, rgba)?;
            let small = image::imageops::thumbnail(&img, (w * m / w.max(h)).max(1), (h * m / w.max(h)).max(1));
            Some((small.width(), small.height(), small.into_raw()))
        })
        .await
        .map_err(err500)?
        .ok_or_else(|| err500("could not scale the picture"))?,
        None => (w, h, rgba),
    };

    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/octet-stream"));
    headers.insert("x-ql-width-px", HeaderValue::from_str(&w.to_string()).unwrap());
    headers.insert("x-ql-height-px", HeaderValue::from_str(&h.to_string()).unwrap());
    Ok((headers, rgba))
}

async fn get_attachment_raw(
    State(st): State<Arc<AppState>>,
    Path((msg_id, idx)): Path<(String, usize)>,
) -> Result<(HeaderMap, Vec<u8>), (StatusCode, String)> {
    let (att, bytes, _path) = resolve_attachment(&st, &msg_id, idx).await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        "content-type",
        HeaderValue::from_str(&att.mime_type).unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    Ok((headers, bytes))
}

/// What a forward of this message carries: the subject, the forwarded block as text and as
/// HTML, and the original's files, fetched to the cache so they can be attached by path.
#[derive(Serialize)]
struct ForwardPrep {
    subject: String,
    block_text: String,
    block_html: String,
    attachments: Vec<ForwardFile>,
}

#[derive(Serialize)]
struct ForwardFile {
    path: String,
    filename: String,
    size_bytes: u64,
}

fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

async fn get_forward_prep(
    State(st): State<Arc<AppState>>,
    Path(msg_id): Path<String>,
) -> Result<Json<ForwardPrep>, (StatusCode, String)> {
    let orig = {
        let db = st.db.lock().map_err(err500)?;
        db.get_forward_source(&msg_id).map_err(err500)?
    };
    let Some(o) = orig else {
        return Err((StatusCode::NOT_FOUND, "message not found".into()));
    };
    let date = chrono::DateTime::from_timestamp(o.ts, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%a, %b %-d, %Y at %H:%M").to_string())
        .unwrap_or_default();
    let from = if o.from_name.is_empty() || o.from_name == o.from_email {
        o.from_email.clone()
    } else {
        format!("{} <{}>", o.from_name, o.from_email)
    };
    let mut head = vec![("From", from), ("Date", date), ("Subject", o.subject.clone()), ("To", o.to.join(", "))];
    if !o.cc.is_empty() {
        head.push(("Cc", o.cc.join(", ")));
    }
    let mut block_text = String::from("---------- Forwarded message ----------\n");
    let mut block_html = String::from("<br><div>---------- Forwarded message ----------<br>");
    for (k, v) in &head {
        block_text.push_str(&format!("{k}: {v}\n"));
        block_html.push_str(&format!("<b>{k}:</b> {}<br>", esc_html(v)));
    }
    block_text.push('\n');
    block_text.push_str(o.body_text.trim());
    block_html.push_str("</div><br>");
    match o.body_html.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) => block_html.push_str(h),
        None => block_html.push_str(&format!("<div style=\"white-space:pre-wrap\">{}</div>", esc_html(o.body_text.trim()))),
    }

    let mut attachments = Vec::new();
    for idx in 0..o.attachment_count {
        let (att, bytes, path) = resolve_attachment(&st, &msg_id, idx).await?;
        attachments.push(ForwardFile {
            path: path.to_string_lossy().into_owned(),
            filename: att.filename,
            size_bytes: bytes.len() as u64,
        });
    }
    let low = o.subject.to_ascii_lowercase();
    let subject = if low.starts_with("fwd:") || low.starts_with("fw:") { o.subject } else { format!("Fwd: {}", o.subject) };
    Ok(Json(ForwardPrep { subject, block_text, block_html, attachments }))
}

#[derive(Deserialize)]
struct HideReq {
    email: String,
    hidden: bool,
}

async fn list_hidden_contacts(State(st): State<Arc<AppState>>) -> Result<Json<Vec<String>>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.hidden_contacts().map(Json).map_err(err500)
}

/// Stop offering an address in recipient suggestions, or offer it again.
async fn set_hidden_contact(
    State(st): State<Arc<AppState>>,
    Json(req): Json<HideReq>,
) -> Result<Json<Vec<String>>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.set_contact_hidden(&req.email, req.hidden).map_err(err500)?;
    db.hidden_contacts().map(Json).map_err(err500)
}

#[derive(Deserialize)]
struct SigninReq {
    /// `gmail`, `m365_graph` or `m365_imap`.
    provider: String,
}

async fn signin_status(State(st): State<Arc<AppState>>) -> Json<crate::auth::SigninProgress> {
    Json(st.signin.lock().map(|s| s.clone()).unwrap_or_default())
}

/// Start signing in to an account (a new one, or one whose sign-in has lapsed). The flow runs
/// here; the app shows where it stands and opens the page.
async fn signin_start(
    State(st): State<Arc<AppState>>,
    Json(req): Json<SigninReq>,
) -> Result<Json<crate::auth::SigninProgress>, (StatusCode, String)> {
    let provider = match req.provider.as_str() {
        "gmail" => Provider::Gmail,
        "m365_graph" => Provider::M365Graph,
        "m365_imap" => Provider::M365Imap,
        other => return Err((StatusCode::BAD_REQUEST, format!("unknown provider {other}"))),
    };
    let now = chrono::Utc::now().timestamp();
    {
        let mut cur = st.signin.lock().map_err(err500)?;
        if matches!(cur.stage.as_str(), "starting" | "browser" | "code") && now - cur.started_at < 600 {
            return Ok(Json(cur.clone()));
        }
        *cur = crate::auth::SigninProgress { stage: "starting".into(), provider: req.provider.clone(), started_at: now, ..Default::default() };
    }
    let st2 = Arc::clone(&st);
    let pname = req.provider.clone();
    tokio::spawn(async move {
        let set = |p: crate::auth::SigninProgress| {
            if let Ok(mut cur) = st2.signin.lock() {
                *cur = crate::auth::SigninProgress { provider: pname.clone(), started_at: now, ..p };
            }
            let _ = st2.events_tx.send("signin".into());
        };
        let res = match provider {
            Provider::Gmail => crate::auth::auth_gmail(&st2.http, &set).await,
            p => crate::auth::auth_m365(&st2.http, p, &set).await,
        };
        match res {
            Ok(tok) => {
                let acct = st2.db.lock().ok().and_then(|db| db.upsert_account(&tok.email, provider, None).ok());
                set(crate::auth::SigninProgress { stage: "done".into(), detail: tok.email.clone(), ..Default::default() });
                if let Some(acct) = acct {
                    sync_one_account(Arc::clone(&st2), acct).await;
                }
            }
            Err(e) => set(crate::auth::SigninProgress { stage: "failed".into(), detail: e.to_string(), ..Default::default() }),
        }
    });
    Ok(Json(st.signin.lock().map(|s| s.clone()).unwrap_or_default()))
}

/// Show one notification, to prove they reach the desktop.
async fn notify_test(State(st): State<Arc<AppState>>) -> Json<serde_json::Value> {
    crate::notify::show(st.events_tx.clone(), String::new(), "post".into(), "Notifications reach your desktop. This is what one looks like.".into());
    Json(serde_json::json!({ "ok": true }))
}

/// How many notifications each setting would have shown lately, so the choice is an informed one.
async fn notify_preview(State(st): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.notify_preview(14).map(Json).map_err(err500)
}

#[derive(Deserialize)]
struct SigQuery {
    account: String,
}

/// How this account's sent mail usually ends, when it ends the same way often enough to call
/// it a signature.
async fn suggest_signature(
    State(st): State<Arc<AppState>>,
    Query(q): Query<SigQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bodies = {
        let db = st.db.lock().map_err(err500)?;
        db.recent_sent_bodies(&q.account, 300).map_err(err500)?
    };
    let (text, seen) = crate::model::common_sign_off(&bodies);
    Ok(Json(serde_json::json!({ "text": text, "seen": seen, "of": bodies.len() })))
}

/// The message as the server holds it, fetched fresh.
async fn get_message_source(
    State(st): State<Arc<AppState>>,
    Path(msg_id): Path<String>,
) -> Result<Json<crate::source::Source>, (StatusCode, String)> {
    let ctx = {
        let db = st.db.lock().map_err(err500)?;
        db.get_message_attachment_context(&msg_id).map_err(err500)?
    };
    let Some((aid, prov, ..)) = ctx else {
        return Err((StatusCode::NOT_FOUND, "message not found".into()));
    };
    crate::source::fetch(&st.http, prov, &aid, &msg_id).await.map(Json).map_err(err500)
}

// ───────────────────────────────────────────────────────────── Calendar RSVP

#[derive(Deserialize)]
struct RsvpReq {
    status: String, // "accepted" | "tentative" | "declined"
}

async fn rsvp_message(
    State(st): State<Arc<AppState>>,
    Path(msg_id): Path<String>,
    Json(req): Json<RsvpReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let norm = match req.status.to_ascii_lowercase().as_str() {
        "accepted" | "accept" => "accepted",
        "tentative" | "maybe" => "tentative",
        "declined" | "decline" => "declined",
        _ => return Err((StatusCode::BAD_REQUEST, "invalid rsvp status".into())),
    };

    let ctx = {
        let db = st.db.lock().map_err(err500)?;
        db.get_message_attachment_context(&msg_id).map_err(err500)?
    };
    let Some((aid, prov, acct_email, _atts, ics_raw, _)) = ctx else {
        return Err((StatusCode::NOT_FOUND, "message not found".into()));
    };
    let Some(raw) = ics_raw else {
        return Err((StatusCode::BAD_REQUEST, "message has no calendar invite".into()));
    };
    let Some(ev) = crate::ics::parse_ics(&raw, &acct_email, Some(norm)) else {
        return Err((StatusCode::BAD_REQUEST, "could not parse calendar invite".into()));
    };

    // Persist locally immediately
    if let Ok(db) = st.db.lock() {
        let _ = db.set_message_rsvp(&msg_id, norm);
    }

    // Send RFC 5546 iTIP METHOD:REPLY email to organizer if present
    let mut sent_reply = false;
    if !ev.organizer_email.is_empty() && !ev.organizer_email.eq_ignore_ascii_case(&acct_email) {
        let reply_ics = crate::ics::build_rsvp_ics(&ev, &acct_email, norm);
        let prefix = match norm {
            "accepted" => "Accepted",
            "tentative" => "Tentative",
            _ => "Declined",
        };
        let send_req = SendRequest {
            account_id: aid.clone(),
            to: vec![ev.organizer_email.clone()],
            cc: vec![],
            bcc: vec![],
            subject: format!("{prefix}: {}", ev.summary),
            body_text: format!("{prefix}: {} ({})", ev.summary, ev.time_range),
            body_html: None,
            attachments: vec![],
            reply_to_thread_id: None,
            in_reply_to: None,
            immediate: true,
            send_at: None,
            ics_reply: Some(reply_ics),
        };
        let res = match prov {
            Provider::Gmail => sync_gmail::send_message(&st.http, &aid, &send_req).await,
            Provider::M365Graph => sync_graph::send_message(&st.http, &aid, &send_req).await,
            Provider::M365Imap => sync_imap::send_message(&st.http, &aid, &send_req).await,
            Provider::Demo => Ok(()),
        };
        sent_reply = res.is_ok();
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "status": norm,
        "sent_reply": sent_reply,
    })))
}

// ───────────────────────────────────────────────────────────── Saved Drafts

async fn list_drafts(State(st): State<Arc<AppState>>) -> Result<Json<Vec<DraftItem>>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.list_drafts().map(Json).map_err(err500)
}

async fn save_draft(
    State(st): State<Arc<AppState>>,
    Json(draft): Json<DraftItem>,
) -> Result<Json<DraftItem>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.upsert_draft(&draft).map(Json).map_err(err500)
}

async fn delete_draft(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    db.delete_draft(&id).map_err(err500)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn cancel_outbox(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let db = st.db.lock().map_err(err500)?;
    match db.cancel_outbox(&id).map_err(err500)? {
        Some(draft) => Ok(Json(serde_json::json!({ "cancelled": true, "draft": draft }))),
        None => Err((StatusCode::CONFLICT, "message already sent or not found".into())),
    }
}

async fn retry_outbox(State(st): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let again = st.db.lock().map_err(err500)?.retry_outbox(&id).map_err(err500)?;
    Ok(Json(serde_json::json!({ "retrying": again })))
}

async fn trigger_sync(State(st): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let count = sync_all_accounts(Arc::clone(&st)).await;
    Ok(Json(serde_json::json!({ "ok": true, "synced_accounts": count })))
}

#[derive(Deserialize, Default)]
struct BackfillQuery {
    limit: Option<usize>,
}

async fn trigger_backfill(
    State(st): State<Arc<AppState>>,
    Query(q): Query<BackfillQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let lim = q.limit.unwrap_or(200).clamp(50, 500);
    let total = backfill_all_accounts(Arc::clone(&st), lim).await;
    Ok(Json(serde_json::json!({ "ok": true, "messages_ingested": total })))
}

pub async fn backfill_all_accounts(st: Arc<AppState>, limit_per_account: usize) -> usize {
    let accounts = match st.db.lock() {
        Ok(db) => db.list_accounts().unwrap_or_default(),
        Err(_) => return 0,
    };
    let mut total = 0usize;
    for acct in accounts {
        if acct.provider == Provider::Demo {
            continue;
        }
        // Pass cursor = None so every provider paginates deep history cleanly
        let res = match acct.provider {
            Provider::Gmail => sync_gmail::sync_account(&st.http, &acct.id, None, limit_per_account).await,
            Provider::M365Graph => sync_graph::sync_account(&st.http, &acct.id, None, limit_per_account).await,
            Provider::M365Imap => sync_imap::sync_account(&st.http, &acct.id, limit_per_account, &Default::default())
                .await
                .map(|(m, _)| (m, None)),
            Provider::Demo => Ok((vec![], None)),
        };
        let now = chrono::Utc::now().timestamp();
        if let Ok(mut db) = st.db.lock() {
            match res {
                Ok((msgs, next_cursor)) => {
                    let n = msgs.len();
                    if db.upsert_messages(&acct.email, &msgs).is_ok() {
                        let _ = db.set_sync_state(&acct.id, now, None, next_cursor.as_deref());
                        tracing::info!("backfilled {} ({} messages)", acct.email, n);
                        let _ = st.events_tx.send(format!("backfill:{}", acct.id));
                        total += n;
                    }
                }
                Err(e) => {
                    tracing::warn!("backfill failed for {}: {e}", acct.email);
                }
            }
        }
    }
    if total > 0 {
        spawn_prewarm_plates(Arc::clone(&st), 24);
    }
    total
}

/// How long one account's sync may take before it is abandoned and reported as failing.
const SYNC_TIMEOUT_SECS: u64 = 180;

pub async fn sync_one_account(st: Arc<AppState>, acct: Account) -> bool {
    if acct.provider == Provider::Demo {
        return false;
    }
    let cursor = st
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_sync_cursor(&acct.id).ok().flatten());
    // A server that stops answering mid-conversation must not hold the sync forever: the IMAP
    // path reads from a bare socket, and a stalled one used to hang here for days.
    let attempt = async {
        match acct.provider {
            Provider::Gmail => sync_gmail::sync_account(&st.http, &acct.id, cursor.as_deref(), 120).await,
            Provider::M365Graph => sync_graph::sync_account(&st.http, &acct.id, cursor.as_deref(), 120).await,
            Provider::M365Imap => {
                let known = st.db.lock().ok().and_then(|db| db.hydrated_message_ids(&acct.id).ok()).unwrap_or_default();
                match sync_imap::sync_account(&st.http, &acct.id, 120, &known).await {
                    Ok((msgs, flags)) => {
                        let updates: Vec<(String, bool, bool)> = flags.into_iter().map(|f| (f.id, f.is_unread, f.is_starred)).collect();
                        if let Ok(mut db) = st.db.lock() {
                            let _ = db.apply_message_flags(&acct.email, &updates);
                        }
                        Ok((msgs, None))
                    }
                    Err(e) => Err(e),
                }
            }
            Provider::Demo => Ok((vec![], None)),
        }
    };
    let res = match tokio::time::timeout(std::time::Duration::from_secs(SYNC_TIMEOUT_SECS), attempt).await {
        Ok(r) => r,
        Err(_) => Err(anyhow::anyhow!("the mail server stopped answering (gave up after {SYNC_TIMEOUT_SECS} seconds)")),
    };
    let now = chrono::Utc::now().timestamp();
    if let Ok(mut db) = st.db.lock() {
        match res {
            Ok((msgs, next_cursor)) => {
                let n = msgs.len();
                let ids: Vec<String> = msgs.iter().map(|m| m.id.clone()).collect();
                let fresh = db.unknown_message_ids(&ids).unwrap_or_default();
                if let Err(e) = db.upsert_messages(&acct.email, &msgs) {
                    let _ = db.set_sync_state(&acct.id, now, Some(&e.to_string()), None);
                } else {
                    let _ = db.set_sync_state(&acct.id, now, None, next_cursor.as_deref());
                    let _ = db.drop_superseded_local_sent();
                    // Say so on the desktop for the few new messages worth it. A burst (first
                    // sync after a long sleep) says nothing rather than flood.
                    let prefs = crate::notify::load_prefs();
                    let hide_nsfw = crate::nsfw::enabled();
                    let worth: Vec<_> = msgs
                        .iter()
                        .filter(|m| fresh.contains(&m.id))
                        // nothing from a hidden sender is announced on the desktop
                        .filter(|m| !(hide_nsfw && db.nsfw_sender_hidden(&m.from_name, &m.from_email)))
                        .filter_map(|m| crate::notify::decide_new(&db, &prefs, &acct.email, m).map(|why| (m, why)))
                        .collect();
                    // not while you are looking at the app itself
                    if worth.len() <= 4 && !crate::notify::app_in_front() {
                        for (m, why) in worth {
                            let (title, body) = crate::notify::wording(m, &why, &acct.label);
                            crate::notify::show(st.events_tx.clone(), m.thread_id.clone(), title, body);
                        }
                    }
                    tracing::info!("synced {} ({} messages)", acct.email, n);
                    let _ = st.events_tx.send(format!("synced:{}", acct.id));
                    return true;
                }
            }
            Err(e) => {
                tracing::warn!("sync failed for {}: {e}", acct.email);
                let _ = db.set_sync_state(&acct.id, now, Some(&e.to_string()), None);
            }
        }
    }
    false
}

pub fn spawn_prewarm_plates(st: Arc<AppState>, limit: usize) {
    tokio::spawn(async move {
        let items = {
            let Ok(db) = st.db.lock() else { return };
            db.recent_inbox_html_messages(limit).unwrap_or_default()
        };
        let rt = tokio::runtime::Handle::current();
        for (mid, html) in items {
            if st.renderer.is_cached(&mid, 640, 1.5) {
                continue;
            }
            let st_c = Arc::clone(&st);
            let rt_c = rt.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = st_c.renderer.render_cached(&mid, &html, 640, 1.5, Some((&st_c.http, rt_c)));
            })
            .await;
        }
    });
}

pub async fn sync_all_accounts(st: Arc<AppState>) -> usize {
    let accounts = match st.db.lock() {
        Ok(db) => db.list_accounts().unwrap_or_default(),
        Err(_) => return 0,
    };
    // Every account at once: a slow server only delays its own account.
    let tasks: Vec<_> = accounts
        .into_iter()
        .map(|acct| tokio::spawn(sync_one_account(Arc::clone(&st), acct)))
        .collect();
    let mut ok_count = 0;
    for t in tasks {
        if t.await.unwrap_or(false) {
            ok_count += 1;
        }
    }
    if ok_count > 0 {
        spawn_prewarm_plates(Arc::clone(&st), 24);
    }
    ok_count
}

pub async fn dispatch_due_outbox(st: Arc<AppState>) {
    let now = chrono::Utc::now().timestamp();
    let due = match st.db.lock() {
        Ok(db) => db.due_outbox(now).unwrap_or_default(),
        Err(_) => return,
    };
    for (ob_id, req) in due {
        let acct = match st.db.lock() {
            Ok(db) => db.get_account(&req.account_id).ok().flatten(),
            Err(_) => None,
        };
        let Some(acct) = acct else {
            if let Ok(db) = st.db.lock() {
                let _ = db.mark_outbox(&ob_id, "failed", Some("unknown account"));
            }
            continue;
        };
        let res = match acct.provider {
            Provider::Gmail => sync_gmail::send_message(&st.http, &acct.id, &req).await,
            Provider::M365Graph => sync_graph::send_message(&st.http, &acct.id, &req).await,
            Provider::M365Imap => sync_imap::send_message(&st.http, &acct.id, &req).await,
            Provider::Demo => Ok(()),
        };
        if let Ok(mut db) = st.db.lock() {
            match res {
                Ok(()) => {
                    let _ = db.mark_outbox(&ob_id, "sent", None);
                    // Optimistically record sent message locally so thread reflects it immediately
                    if let Some(tid) = &req.reply_to_thread_id {
                        let sent = RawMessage {
                            id: format!("local-sent-{ob_id}"),
                            thread_id: tid.clone(),
                            account_id: acct.id.clone(),
                            rfc_message_id: format!("<{ob_id}@post.local>"),
                            in_reply_to: req.in_reply_to.clone(),
                            from_name: "You".into(),
                            from_email: acct.email.clone(),
                            to_addrs: req.to.clone(),
                            cc_addrs: req.cc.clone(),
                            subject: req.subject.clone(),
                            snippet: first_sentence(&req.body_text),
                            ts: now,
                            is_unread: false,
                            is_starred: false,
                            in_inbox: true,
                            is_sent: true,
                            body_text: req.body_text.clone(),
                            body_html: req.body_html.as_deref().map(crate::mime_build::wrap_outgoing_html),
                            list_unsubscribe: false,
                            list_unsubscribe_header: None,
                            list_unsubscribe_post: false,
                            ics_raw: req.ics_reply.clone(),
                            body_hydrated: true,
                            attachments: req
                                .attachments
                                .iter()
                                .enumerate()
                                .map(|(i, a)| AttachmentMeta {
                                    id: format!("local-att-{ob_id}-{i}"),
                                    filename: a.filename.clone(),
                                    mime_type: crate::mime_build::guess_mime(&a.filename, &a.mime_type),
                                    size_bytes: std::fs::metadata(&a.path).map(|m| m.len() as i64).unwrap_or(0),
                                })
                                .collect(),
                        };
                        let _ = db.upsert_messages(&acct.email, &[sent]);
                    }
                    tracing::info!("sent outbox {ob_id} via {}", acct.email);
                }
                Err(e) => {
                    let _ = db.mark_outbox(&ob_id, "failed", Some(&e.to_string()));
                    tracing::error!("send failed for {ob_id}: {e}");
                    // Said in the app and on the desktop, whatever the notification settings:
                    // believing a message went when it did not is the worst thing mail can do.
                    let _ = st.events_tx.send(format!("sendfailed:{}", req.subject));
                    crate::notify::send_failed(&req.subject, &e.to_string());
                }
            }
        }
    }
}

fn err500(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[cfg(test)]
mod tests {
    use super::is_local_origin;

    #[test]
    fn origin_guard_allows_only_loopback() {
        assert!(is_local_origin("http://127.0.0.1:4729"));
        assert!(is_local_origin("http://localhost:3000"));
        assert!(is_local_origin("http://[::1]:4729"));
        assert!(!is_local_origin("https://evil.example"));
        assert!(!is_local_origin("http://localhost.evil.example"));
        assert!(!is_local_origin("http://127.0.0.1.evil.example"));
        assert!(!is_local_origin("null"));
        assert!(!is_local_origin("file://"));
    }
}
