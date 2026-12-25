//! The tab's side of the shelf (`shelf.rs`): adding the selection, and "Copy here" / "Move here"
//! into the current folder.

use std::path::PathBuf;
use std::sync::Arc;

use arke_core::{DirModel, Entry, Location, NavKind};
use gpui::{Context, Window};
use rust_i18n::t;

use super::{AddToShelf, Explorer};
use crate::shelf::ShelfStore;

pub(super) struct ShelfSearchProgress {
    id: String,
    query: String,
    roots: Vec<PathBuf>,
    next_root: usize,
    generation: arke_core::Gen,
    found: Vec<(PathBuf, bool)>,
}

impl Explorer {
    /// Opens a shelf as the pane's current location, without passing its items through a
    /// directory listing.
    pub(crate) fn open_shelf(&mut self, id: String, kind: NavKind, cx: &mut Context<Self>) {
        let store = ShelfStore::global(cx);
        let Some(shelf) = store.read(cx).shelf_by_id(&id).cloned() else {
            return;
        };
        if self.shelf_id.as_deref() == Some(&id) {
            self.reload_shelf_listing(&id, cx);
            self.refresh_smart_shelf(&id, cx);
            cx.notify();
            return;
        }
        store.update(cx, |store, cx| store.select(&id, cx));
        let from = self.here();
        if kind != NavKind::Refresh {
            self.history
                .commit(kind, from, &Location::Shelf(id.clone()));
        }
        self.dir_service.cancel();
        self.search.end();
        self.search.mode = false;
        self.shelf_id = Some(id.clone());
        self.shelf_name = Some(shelf.name);
        self.shelf_search.stop();
        self.shelf_searching = None;
        self.page = None;
        self.pending = None;
        self.failed = None;
        self.error = None;
        self.show_loading = true;
        self.selection = arke_core::Selection::default();
        self.cursor = None;
        self.scroll_to_top();
        self.reset_filter(cx);
        self.reset_collapsed_groups();
        self.tree_clear();
        let generation = self.dir_service.current_gen();
        let sort = self.list_sort();
        let mut model = DirModel::new(PathBuf::new(), generation, sort);
        model.set_snapshot(Arc::new(Vec::new()), sort, true);
        self.model = Some(model);
        self.reload_shelf_listing(&id, cx);
        self.refresh_smart_shelf(&id, cx);
        cx.notify();
    }

    /// Starts the smart rule's recursive search. The search service shares the same cached
    /// video-dimensions resolver as Explorer's ordinary searches.
    pub(crate) fn refresh_smart_shelf(&mut self, id: &str, cx: &mut Context<Self>) {
        let rule = ShelfStore::global(cx)
            .read(cx)
            .shelf_by_id(id)
            .and_then(|shelf| shelf.smart_rule.clone());
        let Some(rule) = rule else {
            if self
                .shelf_searching
                .as_ref()
                .is_some_and(|progress| progress.id == id)
            {
                self.shelf_search.stop();
                self.shelf_searching = None;
            }
            return;
        };
        let mut roots: Vec<PathBuf> = Vec::new();
        for root in rule.roots {
            if !root.as_os_str().is_empty()
                && !roots
                    .iter()
                    .any(|seen| arke_core::path::key(seen) == arke_core::path::key(&root))
            {
                roots.push(root);
            }
        }
        self.shelf_search.stop();
        self.shelf_searching = None;
        if roots.is_empty() {
            ShelfStore::global(cx).update(cx, |store, cx| {
                store.apply_smart_items(id, [], cx);
            });
            return;
        }
        let generation = self.shelf_search.start(
            roots[0].clone(),
            self.display.show_hidden,
            &rule.query,
            crate::platform::sys::clock(),
        );
        self.shelf_searching = Some(ShelfSearchProgress {
            id: id.to_owned(),
            query: rule.query,
            roots,
            next_root: 0,
            generation,
            found: Vec::new(),
        });
    }

    pub(crate) fn shelf_rule_changed(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.shelf_id.as_deref() == Some(id) {
            self.reload_shelf_listing(id, cx);
        }
        self.refresh_smart_shelf(id, cx);
    }

    pub(crate) fn shelf_items_changed(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.shelf_id.as_deref() == Some(id) {
            self.reload_shelf_listing(id, cx);
        }
    }

    /// Applies a completed smart search and refreshes the visible shelf's entries.
    pub(super) fn handle_shelf_search(
        &mut self,
        results: arke_core::SearchResults,
        cx: &mut Context<Self>,
    ) {
        let Some(progress) = self.shelf_searching.as_mut() else {
            return;
        };
        if results.generation != progress.generation
            || self.shelf_search.current_gen() != progress.generation
            || results.searching
        {
            return;
        }
        progress.found.extend(
            results
                .hits
                .iter()
                .map(|hit| (results.root.join(&*hit.rel), hit.entry.is_dir_like())),
        );
        progress.next_root += 1;
        if progress.next_root < progress.roots.len() {
            let root = progress.roots[progress.next_root].clone();
            let generation = self.shelf_search.start(
                root,
                self.display.show_hidden,
                &progress.query,
                crate::platform::sys::clock(),
            );
            progress.generation = generation;
            return;
        }
        let Some(progress) = self.shelf_searching.take() else {
            return;
        };
        let id = progress.id;
        ShelfStore::global(cx).update(cx, |store, cx| {
            store.apply_smart_items(&id, progress.found, cx);
        });
        if self.shelf_id.as_deref() == Some(&id) {
            self.reload_shelf_listing(&id, cx);
        }
    }

