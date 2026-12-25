//! The shelf: files and folders collected from anywhere, to copy or move together later.
//!
//! - Items are paths only; nothing is copied until an action runs ("Copy here", "Move here", or
//!   dragging items out of the shelf).
//! - Items that no longer exist stay listed as missing until removed. Existence is rechecked on a
//!   background thread (on activation, after file operations, when the shelf opens).
//! - Items moved out of the shelf leave it once the move is done; copies stay.
//! - Kept across restarts in `%APPDATA%\Arke\shelf.json`, read and written on background threads
//!   only (like the folder views; see `folder_views.rs` for why it isn't in `settings.json`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arke_core::Fs;
use gpui::{App, AppContext, Context, Entity, Global, Task};
use serde::{Deserialize, Serialize};

use crate::folder_views::folder_key;

/// A burst of changes becomes one write.
const SAVE_DELAY: Duration = Duration::from_millis(400);
/// Most items kept; adding past this drops the oldest.
pub(crate) const MAX_ITEMS: usize = 2000;
/// Written into the file so a later format can tell old files apart.
const FILE_VERSION: u32 = 2;

/// One item on the shelf.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShelfItem {
    pub(crate) path: PathBuf,
    #[serde(default)]
    pub(crate) is_dir: bool,
    /// Gone from its folder at the last check (not stored)
    #[serde(skip)]
    pub(crate) missing: bool,
}

/// Recursive search rule for a smart shelf.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SmartShelfRule {
    #[serde(default, alias = "root", deserialize_with = "deserialize_roots")]
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) query: String,
}

fn deserialize_roots<'de, D>(deserializer: D) -> Result<Vec<PathBuf>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Roots {
        Many(Vec<PathBuf>),
        One(PathBuf),
    }

    Ok(match Roots::deserialize(deserializer)? {
        Roots::Many(roots) => roots,
        Roots::One(root) => vec![root],
    })
}

/// The items themselves, without GPUI or files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Shelf {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) items: Vec<ShelfItem>,
    #[serde(default)]
    manual_items: Vec<ShelfItem>,
    #[serde(default)]
    pub(crate) smart_rule: Option<SmartShelfRule>,
}

impl Default for Shelf {
    fn default() -> Self {
        Self::named("default".to_owned(), "Shelf".to_owned())
    }
}

impl Shelf {
    fn named(id: String, name: String) -> Self {
        Self {
            id,
            name,
            items: Vec::new(),
            manual_items: Vec::new(),
            smart_rule: None,
        }
    }

    pub(crate) fn items(&self) -> &[ShelfItem] {
        &self.items
    }

    pub(crate) const fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn position(&self, path: &Path) -> Option<usize> {
        let key = folder_key(path);
        self.items.iter().position(|i| folder_key(&i.path) == key)
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.position(path).is_some()
    }

    /// Adds items in order, skipping ones already there (same path in any case or spelling).
    /// Returns how many were new. Past [`MAX_ITEMS`] the oldest go.
    pub(crate) fn add(&mut self, paths: impl IntoIterator<Item = (PathBuf, bool)>) -> usize {
        let mut seen_items: HashSet<String> =
            self.items.iter().map(|i| folder_key(&i.path)).collect();
        let mut seen_manual: HashSet<String> = self
            .manual_items
            .iter()
            .map(|i| folder_key(&i.path))
            .collect();
        let mut added = 0;
        for (path, is_dir) in paths {
            let key = folder_key(&path);
            if seen_manual.insert(key.clone()) {
                let item = ShelfItem {
                    path,
                    is_dir,
                    missing: false,
                };
                if seen_items.insert(key) {
                    self.items.push(item.clone());
                }
                self.manual_items.push(item);
                added += 1;
            }
        }
        let over = self.items.len().saturating_sub(MAX_ITEMS);
        self.items.drain(..over);
        let retained: HashSet<String> = self
            .items
            .iter()
            .map(|item| folder_key(&item.path))
            .collect();
        self.manual_items
            .retain(|item| retained.contains(&folder_key(&item.path)));
        added
    }

