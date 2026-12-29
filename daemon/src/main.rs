mod api;
mod attachments;
mod auth;
mod backfill;
mod cli;
mod contacts;
mod prose;
mod source;
mod triage;
mod db;
mod decider;
mod ics;
mod mime_build;
mod folders;
mod model;
mod notify;
mod nsfw;
mod otp;
mod push;
mod render;
mod sync_gmail;
mod sync_graph;
mod sync_imap;

use anyhow::Result;
use clap::{Parser, Subcommand};
use db::MailDb;
use model::Provider;
use render::HtmlRenderer;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

#[derive(Parser)]
#[command(name = "postd", about = "Local multi-account mail daemon + Blitz HTML renderer for post")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the background HTTP sync & render daemon on 127.0.0.1:4729
    Serve {
        #[arg(long, default_value = "127.0.0.1:4729")]
        bind: String,
        /// Seed realistic demo mail if no accounts are configured yet
        #[arg(long)]
        demo: bool,
    },
    /// Authenticate a Gmail / Google Workspace SSO account via loopback OAuth2
    AuthGmail {
        #[arg(long)]
        label: Option<String>,
    },
    /// Authenticate a Microsoft 365 account via Microsoft Graph (e.g. MIT)
    AuthM365Graph {
        #[arg(long)]
        label: Option<String>,
    },
    /// Authenticate a Microsoft 365 account via IMAP + SMTP XOAUTH2 (e.g. Northeastern)
    AuthM365Imap {
        #[arg(long)]
        label: Option<String>,
    },
    /// List configured accounts and message counts
    Accounts,
    /// Run a one-shot sync across all authenticated accounts
    Sync,
    /// Backfill deeper message history across Inbox, Sent, and Archive for all accounts
    Backfill {
        #[arg(long, default_value_t = 250)]
        limit: usize,
    },
    /// Seed demo messages into the local DB for trying the UI offline
    SeedDemo,
    /// List or search threads in the local store. Read-only, never touches a mail server.
    ///
    /// Words search all mail, with the same operators as `/` in post:
    /// from: to: has:file is:unread is:starred in:sent before: after:
    Query {
        /// Search words and operators; leave out to list a mailbox
        words: Vec<String>,
        /// Mailbox to list when not searching: inbox, needs, waiting, snoozed, starred, sent, done, all, spam, trash
        #[arg(long = "in", default_value = "inbox")]
        mailbox: String,
        /// Only this account, by label, address or id
        #[arg(long)]
        account: Option<String>,
        /// Only this inbox tab (e.g. important, receipts, news)
        #[arg(long)]
        split: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: i64,
        /// Print JSON (the same thread shape as GET /api/threads)
        #[arg(long)]
        json: bool,
    },
    /// Print one thread from the local store, oldest message first. Read-only.
    Show {
        /// Thread id, as printed by `postd query`
        id: String,
        /// Print JSON (the same shape as GET /api/threads/{id})
        #[arg(long)]
        json: bool,
        /// Include each message's quoted history
        #[arg(long)]
        quoted: bool,
    },
}

/// The store for `query` and `show`, which must not create an empty one by looking.
fn open_existing(db_path: &std::path::Path) -> Result<MailDb> {
    if !db_path.exists() {
        anyhow::bail!(
            "no mail store at {} yet; run `postd serve` (or `postd seed-demo`) first",
            db_path.display()
        );
    }
    MailDb::open(db_path)
}

