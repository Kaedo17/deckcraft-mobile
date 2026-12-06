#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The built-in file browser: listing and clamps (pure logic), and the routing that serves a
//! file request over the host's app-private storage when the host has no system dialog.

use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::channel;

use serde_json::json;

use super::file_browser::{BrowserRequest, Entry, FileBrowser, Note, PickerView, Roots, Step, cancel, close, list_dir, type_glyph, up_from};
use super::icons;
use crate::{Services, SlideApp, UiState};
use deckcraft_engine::Session;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deckcraft-ui-browser-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn exts(e: &[&str]) -> Vec<String> {
    e.iter().map(|x| x.to_string()).collect()
}

fn open_request() -> BrowserRequest {
    BrowserRequest::Open { title: "Open presentation".into(), exts: exts(&["deckcraft"]) }
}

/// Folders come first, then the files of the chosen type (any case), each by name; hidden
/// entries and other types are left out, and a big folder is cut off and says so.
#[test]
fn listing_filters_sorts_and_caps() {
    let dir = scratch("list");
    for f in ["b.deckcraft", "A.DECKCRAFT", "notes.txt", ".hidden.deckcraft", "c.deck"] {
        std::fs::write(dir.join(f), b"x").unwrap();
    }
    std::fs::create_dir(dir.join("zeta")).unwrap();
    std::fs::create_dir(dir.join(".git")).unwrap();
    let l = list_dir(&dir, &exts(&["deckcraft"]), 100).unwrap();
    let names: Vec<&str> = l.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["zeta", "A.DECKCRAFT", "b.deckcraft"], "folders first, then the chosen type (any case) by name; .deck is another type here");
    assert!(!l.truncated);
    assert_eq!(list_dir(&dir, &exts(&["*"]), 100).unwrap().entries.len(), 5, "the files plus the folder");
    let capped = list_dir(&dir, &exts(&["deckcraft"]), 2).unwrap();
    assert_eq!(capped.entries.len(), 2);
    assert!(capped.truncated);
    assert!(list_dir(&dir.join("missing"), &exts(&["*"]), 10).is_err(), "an unreadable folder is an error, not a panic");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Save in the browser: a typed folder is opened, a bare name gets the chosen type's
