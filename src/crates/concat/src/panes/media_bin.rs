// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The media bin: the project's files as cards, filtered, sorted and
//! selected.
//!
//! The bin owns what is the window's about the media and not the
//! document's: the integer row Slint knows each item by, the selection,
//! the filter and the sort, and the card artwork. The peaks and
//! filmstrips are not here: the lanes draw them too, so they stay on the
//! controller's art store. An import probes on a worker and comes back
//! as [`MediaMsg::Imported`], one batch of `AddMedia` commands.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use concat_doc::commands::Command;
use concat_doc::model::{self, Media, MediaId, MediaOrigin, Model};
use concat_host::media::{self, MediaSummary};

use crate::doc_view;

use crate::format::{WAVE_FLOOR, wave_path};
use crate::host::{probe_error, spawn_in_project};
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::studio::Studio;
use crate::ui::{FolderCrumbData, MediaFilter, MediaItemData, MediaKind};

/// Everything that can happen to the bin.
#[derive(Clone, Debug)]
pub enum MediaMsg {
    FilterChanged(MediaFilter),
    /// 0 added, 1 name, 2 kind.
    SortChanged(i32),
    /// A card clicked, by its row. `toggle` (Ctrl/Cmd) adds or removes
    /// one card; `range` (Shift) selects from the anchor to this card in
    /// the visible order (#696).
    Select {
        row: i32,
        toggle: bool,
        range: bool,
    },
    /// A marquee closed over the grid: the block of cells it caught.
    Band {
        columns: i32,
        from_col: i32,
        to_col: i32,
        from_row: i32,
        to_row: i32,
        additive: bool,
    },
    /// The bin took a press: Ctrl+A should select its cards (#696).
    Focused,
    /// Every visible card, for Ctrl+A while the bin has focus (#696).
    SelectAll,
    Remove(i32),
    RemoveSelected,
    /// Files picked, dropped or handed over by the platform.
    Import(Vec<PathBuf>),
    /// A folder picked for import: everything media it holds, its
    /// subfolders' media with it.
    ImportFolder(PathBuf),
    /// The import's worker is done probing. Each file comes with the
    /// folder a folder import brought it in from, if one did.
    Imported(Vec<Result<(MediaSummary, Option<String>), String>>),
    /// A crumb, or a folder tile opened: the bin now shows that folder's
    /// contents. Empty names the root, the flat imports. Session state:
    /// the bin is back at the root next launch.
    OpenFolder(String),
    /// Everything selected goes on the timeline at the playhead.
    AddSelectedAtPlayhead,
}

/// One card of the bin: a file of the document, and its id as the panels
/// hold it. Reads as the file it is.
#[derive(Clone)]
pub struct Card<'a> {
    pub id: String,
    pub media: MediaId,
    pub item: &'a Media,
}

impl std::ops::Deref for Card<'_> {
    type Target = Media;
    fn deref(&self) -> &Media {
        self.item
    }
}

/// The bin's state.
pub struct MediaBin {
    /// Slint's rows are integers; the document's ids are strings. Assigned
    /// once per id and never reused, so a payload in flight names the row it
    /// was dragged from.
    rows: HashMap<String, i32>,
    next_row: i32,
    pub selected: HashSet<String>,
    /// The last plain or toggled click: Shift+click selects from here
    /// through the card in the visible order (#696).
    anchor: Option<String>,
    pub filter: MediaFilter,
    /// 0 = Added, 1 = Name, 2 = Kind
    pub sort: usize,
    /// The cards' pictures by media id.
    pub thumbs: HashMap<String, slint::Image>,
    /// A card's waveform path by media id, with the peaks it was drawn
    /// from and the duration it spans: the rows are rebuilt on every
    /// publish, thirty times a second in playback, and the path is the
    /// one expensive line of a row.
    waves: std::cell::RefCell<HashMap<String, (usize, f32, slint::SharedString)>>,
    /// The folder the bin is inside, by its full label (`Vacation/Day 1`);
    /// none at the root, where the flat imports and the top folders show.
    opened: Option<String>,
    /// The integer row Slint knows each folder tile by, negative so a
    /// folder row can never meet a card row. Minted once per label and
    /// never reused, like the cards' rows.
    folder_rows: HashMap<String, i32>,
    next_folder_row: i32,
}

impl Default for MediaBin {
    fn default() -> Self {
        Self {
            rows: HashMap::new(),
            next_row: 1,
            selected: HashSet::new(),
            anchor: None,
            filter: MediaFilter::All,
            sort: 0,
            thumbs: HashMap::new(),
            waves: Default::default(),
            opened: None,
            folder_rows: HashMap::new(),
            next_folder_row: -1,
        }
    }
}

