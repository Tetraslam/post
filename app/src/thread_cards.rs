//! The thread, set as one letter on one sheet.
//!
//! No cards. Open messages are sections of the same page, with the sender's name hanging in the
//! left margin (and sticking there while a long message scrolls). Folded messages are index
//! lines: name, first sentence, date. A long middle run folds to one italic aside ("60 earlier").
//! The spine on the right edge is a ruler with one tick per message: account ink is you, grey is
//! everyone else, long ticks are open, a dot is unread. Files stay behind one quiet toggle in the
//! heading. Colour only ever means the account.

use crate::audience::{Audience, Person};
use crate::client::{AttachmentMeta, MessageView, ThreadDetail};
use crate::ico;
use crate::plate::plate_surface;
use crate::quicklook::view_calendar_card;
use crate::state::{PLATE_W, State};
use crate::theme::{
    Th, fmt_bytes, fmt_time_short, hint, icon, keycap, mono, needs_year, num, sans, serif, serif_i,
    theme, tile,
};
use rune::tok::motion;
use rune::{Color, El, Span, col, el, rich, row, text};

/// Inner pad of every line in the column, so a row's hover highlight can run 8pt past the text.
pub const PAD: f32 = 8.0;
/// Width of the spine on the sheet's right edge.
pub const SPINE_W: f32 = 64.0;
/// Width of the date slot at the right end of an index line.
const WHEN_W: f32 = 58.0;

/// The page geometry: a prose measure, and (when there is room) a margin for names to hang in.
#[derive(Clone, Copy)]
pub struct Measure {
    pub hang: bool,
    pub margin: f32,
    pub gap: f32,
    pub prose: f32,
}

impl Measure {
    /// `avail` is the width left for the column; a single letter never hangs a name.
    pub fn fit(avail: f32, single: bool) -> Self {
        let (margin, gap) = (124.0, 24.0);
        let inner = avail - PAD * 2.0;
        if !single && inner >= margin + gap + 430.0 {
            Measure { hang: true, margin, gap, prose: (inner - margin - gap).min(620.0) }
        } else {
            Measure { hang: false, margin: 0.0, gap: 0.0, prose: inner.clamp(300.0, 620.0) }
        }
    }

    /// Left edge of the prose inside a line (after its pad).
    pub fn indent(&self) -> f32 {
        self.margin + self.gap
    }

    pub fn width(&self) -> f32 {
        self.indent() + self.prose + PAD * 2.0
    }
}

/// "You", a first name-ish label for a bare address, or the name without a repeated parenthetical.
pub fn short_name(name: &str, is_me: bool) -> String {
    if is_me {
        return "You".into();
    }
    let n = name.trim().trim_matches('"');
    let n = n.split(" (").next().unwrap_or(n).trim();
    if n.contains('@') && !n.contains(' ') {
        let local = n.split('@').next().unwrap_or(n);
        let mut c = local.chars();
        return match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => n.to_string(),
        };
    }
    n.to_string()
}

fn local_dt(ts: i64) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::from_timestamp(ts, 0).map(|u| u.with_timezone(&chrono::Local))
}

/// `Sep 25, 18:03`: the exact time under a hanging name.
fn fmt_when(ts: i64) -> String {
    let f = if needs_year(ts) { "%b %-d %Y, %H:%M" } else { "%b %-d, %H:%M" };
    local_dt(ts).map(|d| d.format(f).to_string()).unwrap_or_else(|| fmt_time_short(ts))
}

/// `Thursday, September 25 at 18:03`: the dateline of a single letter.
fn fmt_dateline(ts: i64) -> String {
    let f = if needs_year(ts) { "%A, %B %-d %Y at %H:%M" } else { "%A, %B %-d at %H:%M" };
    local_dt(ts).map(|d| d.format(f).to_string()).unwrap_or_default()
}

/// "new since tuesday": dated from the last message that had been read.
fn since_label(prev_ts: i64) -> String {
    let Some(d) = local_dt(prev_ts) else { return "new".into() };
    let days = (chrono::Local::now().date_naive() - d.date_naive()).num_days();
    match days {
        i64::MIN..=0 => format!("new since {}", d.format("%H:%M")),
        1 => "new since yesterday".into(),
        2..=6 => format!("new since {}", d.format("%A")).to_lowercase(),
        _ if needs_year(prev_ts) => format!("new since {}", d.format("%b %-d %Y")).to_lowercase(),
        _ => format!("new since {}", d.format("%b %-d")).to_lowercase(),
    }
}

/// The sender as set in the margin or on an index line. You are the account, so you take its ink
/// and the app's own italic; everyone else is plain sans.
fn name_el(m: &MessageView, open: bool, aink: Color, th: Th) -> El {
    let who = short_name(&m.from_name, m.is_from_me);
    match (m.is_from_me, open) {
        (true, true) => text(who).font(serif_i(15.5, 500.0, 20.0)).color(aink),
        (true, false) => text(who).font(serif_i(14.0, 400.0, 18.0)).color(aink.alpha(0.85)),
        (false, true) => text(who).font(sans(13.0, 600.0, 20.0)).color(th.ink),
        (false, false) => text(who)
            .font(sans(12.5, if m.is_unread { 600.0 } else { 450.0 }, 18.0))
            .color(if m.is_unread { th.ink } else { th.ink3 }),
    }
}

fn unread_dot(aink: Color) -> El {
    el().size(6.0, 6.0).radius(3.0).fill(aink)
}

/// A hairline under the prose column only; names in the margin stay free of it.
pub fn prose_rule(mz: &Measure, c: Color) -> El {
    row()
        .w_full()
        .px(PAD)
        .child(el().w(mz.indent()))
        .child(el().grow(1.0).h(1.0).fill(c))
}

/// One of the app's own quiet asides that can be pressed ("as sent", "fold"). It sits at the
/// faintest ink and comes up when the pointer is anywhere on its message.
pub(crate) fn aside_link(label: &'static str, th: Th) -> El {
    row()
        .h(20.0)
        .px(5.0)
        .radius(5.0)
        .items_center()
        .hover_fill(th.wash)
        .child(text(label).font(serif_i(12.5, 400.0, 16.0)).color(th.ink4).group_color(th.ink2))
}

/// Names for one address list: the first `keep`, then "and N more". A list one over is shown
/// whole, so "and 1 more" never appears, and you are never the one cut. `hi` colours the names,
/// `you` colours you.
fn push_people(
    out: &mut String,
    spans: &mut Vec<Span>,
    people: &[Person],
    keep: usize,
    lower: bool,
    hi: Option<Color>,
    you: Option<Color>,
) {
    let cut = people.len() > keep + 1;
    let mut shown: Vec<&Person> = people.iter().take(if cut { keep } else { people.len() }).collect();
    if cut && !shown.iter().any(|p| p.is_me) {
        if let Some(me) = people.iter().find(|p| p.is_me) {
            shown[keep - 1] = me;
        }
    }
    for (i, p) in shown.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let a = out.len();
        if p.is_me {
            out.push_str("you");
        } else if lower {
            out.push_str(&p.label.to_lowercase());
        } else {
            out.push_str(&p.label);
        }
        if let Some(c) = if p.is_me { you.or(hi) } else { hi } {
            spans.push(Span::new(a, out.len()).color(c));
        }
    }
    if cut {
        out.push_str(&format!(" and {} more", people.len() - keep));
    }
}

/// "to A, B · cc C": the envelope's address, one quiet line. You are in the account's ink, so
/// it shows at a glance whether a message was to you, copied to you, or neither.
fn addr_line(au: &Audience, size: f32, aink: Color, th: Th) -> El {
    let (mut s, mut spans) = (String::new(), Vec::new());
    if au.to.is_empty() && au.cc.is_empty() {
        s.push_str("to undisclosed recipients");
    }
    if !au.to.is_empty() {
        s.push_str("to ");
        push_people(&mut s, &mut spans, &au.to, 3, false, None, Some(aink));
    }
    if !au.cc.is_empty() {
        if !s.is_empty() {
            s.push_str(" · ");
        }
        s.push_str("cc ");
        push_people(&mut s, &mut spans, &au.cc, 3, false, None, Some(aink));
    }
    rich(s, spans).font(sans(size, 400.0, 20.0)).color(th.ink3).truncate().shrink().min_w(0.0)
}

