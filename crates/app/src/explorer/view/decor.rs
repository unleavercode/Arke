//! How an item looks, the same whatever view draws it.
//!
//! [`Explorer::decoration`] works one [`Decoration`] out from the item, the display settings and
//! what the view looked up for the items on screen ([`Marks`], once a frame): the name as shown
//! and the words a search found in it, the icon, the shortcut arrow and the default app's badge,
//! the cloud state, whether the item is dimmed as hidden or faded as cut, and the tooltip of a
//! name cut off. A view places these parts and decides none of them, so a mark can't be in one
//! view and missing in another.
//!
//! One is made for every item drawn, in every frame: it only puts together what is known, and
//! reads and asks nothing.

use std::hash::{Hash as _, Hasher as _};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::Entry;
use arke_core::entry::CloudStatus;
use arke_core::index_query::{Clock, Query};
use arke_core::name_words::NameWords;
use gpui::{
    AnyElement, App, Context, Div, Pixels, RenderImage, SharedString, Stateful, div, prelude::*,
    svg,
};
use rust_i18n::t;

use super::super::Explorer;
use super::super::cloud::States;
use super::super::details::{link_arrow, with_link_badge};
use super::super::ops::CutMarks;
use super::cells::{
    entry_icon, file_icon, folder_with_pictures, known_folder_icon, known_glyph, lists_shares,
    own_visual, with_app_badge,
};
use super::name_text::NameText;
use crate::assets::Icon;
use crate::media::{ItemPicture, MediaKey, VideoMetadata};
use crate::shell::KnownFolder;
use crate::theme;

/// How much shows of an item cut and not pasted yet, and of a hidden picture, like Explorer's.
const FADED: f32 = 0.5;

/// What a view looked up for the items it draws, once a frame, in the order it draws them.
#[derive(Default)]
pub(in crate::explorer) struct Marks {
    /// The folder is a server, and its items are its shares.
    pub(in crate::explorer) shares: bool,
    /// Their thumbnails and own icons, once loaded.
    pub(in crate::explorer) images: Vec<Option<ItemPicture>>,
    /// The icons of the apps that open them ([`Explorer::badges_for`]); none where the icons are
    /// too small to carry one.
    pub(in crate::explorer) apps: Vec<Option<Arc<RenderImage>>>,
    /// What the symbolic links to files among them lead to ([`Explorer::link_targets`]).
    pub(in crate::explorer) targets: Vec<Option<Entry>>,
    /// Which of them are known folders ([`Explorer::known_folders`]).
    pub(in crate::explorer) known: Vec<Option<KnownFolder>>,
    /// Which of them are cut and not pasted yet.
    pub(in crate::explorer) cut: Vec<bool>,
    /// Which names the view cuts off. Only measured where the columns have a width of their own
    /// (the column view and the List view): Details' Name column is the user's to widen, and a
    /// tile shows two lines of the name.
    pub(in crate::explorer) cut_off: Vec<bool>,
    pub(in crate::explorer) cloud: CloudMarks,
    /// Which of them need a password to be taken out of their archive (empty outside of one).
    pub(in crate::explorer) locked: Vec<bool>,
    /// The words searched for, to mark in their names; `None` without a search.
    pub(in crate::explorer) words: Option<NameWords>,
}

/// Where the items' cloud states come from.
#[derive(Default)]
pub(in crate::explorer) enum CloudMarks {
    /// Nowhere: the column view's levels above, whose folder isn't scanned and whose names have
    /// no room for a badge.
    #[default]
    Unread,
    /// The folder shown: whether it is in a sync root, and what its scan found.
    Listed(bool, States),
    /// The same, for search hits. Only those right in the folder shown were scanned: one from
    /// another folder shows what its attributes alone tell, that it is online-only, and not a
    /// check it may not deserve.
    Found(bool, States),
}

impl CloudMarks {
    fn of(&self, entry: &Entry) -> Option<CloudStatus> {
        let (scanned, states) = match self {
            Self::Unread => return None,
            Self::Listed(in_cloud, states) => (*in_cloud, states),
            Self::Found(in_cloud, states) => (*in_cloud && !is_nested(entry), states),
        };
        entry.cloud_status(scanned, states.get(&entry.name).copied())
    }
}

