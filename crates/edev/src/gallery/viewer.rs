//! The static viewer of a gallery: one HTML file with the manifest inlined, so
//! that it opens from `file://` beside its images.

use std::{collections::BTreeSet, fmt::Write as _};

use super::{Manifest, Page, PageStatus};

/// Viewer stylesheet: a neutral dark ground that stays behind the captures.
const STYLE: &str = include_str!("viewer.css");
/// Viewer behavior: the filters, the detail overlay, and the keys.
const SCRIPT: &str = include_str!("viewer.js");
/// Detail overlay markup.
const OVERLAY: &str = include_str!("overlay.html");

/// Render the viewer of `manifest`, whose JSON form is `json`.
pub(super) fn render_index(manifest: &Manifest, json: &str) -> String {
    let mut body = String::new();
    let mut group: Option<&str> = None;
    for page in &manifest.pages {
        if group != Some(page.group.as_str()) {
            if group.is_some() {
                body.push_str("</div>\n</section>\n");
            }
            group = Some(page.group.as_str());
            _ = write!(
                body,
                "<section class=\"group\">\n<h2>{}</h2>\n<div class=\"grid\">\n",
                escape(&page.group)
            );
        }
        body.push_str(&render_cell(page, &manifest.index_size));
    }
    if group.is_some() {
        body.push_str("</div>\n</section>\n");
    }
    // No value can close the script element once every `<` is escaped.
    let data = json.replace('<', "\\u003c");
    let shots: usize = manifest.pages.iter().map(|page| page.shots.len()).sum();
    let title = escape(&manifest.title);
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title} gallery</title>\n<style>{STYLE}</style>\n</head>\n<body>\n\
         <header><h1>{title}</h1><p>{pages} pages, {shots} images, {sizes} window sizes.</p>\n\
         {filters}</header>\n{banner}{removed}<main>\n{body}</main>\n{OVERLAY}\n\
         <script id=\"manifest\" type=\"application/json\">{data}</script>\n\
         <script>{SCRIPT}</script>\n</body>\n</html>\n",
        pages = manifest.pages.len(),
        sizes = manifest.sizes.len(),
        filters = render_filters(manifest),
        banner = render_banner(manifest),
        removed = render_removed(manifest),
    )
}

/// Render the filter bar: all pages, the changed pages, and each tag.
fn render_filters(manifest: &Manifest) -> String {
    let changed = manifest
        .pages
        .iter()
        .filter(|page| page.status != PageStatus::Unchanged)
        .count();
    let tags = manifest
        .pages
        .iter()
        .flat_map(|page| &page.tags)
        .collect::<BTreeSet<_>>();
    let mut out = String::from("<nav id=\"filters\" aria-label=\"Filter pages\">");
    _ = write!(
        out,
        "<button data-filter=\"all\" aria-pressed=\"true\">All {}</button>",
        manifest.pages.len()
    );
    _ = write!(
        out,
        "<button data-filter=\"changed\" aria-pressed=\"false\">Changed {changed}</button>"
    );
    for tag in tags {
        _ = write!(
            out,
            "<button data-filter=\"tag:{tag}\" aria-pressed=\"false\">#{tag}</button>",
            tag = escape(tag)
        );
    }
    out.push_str("</nav>");
    out
}

/// Render one index cell.
fn render_cell(page: &Page, index_size: &str) -> String {
    let thumb = page
        .shots
        .iter()
        .find(|shot| shot.thumbnail)
        .or_else(|| page.shots.first());
    let image = thumb.map_or_else(String::new, |thumb| {
        format!(
            "<img loading=\"lazy\" src=\"{}\" alt=\"{}\">\n",
            escape(&thumb.file),
            escape(&page.title)
        )
    });
    format!(
        "<figure class=\"cell\" data-page=\"{id}\" data-status=\"{status}\" data-tags=\"{tags}\" \
         tabindex=\"0\">\n{image}<figcaption><strong>{title}</strong>\
         <span class=\"caption\">{caption}</span>{badges}</figcaption>\n</figure>\n",
        id = escape(&page.id),
        status = status_name(page.status),
        tags = escape(&page.tags.join(" ")),
        title = escape(&page.title),
        caption = escape(&page.caption),
        badges = render_badges(page, index_size),
    )
}

/// The manifest name of a status.
fn status_name(status: PageStatus) -> &'static str {
    match status {
        PageStatus::New => "new",
        PageStatus::Changed => "changed",
        PageStatus::Unchanged => "unchanged",
    }
}

/// Render the status, frame, layout, and tag badges of one cell.
fn render_badges(page: &Page, index_size: &str) -> String {
    let mut badges = String::new();
    if page.status != PageStatus::Unchanged {
        _ = write!(
            badges,
            "<span class=\"badge {status}\">{status}</span>",
            status = status_name(page.status)
        );
    }
    let frames = page
        .shots
        .iter()
        .filter(|shot| shot.size == index_size && !shot.thumbnail)
        .count();
    if frames > 1 {
        let sampled = page.shots.iter().any(|shot| shot.sampled);
        let word = if sampled { "sampled" } else { "frames" };
        _ = write!(badges, "<span class=\"badge\">{frames} {word}</span>");
    }
    let issues: usize = page.shots.iter().map(|shot| shot.issues.len()).sum();
    if issues > 0 {
        _ = write!(badges, "<span class=\"badge warn\">{issues} layout</span>");
    }
    for tag in &page.tags {
        _ = write!(badges, "<span class=\"badge tag\">#{}</span>", escape(tag));
    }
    badges
}

/// Render the banner of an incomplete run.
fn render_banner(manifest: &Manifest) -> String {
    if manifest.complete && manifest.failures.is_empty() {
        return String::new();
    }
    let mut rows = String::new();
    if !manifest.complete {
        rows.push_str("<li>This run captured part of the gallery.</li>");
    }
    for failure in &manifest.failures {
        _ = write!(
            rows,
            "<li><code>{}</code> {}</li>",
            escape(&failure.script),
            escape(&failure.reason)
        );
    }
    format!("<div class=\"failures\"><strong>Incomplete gallery</strong><ul>{rows}</ul></div>\n")
}

/// Render the list of the pages that the last gallery had and this one lacks.
fn render_removed(manifest: &Manifest) -> String {
    if manifest.removed.is_empty() {
        return String::new();
    }
    let ids = manifest
        .removed
        .iter()
        .map(|id| format!("<code>{}</code>", escape(id)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("<div class=\"removed\"><strong>Removed since the last gallery:</strong> {ids}</div>\n")
}

/// Escape text for HTML content and attribute values.
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            ch => out.push(ch),
        }
    }
    out
}