/// "left out ada · added grace": who this message stopped or started reaching, against the
/// message before it. A drop is set one ink darker; that is all the emphasis it gets.
fn change_line(au: &Audience, th: Th) -> Option<El> {
    if au.added.is_empty() && au.dropped.is_empty() {
        return None;
    }
    let (mut s, mut spans) = (String::new(), Vec::new());
    if !au.dropped.is_empty() {
        s.push_str("left out ");
        push_people(&mut s, &mut spans, &au.dropped, 3, true, Some(th.ink), None);
    }
    if !au.added.is_empty() {
        if !s.is_empty() {
            s.push_str(" · ");
        }
        s.push_str("added ");
        push_people(&mut s, &mut spans, &au.added, 3, true, None, None);
    }
    let base = if au.dropped.is_empty() { th.ink3 } else { th.ink2 };
    Some(rich(s, spans).font(serif_i(13.5, 400.0, 18.0)).color(base).truncate().shrink().min_w(0.0))
}

/// One address list in full: "to", then every name with its address, wrapping.
fn full_role(role: &'static str, people: &[Person], sel_c: Color, aink: Color, th: Th) -> El {
    let (mut s, mut spans) = (String::new(), Vec::new());
    for (i, p) in people.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        // A label made from the address says nothing the address doesn't.
        let local = p.email.split('@').next().unwrap_or("");
        if p.is_me || !(p.label.eq_ignore_ascii_case(local) || p.label.eq_ignore_ascii_case(&p.email)) {
            let a = s.len();
            s.push_str(if p.is_me { "you" } else { p.label.as_str() });
            spans.push(Span::new(a, s.len()).color(if p.is_me { aink } else { th.ink2 }));
            // A name and its address wrap together.
            s.push('\u{00A0}');
        }
        s.push_str(&p.email);
    }
    row()
        .w_full()
        .items_start()
        .child(text(role).font(sans(12.5, 400.0, 20.0)).color(th.ink3).w(36.0))
        .child(
            rich(s, spans)
                .font(sans(12.5, 400.0, 20.0))
                .color(th.ink3)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .selectable(true)
                .selection_color(sel_c),
        )
}

/// The address and what changed, at the head of a message. In the reader it can be pressed (or
/// `I`) to write every address out; the peek pane passes `None` and stays one line.
fn envelope(open: Option<bool>, m: &MessageView, au: &Audience, size: f32, top: f32, pb: f32, aink: Color, th: Th) -> El {
    let sel_c = aink.alpha(if th.dark { 0.34 } else { 0.22 });
    let mid = m.id.clone();
    let mut env = col().w_full().pt(top).pb(pb);
    if open == Some(true) {
        let from = Person {
            label: short_name(&m.from_name, false),
            email: m.from_email.to_ascii_lowercase(),
            is_me: m.is_from_me,
        };
        env = env.child(full_role("from", std::slice::from_ref(&from), sel_c, aink, th));
        if au.to.is_empty() && au.cc.is_empty() {
            env = env.child(addr_line(au, size, aink, th));
        }
        if !au.to.is_empty() {
            env = env.child(full_role("to", &au.to, sel_c, aink, th));
        }
        if !au.cc.is_empty() {
            env = env.child(full_role("cc", &au.cc, sel_c, aink, th));
        }
        let idx_src = mid.clone();
        env = env.child(
            row()
                .ml(-5.0)
                .items_center()
                .child(aside_link("less", th).on_press(move |st: &mut State| {
                    st.recipients_open.remove(&mid);
                }))
                .child(text("·").font(serif_i(12.5, 400.0, 16.0)).color(th.ink4))
                .child(aside_link("source", th).on_press_tx(move |st: &mut State, tx| {
                    if let Some(i) = st.active_thread.as_ref().and_then(|t| t.messages.iter().position(|m| m.id == idx_src)) {
                        st.focused_msg_idx = Some(i);
                        crate::menu::run(st, crate::menu::Act::Source, tx);
                    }
                })),
        );
    } else {
        let mut line = row()
            .h(20.0)
            .mx(-5.0)
            .px(5.0)
            .radius(5.0)
            .items_center()
            .min_w(0.0)
            .shrink()
            .child(addr_line(au, size, aink, th));
        if open.is_some() {
            line = line.hover_fill(th.wash).on_press(move |st: &mut State| {
                st.recipients_open.insert(mid.clone());
            });
        }
        env = env.child(row().w_full().child(line));
    }
    if let Some(c) = change_line(au, th) {
        env = env.child(c.pt(2.0));
    }
    env
}

/// Names for the reply bar: the first `keep`, then "and N more".
fn bar_names(people: &[Person], keep: usize) -> String {
    let cut = people.len() > keep + 1;
    let mut s = people
        .iter()
        .take(if cut { keep } else { people.len() })
        .map(|p| if p.is_me { "yourself".to_string() } else { p.label.clone() })
        .collect::<Vec<_>>()
        .join(", ");
    if cut {
        s.push_str(&format!(" and {} more", people.len() - keep));
    }
    s
}

/// What the right end of the closed reply bar says.
pub enum BarTail {
    /// The account the reply goes from.
    As(String),
    /// Answering message `.0 + 1` of `.1`, not the latest.
    Answering(usize, usize),
    None,
}

/// The closed reply bar: who R writes to, who A copies as well, and the account it goes from.
/// Each part is pressable and does what its key does. With a saved draft it offers that instead.
pub fn reply_bar(to: &[Person], all_cc: &[Person], draft: Option<(&str, i64)>, tail: BarTail, aink: Color, th: Th) -> El {
    let seg = || row().h(26.0).px(6.0).gap(7.0).radius(6.0).items_center().hover_fill(th.wash);
    let label = |t: String| text(t).font(sans(13.0, 400.0, 16.0)).color(th.ink3);
    let lead = if draft.is_some() { "Continue draft to " } else { "Reply to " };
    let line = format!("{lead}{}", bar_names(to, 2));
    let bar = row()
        .h(38.0)
        .px(8.0)
        .radius(10.0)
        .items_center()
        .fill(th.ink.alpha(if th.dark { 0.06 } else { 0.04 }))
        .child(
            seg()
                .on_press_tx(|st: &mut State, tx| st.open_reply(false, tx))
                .child(icon(
                    if draft.is_some() { ico!("note-pencil") } else { ico!("arrow-bend-up-left") },
                    15.0,
                    th.ink3,
                ))
                .child(
                    rich(line.clone(), vec![Span::new(lead.len(), line.len()).weight(500.0).color(th.ink2)])
                        .font(sans(13.0, 400.0, 16.0))
                        .color(th.ink3)
                        .nowrap(),
                )
                .child(keycap("R", th)),
        );
    if let Some((words, ts)) = draft {
        // Your words, in your ink.
        return bar
            .child(
                text(words.to_string())
                    .font(serif_i(13.5, 400.0, 18.0))
                    .color(aink.alpha(0.85))
                    .px(6.0)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                text(format!("saved {}", fmt_time_short(ts).to_lowercase()))
                    .font(serif_i(12.5, 400.0, 16.0))
                    .color(th.ink3)
                    .px(6.0)
                    .nowrap(),
            );
    }
    let mut bar = bar;
    if !all_cc.is_empty() {
        bar = bar.child(
            seg()
                .min_w(0.0)
                .shrink()
                .on_press_tx(|st: &mut State, tx| st.open_reply(true, tx))
                .child(label(format!("also cc {}", bar_names(all_cc, 3))).truncate().shrink().min_w(0.0))
                .child(keycap("A", th)),
        );
    }
    bar = bar.child(
        seg()
            .on_press_tx(|st: &mut State, tx| st.open_forward(tx))
            .child(label("Forward".into()).nowrap())
            .child(keycap("W", th)),
    );
    let mut rest = row().h(26.0).grow(1.0).px(6.0).gap(6.0).items_center().justify_end();
    match tail {
        BarTail::As(a) => {
            rest = rest
                .on_press_tx(|st: &mut State, tx| st.open_reply(false, tx))
                .child(label(format!("as {a}")).nowrap());
        }
        BarTail::Answering(i, n) => {
            rest = rest
                .on_press_tx(|st: &mut State, tx| st.jump_to_latest(tx))
                .child(
                    text(format!("answering {} of {n}", i + 1))
                        .font(serif_i(13.0, 400.0, 16.0))
                        .color(th.ink2)
                        .nowrap(),
                )
                .child(keycap("G", th))
                .child(text("latest").font(sans(12.0, 400.0, 16.0)).color(th.ink3).nowrap());
        }
        BarTail::None => {
            rest = rest.on_press_tx(|st: &mut State, tx| st.open_reply(false, tx));
        }
    }
    bar.child(rest)
}

