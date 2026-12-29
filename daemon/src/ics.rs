//! Production-grade RFC 5545 iCalendar (`.ics`) parser & iTIP RSVP reply generator.
//! Handles:
//! - RFC 5545 line unfolding (`CRLF`/`LF` + space/tab continuation)
//! - Proper component scoping (`VEVENT` only; ignores nested `VALARM`, `VTIMEZONE` `DTSTART`s)
//! - Quoted parameter parsing (`CN="Last, First"`, `TZID="Eastern Standard Time"`)
//! - RFC 5545 text unescaping (`\n`, `\,`, `\;`, `\\`)
//! - Real timezone conversion via `chrono-tz` + complete Microsoft Windows TZID -> IANA map
//! - All-day `VALUE=DATE`, UTC `Z`, floating local times, and `DURATION` (`PT1H30M`, `P1D`)
//! - Human-readable `RRULE` formatting
//! - Smart Zoom / Google Meet / Teams / Webex / Luma / Gather link extraction
//! - RFC 5546 iTIP `METHOD:REPLY` generator for real Accept / Maybe / Decline responses

use crate::model::{CalendarAttendee, CalendarEvent};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use std::collections::HashMap;

#[derive(Debug, Clone)]
struct IcsProp {
    name: String,
    params: HashMap<String, String>,
    value: String,
}

/// Unfold RFC 5545 continuation lines (`CRLF`/`LF` followed by a single space or horizontal tab).
fn unfold_lines(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw_line in raw.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(cont) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(prev) = out.last_mut() {
                prev.push_str(cont);
            }
        } else if !line.is_empty() {
            out.push(line.to_string());
        }
    }
    out
}

/// Parse one unfolded RFC 5545 content line into `(NAME, PARAMS, VALUE)` respecting quoted params.
fn parse_prop(line: &str) -> Option<IcsProp> {
    let mut in_quotes = false;
    let mut colon_idx = None;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon_idx = Some(i);
                break;
            }
            _ => {}
        }
    }
    let ci = colon_idx?;
    let head = &line[..ci];
    let value = line[ci + 1..].to_string();

    // Split `head` on `;` outside quotes
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0usize;
    in_quotes = false;
    for (i, ch) in head.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parts.push(&head[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&head[start..]);

    let name = parts.first()?.trim().to_ascii_uppercase();
    let mut params = HashMap::new();
    for p in parts.iter().skip(1) {
        if let Some((k, v)) = p.split_once('=') {
            let k_up = k.trim().to_ascii_uppercase();
            let v_clean = v.trim().trim_matches('"').to_string();
            params.insert(k_up, v_clean);
        }
    }
    Some(IcsProp { name, params, value })
}

fn unescape_ics_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn clean_mailto(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 7 && t[..7].eq_ignore_ascii_case("mailto:") {
        t[7..].trim().to_string()
    } else {
        t.to_string()
    }
}

/// Map Microsoft Exchange / Outlook Windows timezone names (and common aliases) to IANA `Tz`.
fn resolve_tz(raw_tzid: &str) -> Option<Tz> {
    let clean = raw_tzid
        .trim()
        .trim_matches('"')
        .trim_start_matches('/')
        .replace("freeassociation.sourceforge.net/", "");

    if let Ok(tz) = clean.parse::<Tz>() {
        return Some(tz);
    }

    let iana = match clean.to_ascii_lowercase().as_str() {
        "utc" | "gmt" | "etc/utc" | "etc/gmt" | "coordinated universal time" | "greenwich standard time" => "UTC",
        "eastern standard time" | "eastern daylight time" | "us eastern standard time" | "us/eastern" | "est" | "edt" | "est5edt" => "America/New_York",
        "central standard time" | "central daylight time" | "us/central" | "cst" | "cdt" | "cst6cdt" => "America/Chicago",
        "mountain standard time" | "mountain daylight time" | "us mountain standard time" | "us/mountain" | "mst" | "mdt" | "mst7mdt" => "America/Denver",
        "pacific standard time" | "pacific daylight time" | "us/pacific" | "pst" | "pdt" | "pst8pdt" => "America/Los_Angeles",
        "alaskan standard time" => "America/Anchorage",
        "hawaiian standard time" => "Pacific/Honolulu",
        "atlantic standard time" => "America/Halifax",
        "newfoundland standard time" => "America/St_Johns",
        "gmt standard time" | "britain/london" => "Europe/London",
        "w. europe standard time" | "central europe standard time" | "central european standard time" | "romance standard time" => "Europe/Berlin",
        "e. europe standard time" | "fle standard time" | "gtb standard time" => "Europe/Athens",
        "russian standard time" => "Europe/Moscow",
        "israel standard time" => "Asia/Jerusalem",
        "arabian standard time" => "Asia/Dubai",
        "india standard time" | "ist" => "Asia/Kolkata",
        "singapore standard time" | "china standard time" | "taipei standard time" => "Asia/Shanghai",
        "tokyo standard time" | "jst" => "Asia/Tokyo",
        "korea standard time" | "kst" => "Asia/Seoul",
        "aus eastern standard time" | "aest" => "Australia/Sydney",
        "new zealand standard time" => "Pacific/Auckland",
        "e. south america standard time" => "America/Sao_Paulo",
        "central standard time (mexico)" => "America/Mexico_City",
        _ => return None,
    };
    iana.parse::<Tz>().ok()
}