    /// Removes one item. Returns whether it was there.
    pub(crate) fn remove(&mut self, path: &Path) -> bool {
        let Some(ix) = self.position(path) else {
            return false;
        };
        self.items.remove(ix);
        self.manual_items
            .retain(|item| folder_key(&item.path) != folder_key(path));
        true
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.manual_items.clear();
    }

    fn set_smart_items(&mut self, found: impl IntoIterator<Item = (PathBuf, bool)>) -> bool {
        let before = self.items.clone();
        let manual_over = self.manual_items.len().saturating_sub(MAX_ITEMS);
        self.manual_items.drain(..manual_over);
        self.items = self.manual_items.clone();
        let mut seen: HashSet<String> = self.items.iter().map(|i| folder_key(&i.path)).collect();
        for (path, is_dir) in found {
            if self.items.len() >= MAX_ITEMS {
                break;
            }
            if seen.insert(folder_key(&path)) {
                self.items.push(ShelfItem {
                    path,
                    is_dir,
                    missing: false,
                });
            }
        }
        self.items != before
    }

    /// Paths of the items that still exist, for copying or moving.
    pub(crate) fn present(&self) -> Vec<PathBuf> {
        self.items
            .iter()
            .filter(|i| !i.missing)
            .map(|i| i.path.clone())
            .collect()
    }

    /// Applies an existence check: `found` holds each checked item's key ([`folder_key`], made by
    /// the checking thread) and `Some(is_dir)` for items that exist. Items in `moved` (moved out
    /// of the shelf) that are gone now leave it. Returns whether anything changed that is stored
    /// in the file.
    ///
    /// Runs on the UI thread, so each item's key is made once: looking items up one by one made
    /// every other item's key again, which took half a second with a full shelf (#1648).
    fn apply_check(&mut self, found: &[(String, Option<bool>)], moved: &HashSet<String>) -> bool {
        let index: HashMap<String, usize> = self
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| (folder_key(&item.path), ix))
            .collect();
        let mut leaves = vec![false; self.items.len()];
        let mut stored_changed = false;
        for (key, state) in found {
            let Some(&ix) = index.get(key) else {
                continue;
            };
            if leaves[ix] {
                continue;
            }
            match state {
                None if moved.contains(key) => {
                    leaves[ix] = true;
                    stored_changed = true;
                }
                None => self.items[ix].missing = true,
                Some(is_dir) => {
                    let item = &mut self.items[ix];
                    item.missing = false;
                    stored_changed |= item.is_dir != *is_dir;
                    item.is_dir = *is_dir;
                }
            }
        }
        let mut leaves = leaves.into_iter();
        self.items.retain(|_| !leaves.next().unwrap_or(false));
        self.manual_items
            .retain(|item| !moved.contains(&folder_key(&item.path)));
        for (key, state) in found {
            if let Some(item) = self
                .manual_items
                .iter_mut()
                .find(|item| folder_key(&item.path) == *key)
            {
                if let Some(is_dir) = state {
                    item.missing = false;
                    item.is_dir = *is_dir;
                } else {
                    item.missing = true;
                }
            }
        }
        stored_changed
    }
}

/// Errors reading or writing the shelf file. Logged, never shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ShelfError {
    /// The file exists but could not be read.
    #[error("could not read {}: {source}", .path.display())]
    Read {
        /// The file being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The file is not a shelf file.
    #[error("{} is not a shelf file: {source}", .path.display())]
    Parse {
        /// The file being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: serde_json::Error,
    },
    /// The items could not be serialized.
    #[error("could not encode the shelf: {0}")]
    Encode(#[source] serde_json::Error),
    /// The file could not be written.
    #[error("could not write {}: {source}", .path.display())]
    Write {
        /// The file being written.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    #[serde(default)]
    shelves: Vec<Shelf>,
    #[serde(default)]
    selected: String,
    /// Version 1 held the sole shelf's items at the top level.
    #[serde(default)]
    items: Vec<ShelfItem>,
}

/// Parses the file; unreadable items (a mangled hand edit) are skipped one by one.
fn parse(bytes: &[u8], path: &Path) -> Result<(Vec<Shelf>, String), ShelfError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|source| ShelfError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    let mut shelves: Vec<Shelf> = value
        .get("shelves")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|list| list.iter().filter_map(|value| parse_shelf(value)).collect());
    if shelves.is_empty() {
        let items: Vec<ShelfItem> = value
            .get("items")
            .and_then(serde_json::Value::as_array)
            .map_or_default(|list| {
                list.iter()
                    .filter_map(|v| serde_json::from_value(v.clone()).ok())
                    .collect()
            });
        let mut shelf = Shelf::default();
        shelf.add(items.into_iter().map(|i| (i.path, i.is_dir)));
        shelves.push(shelf);
    }
    let selected = value
        .get("selected")
        .and_then(serde_json::Value::as_str)
        .filter(|id| shelves.iter().any(|shelf| shelf.id == *id))
        .map_or_else(|| shelves[0].id.clone(), str::to_owned);
    Ok((shelves, selected))
}