/// Whether `entry` is named by its path: it is in a folder below the one listed or searched.
fn is_nested(entry: &Entry) -> bool {
    arke_core::tree::parent(&entry.name).is_some()
}

/// The icon an item is drawn with.
enum ItemIcon {
    /// A server's share.
    Share,
    /// A folder with the first pictures it holds (#324).
    Pictures(Arc<RenderImage>),
    /// One of the user's own folders (Desktop, Downloads...), with Arke's icon for it (#915).
    Known(KnownFolder),
    /// A thumbnail, the icon Windows has for its type, or the one the user gave the folder.
    Own(Arc<RenderImage>),
    /// The icon in the file itself, a program's or a shortcut's, drawn as big as a thumbnail
    /// (#2315).
    OwnIcon(Arc<RenderImage>),
    /// Arke's icon for the type of what a symbolic link leads to (#1854).
    Target(Entry),
    /// Arke's icon for its type.
    Type,
}

/// How one item looks (see the module docs).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent marks of one item, not a state machine"
)]
pub(in crate::explorer) struct Decoration {
    /// The item, for the marks noted in tests.
    #[cfg(test)]
    item: Arc<str>,
    name: SharedString,
    /// The bytes of `name` that have the words searched for.
    found: Vec<Range<usize>>,
    icon: ItemIcon,
    video_frames: Option<Arc<[Arc<RenderImage>]>>,
    video_metadata: Option<VideoMetadata>,
    /// A symlink or junction, which gets Explorer's shortcut arrow.
    link: bool,
    /// A `.lnk`, whose icon has the arrow already, but not its target's thumbnail when it shows that
    /// instead (#1660): then it gets the arrow too ([`Self::shows_target`]).
    shortcut: bool,
    app: Option<Arc<RenderImage>>,
    cloud: Option<CloudStatus>,
    locked: bool,
    hidden: bool,
    cut: bool,
    tip: Option<SharedString>,
}

#[derive(Clone, Default)]
pub(super) struct VideoScrub {
    pub(super) frame_index: usize,
    pub(super) hovered: bool,
    pub(super) hit_test: Option<(PathBuf, Pixels, Pixels, usize)>,
}

impl Explorer {
    pub(super) fn video_scrub_for_tile(
        &self,
        entry: &Entry,
        decor: &Decoration,
        left: Pixels,
        width: Pixels,
    ) -> VideoScrub {
        let count = decor.video_frame_count();
        let path = (count > 1)
            .then(|| self.model.as_ref().map(|model| entry.path_in(&model.path)))
            .flatten();
        let (frame_index, hovered) = path
            .as_deref()
            .map_or((0, false), |path| self.video_hover_for(path));
        VideoScrub {
            frame_index,
            hovered,
            hit_test: path.map(|path| (path, left, width, count)),
        }
    }

    /// What the items `items` of the folder shown (indexes into `entries`, named `names`) are
    /// decorated by; `images` are their pictures, and their icons are drawn `icon` wide.
    pub(super) fn marks(
        &mut self,
        entries: &[Entry],
        names: &[Arc<str>],
        items: impl Iterator<Item = usize> + Clone,
        images: Vec<Option<ItemPicture>>,
        icon: Pixels,
        cx: &mut Context<Self>,
    ) -> Marks {
        let apps = self.badges_for(entries, items.clone(), &images, icon, cx);
        let here = self.current_path();
        Marks {
            shares: lists_shares(here),
            images,
            apps,
            targets: self.link_targets(here, entries, items.clone(), cx),
            known: self.known_folders(here, entries, items, cx),
            cut: self.cut_flags(names, cx),
            cut_off: Vec::new(),
            cloud: CloudMarks::Listed(
                here.is_some_and(|p| self.in_cloud(p)),
                self.cloud.snapshot(),
            ),
            locked: self.locked_flags(names),
            words: self.searched_words(),
        }
    }