/// A folded message: one index line. Press anywhere to open it.
pub fn index_line(m: &MessageView, au: &Audience, idx: usize, mz: &Measure, aink: Color, th: Th) -> El {
    let mid = m.id.clone();
    let mut name = row().gap(6.0).items_center().min_w(0.0);
    if m.is_unread {
        name = name.child(unread_dot(aink));
    }
    name = name.child(name_el(m, false, aink, th).truncate().shrink().min_w(0.0));
    let name = if mz.hang {
        name.w(mz.margin).mr(mz.gap).justify_end()
    } else {
        name.w(92.0).mr(12.0)
    };

    let mut r = row()
        .key(format!("msg-card-{}", m.id))
        .w_full()
        .h(30.0)
        .px(PAD)
        .radius(8.0)
        .items_center()
        .hover_fill(th.wash)
        .motion(motion::SNAPPY)
        .on_press(move |st: &mut State| {
            st.collapsed_msgs.remove(&mid);
            st.expanded_msgs.insert(mid.clone());
            st.focused_msg_idx = Some(idx);
        })
        .child(name)
        .child(
            text(m.first_sentence.clone())
                .font(serif(14.5, 400.0, 20.0))
                .color(if m.is_unread { th.ink2 } else { th.ink3 })
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    // A fold must not hide that this message left someone out.
    if !au.dropped.is_empty() {
        let t = match au.dropped.as_slice() {
            [p] => format!("left out {}", p.label.to_lowercase()),
            d => format!("left out {}", d.len()),
        };
        r = r.child(text(t).font(serif_i(12.5, 400.0, 16.0)).color(th.ink3).pl(10.0).nowrap());
    }
    if !m.attachments.is_empty() {
        r = r.child(row().pl(10.0).child(icon(ico!("paperclip"), 12.0, th.ink4)));
    }
    r.child(
        row()
            .w(WHEN_W)
            .justify_end()
            .child(text(fmt_time_short(m.ts)).font(num(11.5, 400.0, 16.0)).color(th.ink4)),
    )
}

/// What a folded run must not hide: that messages inside it left people out.
fn drop_note(auds: &[Audience]) -> String {
    let drops: Vec<&Audience> = auds.iter().filter(|a| !a.dropped.is_empty()).collect();
    match drops.as_slice() {
        [] => String::new(),
        [one] => match one.dropped.as_slice() {
            [p] => format!(" · one left out {}", p.label.to_lowercase()),
            d => format!(" · one left out {} people", d.len()),
        },
        many => format!(" · {} left people out", many.len()),
    }
}

/// The folded middle of a long thread, as one aside: "60 earlier", and the dates it spans.
pub fn earlier_line(hidden: &[MessageView], auds: &[Audience], mz: &Measure, th: Th) -> El {
    let count = hidden.len();
    let span = match (hidden.first(), hidden.last()) {
        (Some(a), Some(b)) => {
            let (a, b) = (fmt_time_short(a.ts), fmt_time_short(b.ts));
            if a == b { a } else { format!("{a} to {b}") }
        }
        _ => String::new(),
    };
    let lead = if mz.hang {
        row()
            .w(mz.margin)
            .mr(mz.gap)
            .justify_end()
            .child(icon(ico!("dots-three"), 16.0, th.ink4))
    } else {
        row().w(92.0).mr(12.0).child(icon(ico!("dots-three"), 16.0, th.ink4))
    };
    row()
        .w_full()
        .h(34.0)
        .px(PAD)
        .radius(8.0)
        .items_center()
        .hover_fill(th.wash)
        .motion(motion::SNAPPY)
        .on_press(|st: &mut State| st.show_all_folded = true)
        .child(lead)
        .child(text(format!("{count} earlier")).font(serif_i(15.0, 400.0, 20.0)).color(th.ink2))
        .child(text(drop_note(auds)).font(serif_i(13.0, 400.0, 18.0)).color(th.ink2).pl(4.0).nowrap())
        .child(el().grow(1.0))
        .child(text(span.to_lowercase()).font(serif_i(13.0, 400.0, 16.0)).color(th.ink4))
}

/// "new since tuesday", in the account's ink, with a rule running out to the edge of the measure.
pub fn new_since_line(prev_ts: i64, mz: &Measure, aink: Color) -> El {
    row()
        .w_full()
        .h(30.0)
        .px(PAD)
        .gap(12.0)
        .items_center()
        .child(el().w((mz.indent() - 12.0).max(0.0)))
        .child(text(since_label(prev_ts)).font(serif_i(13.5, 400.0, 18.0)).color(aink))
        .child(el().grow(1.0).h(1.0).fill(aink.alpha(0.40)))
}

/// A file you can press to look at. A hairline outline and nothing else.
pub fn file_chip(att: &AttachmentMeta, th: Th) -> El {
    row()
        .h(28.0)
        .pl(8.0)
        .pr(10.0)
        .gap(7.0)
        .radius(8.0)
        .items_center()
        .border(1.0, th.edge)
        .hover_fill(th.wash)
        .child(icon(ico!("paperclip"), 13.0, th.ink3))
        .child(
            text(att.filename.clone())
                .font(sans(12.5, 500.0, 16.0))
                .color(th.ink)
                .max_w(300.0)
                .truncate_middle(),
        )
        .child(text(fmt_bytes(att.size_bytes)).font(num(11.5, 400.0, 16.0)).color(th.ink3))
}

/// Everything a message says, set on the prose measure: asides, code, invite, the words (or the
/// sender's own HTML), what they quoted, and what they enclosed.
fn msg_body(s: &State, m: &MessageView, look_hint: bool, mz: &Measure, aink: Color, th: Th) -> El {
    let sel_c = aink.alpha(if th.dark { 0.34 } else { 0.22 });
    let prose = serif(16.5, 400.0, 27.0);
    // Your own words sit one step back; you wrote them, you are here for the replies.
    let ink = if m.is_from_me { th.ink2 } else { th.ink };
    let mut body = col().w(mz.prose);

    if let Some(code) = &m.otp_code {
        let c1 = code.clone();
        body = body.child(
            row().pb(12.0).child(
                row()
                    .h(28.0)
                    .px(10.0)
                    .gap(8.0)
                    .radius(8.0)
                    .items_center()
                    .border(1.0, aink.alpha(0.35))
                    .hover_fill(aink.alpha(0.12))
                    .on_press_tx(move |st: &mut State, tx| {
                        tx.copy(c1.clone());
                        st.show_toast(format!("Copied {c1}"), 1.8);
                    })
                    .child(text(code.clone()).font(mono(13.5, 500.0, 16.0)).color(th.ink))
                    .child(text("copy").font(serif_i(13.0, 400.0, 16.0)).color(aink)),
            ),
        );
    }

    if let Some(ev) = &m.calendar_event {
        body = body.child(col().w_full().pb(14.0).child(view_calendar_card(ev, &m.id, aink, th, false)));
    }

    if s.inline_html_msgs.contains(&m.id) {
        // The sender's design, untouched, on its own ground.
        if let Some(plate) = s.get_plate(&m.id, PLATE_W) {
            body = body.child(
                col()
                    .w_full()
                    .radius(8.0)
                    .fill(plate.bg)
                    .items_center()
                    .child(plate_surface(s, "inline-plate", &m.id, plate, mz.prose, aink, theme(false))),
            );
        } else {
            body = body.child(
                row()
                    .w_full()
                    .h(90.0)
                    .items_center()
                    .child(text("rendering as sent…").font(serif_i(14.5, 400.0, 20.0)).color(th.ink3)),
            );
        }
    } else {
        let paragraphs: Vec<&str> =
            m.clean_body.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect();
        let mut words = col().w_full().gap(12.0);
        if paragraphs.is_empty() {
            words = words.child(text("no text in this one").font(serif_i(15.0, 400.0, 22.0)).color(th.ink3));
        }
        for (pi, para) in paragraphs.iter().enumerate() {
            words = words.child(prose_para(m, para, format!("plain-body-{}-{pi}", m.id), prose, ink, sel_c, th));
        }
        body = body.child(words);

        // What they were answering: two lines of it, and the rest on request (`D`).
        let full = m.quoted_text.as_deref().map(str::trim).filter(|q| !q.is_empty());
        let snip = m.quoted_snippet.as_deref().map(str::trim).filter(|q| !is_greeting(q));
        if let Some(q) = snip.or(full) {
            let open = full.is_some() && s.quoted_open.contains(&m.id);
            let mut qcol = col().shrink().min_w(0.0).gap(8.0);
            if let (true, Some(full)) = (open, full) {
                for p in full.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
                    qcol = qcol.child(
                        text(p.to_string())
                            .font(serif(14.5, 400.0, 22.0))
                            .color(th.ink3)
                            .wrap()
                            .selectable(true)
                            .selection_color(sel_c),
                    );
                }
            } else {
                qcol = qcol.child(
                    text(q.lines().next().unwrap_or(q).to_string())
                        .font(serif_i(14.5, 400.0, 22.0))
                        .color(th.ink3)
                        .wrap()
                        .max_lines(2)
                        .selectable(true)
                        .selection_color(sel_c),
                );
            }
            body = body.child(
                row()
                    .w_full()
                    .pt(14.0)
                    .items_stretch()
                    .gap(12.0)
                    .child(el().w(1.5).radius(1.0).fill(th.ink.alpha(0.16)))
                    .child(qcol),
            );
            if full.is_some() && (open || m.quoted_lines > 2) {
                let mid = m.id.clone();
                let label = if open {
                    "hide quoted".to_string()
                } else {
                    format!("{} more lines quoted", m.quoted_lines.saturating_sub(1))
                };
                body = body.child(
                    row().ml(-5.0).pt(2.0).child(
                        row()
                            .h(20.0)
                            .px(5.0)
                            .radius(5.0)
                            .items_center()
                            .hover_fill(th.wash)
                            .cursor(rune::Cursor::Pointer)
                            .on_press(move |st: &mut State| {
                                if !st.quoted_open.remove(&mid) {
                                    st.quoted_open.insert(mid.clone());
                                }
                            })
                            .child(text(label).font(serif_i(12.5, 400.0, 16.0)).color(th.ink4).group_color(th.ink2)),
                    ),
                );
            }
        }
    }

    // Pictures they enclosed sit in the letter; press one to look at it full size.
    let shown: Vec<usize> = m
        .attachments
        .iter()
        .enumerate()
        .filter(|(i, a)| a.is_picture() && matches!(s.pictures.get(&(m.id.clone(), *i)), Some(Some(_))))
        .map(|(i, _)| i)
        .collect();
    if !shown.is_empty() {
        let max_h = if shown.len() == 1 { 420.0 } else { 200.0 };
        let mut pics = row().gap(8.0).pt(16.0).items_end().wrap();
        for &ai in &shown {
            let Some(Some((px, w, h))) = s.pictures.get(&(m.id.clone(), ai)) else { continue };
            let k = (mz.prose / *w as f32).min(max_h / *h as f32).min(1.0);
            let (mid, all) = (m.id.clone(), m.attachments.clone());
            let att = &m.attachments[ai];
            pics = pics.child(
                col()
                    .gap(4.0)
                    .cursor(rune::Cursor::Pointer)
                    .on_press(move |st: &mut State| st.open_quicklook(mid.clone(), all.clone(), ai))
                    .child(el().size(*w as f32 * k, *h as f32 * k).radius(4.0).border(1.0, th.line).pixels(px))
                    .child(
                        text(format!("{}  {}", att.filename, fmt_bytes(att.size_bytes)))
                            .font(num(11.5, 400.0, 16.0))
                            .color(th.ink3)
                            .max_w((*w as f32 * k).max(120.0))
                            .truncate_middle(),
                    ),
            );
        }
        body = body.child(pics);
    }

    if m.attachments.len() > shown.len() {
        let mut files = row().gap(8.0).pt(16.0).items_center().wrap();
        for (ai, att) in m.attachments.iter().enumerate().filter(|(i, _)| !shown.contains(i)) {
            let (mid, all) = (m.id.clone(), m.attachments.clone());
            let (mid_m, all_m) = (mid.clone(), all.clone());
            files = files.child(
                file_chip(att, th)
                    .on_press(move |st: &mut State| {
                        st.open_quicklook(mid.clone(), all.clone(), ai);
                    })
                    .on_secondary_press(move |st: &mut State, pt, _| {
                        st.open_about_menu(crate::menu::About::File(mid_m.clone(), all_m.clone(), ai), (pt.x, pt.y));
                    }),
            );
        }
        if look_hint {
            files = files.child(row().pl(4.0).child(hint("Q", "look", th)));
        }
        body = body.child(files);
    }
    body
}

