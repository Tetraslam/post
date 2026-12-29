//! Pure-Rust HTML email renderer powered by Blitz (Stylo + Taffy + Parley + Vello CPU)
//! with an async cached `EmailNetProvider`, full character-accurate text/link/image layout
//! extraction for native selection & image copy/save, and composer preview rendering.

use crate::model::{PlateImage, PlateLayout, PlateLink, PlateTextLine};
use anyrender::{AntiAliasing, PaintScene as _, render_to_buffer};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use blitz_dom::{BaseDocument, CopyStyleGetters, DocumentConfig, NodeId, util::Color as BlitzColor};
use blitz_html::HtmlDocument;
use blitz_paint::paint_scene;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct RenderedPlate {
    pub width_px: u32,
    pub height_px: u32,
    pub logical_w: f32,
    pub logical_h: f32,
    pub bg_hex: String,
    pub rgba: Vec<u8>,
    pub layout: PlateLayout,
}

/// Shared remote asset cache across all rendered emails so logos & icons fetch once ever.
#[derive(Clone, Default)]
pub struct AssetCache {
    map: Arc<Mutex<HashMap<String, Option<Bytes>>>>,
}

impl AssetCache {
    pub fn get(&self, url: &str) -> Option<Option<Bytes>> {
        self.map.lock().ok()?.get(url).cloned()
    }
    pub fn insert(&self, url: String, val: Option<Bytes>) {
        if let Ok(mut g) = self.map.lock() {
            if g.len() > 400 {
                g.clear();
            }
            g.insert(url, val);
        }
    }
}

struct EmailNetProvider {
    http: Option<(reqwest::Client, tokio::runtime::Handle)>,
    cache: AssetCache,
    pending: Arc<AtomicUsize>,
}