fn parse_shelf(value: &serde_json::Value) -> Option<Shelf> {
    let id = value.get("id")?.as_str()?.to_owned();
    let name = value.get("name")?.as_str()?.to_owned();
    let mut shelf = Shelf::named(id, name);
    shelf.smart_rule = value
        .get("smart_rule")
        .and_then(|rule| serde_json::from_value(rule.clone()).ok());
    let read_items = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map_or_else(Vec::new, |items| {
                items
                    .iter()
                    .filter_map(|value| serde_json::from_value::<ShelfItem>(value.clone()).ok())
                    .collect()
            })
    };
    shelf.items = read_items("items");
    shelf.manual_items = if value.get("manual_items").is_some() {
        read_items("manual_items")
    } else {
        shelf.items.clone()
    };
    let mut seen = HashSet::new();
    shelf
        .items
        .retain(|item| seen.insert(folder_key(&item.path)));
    Some(shelf)
}

/// Reads the file; a missing file is the default shelf.
pub(crate) fn load(path: &Path) -> Result<(Vec<Shelf>, String), ShelfError> {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes, path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let shelf = Shelf::default();
            Ok((vec![shelf.clone()], shelf.id))
        }
        Err(source) => Err(ShelfError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes through a temporary file and a rename.
fn save(path: &Path, shelves: Vec<Shelf>, selected: String) -> Result<(), ShelfError> {
    let write_err = |source| ShelfError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(write_err)?;
    }
    let file = StoredFile {
        version: FILE_VERSION,
        shelves,
        selected,
        items: Vec::new(),
    };
    let json = serde_json::to_vec_pretty(&file).map_err(ShelfError::Encode)?;
    let tmp = path.with_extension("json.tmp");
    arke_core::fs::replace_file(path, &tmp, json).map_err(write_err)
}

/// `%APPDATA%\Arke\shelf.json`, next to the settings.
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("shelf.json")
}

/// The app-wide shelf, shared by every window and tab.
pub(crate) struct ShelfStore {
    shelves: Vec<Shelf>,
    selected: String,
    path: Option<PathBuf>,
    /// The file has been read
    loaded: bool,
    /// Cleared or removed before the file arrived: those changes win over the file
    edited: bool,
    /// Keys of items being moved out; they leave once gone from their old place
    moving: HashSet<String>,
    writer: Option<flume::Sender<(Vec<Shelf>, String)>>,
    save_task: Option<Task<()>>,
    check_task: Option<Task<()>>,
}

struct GlobalShelf(Entity<ShelfStore>);

impl Global for GlobalShelf {}