    /// The words typed in the search box, as they are looked for in names: in the folder's own
    /// filtered list and in search results alike.
    fn searched_words(&self) -> Option<NameWords> {
        if !self.search.mode && !self.is_filtering() {
            return None;
        }
        // The clock only shifts date ranges, which aren't in the names.
        NameWords::of(&Query::parse(&self.query, Clock::default()).text)
    }

    /// What the search hits `hits`, named by their path below `root`, are decorated by.
    pub(super) fn hit_marks(
        &mut self,
        root: &Path,
        hits: &[Entry],
        cx: &mut Context<Self>,
    ) -> Marks {
        // "Search in this folder" looks in another folder than the one shown, and a search of the
        // whole PC has no root: no hit of theirs was scanned.
        let here = self.current_path() == Some(root);
        Marks {
            images: self.hit_icons(root, hits, cx),
            targets: self.link_targets(Some(root), hits, 0..hits.len(), cx),
            known: self.known_folders(Some(root), hits, 0..hits.len(), cx),
            cut: self.hits_cut(root, hits, cx),
            cloud: CloudMarks::Found(here && self.in_cloud(root), self.cloud.snapshot()),
            words: self.searched_words(),
            // The icons are too small for an app's badge, as in the other rows.
            ..Marks::default()
        }
    }

    /// The icons of their own that search hits show once loaded (a program's, the one the user
    /// gave a folder, Windows' for a type), as the rows of their folders do.
    fn hit_icons(
        &mut self,
        root: &Path,
        hits: &[Entry],
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        let icon_px =
            crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
        // Hits of a search of the whole PC (no root) are on any drive, the others on one.
        let allowed = (!root.as_os_str().is_empty()).then(|| self.media_ok(root, cx));
        let keys: Vec<Option<MediaKey>> = hits
            .iter()
            .map(|hit| {
                let path = root.join(&*hit.name);
                // The index may be behind on which files are only in the cloud, and reading one
                // for its icon would download it: there only the folder shown is sure.
                let sure = !is_nested(hit) || !self.in_cloud(&path);
                let read = sure && allowed.unwrap_or_else(|| self.media_ok(&path, cx));
                let key = if read {
                    self.media
                        .update(cx, |media, cx| media.shown_key(path, hit, None, cx))
                } else {
                    MediaKey::unread(root, hit, false)
                };
                key.map(|key| key.with_icon_px(icon_px))
            })
            .collect();
        let wanted: Vec<MediaKey> = keys.iter().flatten().cloned().collect();
        let view = cx.entity_id();
        self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = self.media.read(cx);
        keys.iter()
            .map(|key| key.as_ref().and_then(|key| media.picture(key)))
            .collect()
    }

    /// Which of the search hits are cut and not pasted yet: each is asked with its own folder,
    /// which the cut items are marked with. Nothing is, usually, and then none is asked.
    fn hits_cut(&self, root: &Path, hits: &[Entry], cx: &App) -> Vec<bool> {
        if !cx.has_global::<CutMarks>() {
            return Vec::new();
        }
        hits.iter()
            .map(|hit| {
                let name: Arc<str> = Arc::from(arke_core::tree::leaf(&hit.name));
                root.join(&*hit.name)
                    .parent()
                    .is_some_and(|dir| self.cut_flags_in(dir, &[name], cx) == [true])
            })
            .collect()
    }