impl EmailNetProvider {
    fn new(http: Option<(reqwest::Client, tokio::runtime::Handle)>, cache: AssetCache) -> Self {
        Self {
            http,
            cache,
            pending: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn pending_count(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }
}

impl NetProvider for EmailNetProvider {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url_str = request.url.to_string();

        if request.url.scheme().eq_ignore_ascii_case("data") {
            if let Some(bytes) = decode_data_url(&url_str) {
                handler.bytes(url_str, bytes);
            } else {
                handler.error(url_str, "invalid data url".into());
            }
            return;
        }

        if !matches!(request.url.scheme(), "http" | "https") {
            handler.error(url_str, "unsupported scheme".into());
            return;
        }

        let low = url_str.to_ascii_lowercase();
        if low.contains("/track/open")
            || low.contains("/wf/open?")
            || low.contains("open.gif")
            || low.contains("pixel.gif")
            || low.contains("list-manage.com/track")
        {
            handler.error(url_str, "tracker skipped".into());
            return;
        }

        if let Some(cached) = self.cache.get(&url_str) {
            match cached {
                Some(b) => handler.bytes(url_str, b),
                None => handler.error(url_str, "cached failure".into()),
            }
            return;
        }

        let Some((http, rt)) = &self.http else {
            handler.error(url_str, "offline mode".into());
            return;
        };

        self.pending.fetch_add(1, Ordering::SeqCst);
        let pending = Arc::clone(&self.pending);
        let http = http.clone();
        let cache = self.cache.clone();
        rt.spawn(async move {
            let res = tokio::time::timeout(Duration::from_millis(2500), async {
                let resp = http
                    .get(&url_str)
                    .header(
                        "Accept",
                        "image/png,image/jpeg,image/webp,image/gif,image/svg+xml,text/css,*/*;q=0.5",
                    )
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow::anyhow!("HTTP {}", resp.status()));
                }
                let raw = resp.bytes().await?;
                if raw.len() > 4 * 1024 * 1024 {
                    return Err(anyhow::anyhow!("asset too large"));
                }
                Ok::<Bytes, anyhow::Error>(raw)
            })
            .await;

            match res {
                Ok(Ok(bytes)) => {
                    cache.insert(url_str.clone(), Some(bytes.clone()));
                    handler.bytes(url_str, bytes);
                }
                _ => {
                    cache.insert(url_str.clone(), None);
                    handler.error(url_str, "fetch failed".into());
                }
            }
            pending.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

fn decode_data_url(url: &str) -> Option<Bytes> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
        B64.decode(clean).ok().map(Bytes::from)
    } else {
        Some(Bytes::from(urlencoding::decode_binary(data.as_bytes()).into_owned()))
    }
}

pub fn load_remote_images() -> bool {
    std::fs::read_to_string(crate::auth::config_dir().join("prefs.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("load_remote_images")?.as_bool())
        .unwrap_or(true)
}

pub struct HtmlRenderer {
    cache: Mutex<HashMap<(String, u32, u32, bool), RenderedPlate>>,
    assets: AssetCache,
}

impl HtmlRenderer {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            assets: AssetCache::default(),
        }
    }

    pub fn render_cached(
        &self,
        key: &str,
        html: &str,
        logical_w: u32,
        scale: f64,
        http: Option<(&reqwest::Client, tokio::runtime::Handle)>,
    ) -> RenderedPlate {
        let scale_key = (scale * 100.0).round() as u32;
        let remote = load_remote_images();
        let ck = (key.to_string(), logical_w, scale_key, remote);
        if let Ok(g) = self.cache.lock() {
            if let Some(hit) = g.get(&ck) {
                return hit.clone();
            }
        }
        let net = if remote { http } else { None };
        let rendered = render_html_with_net(html, logical_w, scale, net, &self.assets);
        if let Ok(mut g) = self.cache.lock() {
            if g.len() > 80 {
                g.clear();
            }
            g.insert(ck, rendered.clone());
        }
        rendered
    }

    pub fn is_cached(&self, key: &str, logical_w: u32, scale: f64) -> bool {
        let scale_key = (scale * 100.0).round() as u32;
        let remote = load_remote_images();
        self.cache
            .lock()
            .ok()
            .is_some_and(|g| g.contains_key(&(key.to_string(), logical_w, scale_key, remote)))
    }

    pub fn get_cached_layout(&self, key: &str, logical_w: u32, scale: f64) -> Option<PlateLayout> {
        let scale_key = (scale * 100.0).round() as u32;
        let remote = load_remote_images();
        let g = self.cache.lock().ok()?;
        if let Some(hit) = g.get(&(key.to_string(), logical_w, scale_key, remote)) {
            return Some(hit.layout.clone());
        }
        g.iter()
            .find(|((k, _, _, r), _)| k == key && *r == remote)
            .map(|(_, v)| v.layout.clone())
    }

    pub fn render_preview(&self, html: &str, logical_w: u32, scale: f64) -> RenderedPlate {
        let wrapped = crate::mime_build::wrap_outgoing_html(html);
        render_html_with_net(&wrapped, logical_w, scale, None, &self.assets)
    }

    /// Retrieve image bytes (from `data:` URL, warm `AssetCache`, or live HTTP fetch) for copy/save.
    pub async fn fetch_asset(&self, url: &str, http: &reqwest::Client) -> anyhow::Result<(Vec<u8>, String)> {
        if url.to_ascii_lowercase().starts_with("data:") {
            let mime = url
                .strip_prefix("data:")
                .and_then(|r| r.split_once(','))
                .map(|(meta, _)| meta.split(';').next().unwrap_or("image/png").to_string())
                .unwrap_or_else(|| "image/png".into());
            let bytes = decode_data_url(url).ok_or_else(|| anyhow::anyhow!("invalid data url"))?;
            return Ok((bytes.to_vec(), mime));
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            anyhow::bail!("unsupported asset url");
        }
        if let Some(Some(cached)) = self.assets.get(url) {
            return Ok((cached.to_vec(), sniff_image_mime(&cached)));
        }
        let resp = tokio::time::timeout(Duration::from_secs(5), http.get(url).send())
            .await
            .map_err(|_| anyhow::anyhow!("asset timeout"))??;
        if !resp.status().is_success() {
            anyhow::bail!("HTTP {}", resp.status());
        }
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or("application/octet-stream").trim().to_string());
        let bytes = resp.bytes().await?;
        if bytes.len() > 12 * 1024 * 1024 {
            anyhow::bail!("asset too large");
        }
        self.assets.insert(url.to_string(), Some(bytes.clone()));
        let mime = ct.unwrap_or_else(|| sniff_image_mime(&bytes));
        Ok((bytes.to_vec(), mime))
    }
}