/// Undo a mail client's hard wrap at ~72 columns so the paragraph can take the page's measure.
/// A break is kept when the line before it is short (a greeting, a sign-off, an address) or the
/// line after it starts a list item. Byte for byte the same length as its input, so a link's
/// place in the message is still its place here.
fn reflow(para: &str) -> String {
    let mut out = String::with_capacity(para.len());
    let mut lines = para.split('\n').peekable();
    while let Some(line) = lines.next() {
        out.push_str(line);
        if let Some(next) = lines.peek() {
            let next = next.trim_start();
            let item = next.starts_with(['-', '*', '•', '>'])
                || next.split_once(['.', ')']).is_some_and(|(n, _)| n.len() <= 2 && n.chars().all(|c| c.is_ascii_digit()));
            out.push(if line.trim_end().chars().count() >= 58 && !item { ' ' } else { '\n' });
        }
    }
    out
}

/// Where a list item's own words start on its line, and how deep it sits: `• `, `- `, `* `,
/// `3. ` or `3) ` after any indent. `None` for a line that is not a list item.
fn list_item(line: &str) -> Option<(usize, usize)> {
    let rest = line.trim_start_matches(' ');
    let indent = line.len() - rest.len();
    let marker = if let Some(r) = rest.strip_prefix("• ").or_else(|| rest.strip_prefix("- ")).or_else(|| rest.strip_prefix("* ")) {
        rest.len() - r.len()
    } else {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let after = &rest[digits..];
        if (1..=2).contains(&digits) && (after.starts_with(". ") || after.starts_with(") ")) {
            digits + 2
        } else {
            return None;
        }
    };
    (rest.len() > marker).then_some((indent + marker, indent / 2))
}