impl MediaBin {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: MediaMsg, studio: &mut Studio) {
        match msg {
            MediaMsg::FilterChanged(filter) => self.filter = filter,
            MediaMsg::SortChanged(index) => self.sort = (index.max(0) as usize).min(2),
            MediaMsg::Select { row, toggle, range } => {
                // A folder tile's row opens the folder: the grid becomes
                // its contents. What was selected was selected in the
                // scope left behind, so it clears.
                if let Some(label) = self.folder_by_row(row) {
                    studio.media_focused = true;
                    self.open_into(label);
                    return;
                }
                let Some(id) = self
                    .by_row(studio.committed(), row)
                    .map(|item| item.id.clone())
                else {
                    return;
                };
                studio.media_focused = true;
                self.select(studio.committed(), id.clone(), toggle, range);
                // A plain click shows a picture on the monitor, or plays a
                // sound, without putting it on the timeline.
                if !toggle && !range {
                    studio.preview_media(&id, row);
                }
            }
            MediaMsg::Band {
                columns,
                from_col,
                to_col,
                from_row,
                to_row,
                additive,
            } => {
                studio.media_focused = true;
                self.selected = self.band(
                    studio.committed(),
                    columns,
                    (from_col, to_col),
                    (from_row, to_row),
                    additive,
                );
            }
            MediaMsg::Focused => studio.media_focused = true,
            MediaMsg::SelectAll => {
                studio.media_focused = true;
                self.selected = self
                    .visible(studio.committed())
                    .into_iter()
                    .map(|item| item.id.clone())
                    .collect();
            }
            MediaMsg::Remove(row) => {
                // A folder tile wears the same cross as a card, and its
                // row names a folder, not a file: asking it to remove a
                // file by that row finds nothing and says nothing. The
                // cross asks first, the way the tile's menu does, for a
                // folder is many files and the clips on them at once.
                if let Some(label) = self.folder_by_row(row) {
                    studio.ask_remove_folder(&label);
                    return;
                }
                if let Some((id, media)) = self
                    .by_row(studio.committed(), row)
                    .map(|item| (item.id.clone(), item.media))
                {
                    self.selected.remove(&id);
                    studio.apply(Command::RemoveMedia { media });
                }
            }
            MediaMsg::RemoveSelected => {
                let doomed: Vec<String> = self.selected.drain().collect();
                if doomed.is_empty() {
                    return;
                }
                studio.apply(Command::Batch {
                    commands: doomed
                        .iter()
                        .filter_map(|id| doc_view::parse::<MediaId>(id))
                        .map(|media| Command::RemoveMedia { media })
                        .collect(),
                });
            }
            MediaMsg::Import(paths) => {
                if paths.is_empty() || studio.session.is_none() {
                    return;
                }
                // A file imported on its own belongs to no folder.
                spawn_in_project(
                    move || {
                        paths
                            .iter()
                            .map(|path| {
                                media::probe(&path.to_string_lossy()).map(|summary| (summary, None))
                            })
                            .collect::<Vec<_>>()
                    },
                    |studio, _, _, results| studio.handle(Msg::Media(MediaMsg::Imported(results))),
                );
            }
            MediaMsg::ImportFolder(root) => {
                if studio.session.is_none() {
                    return;
                }
                // The walk on the worker: none of it on the window's
                // thread. The extension list is the import dialog's own,
                // so a folder import cannot bring in a file the file
                // import would not.
                let labeled = root.clone();
                spawn_in_project(
                    move || media::collect_media_files(&root, crate::IMPORT_MEDIA_EXTENSIONS),
                    move |_, _, _, files| {
                        // And the probes over the pool, a slice a worker:
                        // one worker reading two hundred files in turn
                        // took four and a half minutes, and the wait was
                        // the import's only news.
                        crate::host::spawn_in_project_fanned(
                            files,
                            move |path| {
                                media::probe(&path.to_string_lossy()).map(|summary| {
                                    (summary, media::relative_folder(&labeled, path))
                                })
                            },
                            |studio, _, _, results| {
                                studio.handle(Msg::Media(MediaMsg::Imported(results)))
                            },
                        );
                    },
                );
            }
            MediaMsg::Imported(results) => {
                let (commands, failures) = import_commands(&results);
                let added = commands.len();
                if !commands.is_empty() {
                    studio.apply(Command::Batch { commands });
                }
                if let Some(error) = failures.first() {
                    studio.notify(&probe_error(error), true);
                } else if added > 0 {
                    studio.notify(
                        &if added == 1 {
                            t("mediaBin.importedOneFile")
                        } else {
                            tf("mediaBin.importedFiles", &[&added])
                        },
                        false,
                    );
                }
            }
            MediaMsg::OpenFolder(label) => self.open_into(label),
            MediaMsg::AddSelectedAtPlayhead => {
                // Onto the timeline: the monitor goes back to it.
                studio.close_source();
                let media: Vec<MediaId> = cards(studio.committed())
                    .filter(|item| self.selected.contains(&item.id))
                    .map(|item| item.media)
                    .collect();
                // One after another on one lane, as one step - not each at
                // the playhead on a lane of its own, which stacked them.
                let start = doc_view::tick(f64::from(studio.playhead.max(0.0)));
                studio.apply(Command::AddClipsInSequence {
                    media,
                    lane: None,
                    start,
                    ripple: false,
                });
            }
        }
    }

    /// Gives every media item the integer row Slint knows it by. New items
    /// get the next number; nothing is ever renumbered.
    pub fn assign_rows(&mut self, doc: &Model) {
        for id in doc.media.ids() {
            let id = id.to_string();
            if !self.rows.contains_key(&id) {
                self.rows.insert(id, self.next_row);
                self.next_row += 1;
            }
        }
        self.assign_folder_rows(doc);
    }

    /// Gives every folder label in the bin the integer row its tile goes
    /// by, the way [`Self::assign_rows`] mints the cards': once per label
    /// and never reused, negative, so a gesture in flight cannot land on
    /// the wrong folder when another is removed, and a folder row can
    /// never meet a card row.
    fn assign_folder_rows(&mut self, doc: &Model) {
        for (_, item) in doc.media.iter() {
            let Some(label) = item.folder.as_ref() else {
                continue;
            };
            if self.folder_rows.contains_key(label) {
                continue;
            }
            self.folder_rows.insert(label.clone(), self.next_folder_row);
            self.next_folder_row -= 1;
        }
    }

    /// The folder a tile's row opens, if the row names one.
    pub(crate) fn folder_by_row(&self, row: i32) -> Option<String> {
        self.folder_rows
            .iter()
            .find(|(_, held)| **held == row)
            .map(|(label, _)| label.clone())
    }

    /// The bin steps out of a folder that has gone. A removed folder has
    /// no cards left to show, and a crumb bar over a folder that is not
    /// there is a path out of nothing; the selection went with the cards
    /// it was made of, and the bin stands at the root again.
    pub fn forget_folder(&mut self, label: &str) {
        let inside = self
            .opened
            .as_deref()
            .is_some_and(|held| held == label || held.starts_with(&format!("{label}/")));
        if inside {
            self.opened = None;
            self.selected.clear();
            self.anchor = None;
        }
    }

    /// Opens the bin onto a folder, empty naming the root. Whatever was
    /// selected was selected in the scope left behind, so it goes, and
    /// with it the anchor a Shift range measures from.
    fn open_into(&mut self, label: String) {
        self.opened = (!label.is_empty()).then_some(label);
        self.selected.clear();
        self.anchor = None;
    }

    /// The item Slint's row names, if it is still in the project.
    pub fn by_row<'a>(&self, doc: &'a Model, row: i32) -> Option<Card<'a>> {
        let id = self.rows.iter().find(|(_, held)| **held == row)?.0;
        card(doc, id)
    }

    /// The row an id is shown at, for a message that names rows.
    pub fn row_of(&self, id: &str) -> Option<i32> {
        self.rows.get(id).copied()
    }

    /// Whether the filter lets an item through. The Media shelves, "All
    /// media" included, are the imports: a file the editor made is on its
    /// origin's shelf under Generated and nowhere else, so a read-aloud
    /// voice is not also the fifth thing under Audio.
    fn shows(filter: MediaFilter, item: &Media) -> bool {
        let imported = item.origin.is_none();
        match filter {
            MediaFilter::All => imported,
            MediaFilter::Video => imported && item.kind == model::MediaKind::Video,
            MediaFilter::Audio => imported && item.kind == model::MediaKind::Audio,
            MediaFilter::Images => imported && item.kind == model::MediaKind::Image,
            MediaFilter::Speech => item.origin == Some(MediaOrigin::Speech),
            MediaFilter::Processed => item.origin == Some(MediaOrigin::Processed),
        }
    }

    /// A click: one card, a Ctrl/Cmd toggle, or a Shift range from the
    /// anchor through this card in the visible order (#696).
    fn select(&mut self, doc: &Model, id: String, toggle: bool, range: bool) {
        if range {
            let visible = self.visible(doc);
            let anchor = self
                .anchor
                .as_ref()
                .and_then(|anchor| visible.iter().position(|item| item.id == *anchor));
            let here = visible.iter().position(|item| item.id == id);
            if let (Some(a), Some(b)) = (anchor, here) {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                let slice = &visible[lo..=hi];
                self.selected = slice.iter().map(|item| item.id.clone()).collect();
                return;
            }
            // No usable anchor: fall through as a plain click.
        }
        if toggle {
            if !self.selected.remove(&id) {
                self.selected.insert(id.clone());
            }
            self.anchor = Some(id);
        } else {
            self.selected.clear();
            self.selected.insert(id.clone());
            self.anchor = Some(id);
        }
    }

    /// A marquee closed over the grid, as the block of cells it caught.
    /// The walk is over the entries — folder tiles and cards together,
    /// because that is what the grid was laid out from (#696) — and a
    /// folder tile is nothing a band can catch: it is a door, not a card.
    fn band(
        &self,
        doc: &Model,
        columns: i32,
        (from_col, to_col): (i32, i32),
        (from_row, to_row): (i32, i32),
        additive: bool,
    ) -> HashSet<String> {
        let mut next = if additive {
            self.selected.clone()
        } else {
            HashSet::new()
        };
        let columns = columns.max(1);
        for (cell, entry) in (0..).zip(self.entries(doc)) {
            let (row, col) = (cell / columns, cell % columns);
            if row >= from_row
                && row <= to_row
                && col >= from_col
                && col <= to_col
                && let Entry::File(item) = entry
            {
                next.insert(item.id.clone());
            }
        }
        next
    }

    /// The items the bin shows, filtered and in the chosen order — the
    /// pool the sections and the display are cut from, whatever folders
    /// hold, and whatever a collapse toggle has shut.
    fn sorted<'a>(&self, doc: &'a Model) -> Vec<Card<'a>> {
        let mut visible: Vec<Card<'a>> = cards(doc)
            .filter(|item| Self::shows(self.filter, item))
            .collect();
        match self.sort {
            // Added: the import order, as the document keeps it.
            0 => {}
            1 => visible.sort_by_key(|item| item.name.to_lowercase()),
            // Video, then audio, then stills; each by name.
            2 => visible.sort_by(|a, b| {
                let rank = |kind: &model::MediaKind| match kind {
                    model::MediaKind::Video => 0,
                    model::MediaKind::Audio => 1,
                    model::MediaKind::Image => 2,
                    model::MediaKind::Unknown(_) => 3,
                };
                rank(&a.kind)
                    .cmp(&rank(&b.kind))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            _ => {}
        }
        visible
    }

    /// The grid the bin is showing: the folders open from here — a folder
    /// tile each, by name, its tile saying how many files it holds on this
    /// shelf — and then the files directly inside, in the chosen order.
    /// Inside a folder the tiles are its own subfolders, the files its own.
    fn entries<'a>(&self, doc: &'a Model) -> Vec<Entry<'a>> {
        let pool = self.sorted(doc);
        let mut entries: Vec<Entry<'a>> = self
            .child_folders(&pool)
            .into_iter()
            .map(|(label, name, count)| Entry::Folder { label, name, count })
            .collect();
        entries.extend(
            pool.into_iter()
                .filter(|card| card.item.folder == self.opened)
                .map(Entry::File),
        );
        entries
    }

    /// The folders one step down from where the bin is, as full label,
    /// own name, and how many files of this shelf each holds — its own
    /// and its subfolders', so a tile's count is what opening it lays
    /// out. A folder nothing on this shelf descends from has no tile.
    fn child_folders(&self, pool: &[Card<'_>]) -> Vec<(String, String, i32)> {
        let mut folders: Vec<(String, String, i32)> = Vec::new();
        for card in pool {
            let Some(rest) = child_rest(self.opened.as_deref(), card.item.folder.as_deref()) else {
                continue;
            };
            let name = rest.to_owned();
            let label = match self.opened.as_deref() {
                None => name.clone(),
                Some(opened) => format!("{opened}/{name}"),
            };
            match folders.iter_mut().find(|(held, _, _)| *held == label) {
                Some((_, _, count)) => *count += 1,
                None => folders.push((label, name, 1)),
            }
        }
        folders.sort_by_key(|(_, name, _)| name.to_lowercase());
        folders
    }

    /// The cards that are up for grabs, in the order they sit on screen:
    /// the files of the folder the bin is inside, folder tiles skipped,
    /// for they are doors and not cards. Clicks, Shift ranges and Ctrl+A
    /// all walk this (#696); the marquee walks [`Self::entries`], whose
    /// cells the tiles occupy.
    fn visible<'a>(&self, doc: &'a Model) -> Vec<Card<'a>> {
        self.entries(doc)
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::File(card) => Some(card),
                Entry::Folder { .. } => None,
            })
            .collect()
    }

    /// The cards and folder tiles, as Slint shows them.
    pub fn rows(&self, studio: &Studio) -> Vec<MediaItemData> {
        self.entries(studio.committed())
            .into_iter()
            .map(|entry| match entry {
                Entry::File(item) => self.card_data(studio, &item),
                Entry::Folder { label, name, count } => MediaItemData {
                    id: self.folder_row(&label),
                    name: name.as_str().into(),
                    kind: MediaKind::Video,
                    duration: 0.0,
                    format: "".into(),
                    thumbnail: Default::default(),
                    wave: "".into(),
                    selected: false,
                    preparing: -1.0,
                    is_folder: true,
                    folder: label.as_str().into(),
                    folder_count: count,
                },
            })
            .collect()
    }

    /// The folder's tile row, negative. Minted where the cards' rows are,
    /// in [`Self::assign_folder_rows`]; a label asked for that was never
    /// minted has no row, which names nothing.
    fn folder_row(&self, label: &str) -> i32 {
        self.folder_rows.get(label).copied().unwrap_or(0)
    }

    /// The path from the bin's root to the folder it is inside, for the
    /// crumb bar: the root's own crumb first, then one a folder, each
    /// saying its own name and the full label a click on it opens. Empty
    /// at the root, where there is nothing to climb back to.
    pub fn crumbs(&self) -> Vec<FolderCrumbData> {
        let Some(opened) = self.opened.as_deref() else {
            return Vec::new();
        };
        let mut crumbs = vec![FolderCrumbData {
            name: t("mediaPane.allMedia").into(),
            label: "".into(),
        }];
        let mut walked = String::new();
        for (at, part) in opened.split('/').enumerate() {
            if at > 0 {
                walked.push('/');
            }
            walked.push_str(part);
            crumbs.push(FolderCrumbData {
                name: part.into(),
                label: walked.clone().into(),
            });
        }
        crumbs
    }

    /// One card, as Slint shows it.
    fn card_data(&self, studio: &Studio, item: &Card<'_>) -> MediaItemData {
        // A card is a couple of hundred pixels: sixty-four bars,
        // each three quarters of its pitch, is what reads best at
        // that size - fuller than a lane's candles, on purpose.
        let duration = item.length.map_or(0.0, doc_view::len_secs) as f32;
        let wave = match studio.peaks.get(&item.id) {
            Some(peaks) if item.kind == model::MediaKind::Audio => {
                let drawn_from = std::sync::Arc::as_ptr(peaks) as usize;
                let mut waves = self.waves.borrow_mut();
                match waves.get(&item.id) {
                    Some((from, span, path)) if *from == drawn_from && *span == duration => {
                        path.clone()
                    }
                    _ => {
                        let path: slint::SharedString =
                            wave_path(peaks, 0.0, duration, 64, 0.75, WAVE_FLOOR)
                                .as_str()
                                .into();
                        waves.insert(item.id.clone(), (drawn_from, duration, path.clone()));
                        path
                    }
                }
            }
            _ => slint::SharedString::default(),
        };
        MediaItemData {
            id: *self.rows.get(&item.id).unwrap_or(&0),
            name: item.name.as_str().into(),
            kind: media_kind_of(&item.kind),
            duration,
            format: std::path::Path::new(&item.path)
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.to_ascii_lowercase())
                .unwrap_or_default()
                .into(),
            thumbnail: self.thumbs.get(&item.id).cloned().unwrap_or_default(),
            wave,
            selected: self.selected.contains(&item.id),
            preparing: concat_host::proxy::progress(&item.path).unwrap_or(-1.0),
            is_folder: false,
            folder: "".into(),
            folder_count: 0,
        }
    }
}

