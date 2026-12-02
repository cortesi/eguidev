//! The screenshot gallery: `edev gallery`.
//!
//! Each gallery script declares pages through the built-in `edev/gallery`
//! module and returns one manifest entry for each page. A page is a fixture,
//! the actions after it, and the metadata that the viewer groups it by. This
//! module runs each script in its own app session, joins the returned image
//! references to their files, validates the result, marks each page as new,
//! changed, or unchanged against the last gallery, and publishes a
//! self-contained viewer beside the images.
//!
//! A capture run is transactional. It captures into a staging directory and
//! replaces the published gallery only after every step succeeds, so a failed
//! run cannot destroy the last good gallery.

mod compare;
mod viewer;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    mem,
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use tmcp::schema::{CallToolResult, ContentBlock};

use crate::{
    AppSession, EdevError, ScriptEvalOptions, ScriptEvalOutcome, ScriptEvalRequest, ScriptModules,
    call_script_eval_result,
    config::{GalleryConfig, GalleryMode, GallerySize, GallerySpec},
    load_script_modules,
    mcp_server::parse_script_eval_outcome,
    script_eval_error_message,
};

/// The built-in page module, before edev renders its config into it.
const MODULE_TEMPLATE: &str = include_str!("../../luau/gallery.luau");
/// The marker of the template line that the rendered config replaces.
const CONFIG_MARKER: &str = "--@edev-config";
/// The name that scripts pass to `require`.
const MODULE_NAME: &str = "edev/gallery.luau";
/// The manifest file of a published gallery.
const MANIFEST_FILE: &str = "gallery.json";
/// The viewer file of a published gallery.
const INDEX_FILE: &str = "index.html";
/// The size name of the one shot of a page that keeps its window size.
const NATIVE_SIZE: &str = "native";

/// Read a list that Luau may have encoded as an empty table.
///
/// Luau cannot tell an empty array from an empty map, so an empty list arrives
/// as `{}` rather than `[]`. Accept both and reject anything else.
fn flexible_seq<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    use serde::de::Error as _;
    match Value::deserialize(deserializer)? {
        Value::Array(items) => items
            .into_iter()
            .map(|item| serde_json::from_value(item).map_err(D::Error::custom))
            .collect(),
        Value::Object(map) if map.is_empty() => Ok(Vec::new()),
        other => Err(D::Error::custom(format!("expected a list, found {other}"))),
    }
}

/// Read a map that Luau may have encoded as an empty array.
fn flexible_map<'de, D>(deserializer: D) -> Result<Map<String, Value>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error as _;
    match Value::deserialize(deserializer)? {
        Value::Object(map) => Ok(map),
        Value::Array(items) if items.is_empty() => Ok(Map::new()),
        other => Err(D::Error::custom(format!("expected a map, found {other}"))),
    }
}

/// The image reference that a script returns in place of a file.
#[derive(Debug, Deserialize)]
struct ReturnedImage {
    /// The runtime image id.
    id: String,
}

/// One shot as the page module returns it. The fields are those of [`Shot`],
/// with an image reference in place of the file.
#[derive(Debug, Deserialize)]
struct ReturnedShot {
    /// The size name.
    size: String,
    /// The requested inner width in points.
    width: f64,
    /// The requested inner height in points.
    height: f64,
    /// The observed inner width in points.
    actual_width: f64,
    /// The observed inner height in points.
    actual_height: f64,
    /// Pixels for each point.
    scale: f64,
    /// The scroll frame, from 1.
    frame: u32,
    /// The scroll frames of this size.
    frames: u32,
    /// Whether the frames skip content.
    sampled: bool,
    /// The requested scroll offset.
    offset: f64,
    /// The observed scroll offset.
    actual_offset: f64,
    /// Whether the shot is the thumbnail of the page.
    thumbnail: bool,
    /// Whether the shot is a PNG for an export of the config.
    export: bool,
    /// The captured image.
    image: ReturnedImage,
    /// The layout issues of the shot.
    #[serde(deserialize_with = "flexible_seq")]
    issues: Vec<Issue>,
}