/// extension, and an existing file is replaced only on the second OK.
#[test]
fn save_adds_the_extension_and_asks_before_replacing() {
    let dir = scratch("save");
    std::fs::create_dir(dir.join("drafts")).unwrap();
    std::fs::write(dir.join("drafts").join("old.deckcraft"), b"x").unwrap();
    let (send, _rx) = channel();
    let mut b = FileBrowser::new(
        BrowserRequest::Save { title: "Save As".into(), name: "Presentation.deckcraft".into(), exts: exts(&["deckcraft", "pptx"]) },
        dir.clone(),
        None,
        send,
    );
    b.name = "drafts".into();
    assert_eq!(b.accept(), Step::Stay);
    assert_eq!(b.dir, dir.join("drafts"));
    b.name = "novel".into();
    assert_eq!(b.accept(), Step::Pick(dir.join("drafts").join("novel.deckcraft")));
    b.name = "old".into();
    assert_eq!(b.accept(), Step::Stay, "the first OK asks before replacing");
    assert_eq!(b.accept(), Step::Pick(dir.join("drafts").join("old.deckcraft")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Up one level" stays inside the shown root: the parent while it is still under the root,
/// and none at the root's top.
#[test]
fn up_from_stops_at_the_root() {
    let root = Path::new("/data/user/0/ai.storyteller.deckcraft/files/DeckCraft");
    assert_eq!(up_from(root, &root.join("Documents").join("drafts")), Some(root.join("Documents")));
    assert_eq!(up_from(root, &root.join("Documents")), Some(root.to_path_buf()));
    assert_eq!(up_from(root, root), None, "the root's top has no Up");
    // a root that isn't a parent of dir (defensive): no Up rather than an escape
    assert_eq!(up_from(root, Path::new("/storage/emulated/0")), None);
}

/// A folder this browser may open is under its app root, or — when the host offers shared
/// storage — under that root too; a path that merely starts with the same text but is a sibling
/// directory is not inside either.
#[test]
fn inside_root_accepts_only_the_root() {
    let root = Path::new("/data/user/0/ai.storyteller.deckcraft/files/DeckCraft");
    let (send, _rx) = channel();
    let b = FileBrowser::new(open_request(), root.join("Documents"), Some(Roots { app: root.to_path_buf(), shared: None }), send);
    assert!(b.inside_root(&root.join("Documents")), "a folder under the root");
    assert!(b.inside_root(root), "the root itself is a folder the browser may show");
    assert!(!b.inside_root(Path::new("/data/user/0/ai.storyteller.deckcraft/other")));
    assert!(!b.inside_root(Path::new("/data/user/0/ai.storyteller.deckcraft/files/DeckCraft-x")), "a sibling that shares a prefix");
    assert!(!b.inside_root(Path::new("/etc")));
    let shared = Path::new("/storage/emulated/0");
    let (send, _rx) = channel();
    let b =
        FileBrowser::new(open_request(), shared.join("Download"), Some(Roots { app: root.to_path_buf(), shared: Some(shared.to_path_buf()) }), send);
    assert!(b.inside_root(&shared.join("Download")), "a folder under shared storage");
    assert!(!b.inside_root(Path::new("/storage/emulated/0-x")), "a sibling of shared storage shares a prefix but is not inside it");
    assert!(!b.inside_root(Path::new("/etc")));
}

/// Android (no system dialog, the host's app-private storage recorded): Save As serves the
/// request in the built-in browser over that storage instead of answering none — the browser
/// is clamped to the host's root, starts in its Documents, and its answer saves the file.
#[test]
fn app_files_dir_serves_save_as_in_the_browser() {
    let base = scratch("android-route");
    std::fs::create_dir_all(base.join("Documents")).unwrap();
    let mut h = crate::test_harness::harness_with(
        Session::new(),
        Services { app_files_dir: Some(base.clone()), ..Default::default() },
        egui_kittest::Harness::builder(),
        // The production native host: picks answer Cancelled (the built-in browser is the only
        // picker, as on Android) and reads and writes go to the file system, so the browser's
        // answer lands a real file where the harness's scripted host would keep it in memory.
        |platform| {
            platform.host = craft::host::Host::builder(craft::host::AppInfo {
                id: "deckcraft",
                name: crate::flavor::app_name(),
                version: crate::flavor::version(),
            })
            .files(Arc::new(craft::host::NoPickFiles::default()))
            .build();
        },
    );
    {
        let app = h.state_mut();
        app.session.execute("file.new", &json!({})).unwrap();
        app.save_as_dialog("deckcraft");
        let b = app.file_browser.open.as_ref().expect("the built-in browser serves the request");
        assert_eq!(b.roots.as_ref().map(|r| r.app.clone()), Some(base.clone()), "clamped to the host's root");
        assert_eq!(b.dir, base.join("Documents"), "starts in the app's Documents");
        assert_eq!(b.name, "Presentation1.deckcraft", "the save name pre-fills the field (the new document's title)");
    }
    let app = h.state_mut();
    assert!(app.session.active().is_some_and(|d| d.path.is_none()), "the pick is pending: nothing saved yet");
    let path = base.join("Documents").join("novel.deckcraft");
    {
        let b = app.file_browser.open.as_mut().unwrap();
        b.name = "novel".into();
        assert_eq!(b.accept(), Step::Pick(path.clone()), "the typed name is picked");
    }
    close(app, Some(path));
    app.poll_file_browser();
    let saved = base.join("Documents").join("novel.deckcraft");
    assert!(saved.is_file(), "the answer saves into the browser's Documents");
    assert_eq!(app.session.active().and_then(|d| d.path.clone()).unwrap_or_default(), saved.to_string_lossy().as_ref());
    assert_eq!(app.ui.recent.first().map(String::as_str), Some(saved.to_string_lossy().as_ref()), "the saved file leads the recent list");
    let _ = std::fs::remove_dir_all(&base);
}

/// No app-private storage (a bare host): today's behaviour — no browser opens and the request
/// answers none.
#[test]
fn no_app_files_dir_answers_none_without_a_browser() {
    let mut h = crate::test_harness::harness_with(Session::new(), Services::default(), egui_kittest::Harness::builder(), |_| {});
    let app = h.state_mut();
    app.session.execute("file.new", &json!({})).unwrap();
    app.save_as_dialog("deckcraft");
    assert!(app.file_browser.open.is_none(), "no browser without a host's root");
    app.poll_file_browser();
    assert!(app.pending_follow.is_none(), "nothing was pending");
    assert!(app.session.active().is_some_and(|d| d.path.is_none()), "nothing was saved");
}

/// Cancel (Escape, the button or the window's X) closes the browser and answers none:
/// nothing is saved.
#[test]
fn cancelling_the_browser_answers_none() {
    let base = scratch("cancel");
    std::fs::create_dir_all(base.join("Documents")).unwrap();
    let mut h = crate::test_harness::harness_with(
        Session::new(),
        Services { app_files_dir: Some(base.clone()), ..Default::default() },
        egui_kittest::Harness::builder(),
        |_| {},
    );
    let app = h.state_mut();
    app.session.execute("file.new", &json!({})).unwrap();
    app.save_as_dialog("deckcraft");
    assert!(app.file_browser.open.is_some());
    cancel(app);
    assert!(app.file_browser.open.is_none());
    app.poll_file_browser();
    assert!(app.pending_follow.is_none(), "the cancelled request is gone");
    assert!(app.session.active().is_some_and(|d| d.path.is_none()), "nothing was saved");
    let _ = std::fs::remove_dir_all(&base);
}

/// Navigation is clamped inside the host's roots: a typed pick outside both is refused as not
/// found, a folder jump outside lands on the top of the root the browser is in, and each root's
/// top has no Up. A pick under shared storage (once entered) is taken.
#[test]
fn a_pick_outside_the_root_is_refused_and_clamped() {
    let base = scratch("clamp");
    std::fs::create_dir_all(base.join("Documents")).unwrap();
    let shared = scratch("clamp-shared");
    std::fs::create_dir_all(shared.join("Download")).unwrap();
    std::fs::write(shared.join("out.deckcraft"), b"x").unwrap();
    let (send, _rx) = channel();
    let mut b = FileBrowser::new(open_request(), base.join("Documents"), Some(Roots { app: base.clone(), shared: Some(shared.clone()) }), send);
    b.name = "/etc/passwd".into();
    assert_eq!(b.accept(), Step::Stay);
    assert_eq!(b.note, Note::NotFound("/etc/passwd".into()), "outside both roots: not found");
    b.navigate(base.parent().unwrap().to_path_buf());
    assert_eq!(b.dir, base, "a folder outside the roots lands on the app root's top");
    assert_eq!(b.up_target(), None, "the app root's top has no Up");
    // From shared storage, the same jump lands on shared storage's top, not the app tree's.
    assert!(b.open_shared(true), "the browser may enter shared storage while the grant holds");
    assert_eq!(b.dir, shared.clone());
    b.navigate(shared.join("Download"));
    assert_eq!(b.up_target(), Some(shared.clone()), "shared storage's Download climbs to its own root");
    b.navigate(Path::new("/etc").to_path_buf());
    assert_eq!(b.dir, shared.clone(), "the fallback is the root the browser is in");
    assert_eq!(b.up_target(), None, "shared storage's top has no Up");
    b.name = "out.deckcraft".into();
    assert_eq!(b.accept(), Step::Pick(shared.join("out.deckcraft")), "a pick under shared storage is taken");
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&shared);
}

/// "Up one level" stays inside the root the browser is in: under shared storage it climbs to
/// `/storage/emulated/0` and stops there instead of the app tree's root.
#[test]
fn up_stops_at_the_root_the_browser_is_in() {
    let app = Path::new("/data/user/0/ai.storyteller.deckcraft/files/DeckCraft");
    let shared = Path::new("/storage/emulated/0");
    let (send, _rx) = channel();
    let mut b =
        FileBrowser::new(open_request(), shared.join("Download"), Some(Roots { app: app.to_path_buf(), shared: Some(shared.to_path_buf()) }), send);
    assert_eq!(b.up_target(), Some(shared.to_path_buf()), "shared storage's Download climbs to its own root");
    b.navigate(shared.to_path_buf());
    assert_eq!(b.up_target(), None, "shared storage's top has no Up");
    b.navigate(shared.join("Documents"));
    assert_eq!(b.up_target(), Some(shared.to_path_buf()));
}

/// The switcher's "Shared storage" tap: it navigates only while the host says the grant is
/// held, and otherwise stays put with a note that explains the ask.
#[test]
fn the_switcher_enters_shared_storage_only_with_the_grant() {
    let base = scratch("grant");
    let shared = scratch("grant-shared");
    std::fs::create_dir_all(base.join("Documents")).unwrap();
    let (send, _rx) = channel();
    let mut b = FileBrowser::new(open_request(), base.join("Documents"), Some(Roots { app: base.clone(), shared: Some(shared.clone()) }), send);
    assert!(!b.open_shared(false), "without the grant the switcher does not navigate");
    assert_eq!(b.dir, base.join("Documents"), "the browser stays where it was");
    assert_eq!(b.note, Note::Grant, "the ask explains itself");
    assert!(b.open_shared(true), "with the grant the switcher enters shared storage");
    assert_eq!(b.dir, shared.clone());
    assert_eq!(b.note, Note::None);
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&shared);
}

/// No shared root (a host that offers only the app's storage): the browser has no second root
/// to switch to, and the switcher's tap does nothing.
#[test]
fn no_shared_root_offers_no_second_root() {
    let base = scratch("no-shared");
    let (send, _rx) = channel();
    let mut b = FileBrowser::new(open_request(), base.clone(), Some(Roots { app: base.clone(), shared: None }), send);
    assert!(!b.open_shared(true), "no shared root: nothing to enter, grant or not");
    assert_eq!(b.dir, base.clone(), "the browser stays in the app's storage");
    assert_eq!(b.note, Note::None);
    let _ = std::fs::remove_dir_all(&base);
}

/// A host that offers shared storage hands it to the browser as its second root; the app-private
/// root and start stay as they were.
#[test]
fn a_shared_root_offered_by_the_host_reaches_the_browser() {
    let base = scratch("shared-route");
    let shared = scratch("shared-route-shared");
    std::fs::create_dir_all(base.join("Documents")).unwrap();
    let mut h = crate::test_harness::harness_with(
        Session::new(),
        Services { app_files_dir: Some(base.clone()), shared_storage_root: Some(shared.clone()), ..Default::default() },
        egui_kittest::Harness::builder(),
        |_| {},
    );
    let app = h.state_mut();
    app.session.execute("file.new", &json!({})).unwrap();
    app.save_as_dialog("deckcraft");
    let b = app.file_browser.open.as_ref().expect("the built-in browser serves the request");
    assert_eq!(b.roots.as_ref().map(|r| r.shared.clone()), Some(Some(shared.clone())), "shared storage is the browser's second root");
    assert_eq!(b.dir, base.join("Documents"), "and it still starts in the app's Documents");
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&shared);
}