fn sniff_image_mime(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png".into()
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg".into()
    } else if bytes.starts_with(b"GIF8") {
        "image/gif".into()
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp".into()
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        "image/svg+xml".into()
    } else {
        "application/octet-stream".into()
    }
}

/// Normalize email HTML before handing to Blitz:
/// 1. Replace XHTML/XML prologs & DOCTYPEs with `<!DOCTYPE html>` so `blitz-html` always uses
///    the HTML5 parser (prevents XHTML-without-xmlns emails like Superpower from printing `<style>` as text!).
/// 2. Force `head,style,script,title,meta,link { display: none !important }` and rescue
///    `<td>`/`<th>` elements with `display: block` inside `<tr>` (fixes Pixiv & styled-components emails
///    that Blitz's `collect_table_cells` otherwise drops!).
fn wrap_email_html(raw: &str) -> String {
    let mut s = raw.trim_start().to_string();

    // Strip any leading `<?xml ... ?>` processing instruction
    if s.len() >= 5 && s[..5].eq_ignore_ascii_case("<?xml") {
        if let Some(end) = s.find("?>") {
            s = s[end + 2..].trim_start().to_string();
        }
    }

    // Replace any `<!DOCTYPE ...>` (especially XHTML 1.0 Transitional) with HTML5 `<!DOCTYPE html>`
    if s.len() >= 9 && s[..9].eq_ignore_ascii_case("<!doctype") {
        if let Some(end) = s.find('>') {
            let rest = &s[end + 1..];
            s = format!("<!DOCTYPE html>{rest}");
        }
    }

    // Neutralize `display: block` / `display: inline-block` inline styles on `<td>`/`<th>` (never touching `display: none`)
    let reset = concat!(
        "<style>",
        "head,style,script,title,meta,link,noscript{display:none!important;}",
        "html,body{margin:0;padding:0;box-sizing:border-box;font-family:-apple-system,BlinkMacSystemFont,'Inter','Segoe UI',sans-serif;}",
        "img{max-width:100%;height:auto;}",
        "table{max-width:100%;}",
        "tr>td[style*=\"display: block\"],tr>td[style*=\"display:block\"],tr>th[style*=\"display: block\"],tr>th[style*=\"display:block\"]{display:table-cell!important;}",
        "</style>"
    );

    if let Some(pos) = s.to_ascii_lowercase().find("</head>") {
        let mut out = String::with_capacity(s.len() + reset.len());
        out.push_str(&s[..pos]);
        out.push_str(reset);
        out.push_str(&s[pos..]);
        out
    } else {
        format!("{reset}{s}")
    }
}

/// Find the maximum rightmost x coordinate across laid-out DOM elements so wide fixed-width
/// emails (like Steam's 775px table) automatically widen their layout canvas instead of clipping.
fn measure_max_content_x(base: &BaseDocument) -> f32 {
    fn walk(base: &BaseDocument, nid: NodeId, ox: f32, max_x: &mut f32, depth: usize) {
        if depth > 48 {
            return;
        }
        let Some(node) = base.get_node(nid) else { return };
        if let Some(style) = node.primary_styles() {
            if style.clone_display().is_none() {
                return;
            }
        }
        let lb = node.final_layout();
        let nx = ox + lb.location.x;
        let right = nx + lb.size.width;
        if lb.size.height > 1.0 && lb.size.width > 20.0 && right.is_finite() && right < 1600.0 {
            if right > *max_x {
                *max_x = right;
            }
        }
        if let Some(children) = node.layout_children.borrow().as_ref() {
            let child_ox = nx - node.scroll_offset().x as f32;
            for &cid in children {
                walk(base, cid, child_ox, max_x, depth + 1);
            }
        }
    }
    let mut max_x = 0.0f32;
    walk(base, base.root_element().id, 0.0, &mut max_x, 0);
    max_x
}