/// One page as the page module returns it.
#[derive(Debug, Deserialize)]
struct ReturnedPage {
    /// The page id.
    id: String,
    /// Why the page module could not capture the page.
    #[serde(default)]
    error: Option<String>,
    /// The heading of the viewer.
    group: String,
    /// The label of the page.
    title: String,
    /// What the page shows.
    caption: String,
    /// Words for the filter of the viewer.
    #[serde(deserialize_with = "flexible_seq")]
    tags: Vec<String>,
    /// The fixture of the page, or empty.
    fixture: String,
    /// The params of the fixture.
    #[serde(deserialize_with = "flexible_map")]
    params: Map<String, Value>,
    /// The shots of the page.
    #[serde(deserialize_with = "flexible_seq")]
    shots: Vec<ReturnedShot>,
}

/// The return value of a gallery script.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
struct ReturnedPages(#[serde(deserialize_with = "flexible_seq")] Vec<ReturnedPage>);

/// One layout issue of a shot.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Issue {
    /// The issue kind, such as `overlap`.
    kind: String,
    /// The issue message.
    message: String,
    /// The widgets that the issue names.
    #[serde(deserialize_with = "flexible_seq", default)]
    widgets: Vec<String>,
}

/// How a page compares with the same page of the last gallery.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PageStatus {
    /// The last gallery has no page with this id.
    New,
    /// A shot of the page differs from the last gallery.
    Changed,
    /// Each shot matches the last gallery.
    Unchanged,
}

/// One published image of a page.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Shot {
    /// The size name: a size of the config, or `native`.
    size: String,
    /// The requested inner width in points.
    width: f64,
    /// The requested inner height in points.
    height: f64,
    /// The inner width in points that the app reported.
    actual_width: f64,
    /// The inner height in points that the app reported.
    actual_height: f64,
    /// Pixels for each point.
    scale: f64,
    /// The scroll frame, from 1.
    frame: u32,
    /// The scroll frames of this size.
    frames: u32,
    /// True when the frames skip content between the top and the bottom.
    sampled: bool,
    /// The requested scroll offset in points.
    offset: f64,
    /// The scroll offset in points that the app reported.
    actual_offset: f64,
    /// Whether the shot is the reduced image of the grid.
    thumbnail: bool,
    /// The image file, relative to the gallery directory.
    file: String,
    /// The layout issues of the shot.
    issues: Vec<Issue>,
}

/// One published page.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Page {
    /// The stable page id. It names the image files and the viewer anchor.
    id: String,
    /// The heading of the viewer.
    group: String,
    /// The label of the page.
    title: String,
    /// What the page shows.
    caption: String,
    /// Words for the filter of the viewer.
    tags: Vec<String>,
    /// The fixture of the page, or empty.
    fixture: String,
    /// The params of the fixture.
    params: Map<String, Value>,
    /// The script that declared the page.
    script: String,
    /// How the page compares with the last gallery.
    status: PageStatus,
    /// The shots of the page.
    shots: Vec<Shot>,
}

/// One script or page that did not complete.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Failure {
    /// The script file name.
    script: String,
    /// Why it failed.
    reason: String,
}

/// The published manifest, which the viewer reads.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Manifest {
    /// The title of the viewer.
    title: String,
    /// False for a run of part of the scripts.
    complete: bool,
    /// The window sizes of the config, in order.
    sizes: Vec<GallerySize>,
    /// The size whose shots make the thumbnails.
    index_size: String,
    /// The pages, in script order.
    pages: Vec<Page>,
    /// The ids of the pages of the last gallery that this run did not make.
    #[serde(default)]
    removed: Vec<String>,
    /// The scripts and pages that did not complete.
    #[serde(default)]
    failures: Vec<Failure>,
}

/// Run `edev gallery`.
pub async fn run_gallery(config: GalleryConfig) -> Result<(), EdevError> {
    match config.mode {
        GalleryMode::RenderOnly => render_only(&config),
        GalleryMode::Check => check(&config).await,
        GalleryMode::Capture => capture(&config).await,
    }
}

/// Write the viewer again from the published manifest.
fn render_only(config: &GalleryConfig) -> Result<(), EdevError> {
    let manifest = read_manifest(&config.out_dir)?.ok_or_else(|| {
        EdevError::InvalidArgs(format!(
            "no published gallery at {}",
            config.out_dir.display()
        ))
    })?;
    write_viewer(&config.out_dir, &manifest)?;
    report(&manifest, &config.out_dir);
    if config.open {
        open_index(&config.out_dir.join(INDEX_FILE));
    }
    Ok(())
}

