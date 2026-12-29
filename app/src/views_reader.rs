//! Full thread reader (HTML-by-default via Blitz + Plain serif view with native text & image selection),
//! docked bottom rich reply composer (Cc/Bcc, attachments, formatting, links, live HTML preview),
//! and full Compose view.

use crate::client::{Cmd, ThreadDetail};
use crate::composer::{
    attach_drop_handlers, attachment_strip, composer_footer, format_strip, link_bar, preview_pane,
    rich_style, schedule_bar, signature_block};
use crate::ico;
use crate::plate::plate_surface;
use crate::quicklook::view_calendar_card;
use crate::recipients::{RecipientTarget, recipient_field_row};
use crate::state::{Dropdown, PLATE_W, ReaderMode, Screen, State, TILE_PT, handle_rich_editor_shortcut};
use crate::theme::{
    GUT, Th, acct_ink, all_ink, fmt_bytes, fmt_time_short, icon, icon_btn, keycap, mono, num, sans,
    serif, serif_i, sheet, theme,
};
use crate::thread_cards::{
    Measure, SPINE_W, earlier_line, index_line, letter_msg, new_since_line, open_msg, prose_rule, reply_bar, BarTail, aside_link, short_name,
    thread_head, thread_spine,
};
use rune::tok::motion;
use rune::{Color, El, Key, ScrollPos, ScrollSpec, Span, col, el, rich, row, text, text_input};

/// A ghost action in the reader bar. The label drops away when the sheet is narrow.
fn bar_action(svg: &str, label: &'static str, labelled: bool, th: Th) -> El {
    let r = row()
        .h(30.0)
        .px(if labelled { 9.0 } else { 7.0 })
        .gap(6.0)
        .radius(8.0)
        .items_center()
        .hover_fill(th.wash)
        .child(icon(svg, 15.0, th.ink3));
    if labelled {
        r.child(text(label).font(sans(12.5, 450.0, 16.0)).color(th.ink2))
    } else {
        r
    }
}

fn reader_bar(s: &State, th: Th, td: &ThreadDetail, has_html: bool) -> El {
    let place = match s.mailbox.as_str() {
        "inbox" => match s.split.as_str() {
            "important" => "Important",
            "waiting" => "Awaiting reply",
            "receipts" => "Receipts",
            "feeds" => "Newsletters",
            _ => "Inbox",
        },
        "waiting" => "Awaiting reply",
        "needs" => "Needs you",
        "snoozed" => "Snoozed",
        "sent" => "Sent",
        "starred" => "Starred",
        "done" => "Archived",
        "spam" => "Spam",
        "trash" => "Trash",
        _ => "Inbox",
    };
    let pos = if s.threads.is_empty() {
        String::new()
    } else {
        format!("{} of {}", s.selected + 1, s.threads.len())
    };
    let labelled = s.win_w - s.rail_width() >= 800.0;

    let mut right = row().gap(2.0).items_center();
    if has_html && td.messages.len() == 1 {
        // One pair of words for one idea, here and on each message of a thread: as sent is the
        // sender's design, as text is the letter. P switches.
        let plate_on = s.reader_mode == ReaderMode::Html;
        let sides = [("As sent", ReaderMode::Html), ("As text", ReaderMode::Plain)];
        // Two words and a hairline between them; the one you are on is inked.
        let mut seg = row().h(30.0).items_center().mr(10.0);
        for (i, (label, target)) in sides.into_iter().enumerate() {
            let on = (target == ReaderMode::Html) == plate_on;
            if i == 1 {
                seg = seg.child(el().size(1.0, 12.0).fill(th.ink.alpha(0.14)));
            }
            seg = seg.child(
                row()
                    .h(26.0)
                    .px(9.0)
                    .radius(7.0)
                    .items_center()
                    .hover_fill(th.wash)
                    .on_press(move |st: &mut State| {
                        st.reader_mode = target;
                        st.plate_sel.clear();
                        if target == ReaderMode::Html {
                            st.request_plate_for_active();
                        }
                    })
                    .child(
                        text(label)
                            .font(sans(12.5, if on { 600.0 } else { 400.0 }, 16.0))
                            .color(if on { th.ink } else { th.ink3 }),
                    ),
            );
        }
        right = right.child(seg.child(row().pl(4.0).child(keycap("P", th))));
    }

    let read_lbl = if td.summary.unread { "Mark read" } else { "Mark unread" };
    if td.messages.iter().any(|m| m.can_unsubscribe) {
        right = right
            .child(bar_action(ico!("x"), "Unsubscribe", labelled, th).on_press(|st: &mut State| st.unsubscribe_current()));
    }

    right = right
        .child(bar_action(ico!("arrow-bend-up-left"), "Reply", labelled, th).on_press_tx(|st: &mut State, tx| {
            if st.reply_open {
                st.save_draft_if_nonempty(true);
                st.reply_open = false;
            } else {
                st.open_reply(false, tx);
            }
        }))
        .child(
            bar_action(ico!("arrow-bend-up-right"), "Forward", labelled, th)
                .on_press_tx(|st: &mut State, tx| st.open_forward(tx)),
        )
        .child(bar_action(ico!("check-circle"), read_lbl, labelled, th).on_press(|st: &mut State| st.toggle_read_current()))
        .child(bar_action(ico!("clock"), "Snooze", labelled, th).on_press(|st: &mut State| {
            let h = st.prefs.snooze_hours;
            st.snooze_current(h);
        }))
        .child(bar_action(ico!("archive"), "Archive", labelled, th).on_press(|st: &mut State| st.archive_current()));

    row()
        .h(48.0)
        .pl(10.0)
        .pr(12.0)
        .items_center()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], th.line)
        .child(
            row()
                .gap(6.0)
                .items_center()
                .on_press_tx(|st: &mut State, tx| {
                    st.screen = Screen::Inbox;
                    st.reply_open = false;
                    st.close_autocomplete();
                    st.recipient_profile_open = None;
                    st.plate_sel.clear();
                    tx.blur();
                })
                .child(icon_btn(ico!("arrow-left"), th))
                .child(text(place).font(sans(13.0, 500.0, 16.0)).color(th.ink2))
                .child(text(pos).font(num(12.5, 400.0, 16.0)).color(th.ink3).pl(4.0)),
        )
        .child(right)
}

