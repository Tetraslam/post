use crate::model::*;
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

pub struct MailDb {
    conn: Connection,
}

pub struct ForwardSource {
    pub from_name: String,
    pub from_email: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub ts: i64,
    pub body_text: String,
    pub body_html: Option<String>,
    pub attachment_count: usize,
}

/// What the cleaner found besides the body, stored as JSON beside it.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct CleanExtras {
    #[serde(default)]
    links: Vec<crate::prose::LinkRef>,
    #[serde(default)]
    quoted_text: Option<String>,
    #[serde(default)]
    marks: Vec<crate::prose::MarkRef>,
}

fn clean_extras_json(c: &crate::prose::Cleaned) -> Option<String> {
    if c.links.is_empty() && c.quoted_text.is_none() && c.marks.is_empty() {
        return None;
    }
    serde_json::to_string(&CleanExtras { links: c.links.clone(), quoted_text: c.quoted_text.clone(), marks: c.marks.clone() }).ok()
}

/// The "Needs you" filter on `threads t`; binds the cutoff.
/// Mail a machine wrote has to clear a higher bar: in the trial none of it between 0.5 and 0.8 got an answer.
const NEEDS_YOU_SQL: &str = " AND t.archived = 0 AND t.snoozed_until IS NULL AND t.split NOT IN ('spam', 'trash')
    AND EXISTS (SELECT 1 FROM messages m JOIN message_scores s ON s.msg_id = m.id
                WHERE m.thread_id = t.id AND m.is_sent = 0 AND s.kind NOT IN ('sales', 'broadcast') AND s.needs_reply >= ?
                  AND (s.kind != 'automated' OR s.needs_reply >= 0.8)
                  AND m.ts = (SELECT MAX(ts) FROM messages WHERE thread_id = t.id))";