    /// How `entry`, the `k`th item `marks` are of, looks.
    pub(in crate::explorer) fn decoration(
        &self,
        k: usize,
        entry: &Entry,
        marks: &Marks,
    ) -> Decoration {
        let image = marks.images.get(k).cloned().flatten();
        let video_frames = image
            .as_ref()
            .and_then(|picture| picture.video_frames.clone());
        let video_metadata = image.as_ref().and_then(|picture| picture.video_metadata);
        let icon = match (image, marks.known.get(k).copied().flatten()) {
            _ if marks.shares => ItemIcon::Share,
            // A plain folder only gets an image for its pictures: a custom icon makes it another
            // kind of folder, and a known folder shows its own icon.
            (Some(pictures), None) if MediaKey::shows_pictures(entry) => {
                ItemIcon::Pictures(pictures.image)
            }
            (Some(own), _) if own.own_icon => ItemIcon::OwnIcon(own.image),
            (Some(own), _) => ItemIcon::Own(own.image),
            (None, Some(kind)) if known_glyph(kind).is_some() => ItemIcon::Known(kind),
            (None, _) => marks
                .targets
                .get(k)
                .cloned()
                .flatten()
                .map_or(ItemIcon::Type, ItemIcon::Target),
        };
        let cut_off = marks.cut_off.get(k).copied().unwrap_or(false);
        let name = self.shown_name_of(entry);
        let found = marks
            .words
            .as_ref()
            .map_or_default(|words| found_in(words, entry, &name));
        Decoration {
            #[cfg(test)]
            item: Arc::clone(&entry.name),
            name,
            found,
            icon,
            video_frames,
            video_metadata,
            link: entry.is_link(),
            shortcut: entry.extension() == "lnk",
            app: marks.apps.get(k).cloned().flatten(),
            cloud: marks.cloud.of(entry),
            locked: marks.locked.get(k).copied().unwrap_or(false),
            hidden: entry.dimmed(),
            cut: marks.cut.get(k).copied().unwrap_or(false),
            tip: cut_off.then(|| whole_name(entry)),
        }
    }
}

pub(super) fn video_scrub_overlay(
    hit_test: Option<(PathBuf, Pixels, Pixels, usize)>,
    thumb_width: Pixels,
    thumb_height: Pixels,
    cx: &mut Context<Explorer>,
) -> Option<gpui::Stateful<Div>> {
    let (path, left, _, count) = hit_test?;
    let width = f32::from(thumb_width);
    let move_path = path.clone();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    Some(
        div()
            .id(("video-scrub", hasher.finish()))
            .absolute()
            .top_0()
            .left_0()
            .w(thumb_width)
            .h(thumb_height * 0.25)
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    let rel_x = f32::from(event.position.x - left);
                    this.video_hover_moved(&move_path, rel_x, width, count, cx);
                }),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.video_hover_changed(&path, *hovered, cx);
            })),
    )
}

pub(super) fn video_frame_indicator(count: usize, active: usize) -> Option<Div> {
    (count > 1).then(|| {
        div()
            .absolute()
            .top(theme::s_6())
            .left(theme::s_6())
            .right(theme::s_6())
            .flex()
            .gap(theme::s_4())
            .children((0..count).map(|index| {
                div()
                    .flex_1()
                    .h(gpui::px(3.))
                    .rounded(theme::R_FULL)
                    .bg(if index == active {
                        theme::video_ink()
                    } else {
                        theme::video_ink_muted()
                    })
            }))
    })
}

/// The bytes of `shown`, `entry`'s name as shown, that have `words`. They are looked for in the
/// whole name, as the search did: a word may run into an extension that is hidden.
fn found_in(words: &NameWords, entry: &Entry, shown: &str) -> Vec<Range<usize>> {
    let whole = arke_core::tree::leaf(entry.shown_name());
    if !whole.starts_with(shown) {
        return words.find(shown);
    }
    words
        .find(whole)
        .into_iter()
        .filter(|found| found.start < shown.len())
        .map(|found| found.start..found.end.min(shown.len()))
        .collect()
}

/// The name a cut-off one's tooltip tells: the file's, extension included.
fn whole_name(entry: &Entry) -> SharedString {
    SharedString::from(&*entry.name)
}

impl Decoration {
    #[cfg(test)]
    fn drew(&self, mark: impl Into<String>) {
        drawn::mark(&self.item, mark);
    }

    /// With a tooltip if `cut_off` says the view cuts off the name shown, for a view that measures
    /// it here rather than in [`Marks::cut_off`].
    pub(in crate::explorer) fn tipped(
        mut self,
        entry: &Entry,
        cut_off: impl FnOnce(&str) -> bool,
    ) -> Self {
        if cut_off(&self.name) {
            self.tip = Some(whole_name(entry));
        }
        self
    }