/// Docked rich reply composer pinned cleanly at the bottom of BOTH HTML and Plain readers.
fn docked_reply(s: &State, th: Th, td: &ThreadDetail) -> El {
    let send_acct = s.active_sending_account();
    let aink = send_acct.map(|a| acct_ink(a, th)).unwrap_or_else(|| all_ink(th));
    let send_name = send_acct.map(|a| a.label.clone()).unwrap_or_else(|| td.summary.account_label.clone());
    let send_addr = send_acct.map(|a| a.email.clone()).unwrap_or_else(|| td.summary.account_email.clone());
    let send_id = send_acct.map(|a| a.id.clone());
    let prose = serif(15.5, 400.0, 24.0);
    let box_w = (s.win_w - s.rail_width() - 80.0).clamp(440.0, 760.0);

    if !s.reply_open {
        let n = td.messages.len();
        let idx = s.target_idx();
        let (to, all_cc) = crate::audience::reply_people(td, idx);
        let saved = s.thread_draft(&td.summary.id).map(|d| (d.body_text.lines().next().unwrap_or("").trim(), d.updated_at));
        let tail = if idx + 1 < n {
            BarTail::Answering(idx, n)
        } else if box_w >= 600.0 {
            BarTail::As(send_name.clone())
        } else {
            BarTail::None
        };
        return row()
            .w_full()
            .px(20.0)
            .py(10.0)
            .justify_center()
            .border_sides([1.0, 0.0, 0.0, 0.0], th.line)
            .child(reply_bar(&to, &all_cc, saved, tail, aink, th).w(box_w));
    }

    let draft = &s.reply_draft;
    let border_c = if draft.drop_hover { aink } else { aink.alpha(0.28) };
    let border_w = if draft.drop_hover { 2.0 } else { 1.0 };

    let mut pocket_box = col()
        .key("reply-pocket-box")
        .w(box_w)
        .radius(14.0)
        .border(border_w, border_c)
        .padding(5.0)
        .motion(motion::SNAPPY);
    if let Some(px) = s.pocket_tile(send_id.as_deref(), th.dark) {
        pocket_box = pocket_box.pixels_tile(px, [TILE_PT, TILE_PT]);
    }
    pocket_box = attach_drop_handlers(pocket_box, true);

    let dd_open = s.dropdown == Some(Dropdown::SendFrom);
    let reply_cc_bcc = row()
        .gap(2.0)
        .items_center()
        .child(
            row()
                .h(22.0)
                .px(6.0)
                .radius(5.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press_tx(|st: &mut State, tx| {
                    st.reply_draft.show_cc = !st.reply_draft.show_cc;
                    if st.reply_draft.show_cc {
                        tx.focus_when_shown("reply-cc", false);
                    }
                })
                .child(text("Cc").font(sans(11.5, 500.0, 14.0)).color(if draft.show_cc { aink } else { th.ink3 })),
        )
        .child(
            row()
                .h(22.0)
                .px(6.0)
                .radius(5.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press_tx(|st: &mut State, tx| {
                    st.reply_draft.show_bcc = !st.reply_draft.show_bcc;
                    if st.reply_draft.show_bcc {
                        tx.focus_when_shown("reply-bcc", false);
                    }
                })
                .child(text("Bcc").font(sans(11.5, 500.0, 14.0)).color(if draft.show_bcc { aink } else { th.ink3 })),
        );

    let mut card = col()
        .radius(10.0)
        .fill(th.sheet)
        .border(1.0, th.ink.alpha(0.08))
        .shadow(1.0, 3.0, th.shadow.alpha(if th.dark { 0.4 } else { 0.08 }));
    // Answering something other than the latest message says so, with the way back.
    let ridx = s.reply_target_idx();
    let fwd = s.forward.as_ref().and_then(|f| td.messages.iter().enumerate().find(|(_, m)| m.id == f.msg_id));
    if let Some(m) = td.messages.get(ridx).filter(|_| ridx + 1 < td.messages.len() && fwd.is_none()) {
        let who = short_name(&m.from_name, m.is_from_me).to_lowercase();
        card = card.child(
            row()
                .px(14.0)
                .pt(8.0)
                .gap(4.0)
                .items_center()
                .child(
                    text(format!(
                        "answering {who}, {} · {} of {}",
                        fmt_time_short(m.ts).to_lowercase(),
                        ridx + 1,
                        td.messages.len()
                    ))
                    .font(serif_i(13.0, 400.0, 18.0))
                    .color(th.ink3),
                )
                .child(
                    aside_link("answer the latest", th)
                        .on_press_tx(|st: &mut State, tx| st.retarget_reply_latest(tx)),
                ),
        );
    }
    let mut card = card
        .child(recipient_field_row(
            s,
            RecipientTarget::ReplyTo,
            "To",
            24.0,
            14.0,
            "Add recipient…",
            th,
            Some(reply_cc_bcc),
        ));

    if draft.show_cc || draft.cc.has_any() {
        card = card.child(el().mx(14.0).h(1.0).fill(th.line)).child(recipient_field_row(
            s,
            RecipientTarget::ReplyCc,
            "Cc",
            24.0,
            14.0,
            "Add Cc…",
            th,
            None,
        ));
    }

    if draft.show_bcc || draft.bcc.has_any() {
        card = card.child(el().mx(14.0).h(1.0).fill(th.line)).child(recipient_field_row(
            s,
            RecipientTarget::ReplyBcc,
            "Bcc",
            24.0,
            14.0,
            "Add Bcc…",
            th,
            None,
        ));
    }

    if let Some(f) = s.forward.as_ref() {
        // A forward's subject is the original's; it is shown, not edited.
        let subj = f.prep.as_ref().map(|p| p.subject.clone()).unwrap_or_else(|| format!("Fwd: {}", td.summary.subject));
        card = card.child(el().mx(14.0).h(1.0).fill(th.line)).child(
            text(subj).font(sans(12.5, 500.0, 16.0)).color(th.ink2).px(14.0).py(6.0).truncate(),
        );
    }
    card = card.child(el().mx(14.0).h(1.0).fill(th.line));

    if draft.preview_open {
        card = card.child(preview_pane(draft, true, box_w, 190.0, th));
    } else {
        card = card.child(
            col().px(14.0).pt(10.0).pb(6.0).child(
                text_input(&draft.body, prose)
                    .key("reply-input")
                    .rich_style(rich_style(th, aink))
                    .placeholder(
                        if fwd.is_some() { "Add a note…" } else { "Write a reply…  (drop files to attach · Ctrl L link)" },
                        th.ink3,
                    )
                    .color(th.ink)
                    .min_h(if s.reply_tall { (s.win_h - 430.0).max(200.0) } else { 76.0 })
                    .max_h(if s.reply_tall { (s.win_h - 430.0).max(200.0) } else { 176.0 })
                    .w(box_w - 40.0)
                    .on_edit(|st: &mut State| &mut st.reply_draft.body)
                    .on_input_paste(|st: &mut State, content, _| crate::state::handle_composer_paste(st, true, content))
                    .on_focus_change(|st: &mut State, focused, _| {
                        if focused {
                            st.close_autocomplete();
                            st.recipient_profile_open = None;
                        }
                    })
                    .on_input_key(|st: &mut State, ev, tx| {
                        if ev.key == Key::Escape {
                            if st.reply_draft.link_open {
                                st.reply_draft.link_open = false;
                            } else if st.reply_draft.schedule_open {
                                st.reply_draft.schedule_open = false;
                            } else {
                                st.save_draft_if_nonempty(true);
                                st.reply_open = false;
                                st.close_autocomplete();
                                st.recipient_profile_open = None;
                                tx.blur();
                            }
                            return true;
                        }
                        if ev.mods.cmd && ev.mods.shift && ev.key == Key::Enter {
                            st.reply_draft.schedule_open = !st.reply_draft.schedule_open;
                            if st.reply_draft.schedule_open {
                                tx.focus_when_shown("reply-sched-input", false);
                            }
                            return true;
                        }
                        if ev.mods.cmd && ev.key == Key::Enter {
                            st.send_reply();
                            tx.blur();
                            return true;
                        }
                        handle_rich_editor_shortcut(st, true, ev, tx)
                    }),
            ),
        );
    }

    if let Some(sig) = signature_block(s, true, th).filter(|_| !draft.preview_open) {
        card = card.child(sig);
    }
    if let Some((idx, m)) = fwd {
        // What goes under the note: whose message, and how it begins.
        let who = short_name(&m.from_name, m.is_from_me).to_lowercase();
        let lead: String = m.clean_body.lines().filter(|l| !l.trim().is_empty()).take(3).collect::<Vec<_>>().join("\n");
        let waiting = s.forward.as_ref().is_some_and(|f| f.prep.is_none());
        card = card.child(
            col()
                .px(14.0)
                .pb(8.0)
                .gap(4.0)
                .child(
                    text(format!(
                        "{} {who}, {} · {} of {}",
                        if waiting { "fetching" } else { "forwarding" },
                        fmt_time_short(m.ts).to_lowercase(),
                        idx + 1,
                        td.messages.len()
                    ))
                    .font(serif_i(13.0, 400.0, 18.0))
                    .color(th.ink3),
                )
                .child(
                    row()
                        .items_stretch()
                        .gap(12.0)
                        .child(el().w(1.5).radius(1.0).fill(th.ink.alpha(0.16)))
                        .child(
                            text(lead)
                                .font(serif_i(13.5, 400.0, 20.0))
                                .color(th.ink3)
                                .wrap()
                                .max_lines(3)
                                .shrink()
                                .min_w(0.0),
                        ),
                ),
        );
    }
    if draft.link_open {
        card = card.child(link_bar(draft, true, th, aink));
    }
    if draft.schedule_open {
        card = card.child(schedule_bar(draft, true, th, aink));
    }
    if draft.show_format && !draft.preview_open {
        card = card.child(format_strip(draft, true, th, aink));
    }
    if let Some(atts) = attachment_strip(draft, true, th) {
        card = card.child(atts);
    }
    card = card.child(composer_footer(draft, true, th, aink, |st: &mut State| st.send_reply()));

    let pocket = pocket_box
        .child(
            row()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .radius(7.0)
                .items_center()
                .motion(motion::SNAPPY)
                .fill(if dd_open { th.ink.alpha(if th.dark { 0.12 } else { 0.08 }) } else { Color::TRANSPARENT })
                .hover_fill(if dd_open { th.ink.alpha(if th.dark { 0.12 } else { 0.08 }) } else { th.wash })
                .on_press(|st: &mut State| {
                    if st.dropdown == Some(Dropdown::SendFrom) {
                        st.dropdown = None;
                    } else {
                        st.open_dropdown(Dropdown::SendFrom);
                    }
                })
                .child(text("Sending from").font(sans(12.0, 450.0, 16.0)).color(if th.dark { th.ink } else { th.ink2 }))
                .child(text(send_name).font(sans(12.0, 600.0, 16.0)).color(th.ink))
                .child(icon(ico!("caret-down"), 11.0, th.ink2))
                .child(el().grow(1.0))
                .child(
                    // the box can take the sheet's height when a reply turns into a letter
                    row()
                        .h(22.0)
                        .px(6.0)
                        .gap(6.0)
                        .radius(5.0)
                        .items_center()
                        .hover_fill(th.wash)
                        .on_press(|st: &mut State| st.reply_tall = !st.reply_tall)
                        .child(
                            text(if s.reply_tall { "Smaller" } else { "Full height" })
                                .font(sans(12.0, 450.0, 16.0))
                                .color(if th.dark { th.ink } else { th.ink2 }),
                        )
                        .child(keycap("Ctrl Shift E", th)),
                )
                .child(
                    text(if draft.drop_hover { "Drop files to attach".into() } else { send_addr })
                        .font(sans(12.0, if draft.drop_hover { 600.0 } else { 400.0 }, 16.0))
                        .color(if draft.drop_hover { aink } else if th.dark { th.ink } else { th.ink2 }),
                ),
        )
        .child(card);

    row()
        .w_full()
        .px(20.0)
        .py(12.0)
        .justify_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], th.line)
        .child(pocket)
}