/// Run each page with its assertions, and capture nothing.
async fn check(config: &GalleryConfig) -> Result<(), EdevError> {
    let scripts = gallery_scripts(config)?;
    let mut failed = 0;
    for script in &scripts {
        let name = script_name(script);
        let (_, outcome) = run_script(config, script, true).await?;
        if outcome.success {
            let pages = returned_pages(&outcome).map(|pages| pages.0.len());
            match pages {
                Ok(count) => println!("PASS {name} ({count} pages)"),
                Err(reason) => {
                    failed += 1;
                    println!("FAIL {name}: {reason}");
                }
            }
        } else {
            failed += 1;
            println!(
                "FAIL {name}: {}",
                script_eval_error_message(outcome.error.as_ref(), "script failed")
            );
        }
    }
    if failed > 0 {
        return Err(EdevError::GalleryFailed(format!(
            "{failed} of {} gallery script(s) failed",
            scripts.len()
        )));
    }
    println!("{} gallery script(s) passed", scripts.len());
    Ok(())
}

/// The images of a run that go to fixed paths, by page, size, and frame.
type ExportImages = BTreeMap<(String, String, u32), Vec<u8>>;

/// Capture each script and publish the gallery.
async fn capture(config: &GalleryConfig) -> Result<(), EdevError> {
    let scripts = gallery_scripts(config)?;
    let partial = config.only.is_some();
    let published = if partial {
        sibling(&config.out_dir, "-partial")
    } else {
        config.out_dir.clone()
    };
    let previous = read_manifest(&config.out_dir)?;
    let staging = sibling(&config.out_dir, ".staging");
    remove_dir_if_exists(&staging)?;
    fs::create_dir_all(&staging)?;

    let mut pages: Vec<Page> = Vec::new();
    if config.append
        && let Some(previous) = &previous
    {
        for page in &previous.pages {
            copy_page_files(page, &config.out_dir, &staging)?;
        }
        pages.extend(previous.pages.iter().cloned());
    }
    let mut failures = Vec::new();
    let mut exports = ExportImages::new();
    for script in &scripts {
        let name = script_name(script);
        eprintln!("edev gallery: capturing {name}");
        let (result, outcome) = run_script(config, script, false).await?;
        if !outcome.success {
            failures.push(Failure {
                script: name,
                reason: script_eval_error_message(outcome.error.as_ref(), "script failed"),
            });
            continue;
        }
        let adopted = returned_pages(&outcome).and_then(|returned| {
            let (failed, captured): (Vec<_>, Vec<_>) = returned
                .0
                .into_iter()
                .partition(|page| page.error.is_some());
            for page in failed {
                failures.push(Failure {
                    script: name.clone(),
                    reason: format!("page {}: {}", page.id, page.error.unwrap_or_default()),
                });
            }
            adopt_pages(captured, &name, &result, &outcome, &staging, &mut exports)
        });
        match adopted {
            Ok(adopted) => {
                for page in adopted {
                    pages.retain(|existing| existing.id != page.id);
                    pages.push(page);
                }
            }
            Err(reason) => failures.push(Failure {
                script: name,
                reason,
            }),
        }
    }

    let mut manifest = Manifest {
        title: config.title.clone(),
        complete: !partial,
        sizes: config.spec.sizes.clone(),
        index_size: config.spec.index_size.clone(),
        pages,
        removed: Vec::new(),
        failures,
    };
    validate(&manifest).map_err(EdevError::GalleryFailed)?;
    optimize_jpegs(&staging);
    if let Some(previous) = &previous {
        compare::mark_changes(&mut manifest, previous, &staging, &config.out_dir);
    }
    write_viewer(&staging, &manifest)?;
    publish(&staging, &published)?;
    write_exports(config, &manifest, &exports)?;
    report(&manifest, &published);
    if config.open {
        open_index(&published.join(INDEX_FILE));
    }
    if manifest.failures.is_empty() {
        Ok(())
    } else {
        Err(EdevError::GalleryFailed(format!(
            "{} gallery script(s) failed; the published viewer shows what captured",
            manifest.failures.len()
        )))
    }
}