    /// The name as shown: a folder's localized one (#370), without the extension while they are
    /// hidden, and never a shortcut's (#889).
    pub(in crate::explorer) fn name(&self) -> SharedString {
        #[cfg(test)]
        self.drew(format!("name: {}", self.name));
        self.name.clone()
    }

    /// [`Self::name`] as the views draw it, with the words searched for marked.
    pub(in crate::explorer) fn name_text(&self) -> NameText {
        self.marked_name(theme::found_wash())
    }

    /// [`Self::name_text`] over the shade on a picture, which is dark in every theme.
    pub(super) fn name_on_picture(&self) -> NameText {
        self.marked_name(theme::video_wash())
    }

    fn marked_name(&self, wash: gpui::Rgba) -> NameText {
        #[cfg(test)]
        if !self.found.is_empty() {
            let words: Vec<&str> = self.found.iter().map(|at| &self.name[at.clone()]).collect();
            self.drew(format!("found: {}", words.join("|")));
        }
        NameText::new(self.name(), self.found.clone(), wash)
    }

    /// The whole name, for the tooltip of one the view cuts off.
    pub(in crate::explorer) fn tip(&self) -> Option<SharedString> {
        #[cfg(test)]
        if self.tip.is_some() {
            self.drew("tooltip");
        }
        self.tip.clone()
    }

    /// `el`, the item's row or tile, in a hidden item's color if it is one, and translucent while
    /// it is cut.
    pub(in crate::explorer) fn dress<E: Styled>(&self, el: E) -> E {
        #[cfg(test)]
        {
            if self.hidden {
                self.drew("dimmed");
            }
            if self.cut {
                self.drew("cut");
            }
        }
        let el = el.text_color(if self.hidden {
            theme::text_subtle()
        } else {
            theme::text()
        });
        if self.cut { el.opacity(FADED) } else { el }
    }

    /// `picture`, which fills the item's tile on the photo wall, faded for a hidden item: the name
    /// only shows under the pointer there, so its color says nothing. One that is cut too is faded
    /// with its whole tile already.
    pub(super) fn fade_hidden<E: Styled>(&self, picture: E) -> E {
        if !self.hidden || self.cut {
            return picture;
        }
        #[cfg(test)]
        self.drew("faded picture");
        picture.opacity(FADED)
    }

    /// A link's shortcut arrow over a picture that fills its tile, as big as on an icon `icon`
    /// wide.
    pub(super) fn arrow_on_picture(&self, icon: Pixels) -> Option<Div> {
        // Only asked for an item whose picture fills its tile: a shortcut's is its target's.
        (self.link || self.shortcut).then(|| {
            #[cfg(test)]
            self.drew("link arrow");
            div()
                .absolute()
                .left(theme::s_6())
                .bottom(theme::s_6())
                .child(link_arrow(icon))
        })
    }

    /// Whether it shows the icon in the file itself ([`ItemIcon::OwnIcon`]).
    pub(super) const fn shows_own_icon(&self) -> bool {
        matches!(self.icon, ItemIcon::OwnIcon(_))
    }

    /// The item's own picture, if that is what it shows ([`ItemIcon::Own`]).
    pub(super) fn picture(&self) -> Option<&Arc<RenderImage>> {
        if let ItemIcon::Own(image) = &self.icon {
            Some(image)
        } else {
            None
        }
    }

    pub(super) fn video_frame_count(&self) -> usize {
        self.video_frames.as_ref().map_or(0, |frames| frames.len())
    }