pub fn view_thread(s: &State, th: Th) -> El {
    let Some(td) = &s.active_thread else {
        return row()
            .grow(1.0)
            .h_full()
            .pt(GUT)
            .pb(GUT)
            .pr(GUT)
            .child(
                sheet(th)
                    .grow(1.0)
                    .h_full()
                    .items_center()
                    .justify_center()
                    .child(text("Loading thread…").font(serif_i(16.0, 400.0, 22.0)).color(th.ink3)),
            );
    };

    let last_has_html = td.messages.last().is_some_and(|m| m.has_html);
    if s.reader_mode == ReaderMode::Html && last_has_html {
        return view_plate(s, th, td);
    }

    let acct = s.find_account(&td.summary.account_id);
    let aink = acct.map(|a| acct_ink(a, th)).unwrap_or_else(|| all_ink(th));
    let n = td.messages.len();
    let sheet_w = s.win_w - s.rail_width() - GUT;
    // Short threads show every message on the page already; the spine is for long ones.
    let show_spine = n > 6;
    let side = if show_spine { SPINE_W } else { 0.0 };
    let mz = Measure::fit(sheet_w - side - 16.0, n == 1);

    // All messages start expanded by default; the user can fold individual messages or press F to fold earlier ones.
    let unfold_from = td
        .first_unread_idx
        .map(|u| u.saturating_sub(1))
        .unwrap_or_else(|| n.saturating_sub(3));
    let has_cluster = !s.show_all_folded && n > 6 && unfold_from > 2 && !s.collapsed_msgs.is_empty();
    let open: Vec<bool> = td
        .messages
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            if has_cluster && idx >= 1 && idx < unfold_from {
                false
            } else {
                !s.collapsed_msgs.contains(&m.id)
            }
        })
        .collect();

    let auds = crate::audience::audiences(td);
    let mut page = col().w(mz.width()).pt(26.0).pb(48.0).child(thread_head(s, td, &open, &mz, aink, th));

    // A sender's address shows on their first open message, and every time when two people in
    // the thread go by one name.
    let mut seen_from: Vec<&str> = Vec::new();
    let twins = |m: &crate::client::MessageView| {
        td.messages.iter().any(|o| {
            !o.from_email.eq_ignore_ascii_case(&m.from_email)
                && short_name(&o.from_name, o.is_from_me) == short_name(&m.from_name, m.is_from_me)
        })
    };

    // A hairline sets off every open message; index lines run together without one.
    let mut prev_open = None;
    for (idx, m) in td.messages.iter().enumerate() {
        if has_cluster && idx >= 1 && idx < unfold_from {
            if idx == 1 {
                page = page.child(earlier_line(&td.messages[1..unfold_from], &auds[1..unfold_from], &mz, th));
                prev_open = Some(false);
            }
            continue;
        }
        if n == 1 {
            page = page.child(prose_rule(&mz, th.line)).child(letter_msg(s, m, &auds[idx], &mz, aink, th));
            continue;
        }
        let new_here = td.first_unread_idx == Some(idx) && idx > 0;
        if new_here {
            page = page.child(new_since_line(td.messages[idx - 1].ts, &mz, aink));
        } else if open[idx] || prev_open == Some(true) || prev_open.is_none() {
            let pad = if prev_open == Some(false) || !open[idx] { 6.0 } else { 0.0 };
            page = page.child(
                col()
                    .w_full()
                    .pt(if prev_open == Some(false) { pad } else { 0.0 })
                    .pb(if open[idx] { 0.0 } else { pad })
                    .child(prose_rule(&mz, th.line)),
            );
        }
        let show_addr = open[idx] && !m.is_from_me && (!seen_from.contains(&m.from_email.as_str()) || twins(m));
        if open[idx] {
            seen_from.push(m.from_email.as_str());
        }
        page = page.child(if open[idx] {
            open_msg(s, m, &auds[idx], idx, n, show_addr, &mz, aink, th)
        } else {
            index_line(m, &auds[idx], idx, &mz, aink, th)
        });
        prev_open = Some(open[idx]);
    }

    let letter = col().w_full().items_center().px(8.0).child(page);

    let scroll_cell = s.reader_scroll.clone();
    let mut body = row().w_full().grow(1.0).min_h(0.0).items_stretch();
    body = body.child(
        letter
            .key("reader-scroll")
            .scroll(ScrollSpec::default())
            .on_scroll_offset(move |pos: ScrollPos| {
                scroll_cell.set((pos.offset[1], pos.max[1]));
            })
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .min_h(0.0),
    );
    if show_spine {
        let dock_h = if s.reply_open { 300.0 } else { 58.0 };
        let avail_h = s.win_h - GUT * 2.0 - 48.0 - dock_h - 44.0;
        body = body.child(thread_spine(s, td, &open, avail_h, aink, th));
    }

    let sh = sheet(th)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(reader_bar(s, th, td, last_has_html))
        .child(body)
        .child(docked_reply(s, th, td));

    row().grow(1.0).min_w(0.0).h_full().pt(GUT).pb(GUT).pr(GUT).child(sh)
}

