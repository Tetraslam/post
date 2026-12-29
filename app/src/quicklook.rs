//! Inline Quick Look lightbox (PDF multi-page, crisp image zoom, selectable text preview,
//! Copy / Save / Open external, attachment switcher) and rich RFC 5545 Calendar Invite card.

use crate::client::{AttachmentInfo, AttachmentMeta, CalendarEvent, Cmd};
use crate::ico;
use crate::plate::open_url_safe;
use crate::state::State;
use crate::theme::{Th, fmt_bytes, hint, icon, keycap, mono, num, sans, serif, serif_i};
use rune::tok::motion;
use rune::{Color, El, FileDialogOptions, Pixels, ScrollPos, ScrollSpec, col, el, row, text};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// One file of the thread: which message it came with, and from whom.
#[derive(Clone)]
pub struct QlItem {
    pub msg_id: String,
    pub att_idx: usize,
    pub meta: AttachmentMeta,
    /// The sender's short name, for the strip of files.
    pub who: String,
}

/// Where the viewer's scroll is: offset, furthest offset, and height of the view.
pub type QlScroll = Rc<Cell<(f32, f32, f32)>>;

pub struct QuickLookState {
    /// Every file in the thread, oldest message first; `[` and `]` walk them.
    pub items: Vec<QlItem>,
    pub cur: usize,
    pub info: Option<AttachmentInfo>,
    pub zoom: f32,
    pub loading: bool,
    pub error: Option<String>,
    /// Rendered pages near where you are reading. Pages far away are let go and fetched again
    /// when you come back, so a long document does not hold hundreds of megabytes.
    pub pages: HashMap<u32, (Pixels, u32, u32)>,
    /// Pages asked for and not let go, shared with the scroll handler that asks for more.
    pub requested: Rc<RefCell<HashSet<u32>>>,
    /// The page in the middle of the view.
    pub page: u32,
    pub scroll: QlScroll,
    pub target_y: f32,
    /// Changes every time a different file is shown; late pages for an old one are dropped.
    pub token: u64,
}

/// Rendering scale asked of the daemon (110 dpi times this).
pub const QL_SCALE: f32 = 1.3;
/// Space between pages, and above the first.
const PAGE_GAP: f32 = 14.0;
const PAGE_TOP: f32 = 18.0;

impl QuickLookState {
    pub fn new(items: Vec<QlItem>, cur: usize, token: u64) -> Self {
        Self {
            items,
            cur,
            info: None,
            zoom: 1.0,
            loading: true,
            error: None,
            pages: HashMap::new(),
            requested: Rc::new(RefCell::new(HashSet::new())),
            page: 1,
            scroll: Rc::new(Cell::new((0.0, 0.0, 0.0))),
            target_y: 0.0,
            token,
        }
    }

    pub fn item(&self) -> Option<&QlItem> {
        self.items.get(self.cur)
    }

    pub fn msg_id(&self) -> &str {
        self.item().map(|i| i.msg_id.as_str()).unwrap_or("")
    }

    pub fn att_idx(&self) -> usize {
        self.item().map(|i| i.att_idx).unwrap_or(0)
    }

    pub fn current_meta(&self) -> Option<&AttachmentMeta> {
        self.item().map(|i| &i.meta)
    }

    pub fn page_count(&self) -> u32 {
        self.info.as_ref().map(|i| i.page_count).unwrap_or(1).max(1)
    }

    /// Width and height one page is drawn at, from the window width and the zoom. Pages not yet
    /// rendered take the shape of one that is (or of a letter page).
    pub fn page_size(&self, win_w: f32) -> (f32, f32) {
        let inner_w = ((win_w - 72.0).clamp(520.0, 1140.0) - 48.0).max(300.0);
        let (pw, ph) = self
            .pages
            .values()
            .next()
            .map(|(_, w, h)| (*w as f32, *h as f32))
            .unwrap_or((850.0, 1100.0));
        // rendered at QL_SCALE × 110 dpi; a point is 1/72 inch
        let natural = pw / (QL_SCALE * 110.0 / 72.0);
        let fit = if self.page_count() > 1 { natural.min(inner_w * 0.92) } else { natural.min(inner_w * 0.94) };
        let w = (fit * self.zoom).clamp(160.0, inner_w * 2.4);
        (w, w * ph / pw.max(1.0))
    }