/// A highlighted entry takes its name into the file name field; folders stay highlighted only.
#[test]
fn selecting_an_entry_names_a_file() {
    let dir = scratch("select");
    std::fs::write(dir.join("talk.deckcraft"), b"x").unwrap();
    std::fs::create_dir(dir.join("slides")).unwrap();
    let (send, _rx) = channel();
    let mut b = FileBrowser::new(open_request(), dir.clone(), None, send);
    b.select(&Entry { name: "talk.deckcraft".into(), path: dir.join("talk.deckcraft"), dir: false });
    assert_eq!(b.name, "talk.deckcraft", "a file's name goes into the name field");
    b.select(&Entry { name: "slides".into(), path: dir.join("slides"), dir: true });
    assert_eq!(b.name, "talk.deckcraft", "a folder keeps the typed name");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The View dropdown's four modes round-trip through the names `ui.json` keeps; a name that isn't
/// one of them is the list view.
#[test]
fn the_view_modes_round_trip_and_an_unknown_name_is_the_list() {
    assert_eq!(PickerView::ALL, [PickerView::List, PickerView::Small, PickerView::Medium, PickerView::Large]);
    assert_eq!(PickerView::List.label(), "List");
    assert_eq!(PickerView::Large.label(), "Large icons");
    for v in PickerView::ALL {
        assert_eq!(PickerView::from_name(v.name()), v, "{} must persist as {}", v.label(), v.name());
    }
    assert_eq!(PickerView::from_name(""), PickerView::List);
    assert_eq!(PickerView::from_name("icons-4000"), PickerView::List);
}

/// A grid fits as many columns as its cells allow; a list is one column of rows; a width that
/// isn't usable is one column, never zero. Rows follow the columns.
#[test]
fn the_grid_columns_and_rows_fit_the_width() {
    let dialog = 620.0;
    assert_eq!(PickerView::List.cell(dialog).cols, 1, "a list is one column of rows");
    assert_eq!(PickerView::Small.cell(dialog).cols, 5);
    assert_eq!(PickerView::Medium.cell(dialog).cols, 4);
    assert_eq!(PickerView::Large.cell(dialog).cols, 3);
    assert_eq!(PickerView::Medium.cell(dialog).width, dialog / 4.0, "the columns split the width evenly");
    assert_eq!(PickerView::Medium.rows(10, dialog), 3, "10 entries in 4 columns is 3 rows");
    assert_eq!(PickerView::Medium.rows(0, dialog), 0, "an empty folder is no rows");
    for v in PickerView::ALL {
        assert_eq!(v.cell(0.0).cols, 1, "no width means one column");
        assert_eq!(v.cell(10.0).cols, 1, "a width narrower than one cell still shows a column");
        assert_eq!(v.cell(f32::NAN).cols, 1, "a damaged layout does not divide by zero or ask for a million columns");
        assert_eq!(v.rows(5, f32::NAN), 5, "and the entries still get rows");
        assert!(v.cell(dialog).height > 0.0 && v.cell(dialog).glyph > 0.0, "a cell is a real box");
    }
    assert!(PickerView::Large.cell(dialog).glyph > PickerView::Small.cell(dialog).glyph, "Large draws a bigger glyph");
    assert!(PickerView::Small.cell(dialog).height < PickerView::Large.cell(dialog).height, "and a shorter row");
}

/// The icon is the entry's type, drawn from DeckCraft's own icons — never a picture of the file.
#[test]
fn the_glyph_names_each_entries_type_any_case() {
    assert_eq!(type_glyph(true, Path::new("slides")), icons::Icon::Folder, "a folder is a folder");
    assert_eq!(type_glyph(false, Path::new("talk.deckcraft")), icons::Icon::Slide);
    assert_eq!(type_glyph(false, Path::new("talk.PPTX")), icons::Icon::Slide, "any case");
    assert_eq!(type_glyph(false, Path::new("outline.txt")), icons::Icon::Slide, "an outline a presentation is made from");
    assert_eq!(type_glyph(false, Path::new("photo.PNG")), icons::Icon::Image);
    assert_eq!(type_glyph(false, Path::new("clip.mp4")), icons::Icon::Video);
    assert_eq!(type_glyph(false, Path::new("voice.MP3")), icons::Icon::Audio);
    assert_eq!(type_glyph(false, Path::new("corporate.thmx")), icons::Icon::Themes);
    assert_eq!(type_glyph(false, Path::new("face.ttf")), icons::Icon::Fonts);
    assert_eq!(type_glyph(false, Path::new("data.csv")), icons::Icon::Table);
    assert_eq!(type_glyph(false, Path::new("notes")), icons::Icon::File, "no extension");
    assert_eq!(type_glyph(false, Path::new("thing.xyz")), icons::Icon::File, "an unknown type");
}

/// A grid lists the same entries as a list, in fewer rows, and the view only counts as chosen
/// when the person picks it (so the remembered view is not overwritten by an opening frame).
#[test]
fn a_grid_lists_the_same_entries_in_fewer_rows() {
    let dir = scratch("view");
    for f in ["a.deckcraft", "b.deckcraft", "c.deckcraft", "d.deckcraft", "e.deckcraft"] {
        std::fs::write(dir.join(f), b"x").unwrap();
    }
    let (send, _rx) = channel();
    let mut b = FileBrowser::new(open_request(), dir.clone(), None, send);
    assert_eq!(b.view, PickerView::List, "a browser opens in the list view until told otherwise");
    assert!(!b.view_dirty);
    let n = b.listing.as_ref().unwrap().entries.len();
    assert_eq!(n, 5);
    assert_eq!(b.view.rows(n, 620.0), 5, "the list shows one row per entry");
    b.view = PickerView::Medium;
    assert_eq!(b.view.rows(n, 620.0), 2, "the same entries in four columns is two rows");
    assert!(!b.view_dirty, "only the person's choice marks the view as chosen");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The view the browser was browsed in is the view the next one opens in, in `ui.json` as
/// `pickerView`; a damaged value is bounded back to `list`.
#[test]
fn the_ui_state_remembers_the_picker_view() {
    let mut ui = UiState::default();
    assert_eq!(ui.picker_view, "list", "the default is the list view");
    ui.picker_view = "large".into();
    assert_eq!(ui.clone().sanitized().picker_view, "large");
    ui.picker_view = "icons-4000".into();
    assert_eq!(ui.clone().sanitized().picker_view, "list");
    ui.picker_view = "x".repeat(4000);
    ui = ui.sanitized();
    assert_eq!(ui.picker_view, "list", "a damaged field is bounded, not trusted");
    let json = serde_json::to_value(&ui).unwrap();
    assert_eq!(json["pickerView"], "list", "persisted as pickerView");
    let read: UiState = serde_json::from_str("{}").unwrap();
    assert_eq!(read.picker_view, "list", "a file without it opens in the list view");
}

/// The shared-storage listing drawn through real egui, at the device's screen size: entering
/// "Shared storage" shows every folder, each on its own row down the list — not one folder at
/// the top with the rest of the box blank (the on-device bug). Set `DECKCRAFT_BROWSER_DUMP=1` to
/// save the picture and dump the drawn texts and filled rects while investigating.
/// A Save As browser entered into a shared root holding `folders`: the app-private directory and
/// the shared root, both scratch, with the browser open on the shared root, on a harness sized to
/// the device's viewport.
fn shared_storage_browser(tag: &str, folders: &[&str]) -> (egui_kittest::Harness<'static, SlideApp>, PathBuf, PathBuf) {
    let app_dir = scratch(&format!("render-{tag}-app"));
    let shared = scratch(&format!("render-{tag}-shared"));
    std::fs::create_dir_all(app_dir.join("Documents")).unwrap();
    for name in folders {
        std::fs::create_dir(shared.join(name)).unwrap();
    }
    let mut h = crate::test_harness::harness_with(
        Session::new(),
        Services {
            app_files_dir: Some(app_dir.clone()),
            shared_storage_root: Some(shared.clone()),
            shared_storage_granted: Some(std::sync::Arc::new(|| true)),
            ..Default::default()
        },
        egui_kittest::Harness::builder().with_size(egui::vec2(904.0, 406.0)).with_accessibility_check(false),
        |_| {},
    );
    {
        let app = h.state_mut();
        app.session.execute("file.new", &json!({})).unwrap();
        app.save_as_dialog("deckcraft");
        let b = app.file_browser.open.as_mut().expect("the built-in browser serves the request");
        assert!(b.open_shared(true), "the Shared storage tap enters the shared root");
        assert_eq!(b.listing.as_ref().unwrap().entries.len(), folders.len(), "the shared root's folders are listed");
    }
    (h, app_dir, shared)
}

const FOLDERS: [&str; 10] = ["Android", "DCIM", "Documents", "Download", "Movies", "Music", "Notifications", "Pictures", "Podcasts", "Ringtones"];

#[test]
fn the_shared_storage_listing_draws_every_folder_down_the_list() {
    let (mut h, app_dir, shared) = shared_storage_browser("list", &FOLDERS);
    // The device's screen, landscape as the app locks it: 2712×1220 px at 480dpi is 904×406
    // points. The browser's text fields and combos predate the accessible-name convention and
    // lack one; this test is about the listing's geometry, not the a11y tree.
    h.run_steps(3);

    if std::env::var("DECKCRAFT_BROWSER_DUMP").is_ok() {
        let path = std::env::temp_dir().join("deckcraft-browser-repro.png");
        match h.render() {
            Ok(img) => {
                let _ = img.save(&path);
                eprintln!("saved {}", path.display());
            }
            Err(e) => eprintln!("render failed: {e}"),
        }
        for s in h.output().shapes.iter() {
            match &s.shape {
                egui::Shape::Text(t) => eprintln!("TEXT {:?} at {:?} clip {:?}", t.galley.text(), t.pos, s.clip_rect),
                egui::Shape::Rect(r) => eprintln!("RECT {:?} fill {:?}", r.rect, r.fill),
                _ => {}
            }
        }
    }

    // Every folder is drawn, each on its own row below the last: the listing spreads down the
    // box instead of stacking at the top.
    let texts: Vec<(String, f32)> = h
        .output()
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.pos.y)),
            _ => None,
        })
        .collect();
    let mut ys = Vec::with_capacity(FOLDERS.len());
    for name in FOLDERS {
        let (_, y) = texts.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("the {name} folder is drawn in the listing"));
        ys.push(*y);
    }
    for pair in ys.windows(2) {
        assert!(pair[1] > pair[0], "each folder is a row below the last: {ys:?}");
    }
    assert!(ys.last().unwrap() - ys.first().unwrap() > 24.0, "the rows spread down the list, not stacked at the top: {ys:?}");
    let _ = std::fs::remove_dir_all(&app_dir);
    let _ = std::fs::remove_dir_all(&shared);
}