/// One paragraph of a letter. A list in it is set with hanging markers, so an item that runs
/// to a second line stays clear of its bullet; everything else is running text.
fn prose_para(m: &MessageView, para: &str, key: String, font: rune::TextStyle, ink: Color, sel_c: Color, th: Th) -> El {
    // A lone "- Ada" under a letter is a sign-off, not a list: a dash or star only makes a list
    // when there are two of them. A real bullet or a number is enough on its own.
    let items = para.split('\n').filter(|l| list_item(l).is_some()).count();
    let typed_only = para.split('\n').all(|l| !l.trim_start().starts_with('•') && !l.trim_start().starts_with(|c: char| c.is_ascii_digit()));
    if items == 0 || (items == 1 && typed_only) {
        return prose_run(m, para, key, font, ink, sel_c, th);
    }
    let mut block: Vec<El> = Vec::new();
    // lines that are not items gather into one run of text; each item is its own row
    let mut run: Option<(usize, usize)> = None;
    let base = para.as_ptr() as usize;
    let flush = |block: &mut Vec<El>, run: &mut Option<(usize, usize)>, n: usize| {
        if let Some((a, b)) = run.take() {
            let t = para[a..b].trim_end_matches('\n');
            if !t.trim().is_empty() {
                block.push(prose_run(m, t, format!("{key}-r{n}"), font, ink, sel_c, th));
            }
        }
    };
    for (n, line) in para.split('\n').enumerate() {
        let at = line.as_ptr() as usize - base;
        match list_item(line) {
            Some((words, depth)) => {
                flush(&mut block, &mut run, n);
                // every unordered marker is the same dot; a number keeps its figure and sits
                // flush right against the words, so 9. and 10. share an edge
                let marker = line[..words].trim();
                let numbered = marker.starts_with(|c: char| c.is_ascii_digit());
                let (label, c) = if numbered { (marker.to_string(), th.ink2) } else { ("•".to_string(), th.ink3) };
                block.push(
                    row()
                        .w_full()
                        .items_start()
                        .pl(depth as f32 * 20.0)
                        .child(
                            row()
                                .w(if marker.chars().count() > 2 { 28.0 } else { 20.0 })
                                .pr(8.0)
                                .justify_end()
                                .child(text(label).font(font).color(c).nowrap()),
                        )
                        .child(prose_run(m, &line[words..], format!("{key}-i{n}"), font, ink, sel_c, th).grow(1.0).shrink().min_w(0.0)),
                );
            }
            None => run = Some((run.map_or(at, |r| r.0), at + line.len())),
        }
    }
    let n = para.len();
    flush(&mut block, &mut run, n);
    // half the paragraph gap: items read as one list, yet a wrapped line is not a new item
    let mut c = col().w_full().gap(6.0);
    for e in block {
        c = c.child(e);
    }
    c
}