impl MailDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    #[allow(dead_code)]
    pub fn open_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS accounts (
                id TEXT PRIMARY KEY,
                email TEXT NOT NULL UNIQUE,
                label TEXT NOT NULL,
                provider TEXT NOT NULL,
                pattern TEXT NOT NULL,
                hue REAL NOT NULL,
                chroma REAL NOT NULL,
                lightness REAL NOT NULL,
                last_sync_at INTEGER,
                sync_error TEXT,
                sync_cursor TEXT
            );

            CREATE TABLE IF NOT EXISTS threads (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                subject TEXT NOT NULL,
                sender_name TEXT NOT NULL,
                sender_email TEXT NOT NULL,
                snippet TEXT NOT NULL,
                last_ts INTEGER NOT NULL,
                unread INTEGER NOT NULL DEFAULT 0,
                starred INTEGER NOT NULL DEFAULT 0,
                archived INTEGER NOT NULL DEFAULT 0,
                snoozed_until INTEGER,
                split TEXT NOT NULL DEFAULT 'important',
                message_count INTEGER NOT NULL DEFAULT 1,
                has_attachments INTEGER NOT NULL DEFAULT 0,
                has_html_plate INTEGER NOT NULL DEFAULT 0,
                is_sent_only INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_threads_list ON threads(archived, snoozed_until, last_ts DESC);
            CREATE INDEX IF NOT EXISTS idx_threads_acct ON threads(account_id, last_ts DESC);

            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                rfc_message_id TEXT NOT NULL,
                in_reply_to TEXT,
                from_name TEXT NOT NULL,
                from_email TEXT NOT NULL,
                to_json TEXT NOT NULL,
                cc_json TEXT NOT NULL,
                subject TEXT NOT NULL,
                snippet TEXT NOT NULL,
                ts INTEGER NOT NULL,
                is_unread INTEGER NOT NULL DEFAULT 0,
                is_starred INTEGER NOT NULL DEFAULT 0,
                in_inbox INTEGER NOT NULL DEFAULT 1,
                is_sent INTEGER NOT NULL DEFAULT 0,
                body_text TEXT NOT NULL,
                body_html TEXT,
                clean_body TEXT NOT NULL,
                first_sentence TEXT NOT NULL,
                quoted_snippet TEXT,
                is_html_plate INTEGER NOT NULL DEFAULT 0,
                list_unsubscribe INTEGER NOT NULL DEFAULT 0,
                attachments_json TEXT NOT NULL DEFAULT '[]'
            );
            CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_id, ts ASC);

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                msg_id UNINDEXED,
                thread_id UNINDEXED,
                account_id UNINDEXED,
                subject,
                from_name,
                from_email,
                clean_body,
                tokenize='unicode61'
            );

            CREATE TABLE IF NOT EXISTS outbox (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                to_json TEXT NOT NULL,
                cc_json TEXT NOT NULL,
                bcc_json TEXT NOT NULL DEFAULT '[]',
                subject TEXT NOT NULL,
                body_text TEXT NOT NULL,
                body_html TEXT,
                attachments_json TEXT NOT NULL DEFAULT '[]',
                reply_to_thread_id TEXT,
                in_reply_to TEXT,
                send_after INTEGER NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                error TEXT
            );
            CREATE TABLE IF NOT EXISTS sender_rules (
                sender_email TEXT PRIMARY KEY,
                action TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS drafts (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL,
                to_json TEXT NOT NULL,
                cc_json TEXT NOT NULL DEFAULT '[]',
                bcc_json TEXT NOT NULL DEFAULT '[]',
                subject TEXT NOT NULL DEFAULT '',
                body_text TEXT NOT NULL DEFAULT '',
                body_html TEXT,
                attachments_json TEXT NOT NULL DEFAULT '[]',
                reply_to_thread_id TEXT,
                in_reply_to TEXT,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS app_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS contacts (
                account_id TEXT NOT NULL,
                email TEXT NOT NULL,
                display_name TEXT NOT NULL DEFAULT '',
                sent_count INTEGER NOT NULL DEFAULT 0,
                recv_count INTEGER NOT NULL DEFAULT 0,
                last_sent_ts INTEGER NOT NULL DEFAULT 0,
                last_recv_ts INTEGER NOT NULL DEFAULT 0,
                source TEXT NOT NULL DEFAULT 'mail',
                job_title TEXT,
                department TEXT,
                office_location TEXT,
                company TEXT,
                directory_id TEXT,
                updated_at INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (account_id, email)
            );
            CREATE INDEX IF NOT EXISTS idx_contacts_email ON contacts(email);
            CREATE INDEX IF NOT EXISTS idx_contacts_rank ON contacts(account_id, sent_count DESC, last_sent_ts DESC, recv_count DESC, last_recv_ts DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS contacts_fts USING fts5(
                account_id UNINDEXED,
                email,
                display_name,
                department,
                job_title,
                tokenize='unicode61'
            );

            CREATE TABLE IF NOT EXISTS contact_threads (
                email TEXT NOT NULL,
                thread_id TEXT NOT NULL,
                PRIMARY KEY (email, thread_id)
            );
            ",
        )?;
        // Backfill new columns on existing SQLite databases cleanly
        for sql in [
            "ALTER TABLE outbox ADD COLUMN bcc_json TEXT NOT NULL DEFAULT '[]'",
            "ALTER TABLE outbox ADD COLUMN body_html TEXT",
            "ALTER TABLE outbox ADD COLUMN attachments_json TEXT NOT NULL DEFAULT '[]'",
            "ALTER TABLE outbox ADD COLUMN ics_reply TEXT",
            "ALTER TABLE messages ADD COLUMN list_unsubscribe_header TEXT",
            "ALTER TABLE messages ADD COLUMN list_unsubscribe_post INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE messages ADD COLUMN ics_raw TEXT",
            "ALTER TABLE messages ADD COLUMN rsvp_status TEXT",
            "ALTER TABLE messages ADD COLUMN body_hydrated INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE messages ADD COLUMN clean_version INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE accounts ADD COLUMN backfill_cursor TEXT",
            "ALTER TABLE accounts ADD COLUMN backfill_done INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE accounts ADD COLUMN remote_total INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE accounts ADD COLUMN last_ok_at INTEGER",
            "ALTER TABLE messages ADD COLUMN clean_extras TEXT",
            "ALTER TABLE threads ADD COLUMN split_override TEXT",
            "CREATE TABLE IF NOT EXISTS contacts_hidden (email TEXT PRIMARY KEY, created_at INTEGER NOT NULL)",
"CREATE TABLE IF NOT EXISTS thread_nsfw (thread_id TEXT PRIMARY KEY, msg_id TEXT NOT NULL, p REAL NOT NULL, scored_at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS nsfw_senders (key TEXT PRIMARY KEY, name TEXT NOT NULL, p REAL, manual INTEGER, scored_at INTEGER NOT NULL)",
            "ALTER TABLE nsfw_senders ADD COLUMN img_p REAL",
                        "CREATE TABLE IF NOT EXISTS message_scores (msg_id TEXT PRIMARY KEY, needs_reply REAL NOT NULL, kind TEXT NOT NULL, model TEXT NOT NULL, scored_at INTEGER NOT NULL)",
            "CREATE INDEX IF NOT EXISTS idx_threads_inbox ON threads(archived, snoozed_until, is_sent_only, last_ts DESC)",
        ] {
            let _ = self.conn.execute(sql, []);
        }
        self.repair_future_dates()?;
        Ok(())
    }

    /// Gmail messages stored with a date far in the future (a bad `internalDate`) take the time
    /// their id carries, and their threads are re-dated from their messages.
    fn repair_future_dates(&self) -> Result<()> {
        let limit = chrono::Utc::now().timestamp() + 2 * 86400;
        let bad: Vec<(String, String)> = self
            .conn
            .prepare("SELECT id, thread_id FROM messages WHERE ts > ?1 AND id LIKE 'gm:%'")?
            .query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (id, thread_id) in bad {
            let Some(ts) = crate::sync_gmail::ts_from_gmail_id(&id).filter(|t| *t <= limit) else { continue };
            self.conn.execute("UPDATE messages SET ts = ?1 WHERE id = ?2", params![ts, id])?;
            self.conn.execute(
                "UPDATE threads SET last_ts = (SELECT MAX(ts) FROM messages WHERE thread_id = ?1) WHERE id = ?1",
                params![thread_id],
            )?;
        }
        Ok(())
    }

    pub fn upsert_account(&self, email: &str, provider: Provider, label_override: Option<&str>) -> Result<Account> {
        let existing_count: i64 = self.conn.query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?;
        let (def_label, pat, hue, chroma, lightness) = default_identity_style(email, existing_count as usize);
        let label = label_override.unwrap_or(&def_label).to_string();
        let id = email.to_ascii_lowercase();
        self.conn.execute(
            "INSERT INTO accounts (id, email, label, provider, pattern, hue, chroma, lightness)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET provider = excluded.provider, label = excluded.label",
            params![id, email, label, provider.as_str(), pat, hue, chroma, lightness],
        )?;
        self.get_account(&id)?.context("account disappeared after upsert")
    }

    /// An account's id and provider only. `get_account` also counts every message the account
    /// holds, which costs tens of milliseconds and has no place in a per-keystroke path.
    pub fn account_provider(&self, id: Option<&str>) -> Result<Option<(String, Provider)>> {
        let row = match id {
            Some(id) => self
                .conn
                .query_row("SELECT id, provider FROM accounts WHERE id = ?1", params![id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?,
            None => self
                .conn
                .query_row("SELECT id, provider FROM accounts ORDER BY rowid LIMIT 1", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?,
        };
        Ok(row.map(|(id, p)| (id, Provider::parse(&p))))
    }

    pub fn get_account(&self, id: &str) -> Result<Option<Account>> {
        self.conn
            .query_row(
                "SELECT a.id, a.email, a.label, a.provider, a.pattern, a.hue, a.chroma, a.lightness,
                        (SELECT COUNT(*) FROM threads t WHERE t.account_id = a.id AND t.archived = 0 AND t.snoozed_until IS NULL AND t.unread = 1) AS unread_count,
                        a.last_sync_at, a.sync_error,
                        (SELECT COUNT(*) FROM messages m WHERE m.account_id = a.id) AS synced_messages,
                        a.remote_total, a.backfill_done, a.last_ok_at
                 FROM accounts a WHERE a.id = ?1",
                params![id],
                |r| {
                    Ok(Account {
                        id: r.get(0)?,
                        email: r.get(1)?,
                        label: r.get(2)?,
                        provider: Provider::parse(&r.get::<_, String>(3)?),
                        pattern: r.get(4)?,
                        hue: r.get(5)?,
                        chroma: r.get(6)?,
                        lightness: r.get(7)?,
                        unread_count: r.get(8)?,
                        last_sync_at: r.get(9)?,
                        sync_error: r.get(10)?,
                        synced_messages: r.get(11)?,
                        remote_total: r.get(12)?,
                        backfill_done: r.get::<_, i64>(13)? != 0,
                    last_ok_at: r.get(14)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_accounts(&self) -> Result<Vec<Account>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.email, a.label, a.provider, a.pattern, a.hue, a.chroma, a.lightness,
                    (SELECT COUNT(*) FROM threads t WHERE t.account_id = a.id AND t.archived = 0 AND t.snoozed_until IS NULL AND t.unread = 1) AS unread_count,
                    a.last_sync_at, a.sync_error,
                    (SELECT COUNT(*) FROM messages m WHERE m.account_id = a.id) AS synced_messages,
                    a.remote_total, a.backfill_done, a.last_ok_at
             FROM accounts a ORDER BY a.rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Account {
                id: r.get(0)?,
                email: r.get(1)?,
                label: r.get(2)?,
                provider: Provider::parse(&r.get::<_, String>(3)?),
                pattern: r.get(4)?,
                hue: r.get(5)?,
                chroma: r.get(6)?,
                lightness: r.get(7)?,
                unread_count: r.get(8)?,
                last_sync_at: r.get(9)?,
                sync_error: r.get(10)?,
                synced_messages: r.get(11)?,
                remote_total: r.get(12)?,
                backfill_done: r.get::<_, i64>(13)? != 0,
                    last_ok_at: r.get(14)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    #[allow(dead_code)]
    pub fn get_backfill_state(&self, account_id: &str) -> Result<(Option<String>, bool, i64)> {
        self.conn
            .query_row(
                "SELECT backfill_cursor, backfill_done, remote_total FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?)),
            )
            .map_err(Into::into)
    }

    pub fn set_backfill_state(
        &self,
        account_id: &str,
        cursor: Option<&str>,
        done: bool,
        remote_total: Option<i64>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE accounts SET backfill_cursor = ?2, backfill_done = ?3,
             remote_total = COALESCE(?4, remote_total) WHERE id = ?1",
            params![account_id, cursor, i64::from(done), remote_total],
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn existing_thread_ids(&self, account_id: &str) -> Result<HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM threads WHERE account_id = ?1")?;
        let rows = stmt.query_map(params![account_id], |r| r.get::<_, String>(0))?;
        let mut set = HashSet::new();
        for id in rows.flatten() {
            set.insert(id);
        }
        Ok(set)
    }

    pub fn existing_message_ids(&self, account_id: &str) -> Result<HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM messages WHERE account_id = ?1")?;
        let rows = stmt.query_map(params![account_id], |r| r.get::<_, String>(0))?;
        let mut set = HashSet::new();
        for id in rows.flatten() {
            set.insert(id);
        }
        Ok(set)
    }

    pub fn thread_needs_hydration(&self, thread_id: &str) -> Result<Option<(String, Provider, Vec<String>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.account_id, a.provider
             FROM messages m JOIN accounts a ON a.id = m.account_id
             WHERE m.thread_id = ?1 AND m.body_hydrated = 0",
        )?;
        let rows: Vec<(String, String, Provider)> = stmt
            .query_map(params![thread_id], |r| {
                Ok((r.get(0)?, r.get(1)?, Provider::parse(&r.get::<_, String>(2)?)))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if rows.is_empty() {
            return Ok(None);
        }
        let aid = rows[0].1.clone();
        let prov = rows[0].2;
        let mids = rows.into_iter().map(|(id, _, _)| id).collect();
        Ok(Some((aid, prov, mids)))
    }

    pub fn set_sync_state(&self, account_id: &str, ts: i64, err: Option<&str>, cursor: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE accounts SET last_sync_at = ?2, sync_error = ?3, sync_cursor = COALESCE(?4, sync_cursor),
                    last_ok_at = CASE WHEN ?3 IS NULL THEN ?2 ELSE last_ok_at END
             WHERE id = ?1",
            params![account_id, ts, err, cursor],
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn get_sync_cursor(&self, account_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT sync_cursor FROM accounts WHERE id = ?1", params![account_id], |r| r.get(0))
            .optional()
            .map(|o| o.flatten())
            .map_err(Into::into)
    }

    /// Atomically ingest a batch of messages and recompute affected thread summaries + FTS5 rows.
    pub fn upsert_messages(&mut self, account_email: &str, msgs: &[RawMessage]) -> Result<()> {
        if msgs.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        let mut touched_threads: HashSet<(String, String)> = HashSet::new();
        let me_lower = account_email.to_ascii_lowercase();

        for m in msgs {
            let already_exists: bool = tx
                .query_row("SELECT 1 FROM messages WHERE id = ?1", params![m.id], |_| Ok(true))
                .optional()?
                .unwrap_or(false);
            let cleaned = crate::prose::clean_full(&m.body_text, m.body_html.as_deref());
            let extras = clean_extras_json(&cleaned);
            let (clean, quoted) = (cleaned.body, cleaned.quoted_snippet);
            // the stored text part is never empty when there is an HTML one, so search and replies have words to use
            let plain = if m.body_text.trim().is_empty() {
                m.body_html.as_deref().map(html_to_plain).unwrap_or_default()
            } else {
                m.body_text.clone()
            };
            let first = first_sentence(&clean);
            let is_plate = detect_html_plate(m.body_html.as_deref());
            let subj = normalize_subject(&m.subject);

            // Ensure thread row exists before message FK insert
            tx.execute(
                "INSERT OR IGNORE INTO threads (id, account_id, subject, sender_name, sender_email, snippet, last_ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![m.thread_id, m.account_id, subj, m.from_name, m.from_email, m.snippet, m.ts],
            )?;

            let to_json = serde_json::to_string(&m.to_addrs)?;
            let cc_json = serde_json::to_string(&m.cc_addrs)?;
            let att_json = serde_json::to_string(&m.attachments)?;

            tx.execute(
                "INSERT INTO messages (
                    id, thread_id, account_id, rfc_message_id, in_reply_to,
                    from_name, from_email, to_json, cc_json, subject, snippet, ts,
                    is_unread, is_starred, in_inbox, is_sent,
                    body_text, body_html, clean_body, first_sentence, quoted_snippet,
                    is_html_plate, list_unsubscribe, list_unsubscribe_header, list_unsubscribe_post,
                    ics_raw, body_hydrated, attachments_json, clean_extras, clean_version
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30)
                 ON CONFLICT(id) DO UPDATE SET
                    clean_extras = CASE WHEN length(excluded.clean_body) > 0 THEN excluded.clean_extras ELSE messages.clean_extras END,
                    clean_version = CASE WHEN length(excluded.clean_body) > 0 THEN excluded.clean_version ELSE messages.clean_version END,
                    is_unread = excluded.is_unread,
                    is_starred = excluded.is_starred,
                    in_inbox = excluded.in_inbox,
                    body_text = CASE WHEN length(excluded.body_text) > 0 THEN excluded.body_text ELSE messages.body_text END,
                    body_html = COALESCE(excluded.body_html, messages.body_html),
                    clean_body = CASE WHEN length(excluded.clean_body) > 0 THEN excluded.clean_body ELSE messages.clean_body END,
                    first_sentence = CASE WHEN length(excluded.first_sentence) > 0 THEN excluded.first_sentence ELSE messages.first_sentence END,
                    quoted_snippet = COALESCE(excluded.quoted_snippet, messages.quoted_snippet),
                    is_html_plate = CASE WHEN excluded.body_hydrated = 1 THEN excluded.is_html_plate ELSE messages.is_html_plate END,
                    list_unsubscribe = MAX(messages.list_unsubscribe, excluded.list_unsubscribe),
                    list_unsubscribe_header = COALESCE(excluded.list_unsubscribe_header, messages.list_unsubscribe_header),
                    list_unsubscribe_post = MAX(messages.list_unsubscribe_post, excluded.list_unsubscribe_post),
                    ics_raw = COALESCE(excluded.ics_raw, messages.ics_raw),
                    body_hydrated = MAX(messages.body_hydrated, excluded.body_hydrated),
                    attachments_json = CASE WHEN excluded.body_hydrated = 1 THEN excluded.attachments_json ELSE messages.attachments_json END",
                params![
                    m.id, m.thread_id, m.account_id, m.rfc_message_id, m.in_reply_to,
                    m.from_name, m.from_email, to_json, cc_json, subj, m.snippet, m.ts,
                    i64::from(m.is_unread), i64::from(m.is_starred), i64::from(m.in_inbox), i64::from(m.is_sent),
                    plain, m.body_html, clean, first, quoted,
                    i64::from(is_plate), i64::from(m.list_unsubscribe), m.list_unsubscribe_header,
                    i64::from(m.list_unsubscribe_post), m.ics_raw, i64::from(m.body_hydrated), att_json,
                    extras, crate::prose::VERSION,
                ],
            )?;

            tx.execute("DELETE FROM messages_fts WHERE msg_id = ?1", params![m.id])?;
            tx.execute(
                "INSERT INTO messages_fts (msg_id, thread_id, account_id, subject, from_name, from_email, clean_body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![m.id, m.thread_id, m.account_id, subj, m.from_name, m.from_email, clean],
            )?;

            if !already_exists {
                index_message_contacts(
                    &tx,
                    &m.account_id,
                    &me_lower,
                    &m.thread_id,
                    &m.from_name,
                    &m.from_email,
                    &m.to_addrs,
                    &m.cc_addrs,
                    m.ts,
                    m.is_sent,
                )?;
            }

            touched_threads.insert((m.thread_id.clone(), m.account_id.clone()));
        }

        for (tid, _aid) in touched_threads {
            recompute_thread(&tx, &tid, &me_lower)?;
        }

        tx.commit()?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn list_threads(
        &self,
        account_id: Option<&str>,
        mailbox: &str,
        split: Option<&str>,
        query: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ThreadSummary>> {
        self.list_threads_page(account_id, mailbox, split, query, limit, 0)
    }

    pub fn list_threads_page(
        &self,
        account_id: Option<&str>,
        mailbox: &str,
        split: Option<&str>,
        query: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ThreadSummary>> {
        let mut sql = String::from(
            "SELECT t.id, t.account_id, a.label, a.email, t.subject, t.sender_name, t.sender_email,
                    t.snippet, t.last_ts, t.unread, t.starred, t.archived, t.snoozed_until,
                    t.split, t.message_count, t.has_attachments, t.has_html_plate
             FROM threads t
             JOIN accounts a ON a.id = t.account_id
             WHERE 1=1",
        );
        let mut bind: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(aid) = account_id.filter(|s| !s.is_empty() && *s != "all") {
            sql.push_str(" AND t.account_id = ?");
            bind.push(aid.to_string().into());
        }

        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            // Search looks through all mail. Words are matched in subject, sender and text;
            // `from:` `to:` `has:file` `is:unread` `is:starred` `in:sent` `before:` `after:` narrow it.
            let (words, filters) = parse_search(q);
            // Spam and Trash are searched only from inside them.
            if !matches!(mailbox, "spam" | "trash") {
                sql.push_str(" AND t.split NOT IN ('spam', 'trash')");
            } else {
                sql.push_str(" AND t.split = ?");
                bind.push(mailbox.to_string().into());
            }
            if !words.is_empty() {
                sql.push_str(" AND t.id IN (SELECT DISTINCT thread_id FROM messages_fts WHERE messages_fts MATCH ?)");
                bind.push(build_fts_query(&words).into());
            }
            for (clause, value) in filters {
                sql.push_str(clause);
                if let Some(v) = value {
                    for _ in 0..clause.matches('?').count() {
                        bind.push(v.clone());
                    }
                }
            }
        } else {
            match mailbox {
                "all" => {}
                "waiting" => sql.push_str(" AND t.archived = 0 AND t.snoozed_until IS NULL AND t.split = 'waiting'"),
                "snoozed" => sql.push_str(" AND t.snoozed_until IS NOT NULL"),
                "starred" => sql.push_str(" AND t.starred = 1"),
                "sent" => sql.push_str(" AND t.id IN (SELECT DISTINCT thread_id FROM messages WHERE is_sent = 1)"),
                "done" => sql.push_str(" AND t.archived = 1 AND t.split NOT IN ('spam', 'trash')"),
                // Needs you: still in the inbox, the newest message is someone else's, and the
                // model thinks you will answer it.
                "needs" => {
                    sql.push_str(NEEDS_YOU_SQL);
                    bind.push(crate::decider::CUTOFF.into());
                }
                "spam" => sql.push_str(" AND t.split = 'spam'"),
                "trash" => sql.push_str(" AND t.split = 'trash'"),
                _ => {
                    // inbox
                    sql.push_str(" AND t.archived = 0 AND t.snoozed_until IS NULL AND t.is_sent_only = 0");
                    if let Some(sp) = split.filter(|s| !s.is_empty() && *s != "everything") {
                        sql.push_str(" AND t.split = ?");
                        bind.push(sp.to_string().into());
                    }
                }
            }
        }

        sql.push_str(" ORDER BY t.last_ts DESC LIMIT ? OFFSET ?");
        bind.push(limit.clamp(1, 50_000).into());
        bind.push(offset.max(0).into());

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind), |r| {
            Ok(ThreadSummary {
                id: r.get(0)?,
                account_id: r.get(1)?,
                account_label: r.get(2)?,
                account_email: r.get(3)?,
                subject: r.get(4)?,
                sender_name: r.get(5)?,
                sender_email: r.get(6)?,
                snippet: r.get(7)?,
                last_ts: r.get(8)?,
                unread: r.get::<_, i64>(9)? != 0,
                starred: r.get::<_, i64>(10)? != 0,
                archived: r.get::<_, i64>(11)? != 0,
                snoozed_until: r.get(12)?,
                split: r.get(13)?,
                message_count: r.get(14)?,
                has_attachments: r.get::<_, i64>(15)? != 0,
                has_html_plate: r.get::<_, i64>(16)? != 0,
                nsfw: false,
            })
        })?;
        let mut list = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        if crate::nsfw::enabled() {
            self.nsfw_index()?.mark(&mut list);
        }
        Ok(list)
    }

    pub fn get_thread(&self, thread_id: &str) -> Result<Option<ThreadDetail>> {
        let summary: Option<ThreadSummary> = self
            .conn
            .query_row(
                "SELECT t.id, t.account_id, a.label, a.email, t.subject, t.sender_name, t.sender_email,
                        t.snippet, t.last_ts, t.unread, t.starred, t.archived, t.snoozed_until,
                        t.split, t.message_count, t.has_attachments, t.has_html_plate
                 FROM threads t JOIN accounts a ON a.id = t.account_id WHERE t.id = ?1",
                params![thread_id],
                |r| {
                    Ok(ThreadSummary {
                        id: r.get(0)?,
                        account_id: r.get(1)?,
                        account_label: r.get(2)?,
                        account_email: r.get(3)?,
                        subject: r.get(4)?,
                        sender_name: r.get(5)?,
                        sender_email: r.get(6)?,
                        snippet: r.get(7)?,
                        last_ts: r.get(8)?,
                        unread: r.get::<_, i64>(9)? != 0,
                        starred: r.get::<_, i64>(10)? != 0,
                        archived: r.get::<_, i64>(11)? != 0,
                        snoozed_until: r.get(12)?,
                        split: r.get(13)?,
                        message_count: r.get(14)?,
                        has_attachments: r.get::<_, i64>(15)? != 0,
                        has_html_plate: r.get::<_, i64>(16)? != 0,
                        nsfw: false,
                    })
                },
            )
            .optional()?;
        let Some(mut summary) = summary else {
            return Ok(None);
        };
        if crate::nsfw::enabled() {
            summary.nsfw = self.nsfw_index()?.hides(&summary);
        }
        let me_lower = summary.account_email.to_ascii_lowercase();

        let mut stmt = self.conn.prepare(
            "SELECT id, thread_id, account_id, rfc_message_id, from_name, from_email,
                    to_json, cc_json, subject, ts, is_unread, is_sent,
                    clean_body, first_sentence, quoted_snippet, body_html IS NOT NULL,
                    is_html_plate, attachments_json, list_unsubscribe, ics_raw, rsvp_status, clean_extras
             FROM messages WHERE thread_id = ?1 ORDER BY ts ASC",
        )?;

        let mut messages: Vec<MessageView> = stmt
            .query_map(params![thread_id], |r| {
                let from_email: String = r.get(5)?;
                let is_sent = r.get::<_, i64>(11)? != 0;
                let is_from_me = is_sent || from_email.to_ascii_lowercase() == me_lower;
                let to_addrs: Vec<String> = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
                let cc_addrs: Vec<String> = serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default();
                let attachments: Vec<AttachmentMeta> = serde_json::from_str(&r.get::<_, String>(17)?).unwrap_or_default();
                let subject: String = r.get(8)?;
                let clean_body: String = r.get(12)?;
                let otp_code = crate::otp::extract_otp_code(&subject, &clean_body).map(|(c, _, _)| c);
                let can_unsubscribe = r.get::<_, i64>(18)? != 0;
                let ics_raw: Option<String> = r.get(19)?;
                let rsvp_status: Option<String> = r.get(20)?;
                let calendar_event = ics_raw
                    .as_deref()
                    .and_then(|raw| crate::ics::parse_ics(raw, &summary.account_email, rsvp_status.as_deref()));
                let extras: CleanExtras = r
                    .get::<_, Option<String>>(21)?
                    .and_then(|j| serde_json::from_str(&j).ok())
                    .unwrap_or_default();
                // Links are byte ranges into this exact text; drop any that no longer fit it.
                let links = extras
                    .links
                    .into_iter()
                    .filter(|l| l.start < l.end && l.end <= clean_body.len() && clean_body.is_char_boundary(l.start) && clean_body.is_char_boundary(l.end))
                    .collect();
                let marks = extras
                    .marks
                    .into_iter()
                    .filter(|l| l.start < l.end && l.end <= clean_body.len() && clean_body.is_char_boundary(l.start) && clean_body.is_char_boundary(l.end))
                    .collect();
                let quoted_lines = extras.quoted_text.as_deref().map(|q| q.lines().count() as u32).unwrap_or(0);
                Ok(MessageView {
                    id: r.get(0)?,
                    thread_id: r.get(1)?,
                    account_id: r.get(2)?,
                    rfc_message_id: r.get(3)?,
                    from_name: r.get(4)?,
                    from_email,
                    to_addrs,
                    cc_addrs,
                    subject,
                    ts: r.get(9)?,
                    is_unread: r.get::<_, i64>(10)? != 0,
                    is_from_me,
                    clean_body,
                    first_sentence: r.get(13)?,
                    quoted_snippet: r.get(14)?,
                    has_html: r.get::<_, i64>(15)? != 0,
                    is_html_plate: r.get::<_, i64>(16)? != 0,
                    attachments,
                    cc_added: Vec::new(),
                    links,
                    marks,
                    quoted_text: extras.quoted_text,
                    quoted_lines,
                    otp_code,
                    can_unsubscribe,
                    calendar_event,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        // Compute inline CC-added events + participants list
        let mut seen_addrs: HashSet<String> = HashSet::new();
        let mut participants_map: BTreeMap<String, ParticipantInfo> = BTreeMap::new();
        for (idx, m) in messages.iter_mut().enumerate() {
            let mut new_here = Vec::new();
            for addr in m.to_addrs.iter().chain(m.cc_addrs.iter()) {
                let norm = extract_email(addr);
                if idx > 0 && !seen_addrs.contains(&norm) && norm != me_lower {
                    new_here.push(display_name_of(addr));
                }
                seen_addrs.insert(norm.clone());
                participants_map.entry(norm.clone()).or_insert_with(|| ParticipantInfo {
                    name: display_name_of(addr),
                    email: norm.clone(),
                    note: if norm == me_lower { "you".into() } else if idx > 0 { "joined thread".into() } else { domain_of(&norm) },
                });
            }
            let from_norm = m.from_email.to_ascii_lowercase();
            seen_addrs.insert(from_norm.clone());
            participants_map.entry(from_norm.clone()).or_insert_with(|| ParticipantInfo {
                name: if m.is_from_me { "You".into() } else { m.from_name.clone() },
                email: from_norm.clone(),
                note: if m.is_from_me { "you".into() } else { domain_of(&from_norm) },
            });
            m.cc_added = new_here;
        }

        let first_unread_idx = messages.iter().position(|m| m.is_unread);
        Ok(Some(ThreadDetail {
            summary,
            messages,
            participants: participants_map.into_values().collect(),
            first_unread_idx,
        }))
    }

    pub fn get_message_html(&self, msg_id: &str) -> Result<Option<(String, String)>> {
        self.conn
            .query_row(
                "SELECT COALESCE(body_html, ''), clean_body FROM messages WHERE id = ?1",
                params![msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Apply one triage operation to many threads, in one transaction.
    pub fn triage_local(&self, ids: &[String], op: crate::triage::Op, until_ts: Option<i64>, split: Option<&str>) -> Result<()> {
        use crate::triage::Op;
        let tx = self.conn.unchecked_transaction()?;
        for id in ids {
            match op {
                Op::Read | Op::Unread => {
                    let unread = i64::from(op == Op::Unread);
                    tx.execute("UPDATE threads SET unread = ?2 WHERE id = ?1", params![id, unread])?;
                    tx.execute("UPDATE messages SET is_unread = ?2 WHERE thread_id = ?1", params![id, unread])?;
                }
                Op::Archive | Op::Unarchive => {
                    let archived = i64::from(op == Op::Archive);
                    tx.execute("UPDATE threads SET archived = ?2, snoozed_until = NULL WHERE id = ?1", params![id, archived])?;
                    tx.execute("UPDATE messages SET in_inbox = ?2 WHERE thread_id = ?1", params![id, 1 - archived])?;
                }
                Op::Snooze => {
                    let until = until_ts.unwrap_or_else(|| chrono::Utc::now().timestamp() + 4 * 3600);
                    tx.execute("UPDATE threads SET snoozed_until = ?2, archived = 0 WHERE id = ?1", params![id, until])?;
                }
                Op::Unsnooze => {
                    tx.execute("UPDATE threads SET snoozed_until = NULL WHERE id = ?1", params![id])?;
                }
                Op::Star | Op::Unstar => {
                    let on = i64::from(op == Op::Star);
                    tx.execute("UPDATE threads SET starred = ?2 WHERE id = ?1", params![id, on])?;
                    tx.execute("UPDATE messages SET is_starred = ?2 WHERE thread_id = ?1", params![id, on])?;
                }
                Op::Split => {
                    tx.execute("UPDATE threads SET split = ?2, split_override = ?2 WHERE id = ?1", params![id, split])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Threads grouped by account, with each account's provider and the message ids involved.
    pub fn threads_by_account(&self, ids: &[String]) -> Result<crate::triage::ByAccount> {
        let mut out = crate::triage::ByAccount::new();
        let mut acct = self.conn.prepare(
            "SELECT t.account_id, a.provider FROM threads t JOIN accounts a ON a.id = t.account_id WHERE t.id = ?1",
        )?;
        let mut msgs = self.conn.prepare("SELECT id FROM messages WHERE thread_id = ?1")?;
        for id in ids {
            let Some((aid, prov)) = acct
                .query_row(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .optional()?
            else {
                continue;
            };
            let entry = out.entry(aid).or_insert_with(|| (Provider::parse(&prov), Vec::new(), Vec::new()));
            entry.1.push(id.clone());
            for m in msgs.query_map(params![id], |r| r.get::<_, String>(0))? {
                entry.2.push(m?);
            }
        }
        Ok(out)
    }

    /// Unread threads in the inbox, optionally one account's or one tab's.
    pub fn unread_inbox_thread_ids(&self, account: Option<&str>, split: Option<&str>) -> Result<Vec<String>> {
        let mut sql = String::from(
            "SELECT id FROM threads WHERE archived = 0 AND snoozed_until IS NULL AND is_sent_only = 0 AND unread = 1",
        );
        let mut bind: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(a) = account.filter(|a| !a.is_empty() && *a != "all") {
            sql.push_str(" AND account_id = ?");
            bind.push(a.to_string().into());
        }
        if let Some(sp) = split.filter(|s| !s.is_empty() && *s != "everything") {
            sql.push_str(" AND split = ?");
            bind.push(sp.to_string().into());
        }
        let mut stmt = self.conn.prepare(&sql)?;
        let ids = stmt
            .query_map(rusqlite::params_from_iter(bind), |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    pub fn set_thread_archived(&self, thread_id: &str, archived: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET archived = ?2, snoozed_until = NULL WHERE id = ?1",
            params![thread_id, i64::from(archived)],
        )?;
        self.conn.execute(
            "UPDATE messages SET in_inbox = ?2 WHERE thread_id = ?1",
            params![thread_id, i64::from(!archived)],
        )?;
        Ok(())
    }

    pub fn set_thread_unread(&self, thread_id: &str, unread: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET unread = ?2 WHERE id = ?1",
            params![thread_id, i64::from(unread)],
        )?;
        self.conn.execute(
            "UPDATE messages SET is_unread = ?2 WHERE thread_id = ?1",
            params![thread_id, i64::from(unread)],
        )?;
        Ok(())
    }

    pub fn snooze_thread(&self, thread_id: &str, until_ts: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET snoozed_until = ?2, archived = 0 WHERE id = ?1",
            params![thread_id, until_ts],
        )?;
        Ok(())
    }

    pub fn resurface_due_snoozes(&self, now: i64) -> Result<usize> {
        let n = self.conn.execute(
            "UPDATE threads SET snoozed_until = NULL, unread = 1, last_ts = ?1 WHERE snoozed_until IS NOT NULL AND snoozed_until <= ?1",
            params![now],
        )?;
        Ok(n)
    }

    pub fn enqueue_outbox(&self, id: &str, req: &SendRequest, send_after: i64) -> Result<OutboxItem> {
        let to_json = serde_json::to_string(&req.to)?;
        let cc_json = serde_json::to_string(&req.cc)?;
        let bcc_json = serde_json::to_string(&req.bcc)?;
        let att_json = serde_json::to_string(&req.attachments)?;
        self.conn.execute(
            "INSERT INTO outbox (id, account_id, to_json, cc_json, bcc_json, subject, body_text, body_html, attachments_json, ics_reply, reply_to_thread_id, in_reply_to, send_after, status)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'pending')",
            params![id, req.account_id, to_json, cc_json, bcc_json, req.subject, req.body_text, req.body_html, att_json, req.ics_reply, req.reply_to_thread_id, req.in_reply_to, send_after],
        )?;
        Ok(OutboxItem {
            id: id.to_string(),
            account_id: req.account_id.clone(),
            to_addrs: req.to.clone(),
            subject: req.subject.clone(),
            send_after,
            status: "pending".into(),
            error: None,
        })
    }

    pub fn cancel_outbox(&self, id: &str) -> Result<Option<SendRequest>> {
        let row: Option<(String, String, String, String, String, String, Option<String>, String, Option<String>, Option<String>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT account_id, to_json, cc_json, bcc_json, subject, body_text, body_html, attachments_json, ics_reply, reply_to_thread_id, in_reply_to
                 FROM outbox WHERE id = ?1 AND status IN ('pending', 'failed')",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?)),
            )
            .optional()?;
        if let Some((account_id, to_json, cc_json, bcc_json, subject, body_text, body_html, att_json, ics_reply, reply_to_thread_id, in_reply_to)) = row {
            self.conn.execute("UPDATE outbox SET status = 'cancelled' WHERE id = ?1", params![id])?;
            return Ok(Some(SendRequest {
                account_id,
                to: serde_json::from_str(&to_json).unwrap_or_default(),
                cc: serde_json::from_str(&cc_json).unwrap_or_default(),
                bcc: serde_json::from_str(&bcc_json).unwrap_or_default(),
                subject,
                body_text,
                body_html,
                attachments: serde_json::from_str(&att_json).unwrap_or_default(),
                reply_to_thread_id,
                in_reply_to,
                immediate: false,
                send_at: None,
                ics_reply,
            }));
        }
        Ok(None)
    }

    pub fn due_outbox(&self, now: i64) -> Result<Vec<(String, SendRequest)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, to_json, cc_json, bcc_json, subject, body_text, body_html, attachments_json, ics_reply, reply_to_thread_id, in_reply_to
             FROM outbox WHERE status = 'pending' AND send_after <= ?1",
        )?;
        let rows = stmt.query_map(params![now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SendRequest {
                    account_id: r.get(1)?,
                    to: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                    cc: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    bcc: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    subject: r.get(5)?,
                    body_text: r.get(6)?,
                    body_html: r.get(7)?,
                    attachments: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                    ics_reply: r.get(9)?,
                    reply_to_thread_id: r.get(10)?,
                    in_reply_to: r.get(11)?,
                    immediate: true,
                    send_at: None,
                },
            ))
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// A reply is shown in its thread the moment it is sent, as a local copy. Once the server's
    /// own copy has arrived the local one goes, or the reply would be there twice.
    pub fn drop_superseded_local_sent(&mut self) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let stale: Vec<(String, String, String)> = tx
            .prepare(
                "SELECT l.id, l.thread_id, lower(a.email) FROM messages l JOIN accounts a ON a.id = l.account_id
                 WHERE l.id LIKE 'local-sent-%' AND EXISTS (
                     SELECT 1 FROM messages r WHERE r.thread_id = l.thread_id AND r.is_sent = 1
                       AND r.id NOT LIKE 'local-sent-%' AND r.ts BETWEEN l.ts - 300 AND l.ts + 3600)",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, thread_id, me) in &stale {
            tx.execute("DELETE FROM messages_fts WHERE msg_id = ?1", params![id])?;
            tx.execute("DELETE FROM messages WHERE id = ?1", params![id])?;
            recompute_thread(&tx, thread_id, me)?;
        }
        tx.commit()?;
        Ok(stale.len())
    }

    /// Put a failed send back in the queue, to go now.
    pub fn retry_outbox(&self, id: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE outbox SET status = 'pending', error = NULL, send_after = ?2 WHERE id = ?1 AND status = 'failed'",
            params![id, chrono::Utc::now().timestamp()],
        )? > 0)
    }

    pub fn mark_outbox(&self, id: &str, status: &str, err: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET status = ?2, error = ?3 WHERE id = ?1",
            params![id, status, err],
        )?;
        Ok(())
    }

    pub fn status(&self, account_id: Option<&str>) -> Result<StatusResponse> {
        let accounts = self.list_accounts()?;
        let total_messages: i64 = self.conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
        let last_sync_at: Option<i64> = self
            .conn
            .query_row("SELECT MAX(last_sync_at) FROM accounts", [], |r| r.get(0))?;

        let filter = account_id.filter(|s| !s.is_empty() && *s != "all");
        let count_where = |cond: &str| -> Result<i64> {
            if let Some(aid) = filter {
                self.conn
                    .query_row(
                        &format!("SELECT COUNT(*) FROM threads WHERE account_id = ?1 AND {cond}"),
                        params![aid],
                        |r| r.get(0),
                    )
                    .map_err(Into::into)
            } else {
                self.conn
                    .query_row(&format!("SELECT COUNT(*) FROM threads WHERE {cond}"), [], |r| r.get(0))
                    .map_err(Into::into)
            }
        };

        let split_counts = SplitCounts {
            important: count_where("archived = 0 AND snoozed_until IS NULL AND is_sent_only = 0 AND split = 'important'")?,
            waiting: count_where("archived = 0 AND snoozed_until IS NULL AND split = 'waiting'")?,
            receipts: count_where("archived = 0 AND snoozed_until IS NULL AND is_sent_only = 0 AND split = 'receipts'")?,
            feeds: count_where("archived = 0 AND snoozed_until IS NULL AND is_sent_only = 0 AND split = 'feeds'")?,
            everything: count_where("archived = 0 AND snoozed_until IS NULL AND is_sent_only = 0")?,
        };
        let drafts_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM drafts", [], |r| r.get(0))
            .unwrap_or(0);
        let mailbox_counts = MailboxCounts {
            inbox: count_where("archived = 0 AND snoozed_until IS NULL AND is_sent_only = 0 AND unread = 1")?,
            waiting: split_counts.waiting,
            snoozed: count_where("snoozed_until IS NOT NULL")?,
            drafts: drafts_count,
            sent: count_where("id IN (SELECT DISTINCT thread_id FROM messages WHERE is_sent = 1)")?,
            done: count_where("archived = 1")?,
            needs: if crate::decider::is_on() { Some(self.needs_you_count(account_id)?) } else { None },
        };

        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, to_json, subject, send_after, status, error
             FROM outbox WHERE status = 'pending' OR (status = 'failed' AND send_after > ?1) ORDER BY send_after ASC",
        )?;
        // a send that failed stays listed for two weeks, until it is tried again or dismissed
        let pending_outbox = stmt
            .query_map(params![chrono::Utc::now().timestamp() - 14 * 86_400], |r| {
                Ok(OutboxItem {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    to_addrs: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                    subject: r.get(3)?,
                    send_after: r.get(4)?,
                    status: r.get(5)?,
                    error: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let now_ts = chrono::Utc::now().timestamp();
        let active_otps = self.recent_otps(now_ts, 45 * 60).unwrap_or_default();
        let latest_otp = active_otps.first().cloned();
        let sender_rules = self.list_sender_rules().unwrap_or_default();

        Ok(StatusResponse {
            accounts,
            total_messages,
            split_counts,
            mailbox_counts,
            last_sync_at,
            pending_outbox,
            latest_otp,
            recent_otps: active_otps,
            sender_rules,
        })
    }

    pub fn list_sender_rules(&self) -> Result<Vec<SenderRule>> {
        let mut stmt = self.conn.prepare(
            "SELECT sender_email, action, created_at FROM sender_rules ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SenderRule {
                sender_email: r.get(0)?,
                action: r.get(1)?,
                created_at: r.get(2)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Save a sender rule (`mute` | `feeds` | `unmute`) and retroactively apply it to existing inbox threads.
    pub fn set_sender_rule(&self, sender_email: &str, action: &str) -> Result<usize> {
        let norm = sender_email.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return Ok(0);
        }
        if action == "unmute" || action == "clear" {
            self.conn
                .execute("DELETE FROM sender_rules WHERE sender_email = ?1", params![norm])?;
            return Ok(0);
        }
        let now = chrono::Utc::now().timestamp();
        self.conn.execute(
            "INSERT INTO sender_rules (sender_email, action, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(sender_email) DO UPDATE SET action = excluded.action, created_at = excluded.created_at",
            params![norm, action, now],
        )?;
        let affected = if action == "mute" {
            self.conn.execute(
                "UPDATE threads SET archived = 1, unread = 0 WHERE lower(sender_email) = ?1 AND archived = 0",
                params![norm],
            )?
        } else if matches!(action, "feeds" | "important" | "receipts") {
            // A sender filed under a tab: everything of theirs goes there, now and later, except
            // threads moved by hand.
            self.conn.execute(
                "UPDATE threads SET split = ?2 WHERE lower(sender_email) = ?1 AND split_override IS NULL AND split != 'waiting'",
                params![norm, action],
            )?
        } else {
            0
        };
        Ok(affected)
    }

    /// Stop offering an address as a recipient, or start again.
    pub fn set_contact_hidden(&self, email: &str, hidden: bool) -> Result<()> {
        let email = email.trim().to_ascii_lowercase();
        if hidden {
            self.conn.execute(
                "INSERT OR IGNORE INTO contacts_hidden (email, created_at) VALUES (?1, ?2)",
                params![email, chrono::Utc::now().timestamp()],
            )?;
        } else {
            self.conn.execute("DELETE FROM contacts_hidden WHERE email = ?1", params![email])?;
        }
        Ok(())
    }

    pub fn hidden_contacts(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT email FROM contacts_hidden ORDER BY created_at DESC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Ids of this account's messages that are stored in full (body and all).
    pub fn hydrated_message_ids(&self, account_id: &str) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM messages WHERE account_id = ?1 AND body_hydrated = 1")?;
        let ids = stmt.query_map(params![account_id], |r| r.get::<_, String>(0))?.collect::<std::result::Result<_, _>>()?;
        Ok(ids)
    }

    /// Take read and flagged state from the server for messages already stored, and bring their
    /// threads up to date. Only messages whose state actually differs are touched.
    pub fn apply_message_flags(&mut self, account_email: &str, updates: &[(String, bool, bool)]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut threads: HashSet<String> = HashSet::new();
        for (id, unread, starred) in updates {
            let changed = tx.execute(
                "UPDATE messages SET is_unread = ?2, is_starred = ?3 WHERE id = ?1 AND (is_unread != ?2 OR is_starred != ?3)",
                params![id, i64::from(*unread), i64::from(*starred)],
            )?;
            if changed > 0 {
                if let Some(tid) = tx.query_row("SELECT thread_id FROM messages WHERE id = ?1", params![id], |r| r.get::<_, String>(0)).optional()? {
                    threads.insert(tid);
                }
            }
        }
        let me = account_email.to_ascii_lowercase();
        let n = threads.len();
        for tid in threads {
            recompute_thread(&tx, &tid, &me)?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// File these threads of one account under Spam or Trash, and let go of any that were
    /// there before and are not now (they were restored or emptied elsewhere).
    pub fn set_folder_threads(&mut self, account_id: &str, account_email: &str, which: &str, threads: &HashSet<String>) -> Result<()> {
        let tx = self.conn.transaction()?;
        let was: Vec<String> = tx
            .prepare("SELECT id FROM threads WHERE account_id = ?1 AND split_override = ?2")?
            .query_map(params![account_id, which], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        let me = account_email.to_ascii_lowercase();
        for id in was.iter().filter(|id| !threads.contains(*id)) {
            tx.execute("UPDATE threads SET split_override = NULL WHERE id = ?1", params![id])?;
            recompute_thread(&tx, id, &me)?;
        }
        for id in threads {
            tx.execute(
                "UPDATE threads SET split = ?2, split_override = ?2, archived = 1, snoozed_until = NULL WHERE id = ?1",
                params![id, which],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Back to the inbox: no longer Spam or Trash, and sorted into a tab by the usual rules.
    pub fn restore_folder_threads(&mut self, ids: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for id in ids {
            let me: Option<String> = tx
                .query_row(
                    "SELECT lower(a.email) FROM threads t JOIN accounts a ON a.id = t.account_id WHERE t.id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute("UPDATE threads SET split_override = NULL, archived = 0 WHERE id = ?1", params![id])?;
            tx.execute("UPDATE messages SET in_inbox = 1 WHERE thread_id = ?1 AND is_sent = 0", params![id])?;
            if let Some(me) = me {
                recompute_thread(&tx, id, &me)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The newest message of each inbox thread, when it is someone else's, has its text, is
    /// recent and has no score yet.
    pub fn decider_pending(&self, since: i64, limit: i64) -> Result<Vec<crate::decider::Pending>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.thread_id, m.from_name, lower(m.from_email), m.to_json, m.cc_json, m.subject, m.clean_body,
                    m.list_unsubscribe, lower(a.email)
             FROM threads t
             JOIN accounts a ON a.id = t.account_id
             JOIN messages m ON m.thread_id = t.id AND m.ts = (SELECT MAX(ts) FROM messages WHERE thread_id = t.id)
             WHERE t.archived = 0 AND t.snoozed_until IS NULL AND t.split NOT IN ('spam', 'trash')
               AND m.is_sent = 0 AND m.body_hydrated = 1 AND m.ts >= ?1 AND length(trim(m.clean_body)) >= 20
               AND NOT EXISTS (SELECT 1 FROM message_scores s WHERE s.msg_id = m.id)
             ORDER BY m.ts DESC LIMIT ?2",
        )?;
        let rows: Vec<(String, String, String, String, String, String, String, String, i64, String)> = stmt
            .query_map(params![since, limit], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for (msg_id, thread_id, from_name, from_email, to_json, cc_json, subject, body, unsub, me) in rows {
            if from_email == me || self.is_own_address(&from_email)? || self.is_muted_sender(&from_email)? {
                continue;
            }
            let to: Vec<String> = serde_json::from_str(&to_json).unwrap_or_default();
            let cc: Vec<String> = serde_json::from_str(&cc_json).unwrap_or_default();
            let mine = |list: &[String]| list.iter().any(|a| a.to_ascii_lowercase().contains(&me));
            out.push(crate::decider::Pending {
                from: format!("{from_name} <{from_email}>"),
                subject,
                addressed: if mine(&to) { "in To" } else if mine(&cc) { "in Cc" } else { "not addressed directly (list or bcc)" },
                others: (to.len() + cc.len()).saturating_sub(1),
                body,
                written_before: self.has_written_to(&from_email)?,
                in_thread: self.thread_has_sent(&thread_id)?,
                unsubscribe: unsub != 0,
                msg_id,
            });
        }
        Ok(out)
    }

    pub fn save_score(&self, msg_id: &str, needs_reply: f64, kind: &str, model: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO message_scores (msg_id, needs_reply, kind, model, scored_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![msg_id, needs_reply, kind, model, chrono::Utc::now().timestamp()],
        )?;
        Ok(())
    }

    /// How many threads are under "Needs you", in one account or all.
    pub fn needs_you_count(&self, account_id: Option<&str>) -> Result<i64> {
        let acct = account_id.filter(|s| !s.is_empty() && *s != "all");
        let sql = format!(
            "SELECT COUNT(*) FROM threads t WHERE {} {NEEDS_YOU_SQL}",
            if acct.is_some() { "t.account_id = ?1" } else { "?1 IS NULL" }
        );
        Ok(self.conn.query_row(&sql, params![acct, crate::decider::CUTOFF], |r| r.get(0))?)
    }

    /// Everything hidden while NSFW mail is hidden.
    pub fn nsfw_index(&self) -> Result<crate::nsfw::Index> {
        let mut ix = crate::nsfw::Index::default();
        let mut stmt = self.conn.prepare("SELECT thread_id FROM thread_nsfw WHERE p >= ?1")?;
        for id in stmt.query_map(params![crate::nsfw::THREAD_AT], |r| r.get::<_, String>(0))? {
            ix.threads.insert(id?);
        }
        let mut stmt = self.conn.prepare("SELECT key, name, p, manual FROM nsfw_senders WHERE manual IS NOT NULL OR p >= ?1")?;
        let rows = stmt.query_map(params![crate::nsfw::SENDER_AT], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?, r.get::<_, Option<i64>>(3)?))
        })?;
        for row in rows {
            let (key, _name, _p, manual) = row?;
            if manual == Some(0) {
                ix.never.insert(key);
                continue;
            }
            // the name as the key spells it; short ones would match ordinary words in a subject
            let name = key.split('|').next().unwrap_or("").to_string();
            if name.chars().count() >= 6 {
                ix.names.push(name);
            }
            ix.senders.insert(key);
        }
        Ok(ix)
    }

    /// Senders with no judgement yet, busiest first, each with its newest subjects.
    pub fn nsfw_pending_senders(&self, limit: usize) -> Result<Vec<crate::nsfw::PendingSender>> {
        let known: HashSet<String> = self
            .conn
            .prepare("SELECT key FROM nsfw_senders")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = self.conn.prepare(
            "SELECT sender_name, lower(sender_email), subject, substr(snippet, 1, 200) FROM threads
             WHERE split NOT IN ('spam', 'trash') ORDER BY last_ts DESC",
        )?;
        let mut by: std::collections::HashMap<String, crate::nsfw::PendingSender> = std::collections::HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
        for row in rows {
            let (name, email, subject, preview) = row?;
            let key = crate::nsfw::sender_key(&name, &email);
            if known.contains(&key) || key.starts_with('|') {
                continue;
            }
            let p = by.entry(key.clone()).or_insert_with(|| {
                order.push(key.clone());
                crate::nsfw::PendingSender { key: key.clone(), name, email, recent: Vec::new() }
            });
            if p.recent.len() < 8 {
                p.recent.push((subject, preview));
            }
        }
        Ok(order.into_iter().take(limit).filter_map(|k| by.remove(&k)).collect())
    }

    /// Threads whose newest message has not been judged, newest first.
    /// "Newest" has to be one message even when two share a second, or a thread is never done.
    pub fn nsfw_pending_threads(&self, limit: i64) -> Result<Vec<crate::nsfw::PendingThread>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, m.id, t.sender_name, lower(t.sender_email), t.subject,
                    CASE WHEN length(trim(m.clean_body)) >= 20 THEN m.clean_body ELSE t.snippet END
             FROM threads t
             JOIN messages m ON m.id = (SELECT id FROM messages WHERE thread_id = t.id ORDER BY ts DESC, id DESC LIMIT 1)
             LEFT JOIN thread_nsfw n ON n.thread_id = t.id
             WHERE t.split NOT IN ('spam', 'trash') AND (n.msg_id IS NULL OR n.msg_id != m.id) AND t.last_ts >= ?2
             ORDER BY t.last_ts DESC LIMIT ?1",
        )?;
        // A year of threads is read one by one; older mail is covered by what is known of its sender.
        let since = chrono::Utc::now().timestamp() - 365 * 86_400;
        let rows = stmt.query_map(params![limit, since], |r| {
            Ok(crate::nsfw::PendingThread {
                thread_id: r.get(0)?,
                msg_id: r.get(1)?,
                sender_name: r.get(2)?,
                sender_email: r.get(3)?,
                subject: r.get(4)?,
                body: r.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// Senders the words left in doubt, whose pictures have not been looked at: each with the
    /// newest thread of theirs, and the newest message of theirs that has its HTML.
    pub fn nsfw_senders_to_look_at(&self, limit: usize) -> Result<Vec<crate::nsfw::LookAt>> {
        let doubt: Vec<String> = self
            .conn
            .prepare("SELECT key FROM nsfw_senders WHERE manual IS NULL AND img_p IS NULL AND p >= ?1 AND p < ?2 ORDER BY p DESC")?
            .query_map(params![crate::nsfw::LOOK_FROM, crate::nsfw::SENDER_AT], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        if doubt.is_empty() {
            return Ok(Vec::new());
        }
        let want: HashSet<&str> = doubt.iter().map(String::as_str).collect();
        // who they are in the threads table: name and address pairs, newest thread first
        let mut stmt = self.conn.prepare(
            "SELECT id, sender_name, lower(sender_email) FROM threads WHERE split NOT IN ('spam', 'trash') ORDER BY last_ts DESC",
        )?;
        let mut found: std::collections::HashMap<String, crate::nsfw::LookAt> = std::collections::HashMap::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        for row in rows {
            let (thread_id, name, email) = row?;
            let key = crate::nsfw::sender_key(&name, &email);
            if want.contains(key.as_str()) && !found.contains_key(&key) {
                found.insert(key.clone(), crate::nsfw::LookAt { key, name, email, thread_id, subject: String::new(), html: None });
            }
        }
        let mut out: Vec<crate::nsfw::LookAt> = doubt.into_iter().filter_map(|k| found.remove(&k)).take(limit).collect();
        for l in &mut out {
            if let Some((subject, html)) = self.nsfw_newest_html(&l.name, &l.email)? {
                l.subject = subject;
                l.html = Some(html);
            }
        }
        Ok(out)
    }

    /// The newest message from this name and address that has pictures in its HTML.
    pub fn nsfw_newest_html(&self, name: &str, email: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT subject, body_html FROM messages
                 WHERE lower(from_email) = ?1 AND from_name = ?2 AND body_hydrated = 1 AND body_html LIKE '%<img%'
                 ORDER BY ts DESC LIMIT 1",
                params![email, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// What the pictures said of a sender. Sure enough, and it becomes what is known of them.
    pub fn nsfw_save_look(&self, key: &str, img_p: f64) -> Result<()> {
        self.conn.execute("UPDATE nsfw_senders SET img_p = ?2 WHERE key = ?1", params![key, img_p])?;
        if img_p >= crate::nsfw::PICTURES_MARK_SENDER_AT {
            self.conn.execute("UPDATE nsfw_senders SET p = MAX(COALESCE(p, 0), ?2) WHERE key = ?1", params![key, img_p])?;
        }
        Ok(())
    }

    pub fn nsfw_save_thread(&self, thread_id: &str, msg_id: &str, p: f64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO thread_nsfw (thread_id, msg_id, p, scored_at) VALUES (?1, ?2, ?3, ?4)",
            params![thread_id, msg_id, p, chrono::Utc::now().timestamp()],
        )?;
        Ok(())
    }

    pub fn nsfw_save_sender(&self, key: &str, name: &str, p: f64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO nsfw_senders (key, name, p, scored_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET p = MAX(COALESCE(p, 0), excluded.p), scored_at = excluded.scored_at",
            params![key, name, p, chrono::Utc::now().timestamp()],
        )?;
        Ok(())
    }

    /// A thread that is plainly NSFW says so of its sender too.
    pub fn nsfw_raise_sender(&self, key: &str, name: &str, p: f64) -> Result<()> {
        self.nsfw_save_sender(key, name, p)
    }

    /// What you say about a sender: hide always, never, or leave it to the model.
    pub fn nsfw_set_manual(&self, key: &str, name: &str, manual: Option<bool>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO nsfw_senders (key, name, manual, scored_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET manual = excluded.manual",
            params![key, name, manual.map(i64::from), chrono::Utc::now().timestamp()],
        )?;
        Ok(())
    }

    pub fn nsfw_sender_hidden(&self, name: &str, email: &str) -> bool {
        let key = crate::nsfw::sender_key(name, email);
        self.conn
            .query_row("SELECT p, manual FROM nsfw_senders WHERE key = ?1", params![key], |r| {
                Ok((r.get::<_, Option<f64>>(0)?, r.get::<_, Option<i64>>(1)?))
            })
            .map(|(p, manual)| match manual {
                Some(m) => m != 0,
                None => p.unwrap_or(0.0) >= crate::nsfw::SENDER_AT,
            })
            .unwrap_or(false)
    }

    /// Forget threads and their messages. Only for copies that will be read again from the server.
    pub fn delete_threads(&mut self, ids: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for id in ids {
            tx.execute("DELETE FROM messages_fts WHERE thread_id = ?1", params![id])?;
            tx.execute("DELETE FROM messages WHERE thread_id = ?1", params![id])?;
            tx.execute("DELETE FROM threads WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Message ids from this list that are not stored yet.
    pub fn unknown_message_ids(&self, ids: &[String]) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT 1 FROM messages WHERE id = ?1")?;
        let mut out = HashSet::new();
        for id in ids {
            if !stmt.exists(params![id])? {
                out.insert(id.clone());
            }
        }
        Ok(out)
    }

    /// Whether you have ever sent mail to this address, from any account.
    pub fn has_written_to(&self, email: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare("SELECT 1 FROM contacts WHERE email = ?1 AND sent_count > 0 LIMIT 1")?
            .exists(params![email.to_ascii_lowercase()])?)
    }

    /// One of your own addresses, on any account.
    pub fn is_own_address(&self, email: &str) -> Result<bool> {
        Ok(self.conn.prepare("SELECT 1 FROM accounts WHERE lower(email) = ?1 LIMIT 1")?.exists(params![email.to_ascii_lowercase()])?)
    }

    pub fn thread_has_sent(&self, thread_id: &str) -> Result<bool> {
        Ok(self.conn.prepare("SELECT 1 FROM messages WHERE thread_id = ?1 AND is_sent = 1 LIMIT 1")?.exists(params![thread_id])?)
    }

    pub fn thread_split(&self, thread_id: &str) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT split FROM threads WHERE id = ?1", params![thread_id], |r| r.get(0))
            .optional()?
            .unwrap_or_default())
    }

    pub fn is_muted_sender(&self, email: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare("SELECT 1 FROM sender_rules WHERE sender_email = ?1 AND action = 'mute' LIMIT 1")?
            .exists(params![email.to_ascii_lowercase()])?)
    }

    /// What each notification level would have said over the last `days` days: per level, how
    /// many, and the latest few as `(sender, subject)`.
    pub fn notify_preview(&self, days: i64) -> Result<serde_json::Value> {
        use crate::notify::{Facts, Level, NotifyPrefs, Why, decide};
        let since = chrono::Utc::now().timestamp() - days * 86400;
        let mut stmt = self.conn.prepare(
            "SELECT m.account_id, lower(m.from_email), m.from_name, m.to_json, m.list_unsubscribe, m.thread_id, m.subject,
                    m.body_text, t.split, a.email
             FROM messages m JOIN threads t ON t.id = m.thread_id JOIN accounts a ON a.id = m.account_id
             WHERE m.ts > ?1 AND m.is_sent = 0 ORDER BY m.ts DESC",
        )?;
        type Row = (String, String, String, String, bool, String, String, String, String, String);
        let rows: Vec<Row> = stmt
            .query_map(params![since], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? != 0, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let people = NotifyPrefs { level: Level::People, codes: false, accounts_off: vec![] };
        let direct = NotifyPrefs { level: Level::Direct, codes: false, accounts_off: vec![] };
        let (mut n_people, mut n_direct, mut n_codes) = (0usize, 0usize, 0usize);
        let mut examples: Vec<serde_json::Value> = Vec::new();
        for (aid, from, name, to_json, lu, tid, subject, body, split, me) in rows {
            if from == me.to_ascii_lowercase() || self.is_own_address(&from)? {
                continue;
            }
            let code = crate::otp::extract_otp_code(&subject, &body).map(|(c, _, _)| c);
            if code.is_some() {
                n_codes += 1;
            }
            let f = Facts {
                written_to: self.has_written_to(&from)?,
                your_thread: self.thread_has_sent(&tid)?,
                to_you: to_json.to_ascii_lowercase().contains(&me.to_ascii_lowercase()),
                code: None,
                split,
            };
            let as_people = decide(&people, &aid, &from, lu, &f);
            if as_people.is_some() {
                n_people += 1;
                if examples.len() < 6 {
                    examples.push(serde_json::json!({ "from": if name.is_empty() { from.clone() } else { name.clone() }, "subject": subject }));
                }
            }
            if matches!(decide(&direct, &aid, &from, lu, &f), Some(Why::Direct)) || as_people.is_some() {
                n_direct += 1;
            }
        }
        Ok(serde_json::json!({ "days": days, "people": n_people, "direct": n_direct, "codes": n_codes, "examples": examples }))
    }

    /// What you wrote in your latest sent messages from one account, newest first.
    pub fn recent_sent_bodies(&self, account_id: &str, limit: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT clean_body FROM messages WHERE account_id = ?1 AND is_sent = 1 AND length(clean_body) > 0
             ORDER BY ts DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![account_id, limit as i64], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The parts of a stored message that a forward quotes.
    pub fn get_forward_source(&self, msg_id: &str) -> Result<Option<ForwardSource>> {
        self.conn
            .query_row(
                "SELECT from_name, from_email, to_json, cc_json, subject, ts, body_text, body_html, attachments_json
                 FROM messages WHERE id = ?1",
                params![msg_id],
                |r| {
                    let atts: Vec<AttachmentMeta> = serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default();
                    Ok(ForwardSource {
                        from_name: r.get(0)?,
                        from_email: r.get(1)?,
                        to: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                        cc: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                        subject: r.get(4)?,
                        ts: r.get(5)?,
                        body_text: r.get(6)?,
                        body_html: r.get(7)?,
                        attachment_count: atts.len(),
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_message_attachment_context(
        &self,
        msg_id: &str,
    ) -> Result<Option<(String, Provider, String, Vec<AttachmentMeta>, Option<String>, Option<String>)>> {
        self.conn
            .query_row(
                "SELECT m.account_id, a.provider, a.email, m.attachments_json, m.ics_raw, m.rsvp_status
                 FROM messages m JOIN accounts a ON a.id = m.account_id
                 WHERE m.id = ?1",
                params![msg_id],
                |r| {
                    let atts: Vec<AttachmentMeta> = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
                    Ok((
                        r.get(0)?,
                        Provider::parse(&r.get::<_, String>(1)?),
                        r.get(2)?,
                        atts,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn save_message_ics(&self, msg_id: &str, ics_raw: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET ics_raw = ?2 WHERE id = ?1",
            params![msg_id, ics_raw],
        )?;
        Ok(())
    }

    pub fn set_message_rsvp(&self, msg_id: &str, status: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET rsvp_status = ?2 WHERE id = ?1",
            params![msg_id, status],
        )?;
        Ok(())
    }

    pub fn get_thread_unsubscribe_info(
        &self,
        thread_id: &str,
    ) -> Result<Option<(String, String, Provider, Option<String>, bool, String)>> {
        self.conn
            .query_row(
                "SELECT m.id, m.account_id, a.provider, m.list_unsubscribe_header, m.list_unsubscribe_post, m.from_email
                 FROM messages m JOIN accounts a ON a.id = m.account_id
                 WHERE m.thread_id = ?1 AND m.is_sent = 0
                 ORDER BY m.list_unsubscribe DESC, m.ts DESC LIMIT 1",
                params![thread_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        Provider::parse(&r.get::<_, String>(2)?),
                        r.get(3)?,
                        r.get::<_, i64>(4)? != 0,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn update_message_unsubscribe_headers(
        &self,
        msg_id: &str,
        header: Option<&str>,
        one_click: bool,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET list_unsubscribe = CASE WHEN ?2 IS NOT NULL THEN 1 ELSE list_unsubscribe END,
             list_unsubscribe_header = COALESCE(?2, list_unsubscribe_header),
             list_unsubscribe_post = MAX(list_unsubscribe_post, ?3)
             WHERE id = ?1",
            params![msg_id, header, i64::from(one_click)],
        )?;
        Ok(())
    }

    pub fn upsert_draft(&self, d: &DraftItem) -> Result<DraftItem> {
        let now = chrono::Utc::now().timestamp();
        let to_json = serde_json::to_string(&d.to)?;
        let cc_json = serde_json::to_string(&d.cc)?;
        let bcc_json = serde_json::to_string(&d.bcc)?;
        let att_json = serde_json::to_string(&d.attachments)?;
        self.conn.execute(
            "INSERT INTO drafts (id, account_id, to_json, cc_json, bcc_json, subject, body_text, body_html, attachments_json, reply_to_thread_id, in_reply_to, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(id) DO UPDATE SET
               account_id = excluded.account_id,
               to_json = excluded.to_json,
               cc_json = excluded.cc_json,
               bcc_json = excluded.bcc_json,
               subject = excluded.subject,
               body_text = excluded.body_text,
               body_html = excluded.body_html,
               attachments_json = excluded.attachments_json,
               reply_to_thread_id = excluded.reply_to_thread_id,
               in_reply_to = excluded.in_reply_to,
               updated_at = excluded.updated_at",
            params![
                d.id, d.account_id, to_json, cc_json, bcc_json, d.subject, d.body_text,
                d.body_html, att_json, d.reply_to_thread_id, d.in_reply_to, now
            ],
        )?;
        let mut out = d.clone();
        out.updated_at = now;
        Ok(out)
    }

    pub fn list_drafts(&self) -> Result<Vec<DraftItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, to_json, cc_json, bcc_json, subject, body_text, body_html,
                    attachments_json, reply_to_thread_id, in_reply_to, updated_at
             FROM drafts ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(DraftItem {
                id: r.get(0)?,
                account_id: r.get(1)?,
                to: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                cc: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                bcc: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                subject: r.get(5)?,
                body_text: r.get(6)?,
                body_html: r.get(7)?,
                attachments: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                reply_to_thread_id: r.get(9)?,
                in_reply_to: r.get(10)?,
                updated_at: r.get(11)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn delete_draft(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM drafts WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Scan recent non-archived incoming messages across ALL accounts for active OTP codes.
    pub fn recent_otps(&self, now_ts: i64, lookback_secs: i64) -> Result<Vec<OtpInfo>> {
        let since = now_ts - lookback_secs;
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.thread_id, m.account_id, a.label, m.from_name, m.from_email,
                    m.subject, m.clean_body, m.ts
             FROM messages m
             JOIN accounts a ON a.id = m.account_id
             JOIN threads t ON t.id = m.thread_id
             WHERE m.is_sent = 0 AND t.archived = 0 AND m.ts >= ?1
             ORDER BY m.ts DESC
             LIMIT 60",
        )?;
        let cands: Vec<crate::otp::OtpCandidate> = stmt
            .query_map(params![since], |r| {
                Ok(crate::otp::OtpCandidate {
                    msg_id: r.get(0)?,
                    thread_id: r.get(1)?,
                    account_id: r.get(2)?,
                    account_label: r.get(3)?,
                    from_name: r.get(4)?,
                    from_email: r.get(5)?,
                    subject: r.get(6)?,
                    body_text: r.get(7)?,
                    ts: r.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(crate::otp::detect_active_otps(&cands, now_ts))
    }

    /// Return the newest inbox threads' latest HTML message `(msg_id, html)` for background pre-warming.
    pub fn recent_inbox_html_messages(&self, limit: usize) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.body_html
             FROM threads t
             JOIN messages m ON m.id = (
                 SELECT m2.id FROM messages m2 WHERE m2.thread_id = t.id ORDER BY m2.ts DESC LIMIT 1
             )
             WHERE t.archived = 0 AND t.snoozed_until IS NULL AND t.is_sent_only = 0
               AND m.body_html IS NOT NULL AND length(m.body_html) > 0
             ORDER BY t.last_ts DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn thread_provider_info(&self, thread_id: &str) -> Result<Option<(String, Provider, String, Vec<String>)>> {
        let row: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT t.account_id, a.provider, a.email FROM threads t JOIN accounts a ON a.id = t.account_id WHERE t.id = ?1",
                params![thread_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((aid, prov, email)) = row else { return Ok(None) };
        let mut stmt = self.conn.prepare("SELECT id FROM messages WHERE thread_id = ?1")?;
        let ids: Vec<String> = stmt
            .query_map(params![thread_id], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Some((aid, Provider::parse(&prov), email, ids)))
    }

    // ───────────────────────────────────────────────────────────── Contacts index & profile lookup

    /// Ids of messages whose readable text was made by an older cleaner than `version`.
    pub fn messages_needing_reclean(&self, version: i64, limit: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM messages WHERE clean_version < ?1 AND (length(body_text) > 0 OR body_html IS NOT NULL) LIMIT ?2",
        )?;
        let ids = stmt.query_map(params![version, limit as i64], |r| r.get::<_, String>(0))?.flatten().collect();
        Ok(ids)
    }

    /// Remake the readable text of these messages from the bodies already stored.
    pub fn reclean_messages(&mut self, ids: &[String], version: i64) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut n = 0;
        for id in ids {
            let row: Option<(String, Option<String>)> = tx
                .query_row("SELECT body_text, body_html FROM messages WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((text, html)) = row else { continue };
            let cleaned = crate::prose::clean_full(&text, html.as_deref());
            let extras = clean_extras_json(&cleaned);
            let first = first_sentence(&cleaned.body);
            tx.execute(
                "UPDATE messages SET clean_body = ?2, first_sentence = ?3, quoted_snippet = ?4, clean_version = ?5, clean_extras = ?6 WHERE id = ?1",
                params![id, cleaned.body, first, cleaned.quoted_snippet, version, extras],
            )?;
            n += 1;
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn needs_contacts_backfill(&self) -> Result<bool> {
        let done: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_meta WHERE key = 'contacts_backfill_v1'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if done.as_deref() == Some("1") {
            return Ok(false);
        }
        let msg_count: i64 = self.conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
        Ok(msg_count > 0)
    }

    /// One-time single-pass backfill of `contacts`, `contacts_fts`, and `contact_threads`
    /// from all existing rows in `messages`. Safe to call repeatedly (recomputes mail counts
    /// while preserving cached directory metadata).
    pub fn backfill_contacts(&mut self) -> Result<usize> {
        use crate::contacts::{clean_display_name, is_better_display_name, is_valid_email, parse_address_pair};
        use std::collections::HashMap;

        struct Agg {
            display_name: String,
            sent_count: i64,
            recv_count: i64,
            last_sent_ts: i64,
            last_recv_ts: i64,
        }

        let mut agg: HashMap<(String, String), Agg> = HashMap::new();
        let mut threads_seen: HashSet<(String, String)> = HashSet::new();

        {
            let mut stmt = self.conn.prepare(
                "SELECT m.account_id, a.email, m.thread_id, m.from_name, m.from_email,
                        m.to_json, m.cc_json, m.ts, m.is_sent
                 FROM messages m
                 JOIN accounts a ON a.id = m.account_id",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let account_id: String = r.get(0)?;
                let acct_email: String = r.get(1)?;
                let thread_id: String = r.get(2)?;
                let from_name: String = r.get(3)?;
                let from_email_raw: String = r.get(4)?;
                let to_json: String = r.get(5)?;
                let cc_json: String = r.get(6)?;
                let ts: i64 = r.get(7)?;
                let is_sent: bool = r.get::<_, i64>(8)? != 0;

                let me_lower = acct_email.to_ascii_lowercase();
                let from_email = from_email_raw.trim().to_ascii_lowercase();
                let is_from_me = is_sent || from_email == me_lower;

                let to_addrs: Vec<String> = serde_json::from_str(&to_json).unwrap_or_default();
                let cc_addrs: Vec<String> = serde_json::from_str(&cc_json).unwrap_or_default();

                let mut bump = |email: String, name: &str, sent: bool| {
                    if email == me_lower || !is_valid_email(&email) {
                        return;
                    }
                    threads_seen.insert((email.clone(), thread_id.clone()));
                    let e = agg.entry((account_id.clone(), email.clone())).or_insert_with(|| Agg {
                        display_name: String::new(),
                        sent_count: 0,
                        recv_count: 0,
                        last_sent_ts: 0,
                        last_recv_ts: 0,
                    });
                    if is_better_display_name(&e.display_name, name, &email) {
                        e.display_name = clean_display_name(name, &email);
                    }
                    if sent {
                        e.sent_count += 1;
                        e.last_sent_ts = e.last_sent_ts.max(ts);
                    } else {
                        e.recv_count += 1;
                        e.last_recv_ts = e.last_recv_ts.max(ts);
                    }
                };

                if is_from_me {
                    for raw in to_addrs.iter().chain(cc_addrs.iter()) {
                        if let Some((em, nm)) = parse_address_pair(raw) {
                            bump(em, &nm, true);
                        }
                    }
                } else {
                    if is_valid_email(&from_email) {
                        bump(from_email.clone(), &from_name, false);
                    }
                    for raw in to_addrs.iter().chain(cc_addrs.iter()) {
                        if let Some((em, nm)) = parse_address_pair(raw) {
                            if em != from_email {
                                bump(em, &nm, false);
                            }
                        }
                    }
                }
            }
        }

        let now = chrono::Utc::now().timestamp();
        let tx = self.conn.transaction()?;
        let count = agg.len();

        for ((account_id, email), a) in &agg {
            let existing_name: Option<String> = tx
                .query_row(
                    "SELECT display_name FROM contacts WHERE account_id = ?1 AND email = ?2",
                    params![account_id, email],
                    |r| r.get(0),
                )
                .optional()?;
            let final_name = match existing_name.as_deref() {
                Some(cur) if !is_better_display_name(cur, &a.display_name, email) => cur.to_string(),
                _ => a.display_name.clone(),
            };
            tx.execute(
                "INSERT INTO contacts (
                    account_id, email, display_name, sent_count, recv_count,
                    last_sent_ts, last_recv_ts, source, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'mail', ?8)
                 ON CONFLICT(account_id, email) DO UPDATE SET
                    display_name = excluded.display_name,
                    sent_count = excluded.sent_count,
                    recv_count = excluded.recv_count,
                    last_sent_ts = excluded.last_sent_ts,
                    last_recv_ts = excluded.last_recv_ts,
                    source = CASE WHEN contacts.source IN ('directory', 'both') THEN 'both' ELSE 'mail' END,
                    updated_at = excluded.updated_at",
                params![
                    account_id,
                    email,
                    final_name,
                    a.sent_count,
                    a.recv_count,
                    a.last_sent_ts,
                    a.last_recv_ts,
                    now,
                ],
            )?;
        }

        for (email, tid) in &threads_seen {
            tx.execute(
                "INSERT OR IGNORE INTO contact_threads (email, thread_id) VALUES (?1, ?2)",
                params![email, tid],
            )?;
        }

        // Rebuild contacts_fts cleanly from the full contacts table
        tx.execute("DELETE FROM contacts_fts", [])?;
        tx.execute(
            "INSERT INTO contacts_fts (account_id, email, display_name, department, job_title)
             SELECT account_id, email, display_name, COALESCE(department, ''), COALESCE(job_title, '')
             FROM contacts",
            [],
        )?;

        tx.execute(
            "INSERT INTO app_meta (key, value) VALUES ('contacts_backfill_v1', '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            [],
        )?;

        tx.commit()?;
        Ok(count)
    }

    /// Cache remote directory contacts for `account_id` in SQLite so future lookups are instant and offline.
    pub fn upsert_directory_contacts(
        &mut self,
        account_id: &str,
        items: &[crate::contacts::DirectoryContact],
    ) -> Result<usize> {
        use crate::contacts::{clean_display_name, is_better_display_name, is_valid_email};
        if items.is_empty() {
            return Ok(0);
        }
        let now = chrono::Utc::now().timestamp();
        let tx = self.conn.transaction()?;
        let mut written = 0usize;

        for c in items {
            let email = c.email.trim().to_ascii_lowercase();
            if !is_valid_email(&email) {
                continue;
            }
            let existing_name: Option<String> = tx
                .query_row(
                    "SELECT display_name FROM contacts WHERE account_id = ?1 AND email = ?2",
                    params![account_id, email],
                    |r| r.get(0),
                )
                .optional()?;
            let clean_nm = clean_display_name(&c.name, &email);
            let final_name = match existing_name.as_deref() {
                Some(cur) if !is_better_display_name(cur, &clean_nm, &email) => cur.to_string(),
                _ => clean_nm,
            };

            tx.execute(
                "INSERT INTO contacts (
                    account_id, email, display_name, source,
                    job_title, department, office_location, company, directory_id, updated_at
                 ) VALUES (?1, ?2, ?3, 'directory', ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(account_id, email) DO UPDATE SET
                    display_name = excluded.display_name,
                    source = CASE WHEN contacts.source IN ('mail', 'both') OR contacts.sent_count > 0 OR contacts.recv_count > 0 THEN 'both' ELSE 'directory' END,
                    job_title = COALESCE(excluded.job_title, contacts.job_title),
                    department = COALESCE(excluded.department, contacts.department),
                    office_location = COALESCE(excluded.office_location, contacts.office_location),
                    company = COALESCE(excluded.company, contacts.company),
                    directory_id = COALESCE(excluded.directory_id, contacts.directory_id),
                    updated_at = excluded.updated_at",
                params![
                    account_id,
                    email,
                    final_name,
                    c.job_title,
                    c.department,
                    c.office_location,
                    c.company,
                    c.directory_id,
                    now,
                ],
            )?;
            sync_contact_fts_row(&tx, account_id, &email)?;
            written += 1;
        }
        tx.commit()?;
        Ok(written)
    }

    /// Fast (<5ms) local contact search ranked for `sending_account_id`.
    pub fn search_contacts(
        &self,
        sending_account_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ContactSuggestion>> {
        use crate::contacts::{ContactRow, rank_suggestions};

        let trimmed = query.trim();
        let mut rows: Vec<ContactRow> = Vec::new();
        let mut seen_keys: HashSet<(String, String)> = HashSet::new();

        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ContactRow> {
            Ok(ContactRow {
                account_id: r.get(0)?,
                email: r.get(1)?,
                display_name: r.get(2)?,
                sent_count: r.get(3)?,
                recv_count: r.get(4)?,
                last_sent_ts: r.get(5)?,
                last_recv_ts: r.get(6)?,
                source: r.get(7)?,
                job_title: r.get(8)?,
                department: r.get(9)?,
                office_location: r.get(10)?,
                company: r.get(11)?,
            })
        };

        if trimmed.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT account_id, email, display_name, sent_count, recv_count,
                        last_sent_ts, last_recv_ts, source, job_title, department, office_location, company
                 FROM contacts
                 ORDER BY sent_count DESC, last_sent_ts DESC, recv_count DESC, last_recv_ts DESC
                 LIMIT 80",
            )?;
            for item in stmt.query_map([], map_row)?.flatten() {
                rows.push(item);
            }
        } else {
            // 1. Sub-millisecond FTS5 prefix match across email, display_name, department, job_title
            let fts_q = build_fts_query(trimmed);
            if fts_q != "\"\"" {
                if let Ok(mut stmt) = self.conn.prepare(
                    "SELECT c.account_id, c.email, c.display_name, c.sent_count, c.recv_count,
                            c.last_sent_ts, c.last_recv_ts, c.source, c.job_title, c.department, c.office_location, c.company
                     FROM contacts c
                     JOIN contacts_fts f ON f.account_id = c.account_id AND f.email = c.email
                     WHERE contacts_fts MATCH ?1
                     ORDER BY c.sent_count DESC, c.last_sent_ts DESC, c.recv_count DESC, c.last_recv_ts DESC
                     LIMIT 200",
                ) {
                    if let Ok(iter) = stmt.query_map(params![fts_q], map_row) {
                        for item in iter.flatten() {
                            if seen_keys.insert((item.account_id.clone(), item.email.clone())) {
                                rows.push(item);
                            }
                        }
                    }
                }
            }

            // 2. Supplement with substring LIKE match so mid-word queries (e.g. "smith" in "jsmith@...")
            //    or "@domain" fragments are never missed.
            // one letter matches a third of the table mid-word; the word-start matches above are enough
            if trimmed.chars().count() >= 2 || rows.len() < 8 {
                let low = trimmed.to_ascii_lowercase();
                let like = format!("%{low}%");
                let mut stmt = self.conn.prepare(
                    "SELECT account_id, email, display_name, sent_count, recv_count,
                            last_sent_ts, last_recv_ts, source, job_title, department, office_location, company
                     FROM contacts
                     WHERE email LIKE ?1 OR lower(display_name) LIKE ?1
                     ORDER BY sent_count DESC, last_sent_ts DESC, recv_count DESC
                     LIMIT 60",
                )?;
                for item in stmt.query_map(params![like], map_row)?.flatten() {
                    if seen_keys.insert((item.account_id.clone(), item.email.clone())) {
                        rows.push(item);
                    }
                }
            }
        }

        let now = chrono::Utc::now().timestamp();
        // addresses you said never to offer again (wrong, dead, or not wanted) are left out
        let hidden: HashSet<String> = self
            .conn
            .prepare("SELECT email FROM contacts_hidden")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        rows.retain(|r| !hidden.contains(&r.email.to_ascii_lowercase()));
        Ok(rank_suggestions(&rows, trimmed, sending_account_id, now, limit.clamp(1, 30)))
    }

    /// Return merged contact profile details (title, department, office, thread count, last date) for `email`.
    pub fn get_contact_profile(&self, sending_account_id: Option<&str>, email: &str) -> Result<ContactProfile> {
        use crate::contacts::{clean_display_name, is_better_display_name};

        let norm = email.trim().to_ascii_lowercase();
        let send_acct = sending_account_id
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let mut stmt = self.conn.prepare(
            "SELECT account_id, display_name, sent_count, recv_count, last_sent_ts, last_recv_ts,
                    source, job_title, department, office_location, company
             FROM contacts
             WHERE email = ?1",
        )?;
        let mut name = String::new();
        let mut sent_count = 0i64;
        let mut recv_count = 0i64;
        let mut last_ts_raw = 0i64;
        let mut has_mail = false;
        let mut has_dir = false;
        let mut job_title: Option<String> = None;
        let mut department: Option<String> = None;
        let mut office_location: Option<String> = None;
        let mut company: Option<String> = None;

        let mut rows = stmt.query(params![norm])?;
        while let Some(r) = rows.next()? {
            let aid: String = r.get(0)?;
            let dn: String = r.get(1)?;
            let sc: i64 = r.get(2)?;
            let rc: i64 = r.get(3)?;
            let lst: i64 = r.get(4)?;
            let lrt: i64 = r.get(5)?;
            let src: String = r.get(6)?;
            let jt: Option<String> = r.get(7)?;
            let dep: Option<String> = r.get(8)?;
            let off: Option<String> = r.get(9)?;
            let comp: Option<String> = r.get(10)?;

            let is_same = send_acct.as_deref() == Some(aid.as_str());
            if is_better_display_name(&name, &dn, &norm) {
                name = clean_display_name(&dn, &norm);
            }
            sent_count += sc;
            recv_count += rc;
            last_ts_raw = last_ts_raw.max(lst).max(lrt);
            if src == "mail" || src == "both" || sc > 0 || rc > 0 {
                has_mail = true;
            }
            if (src == "directory" || src == "both") && (send_acct.is_none() || is_same) {
                has_dir = true;
                if job_title.is_none() {
                    job_title = jt.filter(|s| !s.trim().is_empty());
                }
                if department.is_none() {
                    department = dep.filter(|s| !s.trim().is_empty());
                }
                if office_location.is_none() {
                    office_location = off.filter(|s| !s.trim().is_empty());
                }
                if company.is_none() {
                    company = comp.filter(|s| !s.trim().is_empty());
                }
            }
        }
        drop(rows);
        drop(stmt);

        let thread_count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM contact_threads WHERE email = ?1",
                params![norm],
                |r| r.get(0),
            )
            .unwrap_or(0);

        let source = match (has_mail, has_dir) {
            (true, true) => "both",
            (false, true) => "directory",
            _ => "mail",
        }
        .to_string();

        let recent: Vec<(String, i64)> = self
            .conn
            .prepare(
                "SELECT t.subject, t.last_ts FROM contact_threads c JOIN threads t ON t.id = c.thread_id
                 WHERE c.email = ?1 ORDER BY t.last_ts DESC LIMIT 4",
            )?
            .query_map(params![norm], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let first_ts: Option<i64> = self
            .conn
            .query_row(
                "SELECT MIN(m.ts) FROM contact_threads c JOIN messages m ON m.thread_id = c.thread_id WHERE c.email = ?1",
                params![norm],
                |r| r.get(0),
            )
            .unwrap_or(None);

        Ok(ContactProfile {
            recent,
            first_ts,
            email: norm,
            name,
            source,
            job_title,
            department,
            office_location,
            company,
            thread_count,
            sent_count,
            recv_count,
            last_ts: if last_ts_raw > 0 { Some(last_ts_raw) } else { None },
        })
    }

    /// Seed realistic multi-account correspondence for immediate offline evaluation before signing in.
    pub fn seed_demo(&mut self) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        let demo_accounts = [
            ("maya@harborworks.io", "Work"),
            ("maya.chen@fastmail.fm", "Personal"),
            ("mchen@alumni.example.edu", "University"),
            ("hello@kiln.tools", "Side Project"),
            ("maya@bayrunners.org", "Club"),
        ];
        for (email, label) in demo_accounts {
            self.upsert_account(email, Provider::Demo, Some(label))?;
            self.set_sync_state(&email.to_ascii_lowercase(), now - 12, None, None)?;
        }

        let ticket_html = r#"<!doctype html><html><head><style>
          body{margin:0;padding:24px 0;background:#f4f6f9;font-family:sans-serif;color:#141a24}
          .card{width:560px;margin:0 auto;background:#ffffff;border-radius:10px;overflow:hidden;border:1px solid #dde3ec}
          .top{background:#0b234a;color:#fff;padding:18px 24px;display:flex;justify-content:space-between;align-items:center}
          .brand{font-weight:700;letter-spacing:0.16em;font-size:13px}
          .conf{text-align:right;font-size:11px;color:#b8c8e0}
          .conf b{display:block;font-size:16px;color:#fff;letter-spacing:0.06em}
          .body{padding:22px 24px}
          h1{margin:0 0 6px;font-size:21px;color:#0b234a}
          .sub{margin:0 0 18px;font-size:13px;color:#5a6475}
          .leg{border:1px solid #e4e8f0;border-radius:8px;padding:14px 16px;margin-bottom:12px}
          .leg-top{display:flex;justify-content:space-between;font-size:12px;color:#5a6475;margin-bottom:10px}
          .ok{color:#157347;font-weight:600}
          .route{display:flex;justify-content:space-between;align-items:center}
          .apt{font-size:24px;font-weight:700;color:#0b234a}
          .meta{font-size:12px;color:#5a6475;margin-top:2px}
          .btn{display:inline-block;background:#1652d4;color:#fff;text-decoration:none;padding:10px 18px;border-radius:6px;font-size:13px;font-weight:600;margin-top:6px}
        </style></head><body><div class="card">
          <div class="top"><div class="brand">ATLANTIC AIR</div><div class="conf">Confirmation<b>AL84K2</b></div></div>
          <div class="body">
            <h1>You're going to Lisbon.</h1>
            <p class="sub">Maya, your round trip is booked and ticketed. Here is everything in one place.</p>
            <div class="leg"><div class="leg-top"><span><b>Thu 14 Jan</b> · AL 418 · A350-900</span><span class="ok">Confirmed</span></div>
              <div class="route"><div><div class="apt">SFO</div><div class="meta">16:20 · Intl Terminal G</div></div><div class="meta">Nonstop · 10h 55m</div><div style="text-align:right"><div class="apt">LIS</div><div class="meta">11:15 +1 · Terminal 1</div></div></div>
            </div>
            <div class="leg"><div class="leg-top"><span><b>Thu 21 Jan</b> · AL 419 · A350-900</span><span class="ok">Confirmed</span></div>
              <div class="route"><div><div class="apt">LIS</div><div class="meta">13:45 · Terminal 1</div></div><div class="meta">Nonstop · 12h 05m</div><div style="text-align:right"><div class="apt">SFO</div><div class="meta">17:50 · Intl Terminal G</div></div></div>
            </div>
            <a class="btn" href="https://example.org/trip/AL84K2">Manage booking</a>
          </div></div></body></html>"#;

        let msgs = vec![
            RawMessage {
                id: "demo-trail-1".into(), thread_id: "demo-t-trail".into(), account_id: "maya.chen@fastmail.fm".into(),
                rfc_message_id: "<trail-1@patel.example>".into(), in_reply_to: None,
                from_name: "Nora Patel".into(), from_email: "nora@patel.example".into(),
                to_addrs: vec!["maya.chen@fastmail.fm".into()], cc_addrs: vec![],
                subject: "Saturday trail run + coffee after?".into(),
                snippet: "Thinking of running the Dipsea loop out of Mill Valley early Saturday.".into(),
                ts: now - 86400, is_unread: false, is_starred: false, in_inbox: true, is_sent: false,
                body_text: "Thinking of running the Dipsea loop out of Mill Valley early Saturday before the fog burns off. Probably ten miles at an easy conversation pace.".into(),
                body_html: None, list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true, attachments: vec![],
            },
            RawMessage {
                id: "demo-trail-2".into(), thread_id: "demo-t-trail".into(), account_id: "maya.chen@fastmail.fm".into(),
                rfc_message_id: "<trail-2@fastmail.fm>".into(), in_reply_to: Some("<trail-1@patel.example>".into()),
                from_name: "Maya".into(), from_email: "maya.chen@fastmail.fm".into(),
                to_addrs: vec!["nora@patel.example".into()], cc_addrs: vec![],
                subject: "Re: Saturday trail run + coffee after?".into(),
                snippet: "Sounds ideal. What time are you thinking for the trailhead?".into(),
                ts: now - 72000, is_unread: false, is_starred: false, in_inbox: true, is_sent: true,
                body_text: "Sounds ideal. What time are you thinking for the trailhead? I can drive over the bridge if anyone wants a lift.".into(),
                body_html: None, list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true, attachments: vec![],
            },
            RawMessage {
                id: "demo-trail-3".into(), thread_id: "demo-t-trail".into(), account_id: "maya.chen@fastmail.fm".into(),
                rfc_message_id: "<trail-3@patel.example>".into(), in_reply_to: Some("<trail-2@fastmail.fm>".into()),
                from_name: "Nora Patel".into(), from_email: "nora@patel.example".into(),
                to_addrs: vec!["maya.chen@fastmail.fm".into()], cc_addrs: vec!["Sam Rivera <sam@rivera.example>".into()],
                subject: "Re: Saturday trail run + coffee after?".into(),
                snippet: "Let's meet at 7:30 by the depot steps so we catch the ridge before the crowds.".into(),
                ts: now - 1800, is_unread: true, is_starred: false, in_inbox: true, is_sent: false,
                body_text: "Let's meet at 7:30 by the depot steps so we catch the ridge before the crowds. Adding Sam since he's bringing thermoses and pastries from the bakery on Miller.\n\nDoes 7:30 still work for you, or should we push fifteen minutes?\n\nOn Tue, Nov 24, 2026 at 8:11 PM Maya wrote:\n> Sounds ideal. What time are you thinking for the trailhead?".into(),
                body_html: None, list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true, attachments: vec![],
            },
            RawMessage {
                id: "demo-work-1".into(), thread_id: "demo-t-work".into(), account_id: "maya@harborworks.io".into(),
                rfc_message_id: "<work-1@harborworks.io>".into(), in_reply_to: None,
                from_name: "Liam Ortiz".into(), from_email: "liam@harborworks.io".into(),
                to_addrs: vec!["maya@harborworks.io".into()], cc_addrs: vec![],
                subject: "API rate-limit change before Friday's deploy".into(),
                snippet: "We bumped the burst window from 200 to 600 req/min on staging.".into(),
                ts: now - 900, is_unread: true, is_starred: false, in_inbox: true, is_sent: false,
                body_text: "We bumped the burst window from 200 to 600 req/min on staging and the p99 tail stayed flat at 18ms under replay.\n\nCan you sign off on the rollout plan before noon so we can ship it in the Friday train?".into(),
                body_html: None, list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true, attachments: vec![],
            },
            RawMessage {
                id: "demo-flight-1".into(), thread_id: "demo-t-flight".into(), account_id: "maya.chen@fastmail.fm".into(),
                rfc_message_id: "<al-1@atlanticair.example>".into(), in_reply_to: None,
                from_name: "Atlantic Air".into(), from_email: "receipts@atlanticair.example".into(),
                to_addrs: vec!["maya.chen@fastmail.fm".into()], cc_addrs: vec![],
                subject: "Your trip to Lisbon is confirmed".into(),
                snippet: "SFO to LIS, Thursday 14 January, 16:20".into(),
                ts: now - 3600, is_unread: true, is_starred: false, in_inbox: true, is_sent: false,
                body_text: "Confirmation AL84K2. Thu 14 Jan AL 418 SFO 16:20 -> LIS 11:15. Thu 21 Jan AL 419 LIS 13:45 -> SFO 17:50.".into(),
                body_html: Some(ticket_html.into()), list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true,
                attachments: vec![AttachmentMeta { id: "att-1".into(), filename: "eTicket-AL84K2.pdf".into(), mime_type: "application/pdf".into(), size_bytes: 86016 }],
            },
            RawMessage {
                id: "demo-uni-1".into(), thread_id: "demo-t-uni".into(), account_id: "mchen@alumni.example.edu".into(),
                rfc_message_id: "<uni-1@alumni.example.edu>".into(), in_reply_to: None,
                from_name: "Prof. Hannah Cho".into(), from_email: "hcho@example.edu".into(),
                to_addrs: vec!["mchen@alumni.example.edu".into()], cc_addrs: vec![],
                subject: "Spring mentorship pairing — quick preference check".into(),
                snippet: "We have two seniors interested in systems engineering — bandwidth for one?".into(),
                ts: now - 10800, is_unread: true, is_starred: false, in_inbox: true, is_sent: false,
                body_text: "We have two seniors interested in systems engineering and developer tools. Do you have bandwidth for one coffee chat a month this term?".into(),
                body_html: None, list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true, attachments: vec![],
            },
            RawMessage {
                id: "demo-oss-1".into(), thread_id: "demo-t-oss".into(), account_id: "hello@kiln.tools".into(),
                rfc_message_id: "<oss-1@kiln.tools>".into(), in_reply_to: None,
                from_name: "Tomasz Kowalski".into(), from_email: "tomasz@kowalski.example".into(),
                to_addrs: vec!["hello@kiln.tools".into()], cc_addrs: vec![],
                subject: "Re: Linux ARM64 static musl tarball".into(),
                snippet: "Tested your static musl tarball on Fedora 41 ARM64 and it booted cleanly.".into(),
                ts: now - 18000, is_unread: true, is_starred: false, in_inbox: true, is_sent: false,
                body_text: "Tested your static musl tarball on Fedora 41 ARM64 and it booted cleanly in 12ms. Would you like a small PR adding the musl target to the release workflow?".into(),
                body_html: None, list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true, attachments: vec![],
            },
            RawMessage {
                id: "demo-club-1".into(), thread_id: "demo-t-club".into(), account_id: "maya@bayrunners.org".into(),
                rfc_message_id: "<club-1@bayrunners.org>".into(), in_reply_to: None,
                from_name: "Claire Beaumont".into(), from_email: "claire@bayrunners.org".into(),
                to_addrs: vec!["maya@bayrunners.org".into()], cc_addrs: vec![],
                subject: "Half-marathon pacer list for February".into(),
                snippet: "Putting together the 1:35 and 1:40 pace groups — can I pencil you in?".into(),
                ts: now - 54000, is_unread: false, is_starred: false, in_inbox: true, is_sent: false,
                body_text: "Putting together the 1:35 and 1:40 pace groups for the waterfront half. Can I pencil you in for the 1:35 group again?".into(),
                body_html: None, list_unsubscribe: false, list_unsubscribe_header: None, list_unsubscribe_post: false, ics_raw: None, body_hydrated: true, attachments: vec![],
            },
        ];

        for (email, _) in demo_accounts {
            let sub: Vec<RawMessage> = msgs.iter().filter(|m| m.account_id == email).cloned().collect();
            self.upsert_messages(email, &sub)?;
        }
        Ok(())
    }
}

fn recompute_thread(tx: &rusqlite::Transaction<'_>, thread_id: &str, me_lower: &str) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT from_name, from_email, subject, snippet, ts, is_unread, is_starred,
                in_inbox, is_sent, is_html_plate, list_unsubscribe, attachments_json, first_sentence
         FROM messages WHERE thread_id = ?1 ORDER BY ts ASC",
    )?;
    struct MRow {
        from_name: String,
        from_email: String,
        subject: String,
        snippet: String,
        ts: i64,
        is_unread: bool,
        is_starred: bool,
        in_inbox: bool,
        is_sent: bool,
        is_html_plate: bool,
        list_unsubscribe: bool,
        has_att: bool,
        first_sentence: String,
    }
    let rows: Vec<MRow> = stmt
        .query_map(params![thread_id], |r| {
            let att: String = r.get(11)?;
            Ok(MRow {
                from_name: r.get(0)?,
                from_email: r.get(1)?,
                subject: r.get(2)?,
                snippet: r.get(3)?,
                ts: r.get(4)?,
                is_unread: r.get::<_, i64>(5)? != 0,
                is_starred: r.get::<_, i64>(6)? != 0,
                in_inbox: r.get::<_, i64>(7)? != 0,
                is_sent: r.get::<_, i64>(8)? != 0,
                is_html_plate: r.get::<_, i64>(9)? != 0,
                list_unsubscribe: r.get::<_, i64>(10)? != 0,
                has_att: att.len() > 2,
                first_sentence: r.get(12)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);

    let Some(last) = rows.last() else {
        return Ok(());
    };
    let unread = rows.iter().any(|r| r.is_unread);
    let starred = rows.iter().any(|r| r.is_starred);
    let any_inbox = rows.iter().any(|r| r.in_inbox);
    let is_sent_only = rows.iter().all(|r| r.is_sent && !r.in_inbox);
    let has_att = rows.iter().any(|r| r.has_att);
    let has_plate = last.is_html_plate;
    let list_unsub = rows.iter().any(|r| r.list_unsubscribe);
    let last_is_from_me = last.is_sent || last.from_email.to_ascii_lowercase() == me_lower;

    // Pick the most informative display sender (prefer non-self if available)
    let display_row = rows
        .iter()
        .rev()
        .find(|r| !r.is_sent && r.from_email.to_ascii_lowercase() != me_lower)
        .unwrap_or(last);

    let snippet = if !last.first_sentence.is_empty() {
        last.first_sentence.clone()
    } else {
        last.snippet.clone()
    };

    let sender_rule: Option<String> = tx
        .query_row(
            "SELECT action FROM sender_rules WHERE sender_email = ?1",
            params![display_row.from_email.to_ascii_lowercase()],
            |r| r.get(0),
        )
        .optional()?;

    // Where it goes: a thread you moved stays where you put it; a reply of yours is awaiting an
    // answer; a sender you filed goes where you filed them; otherwise the rules decide.
    let moved: Option<String> = tx
        .query_row("SELECT split_override FROM threads WHERE id = ?1", params![thread_id], |r| r.get(0))
        .optional()?
        .flatten();
    let split: &str = match (moved.as_deref(), sender_rule.as_deref()) {
        (Some(m), _) => m,
        (None, _) if last_is_from_me => "waiting",
        (None, Some(r @ ("feeds" | "important" | "receipts"))) => r,
        _ => classify_split(&last.subject, &display_row.from_email, list_unsub, last_is_from_me),
    };
    let archived = if sender_rule.as_deref() == Some("mute") && !last_is_from_me {
        true
    } else {
        !any_inbox
    };
    let effective_unread = if archived { false } else { unread };

    tx.execute(
        "UPDATE threads SET
            subject = ?2,
            sender_name = ?3,
            sender_email = ?4,
            snippet = ?5,
            last_ts = ?6,
            unread = ?7,
            starred = ?8,
            archived = ?9,
            split = ?10,
            message_count = ?11,
            has_attachments = ?12,
            has_html_plate = ?13,
            is_sent_only = ?14
         WHERE id = ?1",
        params![
            thread_id,
            last.subject,
            display_row.from_name,
            display_row.from_email,
            snippet,
            last.ts,
            i64::from(effective_unread),
            i64::from(starred),
            i64::from(archived),
            split,
            rows.len() as i64,
            i64::from(has_att),
            i64::from(has_plate),
            i64::from(is_sent_only),
        ],
    )?;
    Ok(())
}

/// Split a search into its plain words and its filters. A filter is `key:value`; an unknown key
/// is left in the words so that searching for "re: lunch" or a URL still works.
fn parse_search(q: &str) -> (String, Vec<(&'static str, Option<rusqlite::types::Value>)>) {
    let mut words: Vec<&str> = Vec::new();
    let mut filters: Vec<(&'static str, Option<rusqlite::types::Value>)> = Vec::new();
    let day = |v: &str| -> Option<i64> {
        let full = match v.len() {
            4 => format!("{v}-01-01"),
            7 => format!("{v}-01"),
            _ => v.to_string(),
        };
        chrono::NaiveDate::parse_from_str(&full, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .and_then(|dt| dt.and_local_timezone(chrono::Local).single())
            .map(|dt| dt.timestamp())
    };
    for tok in q.split_whitespace() {
        let Some((key, val)) = tok.split_once(':').filter(|(_, v)| !v.is_empty()) else {
            words.push(tok);
            continue;
        };
        let like = || Some(rusqlite::types::Value::from(format!("%{}%", val.to_ascii_lowercase())));
        match key.to_ascii_lowercase().as_str() {
            "from" => filters.push((
                " AND t.id IN (SELECT thread_id FROM messages WHERE lower(from_email) LIKE ? OR lower(from_name) LIKE ?)",
                like(),
            )),
            "to" => filters.push((
                " AND t.id IN (SELECT thread_id FROM messages WHERE lower(to_json) LIKE ? OR lower(cc_json) LIKE ?)",
                like(),
            )),
            "has" if matches!(val, "file" | "files" | "attachment" | "attachments") => {
                filters.push((" AND t.has_attachments = 1", None))
            }
            "is" if val == "unread" => filters.push((" AND t.unread = 1", None)),
            "is" if val == "read" => filters.push((" AND t.unread = 0", None)),
            "is" if val == "starred" => filters.push((" AND t.starred = 1", None)),
            "in" if val == "sent" => {
                filters.push((" AND t.id IN (SELECT DISTINCT thread_id FROM messages WHERE is_sent = 1)", None))
            }
            "in" if val == "inbox" => filters.push((" AND t.archived = 0 AND t.snoozed_until IS NULL", None)),
            "in" if matches!(val, "archive" | "archived") => filters.push((" AND t.archived = 1", None)),
            "before" => match day(val) {
                Some(ts) => filters.push((" AND t.last_ts < ?", Some(ts.into()))),
                None => words.push(tok),
            },
            "after" => match day(val) {
                Some(ts) => filters.push((" AND t.last_ts >= ?", Some(ts.into()))),
                None => words.push(tok),
            },
            _ => words.push(tok),
        }
    }
    (words.join(" "), filters)
}

fn build_fts_query(raw: &str) -> String {
    let terms: Vec<String> = raw
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric() && c != '@' && c != '.'))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"*", t.replace('"', "")))
        .collect();
    if terms.is_empty() {
        "\"\"".to_string()
    } else {
        terms.join(" AND ")
    }
}

fn extract_email(raw: &str) -> String {
    if let (Some(a), Some(b)) = (raw.find('<'), raw.find('>')) {
        if b > a {
            return raw[a + 1..b].trim().to_ascii_lowercase();
        }
    }
    raw.trim().to_ascii_lowercase()
}

fn display_name_of(raw: &str) -> String {
    if let Some(a) = raw.find('<') {
        let name = raw[..a].trim().trim_matches('"');
        if !name.is_empty() {
            return name.to_string();
        }
    }
    extract_email(raw)
}

fn domain_of(email: &str) -> String {
    email.split('@').nth(1).unwrap_or("").to_string()
}

fn index_message_contacts(
    tx: &rusqlite::Transaction<'_>,
    account_id: &str,
    me_lower: &str,
    thread_id: &str,
    from_name: &str,
    from_email_raw: &str,
    to_addrs: &[String],
    cc_addrs: &[String],
    ts: i64,
    is_sent: bool,
) -> Result<()> {
    use crate::contacts::{clean_display_name, is_better_display_name, is_valid_email, parse_address_pair};

    let from_email = from_email_raw.trim().to_ascii_lowercase();
    let is_from_me = is_sent || from_email == me_lower;
    let now = chrono::Utc::now().timestamp();

    let bump = |email: String, cand_name: &str, sent: bool| -> Result<()> {
        if email == me_lower || !is_valid_email(&email) {
            return Ok(());
        }
        tx.execute(
            "INSERT OR IGNORE INTO contact_threads (email, thread_id) VALUES (?1, ?2)",
            params![email, thread_id],
        )?;
        let existing_name: Option<String> = tx
            .query_row(
                "SELECT display_name FROM contacts WHERE account_id = ?1 AND email = ?2",
                params![account_id, email],
                |r| r.get(0),
            )
            .optional()?;
        let clean_nm = clean_display_name(cand_name, &email);
        let final_name = match existing_name.as_deref() {
            Some(cur) if !is_better_display_name(cur, &clean_nm, &email) => cur.to_string(),
            _ => clean_nm,
        };
        let (sc, rc, lst, lrt) = if sent { (1i64, 0i64, ts, 0i64) } else { (0i64, 1i64, 0i64, ts) };
        tx.execute(
            "INSERT INTO contacts (
                account_id, email, display_name, sent_count, recv_count,
                last_sent_ts, last_recv_ts, source, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'mail', ?8)
             ON CONFLICT(account_id, email) DO UPDATE SET
                display_name = excluded.display_name,
                sent_count = contacts.sent_count + excluded.sent_count,
                recv_count = contacts.recv_count + excluded.recv_count,
                last_sent_ts = MAX(contacts.last_sent_ts, excluded.last_sent_ts),
                last_recv_ts = MAX(contacts.last_recv_ts, excluded.last_recv_ts),
                source = CASE WHEN contacts.source IN ('directory', 'both') THEN 'both' ELSE 'mail' END,
                updated_at = excluded.updated_at",
            params![account_id, email, final_name, sc, rc, lst, lrt, now],
        )?;
        sync_contact_fts_row(tx, account_id, &email)?;
        Ok(())
    };

    if is_from_me {
        for raw in to_addrs.iter().chain(cc_addrs.iter()) {
            if let Some((em, nm)) = parse_address_pair(raw) {
                bump(em, &nm, true)?;
            }
        }
    } else {
        if is_valid_email(&from_email) {
            bump(from_email.clone(), from_name, false)?;
        }
        for raw in to_addrs.iter().chain(cc_addrs.iter()) {
            if let Some((em, nm)) = parse_address_pair(raw) {
                if em != from_email {
                    bump(em, &nm, false)?;
                }
            }
        }
    }
    Ok(())
}

fn sync_contact_fts_row(tx: &rusqlite::Transaction<'_>, account_id: &str, email: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM contacts_fts WHERE account_id = ?1 AND email = ?2",
        params![account_id, email],
    )?;
    tx.execute(
        "INSERT INTO contacts_fts (account_id, email, display_name, department, job_title)
         SELECT account_id, email, display_name, COALESCE(department, ''), COALESCE(job_title, '')
         FROM contacts WHERE account_id = ?1 AND email = ?2",
        params![account_id, email],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts5_search_and_snooze_and_undo_send_round_trip() {
        let mut db = MailDb::open_memory().unwrap();
        db.seed_demo().unwrap();

        let all = db.list_threads(None, "inbox", None, None, 50).unwrap();
        assert!(all.len() >= 6);

        let hits = db.list_threads(None, "inbox", None, Some("rollout"), 50).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].account_id, "maya@harborworks.io");

        let detail = db.get_thread("demo-t-trail").unwrap().unwrap();
        assert_eq!(detail.messages.len(), 3);
        assert_eq!(detail.first_unread_idx, Some(2));
        assert_eq!(detail.messages[2].cc_added, vec!["Sam Rivera"]);

        db.snooze_thread("demo-t-work", Some(1000)).unwrap();
        assert!(db.list_threads(None, "inbox", None, None, 50).unwrap().iter().all(|t| t.id != "demo-t-work"));
        assert_eq!(db.resurface_due_snoozes(1001).unwrap(), 1);
        assert!(db.list_threads(None, "inbox", None, None, 50).unwrap().iter().any(|t| t.id == "demo-t-work"));

        let req = SendRequest {
            account_id: "maya.chen@fastmail.fm".into(),
            to: vec!["nora@patel.example".into()],
            cc: vec![],
            bcc: vec![],
            subject: "Re: Saturday trail run".into(),
            body_text: "See you Saturday!".into(),
            body_html: Some("<p>See you <b>Saturday</b>!</p>".into()),
            attachments: vec![],
            reply_to_thread_id: Some("demo-t-trail".into()),
            in_reply_to: None,
            immediate: false,
            send_at: None,
            ics_reply: None,
        };
        db.enqueue_outbox("ob-1", &req, 9999999999).unwrap();
        let restored = db.cancel_outbox("ob-1").unwrap().unwrap();
        assert_eq!(restored.body_text, "See you Saturday!");
        assert!(db.cancel_outbox("ob-1").unwrap().is_none());
    }

    #[test]
    fn contacts_index_sync_backfill_directory_cache_and_profile() {
        let mut db = MailDb::open_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        db.upsert_account("me@campus.example", Provider::M365Graph, Some("Campus")).unwrap();
        db.upsert_account("me@work.example", Provider::Gmail, Some("Work")).unwrap();

        let mk_msg = |id: &str, tid: &str, acct: &str, from_n: &str, from_e: &str, to: Vec<&str>, cc: Vec<&str>, ts: i64, is_sent: bool| RawMessage {
            id: id.into(),
            thread_id: tid.into(),
            account_id: acct.into(),
            rfc_message_id: format!("<{id}@example>"),
            in_reply_to: None,
            from_name: from_n.into(),
            from_email: from_e.into(),
            to_addrs: to.into_iter().map(String::from).collect(),
            cc_addrs: cc.into_iter().map(String::from).collect(),
            subject: "Hello".into(),
            snippet: "Hi".into(),
            ts,
            is_unread: false,
            is_starred: false,
            in_inbox: !is_sent,
            is_sent,
            body_text: "Body".into(),
            body_html: None,
            list_unsubscribe: false,
            list_unsubscribe_header: None,
            list_unsubscribe_post: false,
            ics_raw: None,
            body_hydrated: true,
            attachments: vec![],
        };

        let msgs = vec![
            mk_msg("m1", "t1", "me@campus.example", "Me", "me@campus.example", vec!["Alice Chen <alice@campus.example>"], vec!["Bob Park <bob@campus.example>"], now - 600, true),
            mk_msg("m2", "t1", "me@campus.example", "Alice Chen", "alice@campus.example", vec!["me@campus.example"], vec![], now - 300, false),
            mk_msg("m3", "t2", "me@campus.example", "Alice Chen", "alice@campus.example", vec!["me@campus.example"], vec![], now - 200, false),
            mk_msg("m4", "t3", "me@campus.example", "Alerts Bot", "noreply@alerts.example", vec!["me@campus.example"], vec![], now - 100, false),
        ];
        db.upsert_messages("me@campus.example", &msgs).unwrap();
        // Re-upserting the same messages must NOT double-count sent_count/recv_count
        db.upsert_messages("me@campus.example", &msgs).unwrap();

        let prof = db.get_contact_profile(Some("me@campus.example"), "alice@campus.example").unwrap();
        assert_eq!(prof.name, "Alice Chen");
        assert_eq!(prof.sent_count, 1);
        assert_eq!(prof.recv_count, 2);
        assert_eq!(prof.thread_count, 2);

        // Cache a directory contact for Campus and ensure it's searchable offline and scoped to Campus
        db.upsert_directory_contacts(
            "me@campus.example",
            &[crate::contacts::DirectoryContact {
                email: "dana.prof@campus.example".into(),
                name: "Dana Rivera".into(),
                job_title: Some("Professor".into()),
                department: Some("EECS".into()),
                office_location: Some("32-G400".into()),
                company: None,
                directory_id: Some("dir-1".into()),
            }],
        )
        .unwrap();

        let campus_hits = db.search_contacts(Some("me@campus.example"), "dana", 10).unwrap();
        assert_eq!(campus_hits.len(), 1);
        assert_eq!(campus_hits[0].email, "dana.prof@campus.example");
        assert_eq!(campus_hits[0].source, "directory");
        assert_eq!(campus_hits[0].department.as_deref(), Some("EECS"));

        // Sending from Work should NOT show Campus-only directory results
        let work_hits = db.search_contacts(Some("me@work.example"), "dana", 10).unwrap();
        assert!(work_hits.is_empty());

        // Backfill recomputes mail stats cleanly while preserving directory metadata
        let backfilled = db.backfill_contacts().unwrap();
        assert!(backfilled >= 3);
        let dana_prof = db.get_contact_profile(Some("me@campus.example"), "dana.prof@campus.example").unwrap();
        assert_eq!(dana_prof.office_location.as_deref(), Some("32-G400"));
        assert_eq!(dana_prof.thread_count, 0);
    }
}

#[cfg(test)]
mod search_tests {
    use super::parse_search;

    #[test]
    fn filters_are_taken_out_of_the_words() {
        let (words, filters) = parse_search("lease from:ada has:file before:2026-11 re: lunch");
        assert_eq!(words, "lease re: lunch");
        assert_eq!(filters.len(), 3);
        assert!(filters[0].0.contains("from_email"));
        assert_eq!(filters[1].0, " AND t.has_attachments = 1");
        assert!(filters[2].0.contains("last_ts <"));
        // an unknown key or a bad date stays a word
        let (words, filters) = parse_search("https://example.org before:soon");
        assert_eq!(words, "https://example.org before:soon");
        assert!(filters.is_empty());
    }
}