fn view_plate(s: &State, app: Th, td: &ThreadDetail) -> El {
    let last = td.messages.last();
    let th = theme(false);
    let acct = s.find_account(&td.summary.account_id);
    let aink = acct.map(|a| acct_ink(a, th)).unwrap_or_else(|| all_ink(th));
    let sel_c = aink.alpha(0.24);

    let sender = last.map(|m| m.from_name.clone()).unwrap_or_default();
    let email = last.map(|m| m.from_email.clone()).unwrap_or_default();
    let from_line = format!("{sender}  {email}");
    let when = last.map(|m| fmt_time_short(m.ts)).unwrap_or_default();
    let msg_id = last.map(|m| m.id.clone()).unwrap_or_default();

    let cached = s.get_plate(&msg_id, PLATE_W);
    let sheet_bg = cached.map(|p| p.bg).unwrap_or(th.sheet);
    let col_w = (s.win_w - s.rail_width() - 96.0).clamp(360.0, 740.0);

    let mut head = col()
        .w(col_w)
        .pt(14.0)
        .pb(16.0)
        .child(
            text(td.summary.subject.clone())
                .font(serif(27.0, 500.0, 33.0))
                .color(th.ink)
                .wrap()
                .selectable(true)
                .selection_color(sel_c),
        )
        .child(el().h(8.0))
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(
                    rich(from_line, vec![Span::new(0, sender.len()).weight(600.0).color(th.ink)])
                        .font(sans(13.0, 400.0, 18.0))
                        .color(th.ink3)
                        .selectable(true)
                        .selection_color(sel_c),
                )
                .child(el().grow(1.0))
                .child(text(when).font(num(12.5, 400.0, 16.0)).color(th.ink3)),
        );

    if let Some(m) = last {
        if let Some(code) = &m.otp_code {
            let c1 = code.clone();
            let t1 = td.summary.id.clone();
            head = head.child(
                row().pt(10.0).child(
                    row()
                        .h(28.0)
                        .pl(10.0)
                        .pr(10.0)
                        .gap(8.0)
                        .radius(8.0)
                        .items_center()
                        .fill(aink.alpha(0.11))
                        .border(1.0, aink.alpha(0.28))
                        .hover_fill(aink.alpha(0.18))
                        .on_press_tx(move |st: &mut State, tx| {
                            tx.copy(c1.clone());
                            if let Some(c) = &st.client {
                                c.send(Cmd::MarkRead { thread_id: t1.clone(), read: true });
                            }
                            st.show_toast(format!("Copied {c1}"), 2.0);
                        })
                        .child(icon(ico!("copy"), 13.0, aink))
                        .child(text(code.clone()).font(mono(13.5, 600.0, 16.0)).color(th.ink))
                        .child(text("Copy code · Y").font(sans(12.0, 500.0, 15.0)).color(aink)),
                ),
            );
        }
        if let Some(ev) = &m.calendar_event {
            head = head.child(col().w_full().pt(12.0).child(view_calendar_card(ev, &m.id, aink, th, false)));
        }
        if !m.attachments.is_empty() {
            let mut chips = row().gap(8.0).pt(12.0).items_center().wrap();
            for (att_idx, att) in m.attachments.iter().enumerate() {
                let mid_ql = m.id.clone();
                let all_atts = m.attachments.clone();
                chips = chips.child(
                    chip(ico!("file-text"), &att.filename, &fmt_bytes(att.size_bytes), th)
                        .hover_fill(th.wash)
                        .on_press(move |st: &mut State| {
                            st.open_quicklook(mid_ql.clone(), all_atts.clone(), att_idx);
                        }),
                );
            }
            head = head.child(chips);
        }
    }

    let plate_el = if let Some(plate) = cached {
        plate_surface(s, "plate", &msg_id, plate, col_w, aink, th)
    } else {
        row()
            .w(col_w)
            .h(220.0)
            .items_center()
            .justify_center()
            .child(text("Rendering…").font(serif_i(15.0, 400.0, 20.0)).color(th.ink4))
    };

    let inner = col().w_full().items_center().pb(32.0).child(head).child(plate_el);
    let scroll_cell = s.reader_scroll.clone();

    let sh = sheet(app)
        .fill(sheet_bg)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(reader_bar(s, th, td, true))
        .child(
            inner
                .key("reader-scroll")
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |pos: ScrollPos| {
                    scroll_cell.set((pos.offset[1], pos.max[1]));
                })
                .grow(1.0)
                .min_h(0.0),
        )
        .child(docked_reply(s, th, td));

    row().grow(1.0).min_w(0.0).h_full().pt(GUT).pb(GUT).pr(GUT).child(sh)
}