/// Signing in from a terminal: say what to open, and open it.
fn print_signin(p: auth::SigninProgress) {
    match (p.stage.as_str(), p.url) {
        ("browser", Some(url)) => {
            println!("\nOpen this page to sign in:\n\n  {url}\n");
            let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
        }
        ("code", _) => println!("\n{}\n", p.detail),
        _ => {}
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "postd=info".into()))
        .init();

    let cli = Cli::parse();
    let db_path = auth::data_dir().join("mail.db");
    let http = reqwest::Client::builder()
        .user_agent("postd/0.1")
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    match cli.cmd {
        Cmd::AuthGmail { label } => {
            let tok = auth::auth_gmail(&http, &print_signin).await?;
            let db = MailDb::open(&db_path)?;
            let acct = db.upsert_account(&tok.email, Provider::Gmail, label.as_deref())?;
            println!("connected {} ({}) via Gmail REST API", acct.email, acct.label);
        }
        Cmd::AuthM365Graph { label } => {
            let tok = auth::auth_m365(&http, Provider::M365Graph, &print_signin).await?;
            let db = MailDb::open(&db_path)?;
            let acct = db.upsert_account(&tok.email, Provider::M365Graph, label.as_deref())?;
            println!("connected {} ({}) via Microsoft Graph", acct.email, acct.label);
        }
        Cmd::AuthM365Imap { label } => {
            let tok = auth::auth_m365(&http, Provider::M365Imap, &print_signin).await?;
            let db = MailDb::open(&db_path)?;
            let acct = db.upsert_account(&tok.email, Provider::M365Imap, label.as_deref())?;
            println!("connected {} ({}) via Microsoft 365 IMAP+SMTP XOAUTH2", acct.email, acct.label);
        }
        Cmd::Accounts => {
            let db = MailDb::open(&db_path)?;
            let accts = db.list_accounts()?;
            if accts.is_empty() {
                println!("no accounts configured yet. run `postd auth-gmail`, `postd auth-m365-graph`, or `postd auth-m365-imap`.");
            } else {
                for a in accts {
                    println!(
                        "{:<14} {:<32} {:<11} unread={:<4} pattern={} err={}",
                        a.label,
                        a.email,
                        a.provider.as_str(),
                        a.unread_count,
                        a.pattern,
                        a.sync_error.as_deref().unwrap_or("-")
                    );
                }
            }
        }
        Cmd::Sync => {
            let db = MailDb::open(&db_path)?;
            let (events_tx, _) = tokio::sync::broadcast::channel(64);
            let state = Arc::new(api::AppState {
                db: Mutex::new(db),
                http,
                renderer: HtmlRenderer::new(),
                events_tx,
                ews_tokens: Mutex::new(std::collections::HashMap::new()),
                signin: Mutex::new(Default::default()),
            });
            let n = api::sync_all_accounts(state).await;
            println!("synced {n} accounts");
        }
        Cmd::Backfill { limit } => {
            let db = MailDb::open(&db_path)?;
            let (events_tx, _) = tokio::sync::broadcast::channel(64);
            let state = Arc::new(api::AppState {
                db: Mutex::new(db),
                http,
                renderer: HtmlRenderer::new(),
                events_tx,
                ews_tokens: Mutex::new(std::collections::HashMap::new()),
                signin: Mutex::new(Default::default()),
            });
            let n = api::backfill_all_accounts(state, limit).await;
            println!("backfilled {n} messages across all accounts (limit={limit}/folder)");
        }
        Cmd::Query { words, mailbox, account, split, limit, json } => {
            let db = open_existing(&db_path)?;
            let q = words.join(" ");
            let out = cli::query(
                &db,
                &cli::QueryArgs {
                    query: Some(q.as_str()),
                    mailbox: &mailbox,
                    account: account.as_deref(),
                    split: split.as_deref(),
                    limit,
                    json,
                },
            )?;
            if out.is_empty() {
                // Said on stderr so a script reading stdout still gets nothing.
                eprintln!("no threads");
            }
            print!("{out}");
        }
        Cmd::Show { id, json, quoted } => {
            let db = open_existing(&db_path)?;
            print!("{}", cli::show(&db, &id, json, quoted)?);
        }
        Cmd::SeedDemo => {
            let mut db = MailDb::open(&db_path)?;
            db.seed_demo()?;
            println!("seeded demo accounts & threads into {}", db_path.display());
        }
        Cmd::Serve { bind, demo } => {
            let mut db = MailDb::open(&db_path)?;
            if demo && db.list_accounts()?.is_empty() {
                db.seed_demo()?;
                tracing::info!("seeded demo accounts into {}", db_path.display());
            }
            let (events_tx, _) = tokio::sync::broadcast::channel(64);
            let state = Arc::new(api::AppState {
                db: Mutex::new(db),
                http,
                renderer: HtmlRenderer::new(),
                events_tx,
                ews_tokens: Mutex::new(std::collections::HashMap::new()),
                signin: Mutex::new(Default::default()),
            });

            // One-time contacts index backfill from existing mail history (non-blocking)
            {
                let st_c = Arc::clone(&state);
                tokio::task::spawn_blocking(move || {
                    let needs = st_c
                        .db
                        .lock()
                        .ok()
                        .and_then(|db| db.needs_contacts_backfill().ok())
                        .unwrap_or(false);
                    if needs {
                        let t0 = std::time::Instant::now();
                        if let Ok(mut db) = st_c.db.lock() {
                            match db.backfill_contacts() {
                                Ok(n) => tracing::info!(
                                    "indexed {n} contacts from mail history in {}ms",
                                    t0.elapsed().as_millis()
                                ),
                                Err(e) => tracing::warn!("contacts backfill failed: {e}"),
                            }
                        }
                    }
                });
            }

            // Remake every stored message's readable text when the cleaner has changed. Small batches,
            // so the lock is never held long enough for the app to notice.
            {
                let st_c = Arc::clone(&state);
                tokio::task::spawn_blocking(move || {
                    let t0 = std::time::Instant::now();
                    let mut total = 0usize;
                    loop {
                        let ids = st_c
                            .db
                            .lock()
                            .ok()
                            .and_then(|db| db.messages_needing_reclean(prose::VERSION, 200).ok())
                            .unwrap_or_default();
                        if ids.is_empty() {
                            break;
                        }
                        match st_c.db.lock().map(|mut db| db.reclean_messages(&ids, prose::VERSION)) {
                            Ok(Ok(n)) => total += n,
                            _ => break,
                        }
                        std::thread::sleep(std::time::Duration::from_millis(15));
                    }
                    if total > 0 {
                        tracing::info!("remade the readable text of {total} messages in {}ms", t0.elapsed().as_millis());
                    }
                });
            }

            // Real-time zero-polling push via IMAP IDLE (Gmail, MIT, Northeastern)
            push::spawn_idle_watchers(Arc::clone(&state));
            // Pre-render the newest 24 inbox HTML emails in background so browsing is 0ms instant
            api::spawn_prewarm_plates(Arc::clone(&state), 24);
            // Resumable full-history backfill across all accounts (100% of all ~61k messages!)
            backfill::spawn_background_backfill(Arc::clone(&state));

            // Background loop: flush undo-send outbox every 1s + resurface snoozes + gentle 5-min safety reconcile
            let bg = Arc::clone(&state);
            tokio::spawn(async move {
                let mut tick: u64 = 0;
                let syncing = Arc::new(std::sync::atomic::AtomicBool::new(false));
                loop {
                    api::dispatch_due_outbox(Arc::clone(&bg)).await;
                    if tick % 10 == 0 {
                        if let Ok(db) = bg.db.lock() {
                            if db.resurface_due_snoozes(chrono::Utc::now().timestamp()).unwrap_or(0) > 0 {
                                let _ = bg.events_tx.send("snooze".into());
                            }
                        }
                    }
                    // Syncing runs beside this loop, never inside it: the loop also sends the
                    // outbox and wakes snoozed threads, and must not wait on a slow mail server.
                    if (tick == 0 || tick % 300 == 0) && !syncing.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        let (st, flag) = (Arc::clone(&bg), Arc::clone(&syncing));
                        tokio::spawn(async move {
                            api::sync_all_accounts(Arc::clone(&st)).await;
                            flag.store(false, std::sync::atomic::Ordering::SeqCst);
                            // after the mail is in: ask which of it needs you (off without a key)
                            decider::score_pending(Arc::clone(&st)).await;
                            // and which of it to keep out of sight (off unless asked for)
                            nsfw::score_pending(st).await;
                        });
                    }
                    tick = tick.wrapping_add(1);
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            });

            let app = api::router(state);
            let addr: SocketAddr = bind.parse()?;
            tracing::info!("postd listening on http://{addr}");
            let listener = tokio::net::TcpListener::bind(addr).await?;
            axum::serve(listener, app).await?;
        }
    }
    Ok(())
}