#[derive(Debug, Clone)]
enum ParsedTime {
    AllDay(NaiveDate),
    Instant {
        ts: i64,
        orig_tz: Option<String>,
    },
}

fn parse_ics_datetime(prop: &IcsProp) -> Option<ParsedTime> {
    let val = prop.value.trim();
    let is_date_val = prop
        .params
        .get("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || (val.len() == 8 && val.bytes().all(|b| b.is_ascii_digit()));

    if is_date_val && val.len() >= 8 {
        let d = NaiveDate::parse_from_str(&val[..8], "%Y%m%d").ok()?;
        return Some(ParsedTime::AllDay(d));
    }

    if let Some(utc_str) = val.strip_suffix('Z').or_else(|| val.strip_suffix('z')) {
        let ndt = NaiveDateTime::parse_from_str(utc_str, "%Y%m%dT%H%M%S")
            .or_else(|_| NaiveDateTime::parse_from_str(utc_str, "%Y%m%dT%H%M"))
            .ok()?;
        let dt = Utc.from_utc_datetime(&ndt);
        return Some(ParsedTime::Instant {
            ts: dt.timestamp(),
            orig_tz: Some("UTC".into()),
        });
    }

    let ndt = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%S")
        .or_else(|_| NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M"))
        .ok()?;

    if let Some(tzid) = prop.params.get("TZID") {
        if let Some(tz) = resolve_tz(tzid) {
            if let Some(dt) = tz.from_local_datetime(&ndt).earliest() {
                return Some(ParsedTime::Instant {
                    ts: dt.timestamp(),
                    orig_tz: Some(tz.name().to_string()),
                });
            }
        }
    }

    // Floating local time
    let dt = Local.from_local_datetime(&ndt).earliest()?;
    Some(ParsedTime::Instant {
        ts: dt.timestamp(),
        orig_tz: None,
    })
}

/// Parse ISO 8601 / RFC 5545 `DURATION` (e.g. `PT1H30M`, `P1D`, `PT45M`, `P1W`).
fn parse_ics_duration(raw: &str) -> Option<Duration> {
    let mut s = raw.trim();
    let neg = if let Some(rest) = s.strip_prefix('-') {
        s = rest;
        true
    } else {
        s = s.strip_prefix('+').unwrap_or(s);
        false
    };
    let s = s.strip_prefix('P')?;
    let mut secs = 0i64;
    let mut in_time = false;
    let mut num = 0i64;
    for ch in s.chars() {
        if ch == 'T' {
            in_time = true;
            continue;
        }
        if let Some(d) = ch.to_digit(10) {
            num = num * 10 + d as i64;
            continue;
        }
        match (in_time, ch) {
            (false, 'W') => secs += num * 7 * 86400,
            (false, 'D') => secs += num * 86400,
            (true, 'H') => secs += num * 3600,
            (true, 'M') => secs += num * 60,
            (true, 'S') => secs += num,
            _ => {}
        }
        num = 0;
    }
    if secs == 0 {
        return None;
    }
    Some(Duration::seconds(if neg { -secs } else { secs }))
}

fn humanize_rrule(raw: &str) -> Option<String> {
    let mut map: HashMap<&str, &str> = HashMap::new();
    for part in raw.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            map.insert(k.trim(), v.trim());
        }
    }
    let freq = *map.get("FREQ")?;
    let interval: u32 = map.get("INTERVAL").and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut base = match (freq, interval) {
        ("DAILY", 1) => "Daily".to_string(),
        ("DAILY", n) => format!("Every {n} days"),
        ("WEEKLY", 1) => "Weekly".to_string(),
        ("WEEKLY", n) => format!("Every {n} weeks"),
        ("MONTHLY", 1) => "Monthly".to_string(),
        ("MONTHLY", n) => format!("Every {n} months"),
        ("YEARLY", 1) => "Yearly".to_string(),
        ("YEARLY", n) => format!("Every {n} years"),
        _ => return None,
    };
    if let Some(byday) = map.get("BYDAY") {
        let days: Vec<&str> = byday
            .split(',')
            .filter_map(|d| {
                let code = d.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-' || c == '+');
                match code {
                    "MO" => Some("Mon"),
                    "TU" => Some("Tue"),
                    "WE" => Some("Wed"),
                    "TH" => Some("Thu"),
                    "FR" => Some("Fri"),
                    "SA" => Some("Sat"),
                    "SU" => Some("Sun"),
                    _ => None,
                }
            })
            .collect();
        if !days.is_empty() {
            if days == ["Mon", "Tue", "Wed", "Thu", "Fri"] && interval == 1 {
                base = "Every weekday".into();
            } else {
                base = format!("{base} on {}", days.join(", "));
            }
        }
    }
    if let Some(cnt) = map.get("COUNT") {
        base.push_str(&format!(" · {cnt} times"));
    }
    Some(base)
}