/// The document's kind as the card's. A kind a later build wrote shows
/// as a video, the card that says least about it.
fn media_kind_of(kind: &model::MediaKind) -> MediaKind {
    match kind {
        model::MediaKind::Video | model::MediaKind::Unknown(_) => MediaKind::Video,
        model::MediaKind::Audio => MediaKind::Audio,
        model::MediaKind::Image => MediaKind::Image,
    }
}

/// One row of the bin's grid: a folder the user can open into, or a file
/// card. The folders go first, by name; the files follow in the chosen
/// order.
pub enum Entry<'a> {
    /// A door into the folder's own files and subfolders. `label` is the
    /// full path from the imported folder (`Vacation/Day 1`), `name` the
    /// folder's own, and `count` the files it holds on this shelf, its
    /// subfolders' with them.
    Folder {
        label: String,
        name: String,
        count: i32,
    },
    File(Card<'a>),
}

/// The first component of `label` below `opened`: the folder one step
/// down that `label` lives in. None when `label` is not under `opened` —
/// a sibling of it, or the folder itself.
fn child_rest<'a>(opened: Option<&str>, label: Option<&'a str>) -> Option<&'a str> {
    let label = label?;
    match opened {
        None => label.split('/').next(),
        Some(opened) => label
            .strip_prefix(opened)?
            .strip_prefix('/')?
            .split('/')
            .next(),
    }
}