    /// Scroll offset of the top of page `p` (1-based).
    pub fn page_top(&self, p: u32, win_w: f32) -> f32 {
        let (_, h) = self.page_size(win_w);
        (p.saturating_sub(1)) as f32 * (h + PAGE_GAP)
    }

    /// Let go of pages far from `self.page`.
    pub fn evict_far(&mut self) {
        let cur = self.page as i64;
        let far = |p: &u32| (*p as i64 - cur).abs() > 8;
        if self.pages.keys().any(far) {
            self.pages.retain(|p, _| !far(p));
            self.requested.borrow_mut().retain(|p| !far(p));
        }
    }
}

/// Tactile Calendar Invite card rendered inside both Peek and Reader whenever a message carries a `.ics`.
pub fn view_calendar_card(
    ev: &CalendarEvent,
    msg_id: &str,
    aink: Color,
    th: Th,
    compact: bool,
) -> El {
    let cancelled = ev.status.eq_ignore_ascii_case("CANCELLED");
    let badge_ink = if cancelled {
        crate::theme::hex("#c43d3d")
    } else {
        aink
    };

    let date_badge = col()
        .w(if compact { 46.0 } else { 54.0 })
        .py(6.0)
        .radius(9.0)
        .items_center()
        .justify_center()
        .fill(badge_ink.alpha(if th.dark { 0.20 } else { 0.10 }))
        .border(1.0, badge_ink.alpha(0.32))
        .child(
            text(ev.date_month.clone())
                .font(sans(9.5, 700.0, 11.0))
                .color(badge_ink),
        )
        .child(
            text(ev.date_day.clone())
                .font(num(if compact { 18.0 } else { 21.0 }, 700.0, 23.0))
                .color(th.ink),
        )
        .child(
            text(ev.date_weekday.clone())
                .font(sans(9.5, 500.0, 11.0))
                .color(th.ink3),
        );

    let mut details = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(
            row()
                .gap(7.0)
                .items_center()
                .child(
                    text(ev.summary.clone())
                        .font(serif(if compact { 16.0 } else { 18.0 }, 600.0, 22.0))
                        .color(th.ink)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .wrap(),
                )
                .child(if cancelled {
                    row()
                        .h(18.0)
                        .px(6.0)
                        .radius(5.0)
                        .items_center()
                        .fill(badge_ink.alpha(0.18))
                        .child(text("Cancelled").font(sans(10.5, 600.0, 13.0)).color(badge_ink))
                } else {
                    el()
                }),
        )
        .child(
            row()
                .gap(6.0)
                .items_center()
                .child(icon(ico!("clock"), 12.5, th.ink3))
                .child(
                    text(ev.time_range.clone())
                        .font(sans(12.5, 500.0, 16.0))
                        .color(th.ink2)
                        .wrap(),
                ),
        );

    if let Some(rec) = &ev.recurrence {
        details = details.child(
            text(format!("Repeats: {rec}"))
                .font(sans(11.5, 450.0, 15.0))
                .color(aink),
        );
    }

    if let Some(loc) = &ev.location {
        let short_loc = if loc.chars().count() > 74 {
            format!("{}…", loc.chars().take(73).collect::<String>())
        } else {
            loc.clone()
        };
        details = details.child(
            text(short_loc)
                .font(sans(12.0, 400.0, 16.0))
                .color(th.ink3)
                .wrap(),
        );
    }

    if !ev.organizer_name.is_empty() || !ev.attendees.is_empty() {
        let mut who_line = row().gap(8.0).pt(2.0).items_center().wrap();
        if !ev.organizer_name.is_empty() {
            who_line = who_line.child(
                text(format!("Host: {}", ev.organizer_name))
                    .font(sans(11.5, 500.0, 15.0))
                    .color(th.ink3),
            );
        }
        if !ev.attendees.is_empty() {
            let accepted = ev.attendees.iter().filter(|a| a.status == "accepted").count();
            let total = ev.attendees.len();
            let summary_txt = if total == 1 {
                format!("1 guest ({})", ev.attendees[0].name)
            } else {
                format!("{total} guests · {accepted} yes")
            };
            who_line = who_line.child(
                text(summary_txt)
                    .font(sans(11.5, 400.0, 15.0))
                    .color(th.ink3),
            );
        }
        details = details.child(who_line);
    }

    // RSVP & Join row
    let mut actions = row().gap(6.0).pt(8.0).items_center().wrap();
    if !cancelled {
        let rsvp_btn = |label: &'static str, key: &'static str| {
            let active = ev.my_rsvp.as_deref() == Some(key);
            let mid = msg_id.to_string();
            let mut r = row()
                .h(26.0)
                .px(10.0)
                .gap(5.0)
                .radius(7.0)
                .items_center()
                .motion(motion::SNAPPY)
                .on_press(move |st: &mut State| {
                    st.send_rsvp(&mid, key);
                });
            if active {
                r = r
                    .fill(aink)
                    .child(icon(ico!("check"), 11.5, if th.dark { th.sheet } else { Color::WHITE }))
                    .child(
                        text(label)
                            .font(sans(12.0, 600.0, 15.0))
                            .color(if th.dark { th.sheet } else { Color::WHITE }),
                    );
            } else {
                r = r
                    .fill(th.ink.alpha(if th.dark { 0.07 } else { 0.045 }))
                    .border(1.0, th.edge)
                    .hover_fill(th.wash)
                    .child(text(label).font(sans(12.0, 500.0, 15.0)).color(th.ink2));
            }
            r
        };
        actions = actions
            .child(rsvp_btn("Accept", "accepted"))
            .child(rsvp_btn("Maybe", "tentative"))
            .child(rsvp_btn("Decline", "declined"));
    }

    if let Some(url) = &ev.meeting_url {
        let u = url.clone();
        let label = if u.contains("zoom.us") {
            "Join Zoom"
        } else if u.contains("meet.google.com") {
            "Join Meet"
        } else if u.contains("teams.microsoft") || u.contains("teams.live") {
            "Join Teams"
        } else if u.contains("luma") || u.contains("lu.ma") {
            "Open Luma"
        } else {
            "Open event"
        };
        actions = actions.child(el().grow(1.0)).child(
            row()
                .h(26.0)
                .px(10.0)
                .gap(5.0)
                .radius(7.0)
                .items_center()
                .fill(aink.alpha(0.12))
                .border(1.0, aink.alpha(0.30))
                .hover_fill(aink.alpha(0.18))
                .on_press(move |st: &mut State| {
                    open_url_safe(&u);
                    st.show_toast(format!("Opened {label}"), 1.8);
                })
                .child(icon(ico!("link"), 12.0, aink))
                .child(text(label).font(sans(12.0, 600.0, 15.0)).color(aink)),
        );
    }

    col()
        .w_full()
        .px(14.0)
        .py(12.0)
        .radius(12.0)
        .fill(th.sheet)
        .border(1.0, badge_ink.alpha(0.28))
        .shadow(2.0, 10.0, th.shadow.alpha(if th.dark { 0.35 } else { 0.06 }))
        .child(
            row()
                .gap(13.0)
                .items_start()
                .child(date_badge)
                .child(details),
        )
        .child(actions)
}