    pub(super) fn video_resolution(&self) -> Option<&'static str> {
        let (width, height) = self.video_metadata?.0?;
        Self::video_resolution_label(width, height)
    }

    pub(super) fn video_duration(&self) -> Option<String> {
        let duration = self.video_metadata?.1?;
        Some(Self::format_video_duration(duration))
    }

    pub(super) fn video_frame(&self, index: usize) -> Option<&Arc<RenderImage>> {
        self.video_frames.as_ref()?.get(index)
    }

    fn video_resolution_label(width: u32, height: u32) -> Option<&'static str> {
        (width > 0 && height > 0).then(|| match width.min(height) {
            2160.. => "4K",
            1080.. => "1080p",
            720.. => "720p",
            540.. => "540p",
            _ => "LQ",
        })
    }

    fn format_video_duration(duration: f64) -> String {
        let seconds = duration.round() as u64;
        let hours = seconds / 3600;
        let minutes = (seconds % 3600) / 60;
        let seconds = seconds % 60;
        if hours > 0 {
            format!("{hours}:{minutes:02}:{seconds:02}")
        } else {
            format!("{minutes:02}:{seconds:02}")
        }
    }

    /// The item's icon, `icon` wide, or its thumbnail, `image` wide, on a display scaled by
    /// `scale`: with the shortcut arrow of a symlink or junction, and the icon of the app that
    /// opens it on one of Arke's own type icons (#280).
    pub(in crate::explorer) fn visual(
        &self,
        entry: &Entry,
        image: Pixels,
        icon: Pixels,
        scale: f32,
    ) -> AnyElement {
        self.visual_at_frame(entry, image, icon, scale, 0)
    }

    pub(in crate::explorer) fn visual_at_frame(
        &self,
        entry: &Entry,
        image: Pixels,
        icon: Pixels,
        scale: f32,
        frame: usize,
    ) -> AnyElement {
        let arrow = self.link || self.shows_target();
        #[cfg(test)]
        self.drew_icon(icon, arrow);
        // How wide it is drawn, for the arrow in its corner.
        let side = match &self.icon {
            ItemIcon::OwnIcon(_) => image,
            _ => icon,
        };
        let visual = match &self.icon {
            ItemIcon::Share => crate::assets::tinted(Icon::NetDrive, icon, theme::text_muted()),
            ItemIcon::Pictures(pictures) => folder_with_pictures(Arc::clone(pictures), icon),
            ItemIcon::Known(kind) => known_visual(entry, *kind, icon),
            ItemIcon::Own(own) => own_visual(
                self.video_frame(frame)
                    .cloned()
                    .unwrap_or_else(|| Arc::clone(own)),
                image,
                icon,
                scale,
            ),
            ItemIcon::OwnIcon(own) => file_icon(Arc::clone(own), image),
            ItemIcon::Target(target) => entry_icon(target, icon),
            ItemIcon::Type => entry_icon(entry, icon),
        };
        let visual = if arrow {
            with_link_badge(visual, side)
        } else {
            visual
        };
        with_app_badge(visual, self.app.clone(), icon)
    }

    /// Whether the item is a shortcut that shows its target's thumbnail (#1660) rather than its own
    /// icon. The shortcut's icon has the arrow in it; the thumbnail gets it drawn over it.
    const fn shows_target(&self) -> bool {
        self.shortcut && matches!(&self.icon, ItemIcon::Own(_))
    }

    #[cfg(test)]
    fn drew_icon(&self, icon: Pixels, arrow: bool) {
        match &self.icon {
            ItemIcon::Share => self.drew("icon: share"),
            ItemIcon::Pictures(_) => self.drew("icon: pictures"),
            ItemIcon::Known(kind) => self.drew(format!("icon: {kind:?}")),
            ItemIcon::Own(_) | ItemIcon::OwnIcon(_) => self.drew("icon: own"),
            ItemIcon::Target(target) => self.drew(format!("icon: as {}", target.name)),
            ItemIcon::Type => self.drew("icon: type"),
        }
        if arrow {
            self.drew("link arrow");
        }
        if self.app.is_some() && super::cells::app_badge_side(icon).is_some() {
            self.drew("app badge");
        }
    }

    /// The cloud state after the name, like Explorer: a cloud for online-only; inside sync roots a
    /// check for local files, a filled one for "Always keep on this device", arrows while syncing
    /// and a warning for files that aren't synced. In an archive, which is in no cloud, a lock for
    /// what needs the password. Hover names the state.
    pub(super) fn state_badge(&self, ix: usize) -> Option<Stateful<Div>> {
        use CloudStatus as S;
        let (icon, color, tip) = if self.locked {
            #[cfg(test)]
            self.drew("locked");
            (Icon::Lock, theme::text_subtle(), t!("archive.locked"))
        } else {
            let status = self.cloud?;
            #[cfg(test)]
            self.drew(format!("cloud: {status:?}"));
            match status {
                S::OnlineOnly => (Icon::Cloud, theme::text_subtle(), t!("cloud.online_only")),
                S::Local => (Icon::CloudLocal, theme::synced(), t!("cloud.local")),
                S::Pinned => (Icon::CloudPinned, theme::synced(), t!("cloud.pinned")),
                S::Syncing => (Icon::CloudSyncing, theme::syncing(), t!("cloud.syncing")),
                S::NotSynced => (Icon::CloudError, theme::danger(), t!("cloud.not_synced")),
            }
        };
        Some(
            div()
                .id(("state-badge", ix))
                .flex_none()
                .tooltip(crate::workspace::tooltip(tip.into_owned()))
                .child(
                    svg()
                        .path(icon.path())
                        .size(theme::icon())
                        .text_color(color),
                ),
        )
    }

    /// [`Self::state_badge`] for a tile, where a picture may lie under it: on a small round
    /// surface of its own, as the play mark is, so it reads on any photo.
    pub(super) fn state_on_tile(&self, ix: usize) -> Option<Stateful<Div>> {
        Some(
            self.state_badge(ix)?
                .size(theme::s_20())
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::R_FULL)
                .bg(theme::overlay())
                .shadow(theme::elev_tooltip()),
        )
    }
}

