//! Resumable full-history background backfill across all connected accounts.
//! Strategy:
//! - Small/medium accounts (Microsoft Graph, IMAP, smaller Gmail) finish 100% first in seconds.
//! - Huge Gmail archives (50,000+ messages) paginate resumable 100-thread metadata pages with
//!   polite quota pacing + exponential backoff on 429, skipping already-stored threads and saving
//!   `backfill_cursor` after every page so restarts pick up right where they left off.

use crate::api::AppState;
use crate::model::{Account, Provider};
use crate::{sync_graph, sync_imap};
use std::sync::Arc;
use std::time::Duration;

pub fn spawn_background_backfill(st: Arc<AppState>) {
    tokio::spawn(async move {
        // Give startup sync + pre-warming a 2s head start so initial UI is instant
        tokio::time::sleep(Duration::from_secs(2)).await;

        loop {
            let accounts = match st.db.lock() {
                Ok(db) => db.list_accounts().unwrap_or_default(),
                Err(_) => break,
            };

            // Prioritize fast completeable accounts first (Graph, IMAP, smaller Gmail), then huge Gmail archives
            let mut pending: Vec<Account> = accounts
                .into_iter()
                .filter(|a| a.provider != Provider::Demo && !a.backfill_done)
                .collect();
            pending.sort_by_key(|a| match a.provider {
                Provider::M365Graph => 0,
                Provider::M365Imap => 1,
                Provider::Gmail if a.remote_total > 0 && a.remote_total < 5000 => 2,
                Provider::Gmail => 3,
                Provider::Demo => 4,
            });

            if pending.is_empty() {
                tracing::info!("full-history backfill complete across all accounts");
                return;
            }

            let mut any_error = false;
            for acct in pending {
                if let Err(e) = backfill_one_account(Arc::clone(&st), acct.clone()).await {
                    tracing::warn!("backfill paused for {}: {e}", acct.email);
                    any_error = true;
                }
            }

            if any_error {
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
    });
}

async fn backfill_one_account(st: Arc<AppState>, acct: Account) -> anyhow::Result<()> {
    match acct.provider {
        Provider::M365Graph => {
            let remote_total = sync_graph::fetch_remote_total(&st.http, &acct.id)
                .await
                .unwrap_or(0);
            if let Ok(db) = st.db.lock() {
                let _ = db.set_backfill_state(&acct.id, None, false, Some(remote_total));
            }
            let st_c = Arc::clone(&st);
            let email = acct.email.clone();
            let aid = acct.id.clone();
            let count = sync_graph::backfill_all_folders(&st.http, &acct.id, |batch| {
                if let Ok(mut db) = st_c.db.lock() {
                    let _ = db.upsert_messages(&email, batch);
                }
                let _ = st_c.events_tx.send(format!("backfill:{aid}"));
            })
            .await?;
            if let Ok(db) = st.db.lock() {
                let _ = db.set_backfill_state(&acct.id, None, true, Some(remote_total.max(count as i64)));
            }
            let _ = st.events_tx.send(format!("backfill_done:{}", acct.id));
            tracing::info!("backfill complete for {} ({count} msgs)", acct.email);
            Ok(())
        }
        Provider::M365Imap => {
            let existing = st
                .db
                .lock()
                .ok()
                .and_then(|db| db.existing_message_ids(&acct.id).ok())
                .unwrap_or_default();
            let st_c = Arc::clone(&st);
            let email = acct.email.clone();
            let aid = acct.id.clone();
            let mut batches_seen = 0usize;
            let (ingested, remote_total) =
                sync_imap::backfill_all_headers(&st.http, &acct.id, &existing, |batch, rem_tot| {
                    if let Ok(mut db) = st_c.db.lock() {
                        let _ = db.upsert_messages(&email, batch);
                        let _ = db.set_backfill_state(&aid, None, false, Some(rem_tot));
                    }
                    batches_seen += 1;
                    if batches_seen % 2 == 0 {
                        let _ = st_c.events_tx.send(format!("backfill:{aid}"));
                    }
                })
                .await?;
            if let Ok(db) = st.db.lock() {
                let _ = db.set_backfill_state(&acct.id, None, true, Some(remote_total));
            }
            let _ = st.events_tx.send(format!("backfill_done:{}", acct.id));
            tracing::info!(
                "backfill complete for {} (+{ingested} headers, remote_total={remote_total})",
                acct.email
            );
            Ok(())
        }
        Provider::Gmail => {
            let existing = st
                .db
                .lock()
                .ok()
                .and_then(|db| db.existing_message_ids(&acct.id).ok())
                .unwrap_or_default();
            let st_c = Arc::clone(&st);
            let email = acct.email.clone();
            let aid = acct.id.clone();
            let mut batches_seen = 0usize;
            let (ingested, remote_total) =
                sync_imap::backfill_gmail_headers(&st.http, &acct.id, &existing, |batch, rem_tot| {
                    if let Ok(mut db) = st_c.db.lock() {
                        let _ = db.upsert_messages(&email, batch);
                        let _ = db.set_backfill_state(&aid, None, false, Some(rem_tot));
                    }
                    batches_seen += 1;
                    if batches_seen % 2 == 0 {
                        let _ = st_c.events_tx.send(format!("backfill:{aid}"));
                    }
                })
                .await?;
            if let Ok(db) = st.db.lock() {
                let _ = db.set_backfill_state(&acct.id, None, true, Some(remote_total));
            }
            let _ = st.events_tx.send(format!("backfill_done:{}", acct.id));
            tracing::info!(
                "gmail IMAP backfill complete for {} (+{ingested} headers, remote_total={remote_total})",
                acct.email
            );
            Ok(())
        }
        Provider::Demo => Ok(()),
    }
}