#[allow(dead_code)]
pub fn render_html(html: &str, logical_w: u32, scale: f64) -> RenderedPlate {
    render_html_with_net(html, logical_w, scale, None, &AssetCache::default())
}

pub fn render_html_with_net(
    html: &str,
    logical_w: u32,
    scale: f64,
    http: Option<(&reqwest::Client, tokio::runtime::Handle)>,
    assets: &AssetCache,
) -> RenderedPlate {
    let layout_w = logical_w.clamp(560, 1200);
    let prepared = wrap_email_html(html);

    let net = Arc::new(EmailNetProvider::new(
        http.map(|(client, rt)| (client.clone(), rt)),
        assets.clone(),
    ));
    let mut doc = HtmlDocument::from_html(
        &prepared,
        DocumentConfig {
            base_url: Some("https://mail.local/".into()),
            net_provider: Some(Arc::clone(&net) as Arc<dyn NetProvider>),
            viewport: Some(Viewport::new(
                (layout_w as f64 * scale) as u32,
                (900.0 * scale) as u32,
                scale as f32,
                ColorScheme::Light,
            )),
            ..Default::default()
        },
    );

    let deadline = Instant::now() + Duration::from_millis(2800);
    loop {
        doc.as_mut().resolve(0.0);
        let pending = net.pending_count();
        if pending == 0 || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(18));
    }
    doc.as_mut().resolve(0.0);

    // If a fixed-width email (e.g. Steam's 775px table) overflows `layout_w`, widen the viewport
    // to fit its natural width cleanly so Rune scales the full plate without right-edge clipping.
    let mut final_w = layout_w;
    let content_x = measure_max_content_x(doc.as_ref());
    if content_x > final_w as f32 + 6.0 {
        final_w = (content_x.ceil() as u32).clamp(layout_w, 1080);
        doc.as_mut().set_viewport(Viewport::new(
            (final_w as f64 * scale) as u32,
            (900.0 * scale) as u32,
            scale as f32,
            ColorScheme::Light,
        ));
        doc.as_mut().resolve(0.0);
    }

    let bg = detect_outer_bg(&doc);
    // Allow tall newsletters and long threads up to 12,000pt; Rune slices RGBA into <=2048px GPU tiles
    let max_logical_h = 12_000.0f32;
    let h = doc
        .as_ref()
        .root_element()
        .final_layout()
        .size
        .height
        .ceil()
        .clamp(120.0, max_logical_h);
    let rw = ((final_w as f64 * scale).round() as u32).min(4000);
    let rh = ((h as f64 * scale).round() as u32).min(18_000);

    let layout = extract_plate_layout(doc.as_ref(), final_w as f32, h, scale as f32);

    let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| {
            scene.fill(
                peniko::Fill::NonZero,
                Default::default(),
                bg,
                Default::default(),
                &peniko::kurbo::Rect::new(0.0, 0.0, rw as f64, rh as f64),
                AntiAliasing::Enabled,
            );
            paint_scene(scene, doc.as_mut(), scale, rw, rh, 0, 0);
        },
        rw,
        rh,
    );

    let bg_u8 = bg.to_rgba8();
    let bg_hex = format!("#{:02x}{:02x}{:02x}", bg_u8.r, bg_u8.g, bg_u8.b);

    RenderedPlate {
        width_px: rw,
        height_px: rh,
        logical_w: final_w as f32,
        logical_h: h,
        bg_hex,
        rgba,
        layout,
    }
}

