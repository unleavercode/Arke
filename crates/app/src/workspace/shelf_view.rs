//! The shelf in the sidebar (`shelf.rs` holds the items).
//!
//! - The Shelf row is there unless hidden (#323): drop files on it (from Arke or Windows) to add them, click it
//!   to show or hide the items. Its menu has "Copy here", "Move here", "Clear shelf" and "Hide".
//! - Each item shows its name and folder; click goes to it, drag copies it out (Shift moves), the
//!   x removes it. Missing items are dimmed.
//! - "Copy here" / "Move here" act on the active tab's folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::filetype::{FileKind, kind_for_extension};
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Entity, Focusable as _, MouseButton,
    MouseDownEvent, SharedString, Subscription, Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::{Sidebar, SidebarAction, section_menu};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{
    DragPreview, DraggedFiles, ShelfDrag, TakesDrops as _, kind_icon, path_icon,
};
use crate::settings::SidebarSection;
use crate::shelf::{ShelfItem, ShelfStore};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

/// Icon kind for a shelf item, from what the shelf recorded (no disk access).
fn item_kind(item: &ShelfItem) -> FileKind {
    if item.is_dir {
        return FileKind::Folder;
    }
    item.path
        .extension()
        .and_then(|e| e.to_str())
        .map_or(FileKind::Other, |e| {
            kind_for_extension(&e.to_ascii_lowercase())
        })
}

fn file_name(path: &Path) -> String {
    arke_core::path::shown_name(path)
}

/// The folder an item is in, by name (a drive root keeps its full name, `D:\`).
fn folder_name(path: &Path) -> String {
    arke_core::path::folder_of(path).map_or_default(|folder| file_name(&folder))
}

pub(super) struct ShelfRename {
    id: String,
    input: Entity<TextInput>,
    _subscription: Subscription,
}

pub(super) struct ShelfRuleEditor {
    id: String,
    root: Entity<TextInput>,
    query: Entity<TextInput>,
    _subscriptions: [Subscription; 2],
}