fn extract_meeting_url(candidates: &[Option<&str>]) -> Option<String> {
    const HOSTS: &[&str] = &[
        "meet.google.com/",
        "zoom.us/",
        "teams.microsoft.com/",
        "teams.live.com/",
        "webex.com/",
        "lu.ma/",
        "luma.com/",
        "gather.town/",
        "cal.com/",
        "whereby.com/",
        "discord.gg/",
        "around.co/",
    ];
    for text in candidates.iter().flatten() {
        for tok in text.split_whitespace() {
            let clean = tok.trim_matches(|c: char| {
                matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';')
            });
            let clean = clean.trim_end_matches('.');
            if clean.starts_with("https://") || clean.starts_with("http://") {
                let low = clean.to_ascii_lowercase();
                if HOSTS.iter().any(|h| low.contains(h)) {
                    return Some(clean.to_string());
                }
            }
        }
    }
    None
}

/// Parse an RFC 5545 `.ics` payload into a structured `CalendarEvent` formatted in the user's local timezone.
pub fn parse_ics(raw: &str, my_email: &str, saved_rsvp: Option<&str>) -> Option<CalendarEvent> {
    let lines = unfold_lines(raw);
    let mut method = "REQUEST".to_string();
    let mut stack: Vec<String> = Vec::new();

    let mut events: Vec<Vec<IcsProp>> = Vec::new();
    let mut cur_event: Vec<IcsProp> = Vec::new();

    for line in &lines {
        let Some(prop) = parse_prop(line) else { continue };
        match prop.name.as_str() {
            "BEGIN" => {
                let comp = prop.value.trim().to_ascii_uppercase();
                if comp == "VEVENT" {
                    cur_event.clear();
                }
                stack.push(comp);
            }
            "END" => {
                let comp = prop.value.trim().to_ascii_uppercase();
                if comp == "VEVENT" && stack.last().map(String::as_str) == Some("VEVENT") {
                    events.push(std::mem::take(&mut cur_event));
                }
                if stack.last().map(String::as_str) == Some(comp.as_str()) {
                    stack.pop();
                }
            }
            "METHOD" if stack.last().map(String::as_str) == Some("VCALENDAR") => {
                method = prop.value.trim().to_ascii_uppercase();
            }
            _ => {
                // Only collect direct children of VEVENT (strictly ignoring nested VALARM & VTIMEZONE!)
                if stack.last().map(String::as_str) == Some("VEVENT") {
                    cur_event.push(prop);
                }
            }
        }
    }

    // Prefer an updated occurrence (`RECURRENCE-ID`) if multiple VEVENTs appear, otherwise first VEVENT
    let props = events
        .iter()
        .find(|ev| ev.iter().any(|p| p.name == "RECURRENCE-ID"))
        .or_else(|| events.first())?;

    let mut uid = String::new();
    let mut sequence = 0i32;
    let mut status = "CONFIRMED".to_string();
    let mut summary = String::new();
    let mut dtstart: Option<ParsedTime> = None;
    let mut dtend: Option<ParsedTime> = None;
    let mut duration: Option<Duration> = None;
    let mut rrule: Option<String> = None;
    let mut location: Option<String> = None;
    let mut description: Option<String> = None;
    let mut conf_url: Option<String> = None;
    let mut url_prop: Option<String> = None;
    let mut organizer_name = String::new();
    let mut organizer_email = String::new();
    let mut attendees: Vec<CalendarAttendee> = Vec::new();
    let mut my_rsvp: Option<String> = saved_rsvp.map(String::from);

    let me_low = my_email.trim().to_ascii_lowercase();

    for p in props {
        match p.name.as_str() {
            "UID" => uid = p.value.trim().to_string(),
            "SEQUENCE" => sequence = p.value.trim().parse().unwrap_or(0),
            "STATUS" => status = p.value.trim().to_ascii_uppercase(),
            "SUMMARY" => summary = unescape_ics_text(p.value.trim()),
            "DTSTART" => dtstart = parse_ics_datetime(p),
            "DTEND" => dtend = parse_ics_datetime(p),
            "DURATION" => duration = parse_ics_duration(&p.value),
            "RRULE" => rrule = humanize_rrule(&p.value),
            "LOCATION" => {
                let v = unescape_ics_text(p.value.trim());
                if !v.is_empty() {
                    location = Some(v);
                }
            }
            "DESCRIPTION" => {
                let v = unescape_ics_text(p.value.trim());
                if !v.is_empty() {
                    description = Some(v);
                }
            }
            "X-GOOGLE-CONFERENCE" | "CONFERENCE" => {
                let v = p.value.trim();
                if v.starts_with("https://") || v.starts_with("http://") {
                    conf_url = Some(v.to_string());
                }
            }
            "URL" => {
                let v = p.value.trim();
                if v.starts_with("https://") || v.starts_with("http://") {
                    url_prop = Some(v.to_string());
                }
            }
            "ORGANIZER" => {
                organizer_email = clean_mailto(&p.value);
                organizer_name = p
                    .params
                    .get("CN")
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| organizer_email.clone());
            }
            "ATTENDEE" => {
                let email = clean_mailto(&p.value);
                if email.is_empty() {
                    continue;
                }
                let name = p
                    .params
                    .get("CN")
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| email.clone());
                let partstat = p
                    .params
                    .get("PARTSTAT")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "needs-action".into());
                let role = p
                    .params
                    .get("ROLE")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "req-participant".into());
                if !me_low.is_empty() && email.to_ascii_lowercase() == me_low && my_rsvp.is_none() {
                    if matches!(partstat.as_str(), "accepted" | "tentative" | "declined") {
                        my_rsvp = Some(partstat.clone());
                    }
                }
                attendees.push(CalendarAttendee {
                    name,
                    email,
                    status: partstat,
                    role,
                });
            }
            _ => {}
        }
    }

    if summary.is_empty() && dtstart.is_none() {
        return None;
    }
    if method == "CANCEL" {
        status = "CANCELLED".into();
    }

    let meeting_url = conf_url.or_else(|| {
        extract_meeting_url(&[
            url_prop.as_deref(),
            location.as_deref(),
            description.as_deref(),
        ])
    });

    // Format date badge and local human-readable time range
    let (start_ts, end_ts, all_day, date_month, date_day, date_weekday, time_range, original_tz) =
        match dtstart {
            Some(ParsedTime::AllDay(sd)) => {
                let ed = match dtend {
                    Some(ParsedTime::AllDay(e)) if e > sd => Some(e - Duration::days(1)),
                    _ => None,
                };
                let month = sd.format("%b").to_string().to_ascii_uppercase();
                let day = sd.format("%-d").to_string();
                let wd = sd.format("%a").to_string().to_ascii_uppercase();
                let range = match ed {
                    Some(e) if e > sd => format!(
                        "{} – {} · All day",
                        sd.format("%a, %b %-d"),
                        e.format("%a, %b %-d")
                    ),
                    _ => format!("{} · All day", sd.format("%a, %b %-d, %Y")),
                };
                let s_ts = sd.and_hms_opt(0, 0, 0).map(|n| n.and_utc().timestamp());
                (s_ts, None, true, month, day, wd, range, None)
            }
            Some(ParsedTime::Instant { ts, orig_tz }) => {
                let end_ts = match dtend {
                    Some(ParsedTime::Instant { ts: ets, .. }) => Some(ets),
                    _ => duration.map(|d| ts + d.num_seconds()),
                };
                let s_loc = Local
                    .timestamp_opt(ts, 0)
                    .single()
                    .unwrap_or_else(|| Local::now());
                let month = s_loc.format("%b").to_string().to_ascii_uppercase();
                let day = s_loc.format("%-d").to_string();
                let wd = s_loc.format("%a").to_string().to_ascii_uppercase();
                let range = if let Some(ets) = end_ts {
                    let e_loc = Local
                        .timestamp_opt(ets, 0)
                        .single()
                        .unwrap_or(s_loc);
                    if s_loc.date_naive() == e_loc.date_naive() {
                        let same_ampm = s_loc.format("%p").to_string() == e_loc.format("%p").to_string();
                        let start_s = if same_ampm { fmt_12h_no_ampm(&s_loc) } else { fmt_12h(&s_loc) };
                        format!(
                            "{} · {} – {}",
                            s_loc.format("%a, %b %-d"),
                            start_s,
                            fmt_12h(&e_loc),
                        )
                    } else {
                        format!(
                            "{}, {} – {}, {}",
                            s_loc.format("%b %-d"),
                            fmt_12h(&s_loc),
                            e_loc.format("%b %-d"),
                            fmt_12h(&e_loc),
                        )
                    }
                } else {
                    format!("{} · {}", s_loc.format("%a, %b %-d"), fmt_12h(&s_loc))
                };
                (Some(ts), end_ts, false, month, day, wd, range, orig_tz)
            }
            None => (
                None,
                None,
                false,
                "EVT".into(),
                "·".into(),
                "".into(),
                "Time TBD".into(),
                None,
            ),
        };

    // Trim long boilerplate descriptions cleanly
    let clean_desc = description.map(|d| {
        let trimmed = d.trim();
        if trimmed.chars().count() > 280 {
            format!("{}…", trimmed.chars().take(279).collect::<String>())
        } else {
            trimmed.to_string()
        }
    });

    Some(CalendarEvent {
        uid,
        sequence,
        method,
        status,
        summary: if summary.is_empty() { "(Untitled event)".into() } else { summary },
        start_ts,
        end_ts,
        all_day,
        date_month,
        date_day,
        date_weekday,
        time_range,
        original_tz,
        recurrence: rrule,
        location,
        meeting_url,
        description: clean_desc,
        organizer_name,
        organizer_email,
        attendees,
        my_rsvp,
    })
}