impl ShelfStore {
    /// Creates the shelf and reads the file in the background. `None` keeps it in memory only
    /// (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            shelves: vec![Shelf::default()],
            selected: "default".to_owned(),
            path: path.clone(),
            loaded: path.is_none(),
            edited: false,
            moving: HashSet::new(),
            writer: None,
            save_task: None,
            check_task: None,
        });
        cx.set_global(GlobalShelf(store.clone()));
        let Some(path) = path else {
            return store;
        };
        let (tx, rx) = flume::bounded::<(Vec<Shelf>, String)>(1);
        crate::explorer::spawn_thread("shelf-load", move || {
            let shelves = load(&path).unwrap_or_else(|err| {
                log::warn!("{err}");
                let shelf = Shelf::default();
                (vec![shelf.clone()], shelf.id)
            });
            let _ = tx.send(shelves);
        });
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            let shelves = rx.recv_async().await.unwrap_or_else(|_| {
                let shelf = Shelf::default();
                (vec![shelf.clone()], shelf.id)
            });
            let _ = weak.update(cx, |store, cx| store.finish_loading(shelves, cx));
        })
        .detach();
        store
    }

    /// The app-wide shelf; in memory only if nothing set it up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalShelf>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// The app-wide shelf if it exists, for read-only use.
    pub(crate) fn global_ref(cx: &App) -> Option<&Self> {
        cx.try_global::<GlobalShelf>().map(|g| g.0.read(cx))
    }

    /// Items added before the file arrived go after the loaded ones; a clear or removal in the
    /// meantime drops the file's items.
    fn finish_loading(
        &mut self,
        (mut loaded, selected): (Vec<Shelf>, String),
        cx: &mut Context<Self>,
    ) {
        if !self.edited {
            for current in &self.shelves {
                if let Some(target) = loaded.iter_mut().find(|shelf| shelf.id == current.id) {
                    target.add(
                        current
                            .manual_items
                            .iter()
                            .map(|item| (item.path.clone(), item.is_dir)),
                    );
                } else if current.id != "default" || current.len() > 0 {
                    loaded.push(current.clone());
                }
            }
            if loaded.is_empty() {
                loaded.push(Shelf::default());
            }
            self.shelves = loaded;
            self.selected = if self.shelves.iter().any(|shelf| shelf.id == selected) {
                selected
            } else {
                self.shelves[0].id.clone()
            };
        }
        self.loaded = true;
        cx.notify();
    }

    pub(crate) fn shelf(&self) -> &Shelf {
        self.shelves
            .iter()
            .find(|shelf| shelf.id == self.selected)
            .unwrap_or(&self.shelves[0])
    }

    pub(crate) fn shelves(&self) -> &[Shelf] {
        &self.shelves
    }

    pub(crate) fn shelf_by_id(&self, id: &str) -> Option<&Shelf> {
        self.shelves.iter().find(|shelf| shelf.id == id)
    }

    pub(crate) fn selected_id(&self) -> &str {
        &self.selected
    }

    pub(crate) fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.shelf_by_id(id).is_some() && self.selected != id {
            self.selected = id.to_owned();
            self.schedule_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn create(&mut self, cx: &mut Context<Self>) -> String {
        let id = new_shelf_id();
        let name = format!("Shelf {}", self.shelves.len() + 1);
        self.shelves.push(Shelf::named(id.clone(), name));
        self.selected = id.clone();
        self.edited = true;
        self.schedule_save(cx);
        cx.notify();
        id
    }

    pub(crate) fn create_smart(
        &mut self,
        name: String,
        rule: SmartShelfRule,
        cx: &mut Context<Self>,
    ) -> String {
        let id = new_shelf_id();
        let mut shelf = Shelf::named(id.clone(), name);
        shelf.smart_rule = Some(rule);
        self.shelves.push(shelf);
        self.selected = id.clone();
        self.edited = true;
        self.schedule_save(cx);
        cx.notify();
        id
    }

    pub(crate) fn rename(&mut self, id: &str, name: String, cx: &mut Context<Self>) {
        if let Some(shelf) = self.shelves.iter_mut().find(|shelf| shelf.id == id)
            && !name.trim().is_empty()
            && shelf.name != name.trim()
        {
            shelf.name = name.trim().to_owned();
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.shelves.len() <= 1 || id == "default" {
            return;
        }
        let Some(ix) = self.shelves.iter().position(|shelf| shelf.id == id) else {
            return;
        };
        self.shelves.remove(ix);
        if self.selected == id {
            self.selected = self.shelves[ix.min(self.shelves.len() - 1)].id.clone();
        }
        self.edited = true;
        self.schedule_save(cx);
        cx.notify();
    }

    pub(crate) fn set_smart_rule(
        &mut self,
        id: &str,
        rule: Option<SmartShelfRule>,
        cx: &mut Context<Self>,
    ) {
        if let Some(shelf) = self.shelves.iter_mut().find(|shelf| shelf.id == id)
            && shelf.smart_rule != rule
        {
            shelf.smart_rule = rule;
            if shelf.smart_rule.is_none() {
                shelf.items = shelf.manual_items.clone();
            }
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn apply_smart_items(
        &mut self,
        id: &str,
        paths: impl IntoIterator<Item = (PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(shelf) = self.shelves.iter_mut().find(|shelf| shelf.id == id)
            && shelf.set_smart_items(paths)
        {
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// Adds items; returns how many were new.
    pub(crate) fn add(
        &mut self,
        paths: impl IntoIterator<Item = (PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) -> usize {
        let added = self.shelf_mut().add(paths);
        if added > 0 {
            self.schedule_save(cx);
            cx.notify();
        }
        added
    }

    pub(crate) fn add_to(
        &mut self,
        id: &str,
        paths: impl IntoIterator<Item = (PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) -> usize {
        let Some(shelf) = self.shelves.iter_mut().find(|shelf| shelf.id == id) else {
            return 0;
        };
        let added = shelf.add(paths);
        if added > 0 {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
        added
    }

    pub(crate) fn remove(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.remove_from(&self.selected.clone(), path, cx);
    }

    pub(crate) fn remove_from(&mut self, id: &str, path: &Path, cx: &mut Context<Self>) {
        if self
            .shelves
            .iter_mut()
            .find(|shelf| shelf.id == id)
            .is_some_and(|shelf| shelf.remove(path))
        {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.clear_from(&self.selected.clone(), cx);
    }

    pub(crate) fn clear_from(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(shelf) = self.shelves.iter_mut().find(|shelf| shelf.id == id)
            && !shelf.is_empty()
        {
            shelf.clear();
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// These items are being moved somewhere; once the move is done (and they're gone from the
    /// old place) they leave the shelf.
    pub(crate) fn note_moving(&mut self, paths: &[PathBuf]) {
        self.moving.extend(
            paths
                .iter()
                .filter(|p| self.shelves.iter().any(|shelf| shelf.contains(p)))
                .map(|p| folder_key(p)),
        );
    }

    /// Checks on a background thread which items still exist.
    pub(crate) fn recheck(&mut self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) {
        if self.shelves.iter().all(Shelf::is_empty) {
            self.moving.clear();
            return;
        }
        let paths: Vec<PathBuf> = self
            .shelves
            .iter()
            .flat_map(|shelf| shelf.items.iter().map(|item| item.path.clone()))
            .collect();
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("shelf-check", move || {
            // The keys are made here too: they are string work, which the UI thread has no need
            // to do for every item (#1648).
            let found: Vec<(String, Option<bool>)> = paths
                .into_iter()
                .map(|p| {
                    let state = fs.stat(&p).ok().map(|e| e.is_dir_like());
                    (folder_key(&p), state)
                })
                .collect();
            let _ = tx.send(found);
        });
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let Ok(found) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |store, cx| {
                let moving = store.moving.clone();
                // A check can land while a move is still running: only moves whose items are gone
                // are done; the rest stay pending for a later check.
                let present: HashSet<&str> = found
                    .iter()
                    .filter(|(_, state)| state.is_some())
                    .map(|(key, _)| key.as_str())
                    .collect();
                store.moving.retain(|key| present.contains(key.as_str()));
                let before = store.shelves.clone();
                let changed = store.shelves.iter_mut().fold(false, |changed, shelf| {
                    shelf.apply_check(&found, &moving) || changed
                });
                if changed {
                    store.edited = true;
                    store.schedule_save(cx);
                }
                if store.shelves != before {
                    cx.notify();
                }
            });
        }));
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if self.path.is_none() {
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let _ = this.update(cx, |store, _| store.send_to_writer());
        }));
    }

    fn send_to_writer(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let shelves = self.shelves.clone();
        let selected = self.selected.clone();
        let writer = self.writer.get_or_insert_with(|| {
            let (tx, rx) = flume::unbounded::<(Vec<Shelf>, String)>();
            crate::explorer::spawn_thread("shelf-save", move || {
                while let Ok(mut snapshot) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        snapshot = newer;
                    }
                    if let Err(err) = save(&path, snapshot.0, snapshot.1) {
                        log::warn!("{err}");
                    }
                }
            });
            tx
        });
        if writer.send((shelves, selected)).is_err() {
            self.writer = None;
        }
    }

    fn shelf_mut(&mut self) -> &mut Shelf {
        let ix = self
            .shelves
            .iter()
            .position(|shelf| shelf.id == self.selected)
            .unwrap_or(0);
        &mut self.shelves[ix]
    }
}

fn new_shelf_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "shelf-{time:x}-{:x}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// What the checking thread hands over for one item.
    fn checked(path: &str, state: Option<bool>) -> (String, Option<bool>) {
        (folder_key(Path::new(path)), state)
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn adds_once_in_order() {
        let mut shelf = Shelf::default();
        assert_eq!(
            shelf.add([(p(r"C:\a\x.txt"), false), (p(r"D:\b"), true)]),
            2
        );
        // Same path in another case or with a trailing separator: not added again.
        assert_eq!(
            shelf.add([
                (p(r"c:\A\X.TXT"), false),
                (p(r"D:\b\"), true),
                (p(r"E:\c"), false)
            ]),
            1
        );
        let paths: Vec<_> = shelf.items().iter().map(|i| i.path.clone()).collect();
        assert_eq!(paths, [p(r"C:\a\x.txt"), p(r"D:\b"), p(r"E:\c")]);
        assert!(shelf.remove(Path::new(r"C:\A\x.txt")));
        assert!(!shelf.remove(Path::new(r"C:\a\x.txt")));
        assert_eq!(shelf.len(), 2);
        shelf.clear();
        assert!(shelf.is_empty());
    }

    #[test]
    fn keeps_at_most_the_newest_items() {
        let mut shelf = Shelf::default();
        shelf.add((0..MAX_ITEMS + 5).map(|n| (p(&format!(r"C:\f{n}")), false)));
        assert_eq!(shelf.len(), MAX_ITEMS);
        assert_eq!(shelf.items()[0].path, p(r"C:\f5"));
    }

    #[test]
    fn missing_items_stay_unless_moved_away() {
        let mut shelf = Shelf::default();
        shelf.add([
            (p(r"C:\kept"), false),
            (p(r"C:\gone"), false),
            (p(r"C:\moved"), false),
            (p(r"C:\now_dir"), false),
        ]);
        let moved: HashSet<String> = [folder_key(Path::new(r"C:\moved"))].into();
        let changed = shelf.apply_check(
            &[
                checked(r"C:\kept", Some(false)),
                checked(r"C:\gone", None),
                checked(r"C:\moved", None),
                checked(r"C:\now_dir", Some(true)),
            ],
            &moved,
        );
        assert!(changed);
        let state: Vec<_> = shelf
            .items()
            .iter()
            .map(|i| (i.path.clone(), i.missing, i.is_dir))
            .collect();
        assert_eq!(
            state,
            [
                (p(r"C:\kept"), false, false),
                (p(r"C:\gone"), true, false),
                (p(r"C:\now_dir"), false, true),
            ]
        );
        assert_eq!(shelf.present(), [p(r"C:\kept"), p(r"C:\now_dir")]);
        // Back again: no longer missing.
        shelf.apply_check(&[checked(r"C:\gone", Some(false))], &HashSet::new());
        assert!(!shelf.items()[1].missing);
    }

    /// #1648: a check of a full shelf took half a second on the UI thread, since every item
    /// looked its place up by making the keys of the others again. The work has to grow with the
    /// items, not with their square.
    #[test]
    fn applying_a_check_makes_each_key_a_few_times_only() {
        const COUNT: usize = 300;
        let mut shelf = Shelf::default();
        shelf.add((0..COUNT).map(|n| (p(&format!(r"C:\f{n}")), false)));
        let found: Vec<_> = (0..COUNT)
            .map(|n| checked(&format!(r"C:\f{n}"), Some(n % 2 == 0)))
            .collect();
        crate::folder_views::KEY_CALLS.with(|calls| calls.set(0));
        shelf.apply_check(&found, &HashSet::new());
        let made = crate::folder_views::KEY_CALLS.with(std::cell::Cell::get);
        assert!(made <= 4 * COUNT, "{made} keys for {COUNT} items");
        assert!(shelf.items()[0].is_dir && !shelf.items()[1].is_dir);
    }

    #[test]
    fn file_round_trip_skips_bad_items() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let file = dir.join("shelf.json");
        let mut shelf = Shelf::default();
        shelf.add([(p(r"C:\a b\c.txt"), false), (p(r"\\nas\share\d"), true)]);
        let second = Shelf::named("other".to_owned(), "Other".to_owned());
        save(&file, vec![shelf.clone(), second], "other".to_owned()).unwrap();
        let (loaded, selected) = load(&file).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0], shelf);
        assert_eq!(loaded[1].id, "other");
        assert_eq!(selected, "other");
        std::fs::write(
            &file,
            br#"{"version":1,"items":[{"path":"C:\\ok"},{"nope":1},{"path":"C:\\ok"}]}"#,
        )
        .unwrap();
        let (loaded, selected) = load(&file).unwrap();
        assert_eq!(loaded.len(), 1, "bad and repeated items are skipped");
        assert_eq!(selected, "default");
        assert!(!loaded[0].items()[0].is_dir);
        assert!(load(&dir.join("absent.json")).unwrap().0[0].is_empty());
    }

    #[test]
    fn smart_items_merge_with_manual_items_without_duplicates() {
        let mut shelf = Shelf::default();
        shelf.add([(p("/manual.jpg"), false), (p("/duplicate.jpg"), false)]);
        shelf.set_smart_items([(p("/duplicate.jpg"), false), (p("/smart.jpg"), false)]);
        let paths: Vec<_> = shelf.items().iter().map(|item| item.path.clone()).collect();
        assert_eq!(
            paths,
            [p("/manual.jpg"), p("/duplicate.jpg"), p("/smart.jpg")]
        );
        shelf.set_smart_items([(p("/next.jpg"), false)]);
        let paths: Vec<_> = shelf.items().iter().map(|item| item.path.clone()).collect();
        assert_eq!(
            paths,
            [p("/manual.jpg"), p("/duplicate.jpg"), p("/next.jpg")]
        );
    }

    #[test]
    fn manually_adding_a_smart_match_keeps_it_after_the_rule_changes() {
        let mut shelf = Shelf::default();
        shelf.set_smart_items([(p("/movie.mkv"), false)]);
        assert_eq!(shelf.add([(p("/movie.mkv"), false)]), 1);
        shelf.set_smart_items([]);
        assert_eq!(shelf.present(), [p("/movie.mkv")]);
    }

    #[test]
    fn smart_results_never_evict_manual_items_at_the_shelf_limit() {
        let mut shelf = Shelf::default();
        let manual: Vec<_> = (0..MAX_ITEMS)
            .map(|n| (p(&format!("/manual/{n}")), false))
            .collect();
        shelf.add(manual.clone());

        shelf.set_smart_items((0..10).map(|n| (p(&format!("/smart/{n}")), false)));

        assert_eq!(
            shelf
                .items()
                .iter()
                .map(|item| item.path.clone())
                .collect::<Vec<_>>(),
            manual.into_iter().map(|(path, _)| path).collect::<Vec<_>>()
        );
    }

    #[test]
    fn smart_rule_reads_legacy_single_root_and_new_multiple_roots() {
        let legacy: SmartShelfRule =
            serde_json::from_str(r#"{"root":"C:\\Movies","query":"res:4k"}"#).unwrap();
        assert_eq!(legacy.roots, [p(r"C:\Movies")]);

        let multiple: SmartShelfRule =
            serde_json::from_str(r#"{"roots":["C:\\Movies","D:\\Archive"],"query":"res:4k"}"#)
                .unwrap();
        assert_eq!(multiple.roots, [p(r"C:\Movies"), p(r"D:\Archive")]);
    }
}