/// A quiet button in the viewer's top bar.
fn bar_btn(th: Th) -> El {
    row().h(28.0).px(9.0).gap(5.0).radius(7.0).items_center().hover_fill(th.wash)
}

/// The viewer: one file of the thread at a time. A PDF is every page in one scroll.
pub fn view_quicklook(s: &State, th: Th) -> Option<El> {
    let ql = s.quicklook.as_ref()?;
    let meta = ql.current_meta()?;
    let w = (s.win_w - 72.0).clamp(520.0, 1140.0);
    let h = (s.win_h - 48.0).clamp(420.0, 1400.0);
    let x = ((s.win_w - w) * 0.5).max(16.0);
    let y = ((s.win_h - h) * 0.5).max(16.0);

    let pages = ql.page_count();
    let kind = ql.info.as_ref().map(|i| i.kind.as_str()).unwrap_or("loading");
    let raster = matches!(kind, "pdf" | "image");
    let fname = meta.filename.clone();
    let size_lbl = fmt_bytes(ql.info.as_ref().map(|i| i.size_bytes as i64).unwrap_or(meta.size_bytes));
    let (mid_save, idx_save, fname_save) = (ql.msg_id().to_string(), ql.att_idx(), fname.clone());

    let mut top_right = row().gap(4.0).items_center();
    if kind == "pdf" {
        top_right = top_right
            .child(
                text(format!("page {} of {pages}", ql.page.min(pages)))
                    .font(num(12.0, 500.0, 15.0))
                    .color(th.ink2)
                    .nowrap(),
            )
            .child(el().w(1.0).h(14.0).mx(6.0).fill(th.line));
    }
    if raster {
        let zpct = (ql.zoom * 100.0).round() as u32;
        top_right = top_right
            .child(
                bar_btn(th)
                    .on_press_tx(|st: &mut State, tx| st.quicklook_zoom(-0.2, tx))
                    .child(text("−").font(sans(13.0, 600.0, 15.0)).color(th.ink2)),
            )
            .child(
                bar_btn(th)
                    .px(5.0)
                    .on_press_tx(|st: &mut State, tx| st.quicklook_zoom(0.0, tx))
                    .child(text(format!("{zpct}%")).font(num(11.5, 500.0, 14.0)).color(th.ink2)),
            )
            .child(
                bar_btn(th)
                    .on_press_tx(|st: &mut State, tx| st.quicklook_zoom(0.2, tx))
                    .child(text("+").font(sans(13.0, 600.0, 15.0)).color(th.ink2)),
            )
            .child(el().w(1.0).h(14.0).mx(6.0).fill(th.line));
    }

    if kind == "image" {
        let (mid_c, idx_c, mime_c) = (ql.msg_id().to_string(), ql.att_idx(), meta.mime_type.clone());
        top_right = top_right.child(
            bar_btn(th)
                .on_press(move |st: &mut State| {
                    if let Some(c) = &st.client {
                        c.send(Cmd::CopyAttachmentImage { msg_id: mid_c.clone(), att_idx: idx_c, mime_type: mime_c.clone() });
                    }
                })
                .child(icon(ico!("copy"), 13.0, th.ink2))
                .child(text("Copy").font(sans(12.0, 500.0, 15.0)).color(th.ink2)),
        );
    } else if let Some(txt) = ql.info.as_ref().and_then(|i| i.text_preview.clone()) {
        top_right = top_right.child(
            bar_btn(th)
                .on_press_tx(move |st: &mut State, tx| {
                    tx.copy(txt.clone());
                    st.show_toast("Copied text", 1.6);
                })
                .child(icon(ico!("copy"), 13.0, th.ink2))
                .child(text("Copy").font(sans(12.0, 500.0, 15.0)).color(th.ink2)),
        );
    }

    top_right = top_right.child(
        bar_btn(th)
            .on_press_tx(move |_st: &mut State, tx| {
                let mid = mid_save.clone();
                let opts = FileDialogOptions {
                    title: "Save attachment".into(),
                    file_name: Some(fname_save.clone()),
                    ..Default::default()
                };
                tx.save_file(opts, move |st: &mut State, res, _| {
                    if let Ok(Some(dest)) = res {
                        if let Some(c) = &st.client {
                            c.send(Cmd::SaveAttachment { msg_id: mid.clone(), att_idx: idx_save, dest });
                        }
                    }
                });
            })
            .child(icon(ico!("download"), 13.0, th.ink2))
            .child(text("Save").font(sans(12.0, 500.0, 15.0)).color(th.ink2))
            .child(keycap("S", th)),
    );

    if ql.info.as_ref().is_some_and(|i| !i.local_path.is_empty()) {
        top_right = top_right.child(
            bar_btn(th)
                .on_press(|st: &mut State| st.quicklook_open_external())
                .child(text("Open").font(sans(12.0, 500.0, 15.0)).color(th.ink2))
                .child(keycap("O", th)),
        );
    }

    top_right = top_right.child(
        row()
            .size(28.0, 28.0)
            .radius(7.0)
            .items_center()
            .justify_center()
            .hover_fill(th.wash)
            .on_press(|st: &mut State| st.close_quicklook())
            .child(icon(ico!("x"), 14.0, th.ink2)),
    );

    let top_bar = row()
        .h(48.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], th.line)
        .child(icon(if kind == "image" { ico!("image") } else { ico!("file-text") }, 16.0, th.ink2))
        .child(text(fname).font(sans(13.5, 600.0, 17.0)).color(th.ink).shrink().min_w(0.0).truncate())
        .child(text(size_lbl).font(mono(11.0, 400.0, 14.0)).color(th.ink3).nowrap())
        .child(el().grow(1.0))
        .child(top_right);

    let body = if let Some(err) = &ql.error {
        col()
            .w_full()
            .grow(1.0)
            .items_center()
            .justify_center()
            .gap(8.0)
            .child(text(err.clone()).font(sans(13.5, 500.0, 18.0)).color(th.ink2))
    } else if raster {
        // Every page in one column. A page that has not arrived yet holds its place, so the
        // scroll bar is honest from the start and nothing jumps when it does arrive.
        let (pw, ph) = ql.page_size(s.win_w);
        let pitch = ph + PAGE_GAP;
        let mut sheet = col().w_full().items_center().pt(PAGE_TOP).pb(24.0).px(16.0).gap(PAGE_GAP);
        for p in 1..=pages {
            let mut page = el()
                .size(pw, ph)
                .radius(3.0)
                .fill(if kind == "pdf" { Color::WHITE } else { th.ink.alpha(0.04) })
                .shadow(3.0, 14.0, th.shadow.alpha(if th.dark { 0.5 } else { 0.14 }));
            if let Some((px, _, _)) = ql.pages.get(&p) {
                page = page.pixels(px);
            }
            sheet = sheet.child(page);
        }
        let (cell, requested) = (ql.scroll.clone(), ql.requested.clone());
        let last_page = Rc::new(Cell::new(ql.page));
        let handle = s.client.as_ref().map(|c| c.ql_handle());
        let (mid, idx, token) = (ql.msg_id().to_string(), ql.att_idx(), ql.token);
        sheet
            .key(format!("ql-scroll-{}", ql.token))
            .scroll(ScrollSpec::default())
            .on_scroll_offset(move |pos: ScrollPos| {
                cell.set((pos.offset[1], pos.max[1], pos.viewport[1]));
                let mid_y = pos.offset[1] + pos.viewport[1] * 0.5 - PAGE_TOP;
                let cur = ((mid_y / pitch).floor().max(0.0) as u32 + 1).min(pages);
                let Some(h) = &handle else { return };
                // The page you are on, the one before it, and the next few.
                for p in cur.saturating_sub(1).max(1)..=(cur + 3).min(pages) {
                    if requested.borrow_mut().insert(p) {
                        h.fetch(&mid, idx, p, token);
                    }
                }
                if last_page.replace(cur) != cur {
                    h.scrolled(token, cur);
                }
            })
            .grow(1.0)
            .min_h(0.0)
    } else if ql.loading {
        col()
            .w_full()
            .grow(1.0)
            .items_center()
            .justify_center()
            .child(text("fetching the file…").font(serif_i(16.0, 400.0, 22.0)).color(th.ink3))
    } else if let Some(txt) = ql.info.as_ref().and_then(|i| i.text_preview.as_ref()) {
        col()
            .key(format!("ql-scroll-{}", ql.token))
            .w_full()
            .padding(22.0)
            .child(text(txt.clone()).font(mono(12.5, 400.0, 19.0)).color(th.ink).wrap().selectable(true))
            .scroll(ScrollSpec::default())
            .grow(1.0)
            .min_h(0.0)
    } else {
        col()
            .w_full()
            .grow(1.0)
            .items_center()
            .justify_center()
            .gap(8.0)
            .child(text(meta.filename.clone()).font(serif(20.0, 500.0, 26.0)).color(th.ink))
            .child(
                text(format!("{} cannot be shown here. S saves it, O opens it in its own app.", meta.mime_type))
                    .font(sans(13.0, 400.0, 18.0))
                    .color(th.ink3),
            )
    };

    let mut card = col()
        .absolute(x, y)
        .size(w, h)
        .radius(14.0)
        .fill(th.sheet)
        .border(1.0, th.edge)
        .shadow(14.0, 44.0, th.shadow.alpha(if th.dark { 0.72 } else { 0.25 }))
        .on_press(|_: &mut State| {}) // absorb click so backdrop doesn't dismiss
        .child(top_bar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(th.ink.alpha(if th.dark { 0.04 } else { 0.03 }))
                .child(body),
        );

    // Every file in the thread, in order, with who sent it. [ and ] walk them.
    let mut foot = row().h(40.0).px(12.0).gap(4.0).items_center().border_sides([1.0, 0.0, 0.0, 0.0], th.line);
    if ql.items.len() > 1 {
        foot = foot.child(
            text(format!("{} of {}", ql.cur + 1, ql.items.len()))
                .font(num(12.0, 500.0, 15.0))
                .color(th.ink2)
                .pr(6.0)
                .nowrap(),
        );
        let mut strip = row().gap(4.0).items_center().grow(1.0).shrink().min_w(0.0);
        // Show the files around the current one; a thread can have dozens.
        let from = ql.cur.saturating_sub(2).min(ql.items.len().saturating_sub(5));
        for (i, it) in ql.items.iter().enumerate().skip(from).take(5) {
            let on = i == ql.cur;
            strip = strip.child(
                row()
                    .h(26.0)
                    .px(9.0)
                    .gap(6.0)
                    .radius(7.0)
                    .items_center()
                    .shrink()
                    .min_w(0.0)
                    .fill(if on { th.ink.alpha(if th.dark { 0.14 } else { 0.09 }) } else { Color::TRANSPARENT })
                    .hover_fill(th.wash)
                    .on_press_tx(move |st: &mut State, tx| st.quicklook_select(i, tx))
                    .child(
                        text(it.meta.filename.clone())
                            .font(sans(12.0, if on { 600.0 } else { 450.0 }, 15.0))
                            .color(if on { th.ink } else { th.ink2 })
                            .max_w(180.0)
                            .truncate_middle(),
                    )
                    .child(text(it.who.clone()).font(serif_i(12.0, 400.0, 15.0)).color(th.ink3).nowrap()),
            );
        }
        foot = foot.child(strip).child(hint("[ ]", "other files", th)).child(row().pl(10.0).child(hint("Shift S", "save all", th)));
    } else {
        foot = foot.child(el().grow(1.0));
    }
    if raster {
        foot = foot.child(row().pl(10.0).child(hint("↑↓", "scroll", th)));
        if kind == "pdf" && pages > 1 {
            foot = foot.child(row().pl(10.0).child(hint("←→", "page", th)));
        }
    }
    foot = foot.child(row().pl(10.0).child(hint("Esc", "close", th)));
    card = card.child(foot);

    Some(
        el().absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if th.dark { 0.58 } else { 0.34 }))
            .on_press(|st: &mut State| st.close_quicklook())
            .child(card),
    )
}