impl Sidebar {
    fn start_shelf_rename(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text(name, cx);
            input.select_all_text(cx);
            input
        });
        let focus = input.read(cx).focus_handle(cx);
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Confirm => this.finish_shelf_rename(true, window, cx),
                InputEvent::Cancel => this.finish_shelf_rename(false, window, cx),
                InputEvent::Changed => {}
            },
        );
        self.shelf_rename = Some(ShelfRename {
            id,
            input,
            _subscription: subscription,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn finish_shelf_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.shelf_rename.take() else {
            return;
        };
        if save {
            let name = rename.input.read(cx).committed_text();
            ShelfStore::global(cx).update(cx, |store, cx| store.rename(&rename.id, name, cx));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn toggle_shelf_rule_editor(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .shelf_rule_editor
            .as_ref()
            .is_some_and(|editor| editor.id == id)
        {
            self.shelf_rule_editor = None;
            cx.notify();
            return;
        }
        let rule = ShelfStore::global(cx)
            .read(cx)
            .shelf_by_id(&id)
            .and_then(|shelf| shelf.smart_rule.clone());
        let root_text = rule.as_ref().map_or_else(
            || {
                self.props
                    .view
                    .as_ref()
                    .and_then(|view| view.read(cx).current_path().map(Path::to_path_buf))
                    .map_or_else(String::new, |path| path.to_string_lossy().into_owned())
            },
            |rule| join_roots(&rule.roots),
        );
        let query_text = rule.map_or_else(|| "res:4k".to_owned(), |rule| rule.query);
        let root = cx.new(|cx| {
            let mut input = TextInput::new(t!("shelf.smart_roots").into_owned(), cx);
            input.set_text(root_text, cx);
            input
        });
        let query = cx.new(|cx| {
            let mut input = TextInput::new(t!("shelf.smart_query").into_owned(), cx);
            input.set_text(query_text, cx);
            input
        });
        let root_subscription = cx.subscribe_in(
            &root,
            window,
            move |this, _, event, window, cx| match event {
                InputEvent::Confirm => this.commit_shelf_rule(window, cx),
                InputEvent::Cancel => {
                    this.shelf_rule_editor = None;
                    cx.notify();
                }
                InputEvent::Changed => {}
            },
        );
        let query_subscription = cx.subscribe_in(
            &query,
            window,
            move |this, _, event, window, cx| match event {
                InputEvent::Confirm => this.commit_shelf_rule(window, cx),
                InputEvent::Cancel => {
                    this.shelf_rule_editor = None;
                    cx.notify();
                }
                InputEvent::Changed => {}
            },
        );
        self.shelf_rule_editor = Some(ShelfRuleEditor {
            id,
            root,
            query,
            _subscriptions: [root_subscription, query_subscription],
        });
        cx.notify();
    }

    fn commit_shelf_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.shelf_rule_editor.as_ref() else {
            return;
        };
        let id = editor.id.clone();
        let roots = parse_roots(&editor.root.read(cx).committed_text());
        let query = editor.query.read(cx).committed_text();
        if roots.is_empty() || query.trim().is_empty() {
            return;
        }
        let rule = crate::shelf::SmartShelfRule {
            roots,
            query: query.trim().to_owned(),
        };
        ShelfStore::global(cx).update(cx, |store, cx| {
            store.set_smart_rule(&id, Some(rule), cx);
        });
        if let Err(error) = self.workspace.update(cx, |workspace, cx| {
            workspace
                .active_view()
                .update(cx, |explorer, cx| explorer.shelf_rule_changed(&id, cx));
        }) {
            log::warn!("could not refresh smart shelf: {error}");
        }
        self.shelf_rule_editor = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn disable_shelf_rule(&mut self, id: &str, cx: &mut Context<Self>) {
        ShelfStore::global(cx).update(cx, |store, cx| {
            store.set_smart_rule(id, None, cx);
        });
        self.shelf_rule_editor = None;
        cx.notify();
    }

    fn shelf_is_open(&self, id: &str) -> bool {
        if id == "default" {
            self.shelf_open
        } else {
            self.shelf_open_custom.contains(id)
        }
    }

    fn set_shelf_open(&mut self, id: &str, open: bool, cx: &mut Context<Self>) {
        if id == "default" {
            self.shelf_open = open;
        } else if open {
            self.shelf_open_custom.insert(id.to_owned());
        } else {
            self.shelf_open_custom.remove(id);
        }
        self.shelf_cue.fire();
        cx.notify();
    }
}

impl Workspace {
    /// Where "Copy here" and "Move here" go: the active tab's folder, unless a page (Settings,
    /// Recycle Bin, Home) covers it.
    pub(super) fn shelf_destination(&self, cx: &gpui::App) -> Option<PathBuf> {
        let view = self.active_view();
        if self.page_title(view.entity_id()).is_some() {
            return None;
        }
        view.read(cx).current_path().map(Path::to_path_buf)
    }

    /// Runs a shelf action from the sidebar menu or buttons.
    pub(super) fn run_shelf_action(
        &mut self,
        action: &SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SidebarAction::ShelfToHere { shelf_id, is_move } => {
                if self.shelf_destination(cx).is_none() {
                    return;
                }
                let is_move = *is_move;
                self.active_view()
                    .update(cx, |e, cx| e.shelf_to_here_from(shelf_id, is_move, cx));
            }
            SidebarAction::ShelfClear(id) => {
                ShelfStore::global(cx).update(cx, |store, cx| store.clear_from(id, cx));
            }
            SidebarAction::ShelfRemove { shelf_id, path } => {
                ShelfStore::global(cx).update(cx, |store, cx| {
                    store.remove_from(shelf_id, path, cx);
                });
            }
            SidebarAction::ShelfReveal(path) => self.reveal_from_shelf(path.clone(), window, cx),
            SidebarAction::ShelfOpen(id) => self.open_shelf_in_main(id, window, cx),
            SidebarAction::ShelfCreate { smart } => self.create_shelf(*smart, window, cx),
            SidebarAction::ShelfRule(id) => {
                self.select_shelf(id, cx);
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.set_shelf_open(id, true, cx);
                    sidebar.toggle_shelf_rule_editor(id.clone(), window, cx);
                });
            }
            SidebarAction::ShelfRename(id) => {
                let name = ShelfStore::global(cx)
                    .read(cx)
                    .shelf_by_id(id)
                    .map_or_else(String::new, |shelf| shelf.name.clone());
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.start_shelf_rename(id.clone(), name, window, cx);
                });
            }
            SidebarAction::ShelfDelete(id) => self.delete_shelf(id, window, cx),
            _ => {}
        }
    }

    fn open_shelf_in_main(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.active_view().update(cx, |explorer, cx| {
            explorer.open_shelf(id, arke_core::NavKind::New, cx);
        });
        self.focus_active(window, cx);
    }

    fn create_shelf(&mut self, smart: bool, window: &mut Window, cx: &mut Context<Self>) {
        let id = ShelfStore::global(cx).update(cx, |store, cx| store.create(cx));
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_shelf_open(&id, true, cx);
            if smart {
                sidebar.toggle_shelf_rule_editor(id, window, cx);
            }
        });
    }

    fn delete_shelf(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = self.active_view().read(cx).shelf_id.as_deref() == Some(id);
        let store = ShelfStore::global(cx);
        store.update(cx, |store, cx| store.delete(id, cx));
        self.sidebar.update(cx, |sidebar, _| {
            sidebar.shelf_open_custom.remove(id);
            if sidebar
                .shelf_rename
                .as_ref()
                .is_some_and(|rename| rename.id == id)
            {
                sidebar.shelf_rename = None;
            }
            if sidebar
                .shelf_rule_editor
                .as_ref()
                .is_some_and(|editor| editor.id == id)
            {
                sidebar.shelf_rule_editor = None;
            }
        });
        if was_open {
            let next = store.read(cx).selected_id().to_owned();
            self.active_view().update(cx, |explorer, cx| {
                explorer.open_shelf(next, arke_core::NavKind::New, cx);
            });
        }
        self.focus_active(window, cx);
    }

    fn add_to_named_shelf_from_drop(
        &mut self,
        id: &str,
        items: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        ShelfStore::global(cx).update(cx, |store, cx| {
            store.add_to(id, items, cx);
        });
        self.active_view()
            .update(cx, |explorer, cx| explorer.shelf_items_changed(id, cx));
    }

    pub(super) fn shelf_roots_dropped(
        &mut self,
        id: &str,
        dropped: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let existing = self
            .sidebar
            .read(cx)
            .shelf_rule_editor
            .as_ref()
            .filter(|editor| editor.id == id)
            .map(|editor| {
                (
                    parse_roots(&editor.root.read(cx).committed_text()),
                    editor.query.read(cx).committed_text(),
                )
            })
            .or_else(|| {
                ShelfStore::global(cx)
                    .read(cx)
                    .shelf_by_id(id)
                    .and_then(|shelf| {
                        shelf
                            .smart_rule
                            .as_ref()
                            .map(|rule| (rule.roots.clone(), rule.query.clone()))
                    })
            })
            .unwrap_or_else(|| (Vec::new(), "res:4k".to_owned()));
        let mut roots = existing.0;
        for path in dropped {
            if !roots
                .iter()
                .any(|root| arke_core::path::key(root) == arke_core::path::key(&path))
            {
                roots.push(path);
            }
        }
        let root_text = join_roots(&roots);
        let rule = crate::shelf::SmartShelfRule {
            roots,
            query: existing.1,
        };
        ShelfStore::global(cx).update(cx, |store, cx| {
            store.set_smart_rule(id, Some(rule), cx);
        });
        self.sidebar.update(cx, |sidebar, cx| {
            if let Some(editor) = sidebar
                .shelf_rule_editor
                .as_ref()
                .filter(|editor| editor.id == id)
            {
                editor
                    .root
                    .update(cx, |input, cx| input.set_text(root_text, cx));
            }
        });
        self.active_view().update(cx, |explorer, cx| {
            explorer.shelf_rule_changed(id, cx);
        });
    }

    pub(super) fn add_to_shelf_named(
        &mut self,
        id: String,
        items: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        self.add_to_named_shelf_from_drop(&id, items, cx);
    }

    /// Goes to an item's folder in the active tab and selects it.
    fn reveal_from_shelf(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some((parent, name)) = arke_core::path::folder_and_name(&path) else {
            return;
        };
        self.active_view().update(cx, |e, cx| {
            e.navigate_selecting(parent, arke_core::NavKind::New, Some(name.into()), cx);
        });
        self.focus_active(window, cx);
    }

    /// Shows or hides the built-in shelf; opening rechecks which items still exist.
    pub(super) fn toggle_shelf(&mut self, cx: &mut Context<Self>) {
        self.toggle_shelf_named("default", cx);
    }

    fn toggle_shelf_named(&mut self, id: &str, cx: &mut Context<Self>) {
        let open = !self.sidebar.read(cx).shelf_is_open(id);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_shelf_open(id, open, cx);
        });
        if open {
            let fs = Arc::clone(&self.services.fs);
            ShelfStore::global(cx).update(cx, |store, cx| store.recheck(fs, cx));
            self.active_view().update(cx, |explorer, cx| {
                explorer.refresh_smart_shelf(id, cx);
            });
        }
        cx.notify();
    }

    fn select_shelf(&mut self, id: &str, cx: &mut Context<Self>) {
        ShelfStore::global(cx).update(cx, |store, cx| store.select(id, cx));
    }

    fn shelf_menu(&self, shelf: &crate::shelf::Shelf) -> Vec<(SharedString, SidebarAction)> {
        let id = shelf.id.clone();
        let mut items = vec![
            (
                t!("shelf.open_main").into_owned().into(),
                SidebarAction::ShelfOpen(id.clone()),
            ),
            (
                t!("shelf.add").into_owned().into(),
                SidebarAction::ShelfCreate { smart: false },
            ),
            (
                t!("shelf.new_smart").into_owned().into(),
                SidebarAction::ShelfCreate { smart: true },
            ),
            (
                if shelf.smart_rule.is_some() {
                    t!("shelf.edit_smart").into_owned().into()
                } else {
                    t!("shelf.set_smart").into_owned().into()
                },
                SidebarAction::ShelfRule(id.clone()),
            ),
        ];
        if id != "default" {
            items.extend([
                (
                    t!("shelf.rename").into_owned().into(),
                    SidebarAction::ShelfRename(id.clone()),
                ),
                (
                    t!("shelf.delete").into_owned().into(),
                    SidebarAction::ShelfDelete(id),
                ),
            ]);
        }
        items
    }
}

