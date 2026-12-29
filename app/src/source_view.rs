//! A message as the server holds it: headers, then the raw body. Reached with Shift+S, the
//! message menu or the command bar; out of the way otherwise.

use crate::state::State;
use crate::theme::{Th, fmt_bytes, hint, mono, sans, serif_i};
use rune::tok::motion;
use rune::{El, Key, KeyEvent, ScrollSpec, Span, Tx, col, el, rich, row, text};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct Source {
    pub headers: String,
    pub body: String,
    pub size_bytes: usize,
    pub truncated: bool,
    pub auth: Option<String>,
}

pub struct SourceView {
    pub msg_id: String,
    /// Who and when, for the heading.
    pub what: String,
    pub source: Option<Result<Source, String>>,
    pub scroll_y: f32,
}

/// Keys while the source is open: Esc or Shift+S closes, Y copies all of it, the usual keys scroll.
pub fn source_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(v) = &mut s.source_view else { return false };
    let step = |v: &mut SourceView, d: f32, tx: &mut Tx| {
        v.scroll_y = (v.scroll_y + d).max(0.0);
        tx.scroll_to_with("source-scroll", 0.0, v.scroll_y, motion::SNAPPY);
    };
    match &ev.key {
        Key::Escape => s.source_view = None,
        Key::Down => step(v, 120.0, tx),
        Key::Up => step(v, -120.0, tx),
        Key::PageDown => step(v, 520.0, tx),
        Key::PageUp => step(v, -520.0, tx),
        Key::Home => step(v, -1.0e9, tx),
        Key::Text(t) if !ev.mods.cmd => match t.as_str() {
            "j" => step(v, 120.0, tx),
            "k" => step(v, -120.0, tx),
            " " => step(v, if ev.mods.shift { -520.0 } else { 520.0 }, tx),
            "g" => step(v, -1.0e9, tx),
            "S" | "q" => s.source_view = None,
            "y" => {
                if let Some(Ok(src)) = &v.source {
                    tx.copy(format!("{}\n\n{}", src.headers, src.body));
                    s.show_toast("Copied the source", 1.6);
                }
            }
            _ => {}
        },
        // Ctrl+C and friends still reach the selected text.
        _ => return false,
    }
    true
}

pub fn view_source(s: &State, th: Th) -> Option<El> {
    let v = s.source_view.as_ref()?;
    let w = (s.win_w - 72.0).clamp(520.0, 1040.0);
    let h = (s.win_h - 64.0).clamp(420.0, 860.0);
    let (x, y) = (((s.win_w - w) * 0.5).max(16.0), ((s.win_h - h) * 0.5).max(16.0));
    let sel_c = th.ink.alpha(if th.dark { 0.30 } else { 0.18 });
    let code = mono(12.0, 400.0, 18.0);

    let size = match &v.source {
        Some(Ok(src)) => format!(" · {}", fmt_bytes(src.size_bytes as i64).to_lowercase()),
        _ => String::new(),
    };
    let head = row()
        .h(46.0)
        .px(20.0)
        .gap(10.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], th.line)
        .child(text("Source").font(sans(13.0, 600.0, 16.0)).color(th.ink))
        .child(text(format!("{}{size}", v.what)).font(serif_i(13.0, 400.0, 18.0)).color(th.ink3).grow(1.0).truncate())
        .child(hint("Y", "copy all", th))
        .child(hint("Esc", "close", th));

    let body = match &v.source {
        None => col().grow(1.0).items_center().justify_center().child(
            text("fetching the source…").font(serif_i(14.5, 400.0, 20.0)).color(th.ink3),
        ),
        Some(Err(e)) => col().grow(1.0).items_center().justify_center().px(40.0).child(
            text(format!("could not fetch the source: {e}")).font(serif_i(14.5, 400.0, 20.0)).color(th.ink2).wrap(),
        ),
        Some(Ok(src)) => {
            // Header names one step darker than their values.
            let mut spans = Vec::new();
            let mut at = 0;
            for line in src.headers.split('\n') {
                if !line.starts_with([' ', '\t']) {
                    if let Some(colon) = line.find(':') {
                        spans.push(Span::new(at, at + colon + 1).color(th.ink2));
                    }
                }
                at += line.len() + 1;
            }
            let mut page = col().w_full().px(24.0).py(16.0);
            if let Some(a) = &src.auth {
                page = page.child(text(a.clone()).font(sans(12.5, 400.0, 18.0)).color(th.ink2).pb(12.0));
            }
            page = page
                .child(
                    rich(src.headers.clone(), spans)
                        .key("source-headers")
                        .font(code)
                        .color(th.ink3)
                        .wrap()
                        .selectable(true)
                        .selection_color(sel_c),
                )
                .child(el().w_full().h(1.0).my(12.0).fill(th.line))
                .child(
                    text(src.body.clone())
                        .key("source-body")
                        .font(code)
                        .color(th.ink3)
                        .wrap()
                        .selectable(true)
                        .selection_color(sel_c),
                );
            if src.truncated {
                page = page.child(
                    text(format!(
                        "showing the first 512 kb of {}",
                        fmt_bytes(src.size_bytes as i64).to_lowercase()
                    ))
                    .font(serif_i(13.0, 400.0, 18.0))
                    .color(th.ink3)
                    .pt(12.0),
                );
            }
            page.key("source-scroll").scroll(ScrollSpec::default()).grow(1.0).min_h(0.0)
        }
    };

    Some(
        el().absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(th.shadow.alpha(if th.dark { 0.55 } else { 0.22 }))
            .on_press(|st: &mut State| st.source_view = None)
            .child(
                col()
                    .absolute(x, y)
                    .size(w, h)
                    .radius(12.0)
                    .fill(th.sheet)
                    .border(1.0, th.edge)
                    .shadow(10.0, 40.0, th.shadow.alpha(if th.dark { 0.6 } else { 0.2 }))
                    .on_press(|_: &mut State| {})
                    .child(head)
                    .child(body),
            ),
    )
}
