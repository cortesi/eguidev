use std::{fs, path::Path, time::Duration};

use image::{Rgba, RgbaImage};
use serde_json::{Map, json};

use super::{
    Failure, Manifest, Page, PageStatus, ReturnedPages, Shot, compare, luau_string, natural_key,
    publish, render_module, safe_id, sibling, validate, viewer,
};
use crate::{
    config::{GalleryConfig, GalleryExport, GalleryMode, GallerySize, GallerySpec},
    test_tempdir,
};

fn config() -> GalleryConfig {
    GalleryConfig {
        launch: None,
        suite_dir: "gallery".into(),
        out_dir: "out".into(),
        title: "Demo".to_string(),
        spec: GallerySpec {
            sizes: vec![
                GallerySize {
                    name: "small".to_string(),
                    width: 800,
                    height: 600,
                },
                GallerySize {
                    name: "large".to_string(),
                    width: 1400,
                    height: 900,
                },
            ],
            index_size: "small".to_string(),
            thumbnail_edge: 640,
            exports: vec![GalleryExport {
                page: "home".to_string(),
                size: "large".to_string(),
                frame: 1,
                path: "docs/home.png".into(),
            }],
        },
        timeout: Duration::from_secs(60),
        max_instructions: None,
        args: Default::default(),
        module_dir: None,
        mode: GalleryMode::Capture,
        only: None,
        append: false,
        open: false,
    }
}

fn shot(size: &str, frame: u32, file: &str) -> Shot {
    Shot {
        size: size.to_string(),
        width: 800.0,
        height: 600.0,
        actual_width: 800.0,
        actual_height: 600.0,
        scale: 2.0,
        frame,
        frames: 1,
        sampled: false,
        offset: 0.0,
        actual_offset: 0.0,
        thumbnail: false,
        file: file.to_string(),
        issues: Vec::new(),
    }
}

fn page(id: &str, shots: Vec<Shot>) -> Page {
    Page {
        id: id.to_string(),
        group: "Main".to_string(),
        title: id.to_string(),
        caption: "A page.".to_string(),
        tags: vec!["empty".to_string()],
        fixture: "demo.home".to_string(),
        params: Map::new(),
        script: "10_main.luau".to_string(),
        status: PageStatus::New,
        shots,
    }
}

fn manifest(pages: Vec<Page>) -> Manifest {
    Manifest {
        title: "Demo".to_string(),
        complete: true,
        sizes: config().spec.sizes,
        index_size: "small".to_string(),
        pages,
        removed: Vec::new(),
        failures: Vec::new(),
    }
}

fn write_image(path: &Path, color: [u8; 4], changed: u32) {
    let mut image = RgbaImage::from_pixel(64, 64, Rgba(color));
    for x in 0..changed {
        image.put_pixel(x % 64, x / 64, Rgba([255, 255, 255, 255]));
    }
    image.save(path).expect("write image");
}