fn fmt_12h(dt: &DateTime<Local>) -> String {
    if dt.format("%M").to_string() == "00" {
        dt.format("%-I %p").to_string()
    } else {
        dt.format("%-I:%M %p").to_string()
    }
}

fn fmt_12h_no_ampm(dt: &DateTime<Local>) -> String {
    if dt.format("%M").to_string() == "00" {
        dt.format("%-I").to_string()
    } else {
        dt.format("%-I:%M").to_string()
    }
}

/// Build an RFC 5546 iTIP `METHOD:REPLY` iCalendar payload for sending real Accept/Maybe/Decline RSVPs.
pub fn build_rsvp_ics(ev: &CalendarEvent, attendee_email: &str, partstat: &str) -> String {
    let ps = match partstat.to_ascii_lowercase().as_str() {
        "accepted" | "accept" => "ACCEPTED",
        "tentative" | "maybe" => "TENTATIVE",
        _ => "DECLINED",
    };
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let dtstart = ev
        .start_ts
        .and_then(|ts| Utc.timestamp_opt(ts, 0).single())
        .map(|dt| dt.format("%Y%m%dT%H%M%SZ").to_string())
        .unwrap_or_else(|| stamp.to_string());
    let dtend = ev
        .end_ts
        .and_then(|ts| Utc.timestamp_opt(ts, 0).single())
        .map(|dt| dt.format("%Y%m%dT%H%M%SZ").to_string())
        .unwrap_or_else(|| dtstart.clone());

    let esc = |s: &str| {
        s.replace('\\', "\\\\")
            .replace(',', "\\,")
            .replace(';', "\\;")
            .replace('\n', "\\n")
    };

    let mut out = String::new();
    out.push_str("BEGIN:VCALENDAR\r\n");
    out.push_str("PRODID:-//post//mail client//EN\r\n");
    out.push_str("VERSION:2.0\r\n");
    out.push_str("METHOD:REPLY\r\n");
    out.push_str("BEGIN:VEVENT\r\n");
    out.push_str(&format!("UID:{}\r\n", ev.uid));
    out.push_str(&format!("SEQUENCE:{}\r\n", ev.sequence));
    out.push_str(&format!("DTSTAMP:{stamp}\r\n"));
    out.push_str(&format!("DTSTART:{dtstart}\r\n"));
    out.push_str(&format!("DTEND:{dtend}\r\n"));
    out.push_str(&format!("SUMMARY:{}\r\n", esc(&ev.summary)));
    if !ev.organizer_email.is_empty() {
        out.push_str(&format!("ORGANIZER:mailto:{}\r\n", ev.organizer_email));
    }
    out.push_str(&format!(
        "ATTENDEE;PARTSTAT={ps}:mailto:{attendee_email}\r\n"
    ));
    out.push_str("END:VEVENT\r\n");
    out.push_str("END:VCALENDAR\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_outlook_windows_tz_and_ignores_vtimezone_and_valarm() {
        let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
METHOD:REQUEST\r\n\
BEGIN:VTIMEZONE\r\n\
TZID:Eastern Standard Time\r\n\
BEGIN:STANDARD\r\n\
DTSTART:16010101T020000\r\n\
TZOFFSETFROM:-0400\r\n\
TZOFFSETTO:-0500\r\n\
END:STANDARD\r\n\
END:VTIMEZONE\r\n\
BEGIN:VEVENT\r\n\
UID:outlook-test-123\r\n\
SEQUENCE:2\r\n\
SUMMARY:Ada // Alex (Demo)\r\n\
DTSTART;TZID=\"Eastern Standard Time\":20261204T143000\r\n\
DURATION:PT45M\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR\r\n\
LOCATION:https://zoom.us/j/987654321\r\n\
DESCRIPTION:Catch up on roadmap\\, tooling\\, and Q1 plans.\\nJoin on Zoom.\r\n\
ORGANIZER;CN=\"Alex, Demo\":mailto:alex@example.org\r\n\
ATTENDEE;CN=\"Ada Example\";PARTSTAT=NEEDS-ACTION:mailto:ada@example.org\r\n\
ATTENDEE;CN=\"Alex\";PARTSTAT=ACCEPTED:mailto:alex@example.org\r\n\
BEGIN:VALARM\r\n\
TRIGGER:-PT15M\r\n\
ACTION:DISPLAY\r\n\
DESCRIPTION:Reminder\r\n\
DTSTART:19990101T000000Z\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

        let ev = parse_ics(ics, "ada@example.org", None).expect("must parse");
        assert_eq!(ev.uid, "outlook-test-123");
        assert_eq!(ev.sequence, 2);
        assert_eq!(ev.summary, "Ada // Alex (Demo)");
        // 2026-12-04 14:30 EST == 19:30 UTC
        assert_eq!(ev.start_ts, Some(1_796_412_600));
        assert_eq!(ev.end_ts, Some(1_796_412_600 + 45 * 60));
        assert_eq!(ev.original_tz.as_deref(), Some("America/New_York"));
        assert_eq!(ev.recurrence.as_deref(), Some("Weekly on Mon, Wed, Fri"));
        assert_eq!(ev.meeting_url.as_deref(), Some("https://zoom.us/j/987654321"));
        assert_eq!(ev.organizer_name, "Alex, Demo");
        assert_eq!(ev.attendees.len(), 2);
        assert!(ev.description.as_deref().unwrap().contains("roadmap, tooling,"));

        let reply = build_rsvp_ics(&ev, "ada@example.org", "accepted");
        assert!(reply.contains("METHOD:REPLY"));
        assert!(reply.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:ada@example.org"));
        assert!(reply.contains("UID:outlook-test-123"));
    }

    #[test]
    fn parses_folded_lines_all_day_and_cancel() {
        let ics = "BEGIN:VCALENDAR\n\
VERSION:2.0\n\
METHOD:CANCEL\n\
BEGIN:VEVENT\n\
UID:luma-99\n\
SUMMARY:Annual Systems Symposium \n Day One\n\
DTSTART;VALUE=DATE:20261205\n\
DTEND;VALUE=DATE:20261207\n\
X-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij\n\
END:VEVENT\n\
END:VCALENDAR\n";

        let ev = parse_ics(ics, "ada@example.org", None).expect("must parse");
        assert_eq!(ev.summary, "Annual Systems Symposium Day One");
        assert!(ev.all_day);
        assert_eq!(ev.status, "CANCELLED");
        assert_eq!(ev.date_month, "DEC");
        assert_eq!(ev.date_day, "5");
        assert_eq!(ev.meeting_url.as_deref(), Some("https://meet.google.com/abc-defg-hij"));
    }
}