/// Every media id a folder label holds — the folder's own files and its
/// subfolders' — in name order, the order a drop of the folder lays them
/// end to end. Ties keep the import order.
pub(crate) fn folder_media(doc: &Model, label: &str) -> Vec<MediaId> {
    let under = format!("{label}/");
    let mut files: Vec<(String, MediaId)> = cards(doc)
        .filter(|card| {
            card.item
                .folder
                .as_deref()
                .is_some_and(|held| held == label || held.starts_with(&under))
        })
        .map(|card| (card.item.name.to_lowercase(), card.media))
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.into_iter().map(|(_, media)| media).collect()
}

/// One `AddMedia` per file the probe accepted, the folder set on the ones
/// a folder import brought in; the files it refused, with their reasons.
fn import_commands(
    results: &[Result<(MediaSummary, Option<String>), String>],
) -> (Vec<Command>, Vec<String>) {
    let mut commands = Vec::new();
    let mut failures = Vec::new();
    for result in results {
        match result {
            Ok((summary, folder)) => {
                let mut media = summary.to_new_media();
                media.folder = folder.clone();
                commands.push(Command::AddMedia { media });
            }
            Err(error) => failures.push(error.clone()),
        }
    }
    (commands, failures)
}

/// Every file of the bin as a card, in the order they came in.
fn cards(doc: &Model) -> impl Iterator<Item = Card<'_>> {
    doc.media.iter().map(|(media, item)| Card {
        id: media.to_string(),
        media,
        item,
    })
}