/// The icon views share the listing's row loop: the same single-band bug stacked every grid cell
/// into one band, drawing all ten folders at a single y with their cells off past the right edge.
/// At the device's viewport a Medium row holds several cells, so the folders must land on more
/// than one row down the box.
#[test]
fn the_grid_listing_draws_its_cells_in_more_than_one_row() {
    let (mut h, app_dir, shared) = shared_storage_browser("grid", &FOLDERS);
    {
        let app = h.state_mut();
        let b = app.file_browser.open.as_mut().expect("the built-in browser serves the request");
        b.view = PickerView::Medium;
    }
    h.run_steps(3);

    let names: Vec<(String, f32)> = h
        .output()
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.pos.y)),
            _ => None,
        })
        .filter(|(n, _)| FOLDERS.contains(&n.as_str()))
        .collect();
    for name in FOLDERS {
        assert!(names.iter().any(|(n, _)| n == name), "the {name} folder is drawn in the listing");
    }
    let mut ys: Vec<f32> = names.iter().map(|(_, y)| *y).collect();
    ys.sort_by(f32::total_cmp);
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    assert!(ys.len() >= 2, "the grid cells occupy more than one row down the list: {names:?}");
    let _ = std::fs::remove_dir_all(&app_dir);
    let _ = std::fs::remove_dir_all(&shared);
}