/// The Shelf's rows in the sidebar: what they do to the window's tabs goes through
/// [`Sidebar::on_window`].
impl Sidebar {
    /// Where "Copy here" and "Move here" go: the active tab's folder, unless a page (Settings,
    /// Recycle Bin, Home) covers it.
    fn shelf_destination(&self, cx: &gpui::App) -> Option<PathBuf> {
        if self.props.page_shown() {
            return None;
        }
        self.props
            .view
            .as_ref()?
            .read(cx)
            .current_path()
            .map(Path::to_path_buf)
    }

    /// The Shelf row and, when open, its items and actions. `indent`: it stands under the
    /// favorites' list, so its icon lines up with theirs, after the tree's chevron box (#1028).
    #[expect(
        clippy::too_many_lines,
        reason = "The row is one element chain (look, drop target, drag source, menu); split up it reads worse"
    )]
    pub(super) fn render_shelf(&self, indent: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(source) = self.props.view.as_ref().map(gpui::Entity::downgrade) else {
            return Vec::new();
        };
        let shelves = ShelfStore::global(cx).read(cx).shelves().to_vec();
        shelves
            .iter()
            .flat_map(|shelf| self.render_shelf_section(shelf, indent, &source, cx))
            .collect()
    }

    fn render_shelf_section(
        &self,
        shelf: &crate::shelf::Shelf,
        indent: bool,
        source: &gpui::WeakEntity<crate::explorer::Explorer>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let id = shelf.id.clone();
        let open = self.shelf_is_open(&id);
        let active = self
            .props
            .view
            .as_ref()
            .is_some_and(|view| view.read(cx).shelf_id.as_deref() == Some(&id));
        let group: SharedString = format!("shelf-section-{id}").into();
        let turning = self.shelf_cue.live_at(std::time::Instant::now());
        let turn = move |t: f32| {
            gpui::Transformation::rotate(gpui::percentage(if open {
                0.25 * t
            } else {
                0.25 * (1. - t)
            }))
        };
        let chevron = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .text_color(theme::text_subtle());
        let chevron = if turning {
            chevron
                .with_animation(
                    ("shelf-chev", self.shelf_cue.serial()),
                    crate::motion::fast(),
                    move |style, t| style.with_transformation(turn(t)),
                )
                .into_any_element()
        } else {
            chevron.with_transformation(turn(1.)).into_any_element()
        };
        let mark_default = id == "default";
        let shelf_for_menu = shelf.clone();
        let row_id = id.clone();
        let mut header = div()
            .id(format!("shelf-row-{id}"))
            .debug_selector(|| format!("shelf-row-{row_id}"))
            .a11y(gpui::Role::Button, shelf.name.clone())
            .a11y_open_close(
                open,
                self.workspace.clone(),
                move |workspace: &mut Workspace, _, cx| {
                    workspace.toggle_shelf_named(&row_id, cx);
                },
            )
            .when(mark_default, |d| {
                use crate::layout::marks::{Mark, mark};
                mark(d, Mark::Item(crate::layout::Item::Shelf))
            })
            .relative()
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .group(group.clone())
            .gap(theme::s_4())
            .pl(if indent { theme::s_4() } else { theme::s_8() })
            .pr(theme::s_4())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(active, |d| d.bg(theme::selection()))
            .when(!active, |d| d.hover(|style| style.bg(theme::wash())))
            .child(div().size(theme::s_20()).flex_none().child(chevron))
            .child(
                svg()
                    .path(
                        if shelf.smart_rule.is_some() {
                            Icon::Search
                        } else {
                            Icon::Shelf
                        }
                        .path(),
                    )
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            );
        let rename_input = self
            .shelf_rename
            .as_ref()
            .filter(|rename| rename.id == id)
            .map(|rename| rename.input.clone());
        let editing_name = rename_input.is_some();
        header = header.child(
            div().flex_1().min_w_0().pl(theme::s_4()).child(
                div().flex_1().min_w_0().child(
                    div()
                        .when_some(rename_input, |d, input| d.child(input))
                        .when(!editing_name, |d| d.child(shelf.name.clone())),
                ),
            ),
        );
        header = header.child(
            div()
                .flex_none()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(arke_core::format::format_count(shelf.len())),
        );
        let open_id = id.clone();
        let open_button = crate::components::IconButton::new(
            format!("shelf-open-{id}"),
            Icon::Open,
            t!("shelf.open_main"),
        )
        .size(crate::components::IconButtonSize::Small)
        .into_div()
        .invisible()
        .group_hover(group.clone(), gpui::Styled::visible)
        .tooltip(crate::workspace::tooltip(
            t!("shelf.open_main").into_owned(),
        ))
        .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.open_shelf_in_main(&open_id, window, cx);
        }));
        header = header.child(open_button);
        let toggle_id = id.clone();
        let double_click_id = id.clone();
        header = header
            .on_click(self.on_window(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() > 1 {
                    this.open_shelf_in_main(&double_click_id, window, cx);
                    return;
                }
                this.select_shelf(&toggle_id, cx);
                this.toggle_shelf_named(&toggle_id, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, event: &MouseDownEvent, _, cx| {
                    let mut items = this.shelf_menu(&shelf_for_menu);
                    if mark_default {
                        items.extend(section_menu(SidebarSection::Shelf, cx));
                    }
                    this.open_sidebar_menu(event.position, items, cx);
                }),
            )
            .drop_target(Workspace::named_shelf_drop_place(
                &shelf.id,
                self.workspace.clone(),
            ));
        if shelf.len() > 0 {
            let dragged = DraggedFiles::from_shelf(
                source.clone(),
                ShelfDrag {
                    kind: match shelf.items() {
                        [one] => item_kind(one),
                        _ => FileKind::Other,
                    },
                    paths: Arc::new(shelf.present()),
                },
            );
            header = header.on_drag(dragged, |dragged, grab, _, cx| {
                let preview = DragPreview::start(dragged, grab, cx);
                cx.new(|_| preview)
            });
        }
        let mut output = vec![header.into_any_element()];
        if !open {
            return output;
        }
        let mut body = div()
            .id(format!("shelf-body-{id}"))
            .flex()
            .flex_col()
            .drop_target(Workspace::named_shelf_drop_place(
                &id,
                self.workspace.clone(),
            ));
        if let Some(editor) = self
            .shelf_rule_editor
            .as_ref()
            .filter(|editor| editor.id == id)
        {
            body = body.child(self.shelf_rule_editor(editor, cx));
        }
        if shelf.is_empty() {
            body = body.child(
                div()
                    .h(theme::h_row_side())
                    .flex()
                    .items_center()
                    .pl(item_indent())
                    .pr(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("shelf.empty").into_owned()),
            );
        } else {
            for (ix, item) in shelf.items().iter().enumerate() {
                body = body.child(self.shelf_item_row(&id, ix, item, source));
            }
            body = body.child(self.shelf_actions(shelf, cx));
        }
        output.push(body.into_any_element());
        output
    }

    fn shelf_rule_editor(&self, editor: &ShelfRuleEditor, cx: &mut Context<Self>) -> AnyElement {
        let workspace = self.workspace.clone();
        let id = editor.id.clone();
        let has_rule = ShelfStore::global(cx)
            .read(cx)
            .shelf_by_id(&id)
            .is_some_and(|shelf| shelf.smart_rule.is_some());
        let root_drop = div()
            .h(theme::h_ctl())
            .flex_1()
            .min_w_0()
            .child(editor.root.clone())
            .drop_target(Workspace::shelf_root_drop_place(&id, workspace.clone()));
        let refresh_sidebar = cx.entity().downgrade();
        let refresh = div()
            .id(format!("shelf-apply-{id}"))
            .h(theme::h_ctl_sm())
            .px(theme::s_4())
            .flex()
            .items_center()
            .rounded(theme::r_4())
            .cursor_pointer()
            .hover(|d| d.bg(theme::wash()))
            .text_size(theme::fs_11())
            .child(t!("shelf.apply").into_owned())
            .on_click(move |_, window, cx| {
                let _ = refresh_sidebar.update(cx, |sidebar, cx| {
                    sidebar.commit_shelf_rule(window, cx);
                });
            });
        let disable_workspace = workspace;
        let disable_sidebar = cx.entity().downgrade();
        let disable_id = editor.id.clone();
        let disable = has_rule.then(|| {
            div()
                .id(format!("shelf-disable-rule-{id}"))
                .h(theme::h_ctl_sm())
                .px(theme::s_4())
                .flex()
                .items_center()
                .rounded(theme::r_4())
                .cursor_pointer()
                .hover(|d| d.bg(theme::wash()))
                .text_size(theme::fs_11())
                .child(t!("shelf.disable_rule").into_owned())
                .on_click(move |_, _, cx| {
                    let id = disable_id.clone();
                    let _ = disable_sidebar.update(cx, |sidebar, cx| {
                        sidebar.disable_shelf_rule(&id, cx);
                    });
                    let _ = disable_workspace.update(cx, |workspace, cx| {
                        workspace
                            .active_view()
                            .update(cx, |explorer, cx| explorer.shelf_rule_changed(&id, cx));
                    });
                })
        });
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(theme::s_2())
            .pl(item_indent())
            .pr(theme::s_4())
            .child(root_drop)
            .child(div().h(theme::h_ctl()).child(editor.query.clone()))
            .child(
                div()
                    .flex()
                    .gap(theme::s_2())
                    .child(refresh)
                    .children(disable),
            )
            .into_any_element()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One row's look, drag, menu and remove button, kept together like the tree rows"
    )]
    fn shelf_item_row(
        &self,
        shelf_id: &str,
        ix: usize,
        item: &ShelfItem,
        source: &gpui::WeakEntity<crate::explorer::Explorer>,
    ) -> AnyElement {
        let path = item.path.clone();
        let path_shown = path.clone();
        let name = file_name(&path);
        let folder = folder_name(&path);
        let missing = item.missing;
        let tip = if missing {
            let shown = arke_core::path::shown(&path);
            t!("shelf.missing", path = shown.display()).into_owned()
        } else {
            arke_core::path::shown_text(&path)
        };
        let group: SharedString = format!("shelf-item-{ix}").into();
        let menu = vec![
            (
                t!("shelf.show_in_folder").into_owned().into(),
                SidebarAction::ShelfReveal(path.clone()),
            ),
            (
                t!("shelf.remove").into_owned().into(),
                SidebarAction::ShelfRemove {
                    shelf_id: shelf_id.to_owned(),
                    path: path.clone(),
                },
            ),
        ];
        let remove = path.clone();
        let remove_shelf = shelf_id.to_owned();
        let reveal = path.clone();
        let spoken = (name.clone(), folder, missing);
        let row = div()
            .id(format!("shelf-item-{shelf_id}-{ix}"))
            .a11y_lazy(gpui::Role::ListItem, move || {
                let (name, folder, missing) = &spoken;
                let state = if *missing {
                    t!("shelf.missing_short").into_owned()
                } else {
                    String::new()
                };
                crate::a11y::item_label(name, &[folder.as_str(), state.as_str()])
            })
            .group(group.clone())
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            // Lines up under the Shelf label, like a tree child.
            .pl(item_indent())
            .pr(theme::s_4())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .when(missing, |d| d.opacity(0.5))
            .child(if item.is_dir {
                kind_icon(FileKind::Folder, theme::icon())
            } else {
                path_icon(&item.path, theme::icon())
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(theme::s_6())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .when(missing, gpui::Styled::line_through)
                            .child(name),
                    )
                    // Where it is, smaller and fainter than its name; a long path loses its
                    // middle, keeping the drive and the folder it is in. It gives way long
                    // before the name does.
                    .child(
                        div()
                            .flex_shrink(1000.)
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .text_size(theme::fs_11())
                            .text_color(theme::text_subtle())
                            .child(if missing {
                                t!("shelf.missing_short").into_owned()
                            } else {
                                location(&path_shown)
                            }),
                    ),
            )
            .child(
                crate::components::IconButton::new(
                    format!("shelf-remove-{shelf_id}-{ix}"),
                    Icon::Close,
                    t!("shelf.remove"),
                )
                .size(crate::components::IconButtonSize::Small)
                .into_div()
                .invisible()
                .group_hover(group, gpui::Styled::visible)
                .tooltip(crate::workspace::tooltip(t!("shelf.remove").into_owned()))
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    ShelfStore::global(cx)
                        .update(cx, |store, cx| store.remove_from(&remove_shelf, &remove, cx));
                }),
            )
            .tooltip(crate::workspace::tooltip(tip))
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                this.reveal_from_shelf(reveal.clone(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(e.position, menu.clone(), cx);
                }),
            );
        if missing {
            return row.into_any_element();
        }
        let dragged = DraggedFiles::from_shelf(
            source.clone(),
            ShelfDrag {
                paths: Arc::new(vec![path]),
                kind: item_kind(item),
            },
        );
        row.on_drag(dragged, |dragged, grab, _, cx| {
            let preview = DragPreview::start(dragged, grab, cx);
            cx.new(|_| preview)
        })
        .into_any_element()
    }

    /// "Copy here", "Move here" and "Clear" under the items: small subtle buttons with icons in
    /// one group, their icons lined up with the items' icons above, Clear (just its ×) quieter and
    /// a little apart.
    fn shelf_actions(&self, held: &crate::shelf::Shelf, cx: &App) -> AnyElement {
        use crate::components::{Button, ButtonVariant, IconButton, IconButtonSize};
        let shelf_id = held.id.clone();
        let target = self.shelf_destination(cx);
        let can = target.is_some() && !held.present().is_empty();
        let here = target.as_deref().map(file_name);
        let button = |id: String, icon: Icon, label: String, tip: Option<String>| {
            Button::new(id, label)
                .icon(icon)
                .variant(ButtonVariant::Subtle)
                .disabled(!can)
                .into_div()
                .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
        };
        let to_here = |is_move: bool| match &here {
            Some(name) if is_move => t!("shelf.move_to", name = name).into_owned(),
            Some(name) => t!("shelf.copy_to", name = name).into_owned(),
            None => t!("shelf.no_folder").into_owned(),
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(theme::s_2())
            // The buttons' icons start where the items' icons do.
            .pl(item_indent() - Button::subtle_padding())
            .pb(theme::s_4())
            .child(
                button(
                    format!("shelf-copy-here-{shelf_id}"),
                    Icon::Copy,
                    t!("shelf.copy_here").into_owned(),
                    Some(to_here(false)),
                )
                .when(can, |d| {
                    let shelf_id = shelf_id.clone();
                    d.on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                        this.run_shelf_action(
                            &SidebarAction::ShelfToHere {
                                shelf_id: shelf_id.clone(),
                                is_move: false,
                            },
                            window,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                button(
                    format!("shelf-move-here-{shelf_id}"),
                    Icon::Cut,
                    t!("shelf.move_here").into_owned(),
                    Some(to_here(true)),
                )
                .when(can, |d| {
                    let shelf_id = shelf_id.clone();
                    d.on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                        this.run_shelf_action(
                            &SidebarAction::ShelfToHere {
                                shelf_id: shelf_id.clone(),
                                is_move: true,
                            },
                            window,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                // Just its icon, so the three fit one row of the sidebar; the label is the
                // tooltip and what screen readers say.
                IconButton::new(
                    format!("shelf-clear-{shelf_id}"),
                    Icon::Close,
                    t!("shelf.clear_short").into_owned(),
                )
                    .size(IconButtonSize::Small)
                    .icon_color(theme::text_subtle())
                    .into_div()
                    .tooltip(crate::workspace::tooltip(t!("shelf.clear_short").into_owned()))
                // Set a little apart from the two that act on the folder.
                .ml(theme::s_8())
                .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                    this.run_shelf_action(
                        &SidebarAction::ShelfClear(shelf_id.clone()),
                        window,
                        cx,
                    );
                })),
            )
            .into_any_element()
    }
}

/// How far in the shelf's items start, under the Shelf label like a tree child: the row's
/// padding, the chevron's box and the gap after it.
fn item_indent() -> gpui::Pixels {
    theme::s_4() + theme::s_20() + theme::s_4()
}

fn parse_roots(text: &str) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in text
        .split(';')
        .map(str::trim)
        .filter(|root| !root.is_empty())
    {
        let path = PathBuf::from(root);
        if !roots
            .iter()
            .any(|existing| arke_core::path::key(existing) == arke_core::path::key(&path))
        {
            roots.push(path);
        }
    }
    roots
}

fn join_roots(roots: &[PathBuf]) -> String {
    roots
        .iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("; ")
}

/// The folder an item is in, as a path (a drive root keeps its full name, `D:\`).
fn location(path: &Path) -> String {
    arke_core::path::folder_of(path).map_or_default(|parent| arke_core::path::shown_text(&parent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn names_and_folders() {
        assert_eq!(file_name(Path::new(r"C:\a\b.txt")), "b.txt");
        assert_eq!(folder_name(Path::new(r"C:\a\b.txt")), "a");
        assert_eq!(folder_name(Path::new(r"D:\b.txt")), r"D:\");
        assert_eq!(location(Path::new(r"C:\a\b\c.txt")), r"C:\a\b");
        assert_eq!(location(Path::new(r"D:\b.txt")), r"D:\");
        let item = ShelfItem {
            path: PathBuf::from(r"C:\a\photo.JPG"),
            is_dir: false,
            missing: false,
        };
        assert_eq!(item_kind(&item), FileKind::Image);
        let dir = ShelfItem {
            is_dir: true,
            ..item
        };
        assert_eq!(item_kind(&dir), FileKind::Folder);
    }

    #[test]
    fn parses_multiple_roots_and_ignores_duplicates() {
        let roots = parse_roots(r"D:\Movies; E:\4K Archive; D:\Movies");
        assert_eq!(
            roots,
            [PathBuf::from(r"D:\Movies"), PathBuf::from(r"E:\4K Archive")]
        );
        assert_eq!(parse_roots(&join_roots(&roots)), roots);
    }
}