/// The card of the file an id the panels hold names.
fn card<'a>(doc: &'a Model, id: &str) -> Option<Card<'a>> {
    let media: MediaId = doc_view::parse(id)?;
    let item = doc_view::media(doc, media)?;
    Some(Card {
        id: media.to_string(),
        media,
        item,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_view::bench::Bench;
    use model::MediaKind as Kind;

    /// A bin of four files, each named, and their ids by the short names
    /// the tests use: v1 Zebra.mp4, a1 alpha.wav, i1 Mid.png, v2 apple.mov.
    struct Bin {
        bench: Bench,
        ids: Vec<(&'static str, String)>,
    }

    impl Bin {
        fn doc(&self) -> &Model {
            self.bench.doc()
        }

        /// The id a short name stands for.
        fn id(&self, short: &str) -> String {
            self.ids
                .iter()
                .find(|(name, _)| *name == short)
                .map(|(_, id)| id.clone())
                .unwrap_or_else(|| short.to_owned())
        }

        fn add(
            &mut self,
            short: &'static str,
            name: &str,
            kind: Kind,
            origin: Option<MediaOrigin>,
        ) {
            self.add_media(
                short,
                Media {
                    path: format!("/media/{name}"),
                    name: name.to_owned(),
                    has_sound: kind != Kind::Image,
                    kind,
                    origin,
                    ..Media::default()
                },
            );
        }

        /// A file a folder import brought in: named by `folder` the way
        /// `relative_folder` names one, from the imported folder down.
        fn add_in(&mut self, short: &'static str, name: &str, kind: Kind, folder: &str) {
            self.add_media(
                short,
                Media {
                    path: format!("/media/{folder}/{name}"),
                    name: name.to_owned(),
                    has_sound: kind != Kind::Image,
                    kind,
                    origin: None,
                    folder: Some(folder.to_owned()),
                    ..Media::default()
                },
            );
        }

        fn add_media(&mut self, short: &'static str, media: Media) {
            let id = self
                .bench
                .apply(&Command::AddMedia { media })
                .created
                .and_then(|id| id.typed::<MediaId>())
                .expect("added");
            self.ids.push((short, id.to_string()));
        }

        fn remove(&mut self, short: &str) {
            let media = doc_view::parse(&self.id(short)).expect("an id");
            self.bench.apply(&Command::RemoveMedia { media });
        }
    }

    fn project() -> Bin {
        let mut bin = Bin {
            bench: Bench::new(),
            ids: Vec::new(),
        };
        for (short, name, kind) in [
            ("v1", "Zebra.mp4", Kind::Video),
            ("a1", "alpha.wav", Kind::Audio),
            ("i1", "Mid.png", Kind::Image),
            ("v2", "apple.mov", Kind::Video),
        ] {
            bin.add(short, name, kind, None);
        }
        bin
    }

    #[test]
    fn rows_are_assigned_once_and_never_reused() {
        let mut bin = MediaBin::default();
        let mut project = project();
        bin.assign_rows(project.doc());
        let zebra = bin.by_row(project.doc(), 1).expect("row 1").id;
        assert_eq!(zebra, project.id("v1"));
        // The first item goes; its row goes with it and is never given out
        // again, so a payload in flight cannot name the wrong file.
        project.remove("v1");
        bin.assign_rows(project.doc());
        assert!(bin.by_row(project.doc(), 1).is_none());
        project.add("v3", "new.mp4", Kind::Video, None);
        bin.assign_rows(project.doc());
        assert_eq!(
            bin.by_row(project.doc(), 5).expect("a new row").id,
            project.id("v3")
        );
        assert!(bin.by_row(project.doc(), 0).is_none(), "zero names nothing");
        assert!(bin.by_row(project.doc(), -7).is_none());
    }

    #[test]
    fn a_filter_and_a_sort_shape_the_visible_list() {
        let mut bin = MediaBin::default();
        let project = project();
        bin.filter = MediaFilter::Video;
        bin.sort = 1;
        let names: Vec<String> = bin
            .visible(project.doc())
            .iter()
            .map(|item| item.name.clone())
            .collect();
        assert_eq!(names, ["apple.mov", "Zebra.mp4"], "by name, case aside");
        bin.filter = MediaFilter::All;
        bin.sort = 2;
        let names: Vec<String> = bin
            .visible(project.doc())
            .iter()
            .map(|item| item.name.clone())
            .collect();
        assert_eq!(names, ["apple.mov", "Zebra.mp4", "alpha.wav", "Mid.png"]);
        bin.sort = 99;
        assert_eq!(
            bin.visible(project.doc()).len(),
            4,
            "an unknown sort keeps the order"
        );
    }

    #[test]
    fn a_generated_voice_is_on_its_own_shelf_and_no_other() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.add("s1", "Voice 1.wav", Kind::Audio, Some(MediaOrigin::Speech));
        let names = |bin: &MediaBin| -> Vec<String> {
            bin.visible(project.doc())
                .iter()
                .map(|item| item.name.clone())
                .collect()
        };
        // Not under All media, not under Audio, though it is audio.
        bin.filter = MediaFilter::All;
        assert_eq!(names(&bin).len(), 4, "the imports, and only them");
        bin.filter = MediaFilter::Audio;
        assert_eq!(names(&bin), ["alpha.wav"]);
        bin.filter = MediaFilter::Speech;
        assert_eq!(names(&bin), ["Voice 1.wav"]);
        // A marquee on the Speech shelf walks the Speech shelf.
        let caught = bin.band(project.doc(), 3, (0, 2), (0, 0), false);
        assert_eq!(caught.len(), 1);
        assert!(caught.contains(&project.id("s1")));
        // Rows are minted for it like any other, so a drag can name it.
        bin.assign_rows(project.doc());
        assert_eq!(
            bin.by_row(project.doc(), 5).expect("row 5").id,
            project.id("s1")
        );
    }

    #[test]
    fn a_click_toggles_only_when_asked() {
        let mut bin = MediaBin::default();
        let project = project();
        let id = |short: &str| project.id(short);
        bin.select(project.doc(), id("a1"), false, false);
        bin.select(project.doc(), id("v1"), false, false);
        assert_eq!(bin.selected.len(), 1);
        assert!(bin.selected.contains(&id("v1")));
        bin.select(project.doc(), id("a1"), true, false);
        assert_eq!(bin.selected.len(), 2);
        bin.select(project.doc(), id("a1"), true, false);
        assert!(!bin.selected.contains(&id("a1")));
    }

    #[test]
    fn shift_click_selects_a_range_in_visible_order() {
        let mut bin = MediaBin::default();
        let project = project();
        let id = |short: &str| project.id(short);
        // Added order: v1, a1, i1, v2. Anchor on v1, Shift on i1 → those three.
        bin.select(project.doc(), id("v1"), false, false);
        bin.select(project.doc(), id("i1"), false, true);
        assert_eq!(bin.selected.len(), 3);
        assert!(
            bin.selected.contains(&id("v1"))
                && bin.selected.contains(&id("a1"))
                && bin.selected.contains(&id("i1"))
        );
        // Sorted by name: alpha.wav, apple.mov, Mid.png, Zebra.mp4.
        // Anchor alpha → Mid includes apple between them.
        bin.sort = 1;
        bin.select(project.doc(), id("a1"), false, false);
        bin.select(project.doc(), id("i1"), false, true);
        assert_eq!(bin.selected.len(), 3);
        assert!(
            bin.selected.contains(&id("a1"))
                && bin.selected.contains(&id("v2"))
                && bin.selected.contains(&id("i1"))
        );
        assert!(!bin.selected.contains(&id("v1")));
    }

    #[test]
    fn a_band_walks_the_visible_grid_and_survives_zero_columns() {
        let mut bin = MediaBin::default();
        let project = project();
        let id = |short: &str| project.id(short);
        // Two columns over all four: rows are (v1 a1) (i1 v2).
        let caught = bin.band(project.doc(), 2, (1, 1), (0, 1), false);
        assert_eq!(caught.len(), 2);
        assert!(caught.contains(&id("a1")) && caught.contains(&id("v2")));
        // Zero or negative columns is one column, not a division by zero.
        let caught = bin.band(project.doc(), 0, (0, 0), (0, 3), false);
        assert_eq!(caught.len(), 4);
        let caught = bin.band(project.doc(), -3, (0, 0), (5, 9), false);
        assert!(caught.is_empty(), "rows past the end catch nothing");
        // Additive keeps what was there; a filter changes the walk.
        bin.selected.insert("x".into());
        bin.filter = MediaFilter::Images;
        let caught = bin.band(project.doc(), 1, (0, 0), (0, 0), true);
        assert_eq!(caught.len(), 2);
        assert!(caught.contains(&id("i1")) && caught.contains("x"));
        // Sort by name: alpha.wav, apple.mov, Mid.png, Zebra.mp4 → cell 1 is apple.
        bin.filter = MediaFilter::All;
        bin.sort = 1;
        let caught = bin.band(project.doc(), 1, (0, 0), (1, 1), false);
        assert_eq!(caught.len(), 1);
        assert!(caught.contains(&id("v2")), "{caught:?}");
    }

    #[test]
    fn a_folder_import_lays_out_tiles_then_files() {
        let mut bin = MediaBin::default();
        let mut project = project();
        // Two folders, added out of name order, a subfolder below one of
        // them, and a file straight inside the imported folder as well.
        project.add_in("b1", "surf.mp4", Kind::Video, "Beach");
        project.add_in("a2", "hut.png", Kind::Image, "Alps");
        project.add_in("b2", "tent.mp4", Kind::Video, "Beach/Day 1");
        project.add("f1", "loose.wav", Kind::Audio, None);
        bin.assign_rows(project.doc());
        bin.sort = 1;
        // At the root: a folder tile first, by name, each saying how many
        // files it holds — Beach's subfolder's file with them — then the
        // flat imports in the chosen order.
        let laid: Vec<String> = bin
            .entries(project.doc())
            .iter()
            .map(|entry| match entry {
                Entry::Folder { name, count, .. } => format!("{name}:{count}"),
                Entry::File(card) => card.name.clone(),
            })
            .collect();
        assert_eq!(
            laid,
            [
                "Alps:1",
                "Beach:2",
                "alpha.wav",
                "apple.mov",
                "loose.wav",
                "Mid.png",
                "Zebra.mp4"
            ]
        );
        // A tile's row is a card's negative: the two can never meet, and
        // a row names its folder back.
        let alps = bin.folder_by_row(bin.folder_row("Alps")).expect("a row");
        assert_eq!(alps, "Alps");
        assert!(
            bin.folder_row("Alps") < 0 && bin.row_of(&project.id("v1")).unwrap_or(0) > 0,
            "folders below, cards above"
        );
    }

    #[test]
    fn a_folder_this_shelf_filters_out_shows_no_tile() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.add_in("b1", "surf.mp4", Kind::Video, "Beach");
        project.add_in("b2", "waves.wav", Kind::Audio, "Beach");
        // Video only: Beach is not gone, its tile just counts what the
        // shelf keeps, and only the root's videos show under it — surf
        // lives inside the folder, not at the root.
        bin.filter = MediaFilter::Video;
        let laid: Vec<String> = bin
            .entries(project.doc())
            .iter()
            .map(|entry| match entry {
                Entry::Folder { name, count, .. } => format!("{name}:{count}"),
                Entry::File(card) => card.name.clone(),
            })
            .collect();
        assert_eq!(laid, ["Beach:1", "Zebra.mp4", "apple.mov"]);
        // Audio only: Beach keeps its sound, and of the flat imports only
        // alpha.wav is left.
        bin.filter = MediaFilter::Audio;
        let laid: Vec<String> = bin
            .entries(project.doc())
            .iter()
            .map(|entry| match entry {
                Entry::Folder { name, count, .. } => format!("{name}:{count}"),
                Entry::File(card) => card.name.clone(),
            })
            .collect();
        assert_eq!(laid, ["Beach:1", "alpha.wav"]);
    }

    #[test]
    fn opening_a_folder_shows_its_own_and_climbs_back_by_crumb() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.add_in("b1", "surf.mp4", Kind::Video, "Beach");
        project.add_in("b2", "tent.mp4", Kind::Video, "Beach/Day 1");
        project.add_in("b3", "dawn.mp4", Kind::Video, "Beach/Day 1/Morning");
        project.add("f1", "loose.wav", Kind::Audio, None);
        bin.sort = 1;
        // Inside Beach: its subfolder's tile, its own file, and nothing
        // of the root's.
        bin.open_into("Beach".into());
        let laid: Vec<String> = bin
            .entries(project.doc())
            .iter()
            .map(|entry| match entry {
                Entry::Folder { name, count, .. } => format!("{name}:{count}"),
                Entry::File(card) => card.name.clone(),
            })
            .collect();
        assert_eq!(laid, ["Day 1:2", "surf.mp4"]);
        // The visible walk is the files, tiles skipped: surf alone, for
        // the subfolder keeps its own.
        let visible: Vec<String> = bin
            .visible(project.doc())
            .iter()
            .map(|card| card.name.clone())
            .collect();
        assert_eq!(visible, ["surf.mp4"]);
        // One deeper, and the tile is gone: Morning holds plain files.
        bin.open_into("Beach/Day 1".into());
        let laid: Vec<String> = bin
            .entries(project.doc())
            .iter()
            .map(|entry| match entry {
                Entry::Folder { name, count, .. } => format!("{name}:{count}"),
                Entry::File(card) => card.name.clone(),
            })
            .collect();
        assert_eq!(laid, ["Morning:1", "tent.mp4"]);
        // The crumbs read root first, each with the label a click on it
        // opens; the last is where the bin is.
        let crumbs = bin.crumbs();
        assert_eq!(crumbs.len(), 3);
        assert_eq!(crumbs[0].label.as_str(), "");
        assert_eq!(crumbs[1].name.as_str(), "Beach");
        assert_eq!(crumbs[1].label.as_str(), "Beach");
        assert_eq!(crumbs[2].name.as_str(), "Day 1");
        assert_eq!(crumbs[2].label.as_str(), "Beach/Day 1");
        // Back to the root by the first crumb, as the bar's click does.
        bin.open_into("".into());
        assert!(bin.entries(project.doc()).iter().any(|entry| matches!(
            entry,
            Entry::Folder { name, .. } if name == "Beach"
        )));
    }

    #[test]
    fn a_band_walks_the_entries_and_tiles_catch_nothing() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.add_in("b1", "surf.mp4", Kind::Video, "Beach");
        project.add_in("b2", "tent.mp4", Kind::Video, "Beach");
        project.add("f1", "loose.wav", Kind::Audio, None);
        bin.sort = 1;
        // At the root, one column: Beach's tile, then the files in name
        // order — cell 0 a tile that catches nothing, cells 1, 2, 3 the
        // first three files (alpha, apple, loose).
        let caught = bin.band(project.doc(), 1, (0, 0), (0, 0), false);
        assert!(caught.is_empty(), "the tile is a door, not a card");
        let caught = bin.band(project.doc(), 1, (0, 0), (1, 3), false);
        assert_eq!(caught.len(), 3, "the three files under the band");
        // Inside Beach the grid is the subfolder-less pair: both files,
        // one band.
        bin.open_into("Beach".into());
        let caught = bin.band(project.doc(), 1, (0, 0), (0, 9), false);
        assert_eq!(caught.len(), 2);
        // Ctrl+A walks the files: the selection holds no folder, for a
        // folder is nothing one can select — the root's five files, and
        // the tile's two held back inside Beach.
        bin.open_into("".into());
        bin.selected = bin
            .visible(project.doc())
            .into_iter()
            .map(|card| card.id.clone())
            .collect();
        assert_eq!(bin.selected.len(), 5);
    }

    #[test]
    fn a_folder_holds_its_files_and_its_subfolders_in_name_order() {
        let mut project = project();
        project.add_in("b2", "tent.mp4", Kind::Video, "Beach");
        project.add_in("b3", "dawn.mp4", Kind::Video, "Beach/Day 1/Morning");
        project.add_in("b1", "surf.mp4", Kind::Video, "Beach");
        project.add_in("a1", "hut.png", Kind::Image, "Alps");
        project.add("f1", "loose.wav", Kind::Audio, None);
        // A drop of Beach lays its own files and its subfolders' out, in
        // name order — dawn, surf, tent; another folder's file is not its
        // cargo, and a file imported loose neither.
        let dropped = folder_media(project.doc(), "Beach");
        let names: Vec<String> = dropped
            .iter()
            .map(|media| {
                project
                    .ids
                    .iter()
                    .find(|(_, id)| id == &media.to_string())
                    .map(|(short, _)| short.to_string())
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(names, ["b3", "b1", "b2"], "dawn, surf, tent");
        // One folder down is just its own.
        assert_eq!(folder_media(project.doc(), "Beach/Day 1").len(), 1);
        assert_eq!(folder_media(project.doc(), "Beach/Day 1/Morning").len(), 1);
        // Nothing of another folder's, and nothing of no folder's.
        assert_eq!(folder_media(project.doc(), "Alps").len(), 1);
        assert!(folder_media(project.doc(), "Nowhere").is_empty());
    }

    /// A folder that has gone takes the bin out of it: the crumb bar over
    /// a folder whose cards are gone is a path out of nothing, and the
    /// selection went with the cards it was made of.
    #[test]
    fn removing_a_folder_the_bin_stands_in_steps_it_out() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.add_in("b1", "surf.mp4", Kind::Video, "Beach/Day 1");
        bin.open_into("Beach/Day 1".into());
        bin.selected.insert(project.id("b1"));
        assert!(
            bin.entries(project.doc())
                .iter()
                .any(|e| matches!(e, Entry::File(_)))
        );
        // The folder above it gone: the bin was inside it, so it steps
        // out to the root and the cards it held are no longer selected.
        bin.forget_folder("Beach");
        assert!(bin.opened.is_none());
        assert!(bin.selected.is_empty());
        // A folder the bin is not inside leaves it alone.
        bin.open_into("Alps".into());
        bin.forget_folder("Beach");
        assert_eq!(bin.opened.as_deref(), Some("Alps"));
    }

    /// A tile's cross names the folder, and no file: the row a card's
    /// removal walks resolves no tile, and the row a tile carries is
    /// nothing a file lookup would take. Remove used to walk the file
    /// lookup alone, so the cross on a folder did nothing at all.
    #[test]
    fn a_tile_row_names_a_folder_and_no_file() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.add_in("b1", "surf.mp4", Kind::Video, "Beach");
        bin.assign_rows(project.doc());
        let row = bin.folder_row("Beach");
        assert!(row < 0, "a tile's row is below every card's");
        assert_eq!(bin.folder_by_row(row).as_deref(), Some("Beach"));
        assert!(bin.by_row(project.doc(), row).is_none());
        // And a card's row is still a card's, the cross and all.
        let card_row = bin.row_of(&project.id("b1")).unwrap_or(0);
        assert!(bin.by_row(project.doc(), card_row).is_some());
        assert_eq!(bin.folder_by_row(card_row), None);
    }

    #[test]
    fn a_folder_import_builds_one_batch_with_folders_set() {
        // The probe accepted two files, one of them from a folder import,
        // and refused one. One command each, folders as they came in.
        let results = vec![
            Ok((
                MediaSummary {
                    path: "/media/beach/surf.mp4".into(),
                    duration: None,
                    kind: media::FileKind::Video,
                    video: None,
                    audio: None,
                    audio_tracks: Vec::new(),
                },
                Some("Beach".to_owned()),
            )),
            Ok((
                MediaSummary {
                    path: "/media/loose.wav".into(),
                    duration: None,
                    kind: media::FileKind::Audio,
                    video: None,
                    audio: None,
                    audio_tracks: Vec::new(),
                },
                None,
            )),
            Err("no such file".to_owned()),
        ];
        let (commands, failures) = import_commands(&results);
        assert_eq!(commands.len(), 2);
        assert_eq!(failures, ["no such file"]);
        let folders: Vec<Option<&str>> = commands
            .iter()
            .map(|command| match command {
                Command::AddMedia { media } => media.folder.as_deref(),
                _ => panic!("only adds"),
            })
            .collect();
        assert_eq!(folders, [Some("Beach"), None]);
    }
}