    /// Reads the current shelf items off the UI thread to populate full Explorer entries.
    fn reload_shelf_listing(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(shelf) = ShelfStore::global(cx).read(cx).shelf_by_id(id).cloned() else {
            return;
        };
        self.shelf_listing_generation += 1;
        let generation = self.shelf_listing_generation;
        let paths: Vec<_> = shelf
            .items()
            .iter()
            .filter(|item| !item.missing)
            .map(|item| item.path.clone())
            .collect();
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        let id = id.to_owned();
        crate::explorer::spawn_thread("shelf-list", move || {
            let entries = paths
                .into_iter()
                .filter_map(|path| fs.stat(&path).ok().map(|entry| entry.at_path(path)))
                .collect();
            let _ = tx.send(super::AppEvent::ShelfListing {
                id: id.to_owned(),
                generation,
                entries,
            });
        });
    }

    pub(super) fn handle_shelf_listing(
        &mut self,
        id: String,
        generation: u64,
        mut entries: Vec<Entry>,
        cx: &mut Context<Self>,
    ) {
        if self.shelf_id.as_deref() != Some(&id) || self.shelf_listing_generation != generation {
            return;
        }
        let sort = self.list_sort();
        sort.sort(&mut entries);
        if let Some(model) = self.model.as_mut() {
            model.set_snapshot(Arc::new(entries), sort, true);
        }
        self.show_loading = false;
        self.hidden_count = 0;
        self.ensure_filtered(cx);
        self.resolve_cursor();
        self.after_content_change(cx);
    }

    /// Selected items (or search results) with whether each is a folder.
    fn shelf_targets(&self) -> Vec<(PathBuf, bool)> {
        if self.search.mode {
            return self.selected_hit_items();
        }
        let (Some(model), Some(view)) = (self.model.as_ref(), self.view()) else {
            return Vec::new();
        };
        view.iter()
            .filter(|e| self.selection.contains(&e.name))
            .map(|e| (e.path_in(&model.path), e.is_dir_like()))
            .collect()
    }

    /// Ctrl+Shift+A and "Add to shelf": puts the selection on the shelf (paths only).
    pub(super) fn add_to_shelf(&mut self, _: &AddToShelf, _: &mut Window, cx: &mut Context<Self>) {
        self.add_selection_to_shelf(cx);
    }

    fn add_selection_to_shelf(&mut self, cx: &mut Context<Self>) {
        let targets = self.shelf_targets();
        self.add_paths_to_shelf(targets, cx);
    }

    /// Puts these items on the shelf and says how many were new.
    pub(super) fn add_paths_to_shelf(
        &mut self,
        targets: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let count = targets.len();
        let added = ShelfStore::global(cx).update(cx, |s, cx| s.add(targets, cx));
        self.notice.text = Some(if added == 0 {
            tn!("shelf.already", count).into_owned()
        } else {
            tn!("shelf.added", added).into_owned()
        });
        cx.notify();
    }

    /// "Copy here" / "Move here": the shelf's items that still exist into the current folder.
    /// Moved items leave the shelf once the move is done; copies stay for the next folder.
    #[cfg(test)]
    pub(crate) fn shelf_to_here(&mut self, is_move: bool, cx: &mut Context<Self>) {
        self.shelf_to_here_from("default", is_move, cx);
    }

    pub(crate) fn shelf_to_here_from(
        &mut self,
        shelf_id: &str,
        is_move: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(dest) = self.current_path().map(PathBuf::from) else {
            return;
        };
        let store = ShelfStore::global(cx);
        let paths = store
            .read(cx)
            .shelf_by_id(shelf_id)
            .map_or_else(Vec::new, |shelf| shelf.present());
        // Items already in this folder stay put; the rest go.
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| p.parent() != Some(dest.as_path()) && !dest.starts_with(p))
            .collect();
        if paths.is_empty() {
            self.notice.text = Some(t!("shelf.nothing_to_do").into_owned());
            cx.notify();
            return;
        }
        if is_move {
            store.update(cx, |s, _| s.note_moving(&paths));
        }
        self.run_transfer(paths, dest, is_move, cx);
    }

    /// Paths dragged from item `ix` (see `drag_paths`) with whether each is a folder. Read from
    /// the list shown, so nested rows of the Details tree (named by relative path) count too.
    pub(crate) fn drag_items(&self, ix: usize) -> Vec<(PathBuf, bool)> {
        if self.search.mode {
            return self.search_drag_items(ix);
        }
        let (Some(model), Some(view)) = (self.model.as_ref(), self.view()) else {
            return Vec::new();
        };
        if !view
            .get(ix)
            .is_some_and(|e| self.selection.contains(&e.name))
        {
            return self.path_at(ix).into_iter().collect();
        }
        view.iter()
            .filter(|e| self.selection.contains(&e.name))
            .map(|e| (e.path_in(&model.path), e.is_dir_like()))
            .collect()
    }

    /// After a file operation: items on the shelf may have moved or been deleted.
    pub(super) fn recheck_shelf(&self, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.services.fs);
        ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
    }
}
