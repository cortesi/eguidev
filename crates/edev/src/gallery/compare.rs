//! The comparison of a gallery with the last published gallery.
//!
//! A reviewer of a change needs the pages that the change touched. Each page is
//! new, changed, or unchanged against the page of the same id in the last
//! gallery. The comparison counts the pixels that differ by more than a small
//! tolerance, so that one antialiased edge does not mark a page as changed. It
//! compares images of one machine, so it is a review aid, not a test.

use std::{collections::BTreeSet, fs, path::Path};

use super::{Manifest, Page, PageStatus};

/// The largest difference in one color channel that still counts as equal.
const CHANNEL_TOLERANCE: u8 = 40;
/// The most pixels that may differ beyond the channel tolerance in an image
/// that still counts as unchanged.
const PIXEL_TOLERANCE: usize = 16;

/// Mark each page of `manifest` against `previous`, and list the pages of a
/// complete `previous` run that `manifest` does not have. `staging` holds the
/// new images, and `published` the images of `previous`.
pub(super) fn mark_changes(
    manifest: &mut Manifest,
    previous: &Manifest,
    staging: &Path,
    published: &Path,
) {
    for page in &mut manifest.pages {
        page.status = match previous.pages.iter().find(|old| old.id == page.id) {
            None => PageStatus::New,
            Some(old) if same_page(page, old, staging, published) => PageStatus::Unchanged,
            Some(_) => PageStatus::Changed,
        };
    }
    if manifest.complete {
        let current = manifest
            .pages
            .iter()
            .map(|page| page.id.as_str())
            .collect::<BTreeSet<_>>();
        manifest.removed = previous
            .pages
            .iter()
            .filter(|page| !current.contains(page.id.as_str()))
            .map(|page| page.id.clone())
            .collect();
    }
}

/// Whether each full-size shot of `page` matches the shot of the same file of
/// `old`.
fn same_page(page: &Page, old: &Page, staging: &Path, published: &Path) -> bool {
    let files = |page: &Page| {
        page.shots
            .iter()
            .filter(|shot| !shot.thumbnail)
            .map(|shot| shot.file.clone())
            .collect::<BTreeSet<_>>()
    };
    let current = files(page);
    if current != files(old) {
        return false;
    }
    current
        .iter()
        .all(|file| same_image(&staging.join(file), &published.join(file)))
}

/// Whether the images at `a` and `b` match within the tolerances.
pub(super) fn same_image(a: &Path, b: &Path) -> bool {
    let (Ok(left), Ok(right)) = (fs::read(a), fs::read(b)) else {
        return false;
    };
    if left == right {
        return true;
    }
    let (Ok(left), Ok(right)) = (
        image::load_from_memory(&left),
        image::load_from_memory(&right),
    ) else {
        return false;
    };
    let (left, right) = (left.to_rgba8(), right.to_rgba8());
    if left.dimensions() != right.dimensions() {
        return false;
    }
    let differing = left
        .pixels()
        .zip(right.pixels())
        .filter(|(p, q)| {
            p.0.iter()
                .zip(q.0.iter())
                .any(|(a, b)| a.abs_diff(*b) > CHANNEL_TOLERANCE)
        })
        .count();
    differing <= PIXEL_TOLERANCE
}