#[cfg(test)]
mod video_metadata_tests {
    use super::Decoration;

    #[test]
    fn resolution_uses_the_shorter_side() {
        assert_eq!(Decoration::video_resolution_label(3840, 2160), Some("4K"));
        assert_eq!(
            Decoration::video_resolution_label(1920, 1080),
            Some("1080p")
        );
        assert_eq!(Decoration::video_resolution_label(1280, 720), Some("720p"));
        assert_eq!(Decoration::video_resolution_label(960, 540), Some("540p"));
        assert_eq!(Decoration::video_resolution_label(720, 1280), Some("720p"));
        assert_eq!(Decoration::video_resolution_label(480, 854), Some("LQ"));
        assert_eq!(Decoration::video_resolution_label(0, 0), None);
    }

    #[test]
    fn duration_uses_minute_and_hour_formats() {
        assert_eq!(Decoration::format_video_duration(61.0), "01:01");
        assert_eq!(Decoration::format_video_duration(3599.0), "59:59");
        assert_eq!(Decoration::format_video_duration(3600.0), "1:00:00");
    }
}

/// A known folder's icon (#915); the plain folder's for one without an icon of its own.
fn known_visual(entry: &Entry, kind: KnownFolder, icon: Pixels) -> AnyElement {
    known_folder_icon(kind, icon).map_or_else(
        || entry_icon(entry, icon),
        |known| {
            let name = Arc::clone(&entry.name);
            known
                .debug_selector(move || format!("known-icon:{name}:{kind:?}"))
                .into_any_element()
        },
    )
}

/// Tests: the marks the views drew of each item, noted where each is drawn, so a view that leaves
/// one out is told from one that draws it (the window has no text or opacity to read back).
#[cfg(test)]
pub(crate) mod drawn {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    /// The marks drawn, by the item's file name.
    pub(crate) type Drawn = BTreeMap<String, BTreeSet<String>>;

    thread_local! {
        static DRAWN: RefCell<Drawn> = RefCell::default();
    }

    /// `mark` was drawn of the item named `name` (a nested row's path stands for its file).
    pub(in crate::explorer) fn mark(name: &str, mark: impl Into<String>) {
        let item = arke_core::tree::leaf(name).to_owned();
        DRAWN.with_borrow_mut(|drawn| drawn.entry(item).or_default().insert(mark.into()));
    }

    /// What was drawn since it was last taken.
    pub(crate) fn take() -> Drawn {
        DRAWN.take()
    }
}