pub fn view_compose(s: &State, th: Th) -> El {
    let acct = s.active_sending_account();
    let aink = acct.map(|a| acct_ink(a, th)).unwrap_or_else(|| all_ink(th));
    let send_name = acct.map(|a| a.label.clone()).unwrap_or_else(|| "Account".into());
    let send_addr = acct.map(|a| a.email.clone()).unwrap_or_default();
    let send_id = acct.map(|a| a.id.clone());
    let prose = serif(16.5, 400.0, 27.0);
    let box_w = (s.win_w - s.rail_width() - 80.0).clamp(460.0, 720.0);
    let dd_open = s.dropdown == Some(Dropdown::SendFrom);
    let draft = &s.compose_draft;

    let border_c = if draft.drop_hover { aink } else { aink.alpha(0.24) };
    let border_w = if draft.drop_hover { 2.0 } else { 1.0 };

    let mut pocket = col()
        .w(box_w)
        .radius(16.0)
        .border(border_w, border_c)
        .padding(6.0);
    if let Some(px) = s.pocket_tile(send_id.as_deref(), th.dark) {
        pocket = pocket.pixels_tile(px, [TILE_PT, TILE_PT]);
    }
    pocket = attach_drop_handlers(pocket, false);

    let compose_cc_bcc = row()
        .gap(2.0)
        .items_center()
        .child(
            row()
                .h(22.0)
                .px(6.0)
                .radius(5.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press_tx(|st: &mut State, tx| {
                    st.compose_draft.show_cc = !st.compose_draft.show_cc;
                    if st.compose_draft.show_cc {
                        tx.focus_when_shown("compose-cc", false);
                    }
                })
                .child(text("Cc").font(sans(11.5, 500.0, 14.0)).color(if draft.show_cc { aink } else { th.ink3 })),
        )
        .child(
            row()
                .h(22.0)
                .px(6.0)
                .radius(5.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press_tx(|st: &mut State, tx| {
                    st.compose_draft.show_bcc = !st.compose_draft.show_bcc;
                    if st.compose_draft.show_bcc {
                        tx.focus_when_shown("compose-bcc", false);
                    }
                })
                .child(text("Bcc").font(sans(11.5, 500.0, 14.0)).color(if draft.show_bcc { aink } else { th.ink3 })),
        );

    let mut card = col()
        .radius(11.0)
        .fill(th.sheet)
        .border(1.0, th.ink.alpha(0.08))
        .shadow(1.0, 3.0, th.shadow.alpha(if th.dark { 0.4 } else { 0.08 }))
        .child(recipient_field_row(
            s,
            RecipientTarget::ComposeTo,
            "To",
            52.0,
            16.0,
            "Name or email address",
            th,
            Some(compose_cc_bcc),
        ));

    if draft.show_cc || draft.cc.has_any() {
        card = card.child(el().mx(16.0).h(1.0).fill(th.line)).child(recipient_field_row(
            s,
            RecipientTarget::ComposeCc,
            "Cc",
            52.0,
            16.0,
            "Name or email address",
            th,
            None,
        ));
    }

    if draft.show_bcc || draft.bcc.has_any() {
        card = card.child(el().mx(16.0).h(1.0).fill(th.line)).child(recipient_field_row(
            s,
            RecipientTarget::ComposeBcc,
            "Bcc",
            52.0,
            16.0,
            "Name or email address",
            th,
            None,
        ));
    }

    card = card
        .child(el().mx(16.0).h(1.0).fill(th.line))
        .child(
            row()
                .h(40.0)
                .px(16.0)
                .gap(10.0)
                .items_center()
                .child(text("Subject").font(sans(12.5, 400.0, 16.0)).color(th.ink3).w(52.0))
                .child(
                    text_input(&s.compose_subject, sans(13.5, 500.0, 18.0))
                        .key("compose-subject")
                        .placeholder("Subject", th.ink3)
                        .color(th.ink)
                        .grow(1.0)
                        .on_edit(|st: &mut State| &mut st.compose_subject)
                        .on_focus_change(|st: &mut State, focused, _| {
                            if focused {
                                st.close_autocomplete();
                                st.recipient_profile_open = None;
                            }
                        })
                        .on_input_key(|st: &mut State, ev, tx| {
                            if ev.key == Key::Escape {
                                st.save_draft_if_nonempty(false);
                                st.close_autocomplete();
                                st.recipient_profile_open = None;
                                st.screen = Screen::Inbox;
                                tx.blur();
                                return true;
                            }
                            if ev.key == Key::Tab || ev.key == Key::Enter {
                                tx.focus("compose-body", false);
                                return true;
                            }
                            false
                        }),
                ),
        )
        .child(el().mx(16.0).h(1.0).fill(th.line));

    if draft.preview_open {
        card = card.child(preview_pane(draft, false, box_w, 340.0, th));
    } else {
        card = card.child(
            col().px(16.0).pt(14.0).pb(10.0).child(
                text_input(&draft.body, prose)
                    .key("compose-body")
                    .rich_style(rich_style(th, aink))
                    .placeholder("Write your message…  (drop files to attach · Ctrl L link)", th.ink3)
                    .color(th.ink)
                    .min_h(240.0)
                    .max_h(360.0)
                    .w(box_w - 44.0)
                    .on_edit(|st: &mut State| &mut st.compose_draft.body)
                    .on_input_paste(|st: &mut State, content, _| crate::state::handle_composer_paste(st, false, content))
                    .on_focus_change(|st: &mut State, focused, _| {
                        if focused {
                            st.close_autocomplete();
                            st.recipient_profile_open = None;
                        }
                    })
                    .on_input_key(|st: &mut State, ev, tx| {
                        if ev.key == Key::Escape {
                            if st.compose_draft.link_open {
                                st.compose_draft.link_open = false;
                            } else if st.compose_draft.schedule_open {
                                st.compose_draft.schedule_open = false;
                            } else {
                                st.save_draft_if_nonempty(false);
                                st.close_autocomplete();
                                st.recipient_profile_open = None;
                                st.screen = Screen::Inbox;
                                tx.blur();
                            }
                            return true;
                        }
                        if ev.mods.cmd && ev.mods.shift && ev.key == Key::Enter {
                            st.compose_draft.schedule_open = !st.compose_draft.schedule_open;
                            if st.compose_draft.schedule_open {
                                tx.focus_when_shown("compose-sched-input", false);
                            }
                            return true;
                        }
                        if ev.mods.cmd && ev.key == Key::Enter {
                            st.send_compose();
                            tx.blur();
                            return true;
                        }
                        handle_rich_editor_shortcut(st, false, ev, tx)
                    }),
            ),
        );
    }

    if let Some(sig) = signature_block(s, false, th).filter(|_| !draft.preview_open) {
        card = card.child(sig);
    }
    if draft.link_open {
        card = card.child(link_bar(draft, false, th, aink));
    }
    if draft.schedule_open {
        card = card.child(schedule_bar(draft, false, th, aink));
    }
    if draft.show_format && !draft.preview_open {
        card = card.child(format_strip(draft, false, th, aink));
    }
    if let Some(atts) = attachment_strip(draft, false, th) {
        card = card.child(atts);
    }
    card = card.child(composer_footer(draft, false, th, aink, |st: &mut State| st.send_compose()));

    pocket = pocket
        .child(
            row()
                .h(34.0)
                .px(10.0)
                .gap(8.0)
                .radius(8.0)
                .items_center()
                .motion(motion::SNAPPY)
                .fill(if dd_open { th.ink.alpha(if th.dark { 0.12 } else { 0.08 }) } else { Color::TRANSPARENT })
                .hover_fill(if dd_open { th.ink.alpha(if th.dark { 0.12 } else { 0.08 }) } else { th.wash })
                .on_press(|st: &mut State| {
                    if st.dropdown == Some(Dropdown::SendFrom) {
                        st.dropdown = None;
                    } else {
                        st.open_dropdown(Dropdown::SendFrom);
                    }
                })
                .child(text("Sending from").font(sans(12.0, 450.0, 16.0)).color(if th.dark { th.ink } else { th.ink2 }))
                .child(text(send_name).font(sans(12.5, 600.0, 16.0)).color(th.ink))
                .child(icon(ico!("caret-down"), 11.0, th.ink2))
                .child(el().grow(1.0))
                .child(
                    text(if draft.drop_hover { "Drop files to attach".into() } else { send_addr })
                        .font(sans(12.0, if draft.drop_hover { 600.0 } else { 400.0 }, 16.0))
                        .color(if draft.drop_hover { aink } else if th.dark { th.ink } else { th.ink2 }),
                ),
        )
        .child(card);

    let sh = sheet(th)
        .grow(1.0)
        .h_full()
        .child(
            row()
                .h(48.0)
                .px(12.0)
                .items_center()
                .gap(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], th.line)
                .on_press_tx(|st: &mut State, tx| {
                    st.save_draft_if_nonempty(false);
                    st.close_autocomplete();
                    st.recipient_profile_open = None;
                    st.screen = Screen::Inbox;
                    tx.blur();
                })
                .child(icon_btn(ico!("arrow-left"), th))
                .child(text("New message").font(sans(13.0, 500.0, 16.0)).color(th.ink2)),
        )
        .child(
            col()
                .grow(1.0)
                .items_center()
                .pt(24.0)
                .pb(24.0)
                .child(pocket)
                .scroll(ScrollSpec::default())
                .min_h(0.0),
        );

    row().grow(1.0).min_w(0.0).h_full().pt(GUT).pb(GUT).pr(GUT).child(sh)
}

fn chip(svg: &str, name: &str, note: &str, th: Th) -> El {
    row()
        .h(30.0)
        .pl(9.0)
        .pr(11.0)
        .gap(8.0)
        .radius(8.0)
        .items_center()
        .fill(th.sheet)
        .border(1.0, th.edge)
        .shadow(1.0, 2.0, th.shadow.alpha(if th.dark { 0.3 } else { 0.05 }))
        .child(icon(svg, 15.0, th.ink2))
        .child(text(name.to_string()).font(sans(12.5, 500.0, 16.0)).color(th.ink))
        .child(text(note.to_string()).font(sans(12.0, 400.0, 16.0)).color(th.ink3))
}