/// Extract character-accurate text lines, `<a href>` boxes, and `<img>` boxes in logical CSS px
/// from the resolved Blitz DOM so the UI can perform 120fps drag-selection, link hover/open,
/// and image select/copy/save locally without extra daemon round-trips.
fn extract_plate_layout(base: &BaseDocument, logical_w: f32, logical_h: f32, scale: f32) -> PlateLayout {
    let mut out = PlateLayout {
        logical_w,
        logical_h,
        lines: Vec::new(),
        links: Vec::new(),
        images: Vec::new(),
    };
    let root_id = base.root_element().id;
    let inv_scale = if scale > 0.0 { 1.0 / scale } else { 1.0 };
    walk_layout_node(base, root_id, 0.0, 0.0, None, inv_scale, &mut out);

    // Sort text lines into clean visual reading order (top-to-bottom, left-to-right within same row)
    out.lines.sort_by(|a, b| {
        let ry_a = (a.y / 6.0).round() as i32;
        let ry_b = (b.y / 6.0).round() as i32;
        ry_a.cmp(&ry_b)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    out
}

fn safe_href(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.starts_with("http://") || t.starts_with("https://") || t.starts_with("mailto:") {
        Some(t.to_string())
    } else {
        None
    }
}

fn ancestor_href(base: &BaseDocument, start: NodeId) -> Option<String> {
    let mut cur = Some(start);
    while let Some(nid) = cur {
        let node = base.get_node(nid)?;
        if let Some(el) = node.element_data() {
            if el.name.local.eq_str_ignore_ascii_case("a") {
                if let Some(h) = el.attr(blitz_dom::local_name!("href")).and_then(safe_href) {
                    return Some(h);
                }
            }
        }
        cur = node.parent;
    }
    None
}

fn walk_layout_node(
    base: &BaseDocument,
    node_id: NodeId,
    ox: f32,
    oy: f32,
    inherited_href: Option<&str>,
    inv_scale: f32,
    out: &mut PlateLayout,
) {
    let Some(node) = base.get_node(node_id) else { return };
    let lb = node.final_layout();
    let nx = ox + lb.location.x;
    let ny = oy + lb.location.y;
    let nw = lb.size.width;
    let nh = lb.size.height;

    let mut own_href: Option<String> = None;
    if let Some(el) = node.element_data() {
        if el.name.local.eq_str_ignore_ascii_case("a") {
            if let Some(h) = el.attr(blitz_dom::local_name!("href")).and_then(safe_href) {
                if nw >= 4.0 && nh >= 4.0 && ny < out.logical_h + 20.0 {
                    out.links.push(PlateLink {
                        x: nx,
                        y: ny,
                        w: nw,
                        h: nh,
                        href: h.clone(),
                    });
                }
                own_href = Some(h);
            }
        }
        if el.name.local.eq_str_ignore_ascii_case("img") {
            if let Some(src) = el.attr(blitz_dom::local_name!("src")).map(str::trim).filter(|s| !s.is_empty()) {
                let low = src.to_ascii_lowercase();
                let is_tracker = low.contains("/track/open")
                    || low.contains("pixel.gif")
                    || low.contains("open.gif");
                if !is_tracker && nw >= 18.0 && nh >= 18.0 && ny < out.logical_h + 20.0 {
                    let alt = el
                        .attr(blitz_dom::local_name!("alt"))
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    out.images.push(PlateImage {
                        x: nx,
                        y: ny,
                        w: nw,
                        h: nh,
                        src: src.to_string(),
                        alt,
                        href: own_href.clone().or_else(|| inherited_href.map(String::from)),
                    });
                }
            }
        }
    }

    let cur_href = own_href.as_deref().or(inherited_href);
    let scroll_x = node.scroll_offset().x as f32;
    let scroll_y = node.scroll_offset().y as f32;

    if node.flags.is_inline_root() {
        if let Some(il) = node.element_data().and_then(|e| e.inline_layout_data.as_deref()) {
            let tx = nx + lb.padding.left + lb.border.left - scroll_x;
            let ty = ny + lb.padding.top + lb.border.top - scroll_y + il.block_offset;

            for line in il.layout.lines() {
                let mut line_text = String::new();
                let mut char_x: Vec<f32> = Vec::new();
                let mut line_min_x = f32::INFINITY;
                let mut line_min_y = f32::INFINITY;
                let mut line_max_y = f32::NEG_INFINITY;
                let mut line_href: Option<String> = cur_href.map(String::from);

                for item in line.items() {
                    if let parley::PositionedLayoutItem::InlineBox(ibox) = item {
                        let ix = tx + ibox.x * inv_scale;
                        let iy = ty + ibox.y * inv_scale;
                        let iw = ibox.width * inv_scale;
                        let ih = ibox.height * inv_scale;
                        if let Some(in_node) = base.get_node(NodeId::from_u64(ibox.id)) {
                            if let Some(el) = in_node.element_data() {
                                if el.name.local.eq_str_ignore_ascii_case("img") {
                                    if let Some(src) = el.attr(blitz_dom::local_name!("src")).map(str::trim).filter(|s| !s.is_empty()) {
                                        let low = src.to_ascii_lowercase();
                                        let is_tracker = low.contains("/track/open")
                                            || low.contains("pixel.gif")
                                            || low.contains("open.gif");
                                        if !is_tracker && iw >= 18.0 && ih >= 18.0 && iy < out.logical_h + 20.0 {
                                            let alt = el.attr(blitz_dom::local_name!("alt")).unwrap_or("").trim().to_string();
                                            let img_href = ancestor_href(base, in_node.id).or_else(|| cur_href.map(String::from));
                                            if !out.images.iter().any(|existing| existing.src == src && (existing.x - ix).abs() < 2.0 && (existing.y - iy).abs() < 2.0) {
                                                out.images.push(PlateImage {
                                                    x: ix,
                                                    y: iy,
                                                    w: iw,
                                                    h: ih,
                                                    src: src.to_string(),
                                                    alt,
                                                    href: img_href,
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    let parley::PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                    let run = gr.run();
                    let metrics = run.font_metrics();
                    let run_x = tx + gr.offset() * inv_scale;
                    let run_w = gr.advance() * inv_scale;
                    let baseline = ty + gr.baseline() * inv_scale;
                    let y0 = baseline - metrics.ascent * inv_scale;
                    let y1 = baseline + metrics.descent * inv_scale;

                    let span_href = cur_href
                        .map(String::from)
                        .or_else(|| ancestor_href(base, gr.style().brush.id));
                    if let Some(h) = &span_href {
                        if run_w >= 2.0 && y1 > y0 {
                            out.links.push(PlateLink {
                                x: run_x,
                                y: y0,
                                w: run_w,
                                h: (y1 - y0).max(12.0),
                                href: h.clone(),
                            });
                        }
                        if line_href.is_none() {
                            line_href = Some(h.clone());
                        }
                    }

                    let mut cx = run_x;
                    for cluster in run.visual_clusters() {
                        let c_adv = cluster.advance() * inv_scale;
                        let range = cluster.text_range();
                        if range.end <= il.text.len() && range.start <= range.end {
                            let seg = &il.text[range];
                            let chars: Vec<char> = seg
                                .chars()
                                .filter(|&c| c != '\u{FFFC}' && c != '\r' && c != '\n')
                                .collect();
                            if !chars.is_empty() {
                                let step = c_adv / (chars.len() as f32);
                                for (ci, ch) in chars.iter().enumerate() {
                                    let x_left = cx + step * (ci as f32);
                                    if char_x.is_empty() {
                                        char_x.push(x_left);
                                        line_min_x = line_min_x.min(x_left);
                                    }
                                    line_text.push(*ch);
                                    char_x.push(x_left + step);
                                }
                                line_min_y = line_min_y.min(y0);
                                line_max_y = line_max_y.max(y1);
                            }
                        }
                        cx += c_adv;
                    }
                }

                if !line_text.trim().is_empty() && line_min_x.is_finite() && line_max_y > line_min_y {
                    if line_min_y < out.logical_h + 20.0 {
                        out.lines.push(PlateTextLine {
                            x: line_min_x,
                            y: line_min_y,
                            h: (line_max_y - line_min_y).max(12.0),
                            text: line_text,
                            char_x,
                            href: line_href,
                        });
                    }
                }
            }
        }
    }

    if let Some(children) = node.layout_children.borrow().as_ref() {
        let child_ox = nx - scroll_x;
        let child_oy = ny - scroll_y;
        for &cid in children {
            walk_layout_node(base, cid, child_ox, child_oy, cur_href, inv_scale, out);
        }
    }
}

/// Hit-test a click at logical (x, y) inside a rendered HTML email and return the enclosing `<a href>` if any.
pub fn hit_link(html: &str, logical_w: u32, scale: f64, x: f32, y: f32) -> Option<String> {
    let w = logical_w.clamp(560, 1200);
    let prepared = wrap_email_html(html);
    let mut doc = HtmlDocument::from_html(
        &prepared,
        DocumentConfig {
            viewport: Some(Viewport::new(
                (w as f64 * scale) as u32,
                (900.0 * scale) as u32,
                scale as f32,
                ColorScheme::Light,
            )),
            ..Default::default()
        },
    );
    doc.as_mut().resolve(0.0);

    let hit = doc.as_ref().hit(x, y)?;
    ancestor_href(doc.as_ref(), hit.node_id)
}

fn detect_outer_bg(doc: &HtmlDocument) -> BlitzColor {
    let base = doc.as_ref();
    let root = base.root_element();
    for &cid in &root.children {
        if let Some(node) = base.get_node(cid) {
            if node
                .element_data()
                .is_some_and(|e| e.name.local.eq_str_ignore_ascii_case("body"))
            {
                if let Some(style) = node.primary_styles() {
                    let c = style
                        .get_background()
                        .background_color
                        .resolve_to_absolute(&style.get_inherited_text().color);
                    if c.alpha > 0.5 {
                        return BlitzColor::from_rgba8(
                            (c.components.0.clamp(0.0, 1.0) * 255.0) as u8,
                            (c.components.1.clamp(0.0, 1.0) * 255.0) as u8,
                            (c.components.2.clamp(0.0, 1.0) * 255.0) as u8,
                            255,
                        );
                    }
                }
            }
        }
    }
    BlitzColor::WHITE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_html_extracts_bg_layout_text_links_and_images() {
        let html = r#"<!doctype html><html><body style="margin:0;background:#f4f6f9;padding:20px">
          <p style="margin:0 0 12px 0;font-size:16px">Order #84920 confirmed</p>
          <a href="https://www.united.com/trip" style="display:block;width:200px;height:40px;background:#1652d4;color:#fff">Manage trip</a>
          <img src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==" alt="Logo" width="64" height="64" style="display:block;margin-top:12px"/>
        </body></html>"#;
        let plate = render_html(html, 620, 1.5);
        assert_eq!(plate.width_px, 930);
        assert_eq!(plate.bg_hex, "#f4f6f9");
        assert!(!plate.rgba.is_empty());

        assert!(
            plate.layout.lines.iter().any(|l| l.text.contains("Order #84920")),
            "expected text line in layout: {:?}",
            plate.layout.lines
        );
        let first_line = plate.layout.lines.iter().find(|l| l.text.contains("Order")).unwrap();
        assert_eq!(first_line.char_x.len(), first_line.text.chars().count() + 1);
        assert!(first_line.x >= 18.0 && first_line.x <= 24.0, "unexpected x: {}", first_line.x);
        assert!(first_line.y >= 15.0 && first_line.y <= 30.0, "unexpected y: {}", first_line.y);
        let span_w = first_line.char_x.last().unwrap() - first_line.char_x.first().unwrap();
        assert!(span_w > 80.0 && span_w < 300.0, "unexpected span_w: {span_w}");

        assert!(plate.layout.links.iter().any(|l| l.href == "https://www.united.com/trip"));
        assert!(plate.layout.images.iter().any(|i| i.alt == "Logo" && (i.w - 64.0).abs() < 2.0));
    }
}