#[test]
fn the_module_holds_the_sizes_and_exports_of_the_config() {
    let module = render_module(&config().spec, true);
    assert!(!module.contains("--@edev-config"));
    assert_eq!(module.matches("local CONFIG: Config =").count(), 1);
    assert!(module.contains(r#"{ name = "small", width = 800, height = 600 }"#));
    assert!(module.contains(r#"index_size = "small""#));
    assert!(module.contains("check = true"));
    assert!(module.contains(r#"{ page = "home", size = "large", frame = 1 }"#));
}

#[test]
fn luau_strings_escape_quotes_and_controls() {
    assert_eq!(luau_string(r#"a"b\c"#), r#""a\"b\\c""#);
    assert_eq!(luau_string("line\nnext"), r#""line\nnext""#);
}

#[test]
fn scripts_sort_by_their_numbers() {
    let mut names = vec!["10_b.luau", "9_a.luau", "100_c.luau", "20_a.luau"];
    names.sort_by_key(|name| natural_key(name));
    assert_eq!(names, ["9_a.luau", "10_b.luau", "20_a.luau", "100_c.luau"]);
}

#[test]
fn page_ids_are_safe_file_names() {
    assert!(safe_id("sign-in_failed"));
    assert!(!safe_id("../escape"));
    assert!(!safe_id("with space"));
    assert!(!safe_id(""));
}

#[test]
fn empty_luau_tables_read_as_empty_lists_and_maps() {
    // Luau cannot tell an empty array from an empty map, so the runtime writes
    // `{}` for an empty list and `[]` can stand for an empty map.
    let pages: ReturnedPages = serde_json::from_value(json!([{
        "id": "a", "group": "g", "title": "t", "caption": "c", "tags": {},
        "fixture": "f", "params": [], "shots": [{
            "size": "small", "width": 1, "height": 1, "actual_width": 1,
            "actual_height": 1, "scale": 2, "frame": 1, "frames": 1,
            "sampled": false, "offset": 0, "actual_offset": 0, "thumbnail": false,
            "export": false, "image": {"type": "image_ref", "id": "img_0"}, "issues": {}
        }]
    }]))
    .expect("pages");
    assert!(pages.0[0].tags.is_empty());
    assert!(pages.0[0].params.is_empty());
    assert!(pages.0[0].shots[0].issues.is_empty());
    let none: ReturnedPages = serde_json::from_value(json!({})).expect("no pages");
    assert!(none.0.is_empty());
    assert!(serde_json::from_value::<ReturnedPages>(json!({"a": 1})).is_err());
}

#[test]
fn validation_rejects_duplicate_pages_gaps_and_unknown_sizes() {
    let good = manifest(vec![page("a", vec![shot("small", 1, "a-small-1.jpg")])]);
    assert!(validate(&good).is_ok());

    let twice = manifest(vec![page("a", vec![]), page("a", vec![])]);
    assert!(validate(&twice).unwrap_err().contains("twice"));

    let gap = manifest(vec![page("a", vec![shot("small", 2, "a-small-2.jpg")])]);
    assert!(validate(&gap).unwrap_err().contains("frames"));

    let unknown = manifest(vec![page("a", vec![shot("huge", 1, "a-huge-1.jpg")])]);
    assert!(validate(&unknown).unwrap_err().contains("unknown size"));

    let native = manifest(vec![page("a", vec![shot("native", 1, "a-native-1.jpg")])]);
    assert!(validate(&native).is_ok());
}

#[test]
fn images_compare_within_the_tolerance() {
    let dir = test_tempdir();
    let base = dir.path().join("base.png");
    let same = dir.path().join("same.png");
    let few = dir.path().join("few.png");
    let many = dir.path().join("many.png");
    write_image(&base, [10, 20, 30, 255], 0);
    write_image(&same, [10, 20, 30, 255], 0);
    write_image(&few, [10, 20, 30, 255], 8);
    write_image(&many, [10, 20, 30, 255], 200);
    assert!(compare::same_image(&base, &same));
    assert!(compare::same_image(&base, &few));
    assert!(!compare::same_image(&base, &many));
    assert!(!compare::same_image(&base, &dir.path().join("missing.png")));
}

#[test]
fn pages_are_marked_new_changed_unchanged_or_removed() {
    let dir = test_tempdir();
    let staging = dir.path().join("staging");
    let published = dir.path().join("published");
    fs::create_dir_all(&staging).expect("staging");
    fs::create_dir_all(&published).expect("published");
    for (dir, color) in [(&staging, [0, 0, 0, 255]), (&published, [0, 0, 0, 255])] {
        write_image(&dir.join("same-small-1.png"), color, 0);
    }
    write_image(&staging.join("moved-small-1.png"), [0, 0, 0, 255], 300);
    write_image(&published.join("moved-small-1.png"), [0, 0, 0, 255], 0);

    let previous = manifest(vec![
        page("same", vec![shot("small", 1, "same-small-1.png")]),
        page("moved", vec![shot("small", 1, "moved-small-1.png")]),
        page("gone", vec![]),
    ]);
    let mut current = manifest(vec![
        page("same", vec![shot("small", 1, "same-small-1.png")]),
        page("moved", vec![shot("small", 1, "moved-small-1.png")]),
        page("fresh", vec![]),
    ]);
    compare::mark_changes(&mut current, &previous, &staging, &published);
    let status = |id: &str| {
        current
            .pages
            .iter()
            .find(|page| page.id == id)
            .expect("page")
            .status
    };
    assert_eq!(status("same"), PageStatus::Unchanged);
    assert_eq!(status("moved"), PageStatus::Changed);
    assert_eq!(status("fresh"), PageStatus::New);
    assert_eq!(current.removed, ["gone"]);
}

#[test]
fn a_failed_publish_restores_the_previous_gallery() {
    let dir = test_tempdir();
    let published = dir.path().join("gallery");
    fs::create_dir_all(&published).expect("published");
    fs::write(published.join("index.html"), "previous").expect("previous");

    assert!(publish(&dir.path().join("missing"), &published).is_err());
    assert_eq!(
        fs::read_to_string(published.join("index.html")).expect("restored"),
        "previous"
    );
    assert!(!sibling(&published, ".previous").exists());

    let staging = dir.path().join("staging");
    fs::create_dir_all(&staging).expect("staging");
    fs::write(staging.join("index.html"), "next").expect("next");
    publish(&staging, &published).expect("publish");
    assert_eq!(
        fs::read_to_string(published.join("index.html")).expect("published"),
        "next"
    );
    assert!(!staging.exists());
}

#[test]
fn the_viewer_escapes_text_and_shows_status_tags_and_failures() {
    let mut changed = page("a<b", vec![shot("small", 1, "a-small-1.jpg")]);
    changed.status = PageStatus::Changed;
    let mut manifest = manifest(vec![changed]);
    manifest.failures.push(Failure {
        script: "20_broken.luau".to_string(),
        reason: "boom".to_string(),
    });
    manifest.removed.push("old".to_string());
    let json = serde_json::to_string(&manifest).expect("json");
    let html = viewer::render_index(&manifest, &json);
    assert!(html.contains(r#"data-page="a&lt;b""#));
    assert!(html.contains(r#"data-status="changed""#));
    assert!(html.contains(r#"data-filter="tag:empty""#));
    assert!(html.contains("Changed 1"));
    assert!(html.contains("20_broken.luau"));
    assert!(html.contains("<code>old</code>"));
    // The inlined manifest cannot close its script element.
    assert!(!html.contains("\"a<b\""));
}

#[test]
fn html_escape_closes_every_hole() {
    assert_eq!(
        viewer::escape("<a href=\"x\">&'</a>"),
        "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;"
    );
}