/// Run one script in its own app session, with the rendered page module.
async fn run_script(
    config: &GalleryConfig,
    script: &Path,
    check: bool,
) -> Result<(CallToolResult, ScriptEvalOutcome), EdevError> {
    let launch = config
        .launch
        .clone()
        .expect("a capture or check run has a launch config");
    let source = fs::read_to_string(script)?;
    let mut modules = load_script_modules(config.module_dir.as_deref())?;
    add_module(&mut modules, &config.spec, check);
    let session = AppSession::start(launch).await?;
    let result = call_script_eval_result(
        &session.client,
        ScriptEvalRequest {
            script: source,
            timeout_ms: Some(config.timeout.as_millis().min(u128::from(u64::MAX)) as u64),
            options: Some(ScriptEvalOptions {
                source_name: Some(script.display().to_string()),
                max_instructions: config.max_instructions,
                args: config.args.clone(),
                modules,
                ..ScriptEvalOptions::default()
            }),
        },
    )
    .await
    .map_err(EdevError::from);
    let result = session.finish(result).await?;
    let outcome = parse_script_eval_outcome(&result).map_err(EdevError::GalleryFailed)?;
    Ok((result, outcome))
}

/// Offer the built-in page module to a script, as `require("edev/gallery")`.
/// In check mode the module runs each page with its assertions and captures
/// nothing.
pub fn add_module(modules: &mut ScriptModules, spec: &GallerySpec, check: bool) {
    modules.insert(MODULE_NAME.to_string(), render_module(spec, check));
}