/// Running text with its links underlined and pressable, and the author's own emphasis kept:
/// bold, italic, code, and lines set as headings. No colour: a link is the prose's own ink with
/// a quiet rule under it, and the rule darkens under the pointer. A rule under words therefore
/// always means "press me", so an author's underline is set as italic, which is what an
/// underline stood for on a typewriter. Centring is not kept: the letter has one left edge, and
/// the sender's own layout is a keypress away.
fn prose_run(m: &MessageView, para: &str, key: String, font: rune::TextStyle, ink: Color, sel_c: Color, th: Th) -> El {
    let p0 = para.as_ptr() as usize - m.clean_body.as_ptr() as usize;
    let p1 = p0 + para.len();
    let mut links = Vec::new();
    // Spans must not overlap, so the paragraph is cut at every place the styling changes and
    // each piece gets everything that covers it.
    let mut cuts: Vec<usize> = vec![];
    for l in m.links.iter().filter(|l| l.start >= p0 && l.end <= p1) {
        cuts.extend([l.start, l.end]);
    }
    let marks: Vec<&crate::client::MarkRef> = m.marks.iter().filter(|k| k.start < p1 && k.end > p0).collect();
    for k in &marks {
        cuts.extend([k.start.max(p0), k.end.min(p1)]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut spans = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if !m.clean_body.is_char_boundary(a) || !m.clean_body.is_char_boundary(b) {
            continue;
        }
        let mut sp = Span::new(a - p0, b - p0);
        let mut any = false;
        if m.links.iter().any(|l| l.start <= a && l.end >= b) {
            sp = sp.underline(th.ink.alpha(0.32));
            any = true;
        }
        for k in marks.iter().filter(|k| k.start <= a && k.end >= b) {
            any = true;
            sp = match k.kind.as_str() {
                // semibold, the serif's own emphasis weight; bold spots the page
                "b" | "h3" => sp.weight(600.0),
                "i" | "u" => sp.italic(),
                "code" => sp.mono().size(font.size * 0.88),
                // a heading is a step up from the prose, well short of the thread's title
                "h1" | "big" => sp.size(font.size * 1.24).weight(600.0),
                "h2" => sp.size(font.size * 1.12).weight(600.0),
                // small print steps back in size only, so it stays readable in either theme
                "small" => sp.size(font.size * 0.88).color(th.ink2),
                _ => {
                    any = sp != Span::new(a - p0, b - p0);
                    sp
                }
            };
        }
        if any {
            spans.push(sp);
        }
    }
    for (li, l) in m.links.iter().enumerate().filter(|(_, l)| l.start >= p0 && l.end <= p1) {
        links.push(
            rune::Link::new(l.start - p0..l.end - p0, li.to_string())
                .href(l.url.clone())
                .hover(rune::LinkPaint::default().underline(th.ink)),
        );
    }
    // Mail written as HTML already says where its lines end; only text that was hard-wrapped
    // (plain mail, or HTML that is plain mail with <br>s at column 72) is rejoined.
    let wrapped = !m.has_html || {
        let lines: Vec<usize> = para.split('\n').map(|l| l.trim_end().chars().count()).collect();
        lines.len() >= 3 && lines[..lines.len() - 1].iter().all(|n| (55..=80).contains(n))
    };
    let words = if wrapped { reflow(para) } else { para.to_string() };
    let mut t = rich(words, spans).key(key).font(font).color(ink).wrap().selectable(true).selection_color(sel_c);
    if links.is_empty() {
        return t;
    }
    for l in links {
        t = t.link(l);
    }
    let (mid, hover) = (m.id.clone(), m.clone());
    t.on_link(move |st: &mut State, id, tx| st.press_link(&mid, id.parse().unwrap_or(0), tx)).on_link_hover(
        move |st: &mut State, id, _, _| {
            st.prose_hover = id.and_then(|i| i.parse::<usize>().ok()).and_then(|i| hover.links.get(i)).map(|l| {
                (l.url.clone(), l.claims(&hover.clean_body[l.start..l.end]))
            });
        },
    )
}

/// A quoted "Hi Ada," tells nobody anything.
fn is_greeting(q: &str) -> bool {
    let low = q.to_ascii_lowercase();
    q.len() <= 24
        || (q.len() < 40 && ["hi", "hey", "hello", "dear"].iter().any(|g| low.starts_with(g)))
}

/// An open message: a section of the page, not a box on it.
pub fn open_msg(s: &State, m: &MessageView, au: &Audience, idx: usize, n: usize, show_addr: bool, mz: &Measure, aink: Color, th: Th) -> El {
    let sel_c = aink.alpha(if th.dark { 0.34 } else { 0.22 });
    let focused = n > 1 && s.focused_msg_idx == Some(idx);

    // The margin holds who and when, and one handle: everything else you can do to a message
    // is in its menu (`.`), each line with its key.
    let is_target = n > 1 && idx == s.target_idx();
    let mut links = row()
        .h(20.0)
        .px(4.0)
        .gap(5.0)
        .radius(5.0)
        .items_center()
        .hover_fill(th.wash)
        .cursor(rune::Cursor::Pointer)
        .on_press_tx(move |st: &mut State, tx| {
            let at = tx.press_point().map(|p| (p.window_x - 8.0, p.window_y + 12.0));
            st.open_msg_menu(idx, at);
        })
        .child(icon(ico!("dots-three"), 16.0, th.ink3));
    if is_target || n == 1 {
        let cell = s.handle_rect.clone();
        links = links.child(keycap(".", th)).on_layout_tx(move |_: &mut State, r, tx| {
            cell.set(r);
            tx.live_only();
        });
    } else {
        links = links.group_opacity(0.0, 1.0);
    }

    let mut name = row().gap(7.0).items_center().min_w(0.0);
    if m.is_unread {
        name = name.child(unread_dot(aink));
    } else if focused {
        name = name.child(el().size(4.5, 4.5).radius(2.25).fill(aink.alpha(0.65)));
    }
    name = name.child(
        name_el(m, true, aink, th)
            .truncate()
            .shrink()
            .min_w(0.0)
            .selectable(true)
            .selection_color(sel_c),
    );
    let when = text(fmt_when(m.ts)).font(num(11.5, 400.0, 16.0)).color(if focused { th.ink2 } else { th.ink3 });
    let body = msg_body(s, m, is_target, mz, aink, th);
    let key = format!("msg-card-{}", m.id);
    let full = Some(s.recipients_open.contains(&m.id));

    if mz.hang {
        // The name hangs in the margin and stays in view while a long message scrolls under it.
        let margin = col()
            .w(mz.margin)
            .mr(mz.gap)
            .pt(3.0)
            .items_end()
            .sticky_top(16.0)
            .child(name.max_w(mz.margin));
        let margin = if show_addr {
            margin.child(
                text(m.from_email.clone())
                    .font(sans(11.0, 400.0, 14.0))
                    .color(th.ink3)
                    .max_w(mz.margin)
                    .truncate_middle()
                    .selectable(true)
                    .selection_color(sel_c),
            )
        } else {
            margin
        };
        let margin = margin
            .child(when)
            .child(row().pt(2.0).mr(-4.0).child(links));
        // The address sits on the name's own line across the gutter: from, then to.
        let page = col().w(mz.prose).child(envelope(full, m, au, 12.5, 3.0, 10.0, aink, th)).child(body);
        row()
            .key(key)
            .w_full()
            .px(PAD)
            .py(22.0)
            .items_start()
            .hover_group()
            .on_secondary_press(move |st: &mut State, pt, _| st.open_msg_menu(idx, Some((pt.x, pt.y))))
            .child(margin)
            .child(page)
    } else {
        let head = row()
            .w(mz.prose)
            .pb(2.0)
            .gap(10.0)
            .items_center()
            .child(name);
        let head = if show_addr {
            head.child(
                text(m.from_email.clone())
                    .font(sans(12.0, 400.0, 16.0))
                    .color(th.ink3)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
        } else {
            head
        };
        let head = head
            .child(when)
            .child(el().grow(1.0))
            .child(links.mr(-4.0));
        col()
            .key(key)
            .w_full()
            .px(PAD)
            .py(20.0)
            .hover_group()
            .on_secondary_press(move |st: &mut State, pt, _| st.open_msg_menu(idx, Some((pt.x, pt.y))))
            .child(head)
            .child(col().w(mz.prose).child(envelope(full, m, au, 12.5, 0.0, 10.0, aink, th)))
            .child(body)
    }
}

/// A single letter's head: who wrote, from where, and when. No margin, no controls.
pub fn letter_msg(s: &State, m: &MessageView, au: &Audience, mz: &Measure, aink: Color, th: Th) -> El {
    let sel_c = aink.alpha(if th.dark { 0.34 } else { 0.22 });
    let who = short_name(&m.from_name, m.is_from_me);
    let from = if m.from_email.is_empty() || m.from_email == who {
        who.clone()
    } else {
        format!("{who}  {}", m.from_email)
    };
    // Mail to you alone needs no address line; anything else does (copies, lists, blind copies).
    let solo = au.cc.is_empty() && au.to.len() == 1 && au.to[0].is_me;
    let mut head = row().w(mz.prose).pb(if solo { 18.0 } else { 4.0 }).gap(8.0).items_center();
    if m.is_unread {
        head = head.child(unread_dot(aink));
    }
    head = head
        .child(
            rich(from, vec![Span::new(0, who.len()).weight(600.0).color(th.ink)])
                .font(sans(13.0, 400.0, 18.0))
                .color(th.ink3)
                .truncate()
                .shrink()
                .min_w(0.0)
                .selectable(true)
                .selection_color(sel_c),
        )
        .child(el().grow(1.0))
        .child(text(fmt_dateline(m.ts).to_lowercase()).font(serif_i(13.5, 400.0, 18.0)).color(th.ink3));
    let mut letter = col().key(format!("msg-card-{}", m.id)).w_full().px(PAD).pt(16.0).pb(8.0).child(head);
    if !solo {
        let full = Some(s.recipients_open.contains(&m.id));
        letter = letter.child(col().w(mz.prose).child(envelope(full, m, au, 12.5, 0.0, 16.0, aink, th)));
    }
    letter.child(msg_body(s, m, true, mz, aink, th))
}

/// A quiet pressable label in the heading.
fn head_link(th: Th) -> El {
    row().h(24.0).px(6.0).gap(6.0).radius(6.0).items_center().hover_fill(th.wash)
}

/// Title, whose mail this is, how much of it there is, and the two things you can do to all of
/// it: see the files, unfold everything.
pub fn thread_head(s: &State, td: &ThreadDetail, open: &[bool], mz: &Measure, aink: Color, th: Th) -> El {
    let sel_c = aink.alpha(if th.dark { 0.34 } else { 0.22 });
    let n = td.messages.len();
    let n_files: usize = td.messages.iter().map(|m| m.attachments.len()).sum();

    let roster = crate::audience::roster(td);
    let count = match n {
        1 => String::new(),
        _ if roster.len() > 2 => format!("{n} messages,"),
        _ => format!("{n} messages"),
    };
    let mut meta = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(match s.stamp_tile(Some(&td.summary.account_id), th.dark) {
            Some(px) => tile(px, 15.0),
            None => el().size(15.0, 15.0),
        })
        .child(text(td.summary.account_label.clone()).font(sans(12.5, 600.0, 16.0)).color(th.ink2))
        .child(text(count).font(num(12.5, 400.0, 16.0)).color(th.ink3));
    if n > 1 && roster.len() > 2 {
        let on = s.thread_people_open;
        meta = meta.child(
            head_link(th)
                .ml(-10.0)
                .cursor(rune::Cursor::Pointer)
                .on_press(|st: &mut State| st.thread_people_open = !st.thread_people_open)
                .child(
                    text(format!("{} people", roster.len()))
                        .font(num(12.5, if on { 600.0 } else { 400.0 }, 16.0))
                        .color(if on { th.ink } else { th.ink3 }),
                ),
        );
    }
    meta = meta.child(el().grow(1.0));

    if n > 1 && n_files > 0 {
        let on = s.thread_files_open;
        meta = meta.child(
            head_link(th)
                .on_press(|st: &mut State| st.thread_files_open = !st.thread_files_open)
                .child(icon(ico!("paperclip"), 13.0, if on { th.ink } else { th.ink3 }))
                .child(
                    text(if n_files == 1 { "1 file".into() } else { format!("{n_files} files") })
                        .font(num(12.5, if on { 600.0 } else { 400.0 }, 16.0))
                        .color(if on { th.ink } else { th.ink3 }),
                ),
        );
    }
    let any_folded = open.iter().any(|o| !o);
    if n > 3 || any_folded {
        meta = meta.child(
            head_link(th)
                .mr(-6.0)
                .on_press(|st: &mut State| st.toggle_fold_all_msgs())
                .child(
                    text(if any_folded { "Unfold all" } else { "Fold earlier" })
                        .font(sans(12.5, 400.0, 16.0))
                        .color(th.ink3),
                )
                .child(keycap("F", th)),
        );
    }

    let mut head = col()
        .w_full()
        .px(PAD)
        .pb(14.0)
        .child(
            col()
                .w_full()
                .pl(mz.indent())
                .gap(12.0)
                .child(
                    text(td.summary.subject.clone())
                        .font(serif(28.0, 500.0, 34.0))
                        .color(th.ink)
                        .wrap()
                        .selectable(true)
                        .selection_color(sel_c),
                )
                .child(meta),
        );
    if n > 1 && s.thread_people_open && roster.len() > 2 {
        head = head.child(people_index(&roster, n, mz, aink, th));
    }
    if n > 1 && s.thread_files_open && n_files > 0 {
        head = head.child(files_index(td, mz, aink, th));
    }
    head
}

/// Who is on the thread, set like the file index: the name hangs in the margin, then the
/// address, then how much they wrote and whether the latest message still reaches them.
fn people_index(roster: &[crate::audience::RosterLine], n: usize, mz: &Measure, aink: Color, th: Th) -> El {
    let mut list = col().w_full().pt(10.0);
    for l in roster {
        let p = &l.person;
        let who = if p.is_me {
            text("You").font(serif_i(14.0, 400.0, 18.0)).color(aink.alpha(0.85))
        } else {
            text(p.label.clone()).font(sans(12.5, 450.0, 18.0)).color(th.ink2)
        }
        .truncate()
        .shrink()
        .min_w(0.0);
        let who = if mz.hang {
            row().w(mz.margin).mr(mz.gap).justify_end().min_w(0.0).child(who)
        } else {
            row().w(92.0).mr(12.0).min_w(0.0).child(who)
        };
        let on_latest = l.last_on + 1 == n;
        let wrote = if l.wrote == 0 { "never wrote".to_string() } else { format!("wrote {}", l.wrote) };
        let note = if on_latest {
            format!("{wrote} · on the latest")
        } else {
            format!("{wrote} · last on message {}", l.last_on + 1)
        };
        let email = p.email.clone();
        list = list.child(
            row()
                .h(30.0)
                .mx(-PAD)
                .px(PAD)
                .radius(8.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press_tx(move |st: &mut State, tx| {
                    tx.copy(email.clone());
                    st.show_toast(format!("Copied {email}"), 1.8);
                })
                .child(who)
                .child(
                    text(p.email.clone())
                        .font(sans(12.5, 400.0, 16.0))
                        .color(th.ink3)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate_middle(),
                )
                .child(
                    text(note)
                        .font(serif_i(12.5, 400.0, 16.0))
                        .color(if on_latest { th.ink3 } else { th.ink2 })
                        .pl(12.0)
                        .nowrap(),
                ),
        );
    }
    list
}

/// Every file in the thread, set like the index lines: who sent it hangs in the margin.
fn files_index(td: &ThreadDetail, mz: &Measure, aink: Color, th: Th) -> El {
    let mut list = col().w_full().pt(10.0);
    for m in &td.messages {
        for (ai, att) in m.attachments.iter().enumerate() {
            let (mid, all) = (m.id.clone(), m.attachments.clone());
            let who = name_el(m, false, aink, th).truncate().shrink().min_w(0.0);
            let who = if mz.hang {
                row().w(mz.margin).mr(mz.gap).justify_end().min_w(0.0).child(who)
            } else {
                row().w(92.0).mr(12.0).min_w(0.0).child(who)
            };
            list = list.child(
                row()
                    .h(30.0)
                    .mx(-PAD)
                    .px(PAD)
                    .radius(8.0)
                    .items_center()
                    .hover_fill(th.wash)
                    .on_press(move |st: &mut State| st.open_quicklook(mid.clone(), all.clone(), ai))
                    .child(who)
                    .child(
                        text(att.filename.clone())
                            .font(sans(12.5, 500.0, 16.0))
                            .color(th.ink)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .truncate_middle(),
                    )
                    .child(
                        text(fmt_bytes(att.size_bytes))
                            .font(num(11.5, 400.0, 16.0))
                            .color(th.ink4)
                            .pl(12.0),
                    )
                    .child(
                        row().w(WHEN_W).justify_end().child(
                            text(fmt_time_short(m.ts)).font(num(11.5, 400.0, 16.0)).color(th.ink4),
                        ),
                    ),
            );
        }
    }
    list
}

/// The spine: a ruler down the sheet's right edge with one tick per message, oldest at the top.
/// Account ink is you, grey is everyone else. Long ticks are open on the page, a dot is unread,
/// a ring is a file. Press a tick to go there; rest on one to see whose it is.
pub fn thread_spine(s: &State, td: &ThreadDetail, open: &[bool], avail_h: f32, aink: Color, th: Th) -> El {
    let n = td.messages.len();
    let pitch = (avail_h / n.max(1) as f32).clamp(2.5, 13.0);
    let roomy = pitch >= 9.0; // room for month labels
    let mut spine = col().w(SPINE_W).h_full().pt(22.0);
    let (mut last_month, mut last_year) = (None, None);

    for (idx, m) in td.messages.iter().enumerate() {
        let focused = s.focused_msg_idx == Some(idx);
        let is_open = open.get(idx).copied().unwrap_or(false);
        let (w, h, c) = if focused {
            (22.0, 2.0, if m.is_from_me { aink } else { th.ink })
        } else if m.is_from_me {
            (if is_open { 16.0 } else { 8.0 }, 1.5, aink.alpha(if is_open { 1.0 } else { 0.75 }))
        } else {
            (if is_open { 16.0 } else { 8.0 }, 1.5, if is_open { th.ink2 } else { th.ink4 })
        };

        // A new month is labelled; a new year (or an old first message) takes the year instead.
        let (month, year) = (
            local_dt(m.ts).map(|d| d.format("%b %Y").to_string()),
            local_dt(m.ts).map(|d| d.format("%Y").to_string()),
        );
        let new_year = last_year.is_some() && year != last_year || (idx == 0 && needs_year(m.ts));
        let mut label = match (roomy, month != last_month, new_year) {
            (true, _, true) => year.clone().unwrap_or_default(),
            (true, true, _) => local_dt(m.ts).map(|d| d.format("%b").to_string()).unwrap_or_default(),
            _ => String::new(),
        };
        (last_month, last_year) = (month, year);
        // The message R, A and the other keys act on always says where it is.
        let is_target = n > 1 && idx == s.target_idx();
        if is_target && roomy {
            label = format!("{} of {n}", idx + 1);
        }

        // Unread is the account's dot; a file is a small grey one.
        let mut marks = row().gap(3.0).items_center();
        if !label.is_empty() {
            marks = marks.child(
                text(label).font(num(9.5, 500.0, 12.0)).color(if is_target { th.ink3 } else { th.ink4 }).pr(2.0).nowrap(),
            );
        }
        if !m.attachments.is_empty() {
            marks = marks.child(el().size(4.0, 4.0).radius(2.0).border(1.0, th.ink3));
        }
        if m.is_unread {
            marks = marks.child(el().size(5.0, 5.0).radius(2.5).fill(aink));
        }

        // Shown only while the pointer rests on this tick.
        let tip = row()
            .pin(None, Some(pitch * 0.5 - 12.0), Some(SPINE_W - 6.0), None)
            .h(24.0)
            .px(9.0)
            .gap(8.0)
            .radius(7.0)
            .items_center()
            .fill(th.sheet)
            .border(1.0, th.edge)
            .shadow(2.0, 10.0, th.shadow.alpha(if th.dark { 0.5 } else { 0.10 }))
            .group_opacity(0.0, 1.0)
            .child(name_el(m, false, aink, th).color(if m.is_from_me { aink } else { th.ink }).nowrap())
            .child(text(fmt_time_short(m.ts)).font(num(11.5, 400.0, 16.0)).color(th.ink3).nowrap())
            .child(
                text(format!("{} of {n}", idx + 1))
                    .font(num(11.5, 400.0, 16.0))
                    .color(th.ink4)
                    .nowrap(),
            );

        spine = spine.child(
            row()
                .w_full()
                .h(pitch)
                .pr(12.0)
                .gap(5.0)
                .items_center()
                .justify_end()
                .hover_group()
                .hover_fill(th.wash)
                .cursor(rune::Cursor::Pointer)
                .on_press_tx(move |st: &mut State, tx| st.jump_to_thread_msg(idx, tx))
                .child(marks)
                .child(el().size(w, h).radius(1.0).fill(c))
                .child(tip),
        );
    }
    // The keys that walk the ruler.
    if n > 1 {
        spine = spine.child(
            row().pt(10.0).pr(12.0).gap(4.0).justify_end().child(keycap("K", th)).child(keycap("J", th)),
        );
    }
    spine
}

/// Editorial stationery Peek view for multi-message threads and plain-text correspondence.
/// Matches the full thread reader's exact typography, hairlines, reflowed prose, and `You` cadence.
pub fn peek_thread(s: &State, td: &ThreadDetail, aink: Color, th: Th) -> El {
    let sel_c = aink.alpha(if th.dark { 0.34 } else { 0.22 });
    let prose = serif(15.5, 400.0, 24.5);
    let n = td.messages.len();
    let n_files: usize = td.messages.iter().map(|m| m.attachments.len()).sum();

    let count_str = match (n, n_files) {
        (1, 0) => "1 message".into(),
        (1, 1) => "1 message · 1 file".into(),
        (1, f) => format!("1 message · {f} files"),
        (m, 0) => format!("{m} messages"),
        (m, 1) => format!("{m} messages · 1 file"),
        (m, f) => format!("{m} messages · {f} files"),
    };

    let mut content = col()
        .w_full()
        .px(22.0)
        .pt(18.0)
        .pb(20.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .pb(10.0)
                .child(match s.stamp_tile(Some(&td.summary.account_id), th.dark) {
                    Some(px) => tile(px, 14.0),
                    None => el().size(14.0, 14.0),
                })
                .child(text(td.summary.account_label.clone()).font(sans(12.0, 600.0, 16.0)).color(th.ink2).grow(1.0))
                .child(text(count_str).font(num(12.0, 400.0, 16.0)).color(th.ink3)),
        )
        .child(
            text(td.summary.subject.clone())
                .font(serif(22.0, 500.0, 28.0))
                .color(th.ink)
                .wrap()
                .selectable(true)
                .selection_color(sel_c),
        )
        .child(el().h(14.0));

    // Show every message cleanly for threads <= 12; for huge threads (e.g. 64 msgs) keep Peek fast
    // by showing opener + quiet italic earlier summary + newest 4 (press Enter to read all 64).
    let auds = crate::audience::audiences(td);
    let compact_middle = n > 12;
    let tail_start = if compact_middle { n.saturating_sub(4) } else { 0 };

    for (idx, m) in td.messages.iter().enumerate() {
        if compact_middle && idx >= 1 && idx < tail_start {
            if idx == 1 {
                let hidden = tail_start - 1;
                let span = format!(
                    "{} to {}",
                    fmt_time_short(td.messages[1].ts).to_lowercase(),
                    fmt_time_short(td.messages[tail_start - 1].ts).to_lowercase()
                );
                content = content
                    .child(el().w_full().h(1.0).fill(th.line))
                    .child(
                        row()
                            .w_full()
                            .h(34.0)
                            .px(6.0)
                            .radius(7.0)
                            .items_center()
                            .justify_between()
                            .hover_fill(th.wash)
                            .on_press(|st: &mut State| st.open_selected())
                            .child(
                                text(format!("{hidden} earlier{} · Enter to read all", drop_note(&auds[1..tail_start])))
                                    .font(serif_i(13.5, 400.0, 18.0))
                                    .color(th.ink3),
                            )
                            .child(text(span).font(serif_i(12.0, 400.0, 16.0)).color(th.ink4)),
                    );
            }
            continue;
        }

        let new_here = td.first_unread_idx == Some(idx) && idx > 0;
        if new_here {
            content = content.child(
                row()
                    .w_full()
                    .py(8.0)
                    .gap(10.0)
                    .items_center()
                    .child(text(since_label(td.messages[idx - 1].ts)).font(serif_i(13.0, 400.0, 16.0)).color(aink))
                    .child(el().grow(1.0).h(1.0).fill(aink.alpha(0.38))),
            );
        } else {
            content = content.child(el().w_full().h(1.0).fill(th.line));
        }

        let ink = if m.is_from_me { th.ink2 } else { th.ink };
        let mut who = row().gap(6.0).items_center().min_w(0.0);
        if m.is_unread {
            who = who.child(unread_dot(aink));
        }
        who = who.child(
            name_el(m, true, aink, th)
                .truncate()
                .shrink()
                .min_w(0.0)
                .selectable(true)
                .selection_color(sel_c),
        );

        let mut section = col()
            .w_full()
            .py(14.0)
            .child(
                row()
                    .w_full()
                    .pb(2.0)
                    .gap(8.0)
                    .items_center()
                    .justify_between()
                    .child(who)
                    .child(text(fmt_when(m.ts)).font(num(11.5, 400.0, 16.0)).color(th.ink3)),
            );
        let solo = n == 1 && auds[idx].cc.is_empty() && auds[idx].to.len() == 1 && auds[idx].to[0].is_me;
        section = section.child(if solo {
            el().h(6.0)
        } else {
            envelope(None, m, &auds[idx], 12.0, 0.0, 8.0, aink, th)
        });

        if let Some(code) = &m.otp_code {
            let c1 = code.clone();
            section = section.child(
                row().pb(10.0).child(
                    row()
                        .h(26.0)
                        .px(9.0)
                        .gap(7.0)
                        .radius(7.0)
                        .items_center()
                        .border(1.0, aink.alpha(0.35))
                        .hover_fill(aink.alpha(0.12))
                        .on_press_tx(move |st: &mut State, tx| {
                            tx.copy(c1.clone());
                            st.show_toast(format!("Copied {c1}"), 1.8);
                        })
                        .child(text(code.clone()).font(mono(13.0, 500.0, 15.0)).color(th.ink))
                        .child(text("copy").font(serif_i(12.5, 400.0, 15.0)).color(aink)),
                ),
            );
        }

        if let Some(ev) = &m.calendar_event {
            section = section.child(col().w_full().pb(10.0).child(view_calendar_card(ev, &m.id, aink, th, true)));
        }

        let paragraphs: Vec<&str> = m
            .clean_body
            .split("\n\n")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        let mut words = col().w_full().gap(9.0);
        if paragraphs.is_empty() {
            words = words.child(text("no text in this one").font(serif_i(14.0, 400.0, 20.0)).color(th.ink3));
        }
        for (pi, para) in paragraphs.iter().enumerate() {
            words = words.child(prose_para(m, para, format!("peek-body-{}-{pi}", m.id), prose, ink, sel_c, th));
        }
        section = section.child(words);

        if !m.attachments.is_empty() {
            let mut files = row().gap(6.0).pt(12.0).items_center().wrap();
            for (ai, att) in m.attachments.iter().enumerate() {
                let (mid, all) = (m.id.clone(), m.attachments.clone());
                let (mid_m, all_m) = (mid.clone(), all.clone());
                files = files.child(
                    file_chip(att, th)
                        .on_press(move |st: &mut State| {
                            st.open_quicklook(mid.clone(), all.clone(), ai);
                        })
                        .on_secondary_press(move |st: &mut State, pt, _| {
                            st.open_about_menu(crate::menu::About::File(mid_m.clone(), all_m.clone(), ai), (pt.x, pt.y));
                        }),
                );
            }
            section = section.child(files);
        }

        content = content.child(section);
    }

    content
}