/// Render the page module with the sizes and exports of the config.
fn render_module(spec: &GallerySpec, check: bool) -> String {
    let sizes = spec
        .sizes
        .iter()
        .map(|size| {
            format!(
                "{{ name = {}, width = {}, height = {} }}",
                luau_string(&size.name),
                size.width,
                size.height
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let exports = spec
        .exports
        .iter()
        .map(|export| {
            format!(
                "{{ page = {}, size = {}, frame = {} }}",
                luau_string(&export.page),
                luau_string(&export.size),
                export.frame
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let literal = format!(
        "{{\n    sizes = {{ {sizes} }},\n    index_size = {},\n    thumbnail_edge = {},\n    \
         check = {check},\n    exports = {{ {exports} }},\n}}",
        luau_string(&spec.index_size),
        spec.thumbnail_edge,
    );
    MODULE_TEMPLATE
        .lines()
        .map(|line| {
            if line.ends_with(CONFIG_MARKER) {
                format!("local CONFIG: Config = {literal}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// Quote `value` as a Luau string literal.
fn luau_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Decode the return value of a script.
fn returned_pages(outcome: &ScriptEvalOutcome) -> Result<ReturnedPages, String> {
    let value = outcome
        .value
        .clone()
        .ok_or_else(|| "the script returned no pages; return gallery.pages({...})".to_string())?;
    serde_json::from_value(value).map_err(|error| format!("the script returned no pages: {error}"))
}

/// Write the images of the returned pages into the staging directory, and
/// keep the exported images in memory.
fn adopt_pages(
    returned: Vec<ReturnedPage>,
    script: &str,
    result: &CallToolResult,
    outcome: &ScriptEvalOutcome,
    staging: &Path,
    exports: &mut ExportImages,
) -> Result<Vec<Page>, String> {
    let blocks = outcome
        .images
        .iter()
        .flatten()
        .map(|image| (image.id.as_str(), image.content_index))
        .collect::<BTreeMap<_, _>>();
    let mut used = BTreeSet::new();
    let mut pages = Vec::new();
    for page in returned {
        if !safe_id(&page.id) {
            return Err(format!(
                "page id \"{}\" must be letters, digits, `-` or `_`",
                page.id
            ));
        }
        let mut shots = Vec::new();
        for shot in page.shots {
            if !used.insert(shot.image.id.clone()) {
                return Err(format!(
                    "page {} returns image {} twice",
                    page.id, shot.image.id
                ));
            }
            let index = blocks.get(shot.image.id.as_str()).ok_or_else(|| {
                format!("page {} returns unknown image {}", page.id, shot.image.id)
            })?;
            let bytes = image_bytes(result, *index)
                .map_err(|reason| format!("page {}: {reason}", page.id))?;
            if shot.export {
                exports.insert((page.id.clone(), shot.size.clone(), shot.frame), bytes);
                continue;
            }
            let file = if shot.thumbnail {
                format!("{}-thumb.jpg", page.id)
            } else {
                format!("{}-{}-{}.jpg", page.id, shot.size, shot.frame)
            };
            fs::write(staging.join(&file), bytes)
                .map_err(|error| format!("cannot write {file}: {error}"))?;
            shots.push(Shot {
                size: shot.size,
                width: shot.width,
                height: shot.height,
                actual_width: shot.actual_width,
                actual_height: shot.actual_height,
                scale: shot.scale,
                frame: shot.frame,
                frames: shot.frames,
                sampled: shot.sampled,
                offset: shot.offset,
                actual_offset: shot.actual_offset,
                thumbnail: shot.thumbnail,
                file,
                issues: shot.issues,
            });
        }
        pages.push(Page {
            id: page.id,
            group: page.group,
            title: page.title,
            caption: page.caption,
            tags: page.tags,
            fixture: page.fixture,
            params: page.params,
            script: script.to_string(),
            status: PageStatus::New,
            shots,
        });
    }
    Ok(pages)
}

/// The bytes of the image content block at `index`.
fn image_bytes(result: &CallToolResult, index: usize) -> Result<Vec<u8>, String> {
    match result.content.get(index) {
        Some(ContentBlock::Image(content)) => content
            .data_bytes()
            .map_err(|error| format!("cannot decode image block {index}: {error}")),
        Some(_) => Err(format!("content block {index} is not an image")),
        None => Err(format!("content block {index} is missing")),
    }
}

/// Whether `id` is safe as a file name and a viewer anchor.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Reject a manifest that a viewer could not present.
fn validate(manifest: &Manifest) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for page in &manifest.pages {
        if !ids.insert(page.id.as_str()) {
            return Err(format!("page id {} appears twice", page.id));
        }
        let mut frames: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
        for shot in page.shots.iter().filter(|shot| !shot.thumbnail) {
            frames
                .entry(shot.size.as_str())
                .or_default()
                .push(shot.frame);
        }
        for (size, mut found) in frames {
            found.sort_unstable();
            let expected = (1..=found.len() as u32).collect::<Vec<_>>();
            if found != expected {
                return Err(format!(
                    "page {} has frames {found:?} at size {size}",
                    page.id
                ));
            }
        }
        let known =
            |name: &str| name == NATIVE_SIZE || manifest.sizes.iter().any(|size| size.name == name);
        if let Some(shot) = page.shots.iter().find(|shot| !known(&shot.size)) {
            return Err(format!(
                "page {} has a shot of unknown size {}",
                page.id, shot.size
            ));
        }
    }
    Ok(())
}

/// Losslessly rewrite each JPEG of `dir` as a progressive image without
/// metadata, when `jpegoptim` is installed.
fn optimize_jpegs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let files = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jpg"))
        .collect::<Vec<_>>();
    if files.is_empty() {
        return;
    }
    let status = Command::new("jpegoptim")
        .args(["--quiet", "--strip-all", "--all-progressive"])
        .args(&files)
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            eprintln!("edev gallery: jpegoptim failed ({status}); images left as captured")
        }
        Err(error) if error.kind() == ErrorKind::NotFound => eprintln!(
            "edev gallery: jpegoptim is not installed; images left as captured \
             (install it with `brew install jpegoptim`)"
        ),
        Err(error) => eprintln!("edev gallery: cannot run jpegoptim: {error}"),
    }
}

/// Write the exported images to their paths. Only a page that this run
/// captured can export.
fn write_exports(
    config: &GalleryConfig,
    manifest: &Manifest,
    exports: &ExportImages,
) -> Result<(), EdevError> {
    for export in &config.spec.exports {
        let key = (export.page.clone(), export.size.clone(), export.frame);
        let Some(bytes) = exports.get(&key) else {
            // A partial run, or a run with a failed script, may not reach the
            // page of an export. Its last image stays in place.
            if config.only.is_some() || !manifest.failures.is_empty() {
                continue;
            }
            return Err(EdevError::GalleryFailed(format!(
                "the run made no shot for the export of page {} at size {} frame {}",
                export.page, export.size, export.frame
            )));
        };
        if let Some(parent) = export.path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&export.path, bytes)?;
        eprintln!("edev gallery: exported {}", export.path.display());
    }
    Ok(())
}

/// The gallery scripts of the config, in natural order.
fn gallery_scripts(config: &GalleryConfig) -> Result<Vec<PathBuf>, EdevError> {
    let entries = fs::read_dir(&config.suite_dir).map_err(|error| {
        EdevError::InvalidArgs(format!(
            "cannot read the gallery directory {}: {error}",
            config.suite_dir.display()
        ))
    })?;
    let mut scripts = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "luau"))
        .filter(|path| {
            config
                .only
                .as_deref()
                .is_none_or(|only| script_name(path).contains(only))
        })
        .collect::<Vec<_>>();
    scripts.sort_by_key(|path| natural_key(&script_name(path)));
    if scripts.is_empty() {
        return Err(EdevError::InvalidArgs(format!(
            "no gallery scripts in {}{}",
            config.suite_dir.display(),
            config
                .only
                .as_deref()
                .map(|only| format!(" match \"{only}\""))
                .unwrap_or_default()
        )));
    }
    Ok(scripts)
}

/// The file name of a script.
fn script_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A sort key that orders `9_a` before `10_a`.
fn natural_key(name: &str) -> Vec<(u64, String)> {
    let mut key = Vec::new();
    let mut digits = String::new();
    let mut text = String::new();
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            if !text.is_empty() {
                key.push((u64::MAX, mem::take(&mut text)));
            }
            digits.push(ch);
        } else {
            if !digits.is_empty() {
                key.push((digits.parse().unwrap_or(u64::MAX), String::new()));
                digits.clear();
            }
            text.push(ch);
        }
    }
    if !digits.is_empty() {
        key.push((digits.parse().unwrap_or(u64::MAX), String::new()));
    }
    if !text.is_empty() {
        key.push((u64::MAX, text));
    }
    key
}

/// `path` with `suffix` added to its last component.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Read the manifest of a published gallery, if there is one.
fn read_manifest(dir: &Path) -> Result<Option<Manifest>, EdevError> {
    let path = dir.join(MANIFEST_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map(Some).map_err(|error| {
            EdevError::GalleryFailed(format!("cannot read {}: {error}", path.display()))
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Copy the image files of a published page into the staging directory.
fn copy_page_files(page: &Page, from: &Path, to: &Path) -> Result<(), EdevError> {
    for shot in &page.shots {
        fs::copy(from.join(&shot.file), to.join(&shot.file))?;
    }
    Ok(())
}

/// Write the manifest and the viewer into `dir`.
fn write_viewer(dir: &Path, manifest: &Manifest) -> Result<(), EdevError> {
    let json = serde_json::to_string_pretty(manifest)
        .map_err(|error| EdevError::GalleryFailed(format!("cannot encode manifest: {error}")))?;
    fs::write(dir.join(MANIFEST_FILE), format!("{json}\n"))?;
    fs::write(dir.join(INDEX_FILE), viewer::render_index(manifest, &json))?;
    Ok(())
}

/// Replace `published` with `staging`, and restore it when the swap fails.
fn publish(staging: &Path, published: &Path) -> Result<(), EdevError> {
    let previous = sibling(published, ".previous");
    remove_dir_if_exists(&previous)?;
    if published.exists() {
        fs::rename(published, &previous)?;
    }
    if let Err(error) = fs::rename(staging, published) {
        if previous.exists() {
            fs::rename(&previous, published)?;
        }
        return Err(error.into());
    }
    remove_dir_if_exists(&previous)
}

/// Remove `dir` and its contents, if it exists.
fn remove_dir_if_exists(dir: &Path) -> Result<(), EdevError> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Print a summary of the run.
fn report(manifest: &Manifest, published: &Path) {
    let count = |status| {
        manifest
            .pages
            .iter()
            .filter(|page| page.status == status)
            .count()
    };
    let shots: usize = manifest.pages.iter().map(|page| page.shots.len()).sum();
    println!(
        "{} pages, {shots} images: {} new, {} changed, {} unchanged, {} removed",
        manifest.pages.len(),
        count(PageStatus::New),
        count(PageStatus::Changed),
        count(PageStatus::Unchanged),
        manifest.removed.len()
    );
    for page in manifest
        .pages
        .iter()
        .filter(|page| page.status != PageStatus::Unchanged)
    {
        let status = match page.status {
            PageStatus::New => "new",
            PageStatus::Changed => "changed",
            PageStatus::Unchanged => "unchanged",
        };
        println!("  {status:<9} {}", page.id);
    }
    for id in &manifest.removed {
        println!("  removed   {id}");
    }
    for failure in &manifest.failures {
        println!("  FAILED    {}: {}", failure.script, failure.reason);
    }
    println!("{}", published.join(INDEX_FILE).display());
}

/// Open the viewer in the default browser.
fn open_index(index: &Path) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if let Err(error) = Command::new(opener).arg(index).status() {
        eprintln!("edev gallery: cannot open {}: {error}", index.display());
    }
}

#[cfg(test)]
mod tests;
